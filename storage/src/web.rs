//! Область `web`: учётные данные владельца, сессии, аудит входа, подписки на уведомления адаптера веб-канала
//! (`COMMUNICATION_V1.md` §7, §9).
//!
//! Пишет только адаптер (роль `aurora_web`). Время передаёт вызывающий (мс Unix): правила сроков и
//! блокировок проверяются в адаптере и тестируются без часов базы.

use sqlx::PgConnection;
use uuid::Uuid;

use crate::error::StorageError;

/// Наибольшее число строк в одной выборке.
pub const MAX_LIST: i64 = 500;

/// Учётные данные владельца.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct OwnerRow {
    /// Хеш Argon2id в формате PHC.
    pub password_hash: String,
    /// Зашифрованный секрет TOTP.
    pub totp_secret: Vec<u8>,
    pub totp_confirmed: bool,
    pub totp_last_step: i64,
    pub failures: i32,
    pub locked_until_ms: Option<i64>,
}

/// Сессия.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct SessionRow {
    pub token_hash: Vec<u8>,
    pub created_at_ms: i64,
    pub last_seen_at_ms: i64,
    pub expires_at_ms: i64,
    pub user_agent: Option<String>,
}

/// Событие входа.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct AuthEventRow {
    pub event_id: i64,
    pub recorded_at_ms: i64,
    pub event: String,
    pub address: Option<String>,
    pub user_agent: Option<String>,
}

/// Подписка Web Push.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct PushSubscriptionRow {
    pub subscription_id: Uuid,
    pub endpoint: String,
    /// Открытый ключ браузера P-256 (несжатая точка, 65 байт).
    pub p256dh: Vec<u8>,
    /// Секрет аутентификации (16 байт).
    pub auth: Vec<u8>,
    pub user_agent: Option<String>,
}

const MS: &str = "'epoch'::timestamptz + $%d * interval '1 millisecond'";

fn at(n: u8) -> String {
    MS.replace("%d", &n.to_string())
}

fn check_limit(limit: i64) -> Result<(), StorageError> {
    if (1..=MAX_LIST).contains(&limit) {
        Ok(())
    } else {
        Err(StorageError::Validation(format!(
            "размер выборки — от 1 до {MAX_LIST}"
        )))
    }
}

/// Данные адаптера веб-канала в рамках транзакции.
#[derive(Debug)]
pub struct Web<'t> {
    conn: &'t mut PgConnection,
}

impl<'t> Web<'t> {
    pub(crate) fn new(conn: &'t mut PgConnection) -> Self {
        Self { conn }
    }

    /// Учётные данные владельца; `None` — не заданы.
    ///
    /// # Errors
    /// Ошибки базы.
    pub async fn owner(&mut self) -> Result<Option<OwnerRow>, StorageError> {
        Ok(sqlx::query_as(
            "SELECT password_hash, totp_secret, totp_confirmed, totp_last_step, failures, \
             (extract(epoch FROM locked_until) * 1000)::bigint AS locked_until_ms FROM web.owner WHERE id = 1 \
             FOR UPDATE",
        )
        .fetch_optional(&mut *self.conn)
        .await?)
    }

    /// Задаёт учётные данные владельца заново: TOTP не подтверждён, счётчик неудач сброшен.
    ///
    /// # Errors
    /// [`StorageError::Validation`] — значения не проходят ограничения базы; ошибки базы.
    pub async fn set_owner(
        &mut self,
        password_hash: &str,
        totp_secret: &[u8],
    ) -> Result<(), StorageError> {
        sqlx::query(
            "INSERT INTO web.owner (id, password_hash, totp_secret) VALUES (1, $1, $2) \
             ON CONFLICT (id) DO UPDATE SET password_hash = EXCLUDED.password_hash, \
             totp_secret = EXCLUDED.totp_secret, totp_confirmed = false, totp_last_step = 0, failures = 0, \
             locked_until = NULL, updated_at = now()",
        )
        .bind(password_hash)
        .bind(totp_secret)
        .execute(&mut *self.conn)
        .await?;
        Ok(())
    }

    /// Принимает шаг TOTP, если он больше последнего принятого (каждый код — один раз); подтверждает TOTP.
    /// `false` — шаг уже использован или владелец не задан.
    ///
    /// # Errors
    /// Ошибки базы.
    pub async fn accept_totp_step(&mut self, step: i64) -> Result<bool, StorageError> {
        let done = sqlx::query(
            "UPDATE web.owner SET totp_last_step = $1, totp_confirmed = true, updated_at = now() \
             WHERE id = 1 AND totp_last_step < $1",
        )
        .bind(step)
        .execute(&mut *self.conn)
        .await?;
        Ok(done.rows_affected() == 1)
    }

    /// Записывает состояние попыток входа: число неудач подряд и блокировку.
    ///
    /// # Errors
    /// [`StorageError::Validation`] — отрицательное число неудач; ошибки базы.
    pub async fn set_failures(
        &mut self,
        failures: i32,
        locked_until_ms: Option<i64>,
    ) -> Result<(), StorageError> {
        let sql = format!(
            "UPDATE web.owner SET failures = $1, locked_until = CASE WHEN $2::bigint IS NULL THEN NULL \
             ELSE {} END, updated_at = now() WHERE id = 1",
            at(2)
        );
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(failures)
            .bind(locked_until_ms)
            .execute(&mut *self.conn)
            .await?;
        Ok(())
    }

    /// Создаёт сессию.
    ///
    /// # Errors
    /// [`StorageError::Validation`] — неверная длина хеша или сроки; [`StorageError::Conflict`] — такой
    /// хеш уже есть; ошибки базы.
    pub async fn create_session(&mut self, session: &SessionRow) -> Result<(), StorageError> {
        let sql = format!(
            "INSERT INTO web.sessions (token_hash, created_at, last_seen_at, expires_at, user_agent) \
             VALUES ($1, {}, {}, {}, $5)",
            at(2),
            at(3),
            at(4)
        );
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(&session.token_hash)
            .bind(session.created_at_ms)
            .bind(session.last_seen_at_ms)
            .bind(session.expires_at_ms)
            .bind(session.user_agent.as_deref())
            .execute(&mut *self.conn)
            .await?;
        Ok(())
    }

    /// Сессия по хешу токена.
    ///
    /// # Errors
    /// Ошибки базы.
    pub async fn session(&mut self, token_hash: &[u8]) -> Result<Option<SessionRow>, StorageError> {
        Ok(sqlx::query_as(
            "SELECT token_hash, (extract(epoch FROM created_at) * 1000)::bigint AS created_at_ms, \
             (extract(epoch FROM last_seen_at) * 1000)::bigint AS last_seen_at_ms, \
             (extract(epoch FROM expires_at) * 1000)::bigint AS expires_at_ms, user_agent \
             FROM web.sessions WHERE token_hash = $1",
        )
        .bind(token_hash)
        .fetch_optional(&mut *self.conn)
        .await?)
    }

    /// Обновляет время последнего обращения и срок сессии.
    ///
    /// # Errors
    /// [`StorageError::Validation`] — сроки нарушают ограничения; ошибки базы.
    pub async fn touch_session(
        &mut self,
        token_hash: &[u8],
        last_seen_at_ms: i64,
        expires_at_ms: i64,
    ) -> Result<bool, StorageError> {
        let sql = format!(
            "UPDATE web.sessions SET last_seen_at = {}, expires_at = {} WHERE token_hash = $1",
            at(2),
            at(3)
        );
        let done = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(token_hash)
            .bind(last_seen_at_ms)
            .bind(expires_at_ms)
            .execute(&mut *self.conn)
            .await?;
        Ok(done.rows_affected() == 1)
    }

    /// Завершает сессию. `false` — её не было.
    ///
    /// # Errors
    /// Ошибки базы.
    pub async fn delete_session(&mut self, token_hash: &[u8]) -> Result<bool, StorageError> {
        let done = sqlx::query("DELETE FROM web.sessions WHERE token_hash = $1")
            .bind(token_hash)
            .execute(&mut *self.conn)
            .await?;
        Ok(done.rows_affected() == 1)
    }

    /// Завершает все сессии; возвращает их число.
    ///
    /// # Errors
    /// Ошибки базы.
    pub async fn delete_all_sessions(&mut self) -> Result<u64, StorageError> {
        Ok(sqlx::query("DELETE FROM web.sessions")
            .execute(&mut *self.conn)
            .await?
            .rows_affected())
    }

    /// Удаляет истёкшие к `now_ms` сессии; возвращает их число.
    ///
    /// # Errors
    /// Ошибки базы.
    pub async fn delete_expired_sessions(&mut self, now_ms: i64) -> Result<u64, StorageError> {
        let sql = format!("DELETE FROM web.sessions WHERE expires_at <= {}", at(1));
        Ok(sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(now_ms)
            .execute(&mut *self.conn)
            .await?
            .rows_affected())
    }

    /// Действующие сессии, новые сверху.
    ///
    /// # Errors
    /// [`StorageError::Validation`] — `limit` вне 1..=[`MAX_LIST`]; ошибки базы.
    pub async fn sessions(&mut self, limit: i64) -> Result<Vec<SessionRow>, StorageError> {
        check_limit(limit)?;
        Ok(sqlx::query_as(
            "SELECT token_hash, (extract(epoch FROM created_at) * 1000)::bigint AS created_at_ms, \
             (extract(epoch FROM last_seen_at) * 1000)::bigint AS last_seen_at_ms, \
             (extract(epoch FROM expires_at) * 1000)::bigint AS expires_at_ms, user_agent \
             FROM web.sessions ORDER BY created_at DESC LIMIT $1",
        )
        .bind(limit)
        .fetch_all(&mut *self.conn)
        .await?)
    }

    /// Записывает событие входа (только дополнение).
    ///
    /// # Errors
    /// [`StorageError::Validation`] — неизвестное событие или слишком длинные поля; ошибки базы.
    pub async fn record_auth_event(
        &mut self,
        event: &str,
        address: Option<&str>,
        user_agent: Option<&str>,
    ) -> Result<(), StorageError> {
        sqlx::query("INSERT INTO web.auth_events (event, address, user_agent) VALUES ($1, $2, $3)")
            .bind(event)
            .bind(address)
            .bind(user_agent)
            .execute(&mut *self.conn)
            .await?;
        Ok(())
    }

    /// Последние события входа, новые сверху.
    ///
    /// # Errors
    /// [`StorageError::Validation`] — `limit` вне 1..=[`MAX_LIST`]; ошибки базы.
    pub async fn auth_events(&mut self, limit: i64) -> Result<Vec<AuthEventRow>, StorageError> {
        check_limit(limit)?;
        Ok(sqlx::query_as(
            "SELECT event_id, (extract(epoch FROM recorded_at) * 1000)::bigint AS recorded_at_ms, event, \
             address, user_agent FROM web.auth_events ORDER BY event_id DESC LIMIT $1",
        )
        .bind(limit)
        .fetch_all(&mut *self.conn)
        .await?)
    }

    /// Сохраняет подписку; та же служба доставки (`endpoint`) — замена ключей.
    ///
    /// # Errors
    /// [`StorageError::Validation`] — адрес не `https://` или неверная длина ключей; ошибки базы.
    pub async fn save_subscription(
        &mut self,
        subscription: &PushSubscriptionRow,
    ) -> Result<(), StorageError> {
        sqlx::query(
            "INSERT INTO web.push_subscriptions (subscription_id, endpoint, p256dh, auth, user_agent) \
             VALUES ($1, $2, $3, $4, $5) ON CONFLICT (endpoint) DO UPDATE SET p256dh = EXCLUDED.p256dh, \
             auth = EXCLUDED.auth, user_agent = EXCLUDED.user_agent",
        )
        .bind(subscription.subscription_id)
        .bind(&subscription.endpoint)
        .bind(&subscription.p256dh)
        .bind(&subscription.auth)
        .bind(subscription.user_agent.as_deref())
        .execute(&mut *self.conn)
        .await?;
        Ok(())
    }

    /// Все подписки.
    ///
    /// # Errors
    /// Ошибки базы.
    pub async fn subscriptions(&mut self) -> Result<Vec<PushSubscriptionRow>, StorageError> {
        Ok(sqlx::query_as(
            "SELECT subscription_id, endpoint, p256dh, auth, user_agent FROM web.push_subscriptions \
             ORDER BY created_at",
        )
        .fetch_all(&mut *self.conn)
        .await?)
    }

    /// Удаляет подписку по адресу службы доставки. `false` — её не было.
    ///
    /// # Errors
    /// Ошибки базы.
    pub async fn delete_subscription(&mut self, endpoint: &str) -> Result<bool, StorageError> {
        let done = sqlx::query("DELETE FROM web.push_subscriptions WHERE endpoint = $1")
            .bind(endpoint)
            .execute(&mut *self.conn)
            .await?;
        Ok(done.rows_affected() == 1)
    }

    /// Удаляет все подписки; возвращает их число.
    ///
    /// # Errors
    /// Ошибки базы.
    pub async fn delete_all_subscriptions(&mut self) -> Result<u64, StorageError> {
        Ok(sqlx::query("DELETE FROM web.push_subscriptions")
            .execute(&mut *self.conn)
            .await?
            .rows_affected())
    }

    /// Номер последнего доставленного уведомления ядра.
    ///
    /// # Errors
    /// Ошибки базы.
    pub async fn last_delivered(&mut self) -> Result<i64, StorageError> {
        Ok(
            sqlx::query_scalar("SELECT last_notification FROM web.delivery WHERE id = 1")
                .fetch_one(&mut *self.conn)
                .await?,
        )
    }

    /// Запоминает номер последнего доставленного уведомления; номер не уменьшается.
    ///
    /// # Errors
    /// Ошибки базы.
    pub async fn set_last_delivered(&mut self, notification_id: i64) -> Result<(), StorageError> {
        sqlx::query(
            "UPDATE web.delivery SET last_notification = greatest(last_notification, $1) WHERE id = 1",
        )
        .bind(notification_id)
        .execute(&mut *self.conn)
        .await?;
        Ok(())
    }
}
