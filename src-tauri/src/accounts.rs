//! Apple ID, которые входили в программу, и снимки их сессий ipatool.
//!
//! ipatool помнит один аккаунт: запись `account` (на Mac — Keychain, сервис `ipatool-auth.service`;
//! на Windows — файл `~/.ipatool/account`, зашифрованный нашим `--keychain-passphrase`) и файл
//! cookies `~/.ipatool/cookies`. После каждого входа программа кладёт копию обоих в своё хранилище
//! (`app-restore.session`, пользователь — Apple ID) и при выборе аккаунта возвращает её на место.
//! В записи `account` ipatool лежит и пароль (по нему ipatool сам перевходит, когда токен истёк),
//! значит, и в снимке тоже. Содержимое записи и cookies не логируется и не уходит в интерфейс.
//!
//! Credential Manager на Windows держит не больше 2560 байт на запись, поэтому снимок режется на
//! куски (`CHUNK_WINDOWS`): запись `<apple id>` хранит v3 manifest с active/pending_delete
//! поколениями, `<apple id>#<g>.1…N` — сами куски. Новый снимок сначала целиком пишется новым
//! поколением, старое удаляется после commit; tombstone сохраняет неудалённые поколения для повтора.
//! На Mac кусок один.
use crate::errors::AppError;
use crate::ipatool::session::{Account, Session};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// Сервис наших снимков в Keychain / Credential Manager.
pub const SNAPSHOT_SERVICE: &str = "app-restore.session";
/// Где ipatool держит вход на Mac (99designs/keyring, бэкенд keychain).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub const IPATOOL_SERVICE: &str = "ipatool-auth.service";
pub const IPATOOL_KEY: &str = "account";
/// Кусок снимка в Credential Manager (предел записи 2560 байт).
pub const CHUNK_WINDOWS: usize = 2048;
pub const CHUNK_MAC: usize = 1 << 20;

/// Секреты по имени пользователя внутри одного сервиса. В тестах — память.
pub trait SecretStore: Send + Sync {
    fn get(&self, user: &str) -> Result<Option<Vec<u8>>, String>;
    fn set(&self, user: &str, data: &[u8]) -> Result<(), String>;
    fn delete(&self, user: &str) -> Result<(), String>;
}

/// Keychain (Mac) / Credential Manager (Windows) через крейт `keyring`.
pub struct KeyringStore {
    service: String,
}

impl KeyringStore {
    pub fn new(service: &str) -> Self {
        Self {
            service: service.to_string(),
        }
    }
    fn entry(&self, user: &str) -> Result<keyring::Entry, String> {
        keyring::Entry::new(&self.service, user).map_err(|e| format!("keyring: {e}"))
    }
}

impl SecretStore for KeyringStore {
    fn get(&self, user: &str) -> Result<Option<Vec<u8>>, String> {
        match self.entry(user)?.get_secret() {
            Ok(b) => Ok(Some(b)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(format!("keyring: {e}")),
        }
    }
    fn set(&self, user: &str, data: &[u8]) -> Result<(), String> {
        self.entry(user)?
            .set_secret(data)
            .map_err(|e| format!("keyring: {e}"))
    }
    fn delete(&self, user: &str) -> Result<(), String> {
        match self.entry(user)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(format!("keyring: {e}")),
        }
    }
}

/// Где лежит вход ipatool: запись `account` и файл cookies.
pub trait IpatoolAuth: Send + Sync {
    fn read_account(&self) -> Result<Option<Vec<u8>>, String>;
    fn write_account(&self, data: &[u8]) -> Result<(), String>;
    /// Нет записи — не ошибка.
    fn delete_account(&self) -> Result<(), String>;
    fn read_cookies(&self) -> Result<Option<Vec<u8>>, String>;
    /// Целиком, через временный файл рядом.
    fn write_cookies(&self, data: &[u8]) -> Result<(), String>;
    /// Нет файла — не ошибка.
    fn delete_cookies(&self) -> Result<(), String>;
}

/// Настоящее хранилище ipatool. `state_dir` — `~/.ipatool`.
pub struct RealAuth {
    state_dir: PathBuf,
    #[cfg(target_os = "macos")]
    keychain: KeyringStore,
}

impl RealAuth {
    pub fn new(state_dir: PathBuf) -> Self {
        Self {
            state_dir,
            #[cfg(target_os = "macos")]
            keychain: KeyringStore::new(IPATOOL_SERVICE),
        }
    }
    fn cookies(&self) -> PathBuf {
        self.state_dir.join("cookies")
    }
}

fn remove_opt(p: &Path) -> Result<(), String> {
    match std::fs::remove_file(p) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("remove {}: {e}", p.display())),
    }
}

/// Обработка одного строго именованного backup. Результат metadata инжектируется в тесте:
/// ошибка сохраняется как первая, но не прерывает очистку остальных directory entries.
fn remove_broken_cookie_entry(
    p: &Path,
    file_type: Result<bool, String>,
    result: &mut Result<(), String>,
) {
    match file_type {
        Ok(true) => {
            if let Err(e) = remove_opt(p)
                && result.is_ok()
            {
                *result = Err(e);
            }
        }
        Ok(false) => {}
        Err(e) => {
            if result.is_ok() {
                *result = Err(e);
            }
        }
    }
}

impl IpatoolAuth for RealAuth {
    #[cfg(target_os = "macos")]
    fn read_account(&self) -> Result<Option<Vec<u8>>, String> {
        self.keychain.get(IPATOOL_KEY)
    }
    #[cfg(target_os = "macos")]
    fn write_account(&self, data: &[u8]) -> Result<(), String> {
        self.keychain.set(IPATOOL_KEY, data)
    }
    #[cfg(target_os = "macos")]
    fn delete_account(&self) -> Result<(), String> {
        self.keychain.delete(IPATOOL_KEY)
    }
    /// Windows: файловый бэкенд ipatool, файл `account` в `~/.ipatool`.
    #[cfg(not(target_os = "macos"))]
    fn read_account(&self) -> Result<Option<Vec<u8>>, String> {
        read_opt(&self.state_dir.join(IPATOOL_KEY))
    }
    #[cfg(not(target_os = "macos"))]
    fn write_account(&self, data: &[u8]) -> Result<(), String> {
        write_secret_atomic(&self.state_dir.join(IPATOOL_KEY), data)
    }
    #[cfg(not(target_os = "macos"))]
    fn delete_account(&self) -> Result<(), String> {
        remove_opt(&self.state_dir.join(IPATOOL_KEY))
    }
    fn read_cookies(&self) -> Result<Option<Vec<u8>>, String> {
        read_opt(&self.cookies())
    }
    fn write_cookies(&self, data: &[u8]) -> Result<(), String> {
        write_secret_atomic(&self.cookies(), data)
    }
    fn delete_cookies(&self) -> Result<(), String> {
        let mut result = remove_opt(&self.cookies());
        let entries = match std::fs::read_dir(&self.state_dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return result,
            Err(e) => {
                if result.is_ok() {
                    result = Err(format!("read cookie directory: {e}"));
                }
                return result;
            }
        };
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(e) => {
                    if result.is_ok() {
                        result = Err(format!("read cookie directory: {e}"));
                    }
                    continue;
                }
            };
            let name = entry.file_name();
            let strict_backup = name
                .to_str()
                .and_then(|n| n.strip_prefix("cookies.broken-"))
                .is_some_and(|digits| {
                    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
                });
            // Не следуем symlink: удаляются только обычные файлы строго нашего шаблона.
            if strict_backup {
                let file_type = entry
                    .file_type()
                    .map(|t| t.is_file())
                    .map_err(|e| format!("metadata {}: {e}", entry.path().display()));
                remove_broken_cookie_entry(&entry.path(), file_type, &mut result);
            }
        }
        result
    }
}

/// Снимок аккаунта: запись `account` и cookies (`None` — нет).
/// ipatool 2.8 хранит `anisette-v4` отдельно: это общая идентичность машины,
/// её не копируем, не переключаем и не удаляем вместе с отдельным Apple ID.
#[derive(Debug, Clone, PartialEq)]
pub struct Raw {
    pub account: Option<Vec<u8>>,
    pub cookies: Option<Vec<u8>>,
}

/// Файл целиком; нет файла — `None`.
fn read_opt(p: &Path) -> Result<Option<Vec<u8>>, String> {
    match std::fs::read(p) {
        Ok(b) => Ok(Some(b)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("read {}: {e}", p.display())),
    }
}

/// Запись целиком через временный файл рядом и перенос поверх: читатель видит старый или новый файл.
pub(crate) fn write_atomic(p: &Path, data: &[u8]) -> Result<(), String> {
    write_atomic_inner(p, data, false)
}

/// Атомарная запись секрета. На Unix временный файл сразу `0600`, включая повторное использование
/// оставшегося temp-файла; rename сохраняет эти права у конечного файла.
pub(crate) fn write_secret_atomic(p: &Path, data: &[u8]) -> Result<(), String> {
    write_atomic_inner(p, data, true)
}

fn write_atomic_inner(p: &Path, data: &[u8], secret: bool) -> Result<(), String> {
    use std::io::Write;
    #[cfg(not(unix))]
    let _ = secret;
    let dir = p.parent().ok_or("no parent")?;
    std::fs::create_dir_all(dir).map_err(|e| format!("mkdir: {e}"))?;
    let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let tmp = dir.join(format!(".{name}.app-restore.tmp"));
    let res = (|| {
        let mut options = std::fs::File::options();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        if secret {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut f = options.open(&tmp)?;
        #[cfg(unix)]
        if secret {
            use std::os::unix::fs::PermissionsExt;
            f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        f.write_all(data)?;
        f.sync_all()?;
        std::fs::rename(&tmp, p)
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res.map_err(|e| format!("write {name}: {e}"))
}

/// Ключ аккаунта: без пробелов по краям и без регистра.
pub fn key(email: &str) -> String {
    email.trim().to_lowercase()
}

pub fn same_id(a: &str, b: &str) -> bool {
    !key(a).is_empty() && key(a) == key(b)
}

#[derive(Serialize, Deserialize)]
struct Snapshot {
    v: u32,
    account: String,
    cookies: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Generation {
    id: u64,
    chunks: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct SnapshotHeader {
    active: Option<Generation>,
    #[serde(default)]
    pending_delete: Vec<Generation>,
}

impl SnapshotHeader {
    fn validate(&self) -> Result<(), String> {
        let mut ids = std::collections::HashSet::new();
        for generation in self.active.iter().chain(self.pending_delete.iter()) {
            if generation.chunks == 0 || !ids.insert(generation.id) {
                return Err("bad snapshot header".into());
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Known {
    email: String,
    /// Снимок сессии есть (без самого снимка — его в этом файле нет).
    saved: bool,
}

#[derive(Default, Serialize, Deserialize)]
struct Index {
    accounts: Vec<Known>,
    /// «Забыли»: при запуске такой вход ipatool не подхватывается, пока не войдут в него явно.
    #[serde(default)]
    forgotten: Vec<String>,
}

/// Строка экрана «Apple ID».
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AccountEntry {
    pub email: String,
    /// Копий в папке этого Apple ID.
    pub copies: usize,
    /// «Вход сохранён»: есть снимок или это нынешний вход.
    pub saved: bool,
    pub current: bool,
}

/// Список аккаунтов: кто входил (`known`, со снимком или без) плюс папки с копиями (`counts`,
/// имя папки — `library::account_dir_name`). Нынешний вход — всегда в списке и «сохранён».
pub fn account_list(
    known: &[(String, bool)],
    counts: &[(String, usize)],
    current: Option<&str>,
) -> Vec<AccountEntry> {
    let folder = |e: &str| crate::library::account_dir_name(e).ok();
    let count = |e: &str| {
        folder(e)
            .and_then(|f| counts.iter().find(|(n, _)| *n == f))
            .map_or(0, |c| c.1)
    };
    let mut out: Vec<AccountEntry> = known
        .iter()
        .map(|(e, saved)| AccountEntry {
            email: e.clone(),
            copies: count(e),
            saved: *saved,
            current: false,
        })
        .collect();
    if let Some(c) = current.filter(|c| !out.iter().any(|a| same_id(&a.email, c))) {
        out.push(AccountEntry {
            email: c.to_string(),
            copies: count(c),
            saved: true,
            current: false,
        });
    }
    for (f, n) in counts {
        if !out.iter().any(|a| folder(&a.email).as_deref() == Some(f)) {
            out.push(AccountEntry {
                email: f.clone(),
                copies: *n,
                saved: false,
                current: false,
            });
        }
    }
    for a in &mut out {
        if current.is_some_and(|c| same_id(&a.email, c)) {
            a.current = true;
            a.saved = true;
        }
    }
    out.sort_by_key(|a| key(&a.email));
    out
}

/// Снимки сессий и список Apple ID (`accounts.json` в папке данных программы: только адреса).
pub struct Sessions {
    index_path: PathBuf,
    store: Arc<dyn SecretStore>,
    auth: Arc<dyn IpatoolAuth>,
    chunk: usize,
    /// Чтение и запись `accounts.json` по одной.
    index_lock: Mutex<()>,
}

impl Sessions {
    pub fn new(
        index_path: PathBuf,
        store: Arc<dyn SecretStore>,
        auth: Arc<dyn IpatoolAuth>,
        chunk: usize,
    ) -> Self {
        Self {
            index_path,
            store,
            auth,
            chunk: chunk.max(1),
            index_lock: Mutex::new(()),
        }
    }

    /// Боевое: снимки в Keychain / Credential Manager, ipatool в `~/.ipatool`.
    pub fn real(index_path: PathBuf, home: &Path) -> Self {
        let chunk = if cfg!(windows) {
            CHUNK_WINDOWS
        } else {
            CHUNK_MAC
        };
        Self::new(
            index_path,
            Arc::new(KeyringStore::new(SNAPSHOT_SERVICE)),
            Arc::new(RealAuth::new(home.join(".ipatool"))),
            chunk,
        )
    }

    fn load(&self) -> Index {
        std::fs::read(&self.index_path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    fn edit(&self, f: impl FnOnce(&mut Index)) -> Result<(), String> {
        let _one = self.index_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut ix = self.load();
        f(&mut ix);
        let b = serde_json::to_vec_pretty(&ix).map_err(|e| e.to_string())?;
        write_atomic(&self.index_path, &b)
    }

    /// Кто входил: (адрес, есть ли снимок).
    pub fn known(&self) -> Vec<(String, bool)> {
        let _one = self.index_lock.lock().unwrap_or_else(|e| e.into_inner());
        self.load()
            .accounts
            .into_iter()
            .map(|k| (k.email, k.saved))
            .collect()
    }

    /// Запомнить адрес (без снимка, если его ещё нет).
    /// Явный вход: адрес в списке (без снимка, если его ещё нет), отметка «забыли» снята.
    pub fn remember(&self, email: &str) -> Result<(), String> {
        self.edit(|ix| {
            ix.forgotten.retain(|f| !same_id(f, email));
            if !ix.accounts.iter().any(|k| same_id(&k.email, email)) {
                ix.accounts.push(Known {
                    email: email.trim().to_string(),
                    saved: false,
                });
            }
        })
    }

    /// Этот Apple ID «забыли» и с тех пор в него явно не входили.
    pub fn is_forgotten(&self, email: &str) -> bool {
        let _one = self.index_lock.lock().unwrap_or_else(|e| e.into_inner());
        self.load().forgotten.iter().any(|f| same_id(f, email))
    }

    fn set_saved(&self, email: &str, saved: bool) -> Result<(), String> {
        self.edit(
            |ix| match ix.accounts.iter_mut().find(|k| same_id(&k.email, email)) {
                Some(k) => k.saved = saved,
                None => ix.accounts.push(Known {
                    email: email.trim().to_string(),
                    saved,
                }),
            },
        )
    }

    /// Кусок поколения. `id=0` зарезервирован для старых v1-имён `<id>#i`.
    fn chunk_user(k: &str, generation: Generation, i: usize) -> String {
        if generation.id == 0 {
            format!("{k}#{i}")
        } else {
            format!("{k}#{}.{i}", generation.id)
        }
    }

    /// v3 хранит только поколения и числа кусков. v1/v2 читаются как active-only и переводятся
    /// в v3 при ближайшем изменении; read-only восстановление не требует права записи в Keychain.
    fn header(&self, k: &str) -> Result<Option<SnapshotHeader>, String> {
        let Some(h) = self.store.get(k)? else {
            return Ok(None);
        };
        let h = std::str::from_utf8(&h).map_err(|_| "bad snapshot header")?;
        let parsed = if let Some(n) = h.strip_prefix("v1:") {
            SnapshotHeader {
                active: Some(Generation {
                    id: 0,
                    chunks: n.parse().map_err(|_| "bad snapshot header")?,
                }),
                pending_delete: vec![],
            }
        } else if let Some(rest) = h.strip_prefix("v2:") {
            let (id, n) = rest.split_once(':').ok_or("bad snapshot header")?;
            let id = id.parse().map_err(|_| "bad snapshot header")?;
            if id == 0 {
                return Err("bad snapshot header".into());
            }
            SnapshotHeader {
                active: Some(Generation {
                    id,
                    chunks: n.parse().map_err(|_| "bad snapshot header")?,
                }),
                pending_delete: vec![],
            }
        } else if let Some(json) = h.strip_prefix("v3:") {
            serde_json::from_str(json).map_err(|_| "bad snapshot header")?
        } else {
            return Err("bad snapshot header".into());
        };
        parsed.validate()?;
        Ok(Some(parsed))
    }

    fn write_header(&self, k: &str, header: &SnapshotHeader) -> Result<(), String> {
        header.validate()?;
        let mut encoded = b"v3:".to_vec();
        encoded.extend(serde_json::to_vec(header).map_err(|e| e.to_string())?);
        self.store.set(k, &encoded)
    }

    fn check_cancel(cancel: &AtomicBool) -> Result<(), String> {
        if cancel.load(Ordering::SeqCst) {
            Err("cancelled: keychain answered too late".into())
        } else {
            Ok(())
        }
    }

    /// Повторная уборка всех pending-поколений. Ошибка одного delete не мешает остальным;
    /// заголовок после каждого поколения фиксирует, что ещё надо удалить. Tombstone/active не
    /// затрагиваются. При отмене уже сделанные удаления тоже сначала отражаются в manifest.
    fn collect_pending(
        &self,
        k: &str,
        mut header: SnapshotHeader,
        cancel: &AtomicBool,
    ) -> Result<SnapshotHeader, String> {
        let original = header.pending_delete.clone();
        let mut remaining = Vec::new();
        let mut first_error = None;
        for (pos, generation) in original.iter().copied().enumerate() {
            let mut keep = false;
            let mut stopped = false;
            for i in 1..=generation.chunks {
                if Self::check_cancel(cancel).is_err() {
                    keep = true;
                    stopped = true;
                    break;
                }
                if let Err(e) = self.store.delete(&Self::chunk_user(k, generation, i)) {
                    keep = true;
                    if first_error.is_none() {
                        first_error = Some(e);
                    }
                }
                if Self::check_cancel(cancel).is_err() {
                    keep = true;
                    stopped = true;
                    break;
                }
            }
            if keep {
                remaining.push(generation);
            }
            header.pending_delete = remaining
                .iter()
                .copied()
                .chain(original[pos + 1..].iter().copied())
                .collect();
            self.write_header(k, &header)?;
            if stopped {
                return Err("cancelled: keychain answered too late".into());
            }
        }
        header.pending_delete = remaining;
        if let Some(e) = first_error {
            return Err(e);
        }
        Ok(header)
    }

    /// Откат недописанного/отменённого нового поколения. Если commit уже стал виден, сначала
    /// возвращаем прежний active; пока новое поколение active, его chunks не удаляются.
    fn abort_new(
        &self,
        k: &str,
        old: &SnapshotHeader,
        generation: Generation,
        written: usize,
    ) -> Result<(), String> {
        let mut current = self.header(k)?.unwrap_or_default();
        if current.active == Some(generation) {
            current = SnapshotHeader {
                active: old.active,
                pending_delete: old
                    .pending_delete
                    .iter()
                    .copied()
                    .chain([generation])
                    .collect(),
            };
            self.write_header(k, &current)?;
        } else if !current.pending_delete.contains(&generation) {
            current.pending_delete.push(generation);
            self.write_header(k, &current)?;
        }
        let mut first_error = None;
        for i in 1..=written {
            if let Err(e) = self.store.delete(&Self::chunk_user(k, generation, i))
                && first_error.is_none()
            {
                first_error = Some(e);
            }
        }
        if first_error.is_none() {
            current.pending_delete.retain(|g| *g != generation);
            self.write_header(k, &current)?;
        }
        first_error.map_or(Ok(()), Err)
    }

    /// Сначала новое поколение появляется в pending_delete, затем пишутся chunks, и лишь целое
    /// поколение становится active. Старый active переводится в pending_delete тем же commit.
    fn put_blob(&self, k: &str, blob: &[u8], cancel: &AtomicBool) -> Result<(), String> {
        Self::check_cancel(cancel)?;
        let old = self.header(k)?.unwrap_or_default();
        let old = self.collect_pending(k, old, cancel)?;
        Self::check_cancel(cancel)?;
        let last = old
            .active
            .iter()
            .chain(old.pending_delete.iter())
            .map(|g| g.id)
            .max()
            .unwrap_or(0);
        let id = last
            .checked_add(1)
            .filter(|id| *id != 0)
            .ok_or("snapshot generation exhausted")?;
        let generation = Generation {
            id,
            chunks: blob.chunks(self.chunk).len(),
        };
        let parts: Vec<&[u8]> = blob.chunks(self.chunk).collect();
        let mut staged = old.clone();
        staged.pending_delete.push(generation);
        let staged_write = self.write_header(k, &staged);
        if staged_write.is_err() || cancel.load(Ordering::SeqCst) {
            let error = staged_write
                .err()
                .unwrap_or_else(|| "cancelled: keychain answered too late".into());
            return match self.abort_new(k, &old, generation, 0) {
                Ok(()) => Err(error),
                Err(cleanup) => Err(format!("{error}; cleanup: {cleanup}")),
            };
        }
        for (i, part) in parts.iter().enumerate() {
            if let Err(error) = Self::check_cancel(cancel) {
                return match self.abort_new(k, &old, generation, i) {
                    Ok(()) => Err(error),
                    Err(cleanup) => Err(format!("{error}; cleanup: {cleanup}")),
                };
            }
            let result = self
                .store
                .set(&Self::chunk_user(k, generation, i + 1), part);
            if result.is_err() || cancel.load(Ordering::SeqCst) {
                let error = result
                    .err()
                    .unwrap_or_else(|| "cancelled: keychain answered too late".into());
                return match self.abort_new(k, &old, generation, i + 1) {
                    Ok(()) => Err(error),
                    Err(cleanup) => Err(format!("{error}; cleanup: {cleanup}")),
                };
            }
        }
        let mut committed = SnapshotHeader {
            active: Some(generation),
            pending_delete: old.pending_delete.clone(),
        };
        if let Some(active) = old.active {
            committed.pending_delete.push(active);
        }
        if let Err(error) = Self::check_cancel(cancel) {
            return match self.abort_new(k, &old, generation, parts.len()) {
                Ok(()) => Err(error),
                Err(cleanup) => Err(format!("{error}; cleanup: {cleanup}")),
            };
        }
        let commit = self.write_header(k, &committed);
        if commit.is_err() || cancel.load(Ordering::SeqCst) {
            let error = commit
                .err()
                .unwrap_or_else(|| "cancelled: keychain answered too late".into());
            return match self.abort_new(k, &old, generation, parts.len()) {
                Ok(()) => Err(error),
                Err(cleanup) => Err(format!("{error}; cleanup: {cleanup}")),
            };
        }
        self.collect_pending(k, committed, cancel).map(|_| ())
    }

    fn get_blob(&self, k: &str) -> Result<Option<Vec<u8>>, String> {
        let Some(header) = self.header(k)? else {
            return Ok(None);
        };
        let Some(generation) = header.active else {
            return Ok(None);
        };
        let mut out = Vec::new();
        for i in 1..=generation.chunks {
            out.extend(
                self.store
                    .get(&Self::chunk_user(k, generation, i))?
                    .ok_or("snapshot chunk missing")?,
            );
        }
        Ok(Some(out))
    }

    /// Tombstone публикуется до удаления chunks: после любого сбоя повторный forget знает все
    /// поколения. Header остаётся даже после полной уборки, с active=None и пустым pending_delete.
    fn drop_blob(&self, k: &str) -> Result<(), String> {
        let old = self.header(k)?.unwrap_or_default();
        let mut pending_delete = old.pending_delete;
        if let Some(active) = old.active {
            pending_delete.push(active);
        }
        let tombstone = SnapshotHeader {
            active: None,
            pending_delete,
        };
        self.write_header(k, &tombstone)?;
        self.collect_pending(k, tombstone, &AtomicBool::new(false))
            .map(|_| ())
    }

    /// Нынешний вход ipatool целиком.
    pub fn capture(&self) -> Result<Raw, String> {
        Ok(Raw {
            account: self.auth.read_account()?,
            cookies: self.auth.read_cookies()?,
        })
    }

    /// Читает текущие `account` + `cookies` сессии ipatool (алиас для чтения перед API-запросами).
    pub fn read_current_raw(&self) -> Result<Raw, String> {
        self.capture()
    }

    /// Поставить вход ipatool: сначала запись `account`, потом cookies. `None` — убрать.
    pub fn apply(&self, raw: &Raw) -> Result<(), String> {
        match &raw.account {
            Some(a) => self.auth.write_account(a)?,
            None => self.auth.delete_account()?,
        }
        match &raw.cookies {
            Some(c) => self.auth.write_cookies(c),
            None => self.auth.delete_cookies(),
        }
    }

    /// Вернуть вход ipatool к `before`; не вышло — убрать его совсем, чтобы ipatool был чистым,
    /// а не наполовину чужим. `true` — вход как до смены.
    pub fn rollback(&self, before: &Raw) -> bool {
        match self.apply(before) {
            Ok(()) => true,
            Err(e) => {
                crate::log::write("rollback session", &e.to_string());
                let a = self.auth.delete_account();
                let c = self.auth.delete_cookies();
                if let Err(e) = a.and(c) {
                    crate::log::write("clear session", &e.to_string());
                }
                false
            }
        }
    }

    /// Снимок нынешнего входа ipatool под адресом `email`. Записи `account` у ipatool нет —
    /// сохранять нечего: `NothingToSave`, адрес в списке «нужен вход».
    #[cfg(test)]
    pub fn save(&self, email: &str) -> Result<Saved, String> {
        self.save_unless(email, &AtomicBool::new(false))
    }

    /// Как `save`, но перед/после каждой записи SecretStore смотрит `cancel`. Новое поколение
    /// при отмене убирается либо остаётся в pending_delete для безопасного повтора.
    pub fn save_unless(&self, email: &str, cancel: &AtomicBool) -> Result<Saved, String> {
        Self::check_cancel(cancel)?;
        let raw = self.capture()?;
        Self::check_cancel(cancel)?;
        let Some(account) = raw.account else {
            self.mark_unsaved(email)?;
            return Ok(Saved::NothingToSave);
        };
        let snap = Snapshot {
            v: 1,
            account: STANDARD.encode(account),
            cookies: raw.cookies.map(|c| STANDARD.encode(c)),
        };
        let blob = serde_json::to_vec(&snap).map_err(|e| e.to_string())?;
        self.put_blob(&key(email), &blob, cancel)?;
        Self::check_cancel(cancel)?;
        self.set_saved(email, true)?;
        Ok(Saved::Yes)
    }

    /// Снимок `email` (без записи куда-либо). `Ok(None)` — снимка нет или индекс запрещает его.
    pub fn snapshot_of(&self, email: &str) -> Result<Option<Raw>, String> {
        let saved = {
            let _one = self.index_lock.lock().unwrap_or_else(|e| e.into_inner());
            self.load()
                .accounts
                .iter()
                .any(|k| k.saved && same_id(&k.email, email))
        };
        if !saved {
            return Ok(None);
        }
        let Some(blob) = self.get_blob(&key(email))? else {
            return Ok(None);
        };
        let snap: Snapshot = serde_json::from_slice(&blob).map_err(|_| "bad snapshot")?;
        let account = STANDARD.decode(&snap.account).map_err(|_| "bad snapshot")?;
        let cookies = snap
            .cookies
            .map(|c| STANDARD.decode(c))
            .transpose()
            .map_err(|_| "bad snapshot")?;
        Ok(Some(Raw {
            account: Some(account),
            cookies,
        }))
    }

    #[cfg(test)]
    /// Вернуть снимок `email` на место ipatool. `Ok(false)` — снимка нет. Если в снимке не было
    /// cookies, нынешние убираются (они чужого аккаунта).
    pub fn restore(&self, email: &str) -> Result<bool, String> {
        let Some(raw) = self.snapshot_of(email)? else {
            return Ok(false);
        };
        self.apply(&raw)?;
        Ok(true)
    }

    /// Снимок не того аккаунта или испорчен: убрать его, адрес остаётся «нужен вход».
    pub fn drop_snapshot(&self, email: &str) {
        if let Err(e) = self.drop_blob(&key(email)) {
            crate::log::write("drop snapshot", &e.to_string());
        }
        if let Err(e) = self.set_saved(email, false) {
            crate::log::write("accounts index", &e);
        }
    }

    /// «Забыть»: убрать снимок и адрес из списка. Копии не трогаются.
    pub fn forget(&self, email: &str) -> Result<(), String> {
        self.drop_blob(&key(email))?;
        self.edit(|ix| {
            ix.accounts.retain(|k| !same_id(&k.email, email));
            if !ix.forgotten.iter().any(|f| same_id(f, email)) {
                ix.forgotten.push(key(email));
            }
        })
    }

    /// Снимок испорчен или не подошёл: в списке «нужен вход».
    pub fn mark_unsaved(&self, email: &str) -> Result<(), String> {
        self.set_saved(email, false)
    }

    /// Logout/forget текущего входа удаляет и отложенные повреждённые cookies.
    pub fn delete_cookies(&self) -> Result<(), String> {
        self.auth.delete_cookies()
    }
}

/// Итог `Sessions::save`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Saved {
    Yes,
    /// У ipatool нет входа: снимать нечего.
    NothingToSave,
}

/// Итог выбора аккаунта: вошли снимком или нужен вход с подставленным адресом.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct UseOutcome {
    pub restored: bool,
    /// Вход ipatool после смены (при `restored`).
    pub account: Option<Account>,
    /// Не вошли, но вход ipatool как до смены (ничего не тронули или откатили). `false` при
    /// неудаче — ipatool чистый, без входа.
    pub kept: bool,
    pub error: Option<crate::errors::AppError>,
    /// Ошибка — на шаге сохранения нынешнего входа: «Перейти без сохранения» поможет.
    pub save_failed: bool,
    /// Шаг со связкой ключей ещё доделывается в фоне: вход ipatool может смениться позже,
    /// его надо сверить, когда шаг кончится (`Session::info` дождётся очереди).
    pub unsettled: bool,
}

/// Снимок нынешнего входа под `email` (до того, как ipatool его перезапишет). Ошибки — в лог.
/// `SaveSessionFailed` — хранилище отказало (например, «Запретить» в окне macOS);
/// `KeychainWaiting` — окно разрешения ждёт ответа, снимок отменён; `Busy` — очередь к ipatool.
/// `on_slow` — подсказка про окно macOS, пока ждём связку ключей.
pub async fn save_current_hinted(
    session: &Session,
    sessions: &Arc<Sessions>,
    email: &str,
    on_slow: &(dyn Fn() + Send + Sync),
) -> Result<(), AppError> {
    let (s, e) = (sessions.clone(), email.to_string());
    match session
        .exclusive_cancelable(move |cancel| s.save_unless(&e, cancel), on_slow)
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

/// Перед входом: прежний вход ipatool (`current`) — снимком, чтобы вернуться без пароля.
/// В другой Apple ID без снимка нельзя: ipatool его затрёт — ошибка, интерфейс предложит
/// «Войти без сохранения» (`skip_save`): прежний адрес остаётся в списке «нужен вход».
/// В тот же Apple ID сбой снимка не мешает.
/// `on_slow` — связка ключей молчит дольше `keychain_hint`: подсказать про окно macOS.
pub async fn prepare_login(
    session: &Session,
    sessions: &Arc<Sessions>,
    current: Option<&str>,
    target: &str,
    skip_save: bool,
    on_slow: &(dyn Fn() + Send + Sync),
) -> Result<(), AppError> {
    let Some(cur) = current else { return Ok(()) };
    // Вход мёртв (защёлка с отметкой между запусками): снимать нечего — снимок мёртвой записи
    // при возврате на адрес лишь породил бы лишний перевход сохранённым паролем.
    if session.login_dead() {
        crate::log::write(
            "login",
            &format!(
                "previous session of {} is dead, not saved",
                crate::device::mask_email(cur)
            ),
        );
        if let Err(e) = sessions.mark_unsaved(cur) {
            crate::log::write("accounts index", &e);
            return Err(AppError::SaveSessionFailed);
        }
        return Ok(());
    }
    if skip_save {
        crate::log::write(
            "login",
            &format!(
                "previous session of {} not saved (user chose to go on)",
                crate::device::mask_email(cur)
            ),
        );
        if let Err(e) = sessions.mark_unsaved(cur) {
            crate::log::write("accounts index", &e);
            return Err(AppError::SaveSessionFailed);
        }
        return Ok(());
    }
    match save_current_hinted(session, sessions, cur, on_slow).await {
        Err(e) if !same_id(cur, target) => Err(e),
        _ => Ok(()),
    }
}

/// Ошибки, при которых вход из снимка мёртв: Apple просит войти заново.
fn stale(e: &crate::errors::AppError) -> bool {
    use crate::errors::AppError::*;
    matches!(
        e,
        NotLoggedIn
            | AccountDisabled
            | AppleChangedLogin
            | WrongCredentials
            | CodeRejected
            | AuthCodeRequired
            | AccountActionRequired { .. }
    )
}

/// Вход ipatool после шага со связкой ключей, доделанного в фоне: `auth info` (ждёт своей
/// очереди, то есть конца шага), затем проверка у Apple, как в `switch_to`. Мёртвый вход
/// не берём — адрес «нужен вход»; сеть недоступна — берём. «Забытый» не берём.
pub async fn settled_login(session: &Session, sessions: &Arc<Sessions>) -> Option<Account> {
    let acc = match session.info().await {
        Ok(Some(a)) if !sessions.is_forgotten(&a.email) => a,
        Ok(_) => return None,
        Err(e) => {
            crate::log::write("settled login", &e.to_string());
            return None;
        }
    };
    match session.check_replacement_token().await {
        Err(e) if stale(&e) => {
            session.reject_replacement();
            if let Err(e) = sessions.mark_unsaved(&acc.email) {
                crate::log::write("accounts index", &e);
            }
            None
        }
        other => {
            if let Err(e) = other {
                crate::log::write("settled login: token check", &e.to_string());
            }
            // Как и при обычном restore, сеть не считается мёртвым входом; stale выше не подтверждает.
            session.confirm_live_replacement();
            Some(acc)
        }
    }
}

/// Перейти на аккаунт `email`, как одна операция:
/// 1. нынешний вход (`current`, другой адрес) сохраняется снимком; не вышло — ничего не меняем,
///    `SaveSessionFailed`;
/// 2. вход ipatool запоминается как есть, снимок `email` ставится на место (запись `account`,
///    потом cookies);
/// 3. `auth info` должен вернуть тот же адрес (без регистра), затем `list-purchases -l 1` у Apple
///    подтверждает, что вход живой.
///
/// Любой сбой записи, чужой адрес или мёртвый вход — откат к запомненному (`kept: true`); откат
/// не удался — вход ipatool убирается совсем (`kept: false`). Чужой адрес — снимок удаляется,
/// мёртвый вход — «нужен вход». Сеть недоступна на шаге 3 — вход оставляем.
#[cfg(test)]
pub async fn switch_to(
    session: &Session,
    sessions: &Arc<Sessions>,
    current: Option<&str>,
    email: &str,
) -> UseOutcome {
    switch_to_with(session, sessions, current, email, false, &|| {}).await
}

/// `switch_to`; `skip_save` — прежний вход не сохранять («Перейти без сохранения»), он в списке
/// «нужен вход». Связка ключей ждёт окна разрешения — `on_slow` (подсказка) через
/// `keychain_hint`, а по сроку `KeychainWaiting` в `error`.
pub async fn switch_to_with(
    session: &Session,
    sessions: &Arc<Sessions>,
    current: Option<&str>,
    email: &str,
    skip_save: bool,
    on_slow: &(dyn Fn() + Send + Sync),
) -> UseOutcome {
    let kept = |error| UseOutcome {
        kept: true,
        error,
        ..Default::default()
    };
    if let Some(cur) = current {
        if same_id(cur, email) {
            if let Ok(Some(acc)) = session.info().await
                && same_id(&acc.email, email)
            {
                return UseOutcome {
                    restored: true,
                    account: Some(acc),
                    ..Default::default()
                };
            }
        } else if let Err(e) =
            prepare_login(session, sessions, Some(cur), email, skip_save, on_slow).await
        {
            return UseOutcome {
                save_failed: true,
                ..kept(Some(e))
            };
        }
    }
    let (s, e) = (sessions.clone(), email.to_string());
    let snap = match session
        .exclusive_read_hinted(move || s.snapshot_of(&e), on_slow)
        .await
    {
        Ok(Ok(Some(raw))) => raw,
        Ok(Ok(None)) => return kept(None),
        Ok(Err(err)) => {
            crate::log::write("restore session", &err);
            sessions.drop_snapshot(email);
            return kept(None);
        }
        // ждём окно разрешения: снимок не трогаем, он, скорее всего, цел; чтение ничего не меняет
        Err(e) => return kept(Some(e)),
    };
    let s = sessions.clone();
    let before = match session
        .exclusive_read_hinted(move || s.capture(), on_slow)
        .await
    {
        Ok(Ok(raw)) => raw,
        Ok(Err(err)) => {
            crate::log::write("restore session", &err);
            return kept(None);
        }
        Err(e) => return kept(Some(e)),
    };
    let rollback = |before: Raw| {
        let s = sessions.clone();
        async move {
            match session
                .exclusive_hinted(move || s.rollback(&before), on_slow)
                .await
            {
                Ok(ok) => UseOutcome {
                    kept: ok,
                    ..Default::default()
                },
                // откат ещё пишет: каким будет вход, узнаем, когда допишет
                Err(e) => UseOutcome {
                    error: Some(e),
                    unsettled: true,
                    ..Default::default()
                },
            }
        }
    };
    let s = sessions.clone();
    match session
        .exclusive_replace_hinted(move || s.apply(&snap), on_slow)
        .await
    {
        Ok(Ok(())) => {}
        Ok(Err(err)) => {
            crate::log::write("restore session", &err);
            return rollback(before).await;
        }
        // запись ещё ждёт окна и доделается сама: каким будет вход, заранее не знаем
        Err(e) => {
            return UseOutcome {
                error: Some(e),
                unsettled: true,
                ..Default::default()
            };
        }
    }
    let acc = match session.info().await {
        Ok(Some(acc)) if same_id(&acc.email, email) => acc,
        Ok(Some(_)) => {
            sessions.drop_snapshot(email);
            return rollback(before).await;
        }
        other => {
            if let Err(e) = other {
                crate::log::write("restore session", &format!("{e}"));
            }
            if let Err(e) = sessions.mark_unsaved(email) {
                crate::log::write("accounts index", &e);
            }
            return rollback(before).await;
        }
    };
    match session.check_replacement_token().await {
        Err(e) if stale(&e) => {
            session.reject_replacement();
            if let Err(e) = sessions.mark_unsaved(email) {
                crate::log::write("accounts index", &e);
            }
            rollback(before).await
        }
        other => {
            if let Err(e) = other {
                // сеть или серверы Apple: вход оставляем, его проверит первый же запрос
                crate::log::write("token check", &format!("{e}"));
            }
            session.confirm_live_replacement();
            UseOutcome {
                restored: true,
                account: Some(acc),
                ..Default::default()
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod fake {
    use super::*;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    /// Хранилище в памяти; `max` — предел записи, как у Credential Manager; `fail_sets` — запись падает.
    #[derive(Default)]
    pub struct MemStore {
        pub items: Mutex<HashMap<String, Vec<u8>>>,
        pub max: Option<usize>,
        pub fail_sets: AtomicBool,
        /// Сколько записей ещё пройдёт, дальше падают (`None` — без предела).
        pub sets_left: Mutex<Option<usize>>,
        /// Число отказов удаления по имени записи: проверка повторной уборки сирот.
        pub fail_deletes: Mutex<HashMap<String, u32>>,
    }
    impl SecretStore for MemStore {
        fn get(&self, user: &str) -> Result<Option<Vec<u8>>, String> {
            Ok(self.items.lock().unwrap().get(user).cloned())
        }
        fn set(&self, user: &str, data: &[u8]) -> Result<(), String> {
            if self.fail_sets.load(Ordering::SeqCst) {
                return Err("keychain denied".into());
            }
            if let Some(n) = self.sets_left.lock().unwrap().as_mut() {
                if *n == 0 {
                    return Err("keychain full".into());
                }
                *n -= 1;
            }
            if self.max.is_some_and(|m| data.len() > m) {
                return Err("too long".into());
            }
            self.items
                .lock()
                .unwrap()
                .insert(user.into(), data.to_vec());
            Ok(())
        }
        fn delete(&self, user: &str) -> Result<(), String> {
            if let Some(n) = self.fail_deletes.lock().unwrap().get_mut(user)
                && *n > 0
            {
                *n -= 1;
                return Err("keychain delete failed".into());
            }
            self.items.lock().unwrap().remove(user);
            Ok(())
        }
    }

    /// Вход ipatool в памяти. `fail_*` — сколько следующих записей упадёт.
    #[derive(Default)]
    pub struct MemAuth {
        pub account: Mutex<Option<Vec<u8>>>,
        pub cookies: Mutex<Option<Vec<u8>>>,
        pub fail_account: AtomicU32,
        pub fail_cookies: AtomicU32,
        /// Чтение записи висит столько (окно разрешения macOS, которого никто не видит).
        pub read_hang: Mutex<Option<std::time::Duration>>,
        /// Запись `account` висит столько.
        pub write_hang: Mutex<Option<std::time::Duration>>,
    }
    fn take(n: &AtomicU32) -> bool {
        let mut cur = n.load(Ordering::SeqCst);
        while let Some(next) = cur.checked_sub(1) {
            match n.compare_exchange_weak(cur, next, Ordering::SeqCst, Ordering::SeqCst) {
                Ok(_) => return true,
                Err(actual) => cur = actual,
            }
        }
        false
    }
    impl MemAuth {
        pub fn state(&self) -> Raw {
            Raw {
                account: self.account.lock().unwrap().clone(),
                cookies: self.cookies.lock().unwrap().clone(),
            }
        }
    }
    impl IpatoolAuth for MemAuth {
        fn read_account(&self) -> Result<Option<Vec<u8>>, String> {
            let hang = *self.read_hang.lock().unwrap();
            if let Some(d) = hang {
                std::thread::sleep(d);
            }
            Ok(self.account.lock().unwrap().clone())
        }
        fn write_account(&self, data: &[u8]) -> Result<(), String> {
            let hang = *self.write_hang.lock().unwrap();
            if let Some(d) = hang {
                std::thread::sleep(d);
            }
            if take(&self.fail_account) {
                return Err("keychain write failed".into());
            }
            *self.account.lock().unwrap() = Some(data.to_vec());
            Ok(())
        }
        fn delete_account(&self) -> Result<(), String> {
            *self.account.lock().unwrap() = None;
            Ok(())
        }
        fn read_cookies(&self) -> Result<Option<Vec<u8>>, String> {
            Ok(self.cookies.lock().unwrap().clone())
        }
        fn write_cookies(&self, data: &[u8]) -> Result<(), String> {
            if take(&self.fail_cookies) {
                return Err("disk full".into());
            }
            *self.cookies.lock().unwrap() = Some(data.to_vec());
            Ok(())
        }
        fn delete_cookies(&self) -> Result<(), String> {
            *self.cookies.lock().unwrap() = None;
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::{MemAuth, MemStore};
    use super::*;
    use crate::errors::AppError;
    use crate::ipatool::runner::{FakeRunner, RunResult};
    use std::sync::atomic::Ordering;

    const ME: &str = "me@example.com";
    const OTHER: &str = "other@example.com";

    struct Env {
        _t: tempfile::TempDir,
        store: Arc<MemStore>,
        auth: Arc<MemAuth>,
        s: Arc<Sessions>,
        index: PathBuf,
    }

    fn env(max: Option<usize>, chunk: usize) -> Env {
        let t = tempfile::tempdir().unwrap();
        let store = Arc::new(MemStore {
            max,
            ..Default::default()
        });
        let auth = Arc::new(MemAuth::default());
        let index = t.path().join("data/accounts.json");
        let s = Arc::new(Sessions::new(
            index.clone(),
            store.clone(),
            auth.clone(),
            chunk,
        ));
        Env {
            _t: t,
            store,
            auth,
            s,
            index,
        }
    }

    fn raw(token: &[u8], cookies: Option<&[u8]>) -> Raw {
        Raw {
            account: Some(token.to_vec()),
            cookies: cookies.map(<[u8]>::to_vec),
        }
    }

    impl Env {
        /// ipatool вошёл в аккаунт: запись и cookies.
        fn ipatool_as(&self, token: &[u8], cookies: Option<&[u8]>) {
            *self.auth.account.lock().unwrap() = Some(token.to_vec());
            *self.auth.cookies.lock().unwrap() = cookies.map(<[u8]>::to_vec);
        }
        fn cookies(&self) -> Option<Vec<u8>> {
            self.auth.cookies.lock().unwrap().clone()
        }
        /// ME вошёл (ipatool), у OTHER есть снимок.
        fn me_now_other_saved(&self) {
            self.ipatool_as(b"token-other", Some(b"c-other"));
            self.s.save(OTHER).unwrap();
            self.ipatool_as(b"token-me", Some(b"c-me"));
        }
        fn has_blob(&self, email: &str) -> bool {
            self.s
                .header(&key(email))
                .unwrap()
                .is_some_and(|h| h.active.is_some())
        }
    }

    #[test]
    fn snapshot_roundtrip_per_account() {
        let e = env(None, CHUNK_MAC);
        e.ipatool_as(b"token-me", Some(b"cookie-me"));
        e.s.save(ME).unwrap();
        e.ipatool_as(b"token-other", Some(b"cookie-other"));
        e.s.save("Other@Example.com").unwrap();
        assert_eq!(e.s.restore("ME@example.com "), Ok(true));
        assert_eq!(e.auth.state(), raw(b"token-me", Some(b"cookie-me")));
        assert_eq!(e.s.restore(OTHER), Ok(true));
        assert_eq!(e.auth.state(), raw(b"token-other", Some(b"cookie-other")));
        assert_eq!(
            e.s.known(),
            vec![
                (ME.to_string(), true),
                ("Other@Example.com".to_string(), true)
            ]
        );
    }

    #[test]
    fn restore_without_snapshot_changes_nothing() {
        let e = env(None, CHUNK_MAC);
        e.ipatool_as(b"token-me", Some(b"cookie-me"));
        assert_eq!(e.s.restore(OTHER), Ok(false));
        assert_eq!(e.auth.state(), raw(b"token-me", Some(b"cookie-me")));
    }

    #[test]
    fn snapshot_without_cookies_removes_foreign_cookies() {
        let e = env(None, CHUNK_MAC);
        e.ipatool_as(b"token-me", None);
        e.s.save(ME).unwrap();
        e.ipatool_as(b"token-other", Some(b"cookie-other"));
        assert_eq!(e.s.restore(ME), Ok(true));
        assert!(e.cookies().is_none());
    }

    #[test]
    fn save_without_ipatool_account_is_nothing_to_save() {
        let e = env(None, CHUNK_MAC);
        e.s.remember(ME).unwrap();
        assert_eq!(e.s.save(ME), Ok(Saved::NothingToSave));
        assert!(e.store.items.lock().unwrap().is_empty());
        assert_eq!(
            e.s.known(),
            vec![(ME.to_string(), false)],
            "честно: для него нужен вход"
        );
    }

    #[test]
    fn cancelled_save_writes_nothing() {
        let e = env(None, CHUNK_MAC);
        e.ipatool_as(b"token-me", None);
        assert!(e.s.save_unless(ME, &AtomicBool::new(true)).is_err());
        assert!(e.store.items.lock().unwrap().is_empty());
    }

    fn assert_all_chunks_tracked(items: &std::collections::HashMap<String, Vec<u8>>, email: &str) {
        let mut tracked = std::collections::HashSet::new();
        if let Some(header) = items.get(email) {
            let text = std::str::from_utf8(header).unwrap();
            let add = |tracked: &mut std::collections::HashSet<String>, id: u64, chunks: usize| {
                for i in 1..=chunks {
                    tracked.insert(if id == 0 {
                        format!("{email}#{i}")
                    } else {
                        format!("{email}#{id}.{i}")
                    });
                }
            };
            if let Some(n) = text.strip_prefix("v1:") {
                add(&mut tracked, 0, n.parse().unwrap());
            } else if let Some(rest) = text.strip_prefix("v2:") {
                let (id, n) = rest.split_once(':').unwrap();
                add(&mut tracked, id.parse().unwrap(), n.parse().unwrap());
            } else if let Some(json) = text.strip_prefix("v3:") {
                let h: serde_json::Value = serde_json::from_str(json).unwrap();
                if let Some(g) = h.get("active").and_then(|g| g.as_object()) {
                    add(
                        &mut tracked,
                        g["id"].as_u64().unwrap(),
                        g["chunks"].as_u64().unwrap() as usize,
                    );
                }
                for g in h["pending_delete"].as_array().unwrap() {
                    add(
                        &mut tracked,
                        g["id"].as_u64().unwrap(),
                        g["chunks"].as_u64().unwrap() as usize,
                    );
                }
            }
        }
        for name in items.keys().filter(|name| name.as_str() != email) {
            assert!(
                tracked.contains(name),
                "untracked secret chunk remains: {name}"
            );
        }
    }

    fn assert_no_chunks(e: &Env) {
        let items = e.store.items.lock().unwrap();
        let left: Vec<&String> = items.keys().filter(|name| name.as_str() != ME).collect();
        assert!(left.is_empty(), "secret chunks survived cleanup: {left:?}");
    }

    #[test]
    fn orphan_retry_covers_every_deletion_fault_during_replace_and_forget() {
        for target in 1..=6 {
            let e = env(None, 32);
            e.ipatool_as(&[b'a'; 90], Some(&[b'c'; 40]));
            e.s.save(ME).unwrap();
            let old_chunks: Vec<String> = e
                .store
                .items
                .lock()
                .unwrap()
                .keys()
                .filter(|name| name.as_str() != ME)
                .cloned()
                .collect();
            let Some(target_name) = old_chunks.get(target - 1).cloned() else {
                break;
            };
            e.ipatool_as(&[b'b'; 110], Some(&[b'd'; 50]));
            e.store.fail_deletes.lock().unwrap().insert(target_name, 1);
            let _ = e.s.save(ME);
            assert_all_chunks_tracked(&e.store.items.lock().unwrap(), ME);
            let _ = e.s.forget(ME);
            assert_no_chunks(&e);

            let e = env(None, 32);
            e.ipatool_as(&[b'a'; 90], Some(&[b'c'; 40]));
            e.s.save(ME).unwrap();
            let chunks: Vec<String> = e
                .store
                .items
                .lock()
                .unwrap()
                .keys()
                .filter(|name| name.as_str() != ME)
                .cloned()
                .collect();
            e.store
                .fail_deletes
                .lock()
                .unwrap()
                .insert(chunks[target - 1].clone(), 1);
            assert!(e.s.forget(ME).is_err(), "deletion failure must be visible");
            let tombstone = e.s.header(ME).unwrap().unwrap();
            assert!(
                tombstone.active.is_none() && !tombstone.pending_delete.is_empty(),
                "failed chunks remain retryable"
            );
            assert_all_chunks_tracked(&e.store.items.lock().unwrap(), ME);
            e.s.forget(ME).unwrap();
            assert_no_chunks(&e);
        }
    }

    #[derive(Default)]
    struct CancelStore {
        inner: MemStore,
        cancel: AtomicBool,
        sets: std::sync::atomic::AtomicUsize,
        deletes: std::sync::atomic::AtomicUsize,
        cancel_set: Mutex<Option<usize>>,
        cancel_delete: Mutex<Option<usize>>,
    }

    impl CancelStore {
        fn trip(count: usize, target: &Mutex<Option<usize>>, cancel: &AtomicBool) {
            let mut target = target.lock().unwrap();
            if *target == Some(count) {
                *target = None;
                cancel.store(true, Ordering::SeqCst);
            }
        }
    }

    impl SecretStore for CancelStore {
        fn get(&self, user: &str) -> Result<Option<Vec<u8>>, String> {
            self.inner.get(user)
        }
        fn set(&self, user: &str, data: &[u8]) -> Result<(), String> {
            let count = self.sets.fetch_add(1, Ordering::SeqCst) + 1;
            let result = self.inner.set(user, data);
            Self::trip(count, &self.cancel_set, &self.cancel);
            result
        }
        fn delete(&self, user: &str) -> Result<(), String> {
            let count = self.deletes.fetch_add(1, Ordering::SeqCst) + 1;
            let result = self.inner.delete(user);
            Self::trip(count, &self.cancel_delete, &self.cancel);
            result
        }
    }

    struct CancelEnv {
        _t: tempfile::TempDir,
        store: Arc<CancelStore>,
        auth: Arc<MemAuth>,
        s: Arc<Sessions>,
    }

    fn cancel_env() -> CancelEnv {
        let t = tempfile::tempdir().unwrap();
        let store = Arc::new(CancelStore::default());
        let auth = Arc::new(MemAuth::default());
        let s = Arc::new(Sessions::new(
            t.path().join("accounts.json"),
            store.clone(),
            auth.clone(),
            32,
        ));
        CancelEnv {
            _t: t,
            store,
            auth,
            s,
        }
    }

    impl CancelEnv {
        fn login(&self, byte: u8) {
            *self.auth.account.lock().unwrap() = Some(vec![byte; 90]);
            *self.auth.cookies.lock().unwrap() = Some(vec![byte.wrapping_add(1); 40]);
        }
        fn assert_tracked(&self) {
            assert_all_chunks_tracked(&self.store.inner.items.lock().unwrap(), ME);
        }
        fn assert_cleaned(&self) {
            let items = self.store.inner.items.lock().unwrap();
            let left: Vec<&String> = items.keys().filter(|name| name.as_str() != ME).collect();
            assert!(
                left.is_empty(),
                "secret chunks survived cancellation cleanup: {left:?}"
            );
        }
    }

    #[test]
    fn cancellation_after_every_secret_store_set_cleans_or_tracks_the_new_generation() {
        let control = cancel_env();
        control.login(b'a');
        control.s.save(ME).unwrap();
        control.login(b'b');
        let before = control.store.sets.load(Ordering::SeqCst);
        control.s.save(ME).unwrap();
        let writes = control.store.sets.load(Ordering::SeqCst) - before;
        assert!(writes >= 2, "chunk writes and a header commit are covered");
        for target in 1..=writes {
            let e = cancel_env();
            e.login(b'a');
            e.s.save(ME).unwrap();
            e.login(b'b');
            let base = e.store.sets.load(Ordering::SeqCst);
            *e.store.cancel_set.lock().unwrap() = Some(base + target);
            assert!(
                e.s.save_unless(ME, &e.store.cancel).is_err(),
                "set #{target} observed cancellation"
            );
            e.assert_tracked();
            let _ = e.s.forget(ME);
            e.assert_cleaned();
        }
    }

    #[test]
    fn cancellation_after_every_old_chunk_delete_leaves_a_retryable_manifest() {
        let control = cancel_env();
        control.login(b'a');
        control.s.save(ME).unwrap();
        control.login(b'b');
        let before = control.store.deletes.load(Ordering::SeqCst);
        control.s.save(ME).unwrap();
        let deletes = control.store.deletes.load(Ordering::SeqCst) - before;
        assert!(deletes > 1, "multi-chunk deletion is covered");
        for target in 1..=deletes {
            let e = cancel_env();
            e.login(b'a');
            e.s.save(ME).unwrap();
            e.login(b'b');
            let base = e.store.deletes.load(Ordering::SeqCst);
            *e.store.cancel_delete.lock().unwrap() = Some(base + target);
            assert!(
                e.s.save_unless(ME, &e.store.cancel).is_err(),
                "delete #{target} observed cancellation"
            );
            e.assert_tracked();
            let _ = e.s.forget(ME);
            e.assert_cleaned();
        }
    }

    #[test]
    fn unsaved_and_orphaned_blobs_fail_closed() {
        let e = env(None, CHUNK_MAC);
        e.ipatool_as(b"opaque-a", Some(b"cookie-a"));
        e.s.save(ME).unwrap();
        e.s.mark_unsaved(ME).unwrap();
        assert_eq!(
            e.s.snapshot_of(ME),
            Ok(None),
            "saved=false invalidates the old blob"
        );
        assert_eq!(e.s.restore(ME), Ok(false));
        e.s.set_saved(ME, true).unwrap();
        assert!(e.s.snapshot_of(ME).is_ok());
        e.s.forget(ME).unwrap();
        assert_eq!(
            e.s.snapshot_of(ME),
            Ok(None),
            "a tombstone never exposes retained chunks"
        );

        let orphan = env(None, CHUNK_MAC);
        orphan.ipatool_as(b"opaque-b", None);
        orphan.s.save(ME).unwrap();
        std::fs::write(&orphan.index, br#"{"accounts":[],"forgotten":[]}"#).unwrap();
        assert_eq!(
            orphan.s.snapshot_of(ME),
            Ok(None),
            "an index-less blob is an orphan"
        );
    }

    #[test]
    fn v1_and_v2_snapshots_restore_and_migrate_on_the_next_save() {
        for version in [1, 2] {
            let e = env(None, CHUNK_MAC);
            let snap = Snapshot {
                v: 1,
                account: STANDARD.encode(b"legacy-opaque"),
                cookies: Some(STANDARD.encode(b"legacy-cookie")),
            };
            let blob = serde_json::to_vec(&snap).unwrap();
            let (header, chunk_name) = if version == 1 {
                ("v1:1".to_string(), format!("{ME}#1"))
            } else {
                ("v2:7:1".to_string(), format!("{ME}#7.1"))
            };
            e.store.set(ME, header.as_bytes()).unwrap();
            e.store.set(&chunk_name, &blob).unwrap();
            e.s.set_saved(ME, true).unwrap();
            assert_eq!(e.s.restore(ME), Ok(true));
            assert_eq!(
                e.auth.state(),
                raw(b"legacy-opaque", Some(b"legacy-cookie"))
            );
            e.ipatool_as(b"new-opaque", Some(b"new-cookie"));
            e.s.save(ME).unwrap();
            let header = e.store.items.lock().unwrap().get(ME).cloned().unwrap();
            assert!(
                std::str::from_utf8(&header).unwrap().starts_with("v3:"),
                "legacy header migrated"
            );
            assert_all_chunks_tracked(&e.store.items.lock().unwrap(), ME);
        }
    }

    #[cfg(unix)]
    #[test]
    fn real_auth_cookies_have_owner_only_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let a = RealAuth::new(t.path().join(".ipatool"));
        a.write_cookies(b"opaque-cookie").unwrap();
        let mode = std::fs::metadata(t.path().join(".ipatool/cookies"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        a.write_cookies(b"opaque-cookie-2").unwrap();
        let mode = std::fs::metadata(t.path().join(".ipatool/cookies"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600, "replacement remains restrictive");
    }

    #[test]
    fn delete_cookies_removes_only_strict_regular_broken_backups() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join(".ipatool");
        std::fs::create_dir_all(&dir).unwrap();
        let a = RealAuth::new(dir.clone());
        for name in ["cookies", "cookies.broken-0", "cookies.broken-123456"] {
            std::fs::write(dir.join(name), b"opaque").unwrap();
        }
        for name in [
            "cookies.broken-",
            "cookies.broken-12x",
            "cookies.broken-1.extra",
            "other",
        ] {
            std::fs::write(dir.join(name), b"keep").unwrap();
        }
        std::fs::create_dir(dir.join("cookies.broken-999")).unwrap();
        a.delete_cookies().unwrap();
        a.delete_cookies().unwrap();
        let mut left: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(
            left,
            [
                "cookies.broken-",
                "cookies.broken-1.extra",
                "cookies.broken-12x",
                "cookies.broken-999",
                "other"
            ]
        );
    }

    #[test]
    fn broken_cookie_metadata_fault_is_returned_and_does_not_stop_cleanup() {
        let t = tempfile::tempdir().unwrap();
        let metadata_fault = t.path().join("cookies.broken-1");
        let non_regular = t.path().join("cookies.broken-2");
        let regular = t.path().join("cookies.broken-3");
        for path in [&metadata_fault, &non_regular, &regular] {
            std::fs::write(path, b"opaque").unwrap();
        }
        let mut result = Ok(());
        remove_broken_cookie_entry(
            &metadata_fault,
            Err("injected metadata fault".into()),
            &mut result,
        );
        assert_eq!(result.as_ref().unwrap_err(), "injected metadata fault");
        remove_broken_cookie_entry(&non_regular, Ok(false), &mut result);
        remove_broken_cookie_entry(&regular, Ok(true), &mut result);
        assert!(
            metadata_fault.exists(),
            "unknown file type remains for a later retry"
        );
        assert!(non_regular.exists(), "symlink/other file type is skipped");
        assert!(
            !regular.exists(),
            "a metadata fault does not stop later entries"
        );
        assert_eq!(
            result.as_ref().unwrap_err(),
            "injected metadata fault",
            "first error is preserved"
        );
        remove_broken_cookie_entry(&metadata_fault, Ok(true), &mut result);
        assert!(
            !metadata_fault.exists(),
            "a later cleanup can retry the unknown entry"
        );
    }

    #[test]
    fn real_auth_cookies_are_files_written_whole() {
        let t = tempfile::tempdir().unwrap();
        let a = RealAuth::new(t.path().join(".ipatool"));
        assert_eq!(a.read_cookies(), Ok(None));
        a.write_cookies(b"c1").unwrap();
        a.write_cookies(b"c2").unwrap();
        assert_eq!(a.read_cookies(), Ok(Some(b"c2".to_vec())));
        let left: Vec<_> = std::fs::read_dir(t.path().join(".ipatool"))
            .unwrap()
            .map(|x| x.unwrap().file_name())
            .collect();
        assert_eq!(
            left,
            vec![std::ffi::OsString::from("cookies")],
            "без временных файлов"
        );
        a.delete_cookies().unwrap();
        a.delete_cookies().unwrap();
        assert_eq!(a.read_cookies(), Ok(None));
    }

    #[test]
    fn big_snapshot_is_split_for_credential_manager() {
        let e = env(Some(2560), CHUNK_WINDOWS);
        let token: Vec<u8> = (0..6000u32).map(|i| (i % 251) as u8).collect();
        let cookies = vec![b'c'; 9000];
        e.ipatool_as(&token, Some(&cookies));
        e.s.save(ME).unwrap();
        assert!(e.store.items.lock().unwrap().len() > 2, "кусками");
        assert!(
            e.store
                .items
                .lock()
                .unwrap()
                .values()
                .all(|v| v.len() <= 2560)
        );
        e.ipatool_as(b"x", Some(b"y"));
        assert_eq!(e.s.restore(ME), Ok(true));
        assert_eq!(
            e.auth.state(),
            Raw {
                account: Some(token),
                cookies: Some(cookies)
            }
        );
        e.ipatool_as(b"small", None);
        e.s.save(ME).unwrap();
        assert_eq!(e.store.items.lock().unwrap().len(), 2);
        e.s.forget(ME).unwrap();
        let items = e.store.items.lock().unwrap();
        assert_eq!(items.len(), 1, "остался только несекретный tombstone");
        let header = std::str::from_utf8(items.get(ME).unwrap()).unwrap();
        assert!(header.starts_with("v3:"));
        let header: serde_json::Value =
            serde_json::from_str(header.strip_prefix("v3:").unwrap()).unwrap();
        assert!(
            header["active"].is_null() && header["pending_delete"].as_array().unwrap().is_empty()
        );
    }

    #[test]
    fn failed_save_keeps_previous_snapshot() {
        for allowed in 0..4 {
            let e = env(Some(2560), CHUNK_WINDOWS);
            e.ipatool_as(b"old-token", Some(b"old-cookie"));
            e.s.save(ME).unwrap();
            let before: usize = e.store.items.lock().unwrap().len();
            // новый снимок в 3+ куска; запись обрывается на `allowed`-м
            e.ipatool_as(&vec![b't'; 3000], Some(&vec![b'c'; 3000]));
            *e.store.sets_left.lock().unwrap() = Some(allowed);
            assert!(e.s.save(ME).is_err(), "allowed={allowed}");
            *e.store.sets_left.lock().unwrap() = None;
            e.ipatool_as(b"x", None);
            assert_eq!(e.s.restore(ME), Ok(true), "allowed={allowed}");
            assert_eq!(
                e.auth.state(),
                raw(b"old-token", Some(b"old-cookie")),
                "allowed={allowed}"
            );
            assert_eq!(e.s.known(), vec![(ME.to_string(), true)], "список не врёт");
            assert_eq!(
                e.store.items.lock().unwrap().len(),
                before,
                "недописанные куски убраны"
            );
        }
    }

    #[test]
    fn broken_snapshot_is_error_not_panic() {
        let e = env(None, CHUNK_MAC);
        e.s.set_saved(ME, true).unwrap();
        e.store.set(ME, b"v1:2").unwrap();
        e.store.set(&format!("{ME}#1"), b"{").unwrap();
        assert!(e.s.restore(ME).is_err(), "кусок пропал");
        e.store.set(&format!("{ME}#2"), b"garbage").unwrap();
        assert!(e.s.restore(ME).is_err());
        e.store.set(ME, b"nonsense").unwrap();
        assert!(e.s.restore(ME).is_err());
    }

    #[test]
    fn forget_removes_only_that_account_and_marks_it() {
        let e = env(None, CHUNK_MAC);
        e.ipatool_as(b"token-me", Some(b"c1"));
        e.s.save(ME).unwrap();
        e.ipatool_as(b"token-other", Some(b"c2"));
        e.s.save(OTHER).unwrap();
        e.s.forget("Me@Example.com").unwrap();
        assert_eq!(e.s.restore(ME), Ok(false));
        assert_eq!(e.s.known(), vec![(OTHER.to_string(), true)]);
        assert_eq!(e.s.restore(OTHER), Ok(true));
        // «забыли» до явного входа
        assert!(e.s.is_forgotten(ME) && !e.s.is_forgotten(OTHER));
        let again = Sessions::new(e.index.clone(), e.store.clone(), e.auth.clone(), CHUNK_MAC);
        assert!(
            again.is_forgotten("ME@example.com"),
            "переживает перезапуск"
        );
        e.s.remember(ME).unwrap();
        assert!(!e.s.is_forgotten(ME));
    }

    #[test]
    fn index_holds_addresses_only() {
        let e = env(None, CHUNK_MAC);
        e.ipatool_as(b"SECRET-TOKEN", Some(b"SECRET-COOKIE"));
        e.s.save(ME).unwrap();
        e.s.remember(OTHER).unwrap();
        e.s.remember("OTHER@example.com").unwrap();
        let text = std::fs::read_to_string(&e.index).unwrap();
        assert!(
            !text.contains("SECRET") && !text.contains(&STANDARD.encode("SECRET-TOKEN")),
            "{text}"
        );
        assert_eq!(
            e.s.known(),
            vec![(ME.to_string(), true), (OTHER.to_string(), false)]
        );
        std::fs::write(&e.index, b"{oops").unwrap();
        assert!(e.s.known().is_empty());
        // старый файл без `forgotten` читается
        std::fs::write(
            &e.index,
            br#"{"accounts":[{"email":"me@example.com","saved":true}]}"#,
        )
        .unwrap();
        assert_eq!(e.s.known(), vec![(ME.to_string(), true)]);
    }

    #[test]
    fn index_write_errors_are_returned_and_uncommitted_snapshots_fail_closed() {
        let e = env(None, CHUNK_MAC);
        std::fs::create_dir_all(e.index.parent().unwrap()).unwrap();
        std::fs::create_dir(&e.index).unwrap();
        assert!(
            e.s.remember(ME).is_err(),
            "remember cannot report success without a durable index"
        );
        e.ipatool_as(b"opaque-account", Some(b"opaque-cookie"));
        assert!(
            e.s.save(ME).is_err(),
            "save propagates the index commit failure"
        );
        assert_eq!(
            e.s.snapshot_of(ME),
            Ok(None),
            "a snapshot without saved=true is not restorable"
        );
        assert!(e.s.mark_unsaved(ME).is_err());

        let e = env(None, CHUNK_MAC);
        e.ipatool_as(b"opaque-account", None);
        e.s.save(ME).unwrap();
        std::fs::remove_file(&e.index).unwrap();
        std::fs::create_dir(&e.index).unwrap();
        assert!(
            e.s.forget(ME).is_err(),
            "forget cannot hide an index failure"
        );
    }

    #[test]
    fn account_list_merges_logins_folders_and_current() {
        let known = vec![
            (ME.to_string(), true),
            ("Old@Example.com".to_string(), false),
        ];
        let counts = vec![
            (crate::library::account_dir_name(ME).unwrap(), 15),
            (
                crate::library::account_dir_name("old@example.com").unwrap(),
                2,
            ),
            ("folder@example.com".to_string(), 3),
        ];
        let l = account_list(&known, &counts, Some("now@example.com"));
        let row = |e: &str| l.iter().find(|a| a.email == e).unwrap().clone();
        assert_eq!(l.len(), 4);
        assert_eq!(
            row(ME),
            AccountEntry {
                email: ME.into(),
                copies: 15,
                saved: true,
                current: false
            }
        );
        assert_eq!(
            row("Old@Example.com"),
            AccountEntry {
                email: "Old@Example.com".into(),
                copies: 2,
                saved: false,
                current: false
            }
        );
        assert_eq!(
            row("folder@example.com"),
            AccountEntry {
                email: "folder@example.com".into(),
                copies: 3,
                saved: false,
                current: false
            }
        );
        assert_eq!(
            row("now@example.com"),
            AccountEntry {
                email: "now@example.com".into(),
                copies: 0,
                saved: true,
                current: true
            }
        );
        let l = account_list(&known, &counts, Some("OLD@example.com"));
        assert!(
            l.iter()
                .any(|a| a.email == "Old@Example.com" && a.current && a.saved)
        );
        assert_eq!(l.len(), 3);
        assert!(account_list(&[], &[], None).is_empty());
    }

    fn info(email: &str) -> RunResult {
        RunResult {
            stdout: format!(
                "{{\"level\":\"info\",\"name\":\"Test User\",\"email\":\"{email}\",\"success\":true}}\n"
            ),
            exit_code: 0,
            stderr: String::new(),
        }
    }
    /// Ответ `list-purchases -l 1`: вход живой.
    fn token_ok() -> RunResult {
        RunResult {
            stdout: "{\"level\":\"info\",\"count\":0,\"totalCount\":0,\"page\":1,\"apps\":[]}\n"
                .into(),
            exit_code: 0,
            stderr: String::new(),
        }
    }
    fn logged_out() -> RunResult {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/ipatool/");
        RunResult {
            stdout: std::fs::read_to_string(format!("{dir}purchases-logged-out.jsonl")).unwrap(),
            exit_code: 1,
            stderr: String::new(),
        }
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

    fn session(r: &Arc<FakeRunner>) -> Session {
        Session::new(r.clone(), vec![]).with_delays(vec![std::time::Duration::ZERO; 3])
    }

    #[tokio::test]
    async fn switch_restores_checks_email_and_token() {
        let e = env(None, CHUNK_MAC);
        e.me_now_other_saved();
        let r = Arc::new(FakeRunner::new(vec![info("Other@Example.com"), token_ok()]));
        let out = switch_to(&session(&r), &e.s, Some(ME), OTHER).await;
        assert!(out.restored && out.error.is_none());
        assert_eq!(out.account.unwrap().email, "Other@Example.com");
        assert_eq!(e.auth.state(), raw(b"token-other", Some(b"c-other")));
        assert_eq!(r.calls()[1][0], "list-purchases", "токен проверен у Apple");
        // снимок ME успел сохраниться: можно вернуться
        let r = Arc::new(FakeRunner::new(vec![info(ME), token_ok()]));
        assert!(
            switch_to(&session(&r), &e.s, Some(OTHER), ME)
                .await
                .restored
        );
        assert_eq!(e.auth.state(), raw(b"token-me", Some(b"c-me")));
    }

    #[tokio::test]
    async fn restored_account_requires_action_but_survives_connection_failure() {
        for (detail, keep) in [
            (
                "Apple requires action before sign-in can continue: Terms and Conditions",
                false,
            ),
            (
                "failed to get bag: lookup init.itunes.apple.com: no such host",
                true,
            ),
            (
                "sign-in request failed: apple returned no usable authentication response (HTTP 204)",
                true,
            ),
        ] {
            let e = env(None, CHUNK_MAC);
            e.ipatool_as(b"token-me", Some(b"c-me"));
            e.s.save(ME).unwrap();
            let failure = RunResult {
                stdout: serde_json::json!({"success": false, "error": detail}).to_string(),
                exit_code: 1,
                stderr: String::new(),
            };
            let r = Arc::new(FakeRunner::new(vec![info(ME), failure]));
            let result = settled_login(&session(&r), &e.s).await;
            assert_eq!(result.is_some(), keep, "{detail}");
            assert_eq!(
                e.s.known(),
                vec![(ME.to_string(), keep)],
                "snapshot availability: {detail}"
            );
        }
    }

    #[tokio::test]
    async fn switch_without_snapshot_needs_login() {
        let e = env(None, CHUNK_MAC);
        e.ipatool_as(b"token-me", Some(b"cookie-me"));
        let r = Arc::new(FakeRunner::new(vec![]));
        let out = switch_to(&session(&r), &e.s, None, OTHER).await;
        assert!(!out.restored && out.kept && out.error.is_none());
        assert!(r.calls().is_empty(), "ipatool не звали");
        assert_eq!(e.auth.state(), raw(b"token-me", Some(b"cookie-me")));
    }

    #[tokio::test]
    async fn read_only_switch_preserves_dead_login_marker() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("login-dead");
        std::fs::write(&marker, b"").unwrap();
        let r = Arc::new(FakeRunner::new(vec![]));
        let s = session(&r).with_dead_marker(marker.clone());
        let e = env(None, CHUNK_MAC);
        let out = switch_to(&s, &e.s, None, OTHER).await;
        assert!(!out.restored && out.kept);
        assert!(
            s.login_dead(),
            "read-only snapshot lookup must not revive a dead login"
        );
        assert!(marker.exists());
        assert!(r.calls().is_empty());
    }

    #[tokio::test]
    async fn non_current_forget_preserves_current_dead_login_marker() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("login-dead");
        std::fs::write(&marker, b"").unwrap();
        let r = Arc::new(FakeRunner::new(vec![]));
        let s = session(&r).with_dead_marker(marker.clone());
        let e = env(None, CHUNK_MAC);
        e.me_now_other_saved();
        let sessions = e.s.clone();
        s.exclusive(move || sessions.forget(OTHER))
            .await
            .unwrap()
            .unwrap();

        assert!(!e.has_blob(OTHER));
        assert!(s.login_dead());
        assert!(marker.exists());
        assert!(r.calls().is_empty());
    }

    #[tokio::test]
    async fn failed_apply_and_rollback_preserve_dead_login_marker_file() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("login-dead");
        std::fs::write(&marker, b"").unwrap();
        let e = env(None, CHUNK_MAC);
        e.me_now_other_saved();
        e.auth.fail_account.store(1, Ordering::SeqCst);
        let r = Arc::new(FakeRunner::new(vec![]));
        let s = session(&r).with_dead_marker(marker.clone());

        let out = switch_to(&s, &e.s, Some(ME), OTHER).await;

        assert!(!out.restored && out.kept);
        assert_eq!(e.auth.state(), raw(b"token-me", Some(b"c-me")));
        assert!(s.login_dead());
        assert!(marker.exists(), "failed apply and rollback revived dead ME");
    }

    #[tokio::test]
    async fn stale_candidate_rollback_preserves_dead_login_marker_file() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("login-dead");
        std::fs::write(&marker, b"").unwrap();
        let e = env(None, CHUNK_MAC);
        e.me_now_other_saved();
        let r = Arc::new(FakeRunner::new(vec![info(OTHER), logged_out()]));
        let s = session(&r).with_dead_marker(marker.clone());

        let out = switch_to(&s, &e.s, Some(ME), OTHER).await;

        assert!(!out.restored && out.kept);
        assert_eq!(e.auth.state(), raw(b"token-me", Some(b"c-me")));
        assert!(s.login_dead());
        assert!(marker.exists(), "rollback to dead ME cleared its marker");
    }

    #[tokio::test]
    async fn successful_live_replacement_clears_dead_login_marker_file() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("login-dead");
        std::fs::write(&marker, b"").unwrap();
        let e = env(None, CHUNK_MAC);
        e.me_now_other_saved();
        let r = Arc::new(FakeRunner::new(vec![info(OTHER), token_ok()]));
        let s = session(&r).with_dead_marker(marker.clone());

        let out = switch_to(&s, &e.s, Some(ME), OTHER).await;

        assert!(out.restored && out.error.is_none());
        assert_eq!(out.account.unwrap().email, OTHER);
        assert!(!s.login_dead());
        assert!(!marker.exists());
    }

    #[tokio::test]
    async fn no_op_same_account_restore_preserves_dead_login_marker_file() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("login-dead");
        std::fs::write(&marker, b"").unwrap();
        let e = env(None, CHUNK_MAC);
        e.ipatool_as(b"token-me", Some(b"c-me"));
        let r = Arc::new(FakeRunner::new(vec![info(ME)]));
        let s = session(&r).with_dead_marker(marker.clone());

        let out = switch_to(&s, &e.s, Some(ME), ME).await;

        assert!(out.restored);
        assert!(s.login_dead());
        assert!(marker.exists(), "no-op restore is not a record replacement");
    }

    #[tokio::test]
    async fn late_replacement_clears_dead_marker_only_after_settled_live_check() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("login-dead");
        std::fs::write(&marker, b"").unwrap();
        let e = env(None, CHUNK_MAC);
        e.me_now_other_saved();
        *e.auth.write_hang.lock().unwrap() = Some(std::time::Duration::from_millis(200));
        let r = Arc::new(FakeRunner::new(vec![info(OTHER), token_ok()]));
        let s = session(&r)
            .with_dead_marker(marker.clone())
            .with_limits(fast_limits());

        let out = switch_to(&s, &e.s, Some(ME), OTHER).await;
        assert!(out.unsettled);
        assert_eq!(out.error, Some(AppError::KeychainWaiting));
        assert!(marker.exists(), "timeout return must not clear the marker");
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert!(
            marker.exists(),
            "late apply alone is not a confirmed live replacement"
        );

        let settled = settled_login(&s, &e.s).await;
        assert_eq!(settled.unwrap().email, OTHER);
        assert!(!s.login_dead());
        assert!(!marker.exists());
    }

    #[tokio::test]
    async fn snapshot_store_only_preserves_dead_login_marker_file() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("login-dead");
        std::fs::write(&marker, b"").unwrap();
        let e = env(None, CHUNK_MAC);
        e.ipatool_as(b"token-me", Some(b"c-me"));
        let r = Arc::new(FakeRunner::new(vec![]));
        let s = session(&r).with_dead_marker(marker.clone());

        save_current_hinted(&s, &e.s, ME, &|| {}).await.unwrap();

        assert!(e.has_blob(ME));
        assert!(s.login_dead());
        assert!(marker.exists());
    }

    #[tokio::test]
    async fn save_failure_aborts_before_touching_ipatool() {
        let e = env(None, CHUNK_MAC);
        e.me_now_other_saved();
        e.store.fail_sets.store(true, Ordering::SeqCst);
        let r = Arc::new(FakeRunner::new(vec![]));
        let out = switch_to(&session(&r), &e.s, Some(ME), OTHER).await;
        assert_eq!(
            (out.restored, out.kept, out.error),
            (false, true, Some(AppError::SaveSessionFailed))
        );
        assert_eq!(e.auth.state(), raw(b"token-me", Some(b"c-me")));
        assert!(e.has_blob(OTHER), "снимок OTHER на месте");
        assert!(r.calls().is_empty());
    }

    #[tokio::test]
    async fn account_write_failure_rolls_back() {
        let e = env(None, CHUNK_MAC);
        e.me_now_other_saved();
        e.auth.fail_account.store(1, Ordering::SeqCst);
        let r = Arc::new(FakeRunner::new(vec![]));
        let out = switch_to(&session(&r), &e.s, Some(ME), OTHER).await;
        assert!(!out.restored && out.kept);
        assert_eq!(e.auth.state(), raw(b"token-me", Some(b"c-me")));
    }

    #[tokio::test]
    async fn cookies_write_failure_rolls_back() {
        let e = env(None, CHUNK_MAC);
        e.me_now_other_saved();
        e.auth.fail_cookies.store(1, Ordering::SeqCst);
        let r = Arc::new(FakeRunner::new(vec![]));
        let out = switch_to(&session(&r), &e.s, Some(ME), OTHER).await;
        assert!(!out.restored && out.kept);
        assert_eq!(
            e.auth.state(),
            raw(b"token-me", Some(b"c-me")),
            "запись account уже была — откатили"
        );
    }

    #[tokio::test]
    async fn failed_rollback_leaves_ipatool_clean() {
        let e = env(None, CHUNK_MAC);
        e.me_now_other_saved();
        e.auth.fail_account.store(2, Ordering::SeqCst);
        let r = Arc::new(FakeRunner::new(vec![]));
        let out = switch_to(&session(&r), &e.s, Some(ME), OTHER).await;
        assert!(!out.restored && !out.kept);
        assert_eq!(
            e.auth.state(),
            Raw {
                account: None,
                cookies: None
            }
        );
    }

    #[tokio::test]
    async fn email_mismatch_rolls_back_and_drops_snapshot() {
        let e = env(None, CHUNK_MAC);
        e.me_now_other_saved();
        let r = Arc::new(FakeRunner::new(vec![info("someone@example.com")]));
        let out = switch_to(&session(&r), &e.s, Some(ME), OTHER).await;
        assert!(!out.restored && out.kept);
        assert_eq!(e.auth.state(), raw(b"token-me", Some(b"c-me")));
        assert!(!e.has_blob(OTHER), "чужой снимок убран");
        assert!(
            e.s.known().contains(&(OTHER.to_string(), false)),
            "адрес остался «нужен вход»"
        );
    }

    #[tokio::test]
    async fn stale_token_online_rolls_back() {
        let e = env(None, CHUNK_MAC);
        e.me_now_other_saved();
        let r = Arc::new(FakeRunner::new(vec![info(OTHER), logged_out()]));
        let out = switch_to(&session(&r), &e.s, Some(ME), OTHER).await;
        assert!(!out.restored && out.kept);
        assert_eq!(e.auth.state(), raw(b"token-me", Some(b"c-me")));
        assert!(e.s.known().contains(&(OTHER.to_string(), false)));
        // и «войдите» уже на auth info — тоже откат
        let e = env(None, CHUNK_MAC);
        e.me_now_other_saved();
        let r = Arc::new(FakeRunner::new(vec![logged_out()]));
        assert!(
            !switch_to(&session(&r), &e.s, Some(ME), OTHER)
                .await
                .restored
        );
        assert_eq!(e.auth.state(), raw(b"token-me", Some(b"c-me")));
    }

    #[tokio::test]
    async fn network_error_on_token_check_keeps_restore() {
        let e = env(None, CHUNK_MAC);
        e.me_now_other_saved();
        let r = Arc::new(FakeRunner::new(vec![
            info(OTHER),
            busy(),
            busy(),
            busy(),
            busy(),
        ]));
        let out = switch_to(&session(&r), &e.s, Some(ME), OTHER).await;
        assert!(out.restored);
        assert_eq!(e.auth.state(), raw(b"token-other", Some(b"c-other")));
    }

    fn fast_limits() -> crate::ipatool::session::Limits {
        let ms = std::time::Duration::from_millis;
        crate::ipatool::session::Limits {
            keychain_run: ms(100),
            keychain_hint: ms(30),
            keychain_wait: ms(100),
            login_wait: ms(100),
            ..crate::ipatool::session::LIMITS
        }
    }

    #[tokio::test]
    async fn prepare_login_saves_or_skips_honestly() {
        let r = Arc::new(FakeRunner::new(vec![]));
        let e = env(None, CHUNK_MAC);
        e.ipatool_as(b"token-me", None);
        assert_eq!(
            prepare_login(&session(&r), &e.s, Some(ME), OTHER, false, &|| {}).await,
            Ok(())
        );
        assert!(e.has_blob(ME));
        // сохранить не вышло: в другой Apple ID — отказ, в тот же — можно
        let e = env(None, CHUNK_MAC);
        e.ipatool_as(b"token-me", None);
        e.store.fail_sets.store(true, Ordering::SeqCst);
        assert_eq!(
            prepare_login(&session(&r), &e.s, Some(ME), OTHER, false, &|| {}).await,
            Err(AppError::SaveSessionFailed)
        );
        assert_eq!(
            prepare_login(
                &session(&r),
                &e.s,
                Some(ME),
                "ME@example.com",
                false,
                &|| {}
            )
            .await,
            Ok(())
        );
        // «Войти без сохранения»: ничего не пишем, прежний — «нужен вход»
        e.s.remember(ME).unwrap();
        assert_eq!(
            prepare_login(&session(&r), &e.s, Some(ME), OTHER, true, &|| {}).await,
            Ok(())
        );
        assert_eq!(e.s.known(), vec![(ME.to_string(), false)]);
        // у ipatool нет входа: сохранять нечего, не тупик
        let e = env(None, CHUNK_MAC);
        assert_eq!(
            prepare_login(&session(&r), &e.s, Some(ME), OTHER, false, &|| {}).await,
            Ok(())
        );
        assert!(r.calls().is_empty());
    }

    #[tokio::test]
    async fn prepare_login_skips_dead_login_without_snapshot() {
        // вход мёртв (например, после смены движка): снимок мёртвой записи не нужен —
        // при возврате на адрес он лишь породил бы лишний стук в Apple сохранённым паролем
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("login-dead");
        std::fs::write(&marker, b"").unwrap();
        let r = Arc::new(FakeRunner::new(vec![]));
        let s = session(&r).with_dead_marker(marker);
        assert!(
            s.login_dead(),
            "отметка на диске = вход мёртв с самого старта"
        );
        let e = env(None, CHUNK_MAC);
        e.ipatool_as(b"dead-2.7-token", None);
        e.s.remember(ME).unwrap();
        assert_eq!(
            prepare_login(&s, &e.s, Some(ME), OTHER, false, &|| {}).await,
            Ok(())
        );
        assert!(!e.has_blob(ME), "мёртвый вход не снимается");
        assert_eq!(
            e.s.known(),
            vec![(ME.to_string(), false)],
            "адрес честно «нужен вход»"
        );
        assert!(r.calls().is_empty(), "к Apple не ходили");
    }

    #[tokio::test]
    async fn hidden_keychain_dialog_is_reported_and_skippable() {
        let r = Arc::new(FakeRunner::new(vec![info(OTHER)]));
        let s = session(&r).with_limits(fast_limits());
        let e = env(None, CHUNK_MAC);
        e.ipatool_as(b"token-me", None);
        *e.auth.read_hang.lock().unwrap() = Some(std::time::Duration::from_millis(400));
        let t = std::time::Instant::now();
        assert_eq!(
            prepare_login(&s, &e.s, Some(ME), OTHER, false, &|| {}).await,
            Err(AppError::KeychainWaiting)
        );
        assert!(
            t.elapsed() < std::time::Duration::from_millis(350),
            "не ждём окно бесконечно"
        );
        // Отмена кооперативная: ipatool ждёт фактического конца blocking-чтения,
        // а поздний ответ связки ключей уже ничего не публикует.
        assert!(s.info().await.unwrap().is_some());
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        assert!(!e.has_blob(ME), "отменённый снимок не записан");
        assert_eq!(
            prepare_login(&s, &e.s, Some(ME), OTHER, true, &|| {}).await,
            Ok(())
        );
    }

    /// Окно macOS ответили не сразу: подсказка приходит, пока ждём, а снимок всё равно сохраняется.
    #[tokio::test]
    async fn slow_keychain_gets_a_hint_not_a_failure() {
        let r = Arc::new(FakeRunner::new(vec![]));
        let s = session(&r).with_limits(crate::ipatool::session::Limits {
            keychain_run: std::time::Duration::from_secs(5),
            ..fast_limits()
        });
        let e = env(None, CHUNK_MAC);
        e.ipatool_as(b"token-me", None);
        *e.auth.read_hang.lock().unwrap() = Some(std::time::Duration::from_millis(200));
        let hinted = std::sync::atomic::AtomicU32::new(0);
        let hint = || {
            hinted.fetch_add(1, Ordering::SeqCst);
        };
        assert_eq!(
            prepare_login(&s, &e.s, Some(ME), OTHER, false, &hint).await,
            Ok(())
        );
        assert_eq!(hinted.load(Ordering::SeqCst), 1, "одна подсказка");
        assert!(e.has_blob(ME));
    }

    #[tokio::test]
    async fn switch_without_saving_marks_previous_and_goes_on() {
        let e = env(None, CHUNK_MAC);
        e.me_now_other_saved();
        e.store.fail_sets.store(true, Ordering::SeqCst);
        e.s.remember(ME).unwrap();
        let r = Arc::new(FakeRunner::new(vec![info(OTHER), token_ok()]));
        let out = switch_to_with(&session(&r), &e.s, Some(ME), OTHER, true, &|| {}).await;
        assert!(out.restored && out.error.is_none());
        assert!(e.s.known().contains(&(ME.to_string(), false)));
    }

    /// «Перейти без сохранения» предлагается, только когда не сохранился нынешний вход.
    #[tokio::test]
    async fn save_failure_is_marked_skippable_others_are_not() {
        let e = env(None, CHUNK_MAC);
        e.me_now_other_saved();
        e.store.fail_sets.store(true, Ordering::SeqCst);
        let r = Arc::new(FakeRunner::new(vec![]));
        let out = switch_to(&session(&r), &e.s, Some(ME), OTHER).await;
        assert!(out.save_failed && !out.unsettled);
        // снимок читается дольше срока — это не сохранение, «без сохранения» не поможет
        let e = env(None, CHUNK_MAC);
        e.me_now_other_saved();
        let r = Arc::new(FakeRunner::new(vec![]));
        let s = session(&r).with_limits(fast_limits());
        let slow_store = e.s.clone();
        *e.auth.write_hang.lock().unwrap() = Some(std::time::Duration::from_millis(300));
        let hinted = std::sync::atomic::AtomicU32::new(0);
        let hint = || {
            hinted.fetch_add(1, Ordering::SeqCst);
        };
        let out = switch_to_with(&s, &slow_store, Some(ME), OTHER, false, &hint).await;
        assert_eq!(out.error, Some(AppError::KeychainWaiting));
        assert!(!out.save_failed, "сохранить вышло, повисла запись снимка");
        assert!(out.unsettled, "вход ipatool ещё может смениться");
        assert!(
            hinted.load(Ordering::SeqCst) >= 1,
            "подсказка про окно macOS"
        );
        // запись доделалась в фоне: ipatool уже во входе OTHER, а следующий запуск ждал её
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        assert_eq!(e.auth.state().account, Some(b"token-other".to_vec()));
    }

    /// Вход, дописанный в фоне после окна macOS, берётся только живым.
    #[tokio::test]
    async fn late_login_is_taken_only_if_alive() {
        let e = env(None, CHUNK_MAC);
        e.s.remember(OTHER).unwrap();
        let r = Arc::new(FakeRunner::new(vec![info(OTHER), token_ok()]));
        assert_eq!(
            settled_login(&session(&r), &e.s).await.map(|a| a.email),
            Some(OTHER.to_string())
        );
        let r = Arc::new(FakeRunner::new(vec![info(OTHER), logged_out()]));
        assert_eq!(
            settled_login(&session(&r), &e.s).await,
            None,
            "запись есть, вход мёртв"
        );
        assert!(
            e.s.known().contains(&(OTHER.to_string(), false)),
            "«нужен вход»"
        );
        let r = Arc::new(FakeRunner::new(vec![
            info(OTHER),
            busy(),
            busy(),
            busy(),
            busy(),
        ]));
        assert!(
            settled_login(&session(&r), &e.s).await.is_some(),
            "сеть — вход оставляем, как в switch_to"
        );
        let r = Arc::new(FakeRunner::new(vec![logged_out()]));
        assert_eq!(settled_login(&session(&r), &e.s).await, None);
    }

    #[tokio::test]
    async fn switch_to_current_account_is_instant() {
        let e = env(None, CHUNK_MAC);
        e.ipatool_as(b"token-me", None);
        let r = Arc::new(FakeRunner::new(vec![info(ME)]));
        let out = switch_to(&session(&r), &e.s, Some("ME@example.com"), ME).await;
        assert!(out.restored);
        assert!(
            e.store.items.lock().unwrap().is_empty(),
            "снимков не трогали"
        );
        assert_eq!(r.calls().len(), 1);
    }
}
