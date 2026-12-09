//! Область `personality`: история изменений личности и её вершина (`PERSONALITY_V1.md` §8).
//!
//! Слой хранит байты и не проверяет подписи и правила изменения: это делает `aurora-personality`.
//! Здесь — только ограничения формы, продублированные ограничениями базы.

use sqlx::PgConnection;
use uuid::Uuid;

use crate::error::StorageError;
use crate::identity::{EventRecord, validate_event_shape};

/// Наибольший размер полезной нагрузки события личности, байт (начальный профиль целиком — одно событие).
pub const MAX_PAYLOAD_LEN: usize = 64 * 1024;

/// Вершина истории личности.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeadRecord {
    pub aurora_id: Uuid,
    pub head_seq: i64,
    pub head_hash: Vec<u8>,
    /// Версия записи; растёт на 1 с каждым событием.
    pub version: i64,
}

type HeadRow = (Uuid, i64, Vec<u8>, i64);
type EventRow = (i64, Uuid, String, i64, Vec<u8>, Vec<u8>, Vec<u8>);

const EVENTS_SELECT: &str = "SELECT seq, event_id, event_type, \
     (extract(epoch FROM recorded_at) * 1000)::bigint, payload, hash, signature \
     FROM personality.events WHERE aurora_id = $1 ORDER BY seq";

fn head_from_row((aurora_id, head_seq, head_hash, version): HeadRow) -> HeadRecord {
    HeadRecord {
        aurora_id,
        head_seq,
        head_hash,
        version,
    }
}

fn event_from_row(row: EventRow) -> EventRecord {
    let (seq, event_id, event_type, recorded_at_ms, payload, hash, signature) = row;
    EventRecord {
        seq,
        event_id,
        event_type,
        recorded_at_ms,
        payload,
        hash,
        signature,
    }
}

fn validate_event(event: &EventRecord) -> Result<(), StorageError> {
    validate_event_shape(event, MAX_PAYLOAD_LEN, "событие личности")
}

/// Сведения о личности в базе, прочитанные напрямую (для `aurora-backup`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stored {
    /// В базе нет схемы `personality` (база до PHASE-06).
    NoSchema,
    /// Схема есть, но в ней нет ни вершины, ни событий этой идентичности.
    Empty,
    /// Вершина (если есть) и вся история.
    Present(Option<HeadRecord>, Vec<EventRecord>),
}

/// Читает вершину и всю историю личности идентичности `aurora_id`.
///
/// # Errors
/// Ошибки базы.
pub async fn read_all(conn: &mut PgConnection, aurora_id: Uuid) -> Result<Stored, StorageError> {
    let exists: bool = sqlx::query_scalar("SELECT to_regclass('personality.head') IS NOT NULL")
        .fetch_one(&mut *conn)
        .await?;
    if !exists {
        return Ok(Stored::NoSchema);
    }
    let mut repo = Personalities { conn };
    let head = repo.head(aurora_id).await?;
    let events = repo.events(aurora_id).await?;
    if head.is_none() && events.is_empty() {
        return Ok(Stored::Empty);
    }
    Ok(Stored::Present(head, events))
}

/// Репозиторий личности в рамках транзакции.
#[derive(Debug)]
pub struct Personalities<'t> {
    conn: &'t mut PgConnection,
}

impl<'t> Personalities<'t> {
    pub(crate) fn new(conn: &'t mut PgConnection) -> Self {
        Self { conn }
    }

    /// Вершина истории личности идентичности.
    ///
    /// # Errors
    /// Ошибки базы.
    pub async fn head(&mut self, aurora_id: Uuid) -> Result<Option<HeadRecord>, StorageError> {
        let row: Option<HeadRow> = sqlx::query_as(
            "SELECT aurora_id, head_seq, head_hash, version FROM personality.head WHERE aurora_id = $1",
        )
        .bind(aurora_id)
        .fetch_optional(&mut *self.conn)
        .await?;
        Ok(row.map(head_from_row))
    }

    /// История по порядку номеров.
    ///
    /// # Errors
    /// Ошибки базы.
    pub async fn events(&mut self, aurora_id: Uuid) -> Result<Vec<EventRecord>, StorageError> {
        let rows: Vec<EventRow> = sqlx::query_as(EVENTS_SELECT)
            .bind(aurora_id)
            .fetch_all(&mut *self.conn)
            .await?;
        Ok(rows.into_iter().map(event_from_row).collect())
    }

    /// Создаёт историю личности первым событием.
    ///
    /// # Errors
    /// [`StorageError::Conflict`] — личность уже создана; [`StorageError::Validation`]; ошибки базы
    /// (в том числе нарушение внешнего ключа — идентичности нет).
    pub async fn create(
        &mut self,
        aurora_id: Uuid,
        genesis: &EventRecord,
    ) -> Result<HeadRecord, StorageError> {
        validate_event(genesis)?;
        if genesis.seq != 1 {
            return Err(StorageError::Validation(
                "первое событие личности должно иметь номер 1".into(),
            ));
        }
        let row: Option<HeadRow> = sqlx::query_as(
            "INSERT INTO personality.head (aurora_id, head_seq, head_hash) VALUES ($1, 1, $2) \
             ON CONFLICT (aurora_id) DO NOTHING RETURNING aurora_id, head_seq, head_hash, version",
        )
        .bind(aurora_id)
        .bind(&genesis.hash)
        .fetch_optional(&mut *self.conn)
        .await?;
        let Some(row) = row else {
            return Err(StorageError::Conflict("личность уже создана".into()));
        };
        self.insert_event(aurora_id, genesis).await?;
        Ok(head_from_row(row))
    }

    /// Добавляет событие и переносит на него вершину. `expected_version` — версия вершины, которую видел
    /// вызывающий.
    ///
    /// # Errors
    /// [`StorageError::Conflict`] — история изменена другим участником; [`StorageError::NotFound`] —
    /// личности нет; [`StorageError::Validation`]; ошибки базы.
    pub async fn append(
        &mut self,
        aurora_id: Uuid,
        expected_version: i64,
        event: &EventRecord,
    ) -> Result<HeadRecord, StorageError> {
        validate_event(event)?;
        // Сначала вершина: условие по версии и номеру исключает потерю одновременного изменения.
        let row: Option<HeadRow> = sqlx::query_as(
            "UPDATE personality.head SET head_seq = $3, head_hash = $4, version = version + 1 \
             WHERE aurora_id = $1 AND version = $2 AND head_seq = $3 - 1 \
             RETURNING aurora_id, head_seq, head_hash, version",
        )
        .bind(aurora_id)
        .bind(expected_version)
        .bind(event.seq)
        .bind(&event.hash)
        .fetch_optional(&mut *self.conn)
        .await?;
        let Some(row) = row else {
            return match self.head(aurora_id).await? {
                Some(current) => Err(StorageError::Conflict(format!(
                    "личность: версия записи {}",
                    current.version
                ))),
                None => Err(StorageError::NotFound(format!("личность {aurora_id}"))),
            };
        };
        self.insert_event(aurora_id, event).await?;
        Ok(head_from_row(row))
    }

    async fn insert_event(
        &mut self,
        aurora_id: Uuid,
        event: &EventRecord,
    ) -> Result<(), StorageError> {
        sqlx::query(
            "INSERT INTO personality.events \
             (aurora_id, seq, event_id, event_type, recorded_at, payload, hash, signature) \
             VALUES ($1, $2, $3, $4, 'epoch'::timestamptz + $5 * interval '1 millisecond', $6, $7, $8)",
        )
        .bind(aurora_id)
        .bind(event.seq)
        .bind(event.event_id)
        .bind(&event.event_type)
        .bind(event.recorded_at_ms)
        .bind(&event.payload)
        .bind(&event.hash)
        .bind(&event.signature)
        .execute(&mut *self.conn)
        .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::{HASH_LEN, SIGNATURE_LEN};

    #[test]
    fn payload_limit_is_larger_than_identity_limit() {
        let mut event = EventRecord {
            seq: 1,
            event_id: Uuid::now_v7(),
            event_type: "profile.created".into(),
            recorded_at_ms: 0,
            payload: vec![b' '; MAX_PAYLOAD_LEN],
            hash: vec![0; HASH_LEN],
            signature: vec![0; SIGNATURE_LEN],
        };
        assert!(validate_event(&event).is_ok());
        event.payload.push(b' ');
        assert!(validate_event(&event).is_err());
    }
}
