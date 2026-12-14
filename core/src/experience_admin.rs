//! Команды владельца `aurora experience …` (`KNOWLEDGE_V1.md` §11.2).
//!
//! Опыт — записи о собственной деятельности: ситуация, действие, исход, вывод и применимость. Выполняются
//! владельцем в контейнере ядра; инициатор — `owner-console`.

use std::path::PathBuf;

use aurora_identity::{IdentitySigningKey, Reason};
use aurora_knowledge::{Action, Experience, Initiator, NewExperience, Outcome, Subject, Written};
use aurora_memory::time::format_utc;
use aurora_storage::knowledge::ExperienceQuery;
use aurora_storage::{Database, Uuid};
use serde_json::{Value, json};

use crate::identity::ENV_IDENTITY_KEY;
use crate::identity_admin::{CliError, connect, load_key, reason_option};
use crate::knowledge_admin::knowledge_failure;
use crate::personality_admin::read_input;

/// Справка по командам.
pub const USAGE: &str = "\
использование: aurora experience <команда>
  add <файл|-> [--reason <текст>]        записать опыт (JSON; `-` — stdin)
  show <id>                              запись опыта
  search [<запрос>] [--outcome <исход>] [--applies-to <ключ>] [--all] [--limit <n>]
                                         найти опыт (--all — и архивный)
  archive|restore|erase <id> --reason <текст>
                                         изменить состояние (erase — необратимо)
исходы: success, failure, partial";

/// Число результатов поиска по умолчанию.
const DEFAULT_LIMIT: i64 = 20;

/// Команда.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Add {
        source: PathBuf,
        reason: Option<Reason>,
    },
    Show(Uuid),
    Search(ExperienceQuery),
    Lifecycle {
        action: Action,
        id: Uuid,
        reason: Reason,
    },
}

fn usage(message: &str) -> CliError {
    CliError::Usage(format!("{message}\n{USAGE}"))
}

fn id(text: &str) -> Result<Uuid, CliError> {
    Uuid::parse_str(text)
        .map_err(|_| usage(&format!("`{text}`: ожидается идентификатор записи опыта")))
}

fn positive(text: &str, flag: &str) -> Result<usize, CliError> {
    text.parse::<usize>()
        .ok()
        .filter(|n| *n > 0)
        .ok_or_else(|| usage(&format!("{flag}: положительное целое число")))
}

fn lifecycle_action(name: &str) -> Option<Action> {
    match name {
        "archive" => Some(Action::Archive),
        "restore" => Some(Action::Restore),
        "erase" => Some(Action::Erase),
        _ => None,
    }
}

fn parse_search(args: &[String]) -> Result<ExperienceQuery, CliError> {
    let mut query = ExperienceQuery {
        limit: DEFAULT_LIMIT,
        ..ExperienceQuery::default()
    };
    let mut words = Vec::new();
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        let mut value = |flag: &str| {
            rest.next()
                .cloned()
                .ok_or_else(|| usage(&format!("{flag}: нужно значение")))
        };
        match arg.as_str() {
            "--all" => query.include_inactive = true,
            "--outcome" => {
                let outcome = value("--outcome")?;
                Outcome::parse(&outcome).map_err(|e| usage(&format!("--outcome: {e}")))?;
                query.outcome = Some(outcome);
            }
            "--applies-to" => query.applies_to = Some(value("--applies-to")?),
            "--limit" => {
                let n = positive(&value("--limit")?, "--limit")?;
                query.limit = i64::try_from(n)
                    .ok()
                    .filter(|n| *n <= aurora_storage::knowledge::MAX_SEARCH_RESULTS)
                    .ok_or_else(|| {
                        usage(&format!(
                            "--limit: не больше {}",
                            aurora_storage::knowledge::MAX_SEARCH_RESULTS
                        ))
                    })?;
            }
            flag if flag.starts_with("--") => {
                return Err(usage(&format!("{flag}: неизвестный флаг")));
            }
            word => words.push(word.to_owned()),
        }
    }
    if !words.is_empty() {
        query.text = Some(words.join(" "));
    }
    Ok(query)
}

/// Разбирает аргументы после `experience`.
///
/// # Errors
/// [`CliError::Usage`].
pub fn parse(args: &[String]) -> Result<Command, CliError> {
    let Some((command, rest)) = args.split_first() else {
        return Err(usage("не указана команда"));
    };
    match command.as_str() {
        "add" => {
            let Some((path, tail)) = rest.split_first() else {
                return Err(usage("add: нужен файл или `-`"));
            };
            Ok(Command::Add {
                source: PathBuf::from(path),
                reason: reason_option(tail)?,
            })
        }
        "show" => match rest {
            [record] => Ok(Command::Show(id(record)?)),
            _ => Err(usage("show: нужен идентификатор")),
        },
        "search" => Ok(Command::Search(parse_search(rest)?)),
        action if lifecycle_action(action).is_some() => match rest {
            [record, tail @ ..] => {
                let reason = reason_option(tail)?
                    .ok_or_else(|| usage(&format!("{action}: основание (--reason) обязательно")))?;
                Ok(Command::Lifecycle {
                    action: lifecycle_action(action).unwrap_or(Action::Archive),
                    id: id(record)?,
                    reason,
                })
            }
            _ => Err(usage(&format!("{action}: нужен идентификатор"))),
        },
        _ => Err(usage("неизвестная команда или аргументы")),
    }
}

fn describe(experience: &Experience) -> Value {
    let meta = &experience.meta;
    let content = experience.content.as_ref().map(|c| {
        json!({
            "situation": c.situation,
            "action": c.action,
            "lesson": c.lesson,
            "applies_to": c.applies_to,
            "domain": c.domain,
        })
    });
    json!({
        "id": meta.experience_id,
        "outcome": meta.outcome,
        "status": experience.status,
        "source": meta.source,
        "basis": meta.basis,
        "confidence": meta.confidence,
        "sensitivity": meta.sensitivity,
        "memory_refs": meta.memory_refs,
        "created_at": format_utc(experience.created_at_ms),
        "content": content,
    })
}

fn describe_written(written: &Written) -> Value {
    json!({ "seq": written.seq, "id": written.id })
}

/// Выполняет команду. `env` — источник переменных окружения.
///
/// # Errors
/// [`CliError`] с кодом выхода.
pub async fn execute(
    command: Command,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<Value, CliError> {
    let key = match &command {
        Command::Add { .. } | Command::Lifecycle { .. } => Some(load_key(ENV_IDENTITY_KEY, env)?),
        _ => None,
    };
    let input = match &command {
        Command::Add { source, .. } => Some(read_input(source, "опыт")?),
        _ => None,
    };
    let db = connect(env).await?;
    let result = run_with_db(&db, command, key.as_ref(), input.as_deref()).await;
    db.close().await;
    result
}

async fn run_with_db(
    db: &Database,
    command: Command,
    key: Option<&IdentitySigningKey>,
    input: Option<&str>,
) -> Result<Value, CliError> {
    let key = || key.ok_or_else(|| CliError::Other("ключ не загружен".into()));
    match command {
        Command::Add { reason, .. } => {
            let new: NewExperience = serde_json::from_str(input.unwrap_or_default())
                .map_err(|e| CliError::Refused(format!("опыт: {e}")))?;
            let written =
                aurora_knowledge::add_experience(db, key()?, Initiator::OwnerConsole, new, reason)
                    .await
                    .map_err(knowledge_failure)?;
            Ok(describe_written(&written))
        }
        Command::Show(experience_id) => {
            let state = aurora_knowledge::current_state(db)
                .await
                .map_err(knowledge_failure)?;
            let experience = state
                .experience(experience_id)
                .ok_or_else(|| CliError::Refused(format!("записи опыта {experience_id} нет")))?;
            Ok(json!({ "experience": describe(experience) }))
        }
        Command::Search(query) => {
            let experiences = aurora_knowledge::search_experiences(db, &query)
                .await
                .map_err(knowledge_failure)?;
            Ok(json!({
                "count": experiences.len(),
                "experiences": experiences.iter().map(describe).collect::<Vec<_>>(),
            }))
        }
        Command::Lifecycle { action, id, reason } => {
            let written = aurora_knowledge::lifecycle(
                db,
                key()?,
                Initiator::OwnerConsole,
                Subject::Experience(id),
                action,
                reason,
            )
            .await
            .map_err(knowledge_failure)?;
            Ok(describe_written(&written))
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
        let record = "01a25b5a-1736-751d-94c5-1c1c6729a8a1";
        assert!(matches!(
            parse(&args(&["add", "-"])).unwrap(),
            Command::Add { reason: None, .. }
        ));
        assert_eq!(
            parse(&args(&["show", record])).unwrap(),
            Command::Show(Uuid::parse_str(record).unwrap())
        );
        let Command::Search(query) = parse(&args(&[
            "search",
            "сборка",
            "образа",
            "--outcome",
            "failure",
            "--applies-to",
            "build",
            "--all",
            "--limit",
            "7",
        ]))
        .unwrap() else {
            panic!("search");
        };
        assert_eq!(query.text.as_deref(), Some("сборка образа"));
        assert_eq!(query.outcome.as_deref(), Some("failure"));
        assert_eq!(query.applies_to.as_deref(), Some("build"));
        assert!(query.include_inactive);
        assert_eq!(query.limit, 7);
        assert!(matches!(
            parse(&args(&["erase", record, "--reason", "просьба"])).unwrap(),
            Command::Lifecycle {
                action: Action::Erase,
                ..
            }
        ));
        for bad in [
            &[][..],
            &["add"][..],
            &["show"][..],
            &["show", "nope"][..],
            &["search", "--outcome", "dream"][..],
            &["search", "--limit", "101"][..],
            &["erase", record][..],
            &["delete", record][..],
        ] {
            let error = parse(&args(bad)).unwrap_err();
            assert_eq!(error.exit_code(), 2, "{bad:?}");
        }
    }
}
