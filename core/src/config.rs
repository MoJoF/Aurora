//! Конфигурация ядра.
//!
//! Правила (`CODING_STANDARDS.md` §16, `CORE_ARCHITECTURE.md` §18):
//! - окружение задаётся явно переменной `AURORA_ENV`, значения по умолчанию нет —
//!   сервер не должен случайно запуститься с чужой конфигурацией;
//! - файл окружения `<каталог>/<окружение>.toml` обязан объявить то же окружение;
//! - неизвестные поля — ошибка (опечатка не должна молча превращаться в значение по умолчанию);
//! - секреты в конфигурационных файлах не хранятся.
//!
//! Полноценный Configuration Manager (версии, откат, защита критических параметров)
//! относится к PHASE-02.

use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::Duration;

use serde::Deserialize;

/// Переменная окружения с именем окружения.
pub const ENV_VAR_ENVIRONMENT: &str = "AURORA_ENV";
/// Переменная окружения с каталогом конфигурации.
pub const ENV_VAR_CONFIG_DIR: &str = "AURORA_CONFIG_DIR";
/// Каталог конфигурации по умолчанию (относительно рабочего каталога).
pub const DEFAULT_CONFIG_DIR: &str = "configs";

/// Предельный размер файла конфигурации: защита от случайно подложенного большого файла.
const MAX_CONFIG_FILE_BYTES: u64 = 1024 * 1024;
/// Допустимый диапазон тайм-аута штатной остановки, секунды.
const SHUTDOWN_TIMEOUT_RANGE_SECS: std::ops::RangeInclusive<u64> = 1..=300;
/// Допустимая ёмкость очереди Event Bus.
const EVENT_BUS_CAPACITY_RANGE: std::ops::RangeInclusive<usize> = 16..=65_536;
/// Допустимый интервал проверки состояния компонентов, секунды.
const HEALTH_INTERVAL_RANGE_SECS: std::ops::RangeInclusive<u64> = 1..=3_600;
/// Допустимое число автоматических перезапусков за окно.
const MAX_RESTARTS_RANGE: std::ops::RangeInclusive<u32> = 0..=100;
/// Допустимое окно подсчёта перезапусков, секунды.
const RESTART_WINDOW_RANGE_SECS: std::ops::RangeInclusive<u64> = 1..=86_400;

/// Окружение выполнения.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Environment {
    Development,
    Test,
    Staging,
    Production,
}

impl Environment {
    /// Имя окружения, совпадающее с именем файла конфигурации.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Development => "development",
            Self::Test => "test",
            Self::Staging => "staging",
            Self::Production => "production",
        }
    }

    /// Определяет окружение по значению переменной `AURORA_ENV`.
    pub fn from_env_value(value: Option<&str>) -> Result<Self, ConfigError> {
        match value.map(str::trim) {
            None | Some("") => Err(ConfigError::MissingEnvironment),
            Some(v) => v.parse(),
        }
    }
}

impl FromStr for Environment {
    type Err = ConfigError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "development" => Ok(Self::Development),
            "test" => Ok(Self::Test),
            "staging" => Ok(Self::Staging),
            "production" => Ok(Self::Production),
            other => Err(ConfigError::InvalidEnvironment(other.to_owned())),
        }
    }
}

impl fmt::Display for Environment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Уровень журналирования.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
}

impl LogLevel {
    /// Имя уровня в формате фильтра `tracing`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Trace => "trace",
            Self::Debug => "debug",
            Self::Info => "info",
            Self::Warn => "warn",
            Self::Error => "error",
        }
    }
}

/// Формат журналов.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogFormat {
    /// Структурированный JSON, одна запись — одна строка (production).
    Json,
    /// Человекочитаемый формат (разработка).
    Pretty,
}

/// Параметры журналирования.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoggingConfig {
    pub level: LogLevel,
    pub format: LogFormat,
}

/// Параметры штатной остановки.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShutdownConfig {
    /// Тайм-аут остановки одного компонента, секунды.
    pub component_timeout_secs: u64,
}

impl ShutdownConfig {
    /// Тайм-аут остановки одного компонента.
    pub fn component_timeout(&self) -> Duration {
        Duration::from_secs(self.component_timeout_secs)
    }
}

/// Параметры шины событий.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventBusConfig {
    /// Сколько последних событий хранится для подписчиков. Отставший подписчик
    /// теряет более старые события и получает об этом явное уведомление.
    pub capacity: usize,
}

/// Параметры проверки состояния компонентов (Health Monitor).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HealthConfig {
    /// Интервал между проверками, секунды.
    pub check_interval_secs: u64,
}

impl HealthConfig {
    pub fn check_interval(&self) -> Duration {
        Duration::from_secs(self.check_interval_secs)
    }
}

/// Ограничение автоматических перезапусков компонента.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecoveryConfig {
    /// Сколько перезапусков допустимо за окно; `0` — не перезапускать автоматически.
    pub max_restarts: u32,
    /// Окно подсчёта перезапусков, секунды.
    pub window_secs: u64,
}

impl RecoveryConfig {
    pub fn window(&self) -> Duration {
        Duration::from_secs(self.window_secs)
    }
}

/// Куда ядро пишет аудит (ADR-0012).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AuditSinkKind {
    /// Локальный файл с цепочкой хешей — только разработка и испытания: Аврора может его изменить.
    File,
    /// Журнал guardian через локальный сокет (путь — из `AURORA_AUDIT_SOCKET`, задаёт guardian).
    Guardian,
}

/// Секция `[audit]`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuditConfig {
    pub sink: AuditSinkKind,
    /// Путь к файлу для `sink = "file"`.
    #[serde(default)]
    pub file_path: Option<PathBuf>,
}

/// Секция `[admin]`: административный канал подписанных команд владельца (`AUTHORIZATION_PROCESS.md` §5).
/// Узел и открытые ключи владельца передаёт guardian через `AURORA_NODE` и `AURORA_OWNER_KEYS`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdminConfig {
    pub enabled: bool,
    #[serde(default)]
    pub listen: Option<std::net::SocketAddr>,
}

/// Секция `[communication]`: внутренний API каналов (`COMMUNICATION_V1.md` §3, §10). Порт слушается во
/// внутренней сети Docker и на узел не публикуется; токен канала — секрет `AURORA_CHANNEL_WEB_TOKEN`
/// (`AURORA_CHANNEL_WEB_TOKEN_FILE`), в конфигурации его нет.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct CommunicationConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub listen: Option<std::net::SocketAddr>,
}

/// Секция `[database]`: подключение ядра к PostgreSQL (`STORAGE_V1.md` §9).
/// Пароль роли — секрет `AURORA_DB_PASSWORD` (`AURORA_DB_PASSWORD_FILE`), в конфигурации его нет.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DatabaseConfig {
    pub enabled: bool,
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default = "default_db_port")]
    pub port: u16,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub user: Option<String>,
    /// Наибольшее число соединений (1..=32).
    #[serde(default = "default_db_max_connections")]
    pub max_connections: u32,
    /// Сколько ждать базу при запуске, повторяя попытки, секунды. Меньше `shutdown.component_timeout_secs`:
    /// подключение выполняется внутри `initialize` компонента `storage`.
    #[serde(default = "default_db_connect_timeout")]
    pub connect_timeout_secs: u64,
    /// Предел выполнения одного запроса, секунды (1..=600).
    #[serde(default = "default_db_statement_timeout")]
    pub statement_timeout_secs: u64,
}

const fn default_db_port() -> u16 {
    5432
}
const fn default_db_max_connections() -> u32 {
    4
}
const fn default_db_connect_timeout() -> u64 {
    5
}
const fn default_db_statement_timeout() -> u64 {
    30
}

/// Допустимое число соединений с базой.
pub const DB_MAX_CONNECTIONS_RANGE: std::ops::RangeInclusive<u32> = 1..=32;
/// Допустимые тайм-ауты базы, секунды.
pub const DB_TIMEOUT_RANGE_SECS: std::ops::RangeInclusive<u64> = 1..=600;

/// Конфигурация ядра.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CoreConfig {
    /// Окружение, для которого предназначен файл.
    pub environment: Environment,
    pub logging: LoggingConfig,
    pub shutdown: ShutdownConfig,
    pub event_bus: EventBusConfig,
    pub health: HealthConfig,
    pub recovery: RecoveryConfig,
    pub audit: AuditConfig,
    pub admin: AdminConfig,
    pub database: DatabaseConfig,
    /// Интеллектуальный слой — реестр моделей (`AI_GATEWAY_V1.md` §3). Нет секции — слой выключен.
    #[serde(default)]
    pub ai: aurora_ai::AiConfig,
    /// Канал общения: внутренний API каналов (`COMMUNICATION_V1.md` §3). Нет секции — выключен.
    #[serde(default)]
    pub communication: CommunicationConfig,
}

/// Ошибка конфигурации.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error(
        "не задано окружение: установите переменную {ENV_VAR_ENVIRONMENT} (development, test, staging, production)"
    )]
    MissingEnvironment,

    #[error(
        "неизвестное окружение `{0}` в {ENV_VAR_ENVIRONMENT}: допустимы development, test, staging, production"
    )]
    InvalidEnvironment(String),

    #[error("не удалось прочитать файл конфигурации {path}: {source}")]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error(
        "файл конфигурации {path} слишком большой: {size} байт (максимум {MAX_CONFIG_FILE_BYTES})"
    )]
    TooLarge { path: PathBuf, size: u64 },

    #[error("ошибка разбора файла конфигурации {path}: {source}")]
    Parse {
        path: PathBuf,
        #[source]
        source: toml::de::Error,
    },

    #[error("файл {path} предназначен для окружения `{found}`, а запрошено `{expected}`")]
    EnvironmentMismatch {
        path: PathBuf,
        expected: Environment,
        found: Environment,
    },

    #[error("некорректный параметр `{field}`: {reason}")]
    Invalid { field: &'static str, reason: String },
}

/// Путь к файлу конфигурации окружения.
pub fn config_path(dir: &Path, environment: Environment) -> PathBuf {
    dir.join(format!("{}.toml", environment.as_str()))
}

/// Загружает и проверяет конфигурацию окружения из каталога.
pub fn load_from_dir(dir: &Path, environment: Environment) -> Result<CoreConfig, ConfigError> {
    let path = config_path(dir, environment);
    let read_err = |source| ConfigError::Read {
        path: path.clone(),
        source,
    };

    let size = std::fs::metadata(&path).map_err(read_err)?.len();
    if size > MAX_CONFIG_FILE_BYTES {
        return Err(ConfigError::TooLarge { path, size });
    }
    let text = std::fs::read_to_string(&path).map_err(read_err)?;
    parse(&text, &path, environment)
}

/// Разбирает и проверяет текст конфигурации. `path` используется только в сообщениях.
pub fn parse(text: &str, path: &Path, expected: Environment) -> Result<CoreConfig, ConfigError> {
    let config: CoreConfig = toml::from_str(text).map_err(|source| ConfigError::Parse {
        path: path.to_path_buf(),
        source,
    })?;

    if config.environment != expected {
        return Err(ConfigError::EnvironmentMismatch {
            path: path.to_path_buf(),
            expected,
            found: config.environment,
        });
    }
    validate(&config)?;
    Ok(config)
}

fn validate(config: &CoreConfig) -> Result<(), ConfigError> {
    let timeout = config.shutdown.component_timeout_secs;
    if !SHUTDOWN_TIMEOUT_RANGE_SECS.contains(&timeout) {
        return Err(ConfigError::Invalid {
            field: "shutdown.component_timeout_secs",
            reason: format!(
                "значение {timeout} вне диапазона {}..={}",
                SHUTDOWN_TIMEOUT_RANGE_SECS.start(),
                SHUTDOWN_TIMEOUT_RANGE_SECS.end()
            ),
        });
    }
    check_range(
        "event_bus.capacity",
        config.event_bus.capacity,
        &EVENT_BUS_CAPACITY_RANGE,
    )?;
    check_range(
        "health.check_interval_secs",
        config.health.check_interval_secs,
        &HEALTH_INTERVAL_RANGE_SECS,
    )?;
    check_range(
        "recovery.max_restarts",
        config.recovery.max_restarts,
        &MAX_RESTARTS_RANGE,
    )?;
    check_range(
        "recovery.window_secs",
        config.recovery.window_secs,
        &RESTART_WINDOW_RANGE_SECS,
    )?;
    let invalid = |field, reason: &str| ConfigError::Invalid {
        field,
        reason: reason.to_string(),
    };
    match (config.audit.sink, &config.audit.file_path) {
        (AuditSinkKind::File, None) => {
            return Err(invalid("audit.file_path", "обязателен для sink = \"file\""));
        }
        (AuditSinkKind::Guardian, Some(_)) => {
            return Err(invalid(
                "audit.file_path",
                "не применяется к sink = \"guardian\"",
            ));
        }
        _ => {}
    }
    if config.admin.enabled && config.admin.listen.is_none() {
        return Err(invalid(
            "admin.listen",
            "обязателен, если admin.enabled = true",
        ));
    }
    if config.database.enabled {
        for (field, value) in [
            ("database.host", &config.database.host),
            ("database.name", &config.database.name),
            ("database.user", &config.database.user),
        ] {
            if value.as_deref().is_none_or(|v| v.trim().is_empty()) {
                return Err(invalid(field, "обязателен, если database.enabled = true"));
            }
        }
        check_range(
            "database.max_connections",
            config.database.max_connections,
            &DB_MAX_CONNECTIONS_RANGE,
        )?;
        if config.database.connect_timeout_secs == 0
            || config.database.connect_timeout_secs >= config.shutdown.component_timeout_secs
        {
            return Err(invalid(
                "database.connect_timeout_secs",
                "от 1 и меньше shutdown.component_timeout_secs",
            ));
        }
        check_range(
            "database.statement_timeout_secs",
            config.database.statement_timeout_secs,
            &DB_TIMEOUT_RANGE_SECS,
        )?;
    }
    // Реестр моделей проверяется без ключей; ключи загружаются при запуске ядра (`AI_GATEWAY_V1.md` §3).
    config
        .ai
        .validate()
        .map_err(|e| invalid("ai", &e.to_string()))?;
    if config.ai.enabled && !config.database.enabled {
        // Обращение без записи в журнал невозможно (`AI_GATEWAY_V1.md` §10).
        return Err(invalid(
            "ai.enabled",
            "интеллектуальному слою нужна база данных (журнал обращений): database.enabled = true",
        ));
    }
    if config.communication.enabled {
        // Ответ Авроры — через интеллектуальный слой; без него каналу нечего делать (COMMUNICATION_V1.md §5).
        if !config.ai.enabled {
            return Err(invalid(
                "communication.enabled",
                "каналу общения нужен интеллектуальный слой: ai.enabled = true",
            ));
        }
        if config.communication.listen.is_none() {
            return Err(invalid(
                "communication.listen",
                "не задан адрес внутреннего API каналов",
            ));
        }
    } else if config.communication.listen.is_some() {
        return Err(invalid(
            "communication.listen",
            "адрес задан, но канал выключен: communication.enabled = false",
        ));
    }
    // Безопасная конфигурация рабочих окружений (TASK-0040).
    if matches!(
        config.environment,
        Environment::Production | Environment::Staging
    ) {
        if config.audit.sink != AuditSinkKind::Guardian {
            return Err(invalid(
                "audit.sink",
                "в рабочем окружении аудит хранит только guardian (локальный файл Аврора может изменить)",
            ));
        }
        if config.logging.format != LogFormat::Json {
            return Err(invalid(
                "logging.format",
                "в рабочем окружении журналы только в формате json",
            ));
        }
        if !config.database.enabled {
            return Err(invalid(
                "database.enabled",
                "в рабочем окружении данные хранятся в базе (STORAGE_V1.md §9)",
            ));
        }
    }
    Ok(())
}

fn check_range<T: PartialOrd + std::fmt::Display>(
    field: &'static str,
    value: T,
    range: &std::ops::RangeInclusive<T>,
) -> Result<(), ConfigError> {
    if range.contains(&value) {
        return Ok(());
    }
    Err(ConfigError::Invalid {
        field,
        reason: format!(
            "значение {value} вне диапазона {}..={}",
            range.start(),
            range.end()
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const VALID: &str = r#"
environment = "development"

[logging]
level = "debug"
format = "pretty"

[shutdown]
component_timeout_secs = 10

[event_bus]
capacity = 1024

[health]
check_interval_secs = 30

[recovery]
max_restarts = 3
window_secs = 600

[audit]
sink = "file"
file_path = "data/audit/core-audit.jsonl"

[admin]
enabled = false

[database]
enabled = false
"#;

    fn path() -> PathBuf {
        PathBuf::from("development.toml")
    }

    #[test]
    fn parses_valid_config() {
        let cfg = parse(VALID, &path(), Environment::Development).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(cfg.logging.level, LogLevel::Debug);
        assert_eq!(cfg.logging.format, LogFormat::Pretty);
        assert_eq!(cfg.shutdown.component_timeout(), Duration::from_secs(10));
    }

    #[test]
    fn environment_is_required() {
        assert!(matches!(
            Environment::from_env_value(None),
            Err(ConfigError::MissingEnvironment)
        ));
        assert!(matches!(
            Environment::from_env_value(Some("  ")),
            Err(ConfigError::MissingEnvironment)
        ));
    }

    #[test]
    fn unknown_environment_is_rejected() {
        assert!(matches!(
            Environment::from_env_value(Some("prod")),
            Err(ConfigError::InvalidEnvironment(v)) if v == "prod"
        ));
        assert_eq!(
            Environment::from_env_value(Some(" production ")).ok(),
            Some(Environment::Production)
        );
    }

    #[test]
    fn file_for_other_environment_is_rejected() {
        let err = parse(VALID, &path(), Environment::Production);
        assert!(matches!(err, Err(ConfigError::EnvironmentMismatch { .. })));
    }

    #[test]
    fn unknown_fields_are_rejected() {
        let text = VALID.replace("[shutdown]", "[shutdown]\ncomponent_timout_secs = 5");
        assert!(matches!(
            parse(&text, &path(), Environment::Development),
            Err(ConfigError::Parse { .. })
        ));
    }

    #[test]
    fn audit_and_admin_rules() {
        let dev = |text: &str| parse(text, &path(), Environment::Development);
        assert!(matches!(
            dev(&VALID.replace(
                "file_path = \"data/audit/core-audit.jsonl\"
",
                ""
            )),
            Err(ConfigError::Invalid {
                field: "audit.file_path",
                ..
            })
        ));
        assert!(matches!(
            dev(&VALID.replace("sink = \"file\"", "sink = \"guardian\"")),
            Err(ConfigError::Invalid {
                field: "audit.file_path",
                ..
            })
        ));
        assert!(matches!(
            dev(&VALID.replacen("enabled = false", "enabled = true", 1)),
            Err(ConfigError::Invalid {
                field: "admin.listen",
                ..
            })
        ));
        let admin = VALID.replacen(
            "enabled = false",
            "enabled = true
listen = \"127.0.0.1:7071\"",
            1,
        );
        assert!(dev(&admin).is_ok());
    }

    #[test]
    fn production_requires_guardian_audit_and_json_logs() {
        let prod = VALID.replace(
            "environment = \"development\"",
            "environment = \"production\"",
        );
        let guardian = prod
            .replace("sink = \"file\"", "sink = \"guardian\"")
            .replace(
                "file_path = \"data/audit/core-audit.jsonl\"
",
                "",
            );
        let p = |text: &str| parse(text, &path(), Environment::Production);
        assert!(matches!(
            p(&prod),
            Err(ConfigError::Invalid {
                field: "audit.sink",
                ..
            })
        ));
        assert!(matches!(
            p(&guardian),
            Err(ConfigError::Invalid {
                field: "logging.format",
                ..
            })
        ));
        let json = guardian.replace("format = \"pretty\"", "format = \"json\"");
        assert!(matches!(
            p(&json),
            Err(ConfigError::Invalid {
                field: "database.enabled",
                ..
            })
        ));
        assert!(p(&json.replace(DB_DISABLED, DB_ENABLED)).is_ok());
    }

    const DB_DISABLED: &str = "[database]
enabled = false
";
    const DB_ENABLED: &str = "[database]
enabled = true
host = \"postgres\"
name = \"aurora\"
user = \"aurora_app\"
";

    #[test]
    fn database_section_rules() {
        let dev = |text: &str| parse(text, &path(), Environment::Development);
        let enabled = VALID.replace(DB_DISABLED, DB_ENABLED);
        let cfg = dev(&enabled).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(cfg.database.port, 5432);
        assert_eq!(cfg.database.max_connections, 4);
        assert!(matches!(
            dev(&enabled.replace(
                "host = \"postgres\"
",
                ""
            )),
            Err(ConfigError::Invalid {
                field: "database.host",
                ..
            })
        ));
        assert!(matches!(
            dev(&enabled.replace("user = \"aurora_app\"", "user = \" \"")),
            Err(ConfigError::Invalid {
                field: "database.user",
                ..
            })
        ));
        assert!(matches!(
            dev(&format!(
                "{enabled}max_connections = 0
"
            )),
            Err(ConfigError::Invalid {
                field: "database.max_connections",
                ..
            })
        ));
        assert!(matches!(
            dev(&format!(
                "{enabled}connect_timeout_secs = 10
"
            )),
            Err(ConfigError::Invalid {
                field: "database.connect_timeout_secs",
                ..
            })
        ));
        assert!(matches!(
            dev(&format!(
                "{enabled}password = \"x\"
"
            )),
            Err(ConfigError::Parse { .. })
        ));
    }

    const AI_MODEL: &str = r#"
[[ai.models]]
id = "deepseek-flash"
provider = "openai-compatible"
base_url = "https://api.deepseek.com"
model = "deepseek-flash"
api_key_secret = "AURORA_DEEPSEEK_API_KEY"
context_tokens = 1_000_000
max_output_tokens = 4096
allow_personal = false
price_currency = "USD"
price_input_per_mtok = "0.30"
price_input_cached_per_mtok = "0.006"
price_output_per_mtok = "1.20"
"#;

    #[test]
    fn communication_section_rules() {
        let dev = |text: &str| parse(text, &path(), Environment::Development);
        assert!(
            !dev(VALID)
                .unwrap_or_else(|e| panic!("{e}"))
                .communication
                .enabled
        );
        let with_db = VALID.replace(DB_DISABLED, DB_ENABLED);
        let with_ai = format!("{with_db}\n[ai]\nenabled = true\n{AI_MODEL}");
        let on = "\n[communication]\nenabled = true\nlisten = \"0.0.0.0:7080\"\n";
        let cfg = dev(&format!("{with_ai}{on}")).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            cfg.communication.listen,
            Some("0.0.0.0:7080".parse().unwrap_or_else(|e| panic!("{e}")))
        );
        for (text, field) in [
            (format!("{with_db}{on}"), "communication.enabled"),
            (
                format!("{with_ai}\n[communication]\nenabled = true\n"),
                "communication.listen",
            ),
            (
                format!("{with_ai}\n[communication]\nlisten = \"0.0.0.0:7080\"\n"),
                "communication.listen",
            ),
        ] {
            match dev(&text) {
                Err(ConfigError::Invalid { field: got, .. }) => assert_eq!(got, field, "{text}"),
                other => panic!("ожидалась ошибка {field}: {other:?}"),
            }
        }
    }

    #[test]
    fn ai_section_rules() {
        let dev = |text: &str| parse(text, &path(), Environment::Development);
        // Нет секции — слой выключен.
        let cfg = dev(VALID).unwrap_or_else(|e| panic!("{e}"));
        assert!(!cfg.ai.enabled);

        let with_db = VALID.replace(DB_DISABLED, DB_ENABLED);
        let enabled = format!("{with_db}\n[ai]\nenabled = true\n{AI_MODEL}");
        let cfg = dev(&enabled).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(cfg.ai.models.len(), 1);

        // Ошибки реестра — ошибки конфигурации (код 78), ключи при этом не загружаются.
        for (text, field) in [
            (
                format!("{VALID}\n[ai]\nenabled = true\n{AI_MODEL}"),
                "ai.enabled",
            ),
            (format!("{with_db}\n[ai]\nenabled = true\n"), "ai"),
            (
                enabled.replace("https://api.deepseek.com", "http://api.deepseek.com"),
                "ai",
            ),
            (format!("{enabled}{AI_MODEL}"), "ai"),
        ] {
            let error = dev(&text).unwrap_err();
            assert!(
                matches!(&error, ConfigError::Invalid { field: f, .. } if *f == field),
                "{field}: {error}"
            );
        }
        assert!(matches!(
            dev(&enabled.replace("allow_personal", "allow_private")),
            Err(ConfigError::Parse { .. })
        ));
    }

    #[test]
    fn missing_section_is_rejected() {
        let text =
            "environment = \"development\"\n[logging]\nlevel = \"info\"\nformat = \"json\"\n";
        assert!(matches!(
            parse(text, &path(), Environment::Development),
            Err(ConfigError::Parse { .. })
        ));
    }

    #[test]
    fn shutdown_timeout_bounds_are_enforced() {
        for bad in ["0", "301"] {
            let text = VALID.replace(
                "= 10
",
                &format!(
                    "= {bad}
"
                ),
            );
            assert!(matches!(
                parse(&text, &path(), Environment::Development),
                Err(ConfigError::Invalid {
                    field: "shutdown.component_timeout_secs",
                    ..
                })
            ));
        }
        for good in ["1", "300"] {
            let text = VALID.replace(
                "= 10
",
                &format!(
                    "= {good}
"
                ),
            );
            assert!(parse(&text, &path(), Environment::Development).is_ok());
        }
    }

    #[test]
    fn event_bus_capacity_bounds_are_enforced() {
        for bad in ["0", "15", "65537"] {
            let text = VALID.replace("= 1024", &format!("= {bad}"));
            assert!(matches!(
                parse(&text, &path(), Environment::Development),
                Err(ConfigError::Invalid {
                    field: "event_bus.capacity",
                    ..
                })
            ));
        }
        for good in ["16", "65536"] {
            let text = VALID.replace("= 1024", &format!("= {good}"));
            assert!(parse(&text, &path(), Environment::Development).is_ok());
        }
    }

    #[test]
    fn supervision_bounds_are_enforced() {
        let cases = [
            (
                "check_interval_secs = 30",
                "check_interval_secs = 0",
                "health.check_interval_secs",
            ),
            (
                "check_interval_secs = 30",
                "check_interval_secs = 3601",
                "health.check_interval_secs",
            ),
            (
                "max_restarts = 3",
                "max_restarts = 101",
                "recovery.max_restarts",
            ),
            (
                "window_secs = 600",
                "window_secs = 0",
                "recovery.window_secs",
            ),
            (
                "window_secs = 600",
                "window_secs = 86401",
                "recovery.window_secs",
            ),
        ];
        for (from, to, expected) in cases {
            let text = VALID.replace(from, to);
            match parse(&text, &path(), Environment::Development) {
                Err(ConfigError::Invalid { field, .. }) => assert_eq!(field, expected),
                other => panic!("{to}: {other:?}"),
            }
        }
        let text = VALID.replace("max_restarts = 3", "max_restarts = 0");
        assert!(parse(&text, &path(), Environment::Development).is_ok());
    }

    #[test]
    fn loads_from_directory() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(dir.path().join("development.toml"), VALID)
            .unwrap_or_else(|e| panic!("{e}"));
        let cfg = load_from_dir(dir.path(), Environment::Development);
        assert!(cfg.is_ok());
        assert!(matches!(
            load_from_dir(dir.path(), Environment::Test),
            Err(ConfigError::Read { .. })
        ));
    }

    #[test]
    fn oversized_file_is_rejected() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let big = format!("{VALID}\n#{}", "x".repeat(MAX_CONFIG_FILE_BYTES as usize));
        std::fs::write(dir.path().join("development.toml"), big).unwrap_or_else(|e| panic!("{e}"));
        assert!(matches!(
            load_from_dir(dir.path(), Environment::Development),
            Err(ConfigError::TooLarge { .. })
        ));
    }

    #[test]
    fn repository_configs_are_valid() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join(DEFAULT_CONFIG_DIR);
        for env in [
            Environment::Development,
            Environment::Test,
            Environment::Production,
        ] {
            if let Err(e) = load_from_dir(&dir, env) {
                panic!("configs/{env}.toml: {e}");
            }
        }
    }
}
