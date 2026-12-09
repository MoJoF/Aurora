//! Хранение состояния guardian и кэша повторов (`EMERGENCY_STOP_PROTOCOL.md` §4.3, §6).
//!
//! Запись атомарна: временный файл → `fsync` → переименование → `fsync` каталога. Поэтому после сбоя
//! на диске остаётся либо старое, либо новое состояние, но не смесь.

use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use aurora_owner_auth::{KeyId, ReplayCache};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

const STATE_FILE: &str = "state.json";
const REPLAY_FILE: &str = "replay.json";

/// Состояние аварийной блокировки.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Lock {
    /// Блокировки нет: `aurora` может работать.
    Running,
    /// Аварийная остановка активна: `aurora` не запускается.
    Locked,
}

/// Запись состояния: что действует и какой командой установлено.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StateRecord {
    pub state: Lock,
    pub since_unix: u64,
    pub command_id: Option<Uuid>,
    pub key_id: Option<KeyId>,
    pub level: Option<u8>,
    pub reason: Option<String>,
}

impl StateRecord {
    /// Состояние первого запуска.
    #[must_use]
    pub fn initial(now: u64) -> Self {
        Self {
            state: Lock::Running,
            since_unix: now,
            command_id: None,
            key_id: None,
            level: None,
            reason: None,
        }
    }
}

/// Как было получено состояние при запуске.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadOutcome {
    /// Файла не было — первый запуск.
    Fresh,
    /// Файл прочитан.
    Loaded,
    /// Файл повреждён или не читается: принято `Locked` (безопасный отказ, протокол §6).
    Corrupt(String),
}

/// Каталог состояния guardian.
#[derive(Debug, Clone)]
pub struct Store {
    dir: PathBuf,
}

impl Store {
    /// Открывает каталог, создавая его с правами только для владельца.
    ///
    /// # Errors
    /// Ошибка ввода-вывода.
    pub fn open(dir: &Path) -> io::Result<Self> {
        create_private_dir(dir)?;
        Ok(Self {
            dir: dir.to_path_buf(),
        })
    }

    /// Каталог.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Загружает состояние. Повреждённое состояние даёт `Locked`.
    #[must_use]
    pub fn load_state(&self, now: u64) -> (StateRecord, LoadOutcome) {
        let path = self.dir.join(STATE_FILE);
        match fs::read(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                (StateRecord::initial(now), LoadOutcome::Fresh)
            }
            Err(e) => (corrupt_lock(now), LoadOutcome::Corrupt(e.to_string())),
            Ok(bytes) => match serde_json::from_slice::<StateRecord>(&bytes) {
                Ok(record) => (record, LoadOutcome::Loaded),
                Err(e) => (corrupt_lock(now), LoadOutcome::Corrupt(e.to_string())),
            },
        }
    }

    /// Сохраняет состояние атомарно.
    ///
    /// # Errors
    /// Ошибка ввода-вывода.
    pub fn save_state(&self, record: &StateRecord) -> io::Result<()> {
        write_atomic(&self.dir, STATE_FILE, &to_json(record)?)
    }

    /// Загружает кэш повторов. `Err` — файл повреждён: вызывающий должен отклонять команды,
    /// выданные до запуска (повтор нельзя исключить).
    ///
    /// # Errors
    /// Текст ошибки чтения или разбора.
    pub fn load_replay(&self) -> Result<ReplayCache, String> {
        match fs::read(self.dir.join(REPLAY_FILE)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(ReplayCache::new()),
            Err(e) => Err(e.to_string()),
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| e.to_string()),
        }
    }

    /// Сохраняет кэш повторов атомарно.
    ///
    /// # Errors
    /// Ошибка ввода-вывода.
    pub fn save_replay(&self, cache: &ReplayCache) -> io::Result<()> {
        write_atomic(&self.dir, REPLAY_FILE, &to_json(cache)?)
    }
}

fn corrupt_lock(now: u64) -> StateRecord {
    StateRecord {
        state: Lock::Locked,
        reason: Some("файл состояния повреждён или не читается".into()),
        ..StateRecord::initial(now)
    }
}

fn to_json<T: Serialize>(value: &T) -> io::Result<Vec<u8>> {
    serde_json::to_vec(value).map_err(io::Error::other)
}

/// Создаёт каталог с правами `0700` (Unix).
pub(crate) fn create_private_dir(dir: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    builder.create(dir)
}

/// Открывает файл для записи с правами `0600` (Unix).
pub(crate) fn private_file_options() -> OpenOptions {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        let mut options = OpenOptions::new();
        options.mode(0o600);
        options
    }
    #[cfg(not(unix))]
    {
        OpenOptions::new()
    }
}

/// Атомарная запись файла в каталоге.
fn write_atomic(dir: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    let tmp = dir.join(format!("{name}.tmp"));
    {
        let mut file = private_file_options()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    fs::rename(&tmp, dir.join(name))?;
    sync_dir(dir)
}

/// `fsync` каталога: фиксирует переименование. На Windows каталоги так не синхронизируются.
pub(crate) fn sync_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        fs::File::open(dir)?.sync_all()
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_state_is_fresh_running() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let (record, outcome) = store.load_state(5);
        assert_eq!(outcome, LoadOutcome::Fresh);
        assert_eq!(record.state, Lock::Running);
    }

    #[test]
    fn state_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let record = StateRecord {
            state: Lock::Locked,
            since_unix: 10,
            command_id: Some(Uuid::now_v7()),
            key_id: Some(KeyId::new("owner").unwrap()),
            level: Some(3),
            reason: Some("проверка".into()),
        };
        store.save_state(&record).unwrap();
        let reopened = Store::open(dir.path()).unwrap();
        assert_eq!(reopened.load_state(20), (record, LoadOutcome::Loaded));
        assert!(!dir.path().join("state.json.tmp").exists());
    }

    #[test]
    fn corrupt_state_fails_secure() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        fs::write(dir.path().join(STATE_FILE), b"{not json").unwrap();
        let (record, outcome) = store.load_state(7);
        assert!(matches!(outcome, LoadOutcome::Corrupt(_)));
        assert_eq!(record.state, Lock::Locked);
    }

    #[test]
    fn replay_cache_persists_and_reports_corruption() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        assert!(store.load_replay().unwrap().is_empty());
        let mut cache = ReplayCache::new();
        cache.record(Uuid::now_v7(), 100, 1).unwrap();
        store.save_replay(&cache).unwrap();
        assert_eq!(store.load_replay().unwrap(), cache);
        fs::write(dir.path().join(REPLAY_FILE), b"garbage").unwrap();
        assert!(store.load_replay().is_err());
    }

    #[cfg(unix)]
    #[test]
    fn directory_and_files_are_private() {
        use std::os::unix::fs::PermissionsExt as _;
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("state");
        let store = Store::open(&dir).unwrap();
        store.save_state(&StateRecord::initial(1)).unwrap();
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(&dir.join(STATE_FILE)), 0o600);
    }
}
