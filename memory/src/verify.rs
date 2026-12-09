//! Проверка памяти (`MEMORY_V1.md` §4.2): цепочка подписанных событий, правила, совпадение таблиц с
//! историей, вершина.
//!
//! Проверка не доверяет ни одному полю: состояние собирается из истории заново, а таблицы воспоминаний и
//! связей должны с ним совпасть до байта. Содержание берётся из таблицы и сверяется с хешем в событии.

use std::collections::BTreeMap;

use aurora_identity::chain::{Chain, ChainError, Envelope};
use aurora_identity::{HistoryHead, VerifiedIdentity};
use aurora_storage::memory::{LinkRow, MemoryRow, Snapshot};
use uuid::Uuid;

use crate::convert::{content_from_row, row_from_link, row_from_memory};
use crate::event::{Change, FORMAT, PURPOSE, Payload};
use crate::rules::{EventContext, RuleViolation, State};

/// Нарушение целостности памяти.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum IntegrityError {
    #[error("история памяти есть, а вершины нет")]
    MissingHead,
    #[error("вершина памяти есть, а истории нет")]
    EmptyHistory,
    #[error("воспоминания или связи есть, а истории памяти нет")]
    Orphans,
    #[error(transparent)]
    Chain(#[from] ChainError),
    #[error("событие {seq}: нагрузка не разбирается: {reason}")]
    Malformed { seq: i64, reason: String },
    #[error("событие {seq}: неизвестная версия формата {format}")]
    Format { seq: i64, format: u32 },
    #[error("воспоминание {record_id}: строка не соответствует модели: {reason}")]
    Row { record_id: Uuid, reason: String },
    #[error("воспоминание {record_id}: содержание не совпадает с хешем в истории")]
    ContentHash { record_id: Uuid },
    #[error("событие {seq}: изменение нарушает правила: {violation}")]
    Rule { seq: i64, violation: RuleViolation },
    #[error("таблицы памяти не совпадают с историей: {0}")]
    Mismatch(String),
    #[error("вершина памяти не совпадает с историей: `{field}`")]
    Head { field: &'static str },
}

/// Память, прошедшая проверку.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedMemory {
    pub aurora_id: Uuid,
    /// Состояние, собранное из истории.
    pub state: State,
    /// Последнее событие; `None` — память пуста.
    pub head: Option<HistoryHead>,
    /// Версия записи вершины (для записи с проверкой одновременности).
    pub record_version: Option<i64>,
    pub last_event_at_ms: Option<i64>,
    /// Проверенные нагрузки событий по порядку.
    pub history: Vec<Payload>,
}

/// Проверяет память идентичности `identity`.
///
/// # Errors
/// [`IntegrityError`] — первое найденное нарушение.
pub fn verify(
    identity: &VerifiedIdentity,
    snapshot: &Snapshot,
) -> Result<VerifiedMemory, IntegrityError> {
    let head = match (&snapshot.head, snapshot.events.is_empty()) {
        (None, true) => {
            if snapshot.records.is_empty() && snapshot.links.is_empty() {
                return Ok(VerifiedMemory {
                    aurora_id: identity.aurora_id,
                    state: State::default(),
                    head: None,
                    record_version: None,
                    last_event_at_ms: None,
                    history: Vec::new(),
                });
            }
            return Err(IntegrityError::Orphans);
        }
        (None, false) => return Err(IntegrityError::MissingHead),
        (Some(_), true) => return Err(IntegrityError::EmptyHistory),
        (Some(head), false) => head,
    };
    if head.aurora_id != identity.aurora_id {
        return Err(IntegrityError::Head { field: "aurora_id" });
    }
    let rows: BTreeMap<Uuid, &MemoryRow> = snapshot
        .records
        .iter()
        .map(|row| (row.record_id, row))
        .collect();

    let mut chain = Chain::new(identity, PURPOSE);
    let mut state = State::default();
    let mut history = Vec::with_capacity(snapshot.events.len());
    for row in &snapshot.events {
        chain.check_row(row)?;
        let seq = row.seq;
        let payload: Payload =
            serde_json::from_slice(&row.payload).map_err(|e| IntegrityError::Malformed {
                seq,
                reason: e.to_string(),
            })?;
        if payload.format != FORMAT {
            return Err(IntegrityError::Format {
                seq,
                format: payload.format,
            });
        }
        chain.check_event(
            row,
            &Envelope {
                aurora_id: payload.aurora_id,
                seq: payload.seq,
                event_id: payload.event_id,
                event_type: payload.change.event_type(),
                prev_hash: payload.prev_hash.as_deref(),
                recorded_at_ms: payload.recorded_at_ms,
                key_version: payload.key_version,
            },
        )?;
        let content = match &payload.change {
            Change::Recorded { record } => {
                let id = record.record_id;
                let content = rows
                    .get(&id)
                    .and_then(|r| r.content.as_ref())
                    .map(content_from_row)
                    .transpose()
                    .map_err(|reason| IntegrityError::Row {
                        record_id: id,
                        reason,
                    })?;
                if let Some(content) = &content
                    && aurora_identity::event::hex(&content.hash()) != record.content_hash
                {
                    return Err(IntegrityError::ContentHash { record_id: id });
                }
                content
            }
            _ => None,
        };
        state
            .apply(
                EventContext {
                    seq,
                    recorded_at_ms: payload.recorded_at_ms,
                    initiator: payload.initiator,
                    reason: payload.reason.as_ref(),
                },
                &payload.change,
                content.as_ref(),
            )
            .map_err(|violation| IntegrityError::Rule { seq, violation })?;
        history.push(payload);
    }

    compare_records(&state, &snapshot.records)?;
    compare_links(&state, &snapshot.links)?;

    let last = &snapshot.events[snapshot.events.len() - 1];
    if head.head_seq != last.seq {
        return Err(IntegrityError::Head { field: "head_seq" });
    }
    if head.head_hash != last.hash {
        return Err(IntegrityError::Head { field: "head_hash" });
    }
    Ok(VerifiedMemory {
        aurora_id: identity.aurora_id,
        state,
        head: Some(HistoryHead {
            seq: last.seq,
            hash: last.hash.clone(),
        }),
        record_version: Some(head.version),
        last_event_at_ms: Some(last.recorded_at_ms),
        history,
    })
}

fn compare_records(state: &State, actual: &[MemoryRow]) -> Result<(), IntegrityError> {
    let mut actual: BTreeMap<Uuid, &MemoryRow> = actual.iter().map(|r| (r.record_id, r)).collect();
    for memory in state.records() {
        let id = memory.meta.record_id;
        let expected = row_from_memory(memory).map_err(|reason| IntegrityError::Row {
            record_id: id,
            reason,
        })?;
        let Some(row) = actual.remove(&id) else {
            return Err(IntegrityError::Mismatch(format!("нет воспоминания {id}")));
        };
        if let Some(field) = first_difference(&expected, row) {
            return Err(IntegrityError::Mismatch(format!(
                "воспоминание {id}: `{field}`"
            )));
        }
    }
    if let Some(id) = actual.keys().next() {
        return Err(IntegrityError::Mismatch(format!(
            "воспоминание {id} не записано в истории"
        )));
    }
    Ok(())
}

fn first_difference(expected: &MemoryRow, actual: &MemoryRow) -> Option<&'static str> {
    let checks: [(&'static str, bool); 17] = [
        ("recorded_seq", expected.recorded_seq == actual.recorded_seq),
        (
            "recorded_at",
            expected.recorded_at_ms == actual.recorded_at_ms,
        ),
        ("kind", expected.kind == actual.kind),
        ("status", expected.status == actual.status),
        ("source", expected.source == actual.source),
        ("basis", expected.basis == actual.basis),
        ("confidence", expected.confidence == actual.confidence),
        ("importance", expected.importance == actual.importance),
        ("sensitivity", expected.sensitivity == actual.sensitivity),
        (
            "occurred_at",
            expected.occurred_at_ms == actual.occurred_at_ms,
        ),
        ("ended_at", expected.ended_at_ms == actual.ended_at_ms),
        ("supersedes", expected.supersedes == actual.supersedes),
        ("sources", expected.sources == actual.sources),
        ("content_hash", expected.content_hash == actual.content_hash),
        ("content", expected.content == actual.content),
        ("dedup_hash", expected.dedup_hash == actual.dedup_hash),
        ("record_id", expected.record_id == actual.record_id),
    ];
    checks
        .iter()
        .find(|(_, same)| !same)
        .map(|(field, _)| *field)
}

fn compare_links(state: &State, actual: &[LinkRow]) -> Result<(), IntegrityError> {
    let mut actual: BTreeMap<Uuid, &LinkRow> = actual.iter().map(|l| (l.link_id, l)).collect();
    for stored in state.links() {
        let id = stored.link.link_id;
        match actual.remove(&id) {
            Some(row) if *row == row_from_link(stored) => {}
            Some(_) => return Err(IntegrityError::Mismatch(format!("связь {id} изменена"))),
            None => return Err(IntegrityError::Mismatch(format!("нет связи {id}"))),
        }
    }
    if let Some(id) = actual.keys().next() {
        return Err(IntegrityError::Mismatch(format!(
            "связь {id} не записана в истории"
        )));
    }
    Ok(())
}
