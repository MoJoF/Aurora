//! Команды владельца `aurora memory …` (`MEMORY_V1.md` §10).
//!
//! Выполняются владельцем на сервере в контейнере ядра: с ролью базы ядра и ключом Авроры из секрета ядра.
//! Инициатор изменений — `owner-console`. Результат — JSON в stdout, ошибка — текст в stderr и код выхода,
//! как у `aurora identity …`.

use std::path::PathBuf;

use aurora_identity::{IdentityError, IdentitySigningKey, Reason};
use aurora_memory::event::Payload;
use aurora_memory::time::{format_utc, parse_utc};
use aurora_memory::{
    Conflict, ConflictCause, Initiator, Kind, Lifecycle, LinkType, Memory, MemoryError, NewMemory,
    State, Written,
};
use aurora_storage::memory::{MAX_SEARCH_RESULTS, SearchQuery};
use aurora_storage::{Database, StorageError, Uuid};
use serde_json::{Value, json};

use crate::identity::ENV_IDENTITY_KEY;
use crate::identity_admin::{CliError, connect, load_key, reason_option, storage_failure};
use crate::personality_admin::read_input;

/// Справка по командам.
pub const USAGE: &str = "\
использование: aurora memory <команда>
  remember <файл|-> [--reason <текст>]          записать воспоминание (JSON; `-` — stdin)
  recall [<запрос>] [--kind <вид>] [--from <дата>] [--to <дата>]
         [--subject <ключ>] [--attribute <ключ>] [--all] [--limit <n>]
                                                найти воспоминания (--all — и неактивные)
  show <id>                                     воспоминание, его связи и события (с проверкой истории)
  related <id> [--depth 1|2]                    связанные воспоминания
  link <откуда> <куда> <тип> --reason <текст>   связать (related-to, follows, caused, part-of,
                                                supports, contradicts, based-on)
  archive|forget|restore <id> --reason <текст>  изменить состояние
  erase <id> --reason <текст>                   стереть содержание (необратимо)
  conflicts                                     противоречия
  history [--limit <n>]                         события истории (последние n)
  verify                                        полная проверка памяти и ключа из секрета
даты: ГГГГ-ММ-ДД или ГГГГ-ММ-ДДTЧЧ:ММ:ССZ (UTC)";

/// Число результатов поиска по умолчанию.
const DEFAULT_LIMIT: i64 = 20;

/// Команда.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Remember {
        source: PathBuf,
        reason: Option<Reason>,
    },
    Recall(SearchQuery),
    Show(Uuid),
    Related {
        id: Uuid,
        depth: u8,
    },
    Link {
        from: Uuid,
        to: Uuid,
        link_type: LinkType,
        reason: Reason,
    },
    Lifecycle {
        action: Lifecycle,
        id: Uuid,
        reason: Reason,
    },
    Conflicts,
    History {
        limit: Option<usize>,
    },
    Verify,
}

fn usage(message: &str) -> CliError {
    CliError::Usage(format!("{message}\n{USAGE}"))
}

fn id(text: &str) -> Result<Uuid, CliError> {
    Uuid::parse_str(text)
        .map_err(|_| usage(&format!("`{text}`: ожидается идентификатор воспоминания")))
}

fn required_reason(rest: &[String], command: &str) -> Result<Reason, CliError> {
    reason_option(rest)?
        .ok_or_else(|| usage(&format!("{command}: основание (--reason) обязательно")))
}

fn positive(text: &str, flag: &str) -> Result<usize, CliError> {
    text.parse::<usize>()
        .ok()
        .filter(|n| *n > 0)
        .ok_or_else(|| usage(&format!("{flag}: положительное целое число")))
}

fn parse_recall(args: &[String]) -> Result<SearchQuery, CliError> {
    let mut query = SearchQuery {
        limit: DEFAULT_LIMIT,
        ..SearchQuery::default()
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
            "--kind" => {
                let kind = value("--kind")?;
                Kind::parse(&kind).map_err(|e| usage(&format!("--kind: {e}")))?;
                query.kind = Some(kind);
            }
            "--from" | "--to" => {
                let flag = arg.clone();
                let ms = parse_utc(&value(&flag)?).map_err(|e| usage(&e))?;
                if flag == "--from" {
                    query.from_ms = Some(ms);
                } else {
                    query.to_ms = Some(ms);
                }
            }
            "--subject" => query.subject = Some(value("--subject")?),
            "--attribute" => query.attribute = Some(value("--attribute")?),
            "--limit" => {
                let n = positive(&value("--limit")?, "--limit")?;
                query.limit = i64::try_from(n)
                    .ok()
                    .filter(|n| *n <= MAX_SEARCH_RESULTS)
                    .ok_or_else(|| usage(&format!("--limit: не больше {MAX_SEARCH_RESULTS}")))?;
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

/// Разбирает аргументы после `memory`.
///
/// # Errors
/// [`CliError::Usage`].
pub fn parse(args: &[String]) -> Result<Command, CliError> {
    let lifecycle = |name: &str| match name {
        "archive" => Some(Lifecycle::Archive),
        "forget" => Some(Lifecycle::Forget),
        "restore" => Some(Lifecycle::Restore),
        "erase" => Some(Lifecycle::Erase),
        _ => None,
    };
    match args {
        [cmd, source, rest @ ..] if cmd == "remember" && !source.starts_with("--") => {
            Ok(Command::Remember {
                source: PathBuf::from(source),
                reason: reason_option(rest)?,
            })
        }
        [cmd, rest @ ..] if cmd == "recall" => Ok(Command::Recall(parse_recall(rest)?)),
        [cmd, record] if cmd == "show" => Ok(Command::Show(id(record)?)),
        [cmd, record, rest @ ..] if cmd == "related" => {
            let depth = match rest {
                [] => 1,
                [flag, d] if flag == "--depth" && (d == "1" || d == "2") => {
                    if d == "1" {
                        1
                    } else {
                        2
                    }
                }
                _ => return Err(usage("related: --depth 1 или 2")),
            };
            Ok(Command::Related {
                id: id(record)?,
                depth,
            })
        }
        [cmd, from, to, kind, rest @ ..] if cmd == "link" => Ok(Command::Link {
            from: id(from)?,
            to: id(to)?,
            link_type: LinkType::parse(kind).map_err(|e| usage(&format!("тип связи {e}")))?,
            reason: required_reason(rest, "link")?,
        }),
        [cmd, record, rest @ ..] if lifecycle(cmd).is_some() => Ok(Command::Lifecycle {
            action: lifecycle(cmd).unwrap_or(Lifecycle::Archive),
            id: id(record)?,
            reason: required_reason(rest, cmd)?,
        }),
        [cmd] if cmd == "conflicts" => Ok(Command::Conflicts),
        [cmd] if cmd == "history" => Ok(Command::History { limit: None }),
        [cmd, flag, n] if cmd == "history" && flag == "--limit" => Ok(Command::History {
            limit: Some(positive(n, "--limit")?),
        }),
        [cmd] if cmd == "verify" => Ok(Command::Verify),
        [] => Err(usage("не указана команда")),
        _ => Err(usage("неизвестная команда или аргументы")),
    }
}

pub(crate) fn memory_failure(error: MemoryError) -> CliError {
    match error {
        MemoryError::Storage(e) | MemoryError::Identity(IdentityError::Storage(e)) => match e {
            StorageError::Conflict(_) | StorageError::Concurrency(_) => CliError::Refused(format!(
                "{e}: память изменена одновременно, повторите команду"
            )),
            other => storage_failure(&other),
        },
        MemoryError::Internal(_) | MemoryError::Identity(IdentityError::Internal(_)) => {
            CliError::Other(error.to_string())
        }
        _ => CliError::Refused(error.to_string()),
    }
}

/// Воспоминание для вывода.
fn describe(memory: &Memory) -> Value {
    let meta = &memory.meta;
    let content = memory.content.as_ref().map(|c| {
        json!({
            "summary": c.summary,
            "details": c.details,
            "subject": c.subject,
            "attribute": c.attribute,
            "value": c.value,
            "participants": c.participants,
            "source_ref": c.source_ref,
        })
    });
    json!({
        "id": meta.record_id,
        "kind": meta.kind,
        "status": memory.status,
        "source": meta.source,
        "basis": meta.basis,
        "confidence": meta.confidence,
        "importance": meta.importance,
        "sensitivity": meta.sensitivity,
        "occurred_at": meta.occurred_at_ms.map(format_utc),
        "ended_at": meta.ended_at_ms.map(format_utc),
        "recorded_at": format_utc(memory.recorded_at_ms),
        "supersedes": meta.supersedes,
        "sources": meta.sources,
        "content": content,
    })
}

fn describe_conflict(conflict: &Conflict) -> Value {
    let cause = match &conflict.cause {
        ConflictCause::Property { subject, attribute } => {
            json!({ "property": format!("{subject}.{attribute}") })
        }
        ConflictCause::Link(link) => json!({ "link": link }),
    };
    json!({ "first": conflict.first, "second": conflict.second, "cause": cause })
}

fn describe_event(payload: &Payload) -> Value {
    json!({
        "seq": payload.seq,
        "recorded_at": format_utc(payload.recorded_at_ms),
        "initiator": payload.initiator,
        "key_version": payload.key_version,
        "reason": payload.reason,
        "change": payload.change,
    })
}

fn describe_written(written: &Written) -> Value {
    json!({
        "seq": written.seq,
        "id": written.record_id,
        "conflicts": written.conflicts.iter().map(describe_conflict).collect::<Vec<_>>(),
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
        Command::Remember { .. }
        | Command::Link { .. }
        | Command::Lifecycle { .. }
        | Command::Verify => Some(load_key(ENV_IDENTITY_KEY, env)?),
        _ => None,
    };
    let input = match &command {
        Command::Remember { source, .. } => Some(read_input(source, "воспоминание")?),
        _ => None,
    };
    let db = connect(env).await?;
    let result = run_with_db(&db, command, key.as_ref(), input.as_deref()).await;
    db.close().await;
    result
}

fn found(state: &State, id: Uuid) -> Result<&Memory, CliError> {
    state
        .get(id)
        .ok_or_else(|| CliError::Refused(format!("воспоминания {id} нет")))
}

async fn run_with_db(
    db: &Database,
    command: Command,
    key: Option<&IdentitySigningKey>,
    input: Option<&str>,
) -> Result<Value, CliError> {
    let key = || key.ok_or_else(|| CliError::Other("ключ не загружен".into()));
    match command {
        Command::Remember { reason, .. } => {
            let new: NewMemory = serde_json::from_str(input.unwrap_or_default())
                .map_err(|e| CliError::Refused(format!("воспоминание: {e}")))?;
            let written = aurora_memory::remember(db, key()?, Initiator::OwnerConsole, new, reason)
                .await
                .map_err(memory_failure)?;
            Ok(describe_written(&written))
        }
        Command::Recall(query) => {
            let memories = aurora_memory::search(db, &query)
                .await
                .map_err(memory_failure)?;
            Ok(json!({
                "count": memories.len(),
                "memories": memories.iter().map(describe).collect::<Vec<_>>(),
            }))
        }
        Command::Show(id) => {
            let loaded = aurora_memory::load(db).await.map_err(memory_failure)?;
            let state = &loaded.memory.state;
            let memory = found(state, id)?;
            let links: Vec<Value> = state
                .links()
                .filter(|l| l.link.from == id || l.link.to == id)
                .map(|l| json!(l.link))
                .collect();
            let events: Vec<Value> = loaded
                .memory
                .history
                .iter()
                .filter(|p| p.change.records().contains(&id))
                .map(describe_event)
                .collect();
            Ok(json!({ "memory": describe(memory), "links": links, "events": events }))
        }
        Command::Related { id, depth } => {
            let state = aurora_memory::current_state(db)
                .await
                .map_err(memory_failure)?;
            found(&state, id)?;
            let related: Vec<Value> = state
                .related(id, depth)
                .into_iter()
                .filter_map(|(other, level)| {
                    state
                        .get(other)
                        .map(|m| json!({ "depth": level, "memory": describe(m) }))
                })
                .collect();
            Ok(json!({ "id": id, "related": related }))
        }
        Command::Link {
            from,
            to,
            link_type,
            reason,
        } => {
            let written = aurora_memory::link(
                db,
                key()?,
                Initiator::OwnerConsole,
                from,
                to,
                link_type,
                reason,
            )
            .await
            .map_err(memory_failure)?;
            Ok(describe_written(&written))
        }
        Command::Lifecycle { action, id, reason } => {
            let written =
                aurora_memory::lifecycle(db, key()?, Initiator::OwnerConsole, action, id, reason)
                    .await
                    .map_err(memory_failure)?;
            let mut out = describe_written(&written);
            if action == Lifecycle::Erase {
                // Отчёт об удалении (`AUDIT_AND_PRIVACY.md` §16.6).
                out["erased"] = json!({
                    "id": id,
                    "removed": ["содержание", "поисковый индекс", "ключ дубликата"],
                    "kept": ["сведения о записи", "хеш содержания", "связи", "событие с основанием"],
                    "backups": "содержание остаётся в резервных копиях, созданных до стирания, \
                                пока их не удалит политика хранения aurora-backup",
                });
            }
            Ok(out)
        }
        Command::Conflicts => {
            let state = aurora_memory::current_state(db)
                .await
                .map_err(memory_failure)?;
            let conflicts = state.conflicts();
            Ok(json!({
                "count": conflicts.len(),
                "conflicts": conflicts.iter().map(|c| {
                    let mut v = describe_conflict(c);
                    v["memories"] = json!([c.first, c.second]
                        .iter()
                        .filter_map(|id| state.get(*id).map(describe))
                        .collect::<Vec<_>>());
                    v
                }).collect::<Vec<_>>(),
            }))
        }
        Command::History { limit } => {
            let loaded = aurora_memory::load(db).await.map_err(memory_failure)?;
            let history = &loaded.memory.history;
            let skip = limit.map_or(0, |n| history.len().saturating_sub(n));
            Ok(json!({
                "events": history.iter().skip(skip).map(describe_event).collect::<Vec<_>>(),
            }))
        }
        Command::Verify => {
            let loaded = aurora_memory::load(db).await.map_err(memory_failure)?;
            loaded
                .identity
                .check_key(key()?)
                .map_err(|e| memory_failure(e.into()))?;
            let memory = loaded.memory;
            let counts: serde_json::Map<String, Value> = memory
                .state
                .counts()
                .into_iter()
                .map(|(status, n)| (status.as_str().to_owned(), json!(n)))
                .collect();
            Ok(json!({
                "status": "ok",
                "aurora_id": memory.aurora_id,
                "events": memory.history.len(),
                "memories": counts,
                "links": memory.state.links().count(),
                "head_hash": memory.head.map(|h| aurora_identity::event::hex(&h.hash)),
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
        let record = "01a25b5a-1736-751d-94c5-1c1c6729a8a1";
        let other = "01a25b5a-1736-751d-94c5-1c1c6729a8a2";
        let id = Uuid::parse_str(record).unwrap();
        assert!(matches!(
            parse(&args(&["remember", "-"])).unwrap(),
            Command::Remember { reason: None, .. }
        ));
        let Command::Recall(query) = parse(&args(&[
            "recall",
            "любимая",
            "музыка",
            "--kind",
            "fact",
            "--from",
            "2026-01-01",
            "--all",
            "--limit",
            "5",
        ]))
        .unwrap() else {
            panic!("recall");
        };
        assert_eq!(query.text.as_deref(), Some("любимая музыка"));
        assert_eq!(query.kind.as_deref(), Some("fact"));
        assert_eq!(query.from_ms, Some(parse_utc("2026-01-01").unwrap()));
        assert!(query.include_inactive);
        assert_eq!(query.limit, 5);
        assert_eq!(
            parse(&args(&["recall"])).unwrap(),
            Command::Recall(SearchQuery {
                limit: DEFAULT_LIMIT,
                ..SearchQuery::default()
            })
        );
        assert_eq!(parse(&args(&["show", record])).unwrap(), Command::Show(id));
        assert_eq!(
            parse(&args(&["related", record, "--depth", "2"])).unwrap(),
            Command::Related { id, depth: 2 }
        );
        assert!(matches!(
            parse(&args(&[
                "link",
                record,
                other,
                "supports",
                "--reason",
                "вывод"
            ]))
            .unwrap(),
            Command::Link {
                link_type: LinkType::Supports,
                ..
            }
        ));
        assert!(matches!(
            parse(&args(&["erase", record, "--reason", "попросил"])).unwrap(),
            Command::Lifecycle {
                action: Lifecycle::Erase,
                ..
            }
        ));
        assert_eq!(parse(&args(&["conflicts"])).unwrap(), Command::Conflicts);
        assert_eq!(
            parse(&args(&["history", "--limit", "3"])).unwrap(),
            Command::History { limit: Some(3) }
        );
        assert_eq!(parse(&args(&["verify"])).unwrap(), Command::Verify);
        for bad in [
            &[][..],
            &["remember"][..],
            &["remember", "--reason", "x"][..],
            &["recall", "--kind", "dream"][..],
            &["recall", "--from", "вчера"][..],
            &["recall", "--limit", "101"][..],
            &["recall", "--unknown"][..],
            &["show", "not-an-id"][..],
            &["related", record, "--depth", "3"][..],
            &["link", record, other, "loves", "--reason", "x"][..],
            &["link", record, other, "supports"][..],
            &["archive", record][..],
            &["erase", record][..],
            &["delete", record][..],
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
        let error = runtime
            .block_on(execute(Command::Verify, &no_env))
            .unwrap_err();
        assert_eq!(error.exit_code(), 78, "{error}");
    }
}
