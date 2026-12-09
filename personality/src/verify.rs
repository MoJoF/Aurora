//! Проверка истории личности и сборка профиля (`PERSONALITY_V1.md` §5).
//!
//! Проверка не доверяет ни одному полю: номера, хеши, нагрузки, подписи и вершина сверяются друг с другом,
//! а каждое изменение повторно проходит правила (`crate::rules`). Подписи проверяются ключами проверенной
//! идентичности: ключ версии `v` принимается только для событий, записанных до введения версии `v + 1`.

use aurora_identity::event::{hex, payload_hash};
use aurora_identity::{HistoryHead, VerifiedIdentity};
use aurora_storage::identity::EventRecord;
use aurora_storage::personality::HeadRecord;
use uuid::Uuid;

use crate::event::{FORMAT, PURPOSE, Payload};
use crate::model::Profile;
use crate::rules::{self, RuleViolation};

/// Нарушение целостности личности. `seq` — номер события, на котором проверка остановилась.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum IntegrityError {
    #[error("история личности пуста, а вершина есть")]
    EmptyHistory,
    #[error("история личности есть, а вершины нет")]
    MissingHead,
    #[error("событие {seq}: ожидался номер {expected}")]
    Sequence { seq: i64, expected: i64 },
    #[error("событие {seq}: хеш не совпадает с нагрузкой")]
    Hash { seq: i64 },
    #[error("событие {seq}: нагрузка не разбирается: {reason}")]
    Malformed { seq: i64, reason: String },
    #[error("событие {seq}: неизвестная версия формата {format}")]
    Format { seq: i64, format: u32 },
    #[error("событие {seq}: принадлежит другой идентичности {aurora_id}")]
    ForeignEvent { seq: i64, aurora_id: Uuid },
    #[error("событие {seq}: поле `{field}` строки не совпадает с подписанной нагрузкой")]
    Column { seq: i64, field: &'static str },
    #[error("событие {seq}: цепочка хешей разорвана")]
    BrokenChain { seq: i64 },
    #[error("событие {seq}: версия профиля не равна номеру события")]
    ProfileVersion { seq: i64 },
    #[error("событие {seq}: время раньше предыдущего события")]
    TimeOrder { seq: i64 },
    #[error("событие {seq}: подписано ключом версии {version}, которого у идентичности нет")]
    UnknownKey { seq: i64, version: i32 },
    #[error("событие {seq}: версия ключа {version} меньше, чем у предыдущего события")]
    KeyOrder { seq: i64, version: i32 },
    #[error("событие {seq}: ключ версии {version} к этому времени уже был заменён")]
    RetiredKey { seq: i64, version: i32 },
    #[error("событие {seq}: ключ версии {version} к этому времени ещё не был введён")]
    PrematureKey { seq: i64, version: i32 },
    #[error("событие {seq}: подпись неверна")]
    Signature { seq: i64 },
    #[error("событие {seq}: изменение недопустимо: {violation}")]
    Rule { seq: i64, violation: RuleViolation },
    #[error("вершина личности не совпадает с историей: `{field}`")]
    Head { field: &'static str },
}

/// Личность, прошедшая проверку.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedPersonality {
    pub aurora_id: Uuid,
    /// Текущий профиль, собранный из истории.
    pub profile: Profile,
    /// Версия профиля (= номер последнего события).
    pub profile_version: i64,
    pub head: HistoryHead,
    /// Версия записи вершины (для изменения с проверкой одновременности).
    pub record_version: i64,
    pub created_at_ms: i64,
    pub last_event_at_ms: i64,
    /// Проверенные нагрузки событий по порядку.
    pub history: Vec<Payload>,
}

/// Проверяет историю личности идентичности `identity`. `Ok(None)` — личность не создана (нет ни вершины,
/// ни событий).
///
/// # Errors
/// [`IntegrityError`] — первое найденное нарушение.
pub fn verify(
    identity: &VerifiedIdentity,
    head: Option<&HeadRecord>,
    events: &[EventRecord],
) -> Result<Option<VerifiedPersonality>, IntegrityError> {
    let head = match (head, events.is_empty()) {
        (None, true) => return Ok(None),
        (None, false) => return Err(IntegrityError::MissingHead),
        (Some(_), true) => return Err(IntegrityError::EmptyHistory),
        (Some(head), false) => head,
    };
    if head.aurora_id != identity.aurora_id {
        return Err(IntegrityError::Head { field: "aurora_id" });
    }
    let mut profile = Profile::default();
    let mut history = Vec::with_capacity(events.len());
    let mut prev_hash: Option<String> = None;
    let mut prev_time = i64::MIN;
    let mut prev_key_version = 0;

    for (index, row) in events.iter().enumerate() {
        let expected = i64::try_from(index + 1).unwrap_or(i64::MAX);
        let seq = row.seq;
        if seq != expected {
            return Err(IntegrityError::Sequence { seq, expected });
        }
        let hash = payload_hash(&row.payload);
        if row.hash != hash {
            return Err(IntegrityError::Hash { seq });
        }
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
        if payload.aurora_id != identity.aurora_id {
            return Err(IntegrityError::ForeignEvent {
                seq,
                aurora_id: payload.aurora_id,
            });
        }
        let column = |field| Err(IntegrityError::Column { seq, field });
        if payload.seq != seq {
            return column("seq");
        }
        if payload.event_id != row.event_id {
            return column("event_id");
        }
        if payload.change.event_type() != row.event_type {
            return column("event_type");
        }
        if payload.recorded_at_ms != row.recorded_at_ms {
            return column("recorded_at");
        }
        if payload.prev_hash != prev_hash {
            return Err(IntegrityError::BrokenChain { seq });
        }
        if payload.profile_version != seq {
            return Err(IntegrityError::ProfileVersion { seq });
        }
        if payload.recorded_at_ms < prev_time {
            return Err(IntegrityError::TimeOrder { seq });
        }

        let version = payload.key_version;
        let key = identity
            .key(version)
            .ok_or(IntegrityError::UnknownKey { seq, version })?;
        if version < prev_key_version {
            return Err(IntegrityError::KeyOrder { seq, version });
        }
        // Ключ версии v действует с введения версии v до введения версии v + 1.
        if identity
            .key_introduced_at_ms(version)
            .is_some_and(|introduced| payload.recorded_at_ms < introduced)
        {
            return Err(IntegrityError::PrematureKey { seq, version });
        }
        if identity
            .key_retired_at_ms(version)
            .is_some_and(|retired| payload.recorded_at_ms >= retired)
        {
            return Err(IntegrityError::RetiredKey { seq, version });
        }
        if !key.verify_for(PURPOSE, &row.payload, &row.signature) {
            return Err(IntegrityError::Signature { seq });
        }

        rules::apply(
            &mut profile,
            seq == 1,
            payload.initiator,
            payload.reason.as_ref(),
            &payload.change,
            payload.recorded_at_ms,
        )
        .map_err(|violation| IntegrityError::Rule { seq, violation })?;

        prev_hash = Some(hex(&hash));
        prev_time = payload.recorded_at_ms;
        prev_key_version = version;
        history.push(payload);
    }

    let last = &events[events.len() - 1];
    if head.head_seq != last.seq {
        return Err(IntegrityError::Head { field: "head_seq" });
    }
    if head.head_hash != last.hash {
        return Err(IntegrityError::Head { field: "head_hash" });
    }
    Ok(Some(VerifiedPersonality {
        aurora_id: identity.aurora_id,
        profile,
        profile_version: last.seq,
        head: HistoryHead {
            seq: last.seq,
            hash: last.hash.clone(),
        },
        record_version: head.version,
        created_at_ms: events[0].recorded_at_ms,
        last_event_at_ms: last.recorded_at_ms,
        history,
    }))
}
