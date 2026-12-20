//! Компонент ядра `communication`: внутренний API каналов, диалоги и ответ Авроры
//! (`COMMUNICATION_V1.md` §2–6, §9; ADR-0025).
//!
//! Адаптеры каналов (в версии 1 — веб-канал `aurora-web`) не имеют ни ключа Авроры, ни ключа модели, ни
//! доступа к данным Авроры: всё, что касается Авроры, они делают через этот API во внутренней сети Docker.
//! Канал подтверждает себя токеном из секрета (`AURORA_CHANNEL_WEB_TOKEN`); токен определяет права канала —
//! в версии 1 канал `web` говорит от имени владельца и читает состояние системы.
//!
//! Сообщение владельца сохраняется до обращения к модели; ответ Авроры — через [`crate::ai::ask`] с историей
//! диалога; журнал обращений записан до ответа. Отказ модели не имитируется: сообщение отмечается `failed`,
//! записывается уведомление. Идентичность, личность и память здесь не изменяются.

use std::net::SocketAddr;
use std::str::FromStr as _;
use std::sync::Arc;
use std::time::Duration;

use aurora_ai::context::{Speaker, Turn};
use aurora_ai::journal::Initiator;
use aurora_ai::{ErrorClass, FailureKind, Gateway, GatewayError, HealthState};
use aurora_memory::time::format_utc;
use aurora_secret::Secret;
use aurora_storage::conversation::{Accepted, ConversationRow, MessageRow, NotificationRow};
use aurora_storage::intelligence::UsageRow;
use aurora_storage::{Database, StorageError, Uuid};
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{DefaultBodyLimit, Path, Query, Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use tokio::sync::{Notify, oneshot};
use tokio::task::JoinHandle;
use tracing::{error, info, warn};

use crate::activity::{Activity, ActivityBoard};
use crate::ai::{self, Ask, AskError};
use crate::component::{BoxFuture, Component, ComponentContext, ComponentId, Health};
use crate::error::{ComponentError, ErrorCategory};
use crate::manifest::{ComponentManifest, Version};
use crate::storage::DatabaseHandle;

/// Идентификатор компонента.
pub const COMPONENT_ID: &str = "communication";
/// Секрет: токен веб-канала (`AURORA_CHANNEL_WEB_TOKEN_FILE`).
pub const ENV_CHANNEL_WEB_TOKEN: &str = "AURORA_CHANNEL_WEB_TOKEN";
/// Наименьшая длина токена канала, байт.
pub const MIN_TOKEN_LEN: usize = 32;
/// Канал версии 1.
pub const CHANNEL_WEB: &str = "web";
/// Наибольший размер тела запроса.
pub const MAX_BODY_BYTES: usize = 64 * 1024;
/// Сколько прежних сообщений диалога загружать для истории (объём затем ограничивает сборка запроса).
const HISTORY_MESSAGES: i64 = 500;
/// Наибольшее ожидание новых уведомлений, секунд.
pub const MAX_WAIT_SECS: u64 = 30;
/// Размер выборки по умолчанию.
const DEFAULT_LIMIT: i64 = 50;
const MS_PER_DAY: i64 = 86_400_000;

/// Почему Аврора не ответила.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureReason {
    /// На балансе модели нет средств.
    Balance,
    /// Ключ модели не принят.
    Authentication,
    /// Модель недоступна по другой причине.
    Unavailable,
}

impl FailureReason {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Balance => "balance",
            Self::Authentication => "authentication",
            Self::Unavailable => "unavailable",
        }
    }

    /// Понятное владельцу описание.
    #[must_use]
    pub const fn describe(self) -> &'static str {
        match self {
            Self::Balance => "Аврора не может ответить: на балансе модели нет средств",
            Self::Authentication => "Аврора не может ответить: ключ модели не принят",
            Self::Unavailable => "Аврора не может ответить: модель недоступна",
        }
    }

    fn notification(self) -> (&'static str, &'static str) {
        match self {
            Self::Balance => ("model_balance", "important"),
            Self::Authentication => ("model_authentication", "important"),
            Self::Unavailable => ("model_unavailable", "normal"),
        }
    }

    fn of(error: &GatewayError) -> Self {
        match &error.kind {
            FailureKind::AllFailed(last) => match last.class {
                ErrorClass::Balance => Self::Balance,
                ErrorClass::Authentication => Self::Authentication,
                _ => Self::Unavailable,
            },
            _ => Self::Unavailable,
        }
    }
}

/// Итог отправки сообщения.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Sent {
    /// Аврора ответила (сейчас или раньше — при повторной отправке).
    Answered {
        owner: MessageRow,
        reply: MessageRow,
    },
    /// Ответа нет; сообщение владельца сохранено как `failed`.
    Failed {
        owner: MessageRow,
        reason: FailureReason,
        request_id: Option<Uuid>,
    },
    /// Повтор сообщения, ответ на которое ещё готовится.
    InProgress { owner: MessageRow },
}

/// Отправка не выполнена.
#[derive(Debug, thiserror::Error)]
pub enum SendError {
    #[error("диалог не найден")]
    NotFound,
    #[error("в диалоге уже ждёт ответа другое сообщение")]
    Busy,
    #[error("{0}")]
    Invalid(String),
    /// Данные Авроры не загружены или не прошли проверку; сообщение отмечено `failed`.
    #[error("Аврора не может ответить: {0}")]
    Aurora(String),
    #[error("ошибка хранения: {0}")]
    Storage(#[from] StorageError),
}

/// Модель в состоянии системы.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelStatus {
    pub id: String,
    pub order: usize,
    pub state: HealthState,
    pub last_error: Option<String>,
}

/// Состояние для страницы состояния (§8).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    pub models: Vec<ModelStatus>,
    pub today: Vec<UsageRow>,
    pub last_30_days: Vec<UsageRow>,
    /// Чем Аврора занята сейчас.
    pub activity: Activity,
}

/// Диалоги и ответ Авроры. Создаётся при запуске компонента, когда база подключена и идентичность есть.
pub struct Service {
    db: Database,
    gateway: Arc<Gateway>,
    aurora_id: Uuid,
    activity: Arc<ActivityBoard>,
    notify: Notify,
}

impl Service {
    /// Служба для созданной Авроры.
    ///
    /// # Errors
    /// [`StorageError::NotFound`] — идентичность не создана; ошибки базы.
    pub async fn new(
        db: Database,
        gateway: Arc<Gateway>,
        activity: Arc<ActivityBoard>,
    ) -> Result<Self, StorageError> {
        let mut tx = db.begin().await?;
        let record = tx.identity().load().await?;
        tx.rollback().await?;
        let aurora_id = record
            .ok_or_else(|| StorageError::NotFound("идентичность Авроры".into()))?
            .aurora_id;
        Ok(Self {
            db,
            gateway,
            aurora_id,
            activity,
            notify: Notify::new(),
        })
    }

    #[must_use]
    pub fn aurora_id(&self) -> Uuid {
        self.aurora_id
    }

    /// Отмечает `failed` сообщения, ждавшие ответа при аварийном завершении (§5). Возвращает их число.
    ///
    /// # Errors
    /// Ошибки базы.
    pub async fn recover(&self) -> Result<u64, StorageError> {
        let mut tx = self.db.begin().await?;
        let count = tx.conversation().fail_all_pending(self.aurora_id).await?;
        tx.commit().await?;
        Ok(count)
    }

    /// Новый диалог.
    ///
    /// # Errors
    /// [`StorageError::Validation`] — недопустимый заголовок; ошибки базы.
    pub async fn create(&self, title: Option<&str>) -> Result<ConversationRow, StorageError> {
        let mut tx = self.db.begin().await?;
        let row = tx
            .conversation()
            .create(self.aurora_id, Uuid::now_v7(), CHANNEL_WEB, title)
            .await?;
        tx.commit().await?;
        Ok(row)
    }

    /// Диалоги, новые сверху.
    ///
    /// # Errors
    /// [`StorageError::Validation`] — недопустимый размер выборки; ошибки базы.
    pub async fn list(
        &self,
        before: Option<Uuid>,
        limit: i64,
    ) -> Result<Vec<ConversationRow>, StorageError> {
        let mut tx = self.db.begin().await?;
        let rows = tx
            .conversation()
            .list(self.aurora_id, before, limit)
            .await?;
        tx.rollback().await?;
        Ok(rows)
    }

    /// Меняет заголовок. `false` — диалога нет.
    ///
    /// # Errors
    /// [`StorageError::Validation`] — недопустимый заголовок; ошибки базы.
    pub async fn rename(&self, id: Uuid, title: Option<&str>) -> Result<bool, StorageError> {
        let mut tx = self.db.begin().await?;
        let done = tx.conversation().rename(self.aurora_id, id, title).await?;
        tx.commit().await?;
        Ok(done)
    }

    /// Удаляет диалог (§6). `false` — диалога нет.
    ///
    /// # Errors
    /// Ошибки базы.
    pub async fn delete(&self, id: Uuid) -> Result<bool, StorageError> {
        let mut tx = self.db.begin().await?;
        let done = tx.conversation().delete(self.aurora_id, id).await?;
        tx.commit().await?;
        if done {
            info!(conversation_id = %id, "диалог удалён владельцем");
        }
        Ok(done)
    }

    /// Сообщения диалога; `None` — диалога нет.
    ///
    /// # Errors
    /// [`StorageError::Validation`] — недопустимый размер выборки; ошибки базы.
    pub async fn messages(
        &self,
        id: Uuid,
        before_seq: Option<i32>,
        limit: i64,
    ) -> Result<Option<Vec<MessageRow>>, StorageError> {
        let mut tx = self.db.begin().await?;
        if tx.conversation().get(self.aurora_id, id).await?.is_none() {
            tx.rollback().await?;
            return Ok(None);
        }
        let rows = tx.conversation().messages(id, before_seq, limit).await?;
        tx.rollback().await?;
        Ok(Some(rows))
    }

    /// Сообщение владельца и ответ Авроры (§5).
    ///
    /// # Errors
    /// [`SendError`]; при [`SendError::Aurora`] сообщение сохранено как `failed`.
    pub async fn send(
        &self,
        conversation_id: Uuid,
        client_message_id: Uuid,
        text: &str,
    ) -> Result<Sent, SendError> {
        let mut tx = self.db.begin().await?;
        let accepted = tx
            .conversation()
            .accept_owner_message(
                self.aurora_id,
                conversation_id,
                Uuid::now_v7(),
                client_message_id,
                text,
            )
            .await;
        let owner = match accepted {
            Ok(Accepted::New(owner)) => {
                tx.commit().await?;
                owner
            }
            Ok(Accepted::Repeated { owner, reply }) => {
                tx.rollback().await?;
                return Ok(repeated(owner, reply));
            }
            Err(StorageError::NotFound(_)) => return Err(SendError::NotFound),
            Err(StorageError::Conflict(_)) => return Err(SendError::Busy),
            Err(StorageError::Validation(reason)) => return Err(SendError::Invalid(reason)),
            Err(other) => return Err(other.into()),
        };

        let history = match self.history(&owner).await {
            Ok(history) => history,
            Err(error) => {
                self.give_up(&owner).await;
                return Err(error.into());
            }
        };
        let request = Ask {
            message: owner.text.clone(),
            history,
            model: None,
            initiator: Initiator::Owner,
            correlation_id: owner.message_id,
        };
        // Пока идёт обращение к модели, панель показывает, что Аврора занята ответом.
        let _working = self.activity.working(
            "Готовит ответ",
            Some("отвечает на сообщение владельца".into()),
        );
        match ai::ask(&self.db, &self.gateway, &request).await {
            Ok(answer) => {
                let mut tx = self.db.begin().await?;
                let reply = tx
                    .conversation()
                    .answer(
                        self.aurora_id,
                        owner.message_id,
                        Uuid::now_v7(),
                        &answer.completion.response.text,
                        answer.request_id,
                    )
                    .await?;
                tx.conversation()
                    .notify(self.aurora_id, "reply", "normal", Some(conversation_id))
                    .await?;
                tx.commit().await?;
                self.notify.notify_waiters();
                let owner = MessageRow {
                    reply: Some("answered".into()),
                    ..owner
                };
                Ok(Sent::Answered { owner, reply })
            }
            Err(AskError::Model { request_id, error }) => {
                let reason = FailureReason::of(&error);
                warn!(%request_id, reason = reason.as_str(), %error, "Аврора не ответила: отказ модели");
                let (kind, importance) = reason.notification();
                let mut tx = self.db.begin().await?;
                tx.conversation()
                    .fail(self.aurora_id, owner.message_id, Some(request_id))
                    .await?;
                tx.conversation()
                    .notify(self.aurora_id, kind, importance, Some(conversation_id))
                    .await?;
                tx.commit().await?;
                self.notify.notify_waiters();
                let owner = MessageRow {
                    reply: Some("failed".into()),
                    request_id: Some(request_id),
                    ..owner
                };
                Ok(Sent::Failed {
                    owner,
                    reason,
                    request_id: Some(request_id),
                })
            }
            Err(AskError::Journal { error, .. }) => {
                self.give_up(&owner).await;
                Err(SendError::Storage(error))
            }
            Err(other) => {
                self.give_up(&owner).await;
                error!(error = %other, "Аврора не может ответить: данные не загружены");
                Err(SendError::Aurora(other.to_string()))
            }
        }
    }

    /// Уведомления после номера `after`; если их нет — ждёт до `wait` новых.
    ///
    /// # Errors
    /// Ошибки базы.
    pub async fn notifications(
        &self,
        after: i64,
        wait: Duration,
    ) -> Result<Vec<NotificationRow>, StorageError> {
        let notified = self.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        let rows = self.load_notifications(after).await?;
        if !rows.is_empty() || wait.is_zero() {
            return Ok(rows);
        }
        // Ожидание прерывается новым уведомлением этого процесса или по времени.
        let _ = tokio::time::timeout(wait, notified).await;
        self.load_notifications(after).await
    }

    /// Состояние моделей и расходы (§8).
    ///
    /// # Errors
    /// Ошибки базы.
    pub async fn status(&self, now_ms: i64) -> Result<Status, StorageError> {
        let models = self
            .gateway
            .models()
            .into_iter()
            .enumerate()
            .map(|(index, (spec, view))| ModelStatus {
                id: spec.id,
                order: index + 1,
                state: view.state,
                last_error: view.last_error.map(|c| c.as_str().to_owned()),
            })
            .collect();
        let today_start = now_ms - now_ms.rem_euclid(MS_PER_DAY);
        let mut tx = self.db.begin().await?;
        let today = tx
            .intelligence()
            .usage(self.aurora_id, Some(today_start), None)
            .await?;
        let last_30_days = tx
            .intelligence()
            .usage(self.aurora_id, Some(today_start - 29 * MS_PER_DAY), None)
            .await?;
        tx.rollback().await?;
        Ok(Status {
            models,
            today,
            last_30_days,
            activity: self.activity.snapshot(),
        })
    }

    async fn load_notifications(&self, after: i64) -> Result<Vec<NotificationRow>, StorageError> {
        let mut tx = self.db.begin().await?;
        let rows = tx
            .conversation()
            .notifications_after(self.aurora_id, after, 100)
            .await?;
        tx.rollback().await?;
        Ok(rows)
    }

    /// Прежние сообщения диалога (до сообщения владельца) как реплики.
    async fn history(&self, owner: &MessageRow) -> Result<Vec<Turn>, StorageError> {
        let mut tx = self.db.begin().await?;
        let rows = tx
            .conversation()
            .messages(owner.conversation_id, Some(owner.seq), HISTORY_MESSAGES)
            .await?;
        tx.rollback().await?;
        Ok(rows
            .into_iter()
            .filter(|m| !m.text.is_empty())
            .map(|m| Turn {
                speaker: if m.author == "aurora" {
                    Speaker::Aurora
                } else {
                    Speaker::Owner
                },
                text: m.text,
            })
            .collect())
    }

    /// Отмечает сообщение `failed` без ссылки на обращение; ошибка записи — только в журнал процесса
    /// (сообщение отметит `recover` при следующем запуске).
    async fn give_up(&self, owner: &MessageRow) {
        let result = async {
            let mut tx = self.db.begin().await?;
            tx.conversation()
                .fail(self.aurora_id, owner.message_id, None)
                .await?;
            tx.commit().await
        }
        .await;
        if let Err(error) = result {
            error!(message_id = %owner.message_id, %error, "сообщение не отмечено failed");
        }
    }
}

fn repeated(owner: MessageRow, reply: Option<MessageRow>) -> Sent {
    match (owner.reply.as_deref(), reply) {
        (Some("answered"), Some(reply)) => Sent::Answered { owner, reply },
        (Some("pending"), _) => Sent::InProgress { owner },
        _ => {
            let request_id = owner.request_id;
            Sent::Failed {
                owner,
                reason: FailureReason::Unavailable,
                request_id,
            }
        }
    }
}

// ------------------------------------------------------------------------------------------------------------
// HTTP
// ------------------------------------------------------------------------------------------------------------

#[derive(Clone)]
struct ApiState {
    service: Arc<Service>,
    token_digest: [u8; 32],
}

fn digest(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

/// Сравнение за постоянное время (сравниваются хеши фиксированной длины).
fn same(a: &[u8; 32], b: &[u8; 32]) -> bool {
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

fn meta() -> Value {
    json!({ "request_id": Uuid::now_v7().to_string(), "timestamp": format_utc(now_ms()) })
}

fn ok(status: StatusCode, data: Value) -> Response {
    (status, Json(json!({ "data": data, "meta": meta() }))).into_response()
}

fn fail(status: StatusCode, code: &str, message: &str, details: Value) -> Response {
    (
        status,
        Json(json!({
            "error": { "code": code, "message": message, "details": details },
            "meta": meta(),
        })),
    )
        .into_response()
}

fn storage_failure(error: &StorageError) -> Response {
    match error {
        StorageError::Validation(reason) => fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "VALIDATION_ERROR",
            reason,
            Value::Null,
        ),
        other => {
            error!(error = %other, "внутренний API каналов: ошибка хранения");
            fail(
                StatusCode::SERVICE_UNAVAILABLE,
                "SERVICE_UNAVAILABLE",
                "Аврора временно недоступна",
                Value::Null,
            )
        }
    }
}

fn not_found() -> Response {
    fail(
        StatusCode::NOT_FOUND,
        "RESOURCE_NOT_FOUND",
        "диалог не найден",
        Value::Null,
    )
}

/// Диалог в ответе API.
#[must_use]
pub fn conversation_json(row: &ConversationRow) -> Value {
    json!({
        "id": row.conversation_id.to_string(),
        "channel": row.channel,
        "title": row.title,
        "created_at": format_utc(row.created_at_ms),
        "last_message_at": format_utc(row.last_message_at_ms),
    })
}

/// Сообщение в ответе API.
#[must_use]
pub fn message_json(row: &MessageRow) -> Value {
    json!({
        "id": row.message_id.to_string(),
        "conversation_id": row.conversation_id.to_string(),
        "seq": row.seq,
        "author": row.author,
        "text": row.text,
        "created_at": format_utc(row.created_at_ms),
        "reply": row.reply,
        "request_id": row.request_id.map(|id| id.to_string()),
    })
}

fn usage_json(rows: &[UsageRow]) -> Value {
    Value::Array(
        rows.iter()
            .map(|r| {
                json!({
                    "day": r.day,
                    "model": r.model_id,
                    "currency": r.currency,
                    "requests": r.requests,
                    "failed": r.failed,
                    "cost_micro": r.cost_micro,
                })
            })
            .collect(),
    )
}

async fn authorize(State(state): State<ApiState>, request: Request, next: Next) -> Response {
    let presented = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(|token| digest(token.as_bytes()));
    match presented {
        Some(d) if same(&d, &state.token_digest) => next.run(request).await,
        _ => {
            warn!(
                path = %request.uri().path(),
                "внутренний API каналов: запрос без верного токена канала отклонён"
            );
            fail(
                StatusCode::UNAUTHORIZED,
                "AUTHENTICATION_REQUIRED",
                "нужен токен канала",
                Value::Null,
            )
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Page {
    #[serde(default)]
    before: Option<String>,
    #[serde(default)]
    limit: Option<i64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TitleBody {
    #[serde(default)]
    title: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SendBody {
    text: String,
    client_message_id: Uuid,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Wait {
    #[serde(default)]
    after: Option<i64>,
    #[serde(default)]
    wait: Option<u64>,
}

fn bad_request(reason: &str) -> Response {
    fail(
        StatusCode::BAD_REQUEST,
        "VALIDATION_ERROR",
        reason,
        Value::Null,
    )
}

fn parse_id(text: &str) -> Option<Uuid> {
    Uuid::from_str(text).ok()
}

async fn list_conversations(
    State(state): State<ApiState>,
    page: Result<Query<Page>, QueryRejection>,
) -> Response {
    let Ok(Query(page)) = page else {
        return bad_request("неверные параметры запроса");
    };
    let before = match page.before.as_deref().map(parse_id) {
        Some(None) => return bad_request("before: ожидается идентификатор диалога"),
        Some(Some(id)) => Some(id),
        None => None,
    };
    match state
        .service
        .list(before, page.limit.unwrap_or(DEFAULT_LIMIT))
        .await
    {
        Ok(rows) => ok(
            StatusCode::OK,
            Value::Array(rows.iter().map(conversation_json).collect()),
        ),
        Err(error) => storage_failure(&error),
    }
}

async fn create_conversation(
    State(state): State<ApiState>,
    body: Result<Json<TitleBody>, JsonRejection>,
) -> Response {
    let Ok(Json(body)) = body else {
        return bad_request("ожидается JSON: {\"title\": …}");
    };
    let title = body.title;
    match state.service.create(title.as_deref()).await {
        Ok(row) => ok(StatusCode::CREATED, conversation_json(&row)),
        Err(error) => storage_failure(&error),
    }
}

async fn rename_conversation(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    body: Result<Json<TitleBody>, JsonRejection>,
) -> Response {
    let Ok(Json(body)) = body else {
        return bad_request("ожидается JSON: {\"title\": …}");
    };
    let Some(id) = parse_id(&id) else {
        return not_found();
    };
    match state.service.rename(id, body.title.as_deref()).await {
        Ok(true) => ok(StatusCode::OK, json!({ "id": id.to_string() })),
        Ok(false) => not_found(),
        Err(error) => storage_failure(&error),
    }
}

async fn delete_conversation(State(state): State<ApiState>, Path(id): Path<String>) -> Response {
    let Some(id) = parse_id(&id) else {
        return not_found();
    };
    match state.service.delete(id).await {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => not_found(),
        Err(error) => storage_failure(&error),
    }
}

async fn list_messages(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    page: Result<Query<Page>, QueryRejection>,
) -> Response {
    let Ok(Query(page)) = page else {
        return bad_request("неверные параметры запроса");
    };
    let Some(id) = parse_id(&id) else {
        return not_found();
    };
    let before = match page.before.as_deref().map(str::parse::<i32>) {
        Some(Err(_)) => return bad_request("before: ожидается номер сообщения"),
        Some(Ok(seq)) => Some(seq),
        None => None,
    };
    match state
        .service
        .messages(id, before, page.limit.unwrap_or(DEFAULT_LIMIT))
        .await
    {
        Ok(Some(rows)) => ok(
            StatusCode::OK,
            Value::Array(rows.iter().map(message_json).collect()),
        ),
        Ok(None) => not_found(),
        Err(error) => storage_failure(&error),
    }
}

async fn send_message(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    body: Result<Json<SendBody>, JsonRejection>,
) -> Response {
    let Ok(Json(body)) = body else {
        return bad_request("ожидается JSON: {\"text\": …, \"client_message_id\": …}");
    };
    let Some(id) = parse_id(&id) else {
        return not_found();
    };
    match state
        .service
        .send(id, body.client_message_id, &body.text)
        .await
    {
        Ok(Sent::Answered { owner, reply }) => ok(
            StatusCode::OK,
            json!({ "owner_message": message_json(&owner), "reply": message_json(&reply) }),
        ),
        Ok(Sent::InProgress { owner }) => ok(
            StatusCode::ACCEPTED,
            json!({ "owner_message": message_json(&owner), "reply": null }),
        ),
        Ok(Sent::Failed {
            owner,
            reason,
            request_id,
        }) => fail(
            StatusCode::SERVICE_UNAVAILABLE,
            "SERVICE_UNAVAILABLE",
            reason.describe(),
            json!({
                "reason": reason.as_str(),
                "request_id": request_id.map(|id| id.to_string()),
                "owner_message": message_json(&owner),
            }),
        ),
        Err(SendError::NotFound) => not_found(),
        Err(SendError::Busy) => fail(
            StatusCode::CONFLICT,
            "RESOURCE_CONFLICT",
            "Аврора ещё отвечает на предыдущее сообщение этого диалога",
            Value::Null,
        ),
        Err(SendError::Invalid(reason)) => fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "VALIDATION_ERROR",
            &reason,
            Value::Null,
        ),
        Err(SendError::Aurora(_)) => fail(
            StatusCode::SERVICE_UNAVAILABLE,
            "SERVICE_UNAVAILABLE",
            "Аврора не может ответить: её данные не загружены",
            json!({ "reason": "aurora" }),
        ),
        Err(SendError::Storage(error)) => storage_failure(&error),
    }
}

async fn notifications(
    State(state): State<ApiState>,
    query: Result<Query<Wait>, QueryRejection>,
) -> Response {
    let Ok(Query(query)) = query else {
        return bad_request("неверные параметры запроса");
    };
    let after = query.after.unwrap_or(0).max(0);
    let wait = Duration::from_secs(query.wait.unwrap_or(0).min(MAX_WAIT_SECS));
    match state.service.notifications(after, wait).await {
        Ok(rows) => ok(
            StatusCode::OK,
            Value::Array(
                rows.iter()
                    .map(|n| {
                        json!({
                            "id": n.notification_id,
                            "kind": n.kind,
                            "importance": n.importance,
                            "conversation_id": n.conversation_id.map(|id| id.to_string()),
                            "created_at": format_utc(n.created_at_ms),
                        })
                    })
                    .collect(),
            ),
        ),
        Err(error) => storage_failure(&error),
    }
}

async fn status(State(state): State<ApiState>) -> Response {
    match state.service.status(now_ms()).await {
        Ok(status) => ok(
            StatusCode::OK,
            json!({
                "aurora": "running",
                "models": status.models.iter().map(|m| json!({
                    "id": m.id,
                    "order": m.order,
                    "state": m.state.as_str(),
                    "last_error": m.last_error,
                })).collect::<Vec<_>>(),
                "usage": {
                    "today": usage_json(&status.today),
                    "last_30_days": usage_json(&status.last_30_days),
                },
                "activity": {
                    "state": status.activity.state.as_str(),
                    "title": status.activity.title,
                    "detail": status.activity.detail,
                    "since": format_utc(status.activity.since_ms),
                },
            }),
        ),
        Err(error) => storage_failure(&error),
    }
}

async fn unknown_path() -> Response {
    fail(
        StatusCode::NOT_FOUND,
        "RESOURCE_NOT_FOUND",
        "нет такого пути",
        Value::Null,
    )
}

/// Маршруты внутреннего API (§3). Все пути требуют токен канала.
pub fn router(service: Arc<Service>, token: &Secret) -> Router {
    let state = ApiState {
        service,
        token_digest: digest(token.expose().as_bytes()),
    };
    Router::new()
        .route(
            "/internal/v1/conversations",
            get(list_conversations).post(create_conversation),
        )
        .route(
            "/internal/v1/conversations/{id}",
            axum::routing::patch(rename_conversation).delete(delete_conversation),
        )
        .route(
            "/internal/v1/conversations/{id}/messages",
            get(list_messages).post(send_message),
        )
        .route("/internal/v1/notifications", get(notifications))
        .route("/internal/v1/status", get(status))
        .fallback(unknown_path)
        .layer(middleware::from_fn_with_state(state.clone(), authorize))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .with_state(state)
}

// ------------------------------------------------------------------------------------------------------------
// Компонент
// ------------------------------------------------------------------------------------------------------------

struct Running {
    stop: oneshot::Sender<()>,
    task: JoinHandle<std::io::Result<()>>,
}

/// Компонент канала общения.
pub struct CommunicationComponent {
    manifest: ComponentManifest,
    db: DatabaseHandle,
    gateway: Arc<Gateway>,
    activity: Arc<ActivityBoard>,
    listen: SocketAddr,
    token: Secret,
    running: Option<Running>,
}

impl CommunicationComponent {
    /// Создаёт компонент. Зависит от `ai`: отвечает Аврора через интеллектуальный слой.
    ///
    /// # Errors
    /// [`ComponentError`] — токен канала короче [`MIN_TOKEN_LEN`]; манифест не создан.
    pub fn new(
        gateway: Arc<Gateway>,
        db: DatabaseHandle,
        activity: Arc<ActivityBoard>,
        listen: SocketAddr,
        token: Secret,
    ) -> Result<Self, ComponentError> {
        let internal =
            |e: &dyn std::fmt::Display| ComponentError::new(ErrorCategory::Internal, e.to_string());
        if token.expose().len() < MIN_TOKEN_LEN {
            return Err(ComponentError::new(
                ErrorCategory::InvalidInput,
                format!("{ENV_CHANNEL_WEB_TOKEN}: токен канала короче {MIN_TOKEN_LEN} байт"),
            ));
        }
        let id = ComponentId::new(COMPONENT_ID).map_err(|e| internal(&e))?;
        let ai_id = ComponentId::new(ai::COMPONENT_ID).map_err(|e| internal(&e))?;
        let version = Version::from_str(crate::VERSION).map_err(|e| internal(&e))?;
        let manifest = ComponentManifest::new(
            id,
            version,
            "Канал общения: внутренний API каналов, диалоги, ответ Авроры, уведомления",
        )
        .map_err(|e| internal(&e))?
        .with_dependencies([ai_id]);
        Ok(Self {
            manifest,
            db,
            gateway,
            activity,
            listen,
            token,
            running: None,
        })
    }
}

impl Component for CommunicationComponent {
    fn manifest(&self) -> &ComponentManifest {
        &self.manifest
    }

    fn initialize(
        &mut self,
        _context: ComponentContext,
    ) -> BoxFuture<'_, Result<(), ComponentError>> {
        Box::pin(async { Ok(()) })
    }

    fn start(&mut self) -> BoxFuture<'_, Result<(), ComponentError>> {
        Box::pin(async move {
            let storage =
                |e: StorageError| ComponentError::new(ErrorCategory::Storage, e.to_string());
            let db = self.db.require()?;
            let service = Arc::new(
                Service::new(db, Arc::clone(&self.gateway), Arc::clone(&self.activity))
                    .await
                    .map_err(storage)?,
            );
            let recovered = service.recover().await.map_err(storage)?;
            if recovered > 0 {
                warn!(
                    count = recovered,
                    "сообщения, ждавшие ответа при прошлом завершении, отмечены failed"
                );
            }
            let listener = tokio::net::TcpListener::bind(self.listen)
                .await
                .map_err(|e| {
                    ComponentError::new(
                        ErrorCategory::Network,
                        format!(
                            "внутренний API каналов: адрес {} не открыт: {e}",
                            self.listen
                        ),
                    )
                })?;
            let app = router(service, &self.token);
            let (stop, stopped) = oneshot::channel::<()>();
            let task = tokio::spawn(async move {
                axum::serve(listener, app)
                    .with_graceful_shutdown(async {
                        let _ = stopped.await;
                    })
                    .await
            });
            info!(listen = %self.listen, "внутренний API каналов открыт");
            self.running = Some(Running { stop, task });
            Ok(())
        })
    }

    fn stop(&mut self) -> BoxFuture<'_, Result<(), ComponentError>> {
        Box::pin(async move {
            if let Some(running) = self.running.take() {
                let _ = running.stop.send(());
                match running.task.await {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => warn!(error = %e, "внутренний API каналов завершился с ошибкой"),
                    Err(e) => warn!(error = %e, "задача внутреннего API каналов прервана"),
                }
            }
            Ok(())
        })
    }

    fn check_health(&mut self) -> BoxFuture<'_, Result<Health, ComponentError>> {
        Box::pin(async move {
            Ok(match &self.running {
                Some(running) if !running.task.is_finished() => Health::Healthy,
                Some(_) => Health::Degraded("внутренний API каналов не работает".into()),
                None => Health::Degraded("внутренний API каналов не открыт".into()),
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constant_time_comparison() {
        let a = digest(b"token-a");
        assert!(same(&a, &digest(b"token-a")));
        assert!(!same(&a, &digest(b"token-b")));
    }

    #[test]
    fn failure_reasons_map_to_notifications() {
        assert_eq!(
            FailureReason::Balance.notification(),
            ("model_balance", "important")
        );
        assert_eq!(
            FailureReason::Authentication.notification(),
            ("model_authentication", "important")
        );
        assert_eq!(
            FailureReason::Unavailable.notification(),
            ("model_unavailable", "normal")
        );
    }
}
