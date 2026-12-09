//! Область `memory`: история изменений памяти, её вершина, текущее состояние воспоминаний и связей,
//! полнотекстовый поиск (`MEMORY_V1.md` §9, §12).
//!
//! Слой хранит данные и не проверяет подписи, хеши содержания и правила: это делает `aurora-memory`.
//! Здесь — ограничения формы, продублированные ограничениями базы.

use sqlx::PgConnection;
use uuid::Uuid;

use crate::error::StorageError;
use crate::identity::{EventRecord, validate_event_shape};
pub use crate::personality::HeadRecord;

/// Наибольший размер полезной нагрузки события памяти, байт (содержание в событие не входит).
pub const MAX_PAYLOAD_LEN: usize = 16 * 1024;
/// Наибольшее число результатов поиска.
pub const MAX_SEARCH_RESULTS: i64 = 100;

/// Содержание воспоминания (`MEMORY_V1.md` §2.1). У стёртого воспоминания его нет.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContentRow {
    pub nonce: Vec<u8>,
    pub summary: String,
    pub details: String,
    pub subject: Option<String>,
    pub attribute: Option<String>,
    pub value: Option<String>,
    pub participants: Vec<String>,
    pub source_ref: Option<String>,
}

/// Строка воспоминания. Перечисления — их текстовые имена (`MEMORY_V1.md` §2.2, §5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryRow {
    pub record_id: Uuid,
    pub recorded_seq: i64,
    pub recorded_at_ms: i64,
    pub kind: String,
    pub status: String,
    pub source: String,
    pub basis: String,
    pub confidence: Option<i16>,
    pub importance: i16,
    pub sensitivity: String,
    pub occurred_at_ms: Option<i64>,
    pub ended_at_ms: Option<i64>,
    pub supersedes: Option<Uuid>,
    pub sources: Vec<Uuid>,
    pub content_hash: Vec<u8>,
    pub content: Option<ContentRow>,
    pub dedup_hash: Option<Vec<u8>>,
}

/// Строка связи.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkRow {
    pub link_id: Uuid,
    pub from_id: Uuid,
    pub to_id: Uuid,
    pub link_type: String,
    pub created_seq: i64,
}

/// Условия поиска (`MEMORY_V1.md` §9). Пустые условия не ограничивают.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SearchQuery {
    /// Текст запроса (синтаксис `websearch_to_tsquery`: слова, «фразы в кавычках», `-исключение`, `or`).
    pub text: Option<String>,
    pub kind: Option<String>,
    /// Начало периода (по `occurred_at`, у остальных видов — по `recorded_at`), мс Unix, включительно.
    pub from_ms: Option<i64>,
    /// Конец периода, мс Unix, включительно.
    pub to_ms: Option<i64>,
    pub subject: Option<String>,
    pub attribute: Option<String>,
    /// Кроме действующих — архивные, забытые и заменённые (стёртые — никогда).
    pub include_inactive: bool,
    /// Число результатов: 1..=[`MAX_SEARCH_RESULTS`].
    pub limit: i64,
}

#[derive(sqlx::FromRow)]
struct Row {
    record_id: Uuid,
    recorded_seq: i64,
    recorded_at_ms: i64,
    kind: String,
    status: String,
    source: String,
    basis: String,
    confidence: Option<i16>,
    importance: i16,
    sensitivity: String,
    occurred_at_ms: Option<i64>,
    ended_at_ms: Option<i64>,
    supersedes: Option<Uuid>,
    sources: Vec<Uuid>,
    content_hash: Vec<u8>,
    nonce: Option<Vec<u8>>,
    summary: Option<String>,
    details: Option<String>,
    subject: Option<String>,
    attribute: Option<String>,
    value: Option<String>,
    participants: Option<Vec<String>>,
    source_ref: Option<String>,
    dedup_hash: Option<Vec<u8>>,
}

impl From<Row> for MemoryRow {
    fn from(row: Row) -> Self {
        let content = match (row.nonce, row.summary, row.details, row.participants) {
            (Some(nonce), Some(summary), Some(details), Some(participants)) => Some(ContentRow {
                nonce,
                summary,
                details,
                subject: row.subject,
                attribute: row.attribute,
                value: row.value,
                participants,
                source_ref: row.source_ref,
            }),
            // Ограничение базы `records_content_check` не допускает частичного содержания.
            _ => None,
        };
        Self {
            record_id: row.record_id,
            recorded_seq: row.recorded_seq,
            recorded_at_ms: row.recorded_at_ms,
            kind: row.kind,
            status: row.status,
            source: row.source,
            basis: row.basis,
            confidence: row.confidence,
            importance: row.importance,
            sensitivity: row.sensitivity,
            occurred_at_ms: row.occurred_at_ms,
            ended_at_ms: row.ended_at_ms,
            supersedes: row.supersedes,
            sources: row.sources,
            content_hash: row.content_hash,
            content,
            dedup_hash: row.dedup_hash,
        }
    }
}

/// Столбцы воспоминания; время — в мс Unix.
macro_rules! record_columns {
    () => {
        "record_id, recorded_seq, (extract(epoch FROM recorded_at) * 1000)::bigint AS recorded_at_ms, \
         kind, status, source, basis, confidence, importance, sensitivity, \
         (extract(epoch FROM occurred_at) * 1000)::bigint AS occurred_at_ms, \
         (extract(epoch FROM ended_at) * 1000)::bigint AS ended_at_ms, \
         supersedes, sources, content_hash, nonce, summary, details, subject, attribute, value, \
         participants, source_ref, dedup_hash"
    };
}

const RECORDS_SELECT: &str = concat!(
    "SELECT ",
    record_columns!(),
    " FROM memory.records WHERE aurora_id = $1 ORDER BY recorded_seq, record_id"
);

const RECORD_SELECT: &str = concat!(
    "SELECT ",
    record_columns!(),
    " FROM memory.records WHERE aurora_id = $1 AND record_id = $2"
);

const SEARCH_SELECT: &str = concat!(
    "SELECT ",
    record_columns!(),
    " FROM memory.records \
     WHERE aurora_id = $1 \
       AND ($2::text IS NULL OR search @@ websearch_to_tsquery('russian'::regconfig, $2)) \
       AND ($3::text IS NULL OR kind = $3) \
       AND ($4::bigint IS NULL OR coalesce(occurred_at, recorded_at) \
            >= 'epoch'::timestamptz + $4 * interval '1 millisecond') \
       AND ($5::bigint IS NULL OR coalesce(occurred_at, recorded_at) \
            <= 'epoch'::timestamptz + $5 * interval '1 millisecond') \
       AND ($6::text IS NULL OR subject = $6) \
       AND ($7::text IS NULL OR attribute = $7) \
       AND (status = 'active' OR ($8 AND status <> 'erased')) \
     ORDER BY \
       CASE WHEN $2::text IS NULL THEN 0 \
            ELSE ts_rank_cd(search, websearch_to_tsquery('russian'::regconfig, $2)) * (1 + importance / 100.0) \
       END DESC, \
       coalesce(occurred_at, recorded_at) DESC, record_id \
     LIMIT $9"
);

const EVENTS_SELECT: &str = "SELECT seq, event_id, event_type, \
     (extract(epoch FROM recorded_at) * 1000)::bigint, payload, hash, signature \
     FROM memory.events WHERE aurora_id = $1 ORDER BY seq";

type HeadRow = (Uuid, i64, Vec<u8>, i64);
type EventRow = (i64, Uuid, String, i64, Vec<u8>, Vec<u8>, Vec<u8>);
type LinkTuple = (Uuid, Uuid, Uuid, String, i64);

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

fn link_from_row((link_id, from_id, to_id, link_type, created_seq): LinkTuple) -> LinkRow {
    LinkRow {
        link_id,
        from_id,
        to_id,
        link_type,
        created_seq,
    }
}

fn validate_event(event: &EventRecord) -> Result<(), StorageError> {
    validate_event_shape(event, MAX_PAYLOAD_LEN, "событие памяти")
}

/// Память в базе, прочитанная целиком (для `aurora-memory` и `aurora-backup`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Snapshot {
    pub head: Option<HeadRecord>,
    pub events: Vec<EventRecord>,
    pub records: Vec<MemoryRow>,
    pub links: Vec<LinkRow>,
}

impl Snapshot {
    /// Нет ни вершины, ни событий, ни воспоминаний, ни связей.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.head.is_none()
            && self.events.is_empty()
            && self.records.is_empty()
            && self.links.is_empty()
    }
}

/// Сведения о памяти в базе, прочитанные напрямую (для `aurora-backup`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stored {
    /// В базе нет схемы `memory` (база до PHASE-07).
    NoSchema,
    /// Схема есть.
    Present(Snapshot),
}

/// Читает всю память идентичности `aurora_id`, если схема `memory` есть.
///
/// # Errors
/// Ошибки базы.
pub async fn read_all(conn: &mut PgConnection, aurora_id: Uuid) -> Result<Stored, StorageError> {
    let exists: bool = sqlx::query_scalar("SELECT to_regclass('memory.head') IS NOT NULL")
        .fetch_one(&mut *conn)
        .await?;
    if !exists {
        return Ok(Stored::NoSchema);
    }
    Ok(Stored::Present(
        Memories { conn }.snapshot(aurora_id).await?,
    ))
}

/// Репозиторий памяти в рамках транзакции.
#[derive(Debug)]
pub struct Memories<'t> {
    conn: &'t mut PgConnection,
}

impl<'t> Memories<'t> {
    pub(crate) fn new(conn: &'t mut PgConnection) -> Self {
        Self { conn }
    }

    /// Вся память идентичности: вершина, история, воспоминания, связи.
    ///
    /// # Errors
    /// Ошибки базы.
    pub async fn snapshot(&mut self, aurora_id: Uuid) -> Result<Snapshot, StorageError> {
        Ok(Snapshot {
            head: self.head(aurora_id).await?,
            events: self.events(aurora_id).await?,
            records: self.records(aurora_id).await?,
            links: self.links(aurora_id).await?,
        })
    }

    /// Вершина истории памяти.
    ///
    /// # Errors
    /// Ошибки базы.
    pub async fn head(&mut self, aurora_id: Uuid) -> Result<Option<HeadRecord>, StorageError> {
        let row: Option<HeadRow> = sqlx::query_as(
            "SELECT aurora_id, head_seq, head_hash, version FROM memory.head WHERE aurora_id = $1",
        )
        .bind(aurora_id)
        .fetch_optional(&mut *self.conn)
        .await?;
        Ok(row.map(head_from_row))
    }

    /// Время последнего события, мс Unix.
    ///
    /// # Errors
    /// Ошибки базы.
    pub async fn last_event_at_ms(&mut self, aurora_id: Uuid) -> Result<Option<i64>, StorageError> {
        Ok(sqlx::query_scalar(
            "SELECT (extract(epoch FROM max(recorded_at)) * 1000)::bigint FROM memory.events \
             WHERE aurora_id = $1",
        )
        .bind(aurora_id)
        .fetch_one(&mut *self.conn)
        .await?)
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

    /// Все воспоминания по порядку записи.
    ///
    /// # Errors
    /// Ошибки базы.
    pub async fn records(&mut self, aurora_id: Uuid) -> Result<Vec<MemoryRow>, StorageError> {
        let rows: Vec<Row> = sqlx::query_as(RECORDS_SELECT)
            .bind(aurora_id)
            .fetch_all(&mut *self.conn)
            .await?;
        Ok(rows.into_iter().map(MemoryRow::from).collect())
    }

    /// Одно воспоминание.
    ///
    /// # Errors
    /// Ошибки базы.
    pub async fn record(
        &mut self,
        aurora_id: Uuid,
        record_id: Uuid,
    ) -> Result<Option<MemoryRow>, StorageError> {
        let row: Option<Row> = sqlx::query_as(RECORD_SELECT)
            .bind(aurora_id)
            .bind(record_id)
            .fetch_optional(&mut *self.conn)
            .await?;
        Ok(row.map(MemoryRow::from))
    }

    /// Все связи по порядку создания.
    ///
    /// # Errors
    /// Ошибки базы.
    pub async fn links(&mut self, aurora_id: Uuid) -> Result<Vec<LinkRow>, StorageError> {
        let rows: Vec<LinkTuple> = sqlx::query_as(
            "SELECT link_id, from_id, to_id, link_type, created_seq FROM memory.links \
             WHERE aurora_id = $1 ORDER BY created_seq, link_id",
        )
        .bind(aurora_id)
        .fetch_all(&mut *self.conn)
        .await?;
        Ok(rows.into_iter().map(link_from_row).collect())
    }

    /// Поиск воспоминаний (`MEMORY_V1.md` §9).
    ///
    /// # Errors
    /// [`StorageError::Validation`] — число результатов вне 1..=[`MAX_SEARCH_RESULTS`]; ошибки базы.
    pub async fn search(
        &mut self,
        aurora_id: Uuid,
        query: &SearchQuery,
    ) -> Result<Vec<MemoryRow>, StorageError> {
        if !(1..=MAX_SEARCH_RESULTS).contains(&query.limit) {
            return Err(StorageError::Validation(format!(
                "число результатов поиска: от 1 до {MAX_SEARCH_RESULTS}"
            )));
        }
        let text = query
            .text
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty());
        let rows: Vec<Row> = sqlx::query_as(SEARCH_SELECT)
            .bind(aurora_id)
            .bind(text)
            .bind(query.kind.as_deref())
            .bind(query.from_ms)
            .bind(query.to_ms)
            .bind(query.subject.as_deref())
            .bind(query.attribute.as_deref())
            .bind(query.include_inactive)
            .bind(query.limit)
            .fetch_all(&mut *self.conn)
            .await?;
        Ok(rows.into_iter().map(MemoryRow::from).collect())
    }

    /// Добавляет событие и переносит на него вершину. `expected_version` — версия вершины, которую видел
    /// вызывающий; `None` — истории ещё нет (первое событие).
    ///
    /// # Errors
    /// [`StorageError::Conflict`] — история изменена другим участником; [`StorageError::Validation`];
    /// ошибки базы (в том числе нарушение внешнего ключа — идентичности нет).
    pub async fn append(
        &mut self,
        aurora_id: Uuid,
        expected_version: Option<i64>,
        event: &EventRecord,
    ) -> Result<HeadRecord, StorageError> {
        validate_event(event)?;
        let row: Option<HeadRow> = match expected_version {
            None => {
                if event.seq != 1 {
                    return Err(StorageError::Validation(
                        "первое событие памяти должно иметь номер 1".into(),
                    ));
                }
                sqlx::query_as(
                    "INSERT INTO memory.head (aurora_id, head_seq, head_hash) VALUES ($1, 1, $2) \
                     ON CONFLICT (aurora_id) DO NOTHING RETURNING aurora_id, head_seq, head_hash, version",
                )
                .bind(aurora_id)
                .bind(&event.hash)
                .fetch_optional(&mut *self.conn)
                .await?
            }
            // Сначала вершина: условие по версии и номеру исключает потерю одновременного изменения.
            Some(version) => {
                sqlx::query_as(
                    "UPDATE memory.head SET head_seq = $3, head_hash = $4, version = version + 1 \
                     WHERE aurora_id = $1 AND version = $2 AND head_seq = $3 - 1 \
                     RETURNING aurora_id, head_seq, head_hash, version",
                )
                .bind(aurora_id)
                .bind(version)
                .bind(event.seq)
                .bind(&event.hash)
                .fetch_optional(&mut *self.conn)
                .await?
            }
        };
        let Some(row) = row else {
            return Err(StorageError::Conflict(
                "память изменена одновременно другим участником".into(),
            ));
        };
        sqlx::query(
            "INSERT INTO memory.events \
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
        Ok(head_from_row(row))
    }

    /// Добавляет воспоминание.
    ///
    /// # Errors
    /// [`StorageError::Conflict`] — уже есть действующее воспоминание с тем же ключом дубликата;
    /// ошибки базы (в том числе нарушение ограничений).
    pub async fn insert_record(
        &mut self,
        aurora_id: Uuid,
        row: &MemoryRow,
    ) -> Result<(), StorageError> {
        let content = row.content.as_ref();
        let result = sqlx::query(
            "INSERT INTO memory.records (record_id, aurora_id, recorded_seq, recorded_at, kind, status, \
             source, basis, confidence, importance, sensitivity, occurred_at, ended_at, supersedes, sources, \
             content_hash, nonce, summary, details, subject, attribute, value, participants, source_ref, \
             dedup_hash) \
             VALUES ($1, $2, $3, 'epoch'::timestamptz + $4 * interval '1 millisecond', $5, $6, $7, $8, $9, \
             $10, $11, 'epoch'::timestamptz + $12 * interval '1 millisecond', \
             'epoch'::timestamptz + $13 * interval '1 millisecond', $14, $15, $16, $17, $18, $19, $20, $21, \
             $22, $23, $24, $25)",
        )
        .bind(row.record_id)
        .bind(aurora_id)
        .bind(row.recorded_seq)
        .bind(row.recorded_at_ms)
        .bind(&row.kind)
        .bind(&row.status)
        .bind(&row.source)
        .bind(&row.basis)
        .bind(row.confidence)
        .bind(row.importance)
        .bind(&row.sensitivity)
        .bind(row.occurred_at_ms)
        .bind(row.ended_at_ms)
        .bind(row.supersedes)
        .bind(&row.sources)
        .bind(&row.content_hash)
        .bind(content.map(|c| &c.nonce))
        .bind(content.map(|c| &c.summary))
        .bind(content.map(|c| &c.details))
        .bind(content.and_then(|c| c.subject.as_ref()))
        .bind(content.and_then(|c| c.attribute.as_ref()))
        .bind(content.and_then(|c| c.value.as_ref()))
        .bind(content.map(|c| &c.participants))
        .bind(content.and_then(|c| c.source_ref.as_ref()))
        .bind(row.dedup_hash.as_ref())
        .execute(&mut *self.conn)
        .await;
        unique_conflict(result, "такое воспоминание уже есть среди действующих").map(|_| ())
    }

    /// Меняет состояние воспоминания (не стирание).
    ///
    /// # Errors
    /// [`StorageError::NotFound`]; [`StorageError::Conflict`] — возврат создал бы дубликат действующего;
    /// [`StorageError::Validation`] — `erased` (для стирания — [`Self::erase`]); ошибки базы.
    pub async fn set_status(
        &mut self,
        aurora_id: Uuid,
        record_id: Uuid,
        status: &str,
    ) -> Result<(), StorageError> {
        if status == "erased" {
            return Err(StorageError::Validation(
                "стирание выполняется отдельной операцией".into(),
            ));
        }
        let result = sqlx::query(
            "UPDATE memory.records SET status = $3, version = version + 1 \
             WHERE aurora_id = $1 AND record_id = $2 AND status <> 'erased'",
        )
        .bind(aurora_id)
        .bind(record_id)
        .bind(status)
        .execute(&mut *self.conn)
        .await;
        let done = unique_conflict(
            result.map(|r| r.rows_affected()),
            "такое воспоминание уже есть среди действующих",
        )?;
        if done == 0 {
            return Err(StorageError::NotFound(format!("воспоминание {record_id}")));
        }
        Ok(())
    }

    /// Стирает содержание воспоминания (`MEMORY_V1.md` §6.4).
    ///
    /// # Errors
    /// [`StorageError::NotFound`] — нет такого нестёртого воспоминания; ошибки базы.
    pub async fn erase(&mut self, aurora_id: Uuid, record_id: Uuid) -> Result<(), StorageError> {
        let done = sqlx::query(
            "UPDATE memory.records SET status = 'erased', nonce = NULL, summary = NULL, details = NULL, \
             subject = NULL, attribute = NULL, value = NULL, participants = NULL, source_ref = NULL, \
             dedup_hash = NULL, version = version + 1 \
             WHERE aurora_id = $1 AND record_id = $2 AND status <> 'erased'",
        )
        .bind(aurora_id)
        .bind(record_id)
        .execute(&mut *self.conn)
        .await?
        .rows_affected();
        if done == 0 {
            return Err(StorageError::NotFound(format!("воспоминание {record_id}")));
        }
        Ok(())
    }

    /// Добавляет связь.
    ///
    /// # Errors
    /// [`StorageError::Conflict`] — такая связь уже есть; ошибки базы.
    pub async fn insert_link(
        &mut self,
        aurora_id: Uuid,
        link: &LinkRow,
    ) -> Result<(), StorageError> {
        let result = sqlx::query(
            "INSERT INTO memory.links (link_id, aurora_id, from_id, to_id, link_type, created_seq) \
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(link.link_id)
        .bind(aurora_id)
        .bind(link.from_id)
        .bind(link.to_id)
        .bind(&link.link_type)
        .bind(link.created_seq)
        .execute(&mut *self.conn)
        .await;
        unique_conflict(result, "такая связь уже есть").map(|_| ())
    }
}

/// Нарушение уникальности — [`StorageError::Conflict`] с сообщением `message`.
fn unique_conflict<T>(result: Result<T, sqlx::Error>, message: &str) -> Result<T, StorageError> {
    match result {
        Err(sqlx::Error::Database(e)) if e.is_unique_violation() => {
            Err(StorageError::Conflict(message.into()))
        }
        other => Ok(other?),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::{HASH_LEN, SIGNATURE_LEN};

    #[test]
    fn payload_limit() {
        let mut event = EventRecord {
            seq: 1,
            event_id: Uuid::now_v7(),
            event_type: "memory.recorded".into(),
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
