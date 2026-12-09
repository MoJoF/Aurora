//! Область `conversation`: диалоги, сообщения и уведомления (`COMMUNICATION_V1.md` §4–6, §9).
//!
//! Пишет только ядро. Порядок сообщений в диалоге (`seq`) назначается под блокировкой строки диалога, поэтому
//! одновременные записи в один диалог не получают одинаковых номеров.

use sqlx::PgConnection;
use uuid::Uuid;

use crate::error::StorageError;

/// Наибольшее число строк в одной выборке.
pub const MAX_LIST: i64 = 500;
/// Наибольшая длина сообщения владельца в символах.
pub const MAX_OWNER_TEXT: usize = 32_000;
/// Наибольшая длина заголовка диалога в символах.
pub const MAX_TITLE: usize = 200;

/// Диалог.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct ConversationRow {
    pub conversation_id: Uuid,
    pub channel: String,
    pub title: Option<String>,
    pub created_at_ms: i64,
    pub last_message_at_ms: i64,
}

/// Сообщение диалога.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct MessageRow {
    pub message_id: Uuid,
    pub conversation_id: Uuid,
    pub seq: i32,
    /// `owner` или `aurora`.
    pub author: String,
    pub text: String,
    pub created_at_ms: i64,
    pub client_message_id: Option<Uuid>,
    /// У сообщения владельца: `pending`, `answered` или `failed`.
    pub reply: Option<String>,
    pub request_id: Option<Uuid>,
}

/// Уведомление владельцу.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct NotificationRow {
    pub notification_id: i64,
    pub kind: String,
    /// `normal` или `important`.
    pub importance: String,
    pub conversation_id: Option<Uuid>,
    pub created_at_ms: i64,
}

/// Результат записи сообщения владельца.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Accepted {
    /// Записано новое сообщение, ответ ожидается.
    New(MessageRow),
    /// Сообщение с этим `client_message_id` уже есть (повторная отправка): оно и ответ на него, если есть.
    Repeated {
        owner: MessageRow,
        reply: Option<MessageRow>,
    },
}

const CONVERSATION_COLUMNS: &str = "conversation_id, channel, title, \
     (extract(epoch FROM created_at) * 1000)::bigint AS created_at_ms, \
     (extract(epoch FROM last_message_at) * 1000)::bigint AS last_message_at_ms";

const MESSAGE_COLUMNS: &str = "message_id, conversation_id, seq, author, text, \
     (extract(epoch FROM created_at) * 1000)::bigint AS created_at_ms, client_message_id, reply, request_id";

fn check_limit(limit: i64) -> Result<(), StorageError> {
    if (1..=MAX_LIST).contains(&limit) {
        Ok(())
    } else {
        Err(StorageError::Validation(format!(
            "размер выборки — от 1 до {MAX_LIST}"
        )))
    }
}

fn check_title(title: Option<&str>) -> Result<(), StorageError> {
    match title {
        Some(t) if t.trim().is_empty() || t.chars().count() > MAX_TITLE => Err(
            StorageError::Validation(format!("заголовок диалога — от 1 до {MAX_TITLE} символов")),
        ),
        _ => Ok(()),
    }
}

/// Диалоги в рамках транзакции.
#[derive(Debug)]
pub struct Conversations<'t> {
    conn: &'t mut PgConnection,
}

impl<'t> Conversations<'t> {
    pub(crate) fn new(conn: &'t mut PgConnection) -> Self {
        Self { conn }
    }

    /// Создаёт диалог.
    ///
    /// # Errors
    /// [`StorageError::Validation`] — недопустимые канал или заголовок; [`StorageError::Conflict`] —
    /// диалог с таким идентификатором есть; ошибки базы.
    pub async fn create(
        &mut self,
        aurora_id: Uuid,
        conversation_id: Uuid,
        channel: &str,
        title: Option<&str>,
    ) -> Result<ConversationRow, StorageError> {
        check_title(title)?;
        let sql = format!(
            "INSERT INTO conversation.conversations (conversation_id, aurora_id, channel, title) \
             VALUES ($1, $2, $3, $4) RETURNING {CONVERSATION_COLUMNS}"
        );
        Ok(sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(conversation_id)
            .bind(aurora_id)
            .bind(channel)
            .bind(title)
            .fetch_one(&mut *self.conn)
            .await?)
    }

    /// Диалог по идентификатору.
    ///
    /// # Errors
    /// Ошибки базы.
    pub async fn get(
        &mut self,
        aurora_id: Uuid,
        conversation_id: Uuid,
    ) -> Result<Option<ConversationRow>, StorageError> {
        let sql = format!(
            "SELECT {CONVERSATION_COLUMNS} FROM conversation.conversations \
             WHERE aurora_id = $1 AND conversation_id = $2"
        );
        Ok(sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(aurora_id)
            .bind(conversation_id)
            .fetch_optional(&mut *self.conn)
            .await?)
    }

    /// Диалоги, новые сверху; `before` — продолжить после этого диалога.
    ///
    /// # Errors
    /// [`StorageError::Validation`] — `limit` вне 1..=[`MAX_LIST`]; ошибки базы.
    pub async fn list(
        &mut self,
        aurora_id: Uuid,
        before: Option<Uuid>,
        limit: i64,
    ) -> Result<Vec<ConversationRow>, StorageError> {
        check_limit(limit)?;
        let sql = format!(
            "SELECT {CONVERSATION_COLUMNS} FROM conversation.conversations \
             WHERE aurora_id = $1 AND ($2::uuid IS NULL OR conversation_id < $2) \
             ORDER BY conversation_id DESC LIMIT $3"
        );
        Ok(sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(aurora_id)
            .bind(before)
            .bind(limit)
            .fetch_all(&mut *self.conn)
            .await?)
    }

    /// Меняет заголовок. `false` — диалога нет.
    ///
    /// # Errors
    /// [`StorageError::Validation`] — недопустимый заголовок; ошибки базы.
    pub async fn rename(
        &mut self,
        aurora_id: Uuid,
        conversation_id: Uuid,
        title: Option<&str>,
    ) -> Result<bool, StorageError> {
        check_title(title)?;
        let done = sqlx::query(
            "UPDATE conversation.conversations SET title = $3 WHERE aurora_id = $1 AND conversation_id = $2",
        )
        .bind(aurora_id)
        .bind(conversation_id)
        .bind(title)
        .execute(&mut *self.conn)
        .await?;
        Ok(done.rows_affected() == 1)
    }

    /// Удаляет диалог вместе с сообщениями (§6). `false` — диалога нет.
    ///
    /// # Errors
    /// Ошибки базы.
    pub async fn delete(
        &mut self,
        aurora_id: Uuid,
        conversation_id: Uuid,
    ) -> Result<bool, StorageError> {
        let done = sqlx::query(
            "DELETE FROM conversation.conversations WHERE aurora_id = $1 AND conversation_id = $2",
        )
        .bind(aurora_id)
        .bind(conversation_id)
        .execute(&mut *self.conn)
        .await?;
        Ok(done.rows_affected() == 1)
    }

    /// Сообщения диалога по порядку; не больше `limit` последних перед `before_seq` (`None` — до конца).
    ///
    /// # Errors
    /// [`StorageError::Validation`] — `limit` вне 1..=[`MAX_LIST`]; ошибки базы.
    pub async fn messages(
        &mut self,
        conversation_id: Uuid,
        before_seq: Option<i32>,
        limit: i64,
    ) -> Result<Vec<MessageRow>, StorageError> {
        check_limit(limit)?;
        let sql = format!(
            "SELECT * FROM (SELECT {MESSAGE_COLUMNS} FROM conversation.messages \
             WHERE conversation_id = $1 AND ($2::integer IS NULL OR seq < $2) \
             ORDER BY seq DESC LIMIT $3) AS last ORDER BY seq"
        );
        Ok(sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(conversation_id)
            .bind(before_seq)
            .bind(limit)
            .fetch_all(&mut *self.conn)
            .await?)
    }

    /// Записывает сообщение владельца в ожидании ответа (§5, шаги 1–3). Повтор с тем же
    /// `client_message_id` возвращает записанное ранее.
    ///
    /// # Errors
    /// [`StorageError::NotFound`] — диалога нет; [`StorageError::Conflict`] — в диалоге уже ждёт ответа
    /// другое сообщение; [`StorageError::Validation`] — пустой или слишком длинный текст; ошибки базы.
    pub async fn accept_owner_message(
        &mut self,
        aurora_id: Uuid,
        conversation_id: Uuid,
        message_id: Uuid,
        client_message_id: Uuid,
        text: &str,
    ) -> Result<Accepted, StorageError> {
        if text.trim().is_empty() || text.chars().count() > MAX_OWNER_TEXT {
            return Err(StorageError::Validation(format!(
                "сообщение — от 1 до {MAX_OWNER_TEXT} символов"
            )));
        }
        self.lock(aurora_id, conversation_id).await?;
        let sql = format!(
            "SELECT {MESSAGE_COLUMNS} FROM conversation.messages \
             WHERE conversation_id = $1 AND client_message_id = $2"
        );
        let existing: Option<MessageRow> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(conversation_id)
            .bind(client_message_id)
            .fetch_optional(&mut *self.conn)
            .await?;
        if let Some(owner) = existing {
            let reply = self.reply_to(&owner).await?;
            return Ok(Accepted::Repeated { owner, reply });
        }
        let pending: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM conversation.messages WHERE conversation_id = $1 AND reply = 'pending')",
        )
        .bind(conversation_id)
        .fetch_one(&mut *self.conn)
        .await?;
        if pending {
            return Err(StorageError::Conflict(
                "в диалоге уже ждёт ответа другое сообщение".into(),
            ));
        }
        let sql = format!(
            "INSERT INTO conversation.messages (message_id, conversation_id, seq, author, text, \
             client_message_id, reply) \
             VALUES ($1, $2, (SELECT COALESCE(max(seq), 0) + 1 FROM conversation.messages \
             WHERE conversation_id = $2), 'owner', $3, $4, 'pending') RETURNING {MESSAGE_COLUMNS}"
        );
        let row: MessageRow = sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(message_id)
            .bind(conversation_id)
            .bind(text)
            .bind(client_message_id)
            .fetch_one(&mut *self.conn)
            .await?;
        self.touch(conversation_id).await?;
        Ok(Accepted::New(row))
    }

    /// Записывает ответ Авроры на сообщение владельца в ожидании (§5, шаг 6).
    ///
    /// # Errors
    /// [`StorageError::Conflict`] — сообщение не ждёт ответа; [`StorageError::NotFound`] — сообщения нет;
    /// ошибки базы.
    pub async fn answer(
        &mut self,
        aurora_id: Uuid,
        owner_message_id: Uuid,
        reply_message_id: Uuid,
        text: &str,
        request_id: Uuid,
    ) -> Result<MessageRow, StorageError> {
        let owner = self.pending(aurora_id, owner_message_id).await?;
        sqlx::query("UPDATE conversation.messages SET reply = 'answered' WHERE message_id = $1")
            .bind(owner_message_id)
            .execute(&mut *self.conn)
            .await?;
        let sql = format!(
            "INSERT INTO conversation.messages (message_id, conversation_id, seq, author, text, request_id) \
             VALUES ($1, $2, (SELECT max(seq) + 1 FROM conversation.messages WHERE conversation_id = $2), \
             'aurora', $3, $4) RETURNING {MESSAGE_COLUMNS}"
        );
        let row: MessageRow = sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(reply_message_id)
            .bind(owner.conversation_id)
            .bind(text)
            .bind(request_id)
            .fetch_one(&mut *self.conn)
            .await?;
        self.touch(owner.conversation_id).await?;
        Ok(row)
    }

    /// Отмечает, что ответа на сообщение владельца нет (§5, шаг 6); `request_id` — обращение к модели,
    /// если оно было.
    ///
    /// # Errors
    /// [`StorageError::Conflict`] — сообщение не ждёт ответа; [`StorageError::NotFound`] — сообщения нет;
    /// ошибки базы.
    pub async fn fail(
        &mut self,
        aurora_id: Uuid,
        owner_message_id: Uuid,
        request_id: Option<Uuid>,
    ) -> Result<(), StorageError> {
        self.pending(aurora_id, owner_message_id).await?;
        sqlx::query(
            "UPDATE conversation.messages SET reply = 'failed', request_id = $2 WHERE message_id = $1",
        )
        .bind(owner_message_id)
        .bind(request_id)
        .execute(&mut *self.conn)
        .await?;
        Ok(())
    }

    /// Отмечает `failed` все сообщения в ожидании ответа (после аварийного завершения ядра). Возвращает их
    /// число.
    ///
    /// # Errors
    /// Ошибки базы.
    pub async fn fail_all_pending(&mut self, aurora_id: Uuid) -> Result<u64, StorageError> {
        let done = sqlx::query(
            "UPDATE conversation.messages AS m SET reply = 'failed' FROM conversation.conversations AS c \
             WHERE m.conversation_id = c.conversation_id AND c.aurora_id = $1 AND m.reply = 'pending'",
        )
        .bind(aurora_id)
        .execute(&mut *self.conn)
        .await?;
        Ok(done.rows_affected())
    }

    /// Записывает уведомление владельцу (§9).
    ///
    /// # Errors
    /// [`StorageError::Validation`] — неизвестные вид или важность; ошибки базы.
    pub async fn notify(
        &mut self,
        aurora_id: Uuid,
        kind: &str,
        importance: &str,
        conversation_id: Option<Uuid>,
    ) -> Result<i64, StorageError> {
        Ok(sqlx::query_scalar(
            "INSERT INTO conversation.notifications (aurora_id, kind, importance, conversation_id) \
             VALUES ($1, $2, $3, $4) RETURNING notification_id",
        )
        .bind(aurora_id)
        .bind(kind)
        .bind(importance)
        .bind(conversation_id)
        .fetch_one(&mut *self.conn)
        .await?)
    }

    /// Уведомления с номером больше `after`, по порядку.
    ///
    /// # Errors
    /// [`StorageError::Validation`] — `limit` вне 1..=[`MAX_LIST`]; ошибки базы.
    pub async fn notifications_after(
        &mut self,
        aurora_id: Uuid,
        after: i64,
        limit: i64,
    ) -> Result<Vec<NotificationRow>, StorageError> {
        check_limit(limit)?;
        Ok(sqlx::query_as(
            "SELECT notification_id, kind, importance, conversation_id, \
             (extract(epoch FROM created_at) * 1000)::bigint AS created_at_ms \
             FROM conversation.notifications WHERE aurora_id = $1 AND notification_id > $2 \
             ORDER BY notification_id LIMIT $3",
        )
        .bind(aurora_id)
        .bind(after)
        .bind(limit)
        .fetch_all(&mut *self.conn)
        .await?)
    }

    /// Блокирует строку диалога до конца транзакции.
    async fn lock(&mut self, aurora_id: Uuid, conversation_id: Uuid) -> Result<(), StorageError> {
        let found: Option<Uuid> = sqlx::query_scalar(
            "SELECT conversation_id FROM conversation.conversations \
             WHERE aurora_id = $1 AND conversation_id = $2 FOR UPDATE",
        )
        .bind(aurora_id)
        .bind(conversation_id)
        .fetch_optional(&mut *self.conn)
        .await?;
        found
            .map(|_| ())
            .ok_or_else(|| StorageError::NotFound("диалог".into()))
    }

    /// Сообщение владельца в ожидании ответа; диалог блокируется.
    async fn pending(
        &mut self,
        aurora_id: Uuid,
        owner_message_id: Uuid,
    ) -> Result<MessageRow, StorageError> {
        let sql = format!(
            "SELECT {MESSAGE_COLUMNS} FROM conversation.messages WHERE message_id = $1 AND author = 'owner'"
        );
        let owner: MessageRow = sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(owner_message_id)
            .fetch_optional(&mut *self.conn)
            .await?
            .ok_or_else(|| StorageError::NotFound("сообщение владельца".into()))?;
        self.lock(aurora_id, owner.conversation_id).await?;
        let reply: Option<String> =
            sqlx::query_scalar("SELECT reply FROM conversation.messages WHERE message_id = $1")
                .bind(owner_message_id)
                .fetch_one(&mut *self.conn)
                .await?;
        if reply.as_deref() != Some("pending") {
            return Err(StorageError::Conflict(
                "сообщение владельца не ждёт ответа".into(),
            ));
        }
        Ok(owner)
    }

    /// Ответ Авроры, следующий за сообщением владельца, если он есть.
    async fn reply_to(&mut self, owner: &MessageRow) -> Result<Option<MessageRow>, StorageError> {
        if owner.reply.as_deref() != Some("answered") {
            return Ok(None);
        }
        let sql = format!(
            "SELECT {MESSAGE_COLUMNS} FROM conversation.messages \
             WHERE conversation_id = $1 AND seq = $2 AND author = 'aurora'"
        );
        Ok(sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(owner.conversation_id)
            .bind(owner.seq + 1)
            .fetch_optional(&mut *self.conn)
            .await?)
    }

    async fn touch(&mut self, conversation_id: Uuid) -> Result<(), StorageError> {
        sqlx::query(
            "UPDATE conversation.conversations SET last_message_at = now() WHERE conversation_id = $1",
        )
        .bind(conversation_id)
        .execute(&mut *self.conn)
        .await?;
        Ok(())
    }
}
