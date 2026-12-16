//! Команды Tauri для интерфейса. Логика, которую стоит проверять, вынесена в `logic`;
//! здесь тонкая склейка: состояние, вызовы модулей, события.
//!
//! События: `job` {track_id, state}, `queue_paused` (bool), `owned` {track_id, owned, error, available_version,
//! install_state}, `phones` {phones, error}, `purchases_progress` {page, pages},
//! `purchases` (RowsDto).
//!
//! Apple ID покупателя с телефона — личные данные: в логи не пишется, интерфейс получает маску,
//! полный адрес — только как подстановку в поле входа (`switch_account`).
//!
//! Аккаунты (`list_accounts`, `use_account`, `forget_account`): снимки сессий ipatool в
//! Keychain / Credential Manager (`accounts`). Копии (`all_copies`, `pick_ipa`, `install_copy`,
//! `copy_account_match`): любая ipa из «Мои приложения» на любой телефон, без входа тоже.
//!
//! «С этого iPhone» строится по телефону-источнику — любому подключённому (`set_source_phone`),
//! цель установки та же. «Сообщить в каталог» (`report_to_catalog`): issue на GitHub, адрес
//! строит и проверяет Rust.
pub mod history;
pub mod logic;

use crate::accounts::{Sessions, account_list, same_id};
use crate::device::{
    AccountMatch, DeviceHub, InstalledApp, PhoneInfo, account_match, idevice_impl::IdeviceHub,
};
use crate::errors::AppError;
use crate::ipatool::runner::SidecarRunner;
use crate::ipatool::session::{Account, Session};
use crate::library::Library;
use crate::lookup::{Fetch, HttpLookup, Lookup, ReqwestFetch, app_name, cached_icons};
use crate::owned_cache::{self, Entry, OwnedCache};
use crate::pending_jobs::{PendingJob, PendingStore};
use crate::queue::{FsSpace, JobState, Queue};
use crate::releases::NotifiedStore;
use crate::removed_catalog::{RemovedApp, bundled, cached_catalog, fetch_catalog};
use logic::*;
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager, Runtime, State};
use tokio::sync::RwLock;

const PHONE_POLL: Duration = Duration::from_secs(2);

/// Пишет ошибку в журнал (`crate::log`), с подробностью `Unknown`. Секретов в ней нет:
/// ipatool не печатает свои аргументы, а пароль в `AppError` не попадает; журнал ещё и чистит.
fn log_err(context: &str, e: &AppError) {
    match error_ref(e) {
        Some(r) => crate::log::write(context, &format!("[{r}] {e}")),
        None => crate::log::write(context, &format!("{e}")),
    }
}

/// Подсказка про окно Связки ключей macOS — событие `keychain_note` (текст), видно на любом
/// экране. Ожидание при этом идёт дальше; `done` убирает подсказку, если её показал этот шаг.
fn keychain_hint<R: Runtime>(
    app: &AppHandle<R>,
) -> HintScope<'static, impl Fn(Option<String>) + Send + Sync + use<R>> {
    static ACTIVE: AtomicUsize = AtomicUsize::new(0);
    let app = app.clone();
    HintScope::new(&ACTIVE, move |note: Option<String>| {
        let _ = app.emit("keychain_note", note);
    })
}

fn ui(context: &str, e: AppError) -> UiError {
    log_err(context, &e);
    e.into()
}

/// Телефон-источник «С этого iPhone»: выбор человека и тот, по которому построена группа.
#[derive(Default)]
struct SourcePick {
    chosen: Option<String>,
    current: Option<String>,
}

#[derive(Default)]
struct Phones {
    /// Выбран человеком (`choose_phone`); главнее автоматического выбора.
    chosen: Option<String>,
    target: Option<String>,
    last: Vec<PhoneInfo>,
    /// Сбоев опроса подряд (см. `after_poll`).
    failures: u32,
}

/// Для экрана «Готово»: на тот же ли Apple ID вошли на телефоне и какой ID у покупателя.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RunDto {
    pub same_apple_id: bool,
    pub email: Option<String>,
}

/// Контекст уже авторизованной постановки: pinned-телефоны и owner positive jobs.
struct StartAdmission<'a> {
    pins: &'a HashMap<i64, String>,
    owner: Option<(String, u64)>,
}

/// Итог `phone_account`: сравнение и нормализованный Apple ID, для которого оно сделано.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PhoneAccountDto {
    #[serde(flatten)]
    pub result: AccountMatchDto,
    pub checked_for: String,
}

pub struct AppState {
    session: Arc<Session>,
    sessions: Arc<Sessions>,
    /// Все смены/захваты входа по одному; post-login save уносит owned guard в фон.
    auth_ops: Arc<tokio::sync::Mutex<()>>,
    migration_admission: Arc<tokio::sync::Mutex<()>>,
    queue: Arc<Queue>,
    library: Arc<Library>,
    hub: Arc<dyn DeviceHub>,
    lookup: Arc<dyn Lookup>,
    fetch: Arc<dyn Fetch>,
    catalog_cache: PathBuf,
    catalog: RwLock<Vec<RemovedApp>>,
    /// О каких новых выпусках уже сказали (`releases`): один раз на trackId за установку.
    notified: NotifiedStore,
    /// Итоги `check_owned` по записям каталога: строки «Выбора» их подставляют.
    owned: Mutex<HashMap<i64, bool>>,
    /// Те же итоги между запусками, по Apple ID (`owned-cache.json`).
    owned_cache: OwnedCache,
    /// Найденное в истории покупок прошлыми заходами, по Apple ID (`history-found.json`).
    history_store: crate::history_store::HistoryStore,
    /// trackId строк, видимых при текущем поиске/фильтре (`owned_visible`): их проверяют первыми.
    visible: Mutex<HashSet<i64>>,
    /// Иконки из Lookup: None — спрашивали, иконки нет.
    icons: Mutex<HashMap<i64, Option<String>>>,
    /// Пауза после сбоя пачки иконок: до этого времени `app_icons` отвечает только из кэша.
    icons_backoff_until: Mutex<Option<std::time::Instant>>,
    /// «Проверить весь каталог» идёт: эпоха Apple ID, при которой его начали (`check_catalog`).
    sweep: Mutex<Option<u64>>,
    /// trackId последнего ответа «В App Store»: их устаревшие ответы тоже перепроверяются.
    store_ids: Mutex<Vec<i64>>,
    /// trackId строк «Из истории покупок» и добавленных по ссылке: они тоже на «Выборе» —
    /// повтор истории их не считает новыми, устаревшие ответы перепроверяются. Сброс — со сменой Apple ID.
    screen_extra: Mutex<HashSet<i64>>,
    /// Последние версии у Apple (`latest_version`) по trackId.
    latest: Mutex<HashMap<i64, String>>,
    /// Размеры из Lookup (`fileSizeBytes`) по trackId: для «≈ размер» на «Выборе».
    sizes: Mutex<HashMap<i64, u64>>,
    /// Минимальная iOS последней версии из Lookup/Search (`minimumOsVersion`) по trackId.
    min_os: Mutex<HashMap<i64, String>>,
    /// Версии приложения (`list-versions`, от старой к новой) по trackId: «Другая версия…».
    version_ids: Mutex<HashMap<i64, Vec<String>>>,
    /// Метаданные версий (trackId, external id): Apple о них дважды не спрашиваем.
    version_meta: Mutex<HashMap<(i64, String), crate::ios_compat::VersionMeta>>,
    /// Список версий и поиск подходящей — по одному: запросы к Apple не удваиваются.
    versions_turn: tokio::sync::Mutex<()>,
    /// Выбранная человеком версия задания (external id): её скачивает и «Повторить».
    chosen_versions: Mutex<HashMap<i64, String>>,
    /// Пауза метаданных версий после 429 — общая для списка и поиска.
    meta_gate: Mutex<MetaGate>,
    /// Что стоит на телефоне (udid, список) из `installed_apps`; `None` — без телефона.
    installed: Mutex<Option<(String, Vec<InstalledApp>)>>,
    /// Что стоит на каждом прочитанном телефоне (udid → список): источник группы «С этого iPhone»
    /// может быть любым подключённым, не только целью.
    phone_lists: Mutex<HashMap<String, Vec<InstalledApp>>>,
    /// Телефон-источник «С этого iPhone».
    source: Mutex<SourcePick>,
    /// trackId строк «Выбора» вне группы «С этого iPhone» после последней загрузки покупок:
    /// по ним `set_source_phone` отбирает строки другого источника. `None` — покупки не загружены.
    phone_taken: Mutex<Option<HashSet<i64>>>,
    /// Последний итог `phone_account` (udid, сравнение): для подстановки адреса в `switch_account`.
    phone_match: Mutex<Option<(String, AccountMatch)>>,
    /// Последнее состояние каждого задания: для «Повторить» и установки после подключения телефона.
    jobs: Mutex<HashMap<i64, JobState>>,
    /// Нормализованный Apple ID и эпоха постановки positive job. Активное скачивание дополнительно
    /// держит queue guard; после Failed/Installed именно эта запись отклоняет retry старого экрана.
    job_owners: Mutex<HashMap<i64, (String, u64)>>,
    names: Mutex<HashMap<i64, String>>,
    /// Версия сохранённой копии, поставленной вместо скачивания (`fallback_copy`).
    from_saved: Mutex<HashMap<i64, String>>,
    /// Задания «Все копии» (ключ `copy_job_id`): файл и телефон. «Повторить» ставит туда же.
    copy_paths: Mutex<HashMap<i64, (PathBuf, String)>>,
    /// trackId, которые сейчас скачиваются или ждут скачивания (`downloads_running`).
    downloads: Mutex<HashSet<i64>>,
    /// Задания «Только скачать»: заканчиваются на `Saved`, на телефон не ставятся.
    download_only: Mutex<HashSet<i64>>,
    account: Mutex<Option<Account>>,
    run: Mutex<Option<RunDto>>,
    phones: Mutex<Phones>,
    /// Новый `check_owned` останавливает предыдущий.
    owned_gen: AtomicU64,
    /// Растёт при каждой смене Apple ID: ответ, полученный до смены, не записывается.
    account_epoch: AtomicU64,
    /// Новый `load_purchases` (и выход) отменяет итог предыдущего.
    purchases_gen: AtomicU64,
    /// Незавершённые задания между запусками (`pending-jobs.json`): «В прошлый раз не закончили».
    pending: PendingStore,
    /// Что запомнено о задании при постановке (номер, размер): для `pending-jobs.json`.
    job_meta: Mutex<HashMap<i64, crate::pending_jobs::Meta>>,
}

impl AppState {
    fn protected_copy_paths(&self) -> HashSet<PathBuf> {
        let mut out = self.queue.retained_install_paths();
        out.extend(
            self.copy_paths
                .lock()
                .unwrap()
                .values()
                .map(|(path, _)| path.clone()),
        );
        out.extend(
            self.jobs
                .lock()
                .unwrap()
                .values()
                .filter_map(|state| match state {
                    JobState::Saved { path }
                    | JobState::Failed {
                        saved: Some(path), ..
                    } => Some(path.clone()),
                    _ => None,
                }),
        );
        out
    }

    /// Gate живёт до конца blocking migration: protect-scan и moves — одна критическая секция
    /// относительно каждого entry point, регистрирующего retained install/retry path.
    async fn migration_protected(&self) -> (tokio::sync::MutexGuard<'_, ()>, HashSet<PathBuf>) {
        let turn = self.migration_admission.lock().await;
        let protected = self.protected_copy_paths();
        (turn, protected)
    }

    async fn migrate(&self) {
        let (_turn, protected) = self.migration_protected().await;
        let lib = self.library.clone();
        let _ = tauri::async_runtime::spawn_blocking(move || lib.migrate_except(&protected)).await;
    }

    #[cfg(test)]
    async fn migrate_with_ops(&self, ops: Arc<dyn crate::library::FileOps>) {
        let (_turn, protected) = self.migration_protected().await;
        let lib = self.library.clone();
        let _ = tauri::async_runtime::spawn_blocking(move || {
            lib.migrate_with_except(ops.as_ref(), &protected)
        })
        .await;
    }

    /// Нужен контекст tokio: очередь сразу запускает рабочую задачу.
    fn new<R: Runtime>(app: &AppHandle<R>) -> Self {
        let extra = match crate::passphrase::keychain_passphrase() {
            Ok(Some(p)) => vec!["--keychain-passphrase".to_string(), p],
            Ok(None) => vec![],
            Err(e) => {
                log_err("keychain passphrase", &e);
                vec![]
            }
        };
        let cookies = dirs::home_dir().map(|h| h.join(".ipatool").join("cookies"));
        let data_dir = app
            .path()
            .app_data_dir()
            .unwrap_or_else(|_| std::env::temp_dir().join("app-restore"));
        let mut session = Session::new(Arc::new(SidecarRunner::new(app.clone())), extra);
        // отметка мёртвого входа живёт в папке данных: после перезапуска Мак не стучится
        // в Apple сохранённым паролем заново
        session = session.with_dead_marker(data_dir.join("login-dead"));
        if let Some(c) = cookies {
            session = session.with_cookies(c);
        }
        let session = Arc::new(session);
        let home = dirs::home_dir().unwrap_or_else(|| data_dir.clone());
        let sessions = Arc::new(Sessions::real(data_dir.join("accounts.json"), &home));
        #[cfg(target_os = "macos")]
        let root = data_dir.join("Мои приложения");
        #[cfg(not(target_os = "macos"))]
        let root = dirs::document_dir()
            .as_deref()
            .unwrap_or(&data_dir)
            .join("Мои приложения");
        let library = Arc::new(Library::new(root));
        library.sweep_partials();
        let hub: Arc<dyn DeviceHub> = Arc::new(IdeviceHub);
        let queue = Arc::new(Queue::new(
            session.clone(),
            library.clone(),
            Arc::new(FsSpace),
            hub.clone(),
        ));
        Self {
            session,
            sessions,
            auth_ops: Arc::new(tokio::sync::Mutex::new(())),
            migration_admission: Arc::new(tokio::sync::Mutex::new(())),
            queue,
            library,
            hub,
            lookup: Arc::new(HttpLookup::new()),
            fetch: Arc::new(ReqwestFetch::new()),
            catalog_cache: data_dir.join("catalog-cache.json"),
            catalog: RwLock::new(bundled()),
            notified: NotifiedStore::open(data_dir.join("notified-releases.json")),
            owned: Mutex::new(HashMap::new()),
            owned_cache: OwnedCache::open(data_dir.join("owned-cache.json")),
            history_store: crate::history_store::HistoryStore::open(
                data_dir.join("history-found.json"),
            ),
            visible: Mutex::new(HashSet::new()),
            icons: Mutex::new(HashMap::new()),
            icons_backoff_until: Mutex::new(None),
            sweep: Mutex::new(None),
            store_ids: Mutex::new(vec![]),
            screen_extra: Mutex::new(HashSet::new()),
            latest: Mutex::new(HashMap::new()),
            sizes: Mutex::new(HashMap::new()),
            min_os: Mutex::new(HashMap::new()),
            version_ids: Mutex::new(HashMap::new()),
            version_meta: Mutex::new(HashMap::new()),
            versions_turn: tokio::sync::Mutex::new(()),
            chosen_versions: Mutex::new(HashMap::new()),
            meta_gate: Mutex::new(MetaGate::default()),
            installed: Mutex::new(None),
            phone_lists: Mutex::new(HashMap::new()),
            source: Mutex::new(SourcePick::default()),
            phone_taken: Mutex::new(None),
            phone_match: Mutex::new(None),
            jobs: Mutex::new(HashMap::new()),
            job_owners: Mutex::new(HashMap::new()),
            names: Mutex::new(HashMap::new()),
            from_saved: Mutex::new(HashMap::new()),
            copy_paths: Mutex::new(HashMap::new()),
            downloads: Mutex::new(HashSet::new()),
            download_only: Mutex::new(HashSet::new()),
            account: Mutex::new(None),
            run: Mutex::new(None),
            phones: Mutex::new(Phones::default()),
            owned_gen: AtomicU64::new(0),
            account_epoch: AtomicU64::new(0),
            purchases_gen: AtomicU64::new(0),
            pending: PendingStore::open(data_dir.join("pending-jobs.json")),
            job_meta: Mutex::new(HashMap::new()),
        }
    }

    /// Незавершённые задания нынешнего Apple ID для `pending-jobs.json`; без входа — `None`.
    fn live_pending(&self) -> Option<Vec<PendingJob>> {
        let account = self.current_email()?;
        let only = self.download_only.lock().unwrap().clone();
        let versions = self.chosen_versions.lock().unwrap().clone();
        let names = self.names.lock().unwrap().clone();
        let meta = self.job_meta.lock().unwrap().clone();
        let jobs = self.jobs.lock().unwrap();
        Some(crate::pending_jobs::live(&crate::pending_jobs::Live {
            jobs: &jobs,
            names: &names,
            download_only: &only,
            versions: &versions,
            account: &account,
            meta: &meta,
        }))
    }

    /// Файл незавершённых заданий — по нынешней очереди (пишется, только если список изменился).
    /// Без входа файл не трогаем: задания не к кому отнести.
    fn sync_pending(&self) {
        // снимок — под замком файла (`sync_with`): одновременные события не путают порядок записи
        self.pending.sync_with(|| self.live_pending());
    }

    /// trackId заданий, которые сейчас есть в очереди программы (любом состоянии).
    fn live_ids(&self) -> HashSet<i64> {
        self.jobs.lock().unwrap().keys().copied().collect()
    }

    /// «Вернуть» (и «Продолжить» незавершённые): копии из «Мои приложения» ставятся без
    /// скачивания, остальное — в очередь. Описание параметров — у команды `start`.
    /// `pins` — свой телефон задания («Продолжить» прошлый раз): ставится только на него.
    async fn start_jobs<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        items: Vec<(i64, String)>,
        same_apple_id: bool,
        only: bool,
        versions: HashMap<i64, String>,
        admission: StartAdmission<'_>,
    ) -> RunDto {
        let StartAdmission { pins, owner } = admission;
        // Caller holds auth_ops from identity capture through this whole section. Queue's positive-id
        // guard then blocks auth transitions until worker exit, so an admitted Job::Download cannot
        // change owner in flight; job_owners extends the same check to completed/failed retry.
        // migration_admission covers plan_start and Saved/Queued/Job::Install registration too.
        let _admission = self.migration_admission.lock().await;
        if let Some((email, epoch)) = &owner {
            let mut owners = self.job_owners.lock().unwrap();
            for (id, _) in items.iter().filter(|(id, _)| *id > 0) {
                owners.insert(*id, (email.clone(), *epoch));
            }
        }
        {
            let mut chosen = self.chosen_versions.lock().unwrap();
            for (id, _) in &items {
                match versions.get(id) {
                    Some(v) => chosen.insert(*id, v.clone()),
                    None => chosen.remove(id),
                };
            }
        }
        let chosen_ids: HashSet<i64> = versions.keys().copied().collect();
        let email = self.current_email();
        // начатое заново — уже не «прошлый раз»
        if let Some(e) = &email {
            self.pending
                .unclaim(e, &items.iter().map(|(id, _)| *id).collect());
        }
        {
            let sizes = self.sizes.lock().unwrap().clone();
            // телефон задания — цель очереди сейчас (у продолженного — его прежний)
            let target = self.phones.lock().unwrap().target.clone();
            let mut meta = self.job_meta.lock().unwrap();
            for (id, _) in &items {
                let pin = pins.get(id).cloned();
                let udid = if only {
                    None
                } else {
                    pin.clone().or_else(|| target.clone())
                };
                meta.insert(
                    *id,
                    crate::pending_jobs::Meta {
                        seq: self.pending.next_seq(),
                        size_bytes: sizes.get(id).copied(),
                        udid,
                        pinned: pin.is_some() && !only,
                    },
                );
            }
        }
        let run = RunDto {
            same_apple_id,
            email,
        };
        *self.run.lock().unwrap() = Some(run.clone());
        self.names.lock().unwrap().extend(items.iter().cloned());
        {
            let mut fs = self.from_saved.lock().unwrap();
            for (id, _) in &items {
                fs.remove(id);
            }
        }
        let catalog_ids: HashSet<i64> = self
            .catalog
            .read()
            .await
            .iter()
            .map(|r| r.track_id)
            .collect();
        {
            let mut set = self.download_only.lock().unwrap();
            for (id, _) in &items {
                if only {
                    set.insert(*id);
                } else {
                    set.remove(id);
                }
            }
        }
        let (download, install) = plan_start(
            items,
            &catalog_ids,
            &self.library.list(),
            &self.library.list_unknown(),
            &chosen_ids,
        );
        for (id, path) in install {
            if only {
                self.record(app, id, JobState::Saved { path });
            } else {
                self.install_copy(app, id, path);
            }
        }
        self.mark_downloads(download.iter().map(|(id, _)| *id).filter(|id| *id > 0));
        self.enqueue_downloads(download.into_iter().map(|(id, _)| id));
        self.sync_pending();
        run
    }

    /// Свои телефоны продолженных заданий (`Meta::pinned`): другой телефон их не берёт.
    fn pinned(&self) -> HashMap<i64, String> {
        self.job_meta
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, m)| m.pinned)
            .filter_map(|(id, m)| m.udid.clone().map(|u| (*id, u)))
            .collect()
    }

    /// Куда поставить скачанное задание `id` (`pending_jobs::place`).
    fn place_for(&self, id: i64) -> crate::queue::Place {
        let connected: Vec<String> = self
            .phones
            .lock()
            .unwrap()
            .last
            .iter()
            .map(|p| p.udid.clone())
            .collect();
        let only = self.download_only.lock().unwrap().contains(&id);
        let meta = self
            .job_meta
            .lock()
            .unwrap()
            .get(&id)
            .cloned()
            .unwrap_or_default();
        crate::pending_jobs::place(&meta, only, &connected)
    }

    /// Скачать задания `ids` с их версиями и поставить каждое по своему `place_for`.
    fn enqueue_downloads(&self, ids: impl IntoIterator<Item = i64>) {
        let apps: Vec<_> = self
            .with_versions(ids)
            .into_iter()
            .map(|(id, v)| (id, v, self.place_for(id)))
            .collect();
        {
            // До отправки в queue: даже без обработанного broadcast `sync_pending` видит задание.
            let mut jobs = self.jobs.lock().unwrap();
            for (id, _, _) in &apps {
                if *id > 0 {
                    jobs.insert(*id, JobState::Queued);
                }
            }
        }
        self.sync_pending();
        self.queue.enqueue_placed(apps);
    }

    /// Поставить готовую копию задания `id`: продолженное — только на свой телефон (его нет —
    /// ждёт в `Saved`), остальное — на цель очереди.
    fn install_saved_job<R: Runtime>(&self, app: &AppHandle<R>, id: i64, path: PathBuf) {
        match self.place_for(id) {
            crate::queue::Place::Phone(udid) => {
                self.record(app, id, JobState::Queued);
                self.queue.install_on(id, path, udid);
            }
            crate::queue::Place::Hold if self.pinned().contains_key(&id) => {
                self.record(app, id, JobState::Saved { path })
            }
            _ => {
                self.record(app, id, JobState::Queued);
                self.queue.install_saved(id, path);
            }
        }
    }

    /// Снимок всего, из чего строятся строки «Выбора»; `f` получает его как `RowCtx`.
    async fn with_ctx<T>(&self, f: impl FnOnce(&RowCtx) -> T) -> T {
        let source_udid = self.source.lock().unwrap().current.clone();
        self.with_ctx_for_source(source_udid, f).await
    }

    /// Rows могут строиться с локальным, ещё не опубликованным источником. Сам `RowCtx` — снимок;
    /// account-scoped commit выполняет caller после последнего await и повторной проверки эпохи.
    async fn with_ctx_for_source<T>(
        &self,
        source_udid: Option<String>,
        f: impl FnOnce(&RowCtx) -> T,
    ) -> T {
        let catalog = self.catalog.read().await.clone();
        let owned = self.owned.lock().unwrap().clone();
        let latest = self.latest.lock().unwrap().clone();
        let sizes = self.sizes.lock().unwrap().clone();
        let min_os = self.min_os.lock().unwrap().clone();
        let account = self.current_email();
        let installed = self.installed.lock().unwrap().clone().map(|(_, apps)| apps);
        // источник и его список — из одного снимка: им же помечаются строки группы
        let source = source_udid
            .as_ref()
            .and_then(|u| self.phone_lists.lock().unwrap().get(u).cloned());
        let saved = self.library.list();
        let unknown = self.library.list_unknown();
        f(&RowCtx {
            catalog: &catalog,
            owned: &owned,
            latest: &latest,
            installed: installed.as_deref(),
            saved: &saved,
            unknown: &unknown,
            sizes: &sizes,
            account: account.as_deref(),
            source: source.as_deref(),
            source_udid: source_udid.as_deref(),
            min_os: &min_os,
        })
    }

    /// Что стоит на телефоне, с запоминанием. Во время установки телефон не трогаем — прошлый список.
    async fn installed_for(&self, udid: &str) -> Result<Vec<InstalledApp>, AppError> {
        if !should_probe(&self.jobs.lock().unwrap()) {
            return Ok(cached_installed(
                self.installed.lock().unwrap().as_ref(),
                udid,
            ));
        }
        let apps = self.hub.installed(udid).await?;
        *self.installed.lock().unwrap() = Some((udid.to_string(), apps.clone()));
        self.phone_lists
            .lock()
            .unwrap()
            .insert(udid.to_string(), apps.clone());
        Ok(apps)
    }

    /// Что стоит на любом телефоне (источник «С этого iPhone»): цель установки (`installed`) не
    /// меняется. Во время установки телефон не трогаем — прошлый список.
    async fn installed_any(&self, udid: &str) -> Result<Vec<InstalledApp>, AppError> {
        if !should_probe(&self.jobs.lock().unwrap()) {
            let cached = self.phone_lists.lock().unwrap().get(udid).cloned();
            return Ok(cached.unwrap_or_else(|| {
                cached_installed(self.installed.lock().unwrap().as_ref(), udid)
            }));
        }
        let apps = self.hub.installed(udid).await?;
        // источник — та же цель: «на iPhone» и группа из одного чтения
        refresh_target(&mut self.installed.lock().unwrap(), udid, &apps);
        self.phone_lists
            .lock()
            .unwrap()
            .insert(udid.to_string(), apps.clone());
        Ok(apps)
    }

    /// Списки приложений всех подключённых телефонов (порядок опроса). Не прочитался — без него.
    async fn connected_lists(&self) -> Vec<(String, Vec<InstalledApp>)> {
        let udids: Vec<String> = self
            .phones
            .lock()
            .unwrap()
            .last
            .iter()
            .map(|p| p.udid.clone())
            .collect();
        let mut out = vec![];
        for u in udids {
            match self.installed_any(&u).await {
                Ok(apps) => out.push((u, apps)),
                Err(e) => log_err("source phone", &e),
            }
        }
        out
    }

    /// Выход из Apple ID: отменить идущие проверки и забыть права и версии прошлого аккаунта.
    async fn sign_out(&self) -> Result<(), AppError> {
        self.clear_account_caches();
        self.session.logout().await?;
        self.sessions
            .delete_cookies()
            .map_err(|e| AppError::Unknown {
                detail: format!("delete cookies: {e}"),
            })?;
        self.set_account(None);
        Ok(())
    }

    /// Права и версии прошлого аккаунта больше не верны: отменить проверки и забыть их.
    /// Epoch bump и очистка атомарны относительно purchase commit, который держит `account`.
    fn clear_account_caches(&self) {
        let _account = self.account.lock().unwrap();
        self.clear_account_caches_locked();
    }

    /// Caller уже держит `account` (`set_account`): повторно std::mutex не захватываем.
    fn clear_account_caches_locked(&self) {
        self.account_epoch.fetch_add(1, Ordering::SeqCst);
        self.owned_gen.fetch_add(1, Ordering::SeqCst);
        self.purchases_gen.fetch_add(1, Ordering::SeqCst);
        self.owned.lock().unwrap().clear();
        self.latest.lock().unwrap().clear();
        // права на версии — у прежнего аккаунта; метаданные версий от аккаунта не зависят
        self.version_ids.lock().unwrap().clear();
        self.chosen_versions.lock().unwrap().clear();
        *self.phone_taken.lock().unwrap() = None;
        *self.sweep.lock().unwrap() = None;
        self.screen_extra.lock().unwrap().clear();
        *self.phone_match.lock().unwrap() = None;
    }

    /// «Проверить весь каталог» идёт для нынешнего Apple ID.
    fn sweeping(&self) -> bool {
        *self.sweep.lock().unwrap() == Some(self.account_epoch.load(Ordering::SeqCst))
    }

    async fn catalog_ids(&self) -> Vec<i64> {
        self.catalog
            .read()
            .await
            .iter()
            .map(|r| r.track_id)
            .collect()
    }

    /// Событие `catalog_check`: «проверено N из M» по кэшу Apple ID `email`.
    async fn emit_sweep<R: Runtime>(&self, app: &AppHandle<R>, email: Option<&str>, running: bool) {
        let entries = email
            .map(|e| self.owned_cache.entries(e))
            .unwrap_or_default();
        let (checked, total) =
            owned_cache::sweep_progress(&self.catalog_ids().await, &entries, owned_cache::now());
        let _ = app.emit(
            "catalog_check",
            SweepDto {
                checked,
                total,
                running,
            },
        );
    }

    /// Проверка всего каталога кончилась (или её остановили): больше не идёт, событие с итогом —
    /// если она шла или её очередь доработала эта проверка (`force`).
    async fn end_sweep<R: Runtime>(&self, app: &AppHandle<R>, email: Option<&str>, force: bool) {
        let was = self.sweep.lock().unwrap().take().is_some();
        if was || force {
            self.emit_sweep(app, email, false).await;
        }
    }

    /// Смена аккаунта: убрать ждущие задания (`Saved` и `Queued`, которые очередь ещё не взяла;
    /// идущую установку не трогаем) и итог прошлого запуска. Возвращает убранные trackId.
    fn drop_waiting(&self) -> Vec<i64> {
        // до сброса: убранные задания Apple ID остаются в файле до возвращения в него
        let before = self.live_pending();
        let gone = {
            // под замком заданий: `take_waiting` не переведёт `Saved` в очередь между шагами
            let mut jobs = self.jobs.lock().unwrap();
            let queue_dropped = self.queue.drop_pending();
            drop_pending(&mut jobs, &queue_dropped)
        };
        let (mut names, mut fs, mut dl) = (
            self.names.lock().unwrap(),
            self.from_saved.lock().unwrap(),
            self.downloads.lock().unwrap(),
        );
        let mut only = self.download_only.lock().unwrap();
        let mut chosen = self.chosen_versions.lock().unwrap();
        for id in &gone {
            chosen.remove(id);
            names.remove(id);
            fs.remove(id);
            dl.remove(id);
            only.remove(id);
        }
        drop((names, fs, dl, only, chosen));
        {
            let mut meta = self.job_meta.lock().unwrap();
            let mut owners = self.job_owners.lock().unwrap();
            for id in &gone {
                meta.remove(id);
                owners.remove(id);
            }
        }
        *self.run.lock().unwrap() = None;
        if let Some(before) = before {
            self.pending.release(
                before
                    .into_iter()
                    .filter(|j| gone.contains(&j.track_id))
                    .collect(),
            );
        }
        self.sync_pending();
        gone
    }

    /// Общая защита выхода/смены/forget текущего Apple ID. Второй факт закрывает окно после
    /// синхронного `Queued`, но до `Queue::send`.
    fn ensure_no_account_download(&self) -> Result<(), AppError> {
        let queued = downloads_running(&self.jobs.lock().unwrap(), &self.downloads.lock().unwrap());
        if self.queue.has_account_download() || queued {
            return Err(AppError::DownloadsRunning);
        }
        Ok(())
    }

    /// Смена входа ipatool на `target` разрешена? Не во время скачивания по аккаунту.
    fn may_switch(&self, target: &str) -> Result<(), AppError> {
        let current = self.current_email();
        let same = current.as_deref().is_some_and(|c| same_id(c, target));
        if !same && self.queue.has_account_download() {
            return Err(AppError::DownloadsRunning);
        }
        let jobs = self.jobs.lock().unwrap();
        switch_guard(
            current.as_deref(),
            target,
            &jobs,
            &self.downloads.lock().unwrap(),
        )
    }

    /// Задания `ids` ставятся на скачивание.
    fn mark_downloads(&self, ids: impl IntoIterator<Item = i64>) {
        self.downloads.lock().unwrap().extend(ids);
    }

    fn current_email(&self) -> Option<String> {
        self.account
            .lock()
            .unwrap()
            .as_ref()
            .map(|a| a.email.clone())
    }

    fn normalized_email(email: Option<&str>) -> Option<String> {
        email.map(crate::accounts::key).filter(|e| !e.is_empty())
    }

    /// Адрес и эпоха из одного снимка: каждая смена эпохи держит замок аккаунта.
    fn account_identity(&self) -> (Option<String>, u64) {
        let account = self.account.lock().unwrap();
        let epoch = self.account_epoch.load(Ordering::SeqCst);
        (
            Self::normalized_email(account.as_ref().map(|a| a.email.as_str())),
            epoch,
        )
    }

    fn account_is_current(&self, email: Option<&str>, epoch: u64) -> bool {
        let account = self.account.lock().unwrap();
        self.account_epoch.load(Ordering::SeqCst) == epoch
            && Self::normalized_email(account.as_ref().map(|a| a.email.as_str())).as_deref()
                == email
    }

    /// Identity и tombstone generation одной операции записи owned-cache. Повторный identity snapshot
    /// не даёт захватить новое поколение с прежним аккаунтом посреди forget/sign-out.
    fn owned_write_context(&self) -> (Option<String>, u64, u64) {
        loop {
            let identity = self.account_identity();
            let generation = identity
                .0
                .as_deref()
                .map(|e| self.owned_cache.generation(e))
                .unwrap_or(0);
            if self.account_identity() == identity {
                return (identity.0, identity.1, generation);
            }
        }
    }

    /// Поздняя история не добавляет строки прежнего аккаунта на текущий «Выбор».
    fn extend_screen_extra_if_current(
        &self,
        email: Option<&str>,
        epoch: u64,
        ids: impl IntoIterator<Item = i64>,
    ) -> bool {
        // Порядок совпадает с `set_account`: account → screen_extra.
        let account = self.account.lock().unwrap();
        let mut extra = self.screen_extra.lock().unwrap();
        if self.account_epoch.load(Ordering::SeqCst) != epoch
            || Self::normalized_email(account.as_ref().map(|a| a.email.as_str())).as_deref()
                != email
        {
            return false;
        }
        extra.extend(ids);
        true
    }

    /// `phone_match` для подстановки адреса публикуется только в исходной эпохе аккаунта.
    fn publish_phone_match(&self, udid: String, m: AccountMatch, checked_for: &str, epoch: u64) {
        // Порядок совпадает со сменой/очисткой аккаунта: account → phone_match.
        let account = self.account.lock().unwrap();
        let mut published = self.phone_match.lock().unwrap();
        let current =
            Self::normalized_email(account.as_ref().map(|a| a.email.as_str())).unwrap_or_default();
        if self.account_epoch.load(Ordering::SeqCst) == epoch && current == checked_for {
            *published = Some((udid, m));
        }
    }

    /// Выбранный человеком телефон (`choose_phone`); итог — куда теперь ставим.
    async fn choose<R: Runtime>(&self, app: &AppHandle<R>, udid: String) -> Option<String> {
        let target = {
            let mut p = self.phones.lock().unwrap();
            p.chosen = Some(udid);
            resolve_target(&p.last, p.chosen.as_deref())
        };
        self.apply_target(app, target.clone()).await;
        target
    }

    /// Аккаунт программы и его папка в «Мои приложения». Без папки копии выключены.
    /// Другой Apple ID — права и версии прежнего забываются; права нового — сразу из кэша.
    fn set_account(&self, acc: Option<Account>) {
        if let Err(e) = self
            .library
            .set_account(acc.as_ref().map(|a| a.email.as_str()))
        {
            log_err("library account", &e);
        }
        let mut cur = self.account.lock().unwrap();
        let after = acc.as_ref().map(|a| a.email.as_str());
        if !owned_cache::same_account(cur.as_ref().map(|a| a.email.as_str()), after) {
            self.clear_account_caches_locked();
        }
        if let Some(email) = after {
            // под замком аккаунта: другая смена не вклинится
            self.apply_cached(
                &self.owned_cache.entries(email),
                self.account_epoch.load(Ordering::SeqCst),
            );
        }
        *cur = acc;
    }

    /// Ответы кэша — в права и версии, не поверх полученных в этом запуске. Эпоха сверяется под
    /// замком прав: `clear_account_caches` меняет её раньше, чем чистит их.
    fn apply_cached(&self, entries: &HashMap<i64, Entry>, epoch: u64) {
        let (mut owned, mut latest) = (self.owned.lock().unwrap(), self.latest.lock().unwrap());
        if self.account_epoch.load(Ordering::SeqCst) != epoch {
            return;
        }
        for (id, e) in entries {
            owned.entry(*id).or_insert(e.owned);
            if let Some(v) = &e.version {
                latest.entry(*id).or_insert_with(|| v.clone());
            }
        }
    }

    /// Права из покупок: в память и в кэш Apple ID `email` (тот, при котором их загружали).
    /// Apple ID сменился (`epoch`) — ничего не пишем.
    fn apply_bought(
        &self,
        email: Option<&str>,
        answers: &[(i64, Entry)],
        epoch: u64,
        cache_generation: u64,
    ) {
        {
            let (mut owned, mut latest) = (self.owned.lock().unwrap(), self.latest.lock().unwrap());
            if self.account_epoch.load(Ordering::SeqCst) != epoch {
                return;
            }
            for (id, e) in answers {
                owned.insert(*id, true);
                if let Some(v) = &e.version {
                    latest.entry(*id).or_insert_with(|| v.clone());
                }
            }
        }
        if let Some(e) = email {
            self.owned_cache.put_if(
                e,
                answers.iter().cloned(),
                owned_cache::now(),
                cache_generation,
            );
        }
    }

    /// trackId строк на «Выборе» (`screen_ids`).
    async fn on_screen(&self) -> HashSet<i64> {
        let catalog: Vec<i64> = self
            .catalog
            .read()
            .await
            .iter()
            .map(|r| r.track_id)
            .collect();
        let taken = self.phone_taken.lock().unwrap().clone();
        let phones = self.phone_lists.lock().unwrap().clone();
        let store = self.store_ids.lock().unwrap().clone();
        let extra = self.screen_extra.lock().unwrap().clone();
        screen_ids(&catalog, taken.as_ref(), &phones, &store, &extra)
    }

    fn emit_job<R: Runtime>(&self, app: &AppHandle<R>, track_id: i64, state: &JobState) {
        let from_saved = self.from_saved.lock().unwrap().get(&track_id).cloned();
        let _ = app.emit(
            "job",
            JobEvent {
                track_id,
                state: job_dto(state),
                from_saved,
            },
        );
    }

    fn record<R: Runtime>(&self, app: &AppHandle<R>, track_id: i64, state: JobState) {
        track_download(&mut self.downloads.lock().unwrap(), track_id, &state);
        let only = self.download_only.lock().unwrap().contains(&track_id);
        if let JobState::Failed { error, saved: None } = &state {
            log_err(&format!("job {track_id}"), error);
            // «Только скачать» старую копию на телефон не ставит: пусть будет видна ошибка;
            // выбранная версия — тоже: копия может быть той самой, которая не запускается
            let chosen = self.chosen_versions.lock().unwrap().contains_key(&track_id);
            if let Some((path, version)) =
                fallback_copy(error, track_id, &self.library.list()).filter(|_| !only && !chosen)
            {
                crate::log::write(
                    &format!("job {track_id}"),
                    &format!("скачать не вышло, ставим сохранённую копию {version}"),
                );
                self.from_saved.lock().unwrap().insert(track_id, version);
                self.install_copy(app, track_id, path);
                return;
            }
        } else if let JobState::Failed { error, .. } = &state {
            log_err(&format!("job {track_id}"), error);
        }
        self.emit_job(app, track_id, &state);
        self.jobs.lock().unwrap().insert(track_id, state);
        self.sync_pending();
    }

    /// Ставит готовую ipa: сразу, если телефон выбран, иначе ждёт его в `Saved` (`apply_target`).
    fn install_copy<R: Runtime>(&self, app: &AppHandle<R>, track_id: i64, path: PathBuf) {
        if self.pinned().contains_key(&track_id) {
            self.install_saved_job(app, track_id, path);
        } else if self.phones.lock().unwrap().target.is_some() {
            self.record(app, track_id, JobState::Queued);
            self.queue.install_saved(track_id, path);
        } else {
            self.record(app, track_id, JobState::Saved { path });
        }
    }

    /// Список версий приложения (кэш на сеанс Apple ID).
    async fn version_ids(&self, track_id: i64) -> Result<Vec<String>, AppError> {
        if let Some(ids) = self.version_ids.lock().unwrap().get(&track_id).cloned() {
            return Ok(ids);
        }
        let epoch = self.account_epoch.load(Ordering::SeqCst);
        let ids = self.session.versions(track_id).await?;
        if self.account_epoch.load(Ordering::SeqCst) == epoch {
            self.version_ids
                .lock()
                .unwrap()
                .insert(track_id, ids.clone());
        }
        Ok(ids)
    }

    /// Метаданные версии: из кэша, иначе один запрос к Apple (без повторов, `version_meta`).
    async fn version_meta(
        &self,
        track_id: i64,
        id: String,
    ) -> Result<crate::ios_compat::VersionMeta, AppError> {
        let key = (track_id, id);
        if let Some(m) = self.version_meta.lock().unwrap().get(&key).cloned() {
            return Ok(m);
        }
        // после 429 — пауза (`MetaGate`): к Apple не идём, отвечаем тем же «подождите»
        if self
            .meta_gate
            .lock()
            .unwrap()
            .wait_left(std::time::Instant::now())
            .is_some()
        {
            return Err(AppError::AppleUnavailable { status: Some(429) });
        }
        let m = match meta_or_blank(self.session.version_meta(track_id, &key.1).await) {
            Ok(m) => m,
            Err(e) => {
                self.meta_gate
                    .lock()
                    .unwrap()
                    .note(&e, std::time::Instant::now());
                return Err(e);
            }
        };
        self.version_meta.lock().unwrap().insert(key, m.clone());
        Ok(m)
    }

    /// Сколько секунд ещё пауза после 429.
    fn meta_wait(&self) -> Option<u64> {
        self.meta_gate
            .lock()
            .unwrap()
            .wait_left(std::time::Instant::now())
    }

    /// Задания `ids` с версиями: выбранная человеком (`chosen_versions`) или последняя.
    fn with_versions(&self, ids: impl IntoIterator<Item = i64>) -> Vec<(i64, Option<String>)> {
        let chosen = self.chosen_versions.lock().unwrap();
        ids.into_iter()
            .map(|id| (id, chosen.get(&id).cloned()))
            .collect()
    }

    /// Новая цель установки. Когда телефон появился, ставятся задания, ждущие в `Saved`.
    async fn apply_target<R: Runtime>(&self, app: &AppHandle<R>, target: Option<String>) {
        // `take_waiting` превращает Saved paths в новые Job::Install под тем же gate.
        let _admission = self.migration_admission.lock().await;
        let changed = {
            let mut p = self.phones.lock().unwrap();
            let changed = p.target != target;
            p.target = target.clone();
            changed
        };
        self.queue.set_target(target.clone());
        if changed && target.is_some() {
            // Выборка и пометка `Queued` под одним замком: параллельный вызов не поставит дважды.
            let only = self.download_only.lock().unwrap().clone();
            let pinned = self.pinned();
            let waiting = take_waiting(
                &mut self.jobs.lock().unwrap(),
                &only,
                &pinned,
                target.as_deref(),
            );
            for (id, path) in waiting {
                self.emit_job(app, id, &JobState::Queued);
                // продолженное взято только для своего телефона — он и есть цель
                self.queue.install_saved(id, path);
            }
        }
    }
}

/// Создаёт состояние и запускает фоновые задачи: пересылку событий очереди, опрос телефонов,
/// обновление каталога.
pub fn setup<R: Runtime>(app: &AppHandle<R>) {
    let state = tauri::async_runtime::block_on(async { AppState::new(app) });
    let mut rx = state.queue.subscribe();
    app.manage(state);

    // Стартовая миграция использует тот же gate и видит queue/jobs, если admission уже начался.
    // Большие файлы переносятся в blocking task, не в потоке интерфейса.
    let h = app.clone();
    tauri::async_runtime::spawn(async move {
        h.state::<AppState>().migrate().await;
    });

    let h = app.clone();
    tauri::async_runtime::spawn(async move {
        use tokio::sync::broadcast::error::RecvError;
        loop {
            match rx.recv().await {
                Ok((id, job_state)) => {
                    let state = h.state::<AppState>();
                    // `record` может выбрать fallback_copy и сразу зарегистрировать его install.
                    let _admission = state.migration_admission.lock().await;
                    state.record(&h, id, job_state);
                }
                // Пропущены лишь промежуточные события прогресса; итог придёт следом.
                Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => break,
            }
        }
    });

    let h = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            let _ = poll_phones(&h).await;
            tokio::time::sleep(PHONE_POLL).await;
        }
    });

    let h = app.clone();
    tauri::async_runtime::spawn(async move { refresh(&h).await });
}

async fn poll_phones<R: Runtime>(app: &AppHandle<R>) -> Result<Vec<PhoneDto>, UiError> {
    let st = app.state::<AppState>();
    let probe = should_probe(&st.jobs.lock().unwrap());
    // Во время установки lockdown не трогаем: прошлый список остаётся в силе.
    let outcome = if probe {
        Some(st.hub.list().await)
    } else {
        None
    };
    let (phones, chosen, error) = {
        let mut p = st.phones.lock().unwrap();
        let mut error = None;
        if let Some(res) = outcome {
            let o = after_poll(&p.last, p.failures, res);
            (p.last, p.failures, error) = (o.phones, o.failures, o.error);
        }
        (p.last.clone(), p.chosen.clone(), error)
    };
    let target = resolve_target(&phones, chosen.as_deref());
    // iOS телефонов — очереди: копия, которой нужна iOS новее, не ставится
    st.queue.set_phone_versions(
        phones
            .iter()
            .map(|p| (p.udid.clone(), p.ios_version.clone()))
            .collect(),
    );
    st.apply_target(app, target.clone()).await;
    let dtos = phone_dtos(&phones, target.as_deref());
    let error = error.map(|e| ui("phones", e));
    let _ = app.emit(
        "phones",
        PhonesEvent {
            phones: dtos.clone(),
            error: error.clone(),
        },
    );
    match error {
        Some(e) => Err(e),
        None => Ok(dtos),
    }
}

/// Свежий каталог; записи, ставшие доступными с прежнего (`releases::new_releases`), — сигнал:
/// уведомление о тех, о ком ещё не говорили, и событие `new_releases` (trackId с бейджем «Новое»).
async fn refresh<R: Runtime>(app: &AppHandle<R>) {
    let st = app.state::<AppState>();
    let before = cached_catalog(&st.catalog_cache).await;
    let apps = fetch_catalog(st.fetch.as_ref(), &st.catalog_cache).await;
    let now = owned_cache::now();
    // без годного прежнего кэша — тихая точка отсчёта: запомнить, не говорить
    // первый раз после обновления программы — тихо: в каталог могли влить старые выпуски
    let version = app.package_info().version.to_string();
    let upgraded = st.notified.upgraded(&version);
    let notice = match crate::releases::quiet_after_upgrade(
        crate::releases::signal(before.as_deref(), &apps),
        upgraded,
    ) {
        crate::releases::Signal::Notify(new) => {
            let fresh = st.notified.record(&new, now);
            crate::releases::notice(&crate::releases::names(&fresh, &apps)).map(|n| (n, fresh))
        }
        crate::releases::Signal::Baseline(ids) => {
            st.notified.record(&ids, crate::releases::BASELINE_AT);
            None
        }
    };
    if upgraded {
        st.notified.set_version(&version);
    }
    *st.catalog.write().await = apps;
    if let Some(((title, body), fresh)) = notice {
        crate::log::write("new releases", &format!("{fresh:?}"));
        notify(app, title, body);
        let _ = app.emit("new_releases", st.notified.badges(now));
    }
}

/// Системное уведомление. Разрешения нет или не вышло — только запись в журнал: бейдж «Новое»
/// на плитке остаётся.
fn notify<R: Runtime>(app: &AppHandle<R>, title: String, body: String) {
    use tauri_plugin_notification::{NotificationExt, PermissionState};
    let n = app.notification();
    let granted = matches!(n.permission_state(), Ok(PermissionState::Granted))
        || matches!(n.request_permission(), Ok(PermissionState::Granted));
    if !granted {
        crate::log::write("notify", "permission denied");
        return;
    }
    if let Err(e) = n.builder().title(title).body(body).show() {
        crate::log::write("notify", &format!("{e}"));
    }
}

/// Owned auth guard захвачен самой blocking closure: даже после KeychainWaiting он живёт до её
/// фактического выхода. Следующий login/use/switch/forget не пересечётся с поздним save.
async fn post_login_save_hinted(
    session: Arc<Session>,
    sessions: Arc<Sessions>,
    email: String,
    turn: tokio::sync::OwnedMutexGuard<()>,
    on_slow: &(dyn Fn() + Send + Sync),
) -> Result<(), AppError> {
    match session
        .exclusive_cancelable(
            move |cancel| {
                let _turn = turn;
                sessions.save_unless(&email, cancel)
            },
            on_slow,
        )
        .await
    {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(err)) => {
            crate::log::write("save session", &err);
            Err(AppError::SaveSessionFailed)
        }
        Err(e) => Err(e),
    }
}

#[cfg(test)]
async fn post_login_save(
    session: Arc<Session>,
    sessions: Arc<Sessions>,
    email: String,
    turn: tokio::sync::OwnedMutexGuard<()>,
) -> Result<(), AppError> {
    post_login_save_hinted(session, sessions, email, turn, &|| {}).await
}

// Пароль приходит только сюда и уходит в ipatool один раз. Аргументы команд нигде не логируются.
// Шаги входа пишутся в журнал (адрес маской): следующее зависание будет видно, на каком шаге.
#[tauri::command]
pub async fn login(
    app: AppHandle,
    state: State<'_, AppState>,
    email: String,
    password: String,
    code: Option<String>,
    skip_save: Option<bool>,
) -> Result<LoginDto, UiError> {
    let email = email.trim().to_string();
    let auth_turn = state.auth_ops.clone().lock_owned().await;
    let who = crate::device::mask_email(&email);
    crate::log::write(
        "login",
        &format!(
            "{who}: start{}",
            if code.is_some() { " with code" } else { "" }
        ),
    );
    // Вход ipatool сейчас перезапишется: прежний аккаунт сохраняем снимком, чтобы вернуться без пароля.
    let before = state.current_email();
    state.may_switch(&email).map_err(|e| ui("login", e))?;
    if before.is_some() {
        crate::log::write("login", &format!("{who}: saving previous session"));
    }
    // окно разрешения macOS: подсказка на экране, ожидание идёт дальше
    let hint = keychain_hint(&app);
    let prepared = crate::accounts::prepare_login(
        &state.session,
        &state.sessions,
        before.as_deref(),
        &email,
        skip_save.unwrap_or(false),
        &|| hint.on_slow(),
    )
    .await;
    hint.done();
    prepared.map_err(|e| ui("login", e))?;
    crate::log::write("login", &format!("{who}: asking Apple"));
    // `password` уходит из памяти вместе с аргументами по выходу из функции (без затирания).
    let acc = state
        .session
        .login(&email, &password, normalize_code(code))
        .await
        .map_err(|e| ui("login", e))?;
    crate::log::write("login", &format!("{who}: signed in"));
    if let Err(e) = state.sessions.remember(&acc.email) {
        crate::log::write("accounts index", &e);
    }
    // Снимок нового входа — в фоне: окно разрешения macOS не держит экран на «Входим…».
    // Первое чтение записи ipatool этой программой — тут: окно macOS вероятнее всего здесь,
    // поэтому подсказка та же, что перед входом (на «Выборе» видна в боковой панели).
    let (session, sessions, saved_email, h) = (
        state.session.clone(),
        state.sessions.clone(),
        acc.email.clone(),
        app.clone(),
    );
    tauri::async_runtime::spawn(async move {
        let hint = keychain_hint(&h);
        let r = post_login_save_hinted(session, sessions, saved_email, auth_turn, &|| {
            hint.on_slow()
        })
        .await;
        hint.done();
        if let Err(e) = r {
            log_err("login: save new session", &e);
        }
    });
    // другой Apple ID: как при `use_account` — права, версии и ждущие задания прошлого не годятся
    let dropped = if account_changed(before.as_deref(), Some(&acc.email)) {
        state.clear_account_caches();
        state.drop_waiting()
    } else {
        vec![]
    };
    state.migrate().await;
    state.set_account(Some(acc.clone()));
    Ok(LoginDto {
        account: acc,
        dropped,
    })
}

/// Итог `login`: аккаунт (поля `email`, `name` в корне) и trackId убранных заданий.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LoginDto {
    #[serde(flatten)]
    pub account: Account,
    pub dropped: Vec<i64>,
}

#[tauri::command]
pub async fn session_info(state: State<'_, AppState>) -> Result<Option<Account>, ()> {
    let _auth_turn = state.auth_ops.lock().await;
    let acc = match state.session.info().await {
        Ok(a) => a,
        Err(e) => {
            log_err("session_info", &e);
            None
        }
    };
    // «Забытый» Apple ID молча не подхватываем: до явного входа программа без входа
    let acc = acc.filter(|a| !state.sessions.is_forgotten(&a.email));
    if let Some(a) = &acc
        && let Err(e) = state.sessions.remember(&a.email)
    {
        crate::log::write("accounts index", &e);
    }
    state.set_account(acc.clone());
    Ok(acc)
}

#[tauri::command]
pub async fn logout(state: State<'_, AppState>) -> Result<(), UiError> {
    let _auth_turn = state.auth_ops.clone().lock_owned().await;
    // выход посреди скачивания: следующие задания упали бы «Вы не вошли»
    state
        .ensure_no_account_download()
        .map_err(|e| ui("logout", e))?;
    let email = state.current_email();
    state.sign_out().await.map_err(|e| ui("logout", e))?;
    // вышел сам — ответы этого Apple ID на диске больше не храним
    if let Some(e) = email {
        state.owned_cache.forget(&e);
    }
    Ok(())
}

/// Итог `switch_account`: адрес телефона для поля входа (если он известен и другой) и trackId
/// убранных заданий — интерфейс убирает только их.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SwitchDto {
    pub prefill: Option<String>,
    pub dropped: Vec<i64>,
}

/// «Войти в Apple ID этого iPhone»: выход, сброс ждущих заданий (`Saved` и `Queued`, которые
/// очередь ещё не взяла; идущую установку не трогаем), прав, версий и итога прошлого запуска.
/// Адрес не логируется.
#[tauri::command]
pub async fn switch_account<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, AppState>,
) -> Result<SwitchDto, UiError> {
    let _auth_turn = state.auth_ops.clone().lock_owned().await;
    // выход из ipatool посреди скачивания: скачивание осталось бы без входа
    state
        .ensure_no_account_download()
        .map_err(|e| ui("switch_account", e))?;
    let prefill = {
        let target = state.phones.lock().unwrap().target.clone();
        let m = state.phone_match.lock().unwrap();
        login_prefill(
            m.as_ref()
                .filter(|(u, _)| Some(u) == target.as_ref())
                .map(|(_, m)| m),
        )
    };
    let gone = state.drop_waiting();
    // Прежний вход остаётся в списке «Apple ID» снимком (не вышло — «нужен вход»).
    if let Some(cur) = state.current_email() {
        let hint = keychain_hint(&app);
        let r =
            crate::accounts::save_current_hinted(&state.session, &state.sessions, &cur, &|| {
                hint.on_slow()
            })
            .await;
        hint.done();
        if let Err(e) = r {
            log_err("switch_account: save session", &e);
            if let Err(index_error) = state.sessions.mark_unsaved(&cur) {
                crate::log::write("accounts index", &index_error);
            }
        }
    }
    // Не вышло выйти — всё равно ведём на вход: новый вход заменит сессию.
    if let Err(e) = state.sign_out().await {
        log_err("switch_account", &e);
    }
    state.set_account(None);
    Ok(SwitchDto {
        prefill,
        dropped: gone,
    })
}

/// Свежий каталог с GitHub (кэш, затем вшитая копия). Вызывается и сам при запуске.
#[tauri::command]
pub async fn refresh_catalog(app: AppHandle) -> Result<(), ()> {
    refresh(&app).await;
    Ok(())
}

/// trackId записей каталога с бейджем «Новое» (`releases::badge_ids`).
#[tauri::command]
pub fn release_badges(state: State<'_, AppState>) -> Vec<i64> {
    state.notified.badges(owned_cache::now())
}

/// «Открыть в App Store»: страница приложения в браузере (лицензию человек берёт сам, покупки
/// программа не делает). Адрес строит и проверяет Rust (`store_url`, `is_store_url`).
#[tauri::command]
pub fn open_in_store(app: AppHandle, track_id: i64) -> Result<(), UiError> {
    use tauri_plugin_opener::OpenerExt;
    let url = store_url(track_id);
    if !is_store_url(&url) {
        return Err(ui(
            "open_in_store",
            AppError::Unknown {
                detail: "store url rejected".into(),
            },
        ));
    }
    app.opener().open_url(url, None::<&str>).map_err(|e| {
        ui(
            "open_in_store",
            AppError::Unknown {
                detail: format!("open url: {e}"),
            },
        )
    })
}

/// Каталог и сохранённые копии — сразу, без обращения к Apple. Покупки догружает `load_purchases`.
#[tauri::command]
pub async fn load_catalog_rows(state: State<'_, AppState>) -> Result<RowsDto, ()> {
    let (email, epoch) = state.account_identity();
    if let Some(ref e) = email {
        state.apply_cached(&state.owned_cache.entries(e), epoch);
    }
    // найденное в истории покупок прошлыми заходами — снова на «Выборе», и повторный заход не посчитает его новым
    let found = email
        .as_deref()
        .map(|e| state.history_store.found(e))
        .unwrap_or_default();
    state
        .screen_extra
        .lock()
        .unwrap()
        .extend(found.iter().map(|f| f.id));
    Ok(state
        .with_ctx(|ctx| with_history(catalog_rows(ctx), &found, ctx, None))
        .await)
}

/// Последний await цепочки уже прошёл: проверка и sync emit — одна account critical section.
/// Переход либо ждёт и получает событие до invalidation, либо делает эту A-цепочку недействительной.
fn emit_purchases_if_current<R: Runtime>(
    app: &AppHandle<R>,
    state: &AppState,
    generation: u64,
    epoch: u64,
    email: Option<&str>,
    rows: RowsDto,
) -> bool {
    let account = state.account.lock().unwrap();
    let identity_now = AppState::normalized_email(account.as_ref().map(|a| a.email.as_str()));
    if state.purchases_gen.load(Ordering::SeqCst) != generation
        || state.account_epoch.load(Ordering::SeqCst) != epoch
        || identity_now.as_deref() != email
    {
        return false;
    }
    let _ = app.emit("purchases", rows);
    true
}

/// Покупки в фоне: `purchases_progress` после каждой страницы, в конце `purchases` (весь список).
/// Если покупки не загрузились, в `purchases` каталог, копии и `purchases_error`.
#[tauri::command]
pub async fn load_purchases<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, AppState>,
) -> Result<(), ()> {
    let generation = state.purchases_gen.fetch_add(1, Ordering::SeqCst) + 1;
    tauri::async_runtime::spawn(async move {
        let st = app.state::<AppState>();
        let (email, epoch, cache_generation) = st.owned_write_context();
        let current = || st.purchases_gen.load(Ordering::SeqCst) == generation;
        let progress = |page: u32, total: u32| {
            if current() {
                let _ = app.emit(
                    "purchases_progress",
                    PurchasesProgress {
                        page,
                        pages: purchase_pages(total),
                    },
                );
            }
        };
        let result = st.session.all_purchases(&progress, &current).await;
        if !current() {
            return; // устаревшая цепочка: её итог никому не нужен
        }
        let (rows, commit) = match result {
            Ok(purchases) => {
                // Всё account-scoped остаётся локальным до последнего await и проверки identity.
                let answers = owned_cache::from_purchases(&purchases, owned_cache::now());
                // одним Lookup и покупки, и кандидаты «С этого iPhone» (нет в каталоге и покупках)
                let mut ids: Vec<i64> = purchases.iter().map(|a| a.id).collect();
                let taken: HashSet<i64> = st
                    .catalog
                    .read()
                    .await
                    .iter()
                    .map(|r| r.track_id)
                    .chain(ids.iter().copied())
                    .collect();
                // источник группы — любой подключённый телефон: кандидаты всех в том же Lookup
                let lists = st.connected_lists().await;
                let mut seen: HashSet<i64> = ids.iter().copied().collect();
                let history_found = email
                    .as_deref()
                    .map(|e| st.history_store.found(e))
                    .unwrap_or_default();
                for (_, apps) in &lists {
                    ids.extend(
                        phone_candidates(apps, &taken)
                            .into_iter()
                            .filter(|id| seen.insert(*id)),
                    );
                }
                for f in &history_found {
                    if seen.insert(f.id) {
                        ids.push(f.id);
                    }
                }
                let present = match st.lookup.present_in(&ids, "ru").await {
                    Ok(p) => Some(p),
                    Err(e) => {
                        log_err("lookup ru", &e);
                        None
                    }
                };
                let udids: Vec<String> = lists.iter().map(|(u, _)| u.clone()).collect();
                let target = st.phones.lock().unwrap().target.clone();
                // без Lookup группы нет, и считать строки по телефонам не по чему: цель или первый
                let default = match &present {
                    Some(p) => default_source(
                        &udids,
                        target.as_deref(),
                        &source_counts(&lists, &taken, &p.ids),
                    ),
                    None => target
                        .filter(|t| udids.contains(t))
                        .or_else(|| udids.first().cloned()),
                };
                let source_current = {
                    let s = st.source.lock().unwrap();
                    resolve_source(s.chosen.as_deref(), &udids, default)
                };
                // Строки помечены локальным источником, который ещё не опубликован в AppState.
                let rows = st
                    .with_ctx_for_source(source_current.clone(), |ctx| {
                        let present_ids = present.as_ref().map(|p| &p.ids);
                        with_history(
                            purchase_rows(ctx, purchases, present_ids),
                            &history_found,
                            ctx,
                            present_ids,
                        )
                    })
                    .await;
                let phone_taken: HashSet<i64> = rows
                    .rows
                    .iter()
                    .filter(|r| r.source != "phone")
                    .map(|r| r.track_id)
                    .collect();
                (rows, Some((answers, present, source_current, phone_taken)))
            }
            Err(e) => {
                // Без покупок список всё равно нужен: каталог и сохранённые копии ставятся и без входа.
                log_err("load_purchases", &e);
                (
                    st.with_ctx(|ctx| rows_without_purchases(ctx, e)).await,
                    None,
                )
            }
        };
        {
            // Каждый epoch bump/cache clear держит этот же замок: stale commit либо
            // отклоняется здесь, либо завершается до перехода и будет им полностью очищен.
            let account = st.account.lock().unwrap();
            let identity_now =
                AppState::normalized_email(account.as_ref().map(|a| a.email.as_str()));
            if !current()
                || st.account_epoch.load(Ordering::SeqCst) != epoch
                || identity_now != email
            {
                return;
            }
            if let Some((answers, present, source_current, phone_taken)) = commit {
                st.apply_bought(email.as_deref(), &answers, epoch, cache_generation);
                if let Some(p) = &present {
                    st.sizes
                        .lock()
                        .unwrap()
                        .extend(p.sizes.iter().map(|(k, v)| (*k, *v)));
                    st.min_os
                        .lock()
                        .unwrap()
                        .extend(p.min_os.iter().map(|(k, v)| (*k, v.clone())));
                }
                st.source.lock().unwrap().current = source_current;
                *st.phone_taken.lock().unwrap() = Some(phone_taken);
            }
        }
        if current() {
            let _ = emit_purchases_if_current(&app, &st, generation, epoch, email.as_deref(), rows);
        }
    });
    Ok(())
}

/// Что стоит на телефоне. Запоминается: по нему строки получают «На iPhone» и состояние.
/// Во время установки телефон не трогаем — отдаём прошлый список.
#[tauri::command]
pub async fn installed_apps(
    state: State<'_, AppState>,
    udid: String,
) -> Result<Vec<InstalledDto>, UiError> {
    state
        .installed_for(&udid)
        .await
        .map_err(|e| ui("installed_apps", e))
}

#[tauri::command]
pub async fn lookup_icon(
    state: State<'_, AppState>,
    bundle_id: String,
) -> Result<Option<i64>, UiError> {
    crate::lookup::bundle_item(state.fetch.as_ref(), &bundle_id)
        .await
        .map_err(|e| ui("lookup_icon", e))
}

#[tauri::command]
pub async fn home_screen_apps(
    state: State<'_, AppState>,
    udid: String,
) -> Result<Vec<crate::device::home_screen::HomeIcon>, UiError> {
    home_screen_apps_inner(&state, &udid)
        .await
        .map_err(|e| ui("home_screen_apps", e))
}

async fn home_screen_apps_inner(
    state: &AppState,
    udid: &str,
) -> Result<Vec<crate::device::home_screen::HomeIcon>, AppError> {
    if !should_probe(&state.jobs.lock().unwrap()) {
        return Err(AppError::DeviceRejected {
            reason: "Дождитесь окончания установки на iPhone.".into(),
        });
    }
    state.hub.home_icons(udid).await
}

/// Чей Apple ID на телефоне против Apple ID программы (по покупателям установленных приложений).
/// Берёт тот же список, что `installed_apps`, и так же не трогает телефон во время установки.
/// Сбой чтения — `Unknown`: интерфейс тогда задаёт прежний вопрос.
#[tauri::command]
pub async fn phone_account(
    state: State<'_, AppState>,
    udid: String,
) -> Result<PhoneAccountDto, ()> {
    Ok(phone_account_inner(&state, udid).await)
}

async fn phone_account_inner(state: &AppState, udid: String) -> PhoneAccountDto {
    let (program, epoch) = state.account_identity();
    let checked_for = program.unwrap_or_default();
    let m = match state.installed_for(&udid).await {
        Ok(apps) => account_match(crate::device::phone_account(&apps).as_deref(), &checked_for),
        Err(e) => {
            log_err("phone_account", &e);
            AccountMatch::Unknown
        }
    };
    state.publish_phone_match(udid, m.clone(), &checked_for, epoch);
    PhoneAccountDto {
        result: account_match_dto(&m),
        checked_for,
    }
}

/// «Телефон-источник»: группа «С этого iPhone» по другому подключённому телефону. Цель установки
/// не меняется. Отдаёт новые строки группы (после загрузки покупок; до неё — ошибка).
#[tauri::command]
pub async fn set_source_phone(
    state: State<'_, AppState>,
    udid: String,
) -> Result<SourceRowsDto, UiError> {
    let udid = copy_device(&state.phones.lock().unwrap().last, &udid)
        .map_err(|e| ui("set_source_phone", e))?;
    let taken = state.phone_taken.lock().unwrap().clone();
    let taken = taken.ok_or_else(|| {
        ui(
            "set_source_phone",
            AppError::Unknown {
                detail: "purchases not loaded".into(),
            },
        )
    })?;
    let apps = state
        .installed_any(&udid)
        .await
        .map_err(|e| ui("set_source_phone", e))?;
    let present = state
        .lookup
        .present_in(&phone_candidates(&apps, &taken), "ru")
        .await
        .map_err(|e| ui("set_source_phone", e))?;
    state
        .sizes
        .lock()
        .unwrap()
        .extend(present.sizes.iter().map(|(k, v)| (*k, *v)));
    state
        .min_os
        .lock()
        .unwrap()
        .extend(present.min_os.iter().map(|(k, v)| (*k, v.clone())));
    {
        let mut s = state.source.lock().unwrap();
        (s.chosen, s.current) = (Some(udid.clone()), Some(udid));
    }
    Ok(state
        .with_ctx(|ctx| source_rows(ctx, &taken, &present.ids))
        .await)
}

/// «Сообщить в каталог»: заполненный issue на GitHub в браузере. Адрес строит и проверяет Rust
/// (`report_url`, `is_report_url`): разрешения opener у интерфейса не расширяются.
#[tauri::command]
pub fn report_to_catalog(
    app: AppHandle,
    track_id: i64,
    name: String,
    version: String,
    bundle_id: String,
) -> Result<(), UiError> {
    use tauri_plugin_opener::OpenerExt;
    let url = report_url(track_id, &name, &version, &bundle_id);
    if !is_report_url(&url) {
        return Err(ui(
            "report_to_catalog",
            AppError::Unknown {
                detail: "report url rejected".into(),
            },
        ));
    }
    app.opener().open_url(url, None::<&str>).map_err(|e| {
        ui(
            "report_to_catalog",
            AppError::Unknown {
                detail: format!("open url: {e}"),
            },
        )
    })
}

/// Перетаскивание в окно (`WindowEvent::DragDrop`): файлы разбирает `dropped` в фоне, итог —
/// событием `dropped` (`DropDto`). Пути в журнал не пишутся: в них имя пользователя.
pub fn on_drop<R: Runtime>(app: &AppHandle<R>, paths: Vec<PathBuf>) {
    let h = app.clone();
    tauri::async_runtime::spawn(async move {
        let lib = h.state::<AppState>().library.clone();
        let (n, no_files) = (paths.len(), paths.is_empty());
        let out =
            tauri::async_runtime::spawn_blocking(move || crate::dropped::handle(&lib, &paths))
                .await
                .unwrap_or_else(|e| crate::dropped::Outcome {
                    errors: vec![AppError::Unknown {
                        detail: format!("drop: {e}"),
                    }],
                    ..Default::default()
                });
        for e in &out.errors {
            log_err("drop", e);
        }
        crate::log::write(
            "drop",
            &format!(
                "{n} files: {} copies, {} ids",
                out.copies.len(),
                out.ids.len()
            ),
        );
        let _ = h.emit("dropped", drop_dto(out, no_files));
    });
}

/// Номера приложений из вставленного текста (`app_link::ids_in_text`): несколько ссылок сразу
/// в поле «Добавить по ссылке».
#[tauri::command]
pub fn links_in_text(text: String) -> Vec<i64> {
    crate::app_link::ids_in_text(&text)
}

/// «Продолжить без iPhone»: строки без колонки «На iPhone».
#[tauri::command]
pub fn clear_installed(state: State<'_, AppState>) {
    *state.installed.lock().unwrap() = None;
}

/// Права и последняя версия по одной записи (~2–4 с каждая) в фоне; итоги приходят событиями
/// `owned`. Пустой список без `recheck` просто останавливает идущую проверку. Ответы из кэша —
/// сразу, устаревшие ответы строк «Выбора» перепроверяются в конце; видимые строки
/// (`owned_visible`) — первыми. ipatool — по одному.
#[tauri::command]
pub async fn check_owned<R: Runtime>(
    app: AppHandle<R>,
    track_ids: Vec<i64>,
    recheck: Option<bool>,
) -> Result<(), ()> {
    let recheck = recheck.unwrap_or(false);
    if track_ids.is_empty() && !recheck {
        // «стоп» (уход с «Выбора»): и проверка всего каталога тоже
        let st = app.state::<AppState>();
        st.end_sweep(&app, st.current_email().as_deref(), false)
            .await;
    }
    run_checks(app, track_ids, recheck).await;
    Ok(())
}

/// «Проверить весь каталог»: все записи каталога без свежего ответа — в очередь проверок с самым
/// низким приоритетом (видимые всё равно первыми, свежие ответы кэша не переспрашиваются).
/// `track_ids` — что интерфейс ещё ждёт: новая очередь заменяет прежнюю. Прогресс — событие
/// `catalog_check`; следующие `check_owned` проверку не прерывают, «стоп» и смена Apple ID — да.
#[tauri::command]
pub async fn check_catalog(
    app: AppHandle,
    state: State<'_, AppState>,
    track_ids: Vec<i64>,
) -> Result<SweepDto, UiError> {
    // эпоха — до адреса: смена Apple ID между ними оставит проверку за прежним, то есть неактивной
    let epoch = state.account_epoch.load(Ordering::SeqCst);
    let email = state
        .current_email()
        .ok_or_else(|| ui("check_catalog", AppError::NotLoggedIn))?;
    let entries = state.owned_cache.entries(&email);
    let (checked, total) =
        owned_cache::sweep_progress(&state.catalog_ids().await, &entries, owned_cache::now());
    let running = checked < total;
    if running {
        *state.sweep.lock().unwrap() = Some(epoch);
    }
    run_checks(app.clone(), track_ids, true).await;
    Ok(SweepDto {
        checked,
        total,
        running,
    })
}

/// Новая очередь проверок вместо прежней. `recheck` — дописать устаревшие ответы строк «Выбора».
async fn run_checks<R: Runtime>(app: AppHandle<R>, track_ids: Vec<i64>, recheck: bool) {
    let st = app.state::<AppState>();
    let generation = st.owned_gen.fetch_add(1, Ordering::SeqCst) + 1;
    let (email, epoch, cache_generation) = st.owned_write_context();
    let entries = email
        .as_deref()
        .map(|e| st.owned_cache.entries(e))
        .unwrap_or_default();
    let now = owned_cache::now();
    let stale = if recheck {
        owned_cache::stale_ids(&entries, &st.on_screen().await, now)
    } else {
        vec![]
    };
    let plan = owned_cache::plan(&track_ids, &entries, &stale, now);
    // «весь каталог» — отдельной очередью после заказанных и перепроверок
    let sweeping = st.sweeping();
    let mut bulk = if sweeping {
        owned_cache::sweep_queue(&st.catalog_ids().await, &entries, &plan.check, now)
    } else {
        vec![]
    };
    let current = move |st: &AppState| {
        st.owned_gen.load(Ordering::SeqCst) == generation
            && st.account_epoch.load(Ordering::SeqCst) == epoch
    };
    // ответы кэша — без ipatool, сразу
    st.apply_cached(&plan.cached.iter().cloned().collect(), epoch);
    for (id, e) in &plan.cached {
        let ev = st
            .with_ctx(|ctx| owned_event(*id, &e.as_result(), ctx))
            .await;
        if current(&st) {
            let _ = app.emit("owned", ev);
        }
    }
    let mut queue = plan.check;
    let h = app.clone();
    tauri::async_runtime::spawn(async move {
        let st = h.state::<AppState>();
        loop {
            if !current(&st) {
                return;
            }
            let pick = owned_cache::next_pick(&queue, &bulk, &st.visible.lock().unwrap());
            let (id, stale) = match pick {
                Some(owned_cache::Pick::Main(i)) => queue.remove(i),
                Some(owned_cache::Pick::Sweep(i)) => bulk.remove(i),
                None => {
                    // новая проверка уже идёт — она и доведёт «весь каталог»
                    if sweeping && current(&st) {
                        st.end_sweep(&h, email.as_deref(), true).await;
                    }
                    return;
                }
            };
            let check_current = || current(&st);
            let r = owned_result(st.session.latest_version_if(id, &check_current).await);
            // ответ (и «Apple больше не отдаёт» — как «нет прав»); сбой — `None`
            let answer = Entry::from_result(&r, owned_cache::now());
            // ответ прежнего Apple ID новому не годится: эпоха — под замком прав
            {
                let mut owned_map = st.owned.lock().unwrap();
                if st.account_epoch.load(Ordering::SeqCst) != epoch {
                    return;
                }
                if let Some(a) = &answer {
                    owned_map.insert(id, a.owned);
                    if let Some(v) = &a.version {
                        st.latest.lock().unwrap().insert(id, v.clone());
                    }
                }
            }
            if let (Some(a), Some(e)) = (&answer, &email) {
                st.owned_cache
                    .put_if(e, [(id, a.clone())], a.checked_at, cache_generation);
            }
            let stop = r.as_ref().err().is_some_and(stops_owned_check);
            if let Err(e) = &r {
                log_err(&format!("owns {id}"), e);
            }
            // перепроверка не вышла — плитка остаётся с ответом из кэша
            if !(stale && answer.is_none()) {
                let ev = st.with_ctx(|ctx| owned_event(id, &r, ctx)).await;
                if current(&st) {
                    let _ = h.emit("owned", ev);
                }
            }
            if stop {
                if sweeping && current(&st) {
                    st.end_sweep(&h, email.as_deref(), true).await;
                }
                return;
            }
            if sweeping && current(&st) {
                st.emit_sweep(&h, email.as_deref(), true).await;
            }
        }
    });
}

/// Строки, видимые при текущем поиске/фильтре: проверка прав берёт их первыми.
#[tauri::command]
pub fn owned_visible(state: State<'_, AppState>, track_ids: Vec<i64>) {
    *state.visible.lock().unwrap() = track_ids.into_iter().collect();
}

/// Сколько id за один вызов `app_icons` берём в работу.
const ICONS_PER_CALL: usize = 1000;

/// Иконки приложений из iTunes Lookup. Спрашивает только то, чего нет в кэше (до `ICONS_PER_CALL` id
/// за вызов); сбой даёт пусто, ошибок наружу нет. «Иконки нет» кэшируется лишь для окончательных ответов;
/// после сбоя 60 с отвечает только из кэша (`cached_icons`): Lookup общий с покупками и поиском.
#[tauri::command]
pub async fn app_icons(
    state: State<'_, AppState>,
    track_ids: Vec<i64>,
) -> Result<HashMap<i64, String>, UiError> {
    let mut seen = HashSet::new();
    let mut ids = track_ids;
    ids.retain(|id| seen.insert(*id));
    ids.truncate(ICONS_PER_CALL);
    Ok(cached_icons(
        state.fetch.as_ref(),
        &state.icons,
        &state.icons_backoff_until,
        &ids,
        std::time::Instant::now(),
    )
    .await)
}

#[derive(Debug, Clone, PartialEq)]
enum SearchTermKind {
    Numeric(String),
    Bundle(String),
    Text(String),
}

fn classify_search_term(raw: &str) -> SearchTermKind {
    let term = raw.trim();
    let numeric = term
        .strip_prefix("id")
        .or_else(|| term.strip_prefix("ID"))
        .or_else(|| term.strip_prefix("Id"))
        .or_else(|| term.strip_prefix("iD"))
        .unwrap_or(term);
    if (6..=12).contains(&numeric.len())
        && !numeric.starts_with('0')
        && numeric.bytes().all(|b| b.is_ascii_digit())
    {
        return SearchTermKind::Numeric(numeric.to_string());
    }
    let bundle = term.contains('.')
        && !term.chars().any(char::is_whitespace)
        && term.split('.').all(|s| {
            !s.is_empty()
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        });
    if bundle {
        return SearchTermKind::Bundle(term.to_string());
    }
    SearchTermKind::Text(term.to_string())
}

/// «В App Store»: поиск по российскому магазину (Search API). Отдаёт строки, которых ещё нет на
/// «Выборе»; права проверяет `check_owned`. Скачивание — по trackId, покупки (`--purchase`) нет.
#[tauri::command]
pub async fn search_store(
    state: State<'_, AppState>,
    term: String,
) -> Result<Vec<RowDto>, UiError> {
    let (found, exact) = match classify_search_term(&term) {
        SearchTermKind::Numeric(id) => (
            crate::lookup::identifier_apps(state.fetch.as_ref(), &id, true)
                .await
                .map_err(|e| ui("search_store", e))?,
            true,
        ),
        SearchTermKind::Bundle(bundle) => {
            let by_bundle = crate::lookup::identifier_apps(state.fetch.as_ref(), &bundle, false)
                .await
                .map_err(|e| ui("search_store", e))?;
            if !by_bundle.is_empty() {
                (by_bundle, true)
            } else {
                // Названия вроде «Maps.me», «Dr.Web», «Mail.ru», «1.1.1.1» похожи на bundleId, но ищутся как текст.
                (
                    relevant(
                        crate::lookup::search(state.fetch.as_ref(), &bundle)
                            .await
                            .map_err(|e| ui("search_store", e))?,
                        &bundle,
                    ),
                    false,
                )
            }
        }
        SearchTermKind::Text(text) => (
            relevant(
                crate::lookup::search(state.fetch.as_ref(), &text)
                    .await
                    .map_err(|e| ui("search_store", e))?,
                &text,
            ),
            false,
        ),
    };
    state
        .sizes
        .lock()
        .unwrap()
        .extend(found.iter().filter_map(|a| Some((a.track_id, a.size?))));
    state.min_os.lock().unwrap().extend(
        found
            .iter()
            .filter_map(|a| Some((a.track_id, a.min_os.clone()?))),
    );
    let screen = state.phone_taken.lock().unwrap().clone();
    let rows = state
        .with_ctx(|ctx| {
            store_rows(
                found,
                &if exact {
                    HashSet::new()
                } else {
                    store_taken(ctx, screen.as_ref())
                },
                ctx,
            )
        })
        .await;
    *state.store_ids.lock().unwrap() = rows.iter().map(|r| r.track_id).collect();
    Ok(rows)
}

#[tauri::command]
pub async fn add_by_link(state: State<'_, AppState>, link: String) -> Result<RowDto, UiError> {
    add_by_link_inner(&state, &link)
        .await
        .map_err(|e| ui("add_by_link", e))
}

async fn add_by_link_inner(state: &AppState, link: &str) -> Result<RowDto, AppError> {
    fn cancelled() -> AppError {
        AppError::Unknown {
            detail: "add by link cancelled".into(),
        }
    }

    let id = crate::app_link::parse_app_link(link).ok_or(AppError::BadLink)?;
    // Ответ и все его следы принадлежат аккаунту, при котором добавление началось.
    let (email, epoch, cache_generation) = state.owned_write_context();
    let current = || state.account_epoch.load(Ordering::SeqCst) == epoch;
    let latest = state.session.latest_version_if(id, &current).await?;
    if !current() {
        return Err(cancelled());
    }

    let now = owned_cache::now();
    {
        // Смена аккаунта сначала поднимает epoch, затем под этими же замками чистит состояние.
        let mut owned = state.owned.lock().unwrap();
        let mut versions = state.latest.lock().unwrap();
        let mut extra = state.screen_extra.lock().unwrap();
        if !current() {
            return Err(cancelled());
        }
        owned.insert(id, true);
        if let Some(v) = &latest {
            versions.insert(id, v.clone());
        }
        extra.insert(id);
    }
    if let Some(email) = email.as_deref() {
        state.owned_cache.put_if(
            email,
            [(
                id,
                Entry {
                    owned: true,
                    checked_at: now,
                    version: latest.clone(),
                    gone: false,
                    gone_gen: 0,
                },
            )],
            now,
            cache_generation,
        );
    }
    if !current() {
        return Err(cancelled());
    }

    let in_catalog = state.catalog.read().await.iter().any(|r| r.track_id == id);
    let looked_up = if in_catalog {
        None
    } else {
        app_name(state.fetch.as_ref(), id).await
    };
    let row = state.with_ctx(|ctx| link_row(id, ctx, looked_up)).await;
    if current() { Ok(row) } else { Err(cancelled()) }
}

/// Ставит выбранное в очередь. Копии из «Мои приложения» ставятся без скачивания.
/// `download_only` («Только скачать»): скачать в «Мои приложения» и не ставить, даже если телефон
/// подключён; готовые копии сразу «Сохранено». `versions` — (trackId, external version id)
/// выбранных «Другая версия…»: скачиваются они, без `--purchase`, как и всё остальное.
#[tauri::command]
pub async fn start<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, AppState>,
    items: Vec<(i64, String)>,
    same_apple_id: bool,
    download_only: Option<bool>,
    versions: Option<Vec<(i64, String)>>,
) -> Result<RunDto, ()> {
    let identity = state.account_identity();
    let needs_owner = items.iter().any(|(id, _)| *id > 0);
    let _auth_turn = state.auth_ops.lock().await;
    if needs_owner
        && (identity.0.is_none() || !state.account_is_current(identity.0.as_deref(), identity.1))
    {
        return Err(());
    }
    let owner = identity.0.map(|email| (email, identity.1));
    let versions: HashMap<i64, String> = versions
        .unwrap_or_default()
        .into_iter()
        .filter(|(_, v)| !v.trim().is_empty())
        .collect();
    Ok(state
        .start_jobs(
            &app,
            items,
            same_apple_id,
            download_only.unwrap_or(false),
            versions,
            StartAdmission {
                pins: &HashMap::new(),
                owner,
            },
        )
        .await)
}

/// Незавершённое задание прошлого запуска для баннера «В прошлый раз не закончили».
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PendingJobDto {
    pub track_id: i64,
    pub name: String,
    pub download_only: bool,
    /// Примерный размер: «осталось ≈ N мин» на «Готово»; `null` — неизвестно.
    pub size_bytes: Option<u64>,
}

fn pending_dto(j: &PendingJob, sizes: &HashMap<i64, u64>) -> PendingJobDto {
    PendingJobDto {
        track_id: j.track_id,
        name: j.name.clone(),
        download_only: j.download_only,
        size_bytes: crate::pending_jobs::size_of(j, sizes),
    }
}

/// Итог «Продолжить»: что поставлено в очередь и данные запуска для «Готово».
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ResumeDto {
    pub jobs: Vec<PendingJobDto>,
    pub run: Option<RunDto>,
}

/// Незавершённые задания прошлого раза у нынешнего Apple ID (кроме уже идущих). Без входа — пусто:
/// задания другого Apple ID без него не продолжаются.
#[tauri::command]
pub fn pending_jobs(state: State<'_, AppState>) -> Vec<PendingJobDto> {
    let Some(email) = state.current_email() else {
        return vec![];
    };
    let sizes = state.sizes.lock().unwrap().clone();
    state
        .pending
        .offered(&email, &state.live_ids())
        .iter()
        .map(|j| pending_dto(j, &sizes))
        .collect()
}

/// «Продолжить» незавершённые: как «Вернуть» с теми же режимом, версией и телефоном (если он
/// подключён). Скачивание начинается заново. Сами задания не начинаются никогда — только так.
#[tauri::command]
pub async fn resume_pending<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, AppState>,
    same_apple_id: Option<bool>,
) -> Result<ResumeDto, ()> {
    let identity = state.account_identity();
    let _auth_turn = state.auth_ops.lock().await;
    if !state.account_is_current(identity.0.as_deref(), identity.1) {
        return Err(());
    }
    let Some(email) = identity.0.clone() else {
        return Ok(ResumeDto {
            jobs: vec![],
            run: None,
        });
    };
    let owner = Some((email.clone(), identity.1));
    let jobs = state.pending.claim(&email, &state.live_ids());
    // размер, записанный при постановке, — и в кэш Lookup: его возьмёт `start_jobs` для файла
    {
        let mut sizes = state.sizes.lock().unwrap();
        for j in &jobs {
            if let Some(b) = j.size_bytes {
                sizes.entry(j.track_id).or_insert(b);
            }
        }
    }
    crate::log::write("pending jobs", &format!("resume {}", jobs.len()));
    // свой телефон у каждого задания: подключён — ставим туда, нет — «Сохранено» до его появления;
    // на другой телефон — никогда
    let pins: HashMap<i64, String> = jobs
        .iter()
        .filter(|j| !j.download_only)
        .filter_map(|j| j.udid.clone().map(|u| (j.track_id, u)))
        .collect();
    let mut run = None;
    for (only, items, versions) in crate::pending_jobs::batches(&jobs) {
        run = Some(
            state
                .start_jobs(
                    &app,
                    items,
                    same_apple_id.unwrap_or(true),
                    only,
                    versions.into_iter().collect(),
                    StartAdmission {
                        pins: &pins,
                        owner: owner.clone(),
                    },
                )
                .await,
        );
    }
    state.sync_pending();
    let sizes = state.sizes.lock().unwrap().clone();
    Ok(ResumeDto {
        jobs: jobs.iter().map(|j| pending_dto(j, &sizes)).collect(),
        run,
    })
}

/// «Забыть» незавершённые задания нынешнего Apple ID: из файла и из баннера.
#[tauri::command]
pub fn forget_pending(state: State<'_, AppState>) {
    if let Some(email) = state.current_email() {
        state.pending.forget(&email);
        state.sync_pending();
    }
}

#[tauri::command]
pub fn run_info(state: State<'_, AppState>) -> Option<RunDto> {
    state.run.lock().unwrap().clone()
}

#[tauri::command]
pub async fn list_phones(app: AppHandle) -> Result<Vec<PhoneDto>, UiError> {
    poll_phones(&app).await
}

#[tauri::command]
pub async fn choose_phone(
    app: AppHandle,
    state: State<'_, AppState>,
    udid: String,
) -> Result<(), ()> {
    state.choose(&app, udid).await;
    Ok(())
}

#[tauri::command]
pub async fn retry<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, AppState>,
    track_id: i64,
) -> Result<(), ()> {
    let identity = (track_id > 0).then(|| state.account_identity());
    let _auth_turn = state.auth_ops.lock().await;
    if let Some((email, epoch)) = &identity {
        if !state.account_is_current(email.as_deref(), *epoch) {
            return Err(());
        }
        let valid_owner = state
            .job_owners
            .lock()
            .unwrap()
            .get(&track_id)
            .is_some_and(|(owner, at)| Some(owner.as_str()) == email.as_deref() && *at == *epoch);
        if !valid_owner {
            return Err(());
        }
    }
    let _admission = state.migration_admission.lock().await;
    let copy = state.copy_paths.lock().unwrap().get(&track_id).cloned();
    let action = {
        let jobs = state.jobs.lock().unwrap();
        match &copy {
            Some((p, _)) => copy_retry(jobs.get(&track_id), p),
            None => retry_action(jobs.get(&track_id)),
        }
    };
    match action {
        RetryAction::Install(path) => {
            match copy {
                Some((_, udid)) => {
                    state.record(&app, track_id, JobState::Queued);
                    state.queue.install_on(track_id, path, udid);
                }
                // продолженное задание — только на свой телефон
                None => state.install_saved_job(&app, track_id, path),
            }
        }
        RetryAction::Download => {
            state.from_saved.lock().unwrap().remove(&track_id);
            state.mark_downloads([track_id]);
            state.enqueue_downloads([track_id]);
        }
        RetryAction::Nothing => {}
    }
    Ok(())
}

/// «Пауза» очереди: новые задания не начинаются, идущее скачивание обрывается (ipatool
/// останавливается, недокачанное удаляется) и становится «на паузе». Событие `queue_paused`.
#[tauri::command]
pub fn pause_queue(app: AppHandle, state: State<'_, AppState>) {
    state.queue.pause();
    crate::log::write("queue", "paused");
    let _ = app.emit("queue_paused", true);
}

/// «Продолжить»: прерванное скачивание начинается заново, за ним остальные.
#[tauri::command]
pub fn resume_queue(app: AppHandle, state: State<'_, AppState>) {
    state.queue.resume();
    crate::log::write("queue", "resumed");
    let _ = app.emit("queue_paused", false);
}

/// Очередь на паузе? Для экрана «Готово» при входе на него.
#[tauri::command]
pub fn queue_paused(state: State<'_, AppState>) -> bool {
    state.queue.paused()
}

/// «Другая версия…»: страница версий приложения от новой к старой (`before` — external id
/// последней показанной, `None` — с самой новой). Метаданные — по одной версии, из кэша или
/// у Apple, не больше `VERSIONS_PAGE` за раз; Apple отказал (429) — останавливаемся и говорим.
#[tauri::command]
pub async fn app_versions(
    state: State<'_, AppState>,
    track_id: i64,
    before: Option<String>,
) -> Result<VersionsDto, UiError> {
    let _turn = state.versions_turn.lock().await;
    let ids = state
        .version_ids(track_id)
        .await
        .map_err(|e| ui("app_versions", e))?;
    let (page, more) = versions_page(&ids, before.as_deref(), VERSIONS_PAGE);
    let mut versions = Vec::with_capacity(page.len());
    let mut error = None;
    for id in page {
        // после ошибки к Apple не ходим: только кэш (после 429 так делает и пауза `MetaGate`);
        // остальные — «не проверено», их можно спросить позже
        let meta = if error.is_some() {
            state
                .version_meta
                .lock()
                .unwrap()
                .get(&(track_id, id.clone()))
                .cloned()
        } else {
            match state.version_meta(track_id, id.clone()).await {
                Ok(m) => Some(m),
                Err(e) => {
                    log_err(&format!("versions {track_id}"), &e);
                    error = Some(e);
                    None
                }
            }
        };
        versions.push(version_dto(&id, meta.as_ref()));
    }
    let wait_s = state.meta_wait();
    Ok(VersionsDto {
        versions,
        more,
        error: error.map(|e| versions_error(e, wait_s)),
        wait_s,
    })
}

/// «Найти подходящую»: самая новая версия, вышедшая до следующей крупной iOS после iOS
/// телефона-цели (такая не может требовать iOS новее). Поиск делением пополам, не больше
/// `VERSIONS_PAGE` запросов метаданных; 429 — стоп и объяснение. Перед установкой копию всё равно
/// проверит `MinimumOSVersion` из её Info.plist.
#[tauri::command]
pub async fn find_version(
    state: State<'_, AppState>,
    track_id: i64,
) -> Result<FoundVersionDto, UiError> {
    let ios = {
        let p = state.phones.lock().unwrap();
        target_ios(&p.last, p.target.as_deref())
    };
    let ios = ios.map_err(|e| ui("find_version", e))?;
    let Some((next, cutoff)) = crate::ios_compat::next_ios_release(&ios) else {
        return Ok(FoundVersionDto {
            version: None,
            next_ios: None,
            none_older: false,
            exhausted: false,
            error: None,
            wait_s: None,
        });
    };
    let _turn = state.versions_turn.lock().await;
    let ids = state
        .version_ids(track_id)
        .await
        .map_err(|e| ui("find_version", e))?;
    let st = &*state;
    let found = crate::ios_compat::newest_before(&ids, cutoff, VERSIONS_PAGE, |id| {
        st.version_meta(track_id, id)
    })
    .await;
    let mut dto = FoundVersionDto {
        version: None,
        next_ios: Some(next),
        none_older: false,
        exhausted: false,
        error: None,
        wait_s: None,
    };
    match found {
        Ok(crate::ios_compat::Found::Version(i, m)) => {
            dto.version = Some(version_dto(&ids[i], Some(&m)))
        }
        Ok(crate::ios_compat::Found::None) => dto.none_older = true,
        Ok(crate::ios_compat::Found::Unknown) => {}
        Ok(crate::ios_compat::Found::Exhausted) => dto.exhausted = true,
        Err(e) => {
            log_err(&format!("find version {track_id}"), &e);
            dto.wait_s = state.meta_wait();
            dto.error = Some(versions_error(e, dto.wait_s));
        }
    }
    Ok(dto)
}

/// «Открыть папку с копиями»: «Мои приложения» в Finder / Проводнике. Папка создаётся, если её нет.
/// Открывает Rust, поэтому интерфейсу не нужно разрешение opener на пути.
#[tauri::command]
pub fn open_library(app: AppHandle, state: State<'_, AppState>) -> Result<(), UiError> {
    use tauri_plugin_opener::OpenerExt;
    let root = state
        .library
        .ensure_root()
        .map_err(|e| ui("open_library", e))?;
    let path = root.to_string_lossy().into_owned();
    app.opener().open_path(path, None::<&str>).map_err(|e| {
        ui(
            "open_library",
            AppError::Unknown {
                detail: format!("open folder: {e}"),
            },
        )
    })
}

/// «Открыть журнал»: папка журнала (`crate::log`) в Finder / Проводнике. Как `open_library`,
/// открывает Rust: разрешения opener у интерфейса не расширяются.
#[tauri::command]
pub fn open_log(app: AppHandle) -> Result<(), UiError> {
    use tauri_plugin_opener::OpenerExt;
    let dir = crate::log::dir().ok_or_else(|| {
        ui(
            "open_log",
            AppError::Unknown {
                detail: "log disabled".into(),
            },
        )
    })?;
    let _ = std::fs::create_dir_all(&dir);
    app.opener()
        .open_path(dir.to_string_lossy().into_owned(), None::<&str>)
        .map_err(|e| {
            ui(
                "open_log",
                AppError::Unknown {
                    detail: format!("open log folder: {e}"),
                },
            )
        })
}

/// Тег новой версии программы на GitHub или `None` (в том числе при любой ошибке сети).
#[tauri::command]
pub async fn check_update(state: State<'_, AppState>) -> Result<Option<String>, ()> {
    Ok(crate::update_check::check(state.fetch.as_ref(), env!("CARGO_PKG_VERSION")).await)
}

/// Экран «Apple ID»: кто входил и чьи копии лежат в «Мои приложения». Без Keychain: признак
/// «вход сохранён» берётся из списка в папке данных.
#[tauri::command]
pub fn list_accounts(state: State<'_, AppState>) -> Vec<crate::accounts::AccountEntry> {
    account_list(
        &state.sessions.known(),
        &state.library.copy_counts(),
        state.current_email().as_deref(),
    )
}

/// Выбор аккаунта: снимок его сессии на место ipatool и проверка `auth info`. Не подошёл —
/// `restored: false` и адрес для поля входа. Смена аккаунта убирает ждущие задания.
/// `skip_save`: «Перейти без сохранения» — прежний вход не сохранять (он станет «нужен вход»).
#[tauri::command]
pub async fn use_account(
    app: AppHandle,
    state: State<'_, AppState>,
    email: String,
    skip_save: Option<bool>,
) -> Result<UseAccountDto, UiError> {
    let _auth_turn = state.auth_ops.clone().lock_owned().await;
    state.may_switch(&email).map_err(|e| ui("use_account", e))?;
    let before = state.current_email();
    let hint = keychain_hint(&app);
    let out = crate::accounts::switch_to_with(
        &state.session,
        &state.sessions,
        before.as_deref(),
        &email,
        skip_save.unwrap_or(false),
        &|| hint.on_slow(),
    )
    .await;
    hint.done();
    let error = out.error.clone().map(|e| ui("use_account", e));
    // Не вошли, но вход ipatool как был (`kept`) — программа остаётся в прежнем аккаунте.
    let now = if out.restored {
        out.account.clone()
    } else if out.kept {
        state.account.lock().unwrap().clone()
    } else {
        None
    };
    let dropped = if account_changed(before.as_deref(), now.as_ref().map(|a| a.email.as_str())) {
        state.clear_account_caches();
        state.drop_waiting()
    } else {
        vec![]
    };
    if out.restored {
        state.migrate().await;
    }
    state.set_account(now.clone());
    if out.unsettled {
        reconcile_account(&app);
    }
    let mut dto = use_account_dto(out, &email);
    dto.account = now;
    dto.dropped = dropped;
    dto.error = error;
    Ok(dto)
}

/// Запись входа ещё доделывается в фоне (окно macOS): когда допишется, `auth info` (он ждёт
/// своей очереди) скажет, в каком входе ipatool, — программа берёт его и шлёт `account`.
/// До этого программа «без входа»: честнее, чем показывать вход, которого может не быть.
fn reconcile_account<R: Runtime>(app: &AppHandle<R>) {
    let h = app.clone();
    tauri::async_runtime::spawn(async move {
        let st = h.state::<AppState>();
        let _auth_turn = st.auth_ops.clone().lock_owned().await;
        let acc = crate::accounts::settled_login(&st.session, &st.sessions).await;
        if acc.is_some() {
            // как после входа: копии старого вида — в папку покупателя (повтор безопасен)
            st.migrate().await;
        }
        // проверка и смена без `await` между ними
        if st.current_email().is_some() {
            return; // человек уже вошёл заново — его вход главнее
        }
        crate::log::write(
            "reconcile account",
            if acc.is_some() {
                "ipatool signed in after the keychain step"
            } else {
                "no live login"
            },
        );
        if let Some(a) = &acc
            && let Err(e) = st.sessions.remember(&a.email)
        {
            crate::log::write("accounts index", &e);
        }
        st.set_account(acc.clone());
        let _ = h.emit("account", acc);
    });
}

/// «Забыть»: удалить сохранённую сессию и адрес из списка. Копии остаются. Нынешний вход —
/// ещё и выход из ipatool. Ошибка до выхода — `Err` (ничего не меняли); после — в `error`.
#[tauri::command]
pub async fn forget_account(
    state: State<'_, AppState>,
    email: String,
) -> Result<ForgetDto, UiError> {
    let _auth_turn = state.auth_ops.clone().lock_owned().await;
    let mut dropped = vec![];
    let mut signed_out = false;
    if state
        .current_email()
        .as_deref()
        .is_some_and(|c| same_id(c, &email))
    {
        state
            .ensure_no_account_download()
            .map_err(|e| ui("forget_account", e))?;
        // выйти не вышло — ничего не забываем: вход остался бы в ipatool
        state
            .sign_out()
            .await
            .map_err(|e| ui("forget_account", e))?;
        dropped = state.drop_waiting();
        signed_out = true;
    }
    let s = state.sessions.clone();
    state.owned_cache.forget(&email);
    state.history_store.forget(&email);
    // забытый Apple ID — и его незавершённые задания
    state.pending.forget(&email);
    state.sync_pending();
    if state.current_email().is_none() {
        // вышли из него: `sync_pending` без входа файл не пишет
        state.pending.sync_with(|| Some(vec![]));
    }
    // не забыли (очередь к ipatool, связка ключей) — сказать, а не делать вид, что вышло;
    // выход и убранные задания при этом уже случились — их интерфейс получает тоже
    let forgot = match state.session.exclusive(move || s.forget(&email)).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(e)) => Err(AppError::Unknown {
            detail: format!("forget: {e}"),
        }),
        Err(e) => Err(e),
    };
    if let Err(e) = &forgot {
        log_err("forget_account", e);
    }
    Ok(forget_dto(dropped, signed_out, forgot))
}

/// «Все копии»: каждая ipa из «Мои приложения» и папок аккаунтов. Без входа тоже.
#[tauri::command]
pub async fn all_copies(state: State<'_, AppState>) -> Result<Vec<CopyDto>, ()> {
    let lib = state.library.clone();
    let copies = tauri::async_runtime::spawn_blocking(move || lib.all_copies())
        .await
        .unwrap_or_default();
    Ok(copies.iter().map(copy_dto).collect())
}

/// «Выбрать файл .ipa…»: системный диалог из Rust (интерфейсу разрешения не нужны). Файл
/// проверяется и копируется в папку своего покупателя. Отмена — `null`.
#[tauri::command]
pub async fn pick_ipa(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<Option<CopyDto>, UiError> {
    use tauri_plugin_dialog::DialogExt;
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .add_filter("Приложение iPhone", &["ipa"])
        .pick_file(move |f| {
            let _ = tx.send(f);
        });
    let Some(picked) = rx.await.ok().flatten() else {
        return Ok(None);
    };
    let path = picked.into_path().map_err(|e| {
        ui(
            "pick_ipa",
            AppError::Unknown {
                detail: format!("picked path: {e}"),
            },
        )
    })?;
    let lib = state.library.clone();
    let res = tauri::async_runtime::spawn_blocking(move || lib.import_ipa(&path))
        .await
        .unwrap_or_else(|e| {
            Err(AppError::Unknown {
                detail: format!("import: {e}"),
            })
        });
    res.map(|c| Some(copy_dto(&c)))
        .map_err(|e| ui("pick_ipa", e))
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PrivacyImportDto {
    pub rows: Vec<RowDto>,
    pub found: usize,
    pub added: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AccountHistoryDto {
    pub rows: Vec<RowDto>,
    pub found: usize,
    pub added: usize,
    pub years_from: i32,
    pub years_to: i32,
    pub auth_fallback: bool,
}

#[derive(Clone, Serialize)]
struct CommerceHistoryProgress {
    found: usize,
    account: Option<String>,
}

pub(crate) async fn import_history_items_inner(
    state: &AppState,
    email: Option<String>,
    epoch: u64,
    history_generation: u64,
    items: Vec<crate::history::Found>,
    log_label: &str,
) -> PrivacyImportDto {
    let found = items.len();
    if items.is_empty() {
        crate::log::write("history", &format!("{log_label}: найдено 0, новых 0"));
        return PrivacyImportDto {
            rows: vec![],
            found: 0,
            added: 0,
        };
    }
    let current = || state.account_is_current(email.as_deref(), epoch);
    let not_forgotten = || {
        email
            .as_deref()
            .is_none_or(|a| state.history_store.generation(a) == history_generation)
    };
    let mut rows = vec![];
    let mut added = 0;
    if current() && not_forgotten() {
        let ids: Vec<i64> = items.iter().map(|f| f.id).collect();
        let present_ru = state
            .lookup
            .present_in(&ids, "ru")
            .await
            .ok()
            .map(|p| p.ids);
        if current() && not_forgotten() {
            let known = state.on_screen().await;
            if current() && not_forgotten() {
                let new = crate::history::fresh(&items, &known);
                let made = state
                    .with_ctx(|ctx| {
                        items
                            .iter()
                            .map(|f| logic::history_row(f, ctx, present_ru.as_ref()))
                            .collect()
                    })
                    .await;
                if not_forgotten()
                    && state.extend_screen_extra_if_current(
                        email.as_deref(),
                        epoch,
                        items.iter().map(|f| f.id),
                    )
                {
                    added = new.len();
                    rows = made;
                }
            }
        }
    }
    let remembered = email.as_deref().is_none_or(|at| {
        state
            .history_store
            .remember_if(at, &items, history_generation)
    });
    if !remembered || !not_forgotten() {
        rows = vec![];
        added = 0;
    }
    crate::log::write(
        "history",
        &format!("{log_label}: найдено {found}, новых {added}"),
    );
    PrivacyImportDto { rows, found, added }
}

pub(crate) async fn import_privacy_items_inner(
    state: &AppState,
    email: Option<String>,
    epoch: u64,
    history_generation: u64,
    items: Vec<crate::history::Found>,
) -> PrivacyImportDto {
    import_history_items_inner(
        state,
        email,
        epoch,
        history_generation,
        items,
        "privacy import",
    )
    .await
}

/// Прямая загрузка полной истории покупок Apple по годам (`/commerce/account/purchases`)
/// без браузера и SAP/Anisette, на cookies текущей сессии `ipatool`. При `401`/`403` или
/// отсутствии данных сессии возвращает `auth_fallback: true` для мягкого перехода на веб-окно.
#[tauri::command]
pub async fn fetch_account_history(
    app: AppHandle,
    state: State<'_, AppState>,
    full: Option<bool>,
) -> Result<AccountHistoryDto, UiError> {
    let (email, epoch, history_generation) = loop {
        let identity = state.account_identity();
        let generation = identity
            .0
            .as_deref()
            .map(|e| state.history_store.generation(e))
            .unwrap_or(0);
        if state.account_identity() == identity {
            break (identity.0, identity.1, generation);
        }
    };
    let Some(email_str) = email.clone() else {
        return Err(ui("fetch_account_history", AppError::NotLoggedIn));
    };

    let current_year = crate::commerce_history::current_utc_year();
    let since_year = if full == Some(true) {
        2008
    } else {
        let existing = state.history_store.found(&email_str);
        crate::commerce_history::incremental_since_year(&existing, current_year)
    };

    let sessions = state.sessions.clone();
    let raw = state
        .session
        .exclusive(move || sessions.read_current_raw())
        .await
        .map_err(|e| ui("fetch_account_history", e))?
        .map_err(|detail| ui("fetch_account_history", AppError::Unknown { detail }))?;

    let Some(session) = raw
        .account
        .as_deref()
        .and_then(crate::commerce_history::parse_account_session)
    else {
        return Ok(AccountHistoryDto {
            rows: vec![],
            found: 0,
            added: 0,
            years_from: since_year,
            years_to: current_year,
            auth_fallback: true,
        });
    };

    let cookies = raw
        .cookies
        .as_deref()
        .map(crate::commerce_history::parse_cookie_jar)
        .unwrap_or_default();

    let progress_cb = |found: usize| {
        if state.account_is_current(email.as_deref(), epoch) {
            let _ = app.emit_to(
                "main",
                "history_progress",
                CommerceHistoryProgress {
                    found,
                    account: email.clone(),
                },
            );
        }
    };

    match crate::commerce_history::fetch_commerce_history(
        &session,
        &cookies,
        since_year,
        &progress_cb,
    )
    .await
    {
        Ok(res) => {
            let imported = import_history_items_inner(
                &state,
                email,
                epoch,
                history_generation,
                res.items,
                "commerce history",
            )
            .await;
            Ok(AccountHistoryDto {
                rows: imported.rows,
                found: imported.found,
                added: imported.added,
                years_from: res.years_from,
                years_to: res.years_to,
                auth_fallback: false,
            })
        }
        Err(crate::commerce_history::CommerceError::AuthRequired) => {
            crate::log::write(
                "history",
                "commerce history: требуется повторный вход на странице Apple",
            );
            Ok(AccountHistoryDto {
                rows: vec![],
                found: 0,
                added: 0,
                years_from: since_year,
                years_to: current_year,
                auth_fallback: true,
            })
        }
        Err(
            e @ (crate::commerce_history::CommerceError::Network(_)
            | crate::commerce_history::CommerceError::Parse(_)),
        ) => {
            crate::log::write("history", &format!("commerce history: {e}"));
            Err(ui(
                "fetch_account_history",
                AppError::AppleUnavailable { status: None },
            ))
        }
    }
}

/// «Импорт Apple Privacy (CSV / ZIP)…»: выбирает файл локально и переносит найденные
/// приложения аккаунта на экран «Выбор» и в `history_store`. Отмена диалога — `null`.
#[tauri::command]
pub async fn pick_privacy_history(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<Option<PrivacyImportDto>, UiError> {
    use tauri_plugin_dialog::DialogExt;
    let (email, epoch, history_generation) = loop {
        let identity = state.account_identity();
        let generation = identity
            .0
            .as_deref()
            .map(|e| state.history_store.generation(e))
            .unwrap_or(0);
        if state.account_identity() == identity {
            break (identity.0, identity.1, generation);
        }
    };
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .add_filter("Apple Privacy (CSV / ZIP)", &["csv", "zip"])
        .pick_file(move |f| {
            let _ = tx.send(f);
        });
    let Some(picked) = rx.await.ok().flatten() else {
        return Ok(None);
    };
    let path = picked.into_path().map_err(|e| {
        ui(
            "pick_privacy_history",
            AppError::Unknown {
                detail: format!("picked path: {e}"),
            },
        )
    })?;
    let items =
        tauri::async_runtime::spawn_blocking(move || crate::privacy_import::parse_path(&path))
            .await
            .unwrap_or_else(|e| {
                Err(AppError::Unknown {
                    detail: format!("privacy import: {e}"),
                })
            })
            .map_err(|e| ui("pick_privacy_history", e))?;
    Ok(Some(
        import_privacy_items_inner(&state, email, epoch, history_generation, items).await,
    ))
}

/// Поставить копию на телефон `udid`. Путь принимается, только если он внутри «Мои приложения»
/// (после разворота ссылок). Ставит очередь (`install_on`) на этот телефон, не меняя выбранный
/// для главного потока; прогресс — события `job` с возвращённым ключом.
#[tauri::command]
pub async fn install_copy(
    app: AppHandle,
    state: State<'_, AppState>,
    path: String,
    udid: String,
) -> Result<i64, UiError> {
    install_copy_inner(&app, &state, path, udid).await
}

async fn install_copy_inner<R: Runtime>(
    app: &AppHandle<R>,
    state: &AppState,
    path: String,
    udid: String,
) -> Result<i64, UiError> {
    // До resolve/copy_at: иначе migration могла бы перенести файл между проверкой и reserve.
    let _admission = state.migration_admission.lock().await;
    let lib = state.library.clone();
    let p = PathBuf::from(path);
    let (real, info) =
        tauri::async_runtime::spawn_blocking(move || (lib.resolve_copy(&p), lib.copy_at(&p)))
            .await
            .map_err(|e| {
                ui(
                    "install_copy",
                    AppError::Unknown {
                        detail: format!("resolve: {e}"),
                    },
                )
            })?;
    let real = real.map_err(|e| ui("install_copy", e))?;
    let info = info.ok_or_else(|| ui("install_copy", AppError::NotIpa))?;
    // Свой телефон у задания: выбор главного потока и его ждущие задания не трогаем.
    let device = copy_device(&state.phones.lock().unwrap().last, &udid)
        .map_err(|e| ui("install_copy", e))?;
    let id = copy_job_id(&real);
    // Сначала атомарная резервация: duplicate Busy не меняет метаданные, состояние и события.
    // Пока резервация жива, id активен для всех остальных send/reserve, хотя worker его ещё не видит.
    let Some(reservation) = state
        .queue
        .reserve_install_on(id, real.clone(), device.clone())
    else {
        return Err(ui("install_copy", AppError::Busy));
    };
    state.copy_paths.lock().unwrap().insert(id, (real, device));
    state.names.lock().unwrap().insert(id, info.name);
    state.from_saved.lock().unwrap().remove(&id);
    state.record(app, id, JobState::Queued);
    reservation.enqueue();
    Ok(id)
}

/// Покупатель копии против Apple ID телефона: «При первом запуске iPhone попросит войти в …».
#[tauri::command]
pub async fn copy_account_match(
    state: State<'_, AppState>,
    path: String,
    udid: String,
) -> Result<AccountMatchDto, ()> {
    let lib = state.library.clone();
    let p = PathBuf::from(path);
    let purchaser =
        tauri::async_runtime::spawn_blocking(move || lib.copy_at(&p).and_then(|c| c.purchaser))
            .await
            .ok()
            .flatten();
    let phone = match state.installed_for(&udid).await {
        Ok(apps) => crate::device::phone_account(&apps),
        Err(e) => {
            log_err("copy_account_match", &e);
            None
        }
    };
    Ok(account_match_dto(&copy_match(
        phone.as_deref(),
        purchaser.as_deref(),
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accounts::fake::{MemAuth, MemStore};
    use crate::accounts::{Raw, Sessions};
    use crate::device::fake::{Behavior, FakeHub};
    use crate::ipatool::runner::{FakeRunner, IpaRunner, RunResult};
    use async_trait::async_trait;
    use std::path::Path;

    struct EnoughSpace;

    impl crate::queue::SpaceProbe for EnoughSpace {
        fn available_bytes(&self, _: &Path) -> std::io::Result<u64> {
            Ok(u64::MAX)
        }
    }

    fn state_with_runner(runner: Arc<dyn IpaRunner>, root: &Path) -> AppState {
        state_with_runner_and_hub(runner, root, Arc::new(FakeHub::new(Behavior::Ok)))
    }

    fn state_with_runner_and_hub(
        runner: Arc<dyn IpaRunner>,
        root: &Path,
        hub: Arc<FakeHub>,
    ) -> AppState {
        let session = Arc::new(Session::new(runner, vec![]));
        let sessions = Arc::new(Sessions::new(
            root.join("accounts.json"),
            Arc::new(MemStore::default()),
            Arc::new(MemAuth::default()),
            crate::accounts::CHUNK_MAC,
        ));
        let library = Arc::new(Library::new(root.join("library")));
        library.set_account(Some("a@example.com")).unwrap();
        let queue = Arc::new(Queue::new(
            session.clone(),
            library.clone(),
            Arc::new(EnoughSpace),
            hub.clone(),
        ));
        AppState {
            session,
            sessions,
            auth_ops: Arc::new(tokio::sync::Mutex::new(())),
            migration_admission: Arc::new(tokio::sync::Mutex::new(())),
            queue,
            library,
            hub,
            lookup: Arc::new(HttpLookup::new()),
            fetch: Arc::new(ReqwestFetch::new()),
            catalog_cache: root.join("catalog-cache.json"),
            catalog: RwLock::new(vec![]),
            notified: NotifiedStore::open(root.join("notified-releases.json")),
            owned: Mutex::new(HashMap::new()),
            owned_cache: OwnedCache::open(root.join("owned-cache.json")),
            history_store: crate::history_store::HistoryStore::open(
                root.join("history-found.json"),
            ),
            visible: Mutex::new(HashSet::new()),
            icons: Mutex::new(HashMap::new()),
            icons_backoff_until: Mutex::new(None),
            sweep: Mutex::new(None),
            store_ids: Mutex::new(vec![]),
            screen_extra: Mutex::new(HashSet::new()),
            latest: Mutex::new(HashMap::new()),
            sizes: Mutex::new(HashMap::new()),
            min_os: Mutex::new(HashMap::new()),
            version_ids: Mutex::new(HashMap::new()),
            version_meta: Mutex::new(HashMap::new()),
            versions_turn: tokio::sync::Mutex::new(()),
            chosen_versions: Mutex::new(HashMap::new()),
            meta_gate: Mutex::new(MetaGate::default()),
            installed: Mutex::new(None),
            phone_lists: Mutex::new(HashMap::new()),
            source: Mutex::new(SourcePick::default()),
            phone_taken: Mutex::new(None),
            phone_match: Mutex::new(None),
            jobs: Mutex::new(HashMap::new()),
            job_owners: Mutex::new(HashMap::new()),
            names: Mutex::new(HashMap::new()),
            from_saved: Mutex::new(HashMap::new()),
            copy_paths: Mutex::new(HashMap::new()),
            downloads: Mutex::new(HashSet::new()),
            download_only: Mutex::new(HashSet::new()),
            account: Mutex::new(Some(Account {
                email: "a@example.com".into(),
                name: "A".into(),
            })),
            run: Mutex::new(None),
            phones: Mutex::new(Phones::default()),
            owned_gen: AtomicU64::new(0),
            account_epoch: AtomicU64::new(0),
            purchases_gen: AtomicU64::new(0),
            pending: PendingStore::open(root.join("pending-jobs.json")),
            job_meta: Mutex::new(HashMap::new()),
        }
    }

    fn versions_result() -> RunResult {
        RunResult {
            stdout: "{\"externalVersionIdentifiers\":[\"847\"],\"success\":true}\n".into(),
            exit_code: 0,
            stderr: String::new(),
        }
    }

    fn metadata_result() -> RunResult {
        RunResult {
            stdout: "{\"displayVersion\":\"1.2.3\",\"success\":true}\n".into(),
            exit_code: 0,
            stderr: String::new(),
        }
    }

    fn catalog_app(track_id: i64) -> RemovedApp {
        RemovedApp {
            track_id,
            name: "Example".into(),
            aliases: vec![],
            letter: "E".into(),
            color: "#000000".into(),
            source: "test".into(),
            status: None,
            seller: None,
            ipad_only: false,
            category: None,
            disguised: false,
        }
    }

    struct DeferredMetadataRunner {
        started: tokio::sync::Notify,
        finish: tokio::sync::Notify,
    }

    #[async_trait]
    impl IpaRunner for DeferredMetadataRunner {
        async fn run(&self, args: &[String]) -> RunResult {
            match args[0].as_str() {
                "list-versions" => versions_result(),
                "get-version-metadata" => {
                    self.started.notify_one();
                    self.finish.notified().await;
                    metadata_result()
                }
                other => panic!("unexpected fake ipatool call: {other}"),
            }
        }
    }

    #[tokio::test]
    async fn add_by_link_current_account_writes_memory_screen_and_cache() {
        let dir = tempfile::tempdir().unwrap();
        let runner = Arc::new(FakeRunner::new(vec![versions_result(), metadata_result()]));
        let state = state_with_runner(runner, dir.path());
        *state.catalog.write().await = vec![catalog_app(123)];

        let row = add_by_link_inner(&state, "https://apps.apple.com/ru/app/example/id123")
            .await
            .unwrap();

        assert_eq!(row.track_id, 123);
        assert_eq!(state.owned.lock().unwrap().get(&123), Some(&true));
        assert_eq!(
            state.latest.lock().unwrap().get(&123).map(String::as_str),
            Some("1.2.3")
        );
        assert!(state.screen_extra.lock().unwrap().contains(&123));
        let cached = state.owned_cache.entries("a@example.com");
        assert_eq!(
            cached.get(&123).and_then(|e| e.version.as_deref()),
            Some("1.2.3")
        );
    }

    #[tokio::test]
    async fn deferred_add_by_link_from_a_cannot_write_or_return_for_b() {
        let dir = tempfile::tempdir().unwrap();
        let runner = Arc::new(DeferredMetadataRunner {
            started: tokio::sync::Notify::new(),
            finish: tokio::sync::Notify::new(),
        });
        let state = Arc::new(state_with_runner(runner.clone(), dir.path()));
        *state.catalog.write().await = vec![catalog_app(123)];
        let task_state = state.clone();
        let adding = tokio::spawn(async move {
            add_by_link_inner(&task_state, "https://apps.apple.com/ru/app/example/id123").await
        });
        tokio::time::timeout(Duration::from_secs(1), runner.started.notified())
            .await
            .expect("metadata call must be in flight");

        state.set_account(Some(Account {
            email: "b@example.com".into(),
            name: "B".into(),
        }));
        runner.finish.notify_one();
        let result = adding.await.unwrap();

        assert!(
            matches!(result, Err(AppError::Unknown { .. })),
            "stale success must not return a row for B"
        );
        assert_eq!(state.current_email().as_deref(), Some("b@example.com"));
        assert!(
            !state.owned.lock().unwrap().contains_key(&123),
            "A ownership leaked into B memory"
        );
        assert!(
            !state.latest.lock().unwrap().contains_key(&123),
            "A version leaked into B memory"
        );
        assert!(
            !state.screen_extra.lock().unwrap().contains(&123),
            "A link leaked onto B screen"
        );
        assert!(
            !state
                .owned_cache
                .entries("b@example.com")
                .contains_key(&123),
            "A answer was cached under B"
        );
    }

    #[tokio::test]
    async fn deferred_history_from_a_returns_no_rows_or_screen_entries_for_b() {
        let dir = tempfile::tempdir().unwrap();
        let state = state_with_runner(Arc::new(FakeRunner::new(vec![])), dir.path());
        let epoch = state.account_epoch.load(Ordering::SeqCst);
        let run = history::test_run(
            Some(" A@Example.com "),
            epoch,
            vec![crate::history::Found {
                id: 123456,
                name: Some("A app".into()),
                date: None,
            }],
        );

        state.set_account(Some(Account {
            email: "b@example.com".into(),
            name: "B".into(),
        }));
        let outcome = history::outcome(&state, run, None).await;

        assert_eq!(outcome.account.as_deref(), Some("a@example.com"));
        assert_eq!(outcome.epoch, epoch);
        assert_eq!(outcome.found, 1);
        assert!(
            outcome.rows.is_empty(),
            "A history rows were emitted for active B"
        );
        assert!(
            !state.screen_extra.lock().unwrap().contains(&123456),
            "A history leaked onto B screen"
        );
        assert_eq!(
            state
                .history_store
                .found("a@example.com")
                .iter()
                .map(|f| f.id)
                .collect::<Vec<_>>(),
            vec![123456],
            "new A history must remain recoverable under A"
        );
        assert!(
            state.history_store.found("b@example.com").is_empty(),
            "A history was persisted under B"
        );
        let json = serde_json::to_value(&outcome).unwrap();
        assert_eq!(json["account"], "a@example.com");
        assert_eq!(json["epoch"], epoch);
    }

    #[tokio::test]
    async fn deferred_history_from_a_survives_logout_without_forget() {
        let dir = tempfile::tempdir().unwrap();
        let state = state_with_runner(Arc::new(FakeRunner::new(vec![])), dir.path());
        let run = history::test_run(
            Some("a@example.com"),
            state.account_epoch.load(Ordering::SeqCst),
            vec![crate::history::Found {
                id: 234567,
                name: Some("A after logout".into()),
                date: None,
            }],
        );

        state.set_account(None);
        let outcome = history::outcome(&state, run, None).await;

        assert!(
            outcome.rows.is_empty(),
            "A rows must stay gated while no account is current"
        );
        assert!(!state.screen_extra.lock().unwrap().contains(&234567));
        assert_eq!(
            state
                .history_store
                .found("a@example.com")
                .iter()
                .map(|f| f.id)
                .collect::<Vec<_>>(),
            vec![234567]
        );
        assert_eq!(state.current_email(), None);
    }

    #[tokio::test]
    async fn forget_during_active_history_prevents_late_completion_from_resurrecting_a() {
        let dir = tempfile::tempdir().unwrap();
        let state = state_with_runner(Arc::new(FakeRunner::new(vec![])), dir.path());
        let run = history::test_run(
            Some("a@example.com"),
            state.account_epoch.load(Ordering::SeqCst),
            vec![crate::history::Found {
                id: 345678,
                name: Some("Forgotten A".into()),
                date: None,
            }],
        );

        // Keep the account current in this focused fixture: the store/run tombstone itself,
        // rather than the incidental epoch change during sign-out, must block resurrection.
        state.history_store.forget("a@example.com");
        let outcome = history::outcome(&state, run, None).await;

        assert!(
            outcome.rows.is_empty(),
            "forgotten A history returned rows for in-memory storage"
        );
        assert!(!state.screen_extra.lock().unwrap().contains(&345678));
        assert!(
            state.history_store.found("a@example.com").is_empty(),
            "late completion resurrected forgotten A history"
        );
    }

    #[tokio::test]
    async fn history_epoch_rejects_stale_rows_after_returning_to_a() {
        let dir = tempfile::tempdir().unwrap();
        let state = state_with_runner(Arc::new(FakeRunner::new(vec![])), dir.path());
        let run = history::test_run(
            Some("a@example.com"),
            state.account_epoch.load(Ordering::SeqCst),
            vec![crate::history::Found {
                id: 123456,
                name: Some("A app".into()),
                date: None,
            }],
        );
        state.set_account(Some(Account {
            email: "b@example.com".into(),
            name: "B".into(),
        }));
        state.set_account(Some(Account {
            email: "a@example.com".into(),
            name: "A".into(),
        }));

        let outcome = history::outcome(&state, run, None).await;

        assert!(
            outcome.rows.is_empty(),
            "same email must not hide the account epoch change"
        );
        assert!(!state.screen_extra.lock().unwrap().contains(&123456));
        assert_eq!(
            state
                .history_store
                .found("a@example.com")
                .iter()
                .map(|f| f.id)
                .collect::<Vec<_>>(),
            vec![123456]
        );
    }

    #[tokio::test]
    async fn current_history_emits_original_identity_rows_and_screen_entries() {
        let dir = tempfile::tempdir().unwrap();
        let state = state_with_runner(Arc::new(FakeRunner::new(vec![])), dir.path());
        let epoch = state.account_epoch.load(Ordering::SeqCst);
        let run = history::test_run(
            Some(" A@Example.com "),
            epoch,
            vec![crate::history::Found {
                id: 123456,
                name: Some("A app".into()),
                date: None,
            }],
        );

        let outcome = history::outcome(&state, run, None).await;

        assert_eq!(outcome.account.as_deref(), Some("a@example.com"));
        assert_eq!(outcome.epoch, epoch);
        assert_eq!(
            outcome.rows.iter().map(|r| r.track_id).collect::<Vec<_>>(),
            vec![123456]
        );
        assert!(state.screen_extra.lock().unwrap().contains(&123456));
        assert_eq!(
            state
                .history_store
                .found("a@example.com")
                .iter()
                .map(|f| f.id)
                .collect::<Vec<_>>(),
            vec![123456]
        );
    }

    struct DeferredPhoneHub {
        started: tokio::sync::Notify,
        finish: tokio::sync::Notify,
    }

    #[async_trait]
    impl DeviceHub for DeferredPhoneHub {
        async fn list(&self) -> Result<Vec<PhoneInfo>, AppError> {
            Ok(vec![])
        }

        async fn install(
            &self,
            _udid: &str,
            _ipa: &Path,
            _progress: tokio::sync::mpsc::Sender<u8>,
        ) -> Result<(), AppError> {
            Ok(())
        }

        async fn installed(&self, _udid: &str) -> Result<Vec<InstalledApp>, AppError> {
            self.started.notify_one();
            self.finish.notified().await;
            Ok((0..3)
                .map(|_| InstalledApp {
                    bundle_id: "com.example.app".into(),
                    name: "App".into(),
                    version: "1.0".into(),
                    item_id: Some(123456),
                    purchaser: Some("a@example.com".into()),
                    is_placeholder: false,
                })
                .collect())
        }
    }

    fn deferred_phone_state(root: &Path) -> (AppState, Arc<DeferredPhoneHub>) {
        let mut state = state_with_runner(Arc::new(FakeRunner::new(vec![])), root);
        let hub = Arc::new(DeferredPhoneHub {
            started: tokio::sync::Notify::new(),
            finish: tokio::sync::Notify::new(),
        });
        state.hub = hub.clone();
        (state, hub)
    }

    #[tokio::test]
    async fn deferred_phone_account_from_a_does_not_publish_phone_match_for_b() {
        let dir = tempfile::tempdir().unwrap();
        let (state, hub) = deferred_phone_state(dir.path());
        let state = Arc::new(state);
        let checking = {
            let state = state.clone();
            tokio::spawn(async move { phone_account_inner(&state, "UDID-1".into()).await })
        };
        tokio::time::timeout(Duration::from_secs(1), hub.started.notified())
            .await
            .expect("phone check must be in flight");

        state.set_account(Some(Account {
            email: "b@example.com".into(),
            name: "B".into(),
        }));
        hub.finish.notify_one();
        let dto = checking.await.unwrap();

        assert_eq!(dto.checked_for, "a@example.com");
        assert_eq!(dto.result, AccountMatchDto::Same);
        assert!(
            state.phone_match.lock().unwrap().is_none(),
            "A phone match was published for B"
        );
    }

    #[tokio::test]
    async fn current_phone_account_returns_checked_for_and_publishes_match() {
        let dir = tempfile::tempdir().unwrap();
        let (state, hub) = deferred_phone_state(dir.path());
        let state = Arc::new(state);
        let checking = {
            let state = state.clone();
            tokio::spawn(async move { phone_account_inner(&state, "UDID-1".into()).await })
        };
        tokio::time::timeout(Duration::from_secs(1), hub.started.notified())
            .await
            .expect("phone check must be in flight");
        hub.finish.notify_one();
        let dto = checking.await.unwrap();

        assert_eq!(dto.checked_for, "a@example.com");
        assert_eq!(dto.result, AccountMatchDto::Same);
        assert_eq!(
            state
                .phone_match
                .lock()
                .unwrap()
                .as_ref()
                .map(|(u, m)| (u.as_str(), m)),
            Some(("UDID-1", &AccountMatch::Same))
        );
        let json = serde_json::to_value(dto).unwrap();
        assert_eq!(
            json,
            serde_json::json!({"kind":"same","checked_for":"a@example.com"})
        );
    }

    struct BlockingRunner {
        started: tokio::sync::Notify,
        release: tokio::sync::Semaphore,
    }

    #[async_trait]
    impl IpaRunner for BlockingRunner {
        async fn run(&self, args: &[String]) -> RunResult {
            self.started.notify_one();
            let _permit = self.release.acquire().await.unwrap();
            let out = Path::new(&args[args.iter().position(|a| a == "-o").unwrap() + 1]);
            let ipa = out.join("11_com.example.app_1.0.ipa");
            crate::library::testutil::make_ipa(&ipa, "com.example.app", "1.0");
            RunResult {
                stdout: format!(
                    "{{\"output\":{:?},\"success\":true}}\n",
                    ipa.to_str().unwrap()
                ),
                exit_code: 0,
                stderr: String::new(),
            }
        }
    }

    #[tokio::test]
    async fn worker_taken_job_denies_switch_before_broadcast_is_received() {
        let dir = tempfile::tempdir().unwrap();
        let runner = Arc::new(BlockingRunner {
            started: tokio::sync::Notify::new(),
            release: tokio::sync::Semaphore::new(0),
        });
        let state = state_with_runner(runner.clone(), dir.path());
        state.mark_downloads([11]);
        state
            .queue
            .enqueue_placed(vec![(11, None, crate::queue::Place::Hold)]);
        tokio::time::timeout(Duration::from_secs(1), runner.started.notified())
            .await
            .expect("worker must take the job");

        assert_eq!(
            state.may_switch("b@example.com"),
            Err(AppError::DownloadsRunning)
        );
        runner.release.add_permits(1);
    }

    #[tokio::test]
    async fn pre_enqueue_job_blocks_logout_switch_and_forget_guard() {
        let dir = tempfile::tempdir().unwrap();
        let state = state_with_runner(Arc::new(FakeRunner::new(vec![])), dir.path());
        state.downloads.lock().unwrap().insert(41);
        state.jobs.lock().unwrap().insert(41, JobState::Queued);
        assert!(
            !state.queue.has_account_download(),
            "fixture must be before Queue::send"
        );

        assert_eq!(
            state.ensure_no_account_download(),
            Err(AppError::DownloadsRunning)
        );
    }

    #[tokio::test]
    async fn claimed_job_survives_enqueue_and_sync_before_queue_receiver_runs() {
        let dir = tempfile::tempdir().unwrap();
        let state = state_with_runner(Arc::new(FakeRunner::new(vec![])), dir.path());
        state.queue.pause();
        let pending = PendingJob {
            track_id: 7,
            name: "App".into(),
            download_only: false,
            version: None,
            udid: Some("UDID-1".into()),
            account: "a@example.com".into(),
            seq: 7,
            size_bytes: Some(100),
        };
        state.pending.release(vec![pending.clone()]);
        state.pending.sync(&[]);
        let claimed = state.pending.claim("a@example.com", &state.live_ids());
        assert_eq!(claimed, vec![pending.clone()]);
        state.names.lock().unwrap().insert(7, pending.name.clone());
        state.job_meta.lock().unwrap().insert(
            7,
            crate::pending_jobs::Meta {
                seq: pending.seq,
                size_bytes: pending.size_bytes,
                udid: pending.udid.clone(),
                pinned: true,
            },
        );

        state.enqueue_downloads([7]);
        state.sync_pending();

        let reopened = PendingStore::open(dir.path().join("pending-jobs.json"));
        assert_eq!(
            reopened.offered("a@example.com", &HashSet::new()),
            vec![pending]
        );
    }

    #[tokio::test]
    async fn enqueued_legacy_copy_survives_migration_and_installs() {
        let dir = tempfile::tempdir().unwrap();
        let runner = Arc::new(BlockingRunner {
            started: tokio::sync::Notify::new(),
            release: tokio::sync::Semaphore::new(0),
        });
        let hub = Arc::new(FakeHub::new(Behavior::Ok));
        let state = state_with_runner_and_hub(runner.clone(), dir.path(), hub.clone());
        let copy = state
            .library
            .base()
            .join("legacy@example.com/1_com.example.app_1.0.ipa");
        crate::library::testutil::make_ipa_meta(
            &copy,
            "com.example.app",
            "1.0",
            &[("apple-id", "legacy@example.com")],
        );
        let real = std::fs::canonicalize(&copy).unwrap();
        state.phones.lock().unwrap().last = vec![PhoneInfo {
            udid: "UDID-1".into(),
            name: "Test iPhone".into(),
            ios_version: "18.0".into(),
            device_class: "iPhone".into(),
            product_type: "iPhone17,1".into(),
        }];
        state
            .queue
            .enqueue_placed(vec![(11, None, crate::queue::Place::Hold)]);
        tokio::time::timeout(Duration::from_secs(1), runner.started.notified())
            .await
            .expect("worker must hold the copy behind a download");
        let app = tauri::test::mock_app();
        app.manage(state);
        let managed = app.state::<AppState>();
        install_copy_inner(
            app.handle(),
            &managed,
            copy.to_string_lossy().into_owned(),
            "UDID-1".into(),
        )
        .await
        .unwrap();

        managed.migrate().await;
        let survived = copy.is_file();
        runner.release.add_permits(1);
        assert!(
            survived,
            "queued Job::Install retained source must not be moved"
        );
        tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                if !hub.calls.lock().unwrap().is_empty() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("queued legacy copy must install after migration");
        assert_eq!(
            hub.calls.lock().unwrap().as_slice(),
            &[("UDID-1".into(), real)]
        );
        assert!(copy.is_file());
    }

    struct BlockingMigration {
        started: tokio::sync::Notify,
        release: tokio::sync::Semaphore,
        once: std::sync::atomic::AtomicBool,
    }

    impl crate::library::FileOps for BlockingMigration {
        fn rename_noreplace(&self, from: &Path, to: &Path) -> std::io::Result<()> {
            if !self.once.swap(true, std::sync::atomic::Ordering::SeqCst) {
                self.started.notify_one();
                let _permit = self.release.blocking_acquire().unwrap();
            }
            crate::library::RealOps.rename_noreplace(from, to)
        }

        fn copy_synced(&self, from: &Path, to: &Path) -> std::io::Result<()> {
            crate::library::RealOps.copy_synced(from, to)
        }

        fn remove(&self, p: &Path) -> std::io::Result<()> {
            crate::library::RealOps.remove(p)
        }
    }

    #[tokio::test]
    async fn migration_in_progress_excludes_copy_admission() {
        let dir = tempfile::tempdir().unwrap();
        let state = state_with_runner(Arc::new(FakeRunner::new(vec![])), dir.path());
        for (id, bundle) in [(1, "com.example.a"), (2, "com.example.b")] {
            let path = state
                .library
                .base()
                .join(format!("legacy@example.com/{id}_{bundle}_1.0.ipa"));
            crate::library::testutil::make_ipa_meta(
                &path,
                bundle,
                "1.0",
                &[("apple-id", "legacy@example.com")],
            );
        }
        state.phones.lock().unwrap().last = vec![PhoneInfo {
            udid: "UDID-1".into(),
            name: "Test iPhone".into(),
            ios_version: "18.0".into(),
            device_class: "iPhone".into(),
            product_type: "iPhone17,1".into(),
        }];
        let app = tauri::test::mock_app();
        app.manage(state);
        let managed = app.state::<AppState>();
        let copy = managed
            .library
            .base()
            .join("legacy@example.com/2_com.example.b_1.0.ipa");
        let ops = Arc::new(BlockingMigration {
            started: tokio::sync::Notify::new(),
            release: tokio::sync::Semaphore::new(0),
            once: std::sync::atomic::AtomicBool::new(false),
        });
        let migration = {
            let h = app.handle().clone();
            let ops = ops.clone();
            tokio::spawn(async move {
                let state = h.state::<AppState>();
                state.migrate_with_ops(ops).await;
            })
        };
        tokio::time::timeout(Duration::from_secs(1), ops.started.notified())
            .await
            .expect("migration must be inside its protected move");

        let install = {
            let h = app.handle().clone();
            let path = copy.to_string_lossy().into_owned();
            tokio::spawn(async move {
                let state = h.state::<AppState>();
                install_copy_inner(&h, &state, path, "UDID-1".into()).await
            })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        let admitted_during_migration = install.is_finished();
        ops.release.add_permits(1);
        migration.await.unwrap();
        let result = install.await.unwrap();
        assert!(
            !admitted_during_migration,
            "admission crossed the migration protect-scan/move section"
        );
        assert!(
            result.is_err(),
            "migration-first stale UI path fails cleanly instead of retaining a missing source"
        );
        assert!(managed.copy_paths.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn duplicate_install_copy_busy_leaves_job_metadata_and_events_unchanged() {
        use tauri::Listener;

        let dir = tempfile::tempdir().unwrap();
        let runner = Arc::new(BlockingRunner {
            started: tokio::sync::Notify::new(),
            release: tokio::sync::Semaphore::new(0),
        });
        let state = state_with_runner(runner.clone(), dir.path());
        let root = state.library.root().unwrap();
        std::fs::create_dir_all(&root).unwrap();
        let copy = root.join("1_com.example.app_1.0.ipa");
        crate::library::testutil::make_ipa(&copy, "com.example.app", "1.0");
        let real = std::fs::canonicalize(copy).unwrap();
        let id = copy_job_id(&real);
        state.phones.lock().unwrap().last = ["UDID-OLD", "UDID-NEW"]
            .into_iter()
            .map(|udid| PhoneInfo {
                udid: udid.into(),
                name: "Test iPhone".into(),
                ios_version: "18.0".into(),
                device_class: "iPhone".into(),
                product_type: "iPhone17,1".into(),
            })
            .collect();

        // Hold the worker on a positive download so the active copy stays reserved behind it.
        state
            .queue
            .enqueue_placed(vec![(11, None, crate::queue::Place::Hold)]);
        tokio::time::timeout(Duration::from_secs(1), runner.started.notified())
            .await
            .expect("worker must hold the queue");
        assert!(state.queue.install_on(id, real.clone(), "UDID-OLD".into()));
        state
            .jobs
            .lock()
            .unwrap()
            .insert(id, JobState::Installing { percent: 42 });
        state
            .copy_paths
            .lock()
            .unwrap()
            .insert(id, (real.clone(), "UDID-OLD".into()));
        state
            .names
            .lock()
            .unwrap()
            .insert(id, "Original name".into());
        state
            .from_saved
            .lock()
            .unwrap()
            .insert(id, "fallback-version".into());
        let jobs_before = state.jobs.lock().unwrap().clone();
        let paths_before = state.copy_paths.lock().unwrap().clone();
        let names_before = state.names.lock().unwrap().clone();
        let from_saved_before = state.from_saved.lock().unwrap().clone();

        let app = tauri::test::mock_app();
        let events = Arc::new(Mutex::new(Vec::<String>::new()));
        let listened = events.clone();
        app.listen("job", move |event| {
            listened.lock().unwrap().push(event.payload().to_owned())
        });
        app.manage(state);
        let managed = app.state::<AppState>();
        let result = install_copy_inner(
            app.handle(),
            &managed,
            real.to_string_lossy().into_owned(),
            "UDID-NEW".into(),
        )
        .await;

        assert_eq!(result.unwrap_err().code, "busy");
        assert_eq!(
            *managed.jobs.lock().unwrap(),
            jobs_before,
            "duplicate rewound Installing"
        );
        assert_eq!(
            *managed.copy_paths.lock().unwrap(),
            paths_before,
            "duplicate overwrote the target phone"
        );
        assert_eq!(*managed.names.lock().unwrap(), names_before);
        assert_eq!(*managed.from_saved.lock().unwrap(), from_saved_before);
        assert!(
            events.lock().unwrap().is_empty(),
            "duplicate emitted job events: {:?}",
            events.lock().unwrap()
        );
        runner.release.add_permits(1);
    }

    fn purchase_result(track_id: i64) -> RunResult {
        RunResult {
            stdout: format!(
                "{{\"count\":1,\"totalCount\":1,\"page\":1,\"apps\":[{{\"id\":{track_id},\"bundleID\":\"com.example.app{track_id}\",\"name\":\"App {track_id}\",\"version\":\"1.0\",\"platforms\":[\"iphone\"]}}],\"success\":true}}\n"
            ),
            exit_code: 0,
            stderr: String::new(),
        }
    }

    struct DeferredLookup {
        started: tokio::sync::Notify,
        release: tokio::sync::Semaphore,
    }

    #[async_trait]
    impl Lookup for DeferredLookup {
        async fn present_in(
            &self,
            ids: &[i64],
            country: &str,
        ) -> Result<crate::lookup::Presence, AppError> {
            assert_eq!(country, "ru");
            self.started.notify_one();
            let _permit = self.release.acquire().await.unwrap();
            Ok(crate::lookup::Presence {
                ids: ids.iter().copied().collect(),
                sizes: ids.iter().map(|id| (*id, 111)).collect(),
                min_os: ids.iter().map(|id| (*id, "17.0".into())).collect(),
            })
        }
    }

    fn purchase_phone() -> PhoneInfo {
        PhoneInfo {
            udid: "PHONE-A".into(),
            name: "Test iPhone".into(),
            ios_version: "18.0".into(),
            device_class: "iPhone".into(),
            product_type: "iPhone17,1".into(),
        }
    }

    #[tokio::test]
    async fn deferred_purchase_lookup_from_a_cannot_commit_b_state() {
        use tauri::Listener;

        let dir = tempfile::tempdir().unwrap();
        let runner = Arc::new(FakeRunner::new(vec![purchase_result(11)]));
        let lookup = Arc::new(DeferredLookup {
            started: tokio::sync::Notify::new(),
            release: tokio::sync::Semaphore::new(0),
        });
        let mut state = state_with_runner(runner, dir.path());
        state.lookup = lookup.clone();
        state.phones.lock().unwrap().last = vec![purchase_phone()];
        let app = tauri::test::mock_app();
        let events = Arc::new(AtomicUsize::new(0));
        let counted = events.clone();
        app.listen("purchases", move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
        });
        app.manage(state);
        load_purchases(app.handle().clone(), app.state::<AppState>())
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(1), lookup.started.notified())
            .await
            .expect("A lookup must be the final external await");

        {
            let state = app.state::<AppState>();
            state.set_account(Some(Account {
                email: "b@example.com".into(),
                name: "B".into(),
            }));
            *state.phone_taken.lock().unwrap() = Some(HashSet::from([999]));
            state.source.lock().unwrap().current = Some("PHONE-B".into());
            state.sizes.lock().unwrap().insert(999, 999);
            state.min_os.lock().unwrap().insert(999, "99.0".into());
            state.owned.lock().unwrap().insert(999, false);
        }
        lookup.release.add_permits(1);
        tokio::time::sleep(Duration::from_millis(50)).await;

        let state = app.state::<AppState>();
        assert_eq!(
            *state.phone_taken.lock().unwrap(),
            Some(HashSet::from([999])),
            "A purchase rows replaced B phone_taken after the final await"
        );
        assert_eq!(
            state.source.lock().unwrap().current.as_deref(),
            Some("PHONE-B"),
            "A source selection replaced B source state"
        );
        assert_eq!(state.sizes.lock().unwrap().get(&999), Some(&999));
        assert!(!state.sizes.lock().unwrap().contains_key(&11));
        assert!(!state.min_os.lock().unwrap().contains_key(&11));
        assert!(!state.owned.lock().unwrap().contains_key(&11));
        assert!(!state.latest.lock().unwrap().contains_key(&11));
        assert!(!state.owned_cache.entries("b@example.com").contains_key(&11));
        assert_eq!(events.load(Ordering::SeqCst), 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn logout_epoch_invalidation_is_atomic_with_purchase_account_commit() {
        let dir = tempfile::tempdir().unwrap();
        let runner = Arc::new(AuthBarrierRunner {
            started: tokio::sync::Notify::new(),
            release: tokio::sync::Semaphore::new(0),
        });
        let lookup = Arc::new(DeferredLookup {
            started: tokio::sync::Notify::new(),
            release: tokio::sync::Semaphore::new(0),
        });
        let mut state = state_with_runner(runner.clone(), dir.path());
        state.lookup = lookup.clone();
        state.phones.lock().unwrap().last = vec![purchase_phone()];
        let app = tauri::test::mock_app();
        app.manage(state);
        load_purchases(app.handle().clone(), app.state::<AppState>())
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(1), lookup.started.notified())
            .await
            .expect("A lookup must be in flight");

        // Purchase commit uses this mutex around its identity/epoch guard. Real logout must not
        // invalidate that epoch until the same critical section can be excluded.
        let state = app.state::<AppState>();
        let before = state.account_epoch.load(Ordering::SeqCst);
        let account = state.account.lock().unwrap();
        let logging_out = {
            let app = app.handle().clone();
            tokio::spawn(async move { app.state::<AppState>().sign_out().await })
        };
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(
            state.account_epoch.load(Ordering::SeqCst),
            before,
            "logout invalidated account_epoch while purchase commit owned account"
        );
        drop(account);

        tokio::time::timeout(Duration::from_secs(1), runner.started.notified())
            .await
            .expect("logout must reach fake auth revoke after account unlock");
        *state.phone_taken.lock().unwrap() = Some(HashSet::from([999]));
        state.source.lock().unwrap().current = Some("PHONE-B".into());
        state.sizes.lock().unwrap().insert(999, 999);
        state.min_os.lock().unwrap().insert(999, "99.0".into());
        lookup.release.add_permits(1);
        tokio::time::sleep(Duration::from_millis(50)).await;

        assert_eq!(
            *state.phone_taken.lock().unwrap(),
            Some(HashSet::from([999]))
        );
        assert_eq!(
            state.source.lock().unwrap().current.as_deref(),
            Some("PHONE-B")
        );
        assert_eq!(state.sizes.lock().unwrap().get(&999), Some(&999));
        assert!(!state.sizes.lock().unwrap().contains_key(&11));
        assert!(!state.min_os.lock().unwrap().contains_key(&11));
        runner.release.add_permits(1);
        logging_out.await.unwrap().unwrap();
        assert!(state.current_email().is_none());
        assert_eq!(
            state.source.lock().unwrap().current.as_deref(),
            Some("PHONE-B")
        );
        assert!(!state.sizes.lock().unwrap().contains_key(&11));
        assert!(!state.min_os.lock().unwrap().contains_key(&11));
    }

    #[tokio::test]
    async fn current_purchase_lookup_commits_and_emits_after_final_await() {
        use tauri::Listener;

        let dir = tempfile::tempdir().unwrap();
        let runner = Arc::new(FakeRunner::new(vec![purchase_result(11)]));
        let lookup = Arc::new(DeferredLookup {
            started: tokio::sync::Notify::new(),
            release: tokio::sync::Semaphore::new(0),
        });
        let mut state = state_with_runner(runner, dir.path());
        state.lookup = lookup.clone();
        state.phones.lock().unwrap().last = vec![purchase_phone()];
        let app = tauri::test::mock_app();
        let emitted = Arc::new(tokio::sync::Notify::new());
        let notify = emitted.clone();
        app.listen("purchases", move |_| notify.notify_one());
        app.manage(state);
        load_purchases(app.handle().clone(), app.state::<AppState>())
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(1), lookup.started.notified())
            .await
            .expect("lookup must be in flight");
        lookup.release.add_permits(1);
        tokio::time::timeout(Duration::from_secs(1), emitted.notified())
            .await
            .expect("current A result must emit");

        let state = app.state::<AppState>();
        assert_eq!(state.owned.lock().unwrap().get(&11), Some(&true));
        assert_eq!(state.sizes.lock().unwrap().get(&11), Some(&111));
        assert_eq!(
            state.min_os.lock().unwrap().get(&11).map(String::as_str),
            Some("17.0")
        );
        assert_eq!(
            state.source.lock().unwrap().current.as_deref(),
            Some("PHONE-A")
        );
        assert_eq!(
            *state.phone_taken.lock().unwrap(),
            Some(HashSet::from([11]))
        );
        assert!(state.owned_cache.entries("a@example.com").contains_key(&11));
    }

    #[tokio::test]
    async fn account_switch_at_post_run_checks_boundary_suppresses_a_purchases_event() {
        use tauri::Listener;

        let dir = tempfile::tempdir().unwrap();
        let state = state_with_runner(Arc::new(FakeRunner::new(vec![])), dir.path());
        let generation = state.purchases_gen.load(Ordering::SeqCst);
        let (email, epoch) = state.account_identity();
        let app = tauri::test::mock_app();
        let purchases = Arc::new(AtomicUsize::new(0));
        let counted = purchases.clone();
        app.listen("purchases", move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
        });
        app.manage(state);
        run_checks(app.handle().clone(), vec![], true).await;

        // Exact boundary after the real run_checks await: A captured rows/identity, B is now live.
        let state = app.state::<AppState>();
        state.set_account(Some(Account {
            email: "b@example.com".into(),
            name: "B".into(),
        }));
        let rows = RowsDto {
            history_rows: vec![],
            purchase_ids: None,
            rows: vec![],
            ru_check_failed: false,
            purchases_error: None,
            source_udid: None,
        };
        assert!(!emit_purchases_if_current(
            app.handle(),
            &state,
            generation,
            epoch,
            email.as_deref(),
            rows,
        ));
        assert_eq!(purchases.load(Ordering::SeqCst), 0);
    }

    #[derive(Clone, Copy)]
    enum AdmissionKind {
        Start,
        Resume,
        Retry,
    }

    #[derive(Clone, Copy)]
    enum TransitionKind {
        Logout,
        Switch,
        Forget,
    }

    /// `auth revoke` — барьер перехода; download сразу завершается ошибкой, чтобы retry получил
    /// реальное admitted-задание без устройства, сети и сохранённого входа.
    struct AuthBarrierRunner {
        started: tokio::sync::Notify,
        release: tokio::sync::Semaphore,
    }

    #[async_trait]
    impl IpaRunner for AuthBarrierRunner {
        async fn run(&self, args: &[String]) -> RunResult {
            match args.first().map(String::as_str) {
                Some("auth") => {
                    assert_eq!(args.get(1).map(String::as_str), Some("revoke"));
                    self.started.notify_one();
                    let _permit = self.release.acquire().await.unwrap();
                    RunResult {
                        stdout: "{\"success\":true}\n".into(),
                        exit_code: 0,
                        stderr: String::new(),
                    }
                }
                Some("list-purchases") => purchase_result(11),
                Some("download") => RunResult {
                    stdout: std::fs::read_to_string(concat!(
                        env!("CARGO_MANIFEST_DIR"),
                        "/tests/fixtures/ipatool/download-not-owned.jsonl"
                    ))
                    .unwrap(),
                    exit_code: 1,
                    stderr: String::new(),
                },
                other => panic!("unexpected fake ipatool call: {other:?}"),
            }
        }
    }

    async fn admission<R: Runtime>(app: &AppHandle<R>, kind: AdmissionKind) -> Result<(), ()> {
        let state = app.state::<AppState>();
        match kind {
            AdmissionKind::Start => start(
                app.clone(),
                state,
                vec![(11, "App".into())],
                true,
                Some(true),
                None,
            )
            .await
            .map(|_| ()),
            AdmissionKind::Resume => resume_pending(app.clone(), state, Some(true))
                .await
                .map(|_| ()),
            AdmissionKind::Retry => retry(app.clone(), state, 11).await,
        }
    }

    async fn transition<R: Runtime>(
        app: &AppHandle<R>,
        kind: TransitionKind,
    ) -> Result<(), UiError> {
        let state = app.state::<AppState>();
        match kind {
            TransitionKind::Logout => logout(state).await,
            TransitionKind::Switch => switch_account(app.clone(), state).await.map(|_| ()),
            TransitionKind::Forget => forget_account(state, "a@example.com".into())
                .await
                .map(|_| ()),
        }
    }

    fn pending_fixture(state: &AppState) {
        state.pending.release(vec![PendingJob {
            track_id: 11,
            name: "App".into(),
            download_only: true,
            version: None,
            udid: None,
            account: "a@example.com".into(),
            seq: 1,
            size_bytes: Some(100),
        }]);
        state.pending.sync(&[]);
    }

    /// Смена входа уже держит `auth_ops` в `auth revoke`. Запрос старого экрана входит после неё,
    /// ждёт и обязан отказать: ни queue reservation, ни metadata/durable-state после перехода.
    #[tokio::test]
    async fn start_and_resume_admission_is_stale_after_logout_switch_and_forget() {
        for admission_kind in [AdmissionKind::Start, AdmissionKind::Resume] {
            for transition_kind in [
                TransitionKind::Logout,
                TransitionKind::Switch,
                TransitionKind::Forget,
            ] {
                let dir = tempfile::tempdir().unwrap();
                let runner = Arc::new(AuthBarrierRunner {
                    started: tokio::sync::Notify::new(),
                    release: tokio::sync::Semaphore::new(0),
                });
                let state = state_with_runner(runner.clone(), dir.path());
                state.queue.pause();
                if matches!(admission_kind, AdmissionKind::Resume) {
                    pending_fixture(&state);
                }
                let app = tauri::test::mock_app();
                app.manage(state);
                let changing = {
                    let app = app.handle().clone();
                    tokio::spawn(async move { transition(&app, transition_kind).await })
                };
                tokio::time::timeout(Duration::from_secs(1), runner.started.notified())
                    .await
                    .expect("auth transition must hold its barrier");
                let admitting = {
                    let app = app.handle().clone();
                    tokio::spawn(async move { admission(&app, admission_kind).await })
                };
                tokio::task::yield_now().await;
                runner.release.add_permits(1);

                changing.await.unwrap().unwrap_or_else(|e| {
                    panic!("auth transition was rejected by a stale request: {e:?}")
                });
                assert!(
                    admitting.await.unwrap().is_err(),
                    "stale command was admitted after the auth transition"
                );
                let state = app.state::<AppState>();
                assert!(state.current_email().is_none());
                assert!(state.jobs.lock().unwrap().is_empty());
                assert!(state.names.lock().unwrap().is_empty());
                assert!(state.job_meta.lock().unwrap().is_empty());
                assert!(state.downloads.lock().unwrap().is_empty());
                assert!(state.run.lock().unwrap().is_none());
                assert!(!state.queue.has_account_download());
                if matches!(admission_kind, AdmissionKind::Resume)
                    && !matches!(transition_kind, TransitionKind::Forget)
                {
                    assert_eq!(
                        state
                            .pending
                            .offered("a@example.com", &HashSet::new())
                            .len(),
                        1,
                        "stale resume claimed durable pending state"
                    );
                }
            }
        }
    }

    async fn finish_failed_download(state: &AppState) {
        tokio::time::timeout(Duration::from_secs(1), async {
            while state.queue.has_account_download() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("failed download must leave the active queue guard");
        state.downloads.lock().unwrap().remove(&11);
        state.jobs.lock().unwrap().insert(
            11,
            JobState::Failed {
                error: AppError::NotPurchased,
                saved: None,
            },
        );
    }

    #[tokio::test]
    async fn retry_admission_is_stale_after_logout_switch_and_forget() {
        for transition_kind in [
            TransitionKind::Logout,
            TransitionKind::Switch,
            TransitionKind::Forget,
        ] {
            let dir = tempfile::tempdir().unwrap();
            let runner = Arc::new(AuthBarrierRunner {
                started: tokio::sync::Notify::new(),
                release: tokio::sync::Semaphore::new(0),
            });
            let state = state_with_runner(runner.clone(), dir.path());
            let app = tauri::test::mock_app();
            app.manage(state);
            admission(app.handle(), AdmissionKind::Start).await.unwrap();
            finish_failed_download(&app.state::<AppState>()).await;
            app.state::<AppState>().queue.pause();
            let before = app.state::<AppState>().jobs.lock().unwrap().clone();

            let changing = {
                let app = app.handle().clone();
                tokio::spawn(async move { transition(&app, transition_kind).await })
            };
            tokio::time::timeout(Duration::from_secs(1), runner.started.notified())
                .await
                .expect("auth transition must hold its barrier");
            let retrying = {
                let app = app.handle().clone();
                tokio::spawn(async move { admission(&app, AdmissionKind::Retry).await })
            };
            tokio::task::yield_now().await;
            runner.release.add_permits(1);

            changing
                .await
                .unwrap()
                .unwrap_or_else(|e| panic!("auth transition was rejected by stale retry: {e:?}"));
            assert!(retrying.await.unwrap().is_err());
            let state = app.state::<AppState>();
            assert_eq!(*state.jobs.lock().unwrap(), before);
            assert!(state.downloads.lock().unwrap().is_empty());
            assert!(!state.queue.has_account_download());
        }
    }

    #[tokio::test]
    async fn same_account_retry_and_negative_copy_retry_remain_actionable() {
        let dir = tempfile::tempdir().unwrap();
        let runner = Arc::new(AuthBarrierRunner {
            started: tokio::sync::Notify::new(),
            release: tokio::sync::Semaphore::new(0),
        });
        let state = state_with_runner(runner, dir.path());
        let app = tauri::test::mock_app();
        app.manage(state);
        admission(app.handle(), AdmissionKind::Start).await.unwrap();
        finish_failed_download(&app.state::<AppState>()).await;
        app.state::<AppState>().queue.pause();

        admission(app.handle(), AdmissionKind::Retry).await.unwrap();
        assert!(app.state::<AppState>().queue.has_account_download());

        let state = app.state::<AppState>();
        state.queue.drop_pending();
        state.downloads.lock().unwrap().clear();
        state.jobs.lock().unwrap().clear();
        state.set_account(None);
        let path = dir.path().join("copy.ipa");
        state
            .copy_paths
            .lock()
            .unwrap()
            .insert(-9, (path.clone(), "UDID-1".into()));
        state.jobs.lock().unwrap().insert(
            -9,
            JobState::Failed {
                error: AppError::Timeout,
                saved: Some(path),
            },
        );
        retry(app.handle().clone(), state.clone(), -9)
            .await
            .unwrap();
        assert_eq!(state.jobs.lock().unwrap().get(&-9), Some(&JobState::Queued));
    }

    /// Два входа подряд: захват A ждёт окно Keychain, B уже готов войти. Общий owned guard
    /// не даёт B перезаписать `~/.ipatool`, пока A не захвачен и не сохранён.
    #[tokio::test]
    async fn delayed_post_login_save_cannot_capture_the_next_account() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(MemStore::default());
        let auth = Arc::new(MemAuth::default());
        let sessions = Arc::new(Sessions::new(
            dir.path().join("accounts.json"),
            store,
            auth.clone(),
            crate::accounts::CHUNK_MAC,
        ));
        let session = Arc::new(Session::new(Arc::new(FakeRunner::new(vec![])), vec![]));
        let auth_ops = Arc::new(tokio::sync::Mutex::new(()));
        let a = "a@example.com";
        let b = "b@example.com";
        *auth.account.lock().unwrap() = Some(b"opaque-a".to_vec());
        *auth.cookies.lock().unwrap() = Some(b"cookie-a".to_vec());
        *auth.read_hang.lock().unwrap() = Some(Duration::from_millis(200));

        let first = tokio::spawn(post_login_save(
            session.clone(),
            sessions.clone(),
            a.to_string(),
            auth_ops.clone().lock_owned().await,
        ));
        tokio::time::sleep(Duration::from_millis(30)).await;
        let second = {
            let auth = auth.clone();
            let auth_ops = auth_ops.clone();
            let session = session.clone();
            let sessions = sessions.clone();
            tokio::spawn(async move {
                let turn = auth_ops.lock_owned().await;
                *auth.account.lock().unwrap() = Some(b"opaque-b".to_vec());
                *auth.cookies.lock().unwrap() = Some(b"cookie-b".to_vec());
                post_login_save(session, sessions, b.to_string(), turn).await
            })
        };
        first.await.unwrap().unwrap();
        second.await.unwrap().unwrap();
        assert_eq!(
            sessions.snapshot_of(a).unwrap(),
            Some(Raw {
                account: Some(b"opaque-a".to_vec()),
                cookies: Some(b"cookie-a".to_vec())
            })
        );
        assert_eq!(
            sessions.snapshot_of(b).unwrap(),
            Some(Raw {
                account: Some(b"opaque-b".to_vec()),
                cookies: Some(b"cookie-b".to_vec())
            })
        );
    }

    #[tokio::test]
    async fn post_login_timeout_keeps_auth_guard_until_blocking_save_exits() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(MemStore::default());
        let auth = Arc::new(MemAuth::default());
        let sessions = Arc::new(Sessions::new(
            dir.path().join("accounts.json"),
            store,
            auth.clone(),
            crate::accounts::CHUNK_MAC,
        ));
        let limits = crate::ipatool::session::Limits {
            keychain_run: Duration::from_millis(80),
            keychain_hint: Duration::from_millis(10),
            ..crate::ipatool::session::LIMITS
        };
        let session =
            Arc::new(Session::new(Arc::new(FakeRunner::new(vec![])), vec![]).with_limits(limits));
        let auth_ops = Arc::new(tokio::sync::Mutex::new(()));
        *auth.account.lock().unwrap() = Some(b"opaque-a".to_vec());
        *auth.read_hang.lock().unwrap() = Some(Duration::from_millis(400));

        let save = tokio::spawn(post_login_save(
            session,
            sessions,
            "a@example.com".to_string(),
            auth_ops.clone().lock_owned().await,
        ));
        assert_eq!(save.await.unwrap(), Err(AppError::KeychainWaiting));
        let second =
            tokio::time::timeout(Duration::from_millis(40), auth_ops.clone().lock_owned()).await;
        assert!(
            second.is_err(),
            "auth_ops was released while the canceled blocking save was still running"
        );
        let turn = tokio::time::timeout(Duration::from_secs(1), auth_ops.lock_owned())
            .await
            .expect("guard must be released after closure exit");
        drop(turn);
    }

    #[test]
    fn classify_search_term_matches_ts_rules() {
        assert_eq!(
            classify_search_term(" 349863564 "),
            SearchTermKind::Numeric("349863564".into())
        );
        assert_eq!(
            classify_search_term("id349863564"),
            SearchTermKind::Numeric("349863564".into())
        );
        assert_eq!(
            classify_search_term("000000"),
            SearchTermKind::Text("000000".into())
        );
        assert_eq!(
            classify_search_term("com.example.my_app"),
            SearchTermKind::Bundle("com.example.my_app".into())
        );
        assert_eq!(
            classify_search_term("Maps.me"),
            SearchTermKind::Bundle("Maps.me".into())
        );
    }

    #[tokio::test]
    async fn home_screen_apps_uses_hub_and_rejects_while_installing() {
        let dir = tempfile::tempdir().unwrap();
        let state = state_with_runner(Arc::new(FakeRunner::new(vec![])), dir.path());
        assert!(
            home_screen_apps_inner(&state, "U1")
                .await
                .unwrap()
                .is_empty()
        );
        state
            .jobs
            .lock()
            .unwrap()
            .insert(1, JobState::Installing { percent: 10 });
        let err = home_screen_apps_inner(&state, "U1").await.unwrap_err();
        assert!(matches!(err, AppError::DeviceRejected { .. }));
    }

    #[tokio::test]
    async fn load_catalog_rows_hydrates_owned_cache_and_on_demand_check_skips_unrelated_stale() {
        let dir = tempfile::tempdir().unwrap();
        let runner = Arc::new(FakeRunner::new(vec![versions_result(), metadata_result()]));
        let state = state_with_runner(runner.clone(), dir.path());
        *state.catalog.write().await = vec![
            RemovedApp {
                track_id: 492224193,
                name: "СберБанк Онлайн".into(),
                aliases: vec![],
                letter: "С".into(),
                color: "#21A038".into(),
                source: "test".into(),
                status: None,
                seller: None,
                ipad_only: false,
                category: Some("bank".into()),
                disguised: false,
            },
            RemovedApp {
                track_id: 477153628,
                name: "Старый Сбер".into(),
                aliases: vec![],
                letter: "С".into(),
                color: "#21A038".into(),
                source: "test".into(),
                status: None,
                seller: None,
                ipad_only: false,
                category: Some("bank".into()),
                disguised: false,
            },
        ];
        let now = owned_cache::now();
        let stale_ts = now.saturating_sub(owned_cache::TTL_SECS + 60);
        let generation = state.owned_cache.generation("a@example.com");
        assert!(state.owned_cache.put_if(
            "a@example.com",
            [
                (
                    492224193,
                    Entry {
                        owned: true,
                        checked_at: stale_ts,
                        version: Some("15.0".into()),
                        gone: false,
                        gone_gen: 0,
                    },
                ),
                (
                    477153628,
                    Entry {
                        owned: false,
                        checked_at: stale_ts,
                        version: None,
                        gone: false,
                        gone_gen: 0,
                    },
                ),
            ],
            now,
            generation,
        ));
        // Очищаем in-memory owned, чтобы проверить гидратацию именно в load_catalog_rows.
        state.owned.lock().unwrap().clear();
        state.latest.lock().unwrap().clear();

        let app = tauri::test::mock_app();
        app.manage(state);
        let dto = load_catalog_rows(app.state::<AppState>()).await.unwrap();
        let sber = dto.rows.iter().find(|r| r.track_id == 492224193).unwrap();
        assert_eq!(sber.owned, Some(true));
        assert_eq!(sber.available_version.as_deref(), Some("15.0"));

        // Точечный check_owned с одним ID (recheck = None) не перепроверяет посторонние устаревшие записи.
        check_owned(app.handle().clone(), vec![492224193], None)
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(80)).await;
        let calls = runner.calls();
        assert!(!calls.is_empty());
        assert!(
            calls
                .iter()
                .all(|args| !args.iter().any(|a| a == "477153628")),
            "unexpected calls for unrelated stale catalog app: {calls:?}"
        );
    }

    #[tokio::test]
    async fn privacy_import_saves_history_and_isolates_account_switch() {
        let dir = tempfile::tempdir().unwrap();
        let state = state_with_runner(Arc::new(FakeRunner::new(vec![])), dir.path());
        *state.account.lock().unwrap() = Some(crate::ipatool::session::Account {
            email: "a@example.com".into(),
            name: "A".into(),
        });
        let epoch_a = state.account_epoch.load(Ordering::SeqCst);
        let gen_a = state.history_store.generation("a@example.com");
        let dto = import_privacy_items_inner(
            &state,
            Some("a@example.com".into()),
            epoch_a,
            gen_a,
            vec![crate::history::Found {
                id: 417281773,
                name: Some("Авито".into()),
                date: Some("2022-04-14".into()),
            }],
        )
        .await;
        assert_eq!((dto.found, dto.added, dto.rows.len()), (1, 1, 1));
        assert_eq!(dto.rows[0].purchased_at.as_deref(), Some("2022-04-14"));
        assert_eq!(state.history_store.found("a@example.com").len(), 1);

        // Поздний результат от аккаунта A после смены эпохи не попадает на экран B,
        // но остаётся сохранён в истории A.
        let epoch_b = state.account_epoch.fetch_add(1, Ordering::SeqCst) + 1;
        *state.account.lock().unwrap() = Some(crate::ipatool::session::Account {
            email: "b@example.com".into(),
            name: "B".into(),
        });
        let stale = import_privacy_items_inner(
            &state,
            Some("a@example.com".into()),
            epoch_a,
            gen_a,
            vec![crate::history::Found {
                id: 833449999,
                name: Some("Звук".into()),
                date: None,
            }],
        )
        .await;
        assert_eq!(stale.found, 1);
        assert_eq!(stale.added, 0);
        assert!(stale.rows.is_empty());
        assert_eq!(state.history_store.found("a@example.com").len(), 2);
        assert!(state.history_store.found("b@example.com").is_empty());
        assert_eq!(state.account_epoch.load(Ordering::SeqCst), epoch_b);
    }
}
