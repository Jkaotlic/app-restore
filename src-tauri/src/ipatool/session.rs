//! Сессия ipatool: вход, список покупок, скачивание, выход. Повторы и разбор вывода внутри.
use super::output::{IpaOutcome, OwnedApp, parse_output};
use super::runner::{Args, IpaRunner, RunResult};
use crate::errors::AppError;
use crate::retry::{APPLE_DELAYS, with_retry_notify, with_retry_notify_if};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Сроки ожидания. Запуск, переросший срок, обрывается: будущее `run` бросается, а
/// `SidecarRunner` при этом убивает процесс ipatool. Очередь замка — сколько ждать своей очереди.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Короткие запросы к Apple: вход проверить, покупки, версии, выход.
    pub quick_run: Duration,
    /// Очередь коротких: дольше обычно значит зависшую связку ключей у предыдущего шага.
    pub quick_wait: Duration,
    /// Вход: включает холодную подготовку компонентов Apple и проверку аккаунта.
    pub login_run: Duration,
    /// Вход ждёт своей очереди недолго: человек смотрит на «Входим…».
    pub login_wait: Duration,
    /// Скачивание: страховка от вечного зависания; простой без роста ловит очередь (`queue`).
    pub download_run: Duration,
    /// Шаг со связкой ключей (`exclusive`): дольше — сдаёмся (`KeychainWaiting`).
    pub keychain_run: Duration,
    /// Дольше этого шаг со связкой ключей — скорее всего, macOS спрашивает разрешение: подсказка
    /// человеку (`exclusive_cancelable`), ожидание продолжается.
    pub keychain_hint: Duration,
    /// Очередь шага со связкой ключей.
    pub keychain_wait: Duration,
}

pub const LIMITS: Limits = Limits {
    quick_run: Duration::from_secs(90),
    quick_wait: Duration::from_secs(15 * 60),
    login_run: Duration::from_secs(10 * 60),
    login_wait: Duration::from_secs(30),
    download_run: Duration::from_secs(4 * 3600),
    keychain_run: Duration::from_secs(180),
    keychain_hint: Duration::from_secs(20),
    keychain_wait: Duration::from_secs(30),
};

/// Сколько покупок просим за раз: на macOS пропатченный ipatool отдаёт до 10 000 за один
/// запуск вместо повторных выкачиваний DAAP по 100 штук; на Windows 100 (плюс мягкий откат).
pub(crate) const PURCHASES_PAGE_LIMIT: u32 = if cfg!(target_os = "macos") {
    10_000
} else {
    100
};

/// Ответ ipatool не того вида: в подробности только вид (`LoggedIn`, `Purchases`…). Поля не
/// пишутся — в `LoggedIn` настоящие имя и адрес человека.
fn unexpected(o: &IpaOutcome) -> AppError {
    let full = format!("{o:?}");
    let kind = full.split([' ', '{', '(']).next().unwrap_or_default();
    AppError::Unknown {
        detail: format!("неожиданный ответ ipatool: {kind}"),
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Account {
    pub email: String,
    pub name: String,
}

pub struct Session {
    runner: Arc<dyn IpaRunner>,
    extra_args: Vec<String>,
    delays: Vec<Duration>,
    /// ipatool запускается строго по одному: общий Keychain и токен не любят параллельных вызовов.
    /// Замок держится на время одного запуска, поэтому check_owned и load_purchases идут вперемешку.
    one_at_a_time: Arc<tokio::sync::Mutex<()>>,
    limits: Limits,
    /// Файл cookies ipatool: испорченный (ipatool падает на старте) откладываем и повторяем вызов.
    cookies: Option<PathBuf>,
    /// Вход мёртв: токен истёк, и тихий перевход ipatool по сохранённому паролю не вышел (нужен код
    /// 2FA или пароль сменили). Каждый такой перевход — вход в Apple ID, и Apple шлёт «Попытку
    /// входа» на все устройства аккаунта, поэтому дальше запросы к Apple не запускаются
    /// (`NotLoggedIn`) до входа человеком или смены записи входа (`exclusive*`).
    login_dead: Arc<AtomicBool>,
    /// Apply действительно записал candidate, но token ещё не подтверждён. Этот флаг разрешает
    /// одну проверку candidate при старом dead-marker; сам по себе marker не снимает.
    replacement_pending: Arc<AtomicBool>,
    /// Отметка «вход мёртв» между запусками (`login-dead` в папке данных): без неё каждый запуск
    /// программы начинался бы ещё одним перевходом сохранённым паролем — и ещё одной «Попыткой
    /// входа» на все устройства. Стирается успешным входом и сменой записи входа.
    /// `None` — не persists (тесты).
    dead_marker: Option<PathBuf>,
}

/// Какой срок у запуска (`Limits`).
#[derive(Clone, Copy)]
enum Kind {
    Quick,
    Login,
    Download,
}

impl Session {
    pub fn new(runner: Arc<dyn IpaRunner>, extra_args: Vec<String>) -> Self {
        Self {
            runner,
            extra_args,
            delays: APPLE_DELAYS.to_vec(),
            one_at_a_time: Arc::default(),
            limits: LIMITS,
            cookies: None,
            login_dead: Arc::new(AtomicBool::new(false)),
            replacement_pending: Arc::new(AtomicBool::new(false)),
            dead_marker: None,
        }
    }

    pub fn with_cookies(mut self, path: PathBuf) -> Self {
        self.cookies = Some(path);
        self
    }

    /// Отметка мёртвого входа между запусками; её наличие на старте = вход мёртв сразу,
    /// без единого обращения к Apple.
    pub fn with_dead_marker(mut self, path: PathBuf) -> Self {
        if path.exists() {
            self.login_dead.store(true, Ordering::SeqCst);
        }
        self.dead_marker = Some(path);
        self
    }

    /// Вход мёртв: Apple отверг сохранённый пароль, вручную входить заново.
    pub fn login_dead(&self) -> bool {
        self.login_dead.load(Ordering::SeqCst)
    }

    /// Вердикт «вход мёртв»/«вход жив» — и в памяти, и в отметке на диске (между запусками).
    fn set_dead(&self, v: bool) {
        Self::set_dead_parts(&self.login_dead, self.dead_marker.as_ref(), v);
    }

    fn set_dead_parts(login_dead: &AtomicBool, dead_marker: Option<&PathBuf>, v: bool) {
        login_dead.store(v, Ordering::SeqCst);
        let Some(p) = dead_marker else { return };
        let res = if v {
            std::fs::write(p, b"")
        } else {
            std::fs::remove_file(p)
        };
        // удалить уже отсутствующую отметку — не ошибка
        if let Err(e) = res
            && !(!v && e.kind() == std::io::ErrorKind::NotFound)
        {
            crate::log::write("login-dead marker", &e.to_string());
        }
    }

    /// ipatool не читает свой файл cookies (`cannot load cookies`) — откладываем файл рядом.
    /// `true`, если отложили и вызов стоит повторить.
    fn set_aside_broken_cookies(&self, res: &RunResult) -> bool {
        let Some(path) = &self.cookies else {
            return false;
        };
        if !(res.stderr.contains("cannot load cookies")
            || res.stdout.contains("cannot load cookies"))
        {
            return false;
        }
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let aside = path.with_file_name(format!("cookies.broken-{secs}"));
        match std::fs::rename(path, &aside) {
            Ok(()) => {
                crate::log::write("ipatool", "cookies file unreadable, moved aside");
                true
            }
            Err(e) => {
                crate::log::write(
                    "ipatool",
                    &format!("cookies file unreadable, not moved: {}", e.kind()),
                );
                false
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn with_limits(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }

    /// Своя очередь к ipatool не дольше `wait`; не дождались — `Busy` (идёт скачивание или
    /// предыдущий шаг ждёт связку ключей).
    async fn turn(&self, wait: Duration) -> Result<tokio::sync::OwnedMutexGuard<()>, AppError> {
        tokio::time::timeout(wait, self.one_at_a_time.clone().lock_owned())
            .await
            .map_err(|_| AppError::Busy)
    }

    #[cfg(test)]
    pub(crate) fn with_delays(mut self, delays: Vec<Duration>) -> Self {
        self.delays = delays;
        self
    }

    /// Один вызов ipatool: глобальные флаги и extra_args добавляются сюда, вывод разбирается.
    async fn call(&self, args: Vec<String>) -> Result<IpaOutcome, AppError> {
        self.call_as(Kind::Quick, args).await
    }

    async fn call_as(&self, kind: Kind, args: Vec<String>) -> Result<IpaOutcome, AppError> {
        self.call_marked(kind, args, None).await
    }

    /// `call_as`; `started` ставится в `true`, когда очередь к ipatool дошла и он запущен.
    async fn call_marked(
        &self,
        kind: Kind,
        args: Vec<String>,
        started: Option<&AtomicBool>,
    ) -> Result<IpaOutcome, AppError> {
        self.call_marked_impl(kind, args, started, false).await
    }

    async fn call_marked_impl(
        &self,
        kind: Kind,
        mut args: Vec<String>,
        started: Option<&AtomicBool>,
        allow_dead_replacement: bool,
    ) -> Result<IpaOutcome, AppError> {
        args.extend(["--non-interactive", "--format", "json"].map(String::from));
        args.extend(self.extra_args.iter().cloned());
        let args = Args(args);
        // `auth …` (вход человека, проверка записи, выход): тихого перевхода в них нет — не держим
        let store = args.0[0] != "auth";
        let login = args.0.len() >= 2 && args.0[0] == "auth" && args.0[1] == "login";
        if store && !allow_dead_replacement && self.login_dead.load(Ordering::SeqCst) {
            return Err(AppError::NotLoggedIn);
        }
        let l = self.limits;
        let (wait, run) = match kind {
            Kind::Quick => (l.quick_wait, l.quick_run),
            Kind::Login => (l.login_wait, l.login_run),
            Kind::Download => (l.quick_wait.max(l.download_run), l.download_run),
        };
        // Решение о мёртвом входе — под замком: смена записи входа (`exclusive*`) его не перебьёт.
        let _turn = self.turn(wait).await?;
        if store && !allow_dead_replacement && self.login_dead.load(Ordering::SeqCst) {
            return Err(AppError::NotLoggedIn);
        }
        let res = {
            // флаг поднят только на время этого запуска: пауза повтора и очередь — не простой
            struct Running<'a>(Option<&'a AtomicBool>);
            impl Drop for Running<'_> {
                fn drop(&mut self) {
                    if let Some(f) = self.0 {
                        f.store(false, Ordering::SeqCst);
                    }
                }
            }
            if let Some(f) = started {
                f.store(true, Ordering::SeqCst);
            }
            let _running = Running(started);
            let mut repeated = false;
            loop {
                let r = match tokio::time::timeout(run, self.runner.run(&args.0)).await {
                    Ok(r) => r,
                    Err(_) => {
                        // команду без аргументов: среди них может быть пароль
                        crate::log::write(
                            "ipatool",
                            &format!(
                                "{} {}: no answer in {} s, stopped",
                                args.0[0],
                                args.0.get(1).map_or("", |s| s.as_str()),
                                run.as_secs()
                            ),
                        );
                        return Err(AppError::Timeout);
                    }
                };
                if repeated || !self.set_aside_broken_cookies(&r) {
                    break r;
                }
                repeated = true;
            }
        };
        if res.stdout.trim().is_empty() && !res.stderr.trim().is_empty() {
            return Err(AppError::Unknown {
                detail: res.stderr.trim().chars().take(300).collect(),
            });
        }
        match parse_output(&res.stdout, res.exit_code) {
            Err(AppError::AuthCodeRequired | AppError::WrongCredentials) if store => {
                self.set_dead(true);
                crate::log::write(
                    "ipatool",
                    &format!(
                        "{}: login expired, silent re-login refused; Apple calls stopped until sign-in",
                        args.0[0]
                    ),
                );
                Err(AppError::NotLoggedIn)
            }
            r @ Ok(IpaOutcome::LoggedIn { .. }) if login => {
                self.replacement_pending.store(false, Ordering::SeqCst);
                self.set_dead(false);
                r
            }
            r => r,
        }
    }

    /// `f` в отдельном потоке, пока ни один запуск ipatool не идёт и не начнётся: для смены
    /// записи входа и cookies (`accounts`). Связка ключей молчит дольше `keychain_run` (macOS
    /// показал окно разрешения, возможно за окном программы) — `KeychainWaiting`; `f` при этом
    /// доделывается в фоне и держит замок до конца: ipatool не читает вход посреди записи.
    pub async fn exclusive<T: Send + 'static>(
        &self,
        f: impl FnOnce() -> T + Send + 'static,
    ) -> Result<T, AppError> {
        let pending = self.replacement_pending.clone();
        self.exclusive_inner(
            move |_| {
                pending.store(false, Ordering::SeqCst);
                f()
            },
            &|| {},
        )
        .await
    }

    /// `exclusive` с подсказкой `on_slow` через `keychain_hint` (окно macOS); ожидание идёт дальше.
    pub async fn exclusive_hinted<T: Send + 'static>(
        &self,
        f: impl FnOnce() -> T + Send + 'static,
        on_slow: &(dyn Fn() + Send + Sync),
    ) -> Result<T, AppError> {
        let pending = self.replacement_pending.clone();
        self.exclusive_inner(
            move |_| {
                pending.store(false, Ordering::SeqCst);
                f()
            },
            on_slow,
        )
        .await
    }

    /// Только реальный apply candidate-снимка. Успешная запись разрешает последующую проверку
    /// token при прежнем dead-marker, но не стирает его до подтверждения живого candidate.
    pub(crate) async fn exclusive_replace_hinted(
        &self,
        f: impl FnOnce() -> Result<(), String> + Send + 'static,
        on_slow: &(dyn Fn() + Send + Sync),
    ) -> Result<Result<(), String>, AppError> {
        let pending = self.replacement_pending.clone();
        self.exclusive_inner(
            move |_| {
                pending.store(false, Ordering::SeqCst);
                let result = f();
                if result.is_ok() {
                    pending.store(true, Ordering::SeqCst);
                }
                result
            },
            on_slow,
        )
        .await
    }

    /// Подтверждение привязано к фактически успешному apply, а не к no-op/rollback/forget.
    pub(crate) fn confirm_live_replacement(&self) {
        if self.replacement_pending.swap(false, Ordering::SeqCst) {
            self.set_dead(false);
        }
    }

    pub(crate) fn reject_replacement(&self) {
        self.replacement_pending.store(false, Ordering::SeqCst);
    }

    /// Только чтение записи входа/снимка с подсказкой про окно macOS; dead-login сохраняется.
    pub async fn exclusive_read_hinted<T: Send + 'static>(
        &self,
        f: impl FnOnce() -> T + Send + 'static,
        on_slow: &(dyn Fn() + Send + Sync),
    ) -> Result<T, AppError> {
        self.exclusive_inner(move |_| f(), on_slow).await
    }

    /// Как `exclusive_read`, но по истечении срока `f` получает кооперативную отмену (`true` во
    /// флаге). Замок всё равно держится до фактического выхода блокирующего `f`: отмена не даёт
    /// поздней записи пересечься со следующим запуском ipatool. `on_slow` — один раз через
    /// `keychain_hint`, если шаг ещё идёт (подсказка про окно macOS); ожидание не прерывается.
    pub async fn exclusive_cancelable<T: Send + 'static>(
        &self,
        f: impl FnOnce(&AtomicBool) -> T + Send + 'static,
        on_slow: &(dyn Fn() + Send + Sync),
    ) -> Result<T, AppError> {
        self.exclusive_inner(f, on_slow).await
    }

    async fn exclusive_inner<T: Send + 'static>(
        &self,
        f: impl FnOnce(&AtomicBool) -> T + Send + 'static,
        on_slow: &(dyn Fn() + Send + Sync),
    ) -> Result<T, AppError> {
        let turn = self.turn(self.limits.keychain_wait).await?;
        let cancel = Arc::new(AtomicBool::new(false));
        let c = cancel.clone();
        // Dead-marker меняют только manual login и подтверждённый живой replacement. Даже после
        // KeychainWaiting closure лишь помечает фактический apply через replacement_pending.
        let mut job = tokio::task::spawn_blocking(move || f(&c));
        let deadline = tokio::time::Instant::now() + self.limits.keychain_run;
        let early = if self.limits.keychain_hint < self.limits.keychain_run {
            match tokio::time::timeout(self.limits.keychain_hint, &mut job).await {
                Ok(done) => Some(done),
                Err(_) => {
                    crate::log::write(
                        "keychain",
                        &format!(
                            "still waiting after {} s (macOS permission dialog?)",
                            self.limits.keychain_hint.as_secs()
                        ),
                    );
                    on_slow();
                    None
                }
            }
        } else {
            None
        };
        let outcome = match early {
            Some(done) => Ok(done),
            None => tokio::time::timeout_at(deadline, &mut job).await,
        };
        match outcome {
            Ok(Ok(v)) => Ok(v),
            Ok(Err(e)) => std::panic::resume_unwind(e.into_panic()),
            Err(_) => {
                crate::log::write(
                    "keychain",
                    &format!(
                        "no answer in {} s (macOS permission dialog?)",
                        self.limits.keychain_run.as_secs()
                    ),
                );
                cancel.store(true, Ordering::SeqCst);
                tokio::spawn(async move {
                    let _ = job.await;
                    drop(turn);
                });
                Err(AppError::KeychainWaiting)
            }
        }
    }

    async fn call_retry(&self, args: Vec<String>) -> Result<IpaOutcome, AppError> {
        self.call_retry_allow_dead(args, false).await
    }

    async fn call_retry_allow_dead(
        &self,
        args: Vec<String>,
        allow_dead_replacement: bool,
    ) -> Result<IpaOutcome, AppError> {
        with_retry_notify_if(&self.delays, &|_| {}, &|| true, || {
            self.call_marked_impl(Kind::Quick, args.clone(), None, allow_dead_replacement)
        })
        .await
    }

    async fn call_retry_if(
        &self,
        args: Vec<String>,
        current: &(dyn Fn() -> bool + Send + Sync),
    ) -> Result<IpaOutcome, AppError> {
        with_retry_notify_if(&self.delays, &|_| {}, current, || self.call(args.clone())).await
    }

    fn account(outcome: IpaOutcome) -> Result<Account, AppError> {
        match outcome {
            IpaOutcome::LoggedIn { email, name } => Ok(Account { email, name }),
            o => Err(unexpected(&o)),
        }
    }

    pub async fn login(
        &self,
        email: &str,
        password: &str,
        code: Option<String>,
    ) -> Result<Account, AppError> {
        let mut args = ["auth", "login", "-e", email, "-p", password]
            .map(String::from)
            .to_vec();
        if let Some(c) = code {
            args.extend(["--auth-code".to_string(), c]);
        }
        // Без повторов: пароль уходит в ipatool один раз на действие пользователя,
        // повтор мог бы сжечь одноразовый код 2FA.
        Self::account(self.call_as(Kind::Login, args).await?)
    }

    /// `Ok(None)`, если входа нет: это нормальное состояние, не сбой.
    pub async fn info(&self) -> Result<Option<Account>, AppError> {
        match self.call_retry(vec!["auth".into(), "info".into()]).await {
            Ok(o) => Self::account(o).map(Some),
            Err(AppError::NotLoggedIn) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Все покупки для iPhone, по `PURCHASES_PAGE_LIMIT` на страницу (на macOS до 10 000, с
    /// автоматическим откатом на 100). `on_page(страница, всего покупок)` после каждой.
    /// `current()` вернул false — цепочка устарела (новый `load_purchases` или выход): после текущей
    /// страницы останавливаемся с `Err(Unknown "purchases cancelled")`.
    pub async fn all_purchases(
        &self,
        on_page: &(dyn Fn(u32, u32) + Send + Sync),
        current: &(dyn Fn() -> bool + Send + Sync),
    ) -> Result<Vec<OwnedApp>, AppError> {
        const MAX_PAGES: u32 = 1000;
        let mut all: Vec<OwnedApp> = Vec::new();
        let mut total_seen = 0usize;
        let mut limit = PURCHASES_PAGE_LIMIT;
        let mut page = 1u32;
        while page <= MAX_PAGES {
            let args = [
                "list-purchases",
                "--platform",
                "iphone",
                "-l",
                &limit.to_string(),
                "-p",
                &page.to_string(),
            ]
            .map(String::from)
            .to_vec();
            let outcome = match self.call_retry_if(args, current).await {
                Ok(outcome) => outcome,
                Err(AppError::Unknown { detail })
                    if current()
                        && page == 1
                        && limit > 100
                        && detail
                            .to_ascii_lowercase()
                            .contains("max results must not exceed") =>
                {
                    limit = 100;
                    continue;
                }
                Err(e) => {
                    return Err(if current() {
                        e
                    } else {
                        AppError::Unknown {
                            detail: "purchases cancelled".into(),
                        }
                    });
                }
            };
            match outcome {
                IpaOutcome::Purchases { apps, total, .. } => {
                    total_seen = total as usize;
                    on_page(page, total);
                    let empty = apps.is_empty();
                    all.extend(apps);
                    if all.len() >= total as usize {
                        return Ok(all);
                    }
                    if !current() {
                        return Err(AppError::Unknown {
                            detail: "purchases cancelled".into(),
                        });
                    }
                    if empty {
                        break;
                    }
                    page += 1;
                }
                o => return Err(unexpected(&o)),
            }
        }
        Err(AppError::Unknown {
            detail: format!("purchases incomplete: got {} of {}", all.len(), total_seen),
        })
    }

    /// Права и последняя версия по trackId. Права: `list-versions -i` (≈2 с, ничего не скачивает,
    /// работает и для удалённых из магазина); прав нет — `Err(NotPurchased)`. Версия:
    /// `get-version-metadata` по последнему id из списка. Только нечитаемые/отсутствующие метаданные
    /// дают `Ok(None)`; сбои запроса и ответа идут наверх. Только чтение, поэтому с повторами.
    #[cfg(test)]
    pub async fn latest_version(&self, track_id: i64) -> Result<Option<String>, AppError> {
        self.latest_version_if(track_id, &|| true).await
    }

    /// `latest_version` с отменой устаревшей цепочки в том числе во время пауз повторов.
    pub async fn latest_version_if(
        &self,
        track_id: i64,
        current: &(dyn Fn() -> bool + Send + Sync),
    ) -> Result<Option<String>, AppError> {
        let id = track_id.to_string();
        let ids = match self
            .call_retry_if(
                ["list-versions", "-i", &id].map(String::from).to_vec(),
                current,
            )
            .await?
        {
            IpaOutcome::Versions { ids } => ids,
            o => return Err(unexpected(&o)),
        };
        let Some(last) = ids.last() else {
            return Ok(None);
        };
        let args = [
            "get-version-metadata",
            "-i",
            &id,
            "--external-version-id",
            last,
        ]
        .map(String::from)
        .to_vec();
        match self.call_retry_if(args, current).await {
            Ok(IpaOutcome::VersionMetadata {
                display_version, ..
            }) => Ok(Some(display_version).filter(|v| !v.trim().is_empty())),
            Err(AppError::VersionMetaBroken { .. }) => Ok(None),
            Ok(o) => Err(unexpected(&o)),
            Err(e) => Err(e),
        }
    }

    /// Все версии приложения (external version id), от старой к новой, как отдаёт `list-versions`.
    /// Прав нет — `Err(NotPurchased)`. Только чтение, с повторами.
    pub async fn versions(&self, track_id: i64) -> Result<Vec<String>, AppError> {
        match self
            .call_retry(
                ["list-versions", "-i", &track_id.to_string()]
                    .map(String::from)
                    .to_vec(),
            )
            .await?
        {
            IpaOutcome::Versions { ids } => Ok(ids),
            o => Err(unexpected(&o)),
        }
    }

    /// Версия для людей и дата выхода одной версии. Без повторов: такие запросы идут пачкой по
    /// просьбе человека, и при 429 честнее остановиться и сказать, чем ждать и просить ещё.
    pub async fn version_meta(
        &self,
        track_id: i64,
        version_id: &str,
    ) -> Result<crate::ios_compat::VersionMeta, AppError> {
        let args = [
            "get-version-metadata",
            "-i",
            &track_id.to_string(),
            "--external-version-id",
            version_id,
        ]
        .map(String::from)
        .to_vec();
        match self.call(args).await? {
            IpaOutcome::VersionMetadata {
                display_version,
                release_date,
            } => Ok(crate::ios_compat::VersionMeta {
                display: display_version,
                released: release_date,
            }),
            o => Err(unexpected(&o)),
        }
    }

    /// Скачивание по trackId (`-i`): `-b` не работает для удалённых из магазина приложений.
    #[cfg(test)]
    pub async fn download(&self, track_id: i64, out_dir: &Path) -> Result<PathBuf, AppError> {
        self.download_marked(track_id, out_dir, None, &AtomicBool::new(false), &|_| {})
            .await
    }

    /// `download`; `version` — выбранная человеком версия (external version id), `None` —
    /// последняя. `started` — ipatool запущен (своя очередь дошла). До этого скачивание не
    /// идёт, и простоем ожидание очереди не считается (`queue`). `on_wait` — Apple ответил 429/503,
    /// пауза перед повтором такой длины (интерфейс: «Apple просит подождать»).
    pub async fn download_marked(
        &self,
        track_id: i64,
        out_dir: &Path,
        version: Option<&str>,
        started: &AtomicBool,
        on_wait: &(dyn Fn(Duration) + Send + Sync),
    ) -> Result<PathBuf, AppError> {
        let out = out_dir.to_str().ok_or_else(|| AppError::Unknown {
            detail: "output path is not valid UTF-8".into(),
        })?;
        let mut args = ["download", "-i", &track_id.to_string(), "-o", out]
            .map(String::from)
            .to_vec();
        if let Some(v) = version {
            args.extend(["--external-version-id".to_string(), v.to_string()]);
        }
        match with_retry_notify(&self.delays, on_wait, || {
            self.call_marked(Kind::Download, args.clone(), Some(started))
        })
        .await?
        {
            IpaOutcome::Downloaded { path } => Ok(path),
            o => Err(unexpected(&o)),
        }
    }

    /// Вход живой? Самый дешёвый запрос к Apple: одна покупка с первой страницы. Только чтение.
    #[cfg(test)]
    pub async fn check_token(&self) -> Result<(), AppError> {
        self.check_token_inner(false).await
    }

    /// Проверка только что записанного candidate при прежнем dead-marker. Без фактически
    /// успешного apply (`replacement_pending`) сохраняется обычная блокировка Apple calls.
    pub(crate) async fn check_replacement_token(&self) -> Result<(), AppError> {
        let replacement = self.replacement_pending.load(Ordering::SeqCst);
        self.check_token_inner(replacement).await
    }

    async fn check_token_inner(&self, allow_dead_replacement: bool) -> Result<(), AppError> {
        let args = [
            "list-purchases",
            "--platform",
            "iphone",
            "-l",
            "1",
            "-p",
            "1",
        ]
        .map(String::from)
        .to_vec();
        self.call_retry_allow_dead(args, allow_dead_replacement)
            .await
            .map(|_| ())
    }

    pub async fn logout(&self) -> Result<(), AppError> {
        self.call_retry(vec!["auth".into(), "revoke".into()])
            .await
            .map(|_| self.replacement_pending.store(false, Ordering::SeqCst))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipatool::runner::{FakeRunner, RunResult};

    fn fx(name: &str) -> RunResult {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/ipatool/");
        RunResult {
            stdout: std::fs::read_to_string(format!("{dir}{name}.jsonl")).unwrap(),
            exit_code: std::fs::read_to_string(format!("{dir}{name}.exit"))
                .unwrap()
                .trim()
                .parse()
                .unwrap(),
            stderr: String::new(),
        }
    }
    fn page(page: u32, count: u32, total: u32) -> RunResult {
        let apps: Vec<String> = (0..count)
            .map(|i| {
                format!(
                    "{{\"id\":{},\"bundleID\":\"com.example.app{}\",\"name\":\"App\",\"version\":\"1.0\",\"platforms\":[\"iphone\"]}}",
                    1000 + i,
                    i
                )
            })
            .collect();
        RunResult {
            stdout: format!(
                "{{\"level\":\"info\",\"count\":{count},\"totalCount\":{total},\"page\":{page},\"apps\":[{}]}}\n",
                apps.join(",")
            ),
            exit_code: 0,
            stderr: String::new(),
        }
    }
    fn session(r: &Arc<FakeRunner>, extra: &[&str]) -> Session {
        Session::new(r.clone(), extra.iter().map(|s| s.to_string()).collect())
            .with_delays(vec![Duration::ZERO; 3])
    }
    fn strs(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    fn broken_cookies() -> RunResult {
        RunResult {
            stdout: String::new(),
            exit_code: 2,
            stderr: "panic: cannot load cookies: invalid character '#' looking for beginning of value\n\ngoroutine 1 [running]:".into(),
        }
    }

    #[tokio::test]
    async fn broken_cookies_are_moved_aside_and_the_call_repeats() {
        let dir = tempfile::tempdir().unwrap();
        let cookies = dir.path().join("cookies");
        std::fs::write(&cookies, "# Netscape HTTP Cookie File\n").unwrap();
        let r = Arc::new(FakeRunner::new(vec![broken_cookies(), fx("auth-info")]));
        let s = session(&r, &[]).with_cookies(cookies.clone());
        assert!(matches!(s.info().await, Ok(Some(_))));
        assert_eq!(r.calls().len(), 2, "повтор после того, как файл отложен");
        assert!(!cookies.exists());
        let kept: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert!(
            kept.iter().any(|n| n.starts_with("cookies.broken-")),
            "{kept:?}"
        );
    }

    #[tokio::test]
    async fn broken_cookies_twice_is_one_retry_then_error() {
        let dir = tempfile::tempdir().unwrap();
        let cookies = dir.path().join("cookies");
        std::fs::write(&cookies, "#").unwrap();
        let r = Arc::new(FakeRunner::new(vec![broken_cookies(), broken_cookies()]));
        let s = session(&r, &[]).with_cookies(cookies);
        assert!(matches!(s.info().await, Err(AppError::Unknown { .. })));
        assert_eq!(r.calls().len(), 2);
    }

    #[tokio::test]
    async fn login_without_code_asks_for_code() {
        let r = Arc::new(FakeRunner::new(vec![fx("login-no-code")]));
        let res = session(&r, &[]).login("user@example.com", "pw", None).await;
        assert_eq!(res, Err(AppError::AuthCodeRequired));
        assert_eq!(
            r.calls(),
            vec![strs(&[
                "auth",
                "login",
                "-e",
                "user@example.com",
                "-p",
                "pw",
                "--non-interactive",
                "--format",
                "json"
            ])]
        );
    }

    #[tokio::test]
    async fn login_with_code_adds_auth_code() {
        let r = Arc::new(FakeRunner::new(vec![fx("login-ok")]));
        let acc = session(&r, &[])
            .login("user@example.com", "pw", Some("123456".into()))
            .await
            .unwrap();
        assert_eq!(
            acc,
            Account {
                email: "user@example.com".into(),
                name: "Test User".into()
            }
        );
        let c = &r.calls()[0];
        let i = c.iter().position(|a| a == "--auth-code").unwrap();
        assert_eq!(c[i + 1], "123456");
    }

    #[tokio::test]
    async fn all_purchases_pages_until_total() {
        let r = Arc::new(FakeRunner::new(vec![
            page(1, 100, 250),
            page(2, 100, 250),
            page(3, 50, 250),
        ]));
        let seen = std::sync::Mutex::new(vec![]);
        let apps = session(&r, &[])
            .all_purchases(&|p, t| seen.lock().unwrap().push((p, t)), &|| true)
            .await
            .unwrap();
        assert_eq!(apps.len(), 250);
        assert_eq!(*seen.lock().unwrap(), [(1, 250), (2, 250), (3, 250)]);
        let calls = r.calls();
        assert_eq!(calls.len(), 3);
        let expected_limit = PURCHASES_PAGE_LIMIT.to_string();
        for (i, c) in calls.iter().enumerate() {
            assert_eq!(
                c,
                &strs(&[
                    "list-purchases",
                    "--platform",
                    "iphone",
                    "-l",
                    &expected_limit,
                    "-p",
                    &(i + 1).to_string(),
                    "--non-interactive",
                    "--format",
                    "json"
                ])
            );
        }
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn all_purchases_falls_back_to_100_when_binary_caps_limit() {
        let cap_err = RunResult {
            stdout: "{\"level\":\"fatal\",\"error\":\"max results must not exceed 100\"}\n".into(),
            exit_code: 1,
            stderr: String::new(),
        };
        let r = Arc::new(FakeRunner::new(vec![
            cap_err,
            page(1, 100, 150),
            page(2, 50, 150),
        ]));
        let apps = session(&r, &[])
            .all_purchases(&|_, _| {}, &|| true)
            .await
            .unwrap();
        assert_eq!(apps.len(), 150);
        let calls = r.calls();
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[0][4], "10000");
        assert_eq!(calls[1][4], "100");
        assert_eq!(calls[2][4], "100");
    }

    #[tokio::test]
    async fn stale_purchase_chain_stops_after_current_page() {
        let r = Arc::new(FakeRunner::new(vec![
            page(1, 100, 250),
            page(2, 100, 250),
            page(3, 50, 250),
        ]));
        let pages = std::sync::atomic::AtomicU32::new(0);
        let res = session(&r, &[])
            .all_purchases(
                &|_, _| {
                    pages.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                },
                &|| pages.load(std::sync::atomic::Ordering::SeqCst) < 1,
            )
            .await;
        assert_eq!(
            res,
            Err(AppError::Unknown {
                detail: "purchases cancelled".into()
            })
        );
        assert_eq!(
            r.calls().len(),
            1,
            "после устаревания следующую страницу не просим"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn purchase_retry_sleep_observes_current() {
        let r = Arc::new(FakeRunner::new(vec![busy(), page(1, 0, 0)]));
        let s = session(&r, &[]).with_delays(vec![Duration::from_secs(2)]);
        let alive = AtomicBool::new(true);
        let started = tokio::time::Instant::now();
        let on_page = |_, _| {};
        let current = || alive.load(Ordering::SeqCst);
        let load = s.all_purchases(&on_page, &current);
        let cancel = async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            alive.store(false, Ordering::SeqCst);
        };
        let (result, ()) = tokio::join!(load, cancel);
        assert_eq!(
            result,
            Err(AppError::Unknown {
                detail: "purchases cancelled".into()
            })
        );
        assert_eq!(r.calls().len(), 1, "the next page attempt must not start");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "retry sleep was not interrupted"
        );
    }

    #[tokio::test]
    async fn ipatool_calls_never_overlap() {
        // как check_owned и load_purchases одновременно: вызовы идут вперемешку, но не внахлёст
        let r = Arc::new(
            FakeRunner::new(vec![fx("auth-info"); 4]).with_delay(Duration::from_millis(20)),
        );
        let s = session(&r, &[]);
        let (a, b, c, d) = tokio::join!(s.info(), s.info(), s.info(), s.info());
        assert!(a.is_ok() && b.is_ok() && c.is_ok() && d.is_ok());
        assert_eq!(r.calls().len(), 4);
        assert_eq!(r.max_concurrency(), 1, "ipatool запускается по одному");
    }

    #[tokio::test]
    async fn exclusive_keeps_ipatool_waiting() {
        let r = Arc::new(FakeRunner::new(vec![fx("auth-info")]));
        let s = session(&r, &[]);
        let log = Arc::new(std::sync::Mutex::new(Vec::<&str>::new()));
        let l1 = log.clone();
        let busy = s.exclusive(move || {
            l1.lock().unwrap().push("swap-start");
            std::thread::sleep(Duration::from_millis(50));
            l1.lock().unwrap().push("swap-end");
        });
        let info = async {
            s.info().await.unwrap();
            log.lock().unwrap().push("info");
        };
        let (swap, _) = tokio::join!(busy, info);
        swap.unwrap();
        assert_eq!(*log.lock().unwrap(), ["swap-start", "swap-end", "info"]);
    }

    /// Висит, пока его не бросят; `dropped` — бросили (так `SidecarRunner` убивает процесс).
    struct HangRunner {
        dropped: Arc<std::sync::atomic::AtomicBool>,
    }
    struct OnDrop(Arc<std::sync::atomic::AtomicBool>);
    impl Drop for OnDrop {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }
    #[async_trait::async_trait]
    impl IpaRunner for HangRunner {
        async fn run(&self, _args: &[String]) -> RunResult {
            let _guard = OnDrop(self.dropped.clone());
            std::future::pending::<()>().await;
            unreachable!()
        }
    }

    fn short() -> Limits {
        let ms = Duration::from_millis;
        Limits {
            quick_run: ms(100),
            quick_wait: ms(100),
            login_run: ms(100),
            login_wait: ms(100),
            download_run: ms(300),
            keychain_run: ms(100),
            keychain_hint: ms(50),
            keychain_wait: ms(100),
        }
    }

    /// «ipatool идёт» только на время запуска: в паузе повтора и в очереди за замком — нет.
    #[tokio::test]
    async fn started_flag_is_down_between_attempts() {
        let r = Arc::new(FakeRunner::new(vec![busy(), fx("download-by-id")]));
        let s = session(&r, &[]);
        let started = AtomicBool::new(false);
        let t = tempfile::tempdir().unwrap();
        let _ = s
            .download_marked(1, t.path(), None, &started, &|_| {})
            .await;
        assert!(!started.load(Ordering::SeqCst), "после запуска флаг снят");
    }

    #[tokio::test]
    async fn hung_ipatool_times_out_and_is_stopped() {
        let dropped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let s = Session::new(
            Arc::new(HangRunner {
                dropped: dropped.clone(),
            }),
            vec![],
        )
        .with_delays(vec![])
        .with_limits(short());
        assert_eq!(s.info().await, Err(AppError::Timeout));
        assert!(dropped.load(Ordering::SeqCst), "процесс остановлен");
        assert_eq!(
            s.login("user@example.com", "pw", None).await,
            Err(AppError::Timeout)
        );
        assert_eq!(
            s.download(1, Path::new("/tmp")).await,
            Err(AppError::Timeout)
        );
    }

    #[tokio::test]
    async fn login_does_not_wait_forever_behind_a_download() {
        let dropped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let s = Arc::new(
            Session::new(Arc::new(HangRunner { dropped }), vec![])
                .with_delays(vec![])
                .with_limits(Limits {
                    download_run: Duration::from_secs(5),
                    ..short()
                }),
        );
        let s2 = s.clone();
        let dl = tokio::spawn(async move { s2.download(1, Path::new("/tmp")).await });
        tokio::time::sleep(Duration::from_millis(20)).await;
        let t = std::time::Instant::now();
        assert_eq!(
            s.login("user@example.com", "pw", None).await,
            Err(AppError::Busy)
        );
        assert!(t.elapsed() < Duration::from_secs(1));
        assert_eq!(
            AppError::Busy.user_text(),
            "Программа занята другой операцией (скачивание или Связка ключей) — подождите немного и попробуйте снова."
        );
        dl.abort();
    }

    #[tokio::test]
    async fn keychain_step_that_hangs_holds_the_lock_until_done() {
        let r = Arc::new(FakeRunner::new(vec![fx("auth-info")]));
        let s = session(&r, &[]).with_limits(Limits {
            quick_wait: Duration::from_secs(5),
            ..short()
        });
        let slow = s
            .exclusive(|| std::thread::sleep(Duration::from_millis(300)))
            .await;
        assert_eq!(slow, Err(AppError::KeychainWaiting));
        let t = std::time::Instant::now();
        s.info().await.unwrap();
        assert!(
            t.elapsed() >= Duration::from_millis(150),
            "ipatool ждал конца записи"
        );
    }

    #[tokio::test]
    async fn cancelable_keychain_step_holds_the_lock_until_the_closure_exits() {
        let r = Arc::new(FakeRunner::new(vec![fx("auth-info")]));
        let s = session(&r, &[]).with_limits(Limits {
            quick_wait: Duration::from_secs(5),
            ..short()
        });
        let finished = Arc::new(AtomicBool::new(false));
        let done = finished.clone();
        let slow = s
            .exclusive_cancelable(
                move |cancel| {
                    std::thread::sleep(Duration::from_millis(300));
                    assert!(
                        cancel.load(Ordering::SeqCst),
                        "таймаут попросил кооперативную отмену"
                    );
                    done.store(true, Ordering::SeqCst);
                },
                &|| {},
            )
            .await;
        assert_eq!(slow, Err(AppError::KeychainWaiting));
        assert!(
            !finished.load(Ordering::SeqCst),
            "срок истёк до конца блокирующего вызова"
        );
        let t = std::time::Instant::now();
        s.info().await.unwrap();
        assert!(finished.load(Ordering::SeqCst));
        assert!(
            t.elapsed() >= Duration::from_millis(150),
            "отмена не выпускает ipatool внахлёст с записью"
        );
    }

    /// В журнал уходит только вид ответа: в `LoggedIn` настоящие имя и адрес человека.
    #[test]
    fn unexpected_answer_names_only_the_kind() {
        let e = unexpected(&IpaOutcome::LoggedIn {
            email: "user@example.com".into(),
            name: "Real Person".into(),
        });
        let AppError::Unknown { detail } = e else {
            panic!()
        };
        assert_eq!(detail, "неожиданный ответ ipatool: LoggedIn");
        let AppError::Unknown { detail } = unexpected(&IpaOutcome::Ok) else {
            panic!()
        };
        assert_eq!(detail, "неожиданный ответ ipatool: Ok");
    }

    #[tokio::test]
    async fn check_token_is_one_cheap_purchase_page() {
        let r = Arc::new(FakeRunner::new(vec![page(1, 1, 5)]));
        assert_eq!(session(&r, &[]).check_token().await, Ok(()));
        assert_eq!(
            r.calls()[0],
            strs(&[
                "list-purchases",
                "--platform",
                "iphone",
                "-l",
                "1",
                "-p",
                "1",
                "--non-interactive",
                "--format",
                "json"
            ])
        );
        let r = Arc::new(FakeRunner::new(vec![fx("purchases-logged-out")]));
        assert_eq!(
            session(&r, &[]).check_token().await,
            Err(AppError::NotLoggedIn)
        );
    }

    #[tokio::test]
    async fn all_purchases_empty_is_one_call() {
        let r = Arc::new(FakeRunner::new(vec![page(1, 0, 0)]));
        assert_eq!(
            session(&r, &[])
                .all_purchases(&|_, _| (), &|| true)
                .await
                .unwrap(),
            vec![]
        );
        assert_eq!(r.calls().len(), 1);
    }

    #[tokio::test]
    async fn all_purchases_incomplete_is_error() {
        let r = Arc::new(FakeRunner::new(vec![page(1, 2, 10), page(2, 0, 10)]));
        assert_eq!(
            session(&r, &[]).all_purchases(&|_, _| (), &|| true).await,
            Err(AppError::Unknown {
                detail: "purchases incomplete: got 2 of 10".into()
            })
        );
        assert_eq!(r.calls().len(), 2);
    }

    #[tokio::test]
    async fn login_is_not_retried() {
        let busy = RunResult {
            stdout:
                "{\"level\":\"error\",\"error\":\"unexpected status code 503\",\"success\":false}\n"
                    .into(),
            exit_code: 1,
            stderr: String::new(),
        };
        let r = Arc::new(FakeRunner::new(vec![busy.clone(), busy.clone(), busy]));
        let res = session(&r, &[])
            .login("user@example.com", "pw", Some("123456".into()))
            .await;
        assert_eq!(res, Err(AppError::AppleUnavailable { status: Some(503) }));
        assert_eq!(r.calls().len(), 1);
    }

    #[tokio::test]
    async fn empty_stdout_uses_stderr_detail() {
        let r = Arc::new(FakeRunner::new(vec![RunResult {
            stdout: String::new(),
            exit_code: 1,
            stderr: "boom".into(),
        }]));
        assert_eq!(
            session(&r, &[]).info().await,
            Err(AppError::Unknown {
                detail: "boom".into()
            })
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn download_rejects_non_utf8_path() {
        use std::os::unix::ffi::OsStrExt;
        let r = Arc::new(FakeRunner::new(vec![]));
        let p = Path::new(std::ffi::OsStr::from_bytes(b"/tmp/\xff"));
        assert_eq!(
            session(&r, &[]).download(492224193, p).await,
            Err(AppError::Unknown {
                detail: "output path is not valid UTF-8".into()
            })
        );
        assert!(r.calls().is_empty());
    }

    #[tokio::test]
    async fn all_purchases_logged_out() {
        let r = Arc::new(FakeRunner::new(vec![fx("purchases-logged-out")]));
        assert_eq!(
            session(&r, &[]).all_purchases(&|_, _| (), &|| true).await,
            Err(AppError::NotLoggedIn)
        );
    }

    #[tokio::test]
    async fn never_purchase_flag() {
        let r = Arc::new(FakeRunner::new(vec![
            fx("login-ok"),
            fx("auth-info"),
            page(1, 1, 1),
            fx("download-by-id"),
            fx("auth-revoke"),
        ]));
        let s = session(&r, &["--keychain-passphrase", "k"]);
        s.login("user@example.com", "pw", Some("1".into()))
            .await
            .unwrap();
        s.info().await.unwrap();
        s.all_purchases(&|_, _| (), &|| true).await.unwrap();
        s.download(492224193, Path::new("/tmp/out")).await.unwrap();
        s.logout().await.unwrap();
        let calls = r.calls();
        assert_eq!(calls.len(), 5);
        assert!(
            calls
                .iter()
                .flatten()
                .all(|a| !a.contains("purchase") || a == "list-purchases")
        );
    }

    #[tokio::test]
    async fn info_not_logged_in_is_none() {
        let r = Arc::new(FakeRunner::new(vec![fx("purchases-logged-out")]));
        assert_eq!(session(&r, &[]).info().await, Ok(None));
        let r = Arc::new(FakeRunner::new(vec![fx("auth-info")]));
        assert!(session(&r, &[]).info().await.unwrap().is_some());
    }

    #[tokio::test]
    async fn info_other_errors_propagate() {
        let r = Arc::new(FakeRunner::new(vec![RunResult {
            stdout: String::new(),
            exit_code: 1,
            stderr: String::new(),
        }]));
        assert!(matches!(
            session(&r, &[]).info().await,
            Err(AppError::Unknown { .. })
        ));
    }

    #[tokio::test]
    async fn extra_args_in_every_call() {
        let r = Arc::new(FakeRunner::new(vec![
            fx("auth-info"),
            page(1, 1, 1),
            fx("download-by-id"),
            fx("auth-revoke"),
        ]));
        let s = session(&r, &["--keychain-passphrase", "k3y"]);
        s.info().await.unwrap();
        s.all_purchases(&|_, _| (), &|| true).await.unwrap();
        s.download(492224193, Path::new("/tmp/out")).await.unwrap();
        s.logout().await.unwrap();
        for c in r.calls() {
            let i = c
                .iter()
                .position(|a| a == "--keychain-passphrase")
                .expect("нет passphrase");
            assert_eq!(c[i + 1], "k3y");
            assert!(c.contains(&"--non-interactive".to_string()));
        }
    }

    #[tokio::test]
    async fn download_args_and_path() {
        let r = Arc::new(FakeRunner::new(vec![fx("download-by-id")]));
        let p = session(&r, &[])
            .download(492224193, Path::new("/tmp/out"))
            .await
            .unwrap();
        assert!(p.to_string_lossy().ends_with(".ipa"));
        assert_eq!(
            r.calls()[0],
            strs(&[
                "download",
                "-i",
                "492224193",
                "-o",
                "/tmp/out",
                "--non-interactive",
                "--format",
                "json"
            ])
        );
        let c = &r.calls()[0];
        assert!(!c.contains(&"-b".to_string()) && !c.iter().any(|a| a.contains("--purchase")));
    }

    fn busy() -> RunResult {
        RunResult {
            stdout:
                "{\"level\":\"error\",\"error\":\"unexpected status code 503\",\"success\":false}\n"
                    .into(),
            exit_code: 1,
            stderr: String::new(),
        }
    }

    #[tokio::test]
    async fn latest_version_on_live_fixtures() {
        let r = Arc::new(FakeRunner::new(vec![
            fx("list-versions-owned"),
            fx("version-metadata"),
        ]));
        assert_eq!(
            session(&r, &[]).latest_version(492224193).await,
            Ok(Some("12.15.0".into()))
        );
        let calls = r.calls();
        assert_eq!(
            calls[0],
            strs(&[
                "list-versions",
                "-i",
                "492224193",
                "--non-interactive",
                "--format",
                "json"
            ])
        );
        // последний id из list-versions-owned
        assert_eq!(
            calls[1],
            strs(&[
                "get-version-metadata",
                "-i",
                "492224193",
                "--external-version-id",
                "847801982",
                "--non-interactive",
                "--format",
                "json"
            ])
        );
        assert!(calls.iter().flatten().all(|a| !a.contains("purchase")));
    }

    #[tokio::test]
    async fn latest_version_not_owned_and_errors() {
        let r = Arc::new(FakeRunner::new(vec![fx("list-versions-not-owned")]));
        assert_eq!(
            session(&r, &[]).latest_version(334325516).await,
            Err(AppError::NotPurchased)
        );
        assert_eq!(r.calls().len(), 1, "без прав метаданные не спрашиваем");
        let r = Arc::new(FakeRunner::new(vec![fx("purchases-logged-out")]));
        assert_eq!(
            session(&r, &[]).latest_version(1).await,
            Err(AppError::NotLoggedIn)
        );
    }

    #[tokio::test]
    async fn latest_version_tolerates_only_broken_or_missing_metadata() {
        let broken = RunResult {
            stdout: "{\"level\":\"error\",\"error\":\"failed to read remote file size\",\"success\":false}\n".into(),
            exit_code: 1,
            stderr: String::new(),
        };
        let r = Arc::new(FakeRunner::new(vec![fx("list-versions-owned"), broken]));
        assert_eq!(session(&r, &[]).latest_version(492224193).await, Ok(None));

        let empty = RunResult {
            stdout: "{\"level\":\"info\",\"externalVersionIdentifiers\":[],\"bundleID\":\"\",\"success\":true}\n".into(),
            exit_code: 0,
            stderr: String::new(),
        };
        let r = Arc::new(FakeRunner::new(vec![empty]));
        assert_eq!(session(&r, &[]).latest_version(1).await, Ok(None));
        assert_eq!(r.calls().len(), 1);
    }

    /// Второй запрос (метаданные) не превращает сбои в «право есть, версии нет».
    #[tokio::test]
    async fn latest_version_propagates_metadata_errors() {
        let cases = vec![
            ("not logged in", AppError::NotLoggedIn),
            ("account is disabled", AppError::AccountDisabled),
            ("something went wrong", AppError::AppleChangedLogin),
            (
                "terms and conditions",
                AppError::AccountActionRequired {
                    detail: "terms and conditions".into(),
                },
            ),
            (
                "no such host",
                AppError::ConnectionFailed {
                    detail: "no such host".into(),
                },
            ),
            (
                "no usable authentication response",
                AppError::AppleAuthRejected {
                    detail: "no usable authentication response".into(),
                },
            ),
            ("invalid credentials", AppError::NotLoggedIn),
            ("2fa code rejected", AppError::CodeRejected),
            ("license is required", AppError::NotPurchased),
            ("catalog lookup returned http 404", AppError::AppGone),
            (
                "weird",
                AppError::Unknown {
                    detail: "weird".into(),
                },
            ),
        ];
        for (raw, expected) in cases {
            let error = RunResult {
                stdout: format!("{{\"level\":\"error\",\"error\":\"{raw}\",\"success\":false}}\n"),
                exit_code: 1,
                stderr: String::new(),
            };
            let r = Arc::new(FakeRunner::new(vec![fx("list-versions-owned"), error]));
            assert_eq!(
                session(&r, &[]).latest_version(492224193).await,
                Err(expected),
                "metadata error: {raw}"
            );
            assert_eq!(r.calls().len(), 2, "metadata error: {raw}");
        }

        let r = Arc::new(FakeRunner::new(vec![
            fx("list-versions-owned"),
            busy(),
            busy(),
            busy(),
            busy(),
        ]));
        assert_eq!(
            session(&r, &[]).latest_version(492224193).await,
            Err(AppError::AppleUnavailable { status: Some(503) }),
            "retry exhaustion must reach the caller"
        );
        assert_eq!(r.calls().len(), 5);

        let wrong_shape = RunResult {
            stdout: "{\"success\":true}\n".into(),
            exit_code: 0,
            stderr: String::new(),
        };
        let r = Arc::new(FakeRunner::new(vec![
            fx("list-versions-owned"),
            wrong_shape,
        ]));
        assert_eq!(
            session(&r, &[]).latest_version(492224193).await,
            Err(AppError::Unknown {
                detail: "неожиданный ответ ipatool: Ok".into()
            })
        );
    }

    #[tokio::test]
    async fn versions_lists_ids_oldest_first() {
        let r = Arc::new(FakeRunner::new(vec![
            fx("list-versions-owned"),
            fx("list-versions-not-owned"),
        ]));
        let s = session(&r, &[]);
        let ids = s.versions(492224193).await.unwrap();
        assert_eq!(ids.first().map(String::as_str), Some("5730143"));
        assert_eq!(ids.last().map(String::as_str), Some("847801982"));
        assert_eq!(s.versions(334325516).await, Err(AppError::NotPurchased));
        assert_eq!(
            r.calls()[0],
            strs(&[
                "list-versions",
                "-i",
                "492224193",
                "--non-interactive",
                "--format",
                "json"
            ])
        );
    }

    #[tokio::test]
    async fn version_meta_on_live_fixture() {
        let r = Arc::new(FakeRunner::new(vec![fx("version-metadata")]));
        let m = session(&r, &[])
            .version_meta(492224193, "847801982")
            .await
            .unwrap();
        assert_eq!(
            m,
            crate::ios_compat::VersionMeta {
                display: "12.15.0".into(),
                released: Some("2022-03-18T06:23:40Z".into())
            }
        );
        assert_eq!(
            r.calls()[0],
            strs(&[
                "get-version-metadata",
                "-i",
                "492224193",
                "--external-version-id",
                "847801982",
                "--non-interactive",
                "--format",
                "json"
            ])
        );
    }

    /// Метаданные по версиям — по просьбе человека и пачкой: 429 не повторяется, а останавливает.
    #[tokio::test]
    async fn version_meta_does_not_retry_429() {
        let too_many = RunResult {
            stdout:
                "{\"level\":\"error\",\"error\":\"unexpected status code 429\",\"success\":false}\n"
                    .into(),
            exit_code: 1,
            stderr: String::new(),
        };
        let r = Arc::new(FakeRunner::new(vec![too_many, fx("version-metadata")]));
        assert_eq!(
            session(&r, &[]).version_meta(1, "2").await,
            Err(AppError::AppleUnavailable { status: Some(429) })
        );
        assert_eq!(r.calls().len(), 1);
    }

    #[tokio::test]
    async fn download_of_chosen_version_never_purchases() {
        let r = Arc::new(FakeRunner::new(vec![fx("download-by-id")]));
        session(&r, &[])
            .download_marked(
                492224193,
                Path::new("/tmp/out"),
                Some("812236754"),
                &AtomicBool::new(false),
                &|_| {},
            )
            .await
            .unwrap();
        assert_eq!(
            r.calls()[0],
            strs(&[
                "download",
                "-i",
                "492224193",
                "-o",
                "/tmp/out",
                "--external-version-id",
                "812236754",
                "--non-interactive",
                "--format",
                "json"
            ])
        );
        assert!(!r.calls()[0].iter().any(|a| a.contains("purchase")));
    }

    #[tokio::test]
    async fn latest_version_retries_apple_unavailable() {
        let r = Arc::new(FakeRunner::new(vec![
            busy(),
            fx("list-versions-owned"),
            busy(),
            fx("version-metadata"),
        ]));
        assert_eq!(
            session(&r, &[]).latest_version(492224193).await,
            Ok(Some("12.15.0".into()))
        );
        assert_eq!(r.calls().len(), 4);
    }

    #[tokio::test(start_paused = true)]
    async fn latest_version_retry_sleep_observes_current() {
        let r = Arc::new(FakeRunner::new(vec![busy(), fx("list-versions-owned")]));
        let s = session(&r, &[]).with_delays(vec![Duration::from_secs(2)]);
        let alive = AtomicBool::new(true);
        let current = || alive.load(Ordering::SeqCst);
        let started = tokio::time::Instant::now();
        let check = s.latest_version_if(492224193, &current);
        let cancel = async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            alive.store(false, Ordering::SeqCst);
        };
        let (result, ()) = tokio::join!(check, cancel);
        assert_eq!(
            result,
            Err(AppError::Unknown {
                detail: "operation cancelled".into()
            })
        );
        assert_eq!(
            r.calls().len(),
            1,
            "the retry must not start after account/generation change"
        );
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "retry sleep was not interrupted"
        );
    }

    /// Скачивание тоже повторяется после 429/503, и о каждой паузе слышно снаружи.
    #[tokio::test]
    async fn download_retries_apple_unavailable_and_reports_waits() {
        let ok = RunResult {
            stdout: "{\"output\":\"/tmp/out/1_1.0.ipa\",\"success\":true}\n".into(),
            exit_code: 0,
            stderr: String::new(),
        };
        let r = Arc::new(FakeRunner::new(vec![busy(), busy(), ok]));
        let s = session(&r, &[]).with_delays(vec![
            Duration::from_millis(1),
            Duration::from_millis(2),
            Duration::from_millis(3),
        ]);
        let waits = std::sync::Mutex::new(vec![]);
        let got = s
            .download_marked(
                1,
                Path::new("/tmp/out"),
                None,
                &AtomicBool::new(false),
                &|d| waits.lock().unwrap().push(d),
            )
            .await;
        assert_eq!(got, Ok(PathBuf::from("/tmp/out/1_1.0.ipa")));
        assert_eq!(r.calls().len(), 3);
        assert_eq!(
            *waits.lock().unwrap(),
            [Duration::from_millis(1), Duration::from_millis(2)]
        );
    }

    #[tokio::test]
    async fn retries_apple_unavailable() {
        let busy = RunResult {
            stdout:
                "{\"level\":\"error\",\"error\":\"unexpected status code 503\",\"success\":false}\n"
                    .into(),
            exit_code: 1,
            stderr: String::new(),
        };
        let r = Arc::new(FakeRunner::new(vec![busy.clone(), busy, fx("auth-info")]));
        assert!(session(&r, &[]).info().await.unwrap().is_some());
        assert_eq!(r.calls().len(), 3);
    }

    /// Ответ ipatool, когда токен истёк и его тихий перевход по сохранённому паролю упёрся в 2FA.
    /// Каждый такой запуск — вход в Apple ID: Apple шлёт «Попытка входа» на все устройства.
    fn relogin_needs_code() -> RunResult {
        RunResult {
            stdout: "{\"level\":\"error\",\"error\":\"auth code is required\",\"success\":false}\n"
                .into(),
            exit_code: 1,
            stderr: String::new(),
        }
    }
    fn relogin_wrong_password() -> RunResult {
        RunResult {
            stdout: "{\"level\":\"error\",\"error\":\"failed to login: invalid credentials\",\"success\":false}\n".into(),
            exit_code: 1,
            stderr: String::new(),
        }
    }

    /// Проверка прав по каталогу: тихий перевход не вышел — дальше ipatool к Apple не ходит,
    /// иначе каждое следующее приложение — ещё одна «Попытка входа» на телефонах.
    #[tokio::test]
    async fn failed_silent_relogin_stops_further_apple_calls() {
        let r = Arc::new(FakeRunner::new(vec![relogin_needs_code()]));
        let s = session(&r, &[]);
        assert_eq!(
            s.latest_version(1).await,
            Err(AppError::NotLoggedIn),
            "интерфейс просит войти снова"
        );
        assert_eq!(s.latest_version(2).await, Err(AppError::NotLoggedIn));
        assert_eq!(s.versions(3).await, Err(AppError::NotLoggedIn));
        assert_eq!(
            s.download(4, Path::new("/tmp/out")).await,
            Err(AppError::NotLoggedIn)
        );
        assert_eq!(
            s.all_purchases(&|_, _| {}, &|| true).await,
            Err(AppError::NotLoggedIn)
        );
        assert_eq!(s.check_token().await, Err(AppError::NotLoggedIn));
        assert_eq!(r.calls().len(), 1, "вход в Apple ID был один");
    }

    #[tokio::test]
    async fn dead_login_marker_survives_restart_and_blocks_the_first_call() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("login-dead");
        let r = Arc::new(FakeRunner::new(vec![relogin_needs_code()]));
        let s = session(&r, &[]).with_dead_marker(marker.clone());
        assert_eq!(s.latest_version(1).await, Err(AppError::NotLoggedIn));
        assert!(
            marker.exists(),
            "отметка на диске: следующий запуск должен знать про мёртвый вход"
        );
        // «перезапуск программы»: новая сессия с той же отметкой — ни одного вызова ipatool,
        // иначе Мак снова стучался бы в Apple с сохранённым паролем при каждом запуске
        let r2 = Arc::new(FakeRunner::new(vec![]));
        let s2 = session(&r2, &[]).with_dead_marker(marker.clone());
        assert_eq!(s2.latest_version(1).await, Err(AppError::NotLoggedIn));
        assert_eq!(
            r2.calls().len(),
            0,
            "ни одного обращения к Apple после перезапуска"
        );
        // вход человеком снимает отметку: дальше работаем как обычно
        let r3 = Arc::new(FakeRunner::new(vec![
            fx("login-ok"),
            fx("list-versions-owned"),
        ]));
        let s3 = session(&r3, &[]).with_dead_marker(marker.clone());
        s3.login("user@example.com", "pw", Some("123456".into()))
            .await
            .unwrap();
        assert!(!marker.exists(), "успешный вход стирает отметку");
        assert!(s3.versions(1).await.is_ok());
    }

    #[tokio::test]
    async fn unconfirmed_keychain_swap_preserves_dead_login_marker() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("login-dead");
        let r = Arc::new(FakeRunner::new(vec![relogin_needs_code()]));
        let s = session(&r, &[]).with_dead_marker(marker.clone());
        assert_eq!(s.versions(1).await, Err(AppError::NotLoggedIn));
        assert!(marker.exists());
        s.exclusive(|| ()).await.unwrap();
        assert!(s.login_dead());
        assert!(
            marker.exists(),
            "закрытие blocking closure ещё не подтверждает живой replacement"
        );
        assert_eq!(s.versions(1).await, Err(AppError::NotLoggedIn));
        assert_eq!(r.calls().len(), 1);
    }

    #[tokio::test]
    async fn wrong_saved_password_stops_further_apple_calls() {
        let r = Arc::new(FakeRunner::new(vec![relogin_wrong_password()]));
        let s = session(&r, &[]);
        assert_eq!(
            s.download(4, Path::new("/tmp/out")).await,
            Err(AppError::NotLoggedIn)
        );
        assert_eq!(
            s.download(5, Path::new("/tmp/out")).await,
            Err(AppError::NotLoggedIn)
        );
        assert_eq!(
            r.calls().len(),
            1,
            "неверный пароль не перебирается приложение за приложением"
        );
    }

    /// Локальные шаги без Apple (`auth info`, выход) не держатся.
    #[tokio::test]
    async fn dead_login_still_allows_info_and_logout() {
        let r = Arc::new(FakeRunner::new(vec![
            relogin_needs_code(),
            fx("auth-info"),
            fx("auth-revoke"),
        ]));
        let s = session(&r, &[]);
        assert_eq!(s.versions(1).await, Err(AppError::NotLoggedIn));
        assert!(matches!(s.info().await, Ok(Some(_))));
        assert_eq!(s.logout().await, Ok(()));
        assert_eq!(r.calls().len(), 3);
    }

    /// Человек вошёл снова — запросы к Apple идут.
    #[tokio::test]
    async fn successful_login_revives_session() {
        let r = Arc::new(FakeRunner::new(vec![
            relogin_needs_code(),
            fx("login-ok"),
            fx("list-versions-owned"),
        ]));
        let s = session(&r, &[]);
        assert_eq!(s.versions(1).await, Err(AppError::NotLoggedIn));
        s.login("user@example.com", "pw", Some("123456".into()))
            .await
            .unwrap();
        assert!(s.versions(1).await.is_ok());
        assert_eq!(r.calls().len(), 3);
    }

    /// Вход без кода, который Apple попросил, сессию не оживляет и сам ничего не держит.
    #[tokio::test]
    async fn login_asking_for_code_keeps_its_own_error() {
        let r = Arc::new(FakeRunner::new(vec![fx("login-no-code")]));
        assert_eq!(
            session(&r, &[]).login("user@example.com", "pw", None).await,
            Err(AppError::AuthCodeRequired)
        );
    }

    /// Без подтверждения живого candidate сама blocking-запись не снимает блокировку Apple calls.
    #[tokio::test]
    async fn unconfirmed_keychain_swap_does_not_revive_session() {
        let r = Arc::new(FakeRunner::new(vec![relogin_needs_code()]));
        let s = session(&r, &[]);
        assert_eq!(s.versions(1).await, Err(AppError::NotLoggedIn));
        s.exclusive(|| ()).await.unwrap();
        assert!(s.login_dead());
        assert_eq!(s.versions(1).await, Err(AppError::NotLoggedIn));
        assert_eq!(r.calls().len(), 1);
    }
}
