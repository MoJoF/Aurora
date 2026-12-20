//! Конфигурация адаптера веб-канала (`COMMUNICATION_V1.md` §10).
//!
//! Правила те же, что у ядра (`configs/README.md`): окружение задаётся явно `AURORA_ENV`; файл
//! `<каталог>/<окружение>.toml` обязан объявить то же окружение; неизвестные поля — ошибка; секретов в
//! конфигурации нет.
//!
//! Роль базы проверяется при загрузке: адаптер обязан работать от `aurora_web` — роли без доступа к данным
//! Авроры (ADR-0025). Подключение с другой ролью отклоняется, чтобы ошибка настройки не дала адаптеру лишних
//! прав.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::Duration;

use serde::Deserialize;

use crate::error::OpError;

/// Окружение выполнения.
pub const ENV_ENVIRONMENT: &str = "AURORA_ENV";
/// Каталог конфигурации адаптера.
pub const ENV_CONFIG_DIR: &str = "AURORA_WEB_CONFIG_DIR";
/// Каталог конфигурации по умолчанию.
pub const DEFAULT_CONFIG_DIR: &str = "configs/web";
/// Секрет: токен канала `web` (тот же, что у ядра).
pub const SECRET_CHANNEL_TOKEN: &str = "AURORA_CHANNEL_WEB_TOKEN";
/// Секрет: ключ шифрования секрета TOTP.
pub const SECRET_WEB_KEY: &str = "AURORA_WEB_KEY";
/// Секрет: пароль роли базы `aurora_web`.
pub const SECRET_DB_PASSWORD: &str = "AURORA_WEB_DB_PASSWORD";
/// Внешний адрес страницы для развёртывания (переопределяет `server.public_origin`).
pub const ENV_PUBLIC_ORIGIN: &str = "AURORA_WEB_PUBLIC_ORIGIN";
/// Роль базы, от которой обязан работать адаптер.
pub const EXPECTED_DB_USER: &str = "aurora_web";

/// Предел файла конфигурации.
const MAX_CONFIG_BYTES: u64 = 1024 * 1024;
const BODY_LIMIT_RANGE: std::ops::RangeInclusive<u64> = 1024..=1024 * 1024;
const SESSION_DAYS_RANGE: std::ops::RangeInclusive<u64> = 1..=90;
const IDLE_DAYS_RANGE: std::ops::RangeInclusive<u64> = 1..=30;
const CORE_TIMEOUT_RANGE_SECS: std::ops::RangeInclusive<u64> = 1..=900;
const DB_CONNECT_TIMEOUT_RANGE_SECS: std::ops::RangeInclusive<u64> = 1..=120;
const DB_STATEMENT_TIMEOUT_RANGE_SECS: std::ops::RangeInclusive<u64> = 1..=600;
const DB_CONNECTIONS_RANGE: std::ops::RangeInclusive<u32> = 1..=16;
/// Наибольшая длина имени базы (как в `STORAGE_V1.md`).
const MAX_DATABASE_NAME: usize = 36;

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
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Development => "development",
            Self::Test => "test",
            Self::Staging => "staging",
            Self::Production => "production",
        }
    }

    /// Окружение по значению `AURORA_ENV`.
    ///
    /// # Errors
    /// [`OpError::Config`] — переменная не задана или имеет неизвестное значение.
    pub fn from_env_value(value: Option<&str>) -> Result<Self, OpError> {
        match value.map(str::trim) {
            None | Some("") => Err(OpError::Config(format!(
                "{ENV_ENVIRONMENT} не задана: сервер не должен запускаться с чужой конфигурацией"
            ))),
            Some(value) => value.parse().map_err(|()| {
                OpError::Config(format!("{ENV_ENVIRONMENT}: неизвестное окружение {value}"))
            }),
        }
    }

    /// Рабочее окружение: в нём нельзя открывать вход по открытому HTTP.
    #[must_use]
    pub const fn is_production_like(self) -> bool {
        matches!(self, Self::Staging | Self::Production)
    }
}

impl FromStr for Environment {
    type Err = ();

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "development" => Ok(Self::Development),
            "test" => Ok(Self::Test),
            "staging" => Ok(Self::Staging),
            "production" => Ok(Self::Production),
            _ => Err(()),
        }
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
    #[must_use]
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
    Json,
    Pretty,
}

/// Журналирование.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoggingConfig {
    pub level: LogLevel,
    pub format: LogFormat,
}

/// HTTP-сервер адаптера.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerConfig {
    /// Адрес, на котором слушает адаптер (за `caddy` — внутренний).
    pub listen: SocketAddr,
    /// Вход владельца: пароль и TOTP (по умолчанию) или без входа — только локальная разработка (ADR-0027).
    #[serde(default)]
    pub auth: AuthMode,
    /// Внешний адрес страницы: проверка `Origin` и адрес cookie.
    pub public_origin: String,
    /// Дополнительные допустимые адреса страницы (например, `http://localhost:8080` при разработке).
    #[serde(default)]
    pub allowed_origins: Vec<String>,
    /// Каталог со страницей (HTML, скрипты, значки); не задан — только API.
    #[serde(default)]
    pub ui_dir: Option<PathBuf>,
    /// Наибольший размер тела запроса к публичному API.
    pub body_limit_bytes: u64,
}

/// Режим входа владельца (`COMMUNICATION_V1.md` §7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AuthMode {
    /// Пароль и одноразовый код — рабочий режим.
    #[default]
    Password,
    /// Без входа: разрешено только в development/test и только на адресе loopback (ADR-0027).
    None,
}

/// Внутренний API ядра.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CoreConfig {
    /// Базовый адрес ядра во внутренней сети Docker, без завершающей косой черты.
    pub url: String,
    /// Ожидание ответа ядра: ответ модели приходит целиком (§5). Не меньше суммы ожиданий ядра.
    pub timeout_secs: u64,
}

/// Сроки сессий (§7).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionConfig {
    /// Сессия завершается после стольких дней без обращений.
    pub idle_days: u64,
    /// Сессия завершается не позже стольких дней после входа.
    pub max_days: u64,
}

/// База данных (роль `aurora_web`, только схема `web`).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DatabaseConfig {
    pub host: String,
    pub port: u16,
    pub name: String,
    pub user: String,
    pub max_connections: u32,
    pub connect_timeout_secs: u64,
    pub statement_timeout_secs: u64,
}

impl SessionConfig {
    /// Политика сроков сессии.
    #[must_use]
    pub const fn policy(&self) -> crate::auth::SessionPolicy {
        crate::auth::SessionPolicy {
            idle: Duration::from_secs(self.idle_days * 86_400),
            max: Duration::from_secs(self.max_days * 86_400),
        }
    }
}

impl DatabaseConfig {
    /// Параметры подключения к базе.
    #[must_use]
    pub fn connect_options(&self) -> aurora_storage::ConnectOptions {
        aurora_storage::ConnectOptions {
            host: self.host.clone(),
            port: self.port,
            database: self.name.clone(),
            user: self.user.clone(),
            max_connections: self.max_connections,
            acquire_timeout: Duration::from_secs(5),
            statement_timeout: Duration::from_secs(self.statement_timeout_secs),
            application_name: "aurora-web".into(),
        }
    }

    /// Ожидание базы при запуске.
    #[must_use]
    pub const fn connect_timeout(&self) -> Duration {
        Duration::from_secs(self.connect_timeout_secs)
    }
}

/// Конфигурация адаптера.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub environment: Environment,
    pub logging: LoggingConfig,
    pub server: ServerConfig,
    pub core: CoreConfig,
    pub session: SessionConfig,
    pub database: DatabaseConfig,
    /// Уведомления Web Push; секции нет — выключены.
    #[serde(default)]
    pub push: PushConfig,
}

/// Уведомления Web Push (`COMMUNICATION_V1.md` §9).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PushConfig {
    #[serde(default)]
    pub enabled: bool,
    /// Срок хранения сообщения в службе доставки, секунды.
    #[serde(default = "default_push_ttl")]
    pub ttl_secs: u64,
    /// Контакт отправителя для VAPID: `mailto:…` или `https://…`.
    #[serde(default = "default_push_subject")]
    pub subject: String,
    /// Ожидание новых событий ядра при длинном опросе, секунды.
    #[serde(default = "default_push_wait")]
    pub poll_wait_secs: u64,
    /// Не повторять важное событие одного вида чаще этого времени, секунды.
    #[serde(default = "default_push_quiet")]
    pub important_quiet_secs: u64,
    /// Интервал проверки доступности ядра, секунды.
    #[serde(default = "default_push_check")]
    pub availability_check_secs: u64,
    /// Сколько ядро может не отвечать, прежде чем сообщить «Аврора недоступна», секунды.
    #[serde(default = "default_push_timeout")]
    pub availability_timeout_secs: u64,
    /// Разрешить адреса службы доставки без HTTPS — только для проверок (test/development).
    #[serde(default)]
    pub allow_http: bool,
}

impl Default for PushConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            ttl_secs: default_push_ttl(),
            subject: default_push_subject(),
            poll_wait_secs: default_push_wait(),
            important_quiet_secs: default_push_quiet(),
            availability_check_secs: default_push_check(),
            availability_timeout_secs: default_push_timeout(),
            allow_http: false,
        }
    }
}

const fn default_push_ttl() -> u64 {
    600
}
fn default_push_subject() -> String {
    "mailto:owner@example.org".to_owned()
}
const fn default_push_wait() -> u64 {
    30
}
const fn default_push_quiet() -> u64 {
    600
}
const fn default_push_check() -> u64 {
    60
}
const fn default_push_timeout() -> u64 {
    120
}

impl Config {
    /// Загружает конфигурацию окружения: `AURORA_ENV` выбирает файл в `config_dir`.
    ///
    /// # Errors
    /// [`OpError::Config`] — окружение не задано, файла нет, он больше предела, разбирается с ошибкой или
    /// не проходит проверки.
    pub fn load(environment: Option<&str>, config_dir: &Path) -> Result<Self, OpError> {
        let expected = Environment::from_env_value(environment)?;
        let path = config_dir.join(format!("{}.toml", expected.as_str()));
        let size = std::fs::metadata(&path)
            .map_err(|e| OpError::Config(format!("{}: {e}", path.display())))?
            .len();
        if size > MAX_CONFIG_BYTES {
            return Err(OpError::Config(format!(
                "{}: файл больше {MAX_CONFIG_BYTES} байт",
                path.display()
            )));
        }
        let text = std::fs::read_to_string(&path)
            .map_err(|e| OpError::Config(format!("{}: {e}", path.display())))?;
        Self::parse(&text, expected).map_err(|e| match e {
            OpError::Config(reason) => OpError::Config(format!("{}: {reason}", path.display())),
            other => other,
        })
    }

    /// Разбирает и проверяет конфигурацию; окружение из файла обязано совпадать с ожидаемым.
    ///
    /// # Errors
    /// [`OpError::Config`] — ошибка формата или значения.
    pub fn parse(text: &str, expected: Environment) -> Result<Self, OpError> {
        let config: Self =
            toml::from_str(text).map_err(|e| OpError::Config(format!("ошибка формата: {e}")))?;
        if config.environment != expected {
            return Err(OpError::Config(format!(
                "environment = \"{}\", а ожидается \"{}\"",
                config.environment.as_str(),
                expected.as_str()
            )));
        }
        config.validate()?;
        Ok(config)
    }

    /// Заменяет `server.public_origin` адресом из окружения (домен задаётся при развёртывании) и проверяет
    /// конфигурацию заново.
    ///
    /// # Errors
    /// [`OpError::Config`] — новый адрес не проходит проверки (в staging/production только HTTPS).
    pub fn with_public_origin(mut self, origin: Option<&str>) -> Result<Self, OpError> {
        if let Some(origin) = origin.map(str::trim).filter(|value| !value.is_empty()) {
            self.server.public_origin = origin.to_owned();
            self.validate()?;
        }
        Ok(self)
    }

    /// Проверяет значения.
    ///
    /// # Errors
    /// [`OpError::Config`] — значение вне допустимого диапазона или несовместимо с окружением.
    pub fn validate(&self) -> Result<(), OpError> {
        let invalid = |reason: String| Err(OpError::Config(reason));
        if !BODY_LIMIT_RANGE.contains(&self.server.body_limit_bytes) {
            return invalid(format!(
                "server.body_limit_bytes: от {} до {}",
                BODY_LIMIT_RANGE.start(),
                BODY_LIMIT_RANGE.end()
            ));
        }
        if !IDLE_DAYS_RANGE.contains(&self.session.idle_days) {
            return invalid("session.idle_days: от 1 до 30".into());
        }
        if !SESSION_DAYS_RANGE.contains(&self.session.max_days) {
            return invalid("session.max_days: от 1 до 90".into());
        }
        if self.session.max_days < self.session.idle_days {
            return invalid("session.max_days не может быть меньше session.idle_days".into());
        }
        if !CORE_TIMEOUT_RANGE_SECS.contains(&self.core.timeout_secs) {
            return invalid("core.timeout_secs: от 1 до 900".into());
        }
        if self
            .server
            .ui_dir
            .as_ref()
            .is_some_and(|p| p.as_os_str().is_empty())
        {
            return invalid("server.ui_dir: пустой путь".into());
        }
        if self.server.auth == AuthMode::None {
            if self.environment.is_production_like() {
                return invalid(format!(
                    "server.auth = \"none\": недопустимо в {} — вход без пароля только для локальной разработки (ADR-0027)",
                    self.environment.as_str()
                ));
            }
            if !self.server.listen.ip().is_loopback() {
                return invalid(
                    "server.auth = \"none\": только адрес loopback (127.0.0.1 или ::1): вход без пароля нельзя открывать в сеть (ADR-0027)"
                        .into(),
                );
            }
        }
        if self.push.ttl_secs > 86_400 {
            return invalid("push.ttl_secs: не больше 86400".into());
        }
        if !(1..=30).contains(&self.push.poll_wait_secs) {
            return invalid("push.poll_wait_secs: от 1 до 30".into());
        }
        if self.push.important_quiet_secs > 86_400 {
            return invalid("push.important_quiet_secs: не больше 86400".into());
        }
        if !(1..=3_600).contains(&self.push.availability_check_secs) {
            return invalid("push.availability_check_secs: от 1 до 3600".into());
        }
        if !(1..=3_600).contains(&self.push.availability_timeout_secs) {
            return invalid("push.availability_timeout_secs: от 1 до 3600".into());
        }
        if !(self.push.subject.starts_with("mailto:") || self.push.subject.starts_with("https://"))
        {
            return invalid("push.subject: ожидается mailto:… или https://…".into());
        }
        if self.push.allow_http && self.environment.is_production_like() {
            return invalid(
                "push.allow_http: служба доставки без HTTPS допустима только в development/test"
                    .into(),
            );
        }
        self.check_origin("server.public_origin", &self.server.public_origin)?;
        for origin in &self.server.allowed_origins {
            self.check_origin("server.allowed_origins", origin)?;
        }
        self.check_url("core.url", &self.core.url)?;
        if !DB_CONNECTIONS_RANGE.contains(&self.database.max_connections) {
            return invalid("database.max_connections: от 1 до 16".into());
        }
        if !DB_CONNECT_TIMEOUT_RANGE_SECS.contains(&self.database.connect_timeout_secs) {
            return invalid("database.connect_timeout_secs: от 1 до 120".into());
        }
        if !DB_STATEMENT_TIMEOUT_RANGE_SECS.contains(&self.database.statement_timeout_secs) {
            return invalid("database.statement_timeout_secs: от 1 до 600".into());
        }
        if self.database.user != EXPECTED_DB_USER {
            return invalid(format!(
                "database.user: адаптер работает только от роли {EXPECTED_DB_USER}, а не {}",
                self.database.user
            ));
        }
        if !valid_database_name(&self.database.name) {
            return invalid(
                "database.name: строчные латинские буквы, цифры и '_', начинается с буквы, до 36 символов"
                    .into(),
            );
        }
        Ok(())
    }

    fn check_origin(&self, field: &str, value: &str) -> Result<(), OpError> {
        self.check_url_inner(field, value)?;
        if self.environment.is_production_like() && !value.starts_with("https://") {
            return Err(OpError::Config(format!(
                "{field}: в {} страница открыта только по HTTPS",
                self.environment.as_str()
            )));
        }
        Ok(())
    }

    fn check_url(&self, field: &str, value: &str) -> Result<(), OpError> {
        self.check_url_inner(field, value)
    }

    fn check_url_inner(&self, field: &str, value: &str) -> Result<(), OpError> {
        let reason = |what: &str| OpError::Config(format!("{field}: {what}"));
        let rest = value
            .strip_prefix("https://")
            .or_else(|| value.strip_prefix("http://"))
            .ok_or_else(|| reason("ожидается адрес http:// или https://"))?;
        if rest.is_empty() || rest.contains(char::is_whitespace) {
            return Err(reason("пустой адрес или пробелы"));
        }
        if value.ends_with('/') {
            return Err(reason("адрес без завершающей косой черты"));
        }
        if rest.contains('/') || rest.contains('?') || rest.contains('#') {
            return Err(reason("ожидается адрес без пути, параметров и якоря"));
        }
        Ok(())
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

    const PRODUCTION: &str = include_str!("../../configs/web/production.toml");
    const TEST: &str = include_str!("../../configs/web/test.toml");
    const DEVELOPMENT: &str = include_str!("../../configs/web/development.toml");

    #[test]
    fn shipped_configs_are_valid() {
        Config::parse(PRODUCTION, Environment::Production).expect("production.toml");
        Config::parse(TEST, Environment::Test).expect("test.toml");
        Config::parse(DEVELOPMENT, Environment::Development).expect("development.toml");
    }

    fn valid() -> Config {
        Config::parse(PRODUCTION, Environment::Production).expect("production.toml")
    }

    #[test]
    fn rejects_environment_mismatch() {
        assert!(matches!(
            Config::parse(PRODUCTION, Environment::Test),
            Err(OpError::Config(_))
        ));
        assert!(Environment::from_env_value(None).is_err());
        assert!(Environment::from_env_value(Some("prod")).is_err());
    }

    #[test]
    fn rejects_unknown_field_and_bad_values() {
        let unknown = PRODUCTION.replace("timeout_secs = 380", "timeout_secs = 380\nextra = 1");
        assert!(Config::parse(&unknown, Environment::Production).is_err());

        let mut config = valid();
        config.database.user = "aurora_app".into();
        assert!(
            config.validate().is_err(),
            "роль ядра у адаптера недопустима"
        );

        let mut config = valid();
        config.server.public_origin = "http://aurora.example.org".into();
        assert!(config.validate().is_err(), "в production только HTTPS");

        let mut config = valid();
        config.server.public_origin = "https://aurora.example.org/".into();
        assert!(config.validate().is_err(), "завершающая косая черта");

        let mut config = valid();
        config.session.idle_days = 40;
        assert!(config.validate().is_err());

        let mut config = valid();
        config.session.idle_days = 20;
        config.session.max_days = 10;
        assert!(config.validate().is_err());

        let mut config = valid();
        config.database.name = "Aurora; DROP".into();
        assert!(config.validate().is_err());

        let mut config = valid();
        config.server.body_limit_bytes = 10 * 1024 * 1024;
        assert!(config.validate().is_err());

        let mut config = valid();
        config.core.url = "http://aurora:7080/".into();
        assert!(config.validate().is_err());
    }

    #[test]
    fn development_may_use_http() {
        let mut config = Config::parse(DEVELOPMENT, Environment::Development).expect("development");
        assert!(config.validate().is_ok());
        config.server.public_origin = "http://127.0.0.1:8080".into();
        assert!(config.validate().is_ok());
    }

    #[test]
    fn no_auth_only_for_local_development() {
        // В development на loopback вход без пароля разрешён (ADR-0027).
        let development =
            Config::parse(DEVELOPMENT, Environment::Development).expect("development");
        assert_eq!(development.server.auth, AuthMode::None);
        assert!(development.validate().is_ok());

        // Но не в сеть…
        let mut exposed =
            Config::parse(DEVELOPMENT, Environment::Development).expect("development");
        exposed.server.listen = "0.0.0.0:8080".parse().expect("адрес");
        assert!(exposed.validate().is_err());

        // …и не в рабочие окружения.
        let mut production =
            Config::parse(PRODUCTION, Environment::Production).expect("production");
        production.server.auth = AuthMode::None;
        assert!(production.validate().is_err());

        // Рабочий режим по умолчанию — пароль и TOTP.
        assert_eq!(
            Config::parse(PRODUCTION, Environment::Production)
                .expect("production")
                .server
                .auth,
            AuthMode::Password
        );
    }

    #[test]
    fn allowed_origins_are_validated() {
        let development =
            Config::parse(DEVELOPMENT, Environment::Development).expect("development");
        assert_eq!(
            development.server.allowed_origins,
            vec!["http://localhost:8080".to_owned()]
        );
        assert!(development.validate().is_ok());

        let mut bad = Config::parse(DEVELOPMENT, Environment::Development).expect("development");
        bad.server.allowed_origins = vec!["http://localhost:8080/".into()];
        assert!(bad.validate().is_err());

        let mut production =
            Config::parse(PRODUCTION, Environment::Production).expect("production");
        production.server.allowed_origins = vec!["http://localhost:8080".into()];
        assert!(production.validate().is_err(), "в production только HTTPS");
    }

    #[test]
    fn public_origin_can_come_from_environment() {
        let production = Config::parse(PRODUCTION, Environment::Production).expect("production");
        let config = production
            .with_public_origin(Some("https://chat.example.org"))
            .expect("адрес");
        assert_eq!(config.server.public_origin, "https://chat.example.org");

        let production = Config::parse(PRODUCTION, Environment::Production).expect("production");
        assert!(
            production
                .with_public_origin(Some("http://chat.example.org"))
                .is_err(),
            "в production только HTTPS"
        );

        let production = Config::parse(PRODUCTION, Environment::Production).expect("production");
        assert!(production.with_public_origin(None).is_ok());
        let production = Config::parse(PRODUCTION, Environment::Production).expect("production");
        assert!(production.with_public_origin(Some("  ")).is_ok());
    }
}
