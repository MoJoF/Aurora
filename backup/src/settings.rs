//! Параметры из переменных окружения (`STORAGE_V1.md` §6).
//!
//! Пароли не входят в параметры: каждая команда загружает только нужный ей секрет
//! (`<ИМЯ>_FILE` или `<ИМЯ>`, `aurora-secret`).

use std::path::PathBuf;
use std::time::Duration;

/// Адрес сервера базы.
pub const ENV_HOST: &str = "AURORA_DB_HOST";
/// Порт сервера базы (по умолчанию 5432).
pub const ENV_PORT: &str = "AURORA_DB_PORT";
/// Имя рабочей базы.
pub const ENV_NAME: &str = "AURORA_DB_NAME";
/// Пользователь-администратор (миграции, восстановление, назначение паролей).
pub const ENV_ADMIN_USER: &str = "AURORA_DB_ADMIN_USER";
/// Секрет: пароль администратора.
pub const SECRET_ADMIN: &str = "AURORA_DB_ADMIN_PASSWORD";
/// Секрет: пароль роли `aurora_backup`.
pub const SECRET_BACKUP: &str = "AURORA_BACKUP_DB_PASSWORD";
/// Секрет: пароль роли `aurora_app` (только для `provision-roles`).
pub const SECRET_APP: &str = "AURORA_DB_APP_PASSWORD";
/// Секрет: пароль роли `aurora_web` (только для `provision-roles`; не задан — роли вход не разрешается).
pub const SECRET_WEB: &str = "AURORA_WEB_DB_PASSWORD";
/// Каталог копий и каталога.
pub const ENV_DIR: &str = "AURORA_BACKUP_DIR";
/// Интервал плановых копий, секунды.
pub const ENV_INTERVAL: &str = "AURORA_BACKUP_INTERVAL_SECS";
/// Сколько последних плановых копий хранить.
pub const ENV_KEEP: &str = "AURORA_BACKUP_KEEP_SCHEDULED";
/// Каталог программ PostgreSQL (`pg_dump`, `pg_restore`, `initdb`, `pg_ctl`, `createdb`); по умолчанию — `PATH`.
pub const ENV_PG_BIN: &str = "AURORA_PG_BIN";

/// Наибольшая длина имени базы: к нему добавляется `_before_restore_<10 цифр>` (26 символов),
/// а имя базы в PostgreSQL — не длиннее 63 байт.
pub const MAX_DATABASE_NAME: usize = 36;

/// Значения по умолчанию (`STORAGE_V1.md` §6.4: предварительные).
pub const DEFAULT_DIR: &str = "/var/lib/aurora-backup";
pub const DEFAULT_INTERVAL_SECS: u64 = 24 * 60 * 60;
pub const DEFAULT_KEEP: usize = 7;
/// Наименьшие допустимые значения.
pub const MIN_INTERVAL_SECS: u64 = 60;
pub const MIN_KEEP: usize = 3;

/// Ошибка параметров.
#[derive(Debug, thiserror::Error)]
#[error("{name}: {reason}")]
pub struct SettingsError {
    pub name: &'static str,
    pub reason: String,
}

/// Параметры процесса.
#[derive(Debug, Clone)]
pub struct Settings {
    pub host: String,
    pub port: u16,
    /// Имя рабочей базы: строчные латинские буквы, цифры, `_`; до 36 символов (из него строятся имена
    /// баз при восстановлении).
    pub database: String,
    pub admin_user: Option<String>,
    pub dir: PathBuf,
    pub interval: Duration,
    pub keep_scheduled: usize,
    pub pg_bin: Option<PathBuf>,
}

impl Settings {
    /// Читает параметры.
    ///
    /// # Errors
    /// [`SettingsError`] — параметр не задан или недопустим.
    pub fn from_env(env: impl Fn(&str) -> Option<String>) -> Result<Self, SettingsError> {
        let get = |name: &str| env(name).filter(|v| !v.trim().is_empty());
        let invalid = |name, reason: &str| SettingsError {
            name,
            reason: reason.into(),
        };
        let host = get(ENV_HOST).ok_or_else(|| invalid(ENV_HOST, "не задан"))?;
        let port = match get(ENV_PORT) {
            None => 5432,
            Some(v) => v
                .parse()
                .map_err(|_| invalid(ENV_PORT, "ожидается номер порта"))?,
        };
        let database = get(ENV_NAME).ok_or_else(|| invalid(ENV_NAME, "не задано"))?;
        if !valid_database_name(&database) {
            return Err(invalid(
                ENV_NAME,
                "строчные латинские буквы, цифры и '_', начинается с буквы, до 36 символов",
            ));
        }
        let interval = match get(ENV_INTERVAL) {
            None => DEFAULT_INTERVAL_SECS,
            Some(v) => v
                .parse::<u64>()
                .ok()
                .filter(|s| *s >= MIN_INTERVAL_SECS)
                .ok_or_else(|| invalid(ENV_INTERVAL, "целое число секунд, не меньше 60"))?,
        };
        let keep_scheduled = match get(ENV_KEEP) {
            None => DEFAULT_KEEP,
            Some(v) => v
                .parse::<usize>()
                .ok()
                .filter(|k| *k >= MIN_KEEP)
                .ok_or_else(|| invalid(ENV_KEEP, "целое число, не меньше 3"))?,
        };
        Ok(Self {
            host,
            port,
            database,
            admin_user: get(ENV_ADMIN_USER),
            dir: get(ENV_DIR).map_or_else(|| PathBuf::from(DEFAULT_DIR), PathBuf::from),
            interval: Duration::from_secs(interval),
            keep_scheduled,
            pg_bin: get(ENV_PG_BIN).map(PathBuf::from),
        })
    }
}

fn valid_database_name(name: &str) -> bool {
    (1..=MAX_DATABASE_NAME).contains(&name.len())
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn env(vars: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = vars
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |name| map.get(name).cloned()
    }

    #[test]
    fn defaults_and_required() {
        let s = Settings::from_env(env(&[(ENV_HOST, "postgres"), (ENV_NAME, "aurora")])).unwrap();
        assert_eq!(s.port, 5432);
        assert_eq!(s.keep_scheduled, DEFAULT_KEEP);
        assert_eq!(s.interval, Duration::from_secs(DEFAULT_INTERVAL_SECS));
        assert!(Settings::from_env(env(&[(ENV_NAME, "aurora")])).is_err());
        assert!(Settings::from_env(env(&[(ENV_HOST, "h")])).is_err());
    }

    #[test]
    fn rejects_unsafe_values() {
        let with = |k, v| Settings::from_env(env(&[(ENV_HOST, "h"), (ENV_NAME, "aurora"), (k, v)]));
        assert!(with(ENV_KEEP, "2").is_err());
        assert!(with(ENV_INTERVAL, "59").is_err());
        assert!(with(ENV_PORT, "x").is_err());
        let name = |n: &str| Settings::from_env(env(&[(ENV_HOST, "h"), (ENV_NAME, n)]));
        assert!(name("Aurora").is_err());
        assert!(name("a; DROP DATABASE x").is_err());
        assert!(name("1aurora").is_err());
        assert!(name(&"a".repeat(MAX_DATABASE_NAME + 1)).is_err());
        assert!(name("aurora_dev2").is_ok());
    }
}
