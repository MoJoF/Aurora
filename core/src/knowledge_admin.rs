//! Команды владельца `aurora knowledge …` (`KNOWLEDGE_V1.md` §11.1).
//!
//! Выполняются владельцем на сервере в контейнере ядра: с ролью базы ядра и ключом Авроры из секрета ядра.
//! Инициатор изменений — `owner-console`. Результат — JSON в stdout, ошибка — текст в stderr и код выхода,
//! как у `aurora identity …`.

use std::path::PathBuf;

use aurora_identity::{IdentityError, IdentitySigningKey, Reason};
use aurora_knowledge::event::Payload;
use aurora_knowledge::{
    Action, Basis, Claim, ClaimStatus, Conflict, ConflictCause, Entity, EntityStatus, Initiator,
    KnowledgeError, NewClaim, NewEntity, NewRelation, Relation, RelationType, State,
    StoredRelation, Subject, Written,
};
use aurora_memory::time::{format_utc, parse_utc};
use aurora_storage::knowledge::{ClaimQuery, EntityQuery};
use aurora_storage::{Database, StorageError, Uuid};
use serde_json::{Value, json};

use crate::identity::ENV_IDENTITY_KEY;
use crate::identity_admin::{CliError, connect, load_key, reason_option, storage_failure};
use crate::personality_admin::read_input;

/// Справка по командам.
pub const USAGE: &str = "\
использование: aurora knowledge <команда>
  entity add <файл|-> [--reason <текст>]        добавить сущность (JSON; `-` — stdin)
  entity show <id|имя>                          сущность, её утверждения и связи
  entity search [<запрос>] [--kind <вид>] [--domain <ключ>] [--all] [--limit <n>]
                                                найти сущности (--all — и архивные)
  entity archive|restore|erase <id|имя> --reason <текст>
                                                изменить состояние (erase — необратимо)
  claim add <файл|-> [--reason <текст>]         добавить утверждение (JSON; `-` — stdin)
  claim show <id>                               утверждение
  claim search [<запрос>] [--subject <id|имя>] [--predicate <ключ>] [--all] [--limit <n>]
                                                найти утверждения
  claim archive|restore|erase <id> --reason <текст>
                                                изменить состояние
  relate <сущность> <сущность> <тип> --reason <текст> [--basis <достоверность>]
                                                связать сущности (related-to, part-of, kind-of, uses,
                                                produces, causes, supports, contradicts, derived-from)
  relations <id|имя>                            связи сущности
  conflicts                                     противоречия
  history [--limit <n>]                         события истории (последние n)
  verify                                        полная проверка знаний и ключа из секрета
даты: ГГГГ-ММ-ДД или ГГГГ-ММ-ДДTЧЧ:ММ:ССZ (UTC)";

/// Число результатов поиска по умолчанию.
const DEFAULT_LIMIT: i64 = 20;

/// Команда.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    EntityAdd {
        source: PathBuf,
        reason: Option<Reason>,
    },
    EntityShow {
        reference: String,
    },
    EntitySearch(EntityQuery),
    EntityLifecycle {
        action: Action,
        reference: String,
        reason: Reason,
    },
    ClaimAdd {
        source: PathBuf,
        reason: Option<Reason>,
    },
    ClaimShow(Uuid),
    ClaimSearch(ClaimQuery),
    ClaimLifecycle {
        action: Action,
        id: Uuid,
        reason: Reason,
    },
    Relate {
        from: String,
        to: String,
        relation_type: RelationType,
        basis: Basis,
        reason: Reason,
    },
    Relations {
        reference: String,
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
        .map_err(|_| usage(&format!("`{text}`: ожидается идентификатор утверждения")))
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

fn lifecycle_action(name: &str) -> Option<Action> {
    match name {
        "archive" => Some(Action::Archive),
        "restore" => Some(Action::Restore),
        "erase" => Some(Action::Erase),
        _ => None,
    }
}

fn parse_entity_search(args: &[String]) -> Result<EntityQuery, CliError> {
    let mut query = EntityQuery {
        limit: DEFAULT_LIMIT,
        ..EntityQuery::default()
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
            "--kind" => query.kind = Some(value("--kind")?),
            "--domain" => query.domain = Some(value("--domain")?),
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

fn parse_claim_search(args: &[String]) -> Result<ClaimQuery, CliError> {
    let mut query = ClaimQuery {
        limit: DEFAULT_LIMIT,
        ..ClaimQuery::default()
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
            "--subject" => {
                let subject = value("--subject")?;
                query.subject_id = Some(id(&subject)?);
            }
            "--predicate" => query.predicate = Some(value("--predicate")?),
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

fn parse_relate(
    from: String,
    to: String,
    relation_type: RelationType,
    rest: &[String],
    command: &str,
) -> Result<Command, CliError> {
    let mut basis = Basis::Reported;
    let mut reason = None;
    let mut args = rest.iter();
    while let Some(arg) = args.next() {
        let mut value = |flag: &str| {
            args.next()
                .cloned()
                .ok_or_else(|| usage(&format!("{flag}: нужно значение")))
        };
        match arg.as_str() {
            "--basis" => {
                let text = value("--basis")?;
                basis = Basis::parse(&text).map_err(|e| usage(&format!("--basis: {e}")))?;
            }
            "--reason" => {
                let text = value("--reason")?;
                reason = Some(Reason::new(text).map_err(|e| usage(&format!("--reason: {e}")))?);
            }
            flag => return Err(usage(&format!("{flag}: неизвестный флаг"))),
        }
    }
    let reason =
        reason.ok_or_else(|| usage(&format!("{command}: основание (--reason) обязательно")))?;
    Ok(Command::Relate {
        from,
        to,
        relation_type,
        basis,
        reason,
    })
}

fn parse_entity(rest: &[String]) -> Result<Command, CliError> {
    let Some((sub, tail)) = rest.split_first() else {
        return Err(usage("entity: не указано действие"));
    };
    match sub.as_str() {
        "add" => {
            let Some((path, tail)) = tail.split_first() else {
                return Err(usage("entity add: нужен файл или `-`"));
            };
            Ok(Command::EntityAdd {
                source: PathBuf::from(path),
                reason: reason_option(tail)?,
            })
        }
        "show" => match tail {
            [reference] => Ok(Command::EntityShow {
                reference: reference.clone(),
            }),
            _ => Err(usage("entity show: нужен идентификатор или имя сущности")),
        },
        "search" => Ok(Command::EntitySearch(parse_entity_search(tail)?)),
        action if lifecycle_action(action).is_some() => match tail {
            [reference, rest @ ..] => Ok(Command::EntityLifecycle {
                action: lifecycle_action(action).unwrap_or(Action::Archive),
                reference: reference.clone(),
                reason: required_reason(rest, action)?,
            }),
            _ => Err(usage(&format!("entity {action}: нужна сущность"))),
        },
        other => Err(usage(&format!("entity {other}: неизвестное действие"))),
    }
}

fn parse_claim(rest: &[String]) -> Result<Command, CliError> {
    let Some((sub, tail)) = rest.split_first() else {
        return Err(usage("claim: не указано действие"));
    };
    match sub.as_str() {
        "add" => {
            let Some((path, tail)) = tail.split_first() else {
                return Err(usage("claim add: нужен файл или `-`"));
            };
            Ok(Command::ClaimAdd {
                source: PathBuf::from(path),
                reason: reason_option(tail)?,
            })
        }
        "show" => match tail {
            [claim] => Ok(Command::ClaimShow(id(claim)?)),
            _ => Err(usage("claim show: нужен идентификатор утверждения")),
        },
        "search" => Ok(Command::ClaimSearch(parse_claim_search(tail)?)),
        action if lifecycle_action(action).is_some() => match tail {
            [claim, rest @ ..] => Ok(Command::ClaimLifecycle {
                action: lifecycle_action(action).unwrap_or(Action::Archive),
                id: id(claim)?,
                reason: required_reason(rest, action)?,
            }),
            _ => Err(usage(&format!("claim {action}: нужен идентификатор"))),
        },
        other => Err(usage(&format!("claim {other}: неизвестное действие"))),
    }
}

/// Разбирает аргументы после `knowledge`.
///
/// # Errors
/// [`CliError::Usage`].
pub fn parse(args: &[String]) -> Result<Command, CliError> {
    let Some((command, rest)) = args.split_first() else {
        return Err(usage("не указана команда"));
    };
    match command.as_str() {
        "entity" => parse_entity(rest),
        "claim" => parse_claim(rest),
        "relate" => match rest {
            [from, to, kind, tail @ ..] => parse_relate(
                from.clone(),
                to.clone(),
                RelationType::parse(kind).map_err(|e| usage(&format!("тип связи {e}")))?,
                tail,
                "relate",
            ),
            _ => Err(usage("relate: нужны две сущности и тип связи")),
        },
        "relations" => match rest {
            [reference] => Ok(Command::Relations {
                reference: reference.clone(),
            }),
            _ => Err(usage("relations: нужна сущность")),
        },
        "conflicts" if rest.is_empty() => Ok(Command::Conflicts),
        "history" => match rest {
            [] => Ok(Command::History { limit: None }),
            [flag, n] if flag == "--limit" => Ok(Command::History {
                limit: Some(positive(n, "--limit")?),
            }),
            _ => Err(usage("history: --limit <n>")),
        },
        "verify" if rest.is_empty() => Ok(Command::Verify),
        _ => Err(usage("неизвестная команда или аргументы")),
    }
}

pub(crate) fn knowledge_failure(error: KnowledgeError) -> CliError {
    match error {
        KnowledgeError::Storage(e) | KnowledgeError::Identity(IdentityError::Storage(e)) => match e
        {
            StorageError::Conflict(_) | StorageError::Concurrency(_) => CliError::Refused(format!(
                "{e}: знания изменены одновременно, повторите команду"
            )),
            other => storage_failure(&other),
        },
        KnowledgeError::Internal(_) | KnowledgeError::Identity(IdentityError::Internal(_)) => {
            CliError::Other(error.to_string())
        }
        _ => CliError::Refused(error.to_string()),
    }
}

fn describe_entity(entity: &Entity) -> Value {
    let meta = &entity.meta;
    let content = entity.content.as_ref().map(|c| {
        json!({
            "title": c.title,
            "description": c.description,
            "domain": c.domain,
            "aliases": c.aliases,
            "source_ref": c.source_ref,
        })
    });
    json!({
        "id": meta.entity_id,
        "kind": meta.kind,
        "name": meta.name,
        "status": entity.status,
        "source": meta.source,
        "basis": meta.basis,
        "confidence": meta.confidence,
        "sensitivity": meta.sensitivity,
        "created_at": format_utc(entity.created_at_ms),
        "content": content,
    })
}

fn describe_claim(claim: &Claim) -> Value {
    let meta = &claim.meta;
    let content = claim.content.as_ref().map(|c| {
        json!({
            "object_id": c.object_id,
            "value": c.value,
            "statement": c.statement,
            "source_ref": c.source_ref,
        })
    });
    json!({
        "id": meta.claim_id,
        "subject": meta.subject_id,
        "predicate": meta.predicate,
        "status": claim.status,
        "source": meta.source,
        "basis": meta.basis,
        "confidence": meta.confidence,
        "sensitivity": meta.sensitivity,
        "valid_from": meta.valid_from_ms.map(format_utc),
        "valid_until": meta.valid_until_ms.map(format_utc),
        "supersedes": meta.supersedes,
        "evidence": meta.evidence,
        "created_at": format_utc(claim.created_at_ms),
        "content": content,
    })
}

fn describe_relation(stored: &StoredRelation) -> Value {
    let relation = &stored.relation;
    json!({
        "id": relation.relation_id,
        "from": relation.from,
        "to": relation.to,
        "type": relation.relation_type,
        "source": relation.source,
        "basis": relation.basis,
        "confidence": relation.confidence,
        "evidence": relation.evidence,
        "created_at": format_utc(stored.created_at_ms),
    })
}

fn describe_conflict(conflict: &Conflict) -> Value {
    let cause = match &conflict.cause {
        ConflictCause::Claim { subject, predicate } => {
            json!({ "claim": { "subject": subject, "predicate": predicate } })
        }
        ConflictCause::Relation(relation) => json!({ "relation": relation }),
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
        "id": written.id,
        "conflicts": written.conflicts.iter().map(describe_conflict).collect::<Vec<_>>(),
    })
}

fn find_entity<'a>(state: &'a State, reference: &str) -> Result<&'a Entity, CliError> {
    if let Ok(entity_id) = Uuid::parse_str(reference) {
        return state
            .entity(entity_id)
            .ok_or_else(|| CliError::Refused(format!("сущности {entity_id} нет")));
    }
    state
        .entity_by_name(reference)
        .ok_or_else(|| CliError::Refused(format!("сущности `{reference}` нет")))
}

fn find_claim<'a>(state: &'a State, claim_id: Uuid) -> Result<&'a Claim, CliError> {
    state
        .claim(claim_id)
        .ok_or_else(|| CliError::Refused(format!("утверждения {claim_id} нет")))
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
        Command::EntityAdd { .. }
        | Command::EntityLifecycle { .. }
        | Command::ClaimAdd { .. }
        | Command::ClaimLifecycle { .. }
        | Command::Relate { .. }
        | Command::Verify => Some(load_key(ENV_IDENTITY_KEY, env)?),
        _ => None,
    };
    let input = match &command {
        Command::EntityAdd { source, .. } => Some(read_input(source, "сущность")?),
        Command::ClaimAdd { source, .. } => Some(read_input(source, "утверждение")?),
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
        Command::EntityAdd { reason, .. } => {
            let new: NewEntity = serde_json::from_str(input.unwrap_or_default())
                .map_err(|e| CliError::Refused(format!("сущность: {e}")))?;
            let written =
                aurora_knowledge::add_entity(db, key()?, Initiator::OwnerConsole, new, reason)
                    .await
                    .map_err(knowledge_failure)?;
            Ok(describe_written(&written))
        }
        Command::EntityShow { reference } => {
            let state = aurora_knowledge::current_state(db)
                .await
                .map_err(knowledge_failure)?;
            let entity = find_entity(&state, &reference)?;
            let id = entity.meta.entity_id;
            let claims: Vec<Value> = state.claims_of(id).map(describe_claim).collect();
            let relations: Vec<Value> = state.relations_of(id).map(describe_relation).collect();
            Ok(json!({
                "entity": describe_entity(entity),
                "claims": claims,
                "relations": relations,
            }))
        }
        Command::EntitySearch(query) => {
            let entities = aurora_knowledge::search_entities(db, &query)
                .await
                .map_err(knowledge_failure)?;
            Ok(json!({
                "count": entities.len(),
                "entities": entities.iter().map(describe_entity).collect::<Vec<_>>(),
            }))
        }
        Command::EntityLifecycle {
            action,
            reference,
            reason,
        } => {
            let state = aurora_knowledge::current_state(db)
                .await
                .map_err(knowledge_failure)?;
            let entity_id = find_entity(&state, &reference)?.meta.entity_id;
            let written = aurora_knowledge::lifecycle(
                db,
                key()?,
                Initiator::OwnerConsole,
                Subject::Entity(entity_id),
                action,
                reason,
            )
            .await
            .map_err(knowledge_failure)?;
            let mut out = describe_written(&written);
            if action == Action::Erase {
                out["erased"] = json!({
                    "id": entity_id,
                    "removed": ["название", "описание", "категория", "другие имена", "ссылка на источник"],
                    "kept": ["идентификатор", "сведения о записи", "утверждения и связи", "событие с основанием"],
                    "backups": "содержание остаётся в резервных копиях, созданных до стирания, пока их не \
                                удалит политика хранения aurora-backup",
                });
            }
            Ok(out)
        }
        Command::ClaimAdd { reason, .. } => {
            let new: NewClaim = serde_json::from_str(input.unwrap_or_default())
                .map_err(|e| CliError::Refused(format!("утверждение: {e}")))?;
            let written =
                aurora_knowledge::add_claim(db, key()?, Initiator::OwnerConsole, new, reason)
                    .await
                    .map_err(knowledge_failure)?;
            Ok(describe_written(&written))
        }
        Command::ClaimShow(claim_id) => {
            let state = aurora_knowledge::current_state(db)
                .await
                .map_err(knowledge_failure)?;
            let claim = find_claim(&state, claim_id)?;
            let subject = state.entity(claim.meta.subject_id);
            let object = claim
                .content
                .as_ref()
                .and_then(|c| c.object_id)
                .and_then(|object_id| state.entity(object_id));
            Ok(json!({
                "claim": describe_claim(claim),
                "subject": subject.map(describe_entity),
                "object": object.map(describe_entity),
            }))
        }
        Command::ClaimSearch(query) => {
            let claims = aurora_knowledge::search_claims(db, &query)
                .await
                .map_err(knowledge_failure)?;
            Ok(json!({
                "count": claims.len(),
                "claims": claims.iter().map(describe_claim).collect::<Vec<_>>(),
            }))
        }
        Command::ClaimLifecycle { action, id, reason } => {
            let written = aurora_knowledge::lifecycle(
                db,
                key()?,
                Initiator::OwnerConsole,
                Subject::Claim(id),
                action,
                reason,
            )
            .await
            .map_err(knowledge_failure)?;
            Ok(describe_written(&written))
        }
        Command::Relate {
            from,
            to,
            relation_type,
            basis,
            reason,
        } => {
            let written = aurora_knowledge::add_relation(
                db,
                key()?,
                Initiator::OwnerConsole,
                NewRelation {
                    from,
                    to,
                    relation_type,
                    source: None,
                    basis,
                    confidence: None,
                    evidence: Vec::new(),
                },
                reason,
            )
            .await
            .map_err(knowledge_failure)?;
            Ok(describe_written(&written))
        }
        Command::Relations { reference } => {
            let state = aurora_knowledge::current_state(db)
                .await
                .map_err(knowledge_failure)?;
            let entity_id = find_entity(&state, &reference)?.meta.entity_id;
            let relations: Vec<Value> = state
                .relations_of(entity_id)
                .map(describe_relation)
                .collect();
            Ok(json!({ "id": entity_id, "relations": relations }))
        }
        Command::Conflicts => {
            let state = aurora_knowledge::current_state(db)
                .await
                .map_err(knowledge_failure)?;
            let conflicts = state.conflicts();
            Ok(json!({
                "count": conflicts.len(),
                "conflicts": conflicts.iter().map(|conflict| {
                    let mut value = describe_conflict(conflict);
                    value["claims"] = json!(conflicts_claims(&state, conflict));
                    value
                }).collect::<Vec<_>>(),
            }))
        }
        Command::History { limit } => {
            let loaded = aurora_knowledge::load(db)
                .await
                .map_err(knowledge_failure)?;
            let history = &loaded.knowledge.history;
            let skip = limit.map_or(0, |n| history.len().saturating_sub(n));
            Ok(json!({
                "events": history.iter().skip(skip).map(describe_event).collect::<Vec<_>>(),
            }))
        }
        Command::Verify => {
            let loaded = aurora_knowledge::load(db)
                .await
                .map_err(knowledge_failure)?;
            loaded
                .identity
                .check_key(key()?)
                .map_err(|e| knowledge_failure(e.into()))?;
            let knowledge = loaded.knowledge;
            let count = |m: std::collections::BTreeMap<&str, usize>| {
                m.into_iter()
                    .map(|(status, n)| (status.to_owned(), json!(n)))
                    .collect::<serde_json::Map<String, Value>>()
            };
            let entity_counts = knowledge
                .state
                .entity_counts()
                .into_iter()
                .map(|(status, n)| (status.as_str(), n))
                .collect();
            let claim_counts = knowledge
                .state
                .claim_counts()
                .into_iter()
                .map(|(status, n)| (status.as_str(), n))
                .collect();
            let experience_counts = knowledge
                .state
                .experience_counts()
                .into_iter()
                .map(|(status, n)| (status.as_str(), n))
                .collect();
            Ok(json!({
                "status": "ok",
                "aurora_id": knowledge.aurora_id,
                "events": knowledge.history.len(),
                "entities": count(entity_counts),
                "claims": count(claim_counts),
                "relations": knowledge.state.relations().count(),
                "experiences": count(experience_counts),
                "head_hash": knowledge.head.map(|h| aurora_identity::event::hex(&h.hash)),
            }))
        }
    }
}

fn conflicts_claims(state: &State, conflict: &Conflict) -> Vec<Value> {
    [conflict.first, conflict.second]
        .iter()
        .filter_map(|id| state.claim(*id).map(describe_claim))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn commands_are_parsed() {
        let claim = "01a25b5a-1736-751d-94c5-1c1c6729a8a1";
        assert!(matches!(
            parse(&args(&["entity", "add", "-"])).unwrap(),
            Command::EntityAdd { reason: None, .. }
        ));
        assert!(matches!(
            parse(&args(&["entity", "add", "-", "--reason", "нашёл"])).unwrap(),
            Command::EntityAdd {
                reason: Some(_),
                ..
            }
        ));
        let Command::EntitySearch(query) = parse(&args(&[
            "entity",
            "search",
            "язык",
            "--kind",
            "tool",
            "--domain",
            "programming",
            "--limit",
            "5",
        ]))
        .unwrap() else {
            panic!("entity search");
        };
        assert_eq!(query.text.as_deref(), Some("язык"));
        assert_eq!(query.kind.as_deref(), Some("tool"));
        assert_eq!(query.domain.as_deref(), Some("programming"));
        assert_eq!(query.limit, 5);
        assert!(matches!(
            parse(&args(&["entity", "show", "rust"])).unwrap(),
            Command::EntityShow { .. }
        ));
        assert!(matches!(
            parse(&args(&["entity", "erase", "rust", "--reason", "просьба"])).unwrap(),
            Command::EntityLifecycle {
                action: Action::Erase,
                ..
            }
        ));
        let Command::ClaimSearch(query) = parse(&args(&[
            "claim",
            "search",
            "создан",
            "--subject",
            claim,
            "--predicate",
            "created-by",
            "--all",
        ]))
        .unwrap() else {
            panic!("claim search");
        };
        assert_eq!(query.subject_id, Some(Uuid::parse_str(claim).unwrap()));
        assert_eq!(query.predicate.as_deref(), Some("created-by"));
        assert!(query.include_inactive);
        assert!(matches!(
            parse(&args(&[
                "relate",
                "rust",
                "mozilla",
                "created-by",
                "--reason",
                "источник",
                "--basis",
                "confirmed",
            ]))
            .unwrap(),
            Command::Relate {
                basis: Basis::Confirmed,
                ..
            }
        ));
        for bad in [
            &[][..],
            &["entity"][..],
            &["entity", "add"][..],
            &["entity", "erase", "rust"][..],
            &["claim", "show"][..],
            &["claim", "erase", "nope", "--reason", "x"][..],
            &["relate", "rust", "mozilla", "created-by"][..],
            &["relate", "a", "b", "kills", "--reason", "x"][..],
            &["entity", "search", "--limit", "101"][..],
            &["delete", "rust"][..],
        ] {
            let error = parse(&args(bad)).unwrap_err();
            assert_eq!(error.exit_code(), 2, "{bad:?}");
        }
        assert!(
            parse(&args(&["history", "--limit", "3"])).is_ok(),
            "история"
        );
        assert!(parse(&args(&["verify"])).is_ok());
        assert!(parse(&args(&["claim", "show"])).is_err());
        assert!(parse(&args(&["entity", "search"])).is_ok());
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
