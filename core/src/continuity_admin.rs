//! Команды владельца `aurora continuity …` (`CONTINUITY_V1.md` §6).
//!
//! Только чтение: ключ Авроры не нужен, роль базы — роль ядра. Результат — JSON в stdout, ошибка — текст в
//! stderr и код выхода, как у `aurora identity …`; `compare` при нарушенной преемственности печатает
//! результат и завершается кодом 1.

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use aurora_identity::IdentityError;
use aurora_memory::time::format_utc;
use aurora_storage::Database;
use serde_json::Value;

use crate::continuity::{self, ContinuityError, Snapshot, Verdict};
use crate::identity_admin::{CliError, connect, storage_failure};
use crate::personality_admin::read_input;

/// Справка по командам.
pub const USAGE: &str = "\
использование: aurora continuity <команда>
  snapshot                 полная проверка идентичности, личности и памяти; снимок преемственности (JSON)
  compare <файл|->         сравнить текущее состояние с сохранённым снимком (`-` — stdin);
                           код 0 — преемственность сохранена, 1 — нарушена";

/// Команда.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Snapshot,
    Compare(PathBuf),
}

fn usage(message: &str) -> CliError {
    CliError::Usage(format!("{message}\n{USAGE}"))
}

/// Разбирает аргументы после `aurora continuity`.
///
/// # Errors
/// [`CliError::Usage`].
pub fn parse(args: &[String]) -> Result<Command, CliError> {
    match args {
        [c] if c == "snapshot" => Ok(Command::Snapshot),
        [c, source] if c == "compare" => Ok(Command::Compare(PathBuf::from(source))),
        [c, ..] if c == "compare" => Err(usage("compare: укажите один файл снимка или `-`")),
        [c, ..] if c == "snapshot" => Err(usage("snapshot: лишние аргументы")),
        _ => Err(usage("неизвестная команда")),
    }
}

fn now_utc() -> String {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
    format_utc(ms)
}

fn failure(error: ContinuityError) -> CliError {
    match error {
        ContinuityError::Storage(e) | ContinuityError::Identity(IdentityError::Storage(e)) => {
            storage_failure(&e)
        }
        ContinuityError::Identity(IdentityError::Internal(e)) => CliError::Other(e),
        other => CliError::Refused(other.to_string()),
    }
}

/// Результат сравнения: при нарушенной преемственности — отказ (код 1) с тем же JSON в тексте ошибки.
#[derive(Debug)]
pub enum Outcome {
    Done(Value),
    Broken(Value),
}

/// Выполняет команду.
///
/// # Errors
/// [`CliError`]: нет идентичности, нарушение целостности, неверный снимок, ошибки базы и конфигурации.
pub async fn execute(
    command: Command,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<Outcome, CliError> {
    // Снимок читается и проверяется до подключения: его ошибки не зависят от доступности базы.
    let saved = match &command {
        Command::Compare(source) => {
            let text = read_input(source, "снимок")?;
            let saved: Snapshot = serde_json::from_str(&text)
                .map_err(|e| CliError::Refused(format!("снимок: {e}")))?;
            continuity::validate(&saved).map_err(|e| CliError::Refused(e.to_string()))?;
            Some(saved)
        }
        Command::Snapshot => None,
    };
    let db = connect(env).await?;
    let result = run_with_db(&db, saved.as_ref()).await;
    db.close().await;
    result
}

async fn run_with_db(db: &Database, saved: Option<&Snapshot>) -> Result<Outcome, CliError> {
    let current = continuity::take(db, now_utc()).await.map_err(failure)?;
    let to_value =
        |v: Result<Value, serde_json::Error>| v.map_err(|e| CliError::Other(e.to_string()));
    let Some(saved) = saved else {
        return Ok(Outcome::Done(to_value(serde_json::to_value(
            &current.snapshot,
        ))?));
    };
    let comparison = continuity::compare(saved, &current);
    let mut value = to_value(serde_json::to_value(&comparison))?;
    value["current"] = to_value(serde_json::to_value(&current.snapshot))?;
    Ok(if comparison.status == Verdict::Broken {
        Outcome::Broken(value)
    } else {
        Outcome::Done(value)
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn commands_are_parsed() {
        assert_eq!(parse(&args(&["snapshot"])).unwrap(), Command::Snapshot);
        assert_eq!(
            parse(&args(&["compare", "-"])).unwrap(),
            Command::Compare(PathBuf::from("-"))
        );
        for bad in [
            &[][..],
            &["compare"][..],
            &["compare", "a", "b"][..],
            &["snapshot", "x"][..],
            &["restore"][..],
        ] {
            assert!(
                matches!(parse(&args(bad)), Err(CliError::Usage(_))),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn a_bad_snapshot_is_refused_before_connecting() {
        let dir = std::env::temp_dir().join(format!("aurora-continuity-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("snapshot.json");
        std::fs::write(&file, r#"{"format":1}"#).unwrap();
        // Окружение без базы: если бы снимок не проверялся до подключения, ошибка была бы о конфигурации.
        let env = |_: &str| None;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let error = runtime
            .block_on(execute(Command::Compare(file.clone()), &env))
            .unwrap_err();
        assert!(
            matches!(&error, CliError::Refused(text) if text.starts_with("снимок:")),
            "{error:?}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
