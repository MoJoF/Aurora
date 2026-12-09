//! Команды владельца `aurora personality …` (`PERSONALITY_V1.md` §9).
//!
//! Выполняются владельцем на сервере в контейнере ядра: с ролью базы ядра и ключом Авроры из секрета ядра.
//! Результат — JSON в stdout, ошибка — текст в stderr и код выхода, как у `aurora identity …`.

use std::io::Read as _;
use std::path::{Path, PathBuf};

use aurora_identity::{IdentityError, Reason};
use aurora_personality::event::Payload;
use aurora_personality::{
    Change, InitialProfile, Initiator, Kind, PersonalityError, VerifiedPersonality,
};
use aurora_storage::{Database, StorageError};
use serde_json::{Value, json};

use crate::identity::ENV_IDENTITY_KEY;
use crate::identity_admin::{CliError, connect, load_key, reason_option, storage_failure};

/// Справка по командам.
pub const USAGE: &str = "\
использование: aurora personality <команда>
  init [--profile <файл>] [--reason <текст>]  создать начальный профиль (один раз); без --profile —
                                             профиль, утверждённый владельцем (встроен в программу)
  show                                       показать текущий профиль (с проверкой истории)
  history [--limit <n>]                      показать историю изменений (последние n событий)
  verify                                     проверить историю и соответствие ключа из секрета
  change <файл|-> --reason <текст>           внести изменение от имени владельца (JSON; `-` — stdin)";

/// Наибольший размер файла профиля или изменения, байт.
const MAX_INPUT_LEN: u64 = 64 * 1024;

/// Команда.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Init {
        profile: Option<PathBuf>,
        reason: Option<Reason>,
    },
    Show,
    History {
        limit: Option<usize>,
    },
    Verify,
    Change {
        source: PathBuf,
        reason: Reason,
    },
}

fn usage(message: &str) -> CliError {
    CliError::Usage(format!("{message}\n{USAGE}"))
}

/// Разбирает аргументы после `personality`.
///
/// # Errors
/// [`CliError::Usage`].
pub fn parse(args: &[String]) -> Result<Command, CliError> {
    match args {
        [cmd, rest @ ..] if cmd == "init" => match rest {
            [flag, path, more @ ..] if flag == "--profile" => Ok(Command::Init {
                profile: Some(PathBuf::from(path)),
                reason: reason_option(more)?,
            }),
            _ => Ok(Command::Init {
                profile: None,
                reason: reason_option(rest)?,
            }),
        },
        [cmd] if cmd == "show" => Ok(Command::Show),
        [cmd] if cmd == "history" => Ok(Command::History { limit: None }),
        [cmd, flag, n] if cmd == "history" && flag == "--limit" => {
            let limit = n
                .parse::<usize>()
                .ok()
                .filter(|n| *n > 0)
                .ok_or_else(|| usage("--limit: положительное целое число"))?;
            Ok(Command::History { limit: Some(limit) })
        }
        [cmd] if cmd == "verify" => Ok(Command::Verify),
        [cmd, source, rest @ ..] if cmd == "change" && !source.starts_with("--") => {
            let reason = reason_option(rest)?
                .ok_or_else(|| usage("change: основание (--reason) обязательно"))?;
            Ok(Command::Change {
                source: PathBuf::from(source),
                reason,
            })
        }
        [] => Err(usage("не указана команда")),
        _ => Err(usage("неизвестная команда или аргументы")),
    }
}

pub(crate) fn personality_failure(error: PersonalityError) -> CliError {
    match error {
        PersonalityError::Storage(e) | PersonalityError::Identity(IdentityError::Storage(e)) => {
            match e {
                StorageError::Conflict(_) | StorageError::Concurrency(_) => CliError::Refused(
                    format!("{e}: личность изменена одновременно, повторите команду"),
                ),
                other => storage_failure(&other),
            }
        }
        PersonalityError::Internal(_) | PersonalityError::Identity(IdentityError::Internal(_)) => {
            CliError::Other(error.to_string())
        }
        _ => CliError::Refused(error.to_string()),
    }
}

/// Читает входные данные команды: файл или stdin (`-`), не больше 64 КиБ.
pub(crate) fn read_input(source: &Path, what: &str) -> Result<String, CliError> {
    let mut text = String::new();
    let result = if source == Path::new("-") {
        std::io::stdin()
            .take(MAX_INPUT_LEN + 1)
            .read_to_string(&mut text)
    } else {
        std::fs::File::open(source)
            .and_then(|f| f.take(MAX_INPUT_LEN + 1).read_to_string(&mut text))
    };
    result.map_err(|e| CliError::Refused(format!("{what} {}: {e}", source.display())))?;
    if text.len() as u64 > MAX_INPUT_LEN {
        return Err(CliError::Refused(format!(
            "{what} {}: больше {MAX_INPUT_LEN} байт",
            source.display()
        )));
    }
    Ok(text)
}

/// Описание личности для вывода.
fn describe(personality: &VerifiedPersonality) -> Value {
    let mut by_kind = serde_json::Map::new();
    for kind in Kind::ALL {
        let elements: Vec<_> = personality
            .profile
            .elements()
            .filter(|e| e.kind() == kind)
            .collect();
        by_kind.insert(kind.as_str().to_owned(), json!(elements));
    }
    json!({
        "aurora_id": personality.aurora_id,
        "profile_version": personality.profile_version,
        "created_at_ms": personality.created_at_ms,
        "last_event_at_ms": personality.last_event_at_ms,
        "head_hash": aurora_identity::event::hex(&personality.head.hash),
        "profile": by_kind,
    })
}

/// Событие истории для вывода. Начальный профиль сокращается до числа элементов (полностью — `show`).
fn describe_event(payload: &Payload) -> Value {
    let change = match &payload.change {
        Change::ProfileCreated { elements } => {
            json!({ "type": "profile.created", "elements": elements.len() })
        }
        other => json!(other),
    };
    json!({
        "seq": payload.seq,
        "recorded_at_ms": payload.recorded_at_ms,
        "initiator": payload.initiator,
        "key_version": payload.key_version,
        "reason": payload.reason,
        "change": change,
    })
}

/// Выполняет команду. `env` — источник переменных окружения.
///
/// # Errors
/// [`CliError`] с кодом выхода.
pub async fn execute(
    command: Command,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<Value, CliError> {
    // Ключ и входные данные читаются до подключения: их ошибки не должны зависеть от доступности базы.
    let key = match &command {
        Command::Init { .. } | Command::Verify | Command::Change { .. } => {
            Some(load_key(ENV_IDENTITY_KEY, env)?)
        }
        Command::Show | Command::History { .. } => None,
    };
    let input = match &command {
        Command::Init {
            profile: Some(path),
            ..
        } => Some(read_input(path, "файл профиля")?),
        Command::Change { source, .. } => Some(read_input(source, "изменение")?),
        _ => None,
    };
    let db = connect(env).await?;
    let result = run_with_db(&db, command, key.as_ref(), input.as_deref()).await;
    db.close().await;
    result
}

async fn loaded(db: &Database) -> Result<VerifiedPersonality, CliError> {
    aurora_personality::load(db)
        .await
        .map_err(personality_failure)?
        .personality
        .ok_or_else(|| personality_failure(PersonalityError::NotCreated))
}

async fn run_with_db(
    db: &Database,
    command: Command,
    key: Option<&aurora_identity::IdentitySigningKey>,
    input: Option<&str>,
) -> Result<Value, CliError> {
    let missing = || CliError::Other("ключ не загружен".into());
    match command {
        Command::Init { profile, reason } => {
            let parsed = match (&profile, input) {
                (Some(_), Some(text)) => InitialProfile::parse(text),
                _ => InitialProfile::builtin(),
            }
            .map_err(|e| CliError::Refused(format!("файл профиля: {e}")))?;
            let created = aurora_personality::create(db, key.ok_or_else(missing)?, parsed, reason)
                .await
                .map_err(personality_failure)?;
            Ok(json!({ "created": describe(&created) }))
        }
        Command::Show => Ok(describe(&loaded(db).await?)),
        Command::History { limit } => {
            let personality = loaded(db).await?;
            let skip = limit.map_or(0, |n| personality.history.len().saturating_sub(n));
            let events: Vec<Value> = personality
                .history
                .iter()
                .skip(skip)
                .map(describe_event)
                .collect();
            Ok(json!({
                "profile_version": personality.profile_version,
                "events": events,
            }))
        }
        Command::Verify => {
            let loaded = aurora_personality::load(db)
                .await
                .map_err(personality_failure)?;
            loaded
                .identity
                .check_key(key.ok_or_else(missing)?)
                .map_err(|e| personality_failure(e.into()))?;
            let personality = loaded
                .personality
                .ok_or_else(|| personality_failure(PersonalityError::NotCreated))?;
            Ok(json!({
                "status": "ok",
                "aurora_id": personality.aurora_id,
                "profile_version": personality.profile_version,
                "events": personality.history.len(),
                "head_hash": aurora_identity::event::hex(&personality.head.hash),
            }))
        }
        Command::Change { reason, .. } => {
            let change: Change = serde_json::from_str(input.unwrap_or_default())
                .map_err(|e| CliError::Refused(format!("изменение: {e}")))?;
            let updated = aurora_personality::change(
                db,
                key.ok_or_else(missing)?,
                Initiator::OwnerConsole,
                change,
                reason,
            )
            .await
            .map_err(personality_failure)?;
            Ok(json!({
                "profile_version": updated.profile_version,
                "event": updated.history.last().map(describe_event),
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
            parse(&args(&["init"])).unwrap(),
            Command::Init {
                profile: None,
                reason: None
            }
        );
        assert_eq!(
            parse(&args(&[
                "init",
                "--profile",
                "/p.json",
                "--reason",
                "старт"
            ]))
            .unwrap(),
            Command::Init {
                profile: Some("/p.json".into()),
                reason: Some(Reason::new("старт").unwrap())
            }
        );
        assert_eq!(parse(&args(&["show"])).unwrap(), Command::Show);
        assert_eq!(
            parse(&args(&["history", "--limit", "5"])).unwrap(),
            Command::History { limit: Some(5) }
        );
        assert_eq!(parse(&args(&["verify"])).unwrap(), Command::Verify);
        assert!(matches!(
            parse(&args(&["change", "-", "--reason", "уточнение"])).unwrap(),
            Command::Change { source, .. } if source == Path::new("-")
        ));
        for bad in [
            &[][..],
            &["init", "--profile"][..],
            &["init", "extra"][..],
            &["history", "--limit", "0"][..],
            &["history", "--limit", "x"][..],
            &["change", "/c.json"][..],
            &["change", "--reason", "x"][..],
            &["delete"][..],
        ] {
            let error = parse(&args(bad)).unwrap_err();
            assert_eq!(error.exit_code(), 2, "{bad:?}");
        }
    }

    #[test]
    fn missing_key_secret_is_a_configuration_error() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let no_env = |_: &str| None;
        for command in [
            Command::Init {
                profile: None,
                reason: None,
            },
            Command::Verify,
        ] {
            let error = runtime.block_on(execute(command, &no_env)).unwrap_err();
            assert_eq!(error.exit_code(), 78, "{error}");
        }
    }

    #[test]
    fn oversized_or_missing_input_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let big = dir.path().join("big.json");
        std::fs::write(
            &big,
            vec![b' '; usize::try_from(MAX_INPUT_LEN).unwrap() + 1],
        )
        .unwrap();
        assert_eq!(read_input(&big, "изменение").unwrap_err().exit_code(), 1);
        let missing = dir.path().join("missing.json");
        assert_eq!(
            read_input(&missing, "изменение").unwrap_err().exit_code(),
            1
        );
    }
}
