//! Доставка уведомлений Web Push (`COMMUNICATION_V1.md` §9).
//!
//! Адаптер забирает события ядра длинным опросом внутреннего API, шифрует их для каждой подписки (RFC 8291),
//! подписывает VAPID (RFC 8292) и отправляет в службу доставки браузера. Номер последнего доставленного
//! события хранится в схеме `web`, поэтому перезапуск не теряет и не повторяет события. Подписку, которую
//! служба отвергла (`404`/`410`), адаптер удаляет. Отдельная задача следит за доступностью ядра и сообщает
//! «Аврора недоступна» и «снова доступна».

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use aurora_storage::web::{MAX_LIST, PushSubscriptionRow};
use aurora_storage::{Database, StorageError, Uuid};
use axum::http::Method;
use serde::Serialize;
use serde_json::Value;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tracing::{error, info, warn};

use crate::core_client::CoreApi;
use crate::push::{self, PushError, Subscription, Vapid};
use crate::settings::PushConfig;

/// Уведомление для страницы: текст короткий, без содержания сообщений.
#[derive(Debug, Clone, Serialize)]
pub struct Payload {
    pub title: String,
    pub body: String,
    /// Диалог, который откроется по нажатию.
    pub conversation_id: Option<String>,
    /// Адрес страницы для открытия.
    pub url: String,
}

impl Payload {
    fn to_json(&self) -> Vec<u8> {
        serde_json::to_vec(self).unwrap_or_default()
    }
}

/// Подписки, отправка и состояние доставки.
pub struct PushService {
    db: Database,
    vapid: Vapid,
    config: PushConfig,
    http: reqwest::Client,
    /// Когда важное событие вида отправляли в последний раз (мс Unix).
    last_important: Mutex<HashMap<String, i64>>,
}

impl PushService {
    /// Служба уведомлений с ключом VAPID.
    ///
    /// # Errors
    /// [`PushError::BadEndpoint`] — неверный контакт VAPID; HTTP-клиент не создан.
    pub fn new(db: Database, vapid: Vapid, config: PushConfig) -> Result<Self, PushError> {
        if !(config.subject.starts_with("mailto:") || config.subject.starts_with("https://")) {
            return Err(PushError::BadEndpoint(
                "push.subject: ожидается mailto:… или https://…".into(),
            ));
        }
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|e| PushError::BadEndpoint(e.to_string()))?;
        Ok(Self {
            db,
            vapid,
            config,
            http,
            last_important: Mutex::new(HashMap::new()),
        })
    }

    /// Открытый ключ VAPID для страницы.
    #[must_use]
    pub fn public_key(&self) -> String {
        self.vapid.public_key()
    }

    /// Подписки браузера.
    ///
    /// # Errors
    /// Ошибки базы.
    pub async fn subscriptions(&self) -> Result<Vec<PushSubscriptionRow>, StorageError> {
        let mut tx = self.db.begin().await?;
        let rows = tx.web().subscriptions().await?;
        tx.rollback().await?;
        Ok(rows)
    }

    /// Сохраняет подписку устройства.
    ///
    /// # Errors
    /// [`StorageError::Validation`] — неверный адрес или ключи; ошибки базы.
    pub async fn add_subscription(
        &self,
        endpoint: &str,
        p256dh: Vec<u8>,
        auth: Vec<u8>,
        user_agent: Option<&str>,
    ) -> Result<(), StorageError> {
        let mut tx = self.db.begin().await?;
        tx.web()
            .save_subscription(&PushSubscriptionRow {
                subscription_id: Uuid::now_v7(),
                endpoint: endpoint.to_owned(),
                p256dh,
                auth,
                user_agent: user_agent.map(|value| value.chars().take(300).collect()),
            })
            .await?;
        tx.commit().await?;
        info!(endpoint, "подписка на уведомления сохранена");
        Ok(())
    }

    /// Удаляет подписку этого устройства. `false` — её не было.
    ///
    /// # Errors
    /// Ошибки базы.
    pub async fn remove_subscription(&self, endpoint: &str) -> Result<bool, StorageError> {
        let mut tx = self.db.begin().await?;
        let removed = tx.web().delete_subscription(endpoint).await?;
        tx.commit().await?;
        Ok(removed)
    }

    /// Удаляет все подписки; возвращает их число.
    ///
    /// # Errors
    /// Ошибки базы.
    pub async fn remove_all(&self) -> Result<u64, StorageError> {
        let mut tx = self.db.begin().await?;
        let removed = tx.web().delete_all_subscriptions().await?;
        tx.commit().await?;
        Ok(removed)
    }

    /// Номер последнего доставленного события.
    ///
    /// # Errors
    /// Ошибки базы.
    pub async fn last_delivered(&self) -> Result<i64, StorageError> {
        let mut tx = self.db.begin().await?;
        let value = tx.web().last_delivered().await?;
        tx.rollback().await?;
        Ok(value)
    }

    async fn remember_delivered(&self, id: i64) -> Result<(), StorageError> {
        let mut tx = self.db.begin().await?;
        tx.web().set_last_delivered(id).await?;
        tx.commit().await
    }

    /// Отправляет уведомление на все подписки. `kind` — для объединения важных событий.
    ///
    /// Возвращает число доставленных сообщений.
    pub async fn notify(
        &self,
        kind: &str,
        payload: &Payload,
        important: bool,
        now_ms: i64,
    ) -> usize {
        if important && self.quiet(kind, now_ms) {
            return 0;
        }
        let subscriptions = match self.subscriptions().await {
            Ok(rows) => rows,
            Err(error) => {
                error!(%error, "уведомления: подписки не прочитаны");
                return 0;
            }
        };
        let body = payload.to_json();
        let mut sent = 0;
        for row in subscriptions {
            let subscription = Subscription {
                endpoint: row.endpoint.clone(),
                p256dh: row.p256dh.clone(),
                auth: row.auth.clone(),
            };
            match self.deliver(&subscription, &body, now_ms).await {
                Ok(Outcome::Delivered) => sent += 1,
                Ok(Outcome::Gone) => {
                    if let Err(error) = self.remove_subscription(&row.endpoint).await {
                        warn!(error = %error, "уведомления: недействительная подписка не удалена");
                    } else {
                        info!(endpoint = %row.endpoint, "уведомления: подписка удалена (404/410)");
                    }
                }
                Ok(Outcome::Failed(reason)) => {
                    warn!(endpoint = %row.endpoint, reason, "уведомления: сообщение не доставлено")
                }
                Err(error) => {
                    warn!(endpoint = %row.endpoint, %error, "уведомления: сообщение не зашифровано")
                }
            }
        }
        if important && sent > 0 {
            self.last_important
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(kind.to_owned(), now_ms);
        }
        sent
    }

    fn quiet(&self, kind: &str, now_ms: i64) -> bool {
        let quiet = i64::try_from(self.config.important_quiet_secs)
            .unwrap_or(0)
            .saturating_mul(1000);
        let last = self
            .last_important
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(kind)
            .copied();
        last.is_some_and(|at| now_ms.saturating_sub(at) < quiet)
    }

    async fn deliver(
        &self,
        subscription: &Subscription,
        body: &[u8],
        now_secs_ms: i64,
    ) -> Result<Outcome, PushError> {
        let Ok(url) = reqwest::Url::parse(&subscription.endpoint) else {
            return Ok(Outcome::Failed("адрес службы доставки".into()));
        };
        if url.scheme() != "https" && !self.config.allow_http {
            return Ok(Outcome::Failed("служба доставки без HTTPS".into()));
        }
        let encrypted = push::encrypt(subscription, body)?;
        let now_secs = u64::try_from(now_secs_ms / 1000).unwrap_or(0);
        let authorization =
            self.vapid
                .authorization(&subscription.endpoint, &self.config.subject, now_secs)?;
        let response = self
            .http
            .post(subscription.endpoint.clone())
            .header("ttl", self.config.ttl_secs.to_string())
            .header("content-encoding", "aes128gcm")
            .header("content-type", "application/octet-stream")
            .header("authorization", authorization)
            .body(encrypted)
            .send()
            .await;
        match response {
            Ok(response) => match response.status().as_u16() {
                200..=299 => Ok(Outcome::Delivered),
                404 | 410 => Ok(Outcome::Gone),
                other => Ok(Outcome::Failed(format!("служба ответила {other}"))),
            },
            Err(error) => Ok(Outcome::Failed(error.to_string())),
        }
    }
}

enum Outcome {
    Delivered,
    Gone,
    Failed(String),
}

/// Уведомления из событий ядра (`conversation.notifications`).
#[derive(Debug, Clone)]
struct Event {
    id: i64,
    kind: String,
    importance: String,
    conversation_id: Option<Uuid>,
}

/// Запущенный воркер: события и проверка доступности ядра.
pub struct PushWorker {
    stop: Option<watch::Sender<bool>>,
    tasks: Vec<JoinHandle<()>>,
}

impl PushWorker {
    /// Запускает доставку уведомлений и наблюдение за ядром.
    pub fn start(service: Arc<PushService>, core: Arc<dyn CoreApi>, config: PushConfig) -> Self {
        let (stop, stopped) = watch::channel(false);
        let notifications = {
            let service = Arc::clone(&service);
            let core = Arc::clone(&core);
            let config = config.clone();
            let mut stopped = stopped.clone();
            tokio::spawn(async move {
                let mut last = match service.last_delivered().await {
                    Ok(value) => value,
                    Err(error) => {
                        error!(%error, "уведомления: номер последнего доставленного не прочитан");
                        0
                    }
                };
                loop {
                    let path = format!(
                        "/internal/v1/notifications?after={last}&wait={}",
                        config.poll_wait_secs
                    );
                    let response = tokio::select! {
                        _ = stopped.changed() => break,
                        response = core.request(Method::GET, path, None) => response,
                    };
                    let events = match response {
                        Ok(response) if response.status.is_success() => {
                            parse_events(&response.body)
                        }
                        Ok(response) => {
                            warn!(status = %response.status, "уведомления: ядро отказало");
                            Vec::new()
                        }
                        Err(error) => {
                            warn!(%error, "уведомления: ядро недоступно");
                            Vec::new()
                        }
                    };
                    if events.is_empty() {
                        continue;
                    }
                    let titles = conversation_titles(&core).await;
                    for event in &events {
                        let payload = payload_for(event, &titles);
                        let important = event.importance == "important";
                        service
                            .notify(&event.kind, &payload, important, now_ms())
                            .await;
                    }
                    if let Some(max) = events.iter().map(|event| event.id).max() {
                        last = max;
                        if let Err(error) = service.remember_delivered(max).await {
                            error!(%error, "уведомления: номер доставленного не сохранён");
                        }
                    }
                }
            })
        };
        let availability = {
            let service = Arc::clone(&service);
            let core = Arc::clone(&core);
            let mut stopped = stopped.clone();
            let check = Duration::from_secs(config.availability_check_secs.max(1));
            let timeout = i64::try_from(config.availability_timeout_secs)
                .unwrap_or(120)
                .saturating_mul(1000);
            tokio::spawn(async move {
                let mut down_since: Option<i64> = None;
                let mut told = false;
                loop {
                    tokio::select! {
                        _ = stopped.changed() => break,
                        _ = tokio::time::sleep(check) => {}
                    }
                    let available = matches!(
                        core.request(Method::GET, "/internal/v1/status".into(), None).await,
                        Ok(response) if response.status.is_success()
                    );
                    let (next_down, next_told, action) =
                        availability_step(available, down_since, told, now_ms(), timeout);
                    down_since = next_down;
                    told = next_told;
                    match action {
                        AvailabilityAction::BecameAvailable => {
                            let payload = Payload {
                                title: "Аврора снова доступна".into(),
                                body: "Ядро отвечает, можно продолжать разговор.".into(),
                                conversation_id: None,
                                url: "/".into(),
                            };
                            service
                                .notify("core_available", &payload, false, now_ms())
                                .await;
                        }
                        AvailabilityAction::WentDown => {
                            let payload = Payload {
                                title: "Аврора недоступна".into(),
                                body: "Ядро не отвечает дольше двух минут.".into(),
                                conversation_id: None,
                                url: "/".into(),
                            };
                            service
                                .notify("core_unavailable", &payload, true, now_ms())
                                .await;
                        }
                        AvailabilityAction::None => {}
                    }
                }
            })
        };
        Self {
            stop: Some(stop),
            tasks: vec![notifications, availability],
        }
    }

    /// Останавливает воркер.
    pub async fn stop(mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(true);
        }
        for task in self.tasks {
            let _ = task.await;
        }
    }
}

/// Что делать при проверке доступности ядра (`COMMUNICATION_V1.md` §9).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AvailabilityAction {
    None,
    WentDown,
    BecameAvailable,
}

fn availability_step(
    available: bool,
    down_since: Option<i64>,
    told: bool,
    now_ms: i64,
    timeout_ms: i64,
) -> (Option<i64>, bool, AvailabilityAction) {
    if available {
        let action = if told {
            AvailabilityAction::BecameAvailable
        } else {
            AvailabilityAction::None
        };
        (None, false, action)
    } else {
        let since = down_since.unwrap_or(now_ms);
        if !told && now_ms.saturating_sub(since) >= timeout_ms {
            (Some(since), true, AvailabilityAction::WentDown)
        } else {
            (Some(since), told, AvailabilityAction::None)
        }
    }
}

fn parse_events(body: &[u8]) -> Vec<Event> {
    let Ok(value) = serde_json::from_slice::<Value>(body) else {
        return Vec::new();
    };
    let Some(rows) = value.get("data").and_then(Value::as_array) else {
        return Vec::new();
    };
    rows.iter()
        .filter_map(|row| {
            Some(Event {
                id: row.get("id")?.as_i64()?,
                kind: row.get("kind")?.as_str()?.to_owned(),
                importance: row.get("importance")?.as_str()?.to_owned(),
                conversation_id: row
                    .get("conversation_id")
                    .and_then(Value::as_str)
                    .and_then(|value| value.parse().ok()),
            })
        })
        .collect()
}

/// Названия диалогов для текста уведомления; ядро недоступно — без названий.
async fn conversation_titles(core: &Arc<dyn CoreApi>) -> HashMap<Uuid, String> {
    let mut titles = HashMap::new();
    let Ok(response) = core
        .request(
            Method::GET,
            format!("/internal/v1/conversations?limit={MAX_LIST}"),
            None,
        )
        .await
    else {
        return titles;
    };
    if !response.status.is_success() {
        return titles;
    }
    let Ok(value) = serde_json::from_slice::<Value>(&response.body) else {
        return titles;
    };
    if let Some(rows) = value.get("data").and_then(Value::as_array) {
        for row in rows {
            let (Some(id), Some(title)) = (
                row.get("id").and_then(Value::as_str),
                row.get("title").and_then(Value::as_str),
            ) else {
                continue;
            };
            if let Ok(id) = id.parse() {
                titles.insert(id, title.to_owned());
            }
        }
    }
    titles
}

fn payload_for(event: &Event, titles: &HashMap<Uuid, String>) -> Payload {
    let title = match event.kind.as_str() {
        "model_balance" => "Аврора не может отвечать",
        "model_authentication" => "Аврора не может отвечать",
        "model_unavailable" => "Модель недоступна",
        _ => "Аврора ответила",
    };
    let body = match event.kind.as_str() {
        "model_balance" => "На балансе модели нет средств.",
        "model_authentication" => "Ключ модели не принят.",
        "model_unavailable" => "Ответ не получен: модель недоступна.",
        _ => "",
    };
    let body = if event.kind == "reply" {
        match event.conversation_id.and_then(|id| titles.get(&id)) {
            Some(name) => format!("Новое сообщение в диалоге «{name}»."),
            None => "Новое сообщение в диалоге.".to_owned(),
        }
    } else {
        body.to_owned()
    };
    Payload {
        title: title.to_owned(),
        body,
        conversation_id: event.conversation_id.map(|id| id.to_string()),
        url: event
            .conversation_id
            .map_or_else(|| "/".to_owned(), |id| format!("/?conversation={id}")),
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(kind: &str, importance: &str) -> Event {
        Event {
            id: 1,
            kind: kind.to_owned(),
            importance: importance.to_owned(),
            conversation_id: None,
        }
    }

    #[test]
    fn payloads_are_short_and_do_not_include_message_text() {
        let reply = payload_for(&event("reply", "normal"), &HashMap::new());
        assert_eq!(reply.title, "Аврора ответила");
        assert!(!reply.body.is_empty());
        let balance = payload_for(&event("model_balance", "important"), &HashMap::new());
        assert_eq!(balance.title, "Аврора не может отвечать");
        assert!(balance.body.contains("средств"));
        // Диалог открывается по ссылке.
        let mut with_conversation = event("reply", "normal");
        let id = Uuid::now_v7();
        with_conversation.conversation_id = Some(id);
        let payload = payload_for(&with_conversation, &HashMap::new());
        assert_eq!(
            payload.conversation_id.as_deref(),
            Some(id.to_string().as_str())
        );
        assert!(payload.url.contains(&id.to_string()));
    }

    #[test]
    fn parses_events_and_skips_unknown() {
        let body = br#"{"data":[{"id":7,"kind":"reply","importance":"normal",
            "conversation_id":"01a00000-0000-7000-8000-000000000001","created_at":"2026-12-13T00:00:00.000Z"},
            {"id":8,"kind":"model_balance","importance":"important","conversation_id":null}]}"#;
        let events = parse_events(body);
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].id, 7);
        assert_eq!(events[0].kind, "reply");
        assert_eq!(events[1].kind, "model_balance");
        assert!(parse_events(b"not json").is_empty());
    }

    #[test]
    fn title_uses_conversation_name() {
        let id = Uuid::now_v7();
        let mut titles = HashMap::new();
        titles.insert(id, "Про джаз".to_owned());
        let mut event = event("reply", "normal");
        event.conversation_id = Some(id);
        let payload = payload_for(&event, &titles);
        assert!(payload.body.contains("Про джаз"));
    }

    #[test]
    fn availability_reports_once_down_and_once_up() {
        let timeout = 120_000;
        // Ядро недоступно: сначала только запоминаем время.
        let (down, told, action) = availability_step(false, None, false, 1_000, timeout);
        assert_eq!(down, Some(1_000));
        assert!(!told);
        assert_eq!(action, AvailabilityAction::None);
        // Через минуту — ещё тихо.
        let (down, told, action) = availability_step(false, down, told, 61_000, timeout);
        assert!(!told);
        assert_eq!(action, AvailabilityAction::None);
        // Дольше двух минут — сообщаем один раз.
        let (down, told, action) = availability_step(false, down, told, 121_000, timeout);
        assert!(told);
        assert_eq!(action, AvailabilityAction::WentDown);
        let (_, told, action) = availability_step(false, down, told, 200_000, timeout);
        assert!(told);
        assert_eq!(action, AvailabilityAction::None);
        // Ядро ответило — сообщаем «снова доступна» один раз.
        let (down, told, action) = availability_step(true, None, true, 300_000, timeout);
        assert_eq!(down, None);
        assert!(!told);
        assert_eq!(action, AvailabilityAction::BecameAvailable);
        let (_, told, action) = availability_step(true, None, false, 400_000, timeout);
        assert!(!told);
        assert_eq!(action, AvailabilityAction::None);
    }
}
