//! Команды владельца `aurora identity …` (`IDENTITY_V1.md` §11, ADR-0015).
//!
//! Выполняются владельцем на сервере в контейнере ядра: с ролью базы ядра и ключом Авроры из секрета ядра,
//! без прав администратора базы. Результат — JSON в stdout, ошибка — текст в stderr и код выхода.
//!
//! Коды выхода: 0 — успех, 1 — отказ или нарушение целостности, 2 — ошибка в аргументах,
//! 78 — настройки или секреты, 70 — прочее.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use aurora_identity::{IdentityError, IdentitySigningKey, Reason, VerifiedIdentity};
use aurora_storage::{Database, SchemaError, StorageError, schema};
use serde_json::{Value, json};

use crate::config::{self, DEFAULT_CONFIG_DIR, ENV_VAR_CONFIG_DIR, ENV_VAR_ENVIRONMENT};
use crate::identity::ENV_IDENTITY_KEY;
use crate::storage::{self, StorageSettings};
use crate::{CoreConfig, Environment, admin, secret};

/// Справка по командам.
pub const USAGE: &str = "\
использование: aurora identity <команда>
  keygen <файл>                       создать закрытый ключ Авроры (права 0600, без перезаписи)
  init [--reason <текст>]             создать идентичность (один раз); ключ — из секрета AURORA_IDENTITY_KEY
  show                                показать идентичность (с проверкой истории)
  verify                              проверить историю и соответствие ключа из секрета
  rotate-key <файл> [--reason <текст>] сменить ключ на ключ из файла";

/// Команда.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Keygen(PathBuf),
    Init(Option<Reason>),
    Show,
    Verify,
    RotateKey(PathBuf, Option<Reason>),
}

/// Ошибка команды с кодом выхода.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CliError {
    /// Ошибка в аргументах; текст включает справку по командам.
    #[error("{0}")]
    Usage(String),
    #[error("{0}")]
    Refused(String),
    #[error("{0}")]
    Config(String),
    #[error("{0}")]
    Other(String),
}

impl CliError {
    /// Код выхода.
    #[must_use]
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::Refused(_) => 1,
            Self::Usage(_) => 2,
            Self::Config(_) => 78,
            Self::Other(_) => 70,
        }
    }
}

pub(crate) fn reason_option(rest: &[String]) -> Result<Option<Reason>, CliError> {
    match rest {
        [] => Ok(None),
        [flag, text] if flag == "--reason" => Reason::new(text.as_str())
            .map(Some)
            .map_err(|e| CliError::Usage(format!("--reason: {e}"))),
        _ => Err(CliError::Usage("неизвестные аргументы".into())),
    }
}

/// Разбирает аргументы после `identity`.
///
/// # Errors
/// [`CliError::Usage`].
pub fn parse(args: &[String]) -> Result<Command, CliError> {
    match args {
        [cmd, path] if cmd == "keygen" => Ok(Command::Keygen(PathBuf::from(path))),
        [cmd, rest @ ..] if cmd == "init" => Ok(Command::Init(reason_option(rest)?)),
        [cmd] if cmd == "show" => Ok(Command::Show),
        [cmd] if cmd == "verify" => Ok(Command::Verify),
        [cmd, path, rest @ ..] if cmd == "rotate-key" && !path.starts_with("--") => Ok(
            Command::RotateKey(PathBuf::from(path), reason_option(rest)?),
        ),
        [] => Err(CliError::Usage(format!("не указана команда\n{USAGE}"))),
        _ => Err(CliError::Usage(format!(
            "неизвестная команда или аргументы\n{USAGE}"
        ))),
    }
}

pub(crate) fn identity_failure(error: IdentityError) -> CliError {
    match error {
        IdentityError::NotCreated
        | IdentityError::AlreadyExists(_)
        | IdentityError::Integrity(_)
        | IdentityError::Key(_)
        | IdentityError::KeyReused(_) => CliError::Refused(error.to_string()),
        IdentityError::Storage(e) => storage_failure(&e),
        IdentityError::Internal(_) => CliError::Other(error.to_string()),
    }
}

pub(crate) fn storage_failure(error: &StorageError) -> CliError {
    match error {
        StorageError::Schema(_) | StorageError::Permission(_) => CliError::Config(format!(
            "{error} (схему обновляет владелец командой `aurora-backup migrate`)"
        )),
        StorageError::Conflict(_) | StorageError::Concurrency(_) => CliError::Refused(format!(
            "{error}: идентичность изменена одновременно, повторите команду"
        )),
        _ => CliError::Other(error.to_string()),
    }
}

/// Описание идентичности для вывода.
fn describe(identity: &VerifiedIdentity) -> Value {
    json!({
        "aurora_id": identity.aurora_id,
        "official_name": identity.official_name,
        "created_at_ms": identity.created_at_ms,
        "identity_version": identity.identity_version,
        "key_version": identity.key_version(),
        "public_key": identity.current_key().to_base64(),
        "head_seq": identity.head.seq,
        "head_hash": aurora_identity::event::hex(&identity.head.hash),
        "last_event_at_ms": identity.last_event_at_ms,
    })
}

/// Загружает ключ из секрета `name` (`<name>_FILE` или `<name>`), проверяя права файла.
pub(crate) fn load_key(
    name: &str,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<IdentitySigningKey, CliError> {
    let secret = secret::load(name, env).map_err(|e| CliError::Config(e.to_string()))?;
    IdentitySigningKey::from_secret_file(secret.expose())
        .map_err(|e| CliError::Config(format!("{name}: {e}")))
}

fn load_key_file(path: &Path) -> Result<IdentitySigningKey, CliError> {
    const NAME: &str = "AURORA_NEW_IDENTITY_KEY";
    let file = path.display().to_string();
    let env = move |name: &str| (name == "AURORA_NEW_IDENTITY_KEY_FILE").then(|| file.clone());
    load_key(NAME, &env)
}

/// Создаёт файл ключа: только новый файл, на Unix — с правами 0600 с момента создания.
fn write_new_key(path: &Path, key: &IdentitySigningKey) -> Result<(), CliError> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let failure = |e: std::io::Error| {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            CliError::Refused(format!(
                "{}: файл уже существует, ключ не перезаписан",
                path.display()
            ))
        } else {
            CliError::Other(format!("{}: {e}", path.display()))
        }
    };
    let mut file = options.open(path).map_err(failure)?;
    file.write_all(key.to_secret_file().as_bytes())
        .and_then(|()| file.sync_all())
        .map_err(failure)
}

/// Конфигурация ядра окружения из `AURORA_ENV` и `AURORA_CONFIG_DIR`.
pub(crate) fn load_config(env: &dyn Fn(&str) -> Option<String>) -> Result<CoreConfig, CliError> {
    let environment = Environment::from_env_value(env(ENV_VAR_ENVIRONMENT).as_deref())
        .map_err(|e| CliError::Config(e.to_string()))?;
    let dir = env(ENV_VAR_CONFIG_DIR).unwrap_or_else(|| DEFAULT_CONFIG_DIR.to_owned());
    config::load_from_dir(Path::new(&dir), environment).map_err(|e| CliError::Config(e.to_string()))
}

pub(crate) async fn connect(env: &dyn Fn(&str) -> Option<String>) -> Result<Database, CliError> {
    connect_with(&load_config(env)?, env).await
}

/// Подключение к базе по уже загруженной конфигурации.
pub(crate) async fn connect_with(
    config: &CoreConfig,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<Database, CliError> {
    let node = env(admin::ENV_NODE).unwrap_or_else(|| storage::DEFAULT_NODE.to_owned());
    let settings = StorageSettings::from_config(config, &node)
        .map_err(|e| CliError::Config(e.to_string()))?
        .ok_or_else(|| {
            CliError::Config("база данных отключена (database.enabled = false)".into())
        })?;
    let password =
        secret::load(storage::ENV_DB_PASSWORD, env).map_err(|e| CliError::Config(e.to_string()))?;
    let db = Database::connect_with_retry(
        settings.options(),
        password.expose(),
        settings.connect_timeout(),
    )
    .await
    .map_err(|e| storage_failure(&e))?;
    if let Err(e) = schema::verify(&db).await {
        db.close().await;
        return Err(match e {
            StorageError::Schema(SchemaError::NotInitialized) => CliError::Config(
                "схема базы не создана: владелец применяет миграции командой `aurora-backup migrate`"
                    .into(),
            ),
            other => storage_failure(&other),
        });
    }
    Ok(db)
}

/// Выполняет команду. `env` — источник переменных окружения.
///
/// # Errors
/// [`CliError`] с кодом выхода.
pub async fn execute(
    command: Command,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<Value, CliError> {
    if let Command::Keygen(path) = &command {
        let key = IdentitySigningKey::generate().map_err(|e| CliError::Other(e.to_string()))?;
        write_new_key(path, &key)?;
        return Ok(json!({
            "file": path.display().to_string(),
            "public_key": key.public_key().to_base64(),
        }));
    }
    // Ключи читаются до подключения: ошибка секрета не должна зависеть от доступности базы.
    let key = match &command {
        Command::Init(_) | Command::Verify | Command::RotateKey(..) => {
            Some(load_key(ENV_IDENTITY_KEY, env)?)
        }
        Command::Show | Command::Keygen(_) => None,
    };
    let new_key = match &command {
        Command::RotateKey(path, _) => Some(load_key_file(path)?),
        _ => None,
    };
    let db = connect(env).await?;
    let result = run_with_db(&db, command, key.as_ref(), new_key.as_ref()).await;
    db.close().await;
    result
}

async fn run_with_db(
    db: &Database,
    command: Command,
    key: Option<&IdentitySigningKey>,
    new_key: Option<&IdentitySigningKey>,
) -> Result<Value, CliError> {
    let missing = || CliError::Other("ключ не загружен".into());
    match command {
        Command::Keygen(_) => Err(CliError::Other("keygen не требует базы".into())),
        Command::Init(reason) => {
            let identity = aurora_identity::create(db, key.ok_or_else(missing)?, reason)
                .await
                .map_err(identity_failure)?;
            Ok(json!({ "created": describe(&identity) }))
        }
        Command::Show => match aurora_identity::load(db).await {
            Ok(Some(identity)) => Ok(describe(&identity)),
            Ok(None) => Err(identity_failure(IdentityError::NotCreated)),
            Err(e) => Err(identity_failure(e)),
        },
        Command::Verify => {
            let identity = aurora_identity::load(db)
                .await
                .map_err(identity_failure)?
                .ok_or_else(|| identity_failure(IdentityError::NotCreated))?;
            identity
                .check_key(key.ok_or_else(missing)?)
                .map_err(|e| identity_failure(e.into()))?;
            Ok(json!({ "status": "ok", "identity": describe(&identity) }))
        }
        Command::RotateKey(_, reason) => {
            let identity = aurora_identity::rotate_key(
                db,
                key.ok_or_else(missing)?,
                new_key.ok_or_else(missing)?,
                reason,
            )
            .await
            .map_err(identity_failure)?;
            Ok(json!({
                "rotated": describe(&identity),
                "next_step": "замените секрет ядра AURORA_IDENTITY_KEY новым ключом и перезапустите ядро",
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn commands_are_parsed() {
        assert_eq!(
            parse(&args(&["keygen", "/k"])).unwrap(),
            Command::Keygen("/k".into())
        );
        assert_eq!(parse(&args(&["init"])).unwrap(), Command::Init(None));
        assert_eq!(
            parse(&args(&["init", "--reason", "первый запуск"])).unwrap(),
            Command::Init(Some(Reason::new("первый запуск").unwrap()))
        );
        assert_eq!(parse(&args(&["show"])).unwrap(), Command::Show);
        assert_eq!(parse(&args(&["verify"])).unwrap(), Command::Verify);
        assert!(matches!(
            parse(&args(&["rotate-key", "/new", "--reason", "плановая"])).unwrap(),
            Command::RotateKey(p, Some(_)) if p == Path::new("/new")
        ));
        for bad in [
            &[][..],
            &["keygen"][..],
            &["init", "--reason"][..],
            &["init", "--reason", ""][..],
            &["init", "extra"][..],
            &["show", "x"][..],
            &["rotate-key"][..],
            &["rotate-key", "--reason", "x"][..],
            &["delete"][..],
        ] {
            let error = parse(&args(bad)).unwrap_err();
            assert_eq!(error.exit_code(), 2, "{bad:?}");
        }
    }

    #[test]
    fn keygen_never_overwrites_and_restricts_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("identity_key");
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let no_env = |_: &str| None;
        let created = runtime
            .block_on(execute(Command::Keygen(path.clone()), &no_env))
            .unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let key = IdentitySigningKey::from_secret_file(&text).unwrap();
        assert_eq!(created["public_key"], key.public_key().to_base64());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let again = runtime
            .block_on(execute(Command::Keygen(path.clone()), &no_env))
            .unwrap_err();
        assert_eq!(again.exit_code(), 1);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
    }

    #[test]
    fn missing_key_secret_is_a_configuration_error() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let no_env = |_: &str| None;
        for command in [Command::Init(None), Command::Verify] {
            let error = runtime.block_on(execute(command, &no_env)).unwrap_err();
            assert_eq!(error.exit_code(), 78, "{error}");
        }
    }
}
