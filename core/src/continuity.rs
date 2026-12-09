//! Проверка преемственности (`CONTINUITY_V1.md`): снимок проверенного состояния идентичности, личности и
//! памяти и сравнение с сохранённым снимком.
//!
//! Снимок строится только после полной проверки всех трёх историй в одной транзакции с согласованным
//! снимком базы (§5). Он содержит вершины историй и сводку, но не содержание воспоминаний и профиля (§3):
//! целостность содержания обеспечивает полная проверка, а вершина истории однозначно определяет состояние,
//! восстановленное из этой истории.

use std::collections::BTreeMap;

use aurora_identity::event::hex;
use aurora_identity::{IdentityError, VerifiedIdentity};
use aurora_storage::identity::EventRecord;
use aurora_storage::{Database, StorageError, Uuid};
use serde::{Deserialize, Serialize};

/// Версия формата снимка.
pub const FORMAT: u32 = 1;

/// Длина хеша вершины в шестнадцатеричном виде (SHA-256).
const HASH_HEX_LEN: usize = 64;

/// Снимок преемственности (§3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    pub format: u32,
    /// Время снимка (UTC); только для человека, в сравнении не участвует.
    pub taken_at: String,
    pub aurora_id: String,
    pub identity: IdentityPart,
    /// `None` — личность не создана.
    pub personality: Option<PersonalityPart>,
    /// `None` — в памяти нет ни одного события.
    pub memory: Option<MemoryPart>,
}

/// Идентичность в снимке.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IdentityPart {
    pub official_name: String,
    pub identity_version: i64,
    pub key_version: i32,
    pub events: i64,
    pub head_hash: String,
}

/// Личность в снимке.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersonalityPart {
    pub profile_version: i64,
    pub events: i64,
    pub head_hash: String,
}

/// Память в снимке: число воспоминаний по состояниям и связей.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryPart {
    pub memories: BTreeMap<String, usize>,
    pub links: usize,
    pub events: i64,
    pub head_hash: String,
}

/// Текущее проверенное состояние: снимок и хеши всех событий историй (для сравнения с сохранённым снимком).
#[derive(Debug, Clone)]
pub struct Current {
    pub snapshot: Snapshot,
    identity_hashes: Vec<String>,
    personality_hashes: Vec<String>,
    memory_hashes: Vec<String>,
}

/// Состояние не прошло проверку.
#[derive(Debug, thiserror::Error)]
pub enum ContinuityError {
    #[error(transparent)]
    Identity(#[from] IdentityError),
    #[error("нарушена целостность личности: {0}")]
    Personality(#[from] aurora_personality::IntegrityError),
    #[error("нарушена целостность памяти: {0}")]
    Memory(#[from] aurora_memory::IntegrityError),
    #[error(transparent)]
    Storage(#[from] StorageError),
}

fn hashes(events: &[EventRecord]) -> Vec<String> {
    events.iter().map(|e| hex(&e.hash)).collect()
}

/// Полностью проверяет идентичность, личность и память в одной согласованной транзакции и строит снимок.
///
/// # Errors
/// [`ContinuityError`] — идентичности нет, нарушена целостность, ошибки базы.
pub async fn take(db: &Database, taken_at: String) -> Result<Current, ContinuityError> {
    let mut tx = db.begin_consistent().await?;
    let record = tx
        .identity()
        .load()
        .await?
        .ok_or(IdentityError::NotCreated)?;
    let identity_events = tx.identity().events(record.aurora_id).await?;
    let identity: VerifiedIdentity =
        aurora_identity::verify(&record, &identity_events).map_err(IdentityError::from)?;
    let aurora_id = identity.aurora_id;

    let personality_head = tx.personality().head(aurora_id).await?;
    let personality_events = tx.personality().events(aurora_id).await?;
    let personality =
        aurora_personality::verify(&identity, personality_head.as_ref(), &personality_events)?;

    let stored_memory = tx.memory().snapshot(aurora_id).await?;
    let memory = aurora_memory::verify(&identity, &stored_memory)?;
    tx.rollback().await?;

    let snapshot = Snapshot {
        format: FORMAT,
        taken_at,
        aurora_id: aurora_id.to_string(),
        identity: IdentityPart {
            official_name: identity.official_name.clone(),
            identity_version: identity.identity_version,
            key_version: identity.key_version(),
            events: identity.head.seq,
            head_hash: hex(&identity.head.hash),
        },
        personality: personality.as_ref().map(|p| PersonalityPart {
            profile_version: p.profile_version,
            events: p.head.seq,
            head_hash: hex(&p.head.hash),
        }),
        memory: memory.head.as_ref().map(|head| MemoryPart {
            memories: memory
                .state
                .counts()
                .into_iter()
                .map(|(status, n)| (status.as_str().to_owned(), n))
                .collect(),
            links: memory.state.links().count(),
            events: head.seq,
            head_hash: hex(&head.hash),
        }),
    };
    Ok(Current {
        snapshot,
        identity_hashes: hashes(&identity_events),
        personality_hashes: hashes(&personality_events),
        memory_hashes: hashes(&stored_memory.events),
    })
}

/// Сохранённый снимок не подходит для сравнения.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("снимок не подходит для сравнения: {0}")]
pub struct InvalidSnapshot(String);

/// Проверяет сохранённый снимок: формат, идентификатор, вершины.
///
/// # Errors
/// [`InvalidSnapshot`].
pub fn validate(saved: &Snapshot) -> Result<(), InvalidSnapshot> {
    if saved.format != FORMAT {
        return Err(InvalidSnapshot(format!(
            "версия формата {} (ожидается {FORMAT})",
            saved.format
        )));
    }
    Uuid::parse_str(&saved.aurora_id)
        .map_err(|_| InvalidSnapshot(format!("`aurora_id` {}", saved.aurora_id)))?;
    let mark = |name: &str, events: i64, hash: &str| {
        let hex_ok = hash.len() == HASH_HEX_LEN
            && hash
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        if events < 1 || !hex_ok {
            return Err(InvalidSnapshot(format!("вершина истории `{name}`")));
        }
        Ok(())
    };
    mark("identity", saved.identity.events, &saved.identity.head_hash)?;
    if let Some(p) = &saved.personality {
        mark("personality", p.events, &p.head_hash)?;
    }
    if let Some(m) = &saved.memory {
        mark("memory", m.events, &m.head_hash)?;
    }
    Ok(())
}

/// Итог сравнения одной истории (§4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Outcome {
    /// История та же.
    Identical,
    /// Текущая история продолжает сохранённую: добавлены события, прежние не изменены.
    Continued,
    /// Текущая история короче сохранённой: события после снимка утрачены (например, восстановлена более
    /// ранняя копия).
    Lost,
    /// Событие сохранённой вершины в текущей истории другое: история разошлась.
    Diverged,
}

impl Outcome {
    fn is_broken(self) -> bool {
        matches!(self, Self::Lost | Self::Diverged)
    }
}

/// Сравнение одной истории.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HistoryComparison {
    pub result: Outcome,
    pub saved_events: i64,
    pub current_events: i64,
}

fn compare_history(saved: Option<(i64, &str)>, current: &[String]) -> HistoryComparison {
    let current_events = i64::try_from(current.len()).unwrap_or(i64::MAX);
    let (saved_events, result) = match saved {
        None if current.is_empty() => (0, Outcome::Identical),
        None => (0, Outcome::Continued),
        Some((events, hash)) => {
            let at = usize::try_from(events - 1)
                .ok()
                .and_then(|index| current.get(index));
            let result = match at {
                None => Outcome::Lost,
                Some(current_hash) if current_hash != hash => Outcome::Diverged,
                Some(_) if events == current_events => Outcome::Identical,
                Some(_) => Outcome::Continued,
            };
            (events, result)
        }
    };
    HistoryComparison {
        result,
        saved_events,
        current_events,
    }
}

/// Общий итог сравнения.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Verdict {
    /// Состояние то же, что в снимке.
    Identical,
    /// Всё из снимка сохранено, после снимка добавлены события.
    Continued,
    /// Преемственность нарушена: другая идентичность, утрата или расхождение истории.
    Broken,
}

/// Результат сравнения (§4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Comparison {
    pub status: Verdict,
    /// Причина нарушения, если оно есть.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub saved_aurora_id: String,
    pub current_aurora_id: String,
    /// Истории не сравниваются, если идентичность другая.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub identity: Option<HistoryComparison>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub personality: Option<HistoryComparison>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory: Option<HistoryComparison>,
}

/// Сравнивает сохранённый (проверенный [`validate`]) снимок с текущим состоянием.
#[must_use]
pub fn compare(saved: &Snapshot, current: &Current) -> Comparison {
    let mut comparison = Comparison {
        status: Verdict::Identical,
        reason: None,
        saved_aurora_id: saved.aurora_id.clone(),
        current_aurora_id: current.snapshot.aurora_id.clone(),
        identity: None,
        personality: None,
        memory: None,
    };
    if saved.aurora_id != current.snapshot.aurora_id {
        comparison.status = Verdict::Broken;
        comparison.reason = Some("другая идентичность".into());
        return comparison;
    }
    let parts = [
        (
            "идентичности",
            Some((saved.identity.events, saved.identity.head_hash.as_str())),
            &current.identity_hashes,
        ),
        (
            "личности",
            saved
                .personality
                .as_ref()
                .map(|p| (p.events, p.head_hash.as_str())),
            &current.personality_hashes,
        ),
        (
            "памяти",
            saved
                .memory
                .as_ref()
                .map(|m| (m.events, m.head_hash.as_str())),
            &current.memory_hashes,
        ),
    ];
    let mut reasons = Vec::new();
    let mut results = Vec::new();
    for (name, mark, hashes) in parts {
        let history = compare_history(mark, hashes);
        match history.result {
            Outcome::Lost => reasons.push(format!(
                "история {name}: утрачено событий — {}",
                history.saved_events - history.current_events
            )),
            Outcome::Diverged => reasons.push(format!(
                "история {name} разошлась со снимком (событие {})",
                history.saved_events
            )),
            Outcome::Identical | Outcome::Continued => {}
        }
        results.push(history);
    }
    comparison.status = if results.iter().any(|h| h.result.is_broken()) {
        Verdict::Broken
    } else if results.iter().any(|h| h.result == Outcome::Continued) {
        Verdict::Continued
    } else {
        Verdict::Identical
    };
    if !reasons.is_empty() {
        comparison.reason = Some(reasons.join("; "));
    }
    let mut results = results.into_iter();
    comparison.identity = results.next();
    comparison.personality = results.next();
    comparison.memory = results.next();
    comparison
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    const ID: &str = "01a25b85-d99d-70d5-95ae-8f018a389803";

    fn hash(n: u8) -> String {
        hex(&[n; 32])
    }

    fn chain(len: u8) -> Vec<String> {
        (1..=len).map(hash).collect()
    }

    fn current(identity: u8, personality: u8, memory: u8) -> Current {
        let snapshot = Snapshot {
            format: FORMAT,
            taken_at: "2026-12-09T00:00:00Z".into(),
            aurora_id: ID.into(),
            identity: IdentityPart {
                official_name: "Аврора".into(),
                identity_version: 1,
                key_version: 1,
                events: i64::from(identity),
                head_hash: hash(identity),
            },
            personality: (personality > 0).then(|| PersonalityPart {
                profile_version: i64::from(personality),
                events: i64::from(personality),
                head_hash: hash(personality),
            }),
            memory: (memory > 0).then(|| MemoryPart {
                memories: BTreeMap::from([("active".into(), usize::from(memory))]),
                links: 0,
                events: i64::from(memory),
                head_hash: hash(memory),
            }),
        };
        Current {
            snapshot,
            identity_hashes: chain(identity),
            personality_hashes: chain(personality),
            memory_hashes: chain(memory),
        }
    }

    #[test]
    fn same_state_is_identical() {
        let now = current(1, 2, 3);
        let result = compare(&now.snapshot, &now);
        assert_eq!(result.status, Verdict::Identical);
        assert_eq!(result.reason, None);
        assert_eq!(result.memory.unwrap().result, Outcome::Identical);
    }

    #[test]
    fn added_events_continue_the_history() {
        let saved = current(1, 2, 3).snapshot;
        let result = compare(&saved, &current(2, 2, 5));
        assert_eq!(result.status, Verdict::Continued);
        assert_eq!(result.identity.unwrap().result, Outcome::Continued);
        assert_eq!(result.personality.unwrap().result, Outcome::Identical);
        let memory = result.memory.unwrap();
        assert_eq!(
            (memory.result, memory.saved_events, memory.current_events),
            (Outcome::Continued, 3, 5)
        );
    }

    #[test]
    fn created_after_the_snapshot_is_continuation() {
        let saved = current(1, 0, 0).snapshot;
        let result = compare(&saved, &current(1, 1, 2));
        assert_eq!(result.status, Verdict::Continued);
        assert_eq!(result.memory.unwrap().saved_events, 0);
    }

    #[test]
    fn lost_events_break_continuity() {
        let saved = current(1, 2, 5).snapshot;
        let result = compare(&saved, &current(1, 2, 3));
        assert_eq!(result.status, Verdict::Broken);
        assert_eq!(result.memory.unwrap().result, Outcome::Lost);
        assert!(
            result
                .reason
                .unwrap()
                .contains("памяти: утрачено событий — 2")
        );
        // Утрата всей личности.
        let result = compare(&current(1, 2, 0).snapshot, &current(1, 0, 0));
        assert_eq!(result.personality.unwrap().result, Outcome::Lost);
    }

    #[test]
    fn a_different_event_at_the_saved_head_is_divergence() {
        let saved = current(1, 2, 3).snapshot;
        let mut now = current(1, 2, 4);
        now.memory_hashes[2] = hash(99);
        let result = compare(&saved, &now);
        assert_eq!(result.status, Verdict::Broken);
        assert_eq!(result.memory.unwrap().result, Outcome::Diverged);
    }

    #[test]
    fn another_identity_is_never_compared() {
        let mut saved = current(1, 2, 3).snapshot;
        saved.aurora_id = "01a25b88-1c6e-70ee-b19b-2e0624eba82e".into();
        let result = compare(&saved, &current(1, 2, 3));
        assert_eq!(result.status, Verdict::Broken);
        assert_eq!(result.identity, None);
        assert_eq!(result.reason.as_deref(), Some("другая идентичность"));
    }

    #[test]
    fn snapshot_round_trips_and_is_validated() {
        let saved = current(2, 1, 0).snapshot;
        let text = serde_json::to_string(&saved).unwrap();
        let parsed: Snapshot = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed, saved);
        assert!(validate(&parsed).is_ok());
        assert!(!text.contains("summary"), "в снимке нет содержания: {text}");

        let broken = |change: &dyn Fn(&mut Snapshot)| {
            let mut s = saved.clone();
            change(&mut s);
            validate(&s).unwrap_err()
        };
        broken(&|s| s.format = 2);
        broken(&|s| s.aurora_id = "не идентификатор".into());
        broken(&|s| s.identity.events = 0);
        broken(&|s| s.identity.head_hash = "ab".into());
        broken(&|s| s.identity.head_hash = hash(0xab).to_uppercase());
        // Неизвестные поля отклоняются.
        let extra = text.replacen('{', r#"{"extra":1,"#, 1);
        assert!(serde_json::from_str::<Snapshot>(&extra).is_err());
    }
}
