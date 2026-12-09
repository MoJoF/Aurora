//! Область `intelligence`: журнал обращений к моделям (`AI_GATEWAY_V1.md` §10).
//!
//! Текст запроса и ответа не хранится. Журнал только дополняется: у ядра нет `UPDATE` и `DELETE`.

use sqlx::PgConnection;
use uuid::Uuid;

use crate::error::StorageError;

/// Наибольшее число попыток в одном обращении.
pub const MAX_ATTEMPTS: usize = 100;
/// Наибольшее число строк в выборке журнала.
pub const MAX_LIST: i64 = 1000;

/// Попытка обращения к модели.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttemptRow {
    pub model_id: String,
    /// Номер попытки к этой модели, с 1.
    pub number: i16,
    /// Класс ошибки; `None` — успех.
    pub error: Option<String>,
    pub duration_ms: i64,
}

/// Запись журнала: одно обращение к шлюзу моделей.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestRow {
    pub request_id: Uuid,
    pub correlation_id: Uuid,
    /// `owner` или `aurora`.
    pub initiator: String,
    pub model_id: Option<String>,
    pub provider_model: Option<String>,
    /// `ok` или класс ошибки; `no_model` — ни одна модель не подошла.
    pub outcome: String,
    pub input_cached_tokens: i64,
    pub input_uncached_tokens: i64,
    pub output_tokens: i64,
    pub reasoning_tokens: i64,
    pub cost_micro: i64,
    pub currency: Option<String>,
    pub duration_ms: i64,
    pub flags: Vec<String>,
    pub excluded_personal: i32,
    /// Попытки по порядку.
    pub attempts: Vec<AttemptRow>,
}

/// Запись журнала с временем записи.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredRequest {
    pub recorded_at_ms: i64,
    pub row: RequestRow,
}

/// Итог за день (UTC) по модели и валюте.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct UsageRow {
    /// `ГГГГ-ММ-ДД`, UTC.
    pub day: String,
    pub model_id: Option<String>,
    pub currency: Option<String>,
    pub requests: i64,
    /// Обращений без ответа.
    pub failed: i64,
    pub input_cached_tokens: i64,
    pub input_uncached_tokens: i64,
    pub output_tokens: i64,
    pub reasoning_tokens: i64,
    pub cost_micro: i64,
}

#[derive(sqlx::FromRow)]
struct Row {
    request_id: Uuid,
    recorded_at_ms: i64,
    correlation_id: Uuid,
    initiator: String,
    model_id: Option<String>,
    provider_model: Option<String>,
    outcome: String,
    input_cached_tokens: i64,
    input_uncached_tokens: i64,
    output_tokens: i64,
    reasoning_tokens: i64,
    cost_micro: i64,
    currency: Option<String>,
    duration_ms: i64,
    flags: Vec<String>,
    excluded_personal: i32,
}

#[derive(sqlx::FromRow)]
struct AttemptDbRow {
    request_id: Uuid,
    model_id: String,
    number: i16,
    error: Option<String>,
    duration_ms: i64,
}

fn validate(row: &RequestRow) -> Result<(), StorageError> {
    if row.attempts.len() > MAX_ATTEMPTS {
        return Err(StorageError::Validation(format!(
            "попыток в обращении больше {MAX_ATTEMPTS}"
        )));
    }
    let counters = [
        row.input_cached_tokens,
        row.input_uncached_tokens,
        row.output_tokens,
        row.reasoning_tokens,
        row.cost_micro,
        row.duration_ms,
        i64::from(row.excluded_personal),
    ];
    if counters.iter().any(|v| *v < 0) || row.attempts.iter().any(|a| a.duration_ms < 0) {
        return Err(StorageError::Validation(
            "счётчики журнала обращений не могут быть отрицательными".into(),
        ));
    }
    Ok(())
}

/// Журнал обращений в рамках транзакции.
#[derive(Debug)]
pub struct Requests<'t> {
    conn: &'t mut PgConnection,
}

impl<'t> Requests<'t> {
    pub(crate) fn new(conn: &'t mut PgConnection) -> Self {
        Self { conn }
    }

    /// Записывает обращение и его попытки. Время записи — часы базы.
    ///
    /// # Errors
    /// [`StorageError::Validation`] — недопустимые значения (в том числе ограничения базы);
    /// [`StorageError::Conflict`] — запись с таким `request_id` уже есть; ошибки базы.
    pub async fn insert(&mut self, aurora_id: Uuid, row: &RequestRow) -> Result<(), StorageError> {
        validate(row)?;
        sqlx::query(
            "INSERT INTO intelligence.requests (request_id, aurora_id, correlation_id, initiator, model_id, \
             provider_model, outcome, input_cached_tokens, input_uncached_tokens, output_tokens, \
             reasoning_tokens, cost_micro, currency, duration_ms, flags, excluded_personal) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16)",
        )
        .bind(row.request_id)
        .bind(aurora_id)
        .bind(row.correlation_id)
        .bind(&row.initiator)
        .bind(row.model_id.as_deref())
        .bind(row.provider_model.as_deref())
        .bind(&row.outcome)
        .bind(row.input_cached_tokens)
        .bind(row.input_uncached_tokens)
        .bind(row.output_tokens)
        .bind(row.reasoning_tokens)
        .bind(row.cost_micro)
        .bind(row.currency.as_deref())
        .bind(row.duration_ms)
        .bind(&row.flags)
        .bind(row.excluded_personal)
        .execute(&mut *self.conn)
        .await?;
        for (index, attempt) in row.attempts.iter().enumerate() {
            let position = i16::try_from(index + 1)
                .map_err(|_| StorageError::Validation("слишком много попыток".into()))?;
            sqlx::query(
                "INSERT INTO intelligence.attempts (request_id, position, model_id, number, error, duration_ms) \
                 VALUES ($1, $2, $3, $4, $5, $6)",
            )
            .bind(row.request_id)
            .bind(position)
            .bind(&attempt.model_id)
            .bind(attempt.number)
            .bind(attempt.error.as_deref())
            .bind(attempt.duration_ms)
            .execute(&mut *self.conn)
            .await?;
        }
        Ok(())
    }

    /// Записи за период `[from_ms, to_ms)` (мс Unix; `None` — без границы), от старых к новым, не больше
    /// `limit`.
    ///
    /// # Errors
    /// [`StorageError::Validation`] — `limit` вне 1..=[`MAX_LIST`]; ошибки базы.
    pub async fn list(
        &mut self,
        aurora_id: Uuid,
        from_ms: Option<i64>,
        to_ms: Option<i64>,
        limit: i64,
    ) -> Result<Vec<StoredRequest>, StorageError> {
        if !(1..=MAX_LIST).contains(&limit) {
            return Err(StorageError::Validation(format!(
                "число записей: от 1 до {MAX_LIST}"
            )));
        }
        let rows: Vec<Row> = sqlx::query_as(
            "SELECT request_id, (extract(epoch FROM recorded_at) * 1000)::bigint AS recorded_at_ms, \
             correlation_id, initiator, model_id, provider_model, outcome, input_cached_tokens, \
             input_uncached_tokens, output_tokens, reasoning_tokens, cost_micro, currency, duration_ms, flags, \
             excluded_personal \
             FROM intelligence.requests \
             WHERE aurora_id = $1 \
             AND ($2::bigint IS NULL OR recorded_at >= 'epoch'::timestamptz + $2 * interval '1 millisecond') \
             AND ($3::bigint IS NULL OR recorded_at < 'epoch'::timestamptz + $3 * interval '1 millisecond') \
             ORDER BY recorded_at, request_id LIMIT $4",
        )
        .bind(aurora_id)
        .bind(from_ms)
        .bind(to_ms)
        .bind(limit)
        .fetch_all(&mut *self.conn)
        .await?;
        let ids: Vec<Uuid> = rows.iter().map(|r| r.request_id).collect();
        let attempts: Vec<AttemptDbRow> = sqlx::query_as(
            "SELECT request_id, model_id, number, error, duration_ms FROM intelligence.attempts \
             WHERE request_id = ANY($1) ORDER BY request_id, position",
        )
        .bind(&ids)
        .fetch_all(&mut *self.conn)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| StoredRequest {
                recorded_at_ms: r.recorded_at_ms,
                row: RequestRow {
                    attempts: attempts
                        .iter()
                        .filter(|a| a.request_id == r.request_id)
                        .map(|a| AttemptRow {
                            model_id: a.model_id.clone(),
                            number: a.number,
                            error: a.error.clone(),
                            duration_ms: a.duration_ms,
                        })
                        .collect(),
                    request_id: r.request_id,
                    correlation_id: r.correlation_id,
                    initiator: r.initiator,
                    model_id: r.model_id,
                    provider_model: r.provider_model,
                    outcome: r.outcome,
                    input_cached_tokens: r.input_cached_tokens,
                    input_uncached_tokens: r.input_uncached_tokens,
                    output_tokens: r.output_tokens,
                    reasoning_tokens: r.reasoning_tokens,
                    cost_micro: r.cost_micro,
                    currency: r.currency,
                    duration_ms: r.duration_ms,
                    flags: r.flags,
                    excluded_personal: r.excluded_personal,
                },
            })
            .collect())
    }

    /// Итоги по дням (UTC), моделям и валютам за период `[from_ms, to_ms)`.
    ///
    /// # Errors
    /// Ошибки базы.
    pub async fn usage(
        &mut self,
        aurora_id: Uuid,
        from_ms: Option<i64>,
        to_ms: Option<i64>,
    ) -> Result<Vec<UsageRow>, StorageError> {
        Ok(sqlx::query_as(
            "SELECT to_char(recorded_at AT TIME ZONE 'UTC', 'YYYY-MM-DD') AS day, model_id, currency, \
             count(*)::bigint AS requests, \
             (count(*) FILTER (WHERE outcome <> 'ok'))::bigint AS failed, \
             sum(input_cached_tokens)::bigint AS input_cached_tokens, \
             sum(input_uncached_tokens)::bigint AS input_uncached_tokens, \
             sum(output_tokens)::bigint AS output_tokens, \
             sum(reasoning_tokens)::bigint AS reasoning_tokens, \
             sum(cost_micro)::bigint AS cost_micro \
             FROM intelligence.requests \
             WHERE aurora_id = $1 \
             AND ($2::bigint IS NULL OR recorded_at >= 'epoch'::timestamptz + $2 * interval '1 millisecond') \
             AND ($3::bigint IS NULL OR recorded_at < 'epoch'::timestamptz + $3 * interval '1 millisecond') \
             GROUP BY 1, 2, 3 ORDER BY 1, 2 NULLS FIRST, 3 NULLS FIRST",
        )
        .bind(aurora_id)
        .bind(from_ms)
        .bind(to_ms)
        .fetch_all(&mut *self.conn)
        .await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row() -> RequestRow {
        RequestRow {
            request_id: Uuid::now_v7(),
            correlation_id: Uuid::now_v7(),
            initiator: "owner".into(),
            model_id: Some("a".into()),
            provider_model: Some("a".into()),
            outcome: "ok".into(),
            input_cached_tokens: 0,
            input_uncached_tokens: 1,
            output_tokens: 1,
            reasoning_tokens: 0,
            cost_micro: 1,
            currency: Some("USD".into()),
            duration_ms: 1,
            flags: vec![],
            excluded_personal: 0,
            attempts: vec![],
        }
    }

    #[test]
    fn negative_counters_are_rejected() {
        assert!(validate(&row()).is_ok());
        let mut bad = row();
        bad.cost_micro = -1;
        assert!(matches!(validate(&bad), Err(StorageError::Validation(_))));
        let mut bad = row();
        bad.attempts = vec![
            AttemptRow {
                model_id: "a".into(),
                number: 1,
                error: None,
                duration_ms: 0,
            };
            MAX_ATTEMPTS + 1
        ];
        assert!(matches!(validate(&bad), Err(StorageError::Validation(_))));
    }
}
