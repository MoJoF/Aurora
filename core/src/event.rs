//! Event Bus — внутрипроцессная шина событий (`CORE_ARCHITECTURE.md` §8).
//!
//! Событие сообщает о произошедшем факте; команды через шину не передаются (§8.6).
//! Источник события и время проставляет ядро: компонент публикует через выданный
//! ему [`EventPublisher`], привязанный к его идентификатору, и не может выдать
//! себя за другой компонент.
//!
//! Доставка — «не более одного раза» в пределах процесса: публикация никогда не
//! блокирует отправителя, очередь ограничена (§23). Отставший подписчик теряет
//! самые старые события и получает об этом явную ошибку [`RecvError::Lagged`].
//!
//! TBD: подтверждение обработки и повторная доставка важных событий (§8.5) требуют
//! постоянного хранилища (PHASE-04); классификация важности и схемы событий
//! (`CORE_ARCHITECTURE.md` §25) предварительные.

use std::fmt;
use std::sync::Arc;
use std::time::SystemTime;

use tokio::sync::broadcast;
use tracing::{debug, warn};
use uuid::Uuid;

use crate::component::ComponentId;

/// Максимальный размер данных события в сериализованном виде.
pub const MAX_PAYLOAD_BYTES: usize = 64 * 1024;

/// Максимальная длина типа события.
const MAX_TYPE_LEN: usize = 128;

/// Уникальный идентификатор события (UUIDv7: упорядочен по времени создания).
/// Обработчики используют его для идемпотентности (§8.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct EventId(Uuid);

impl EventId {
    fn generate() -> Self {
        Self(Uuid::now_v7())
    }
}

impl fmt::Display for EventId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// Идентификатор корреляции: связывает события и записи журнала одной операции.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CorrelationId(Uuid);

impl CorrelationId {
    /// Новый идентификатор для новой операции.
    pub fn new() -> Self {
        Self(Uuid::now_v7())
    }
}

impl Default for CorrelationId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for CorrelationId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// Тип события: сегменты `[a-z][a-z0-9_]*`, разделённые точкой, не меньше двух,
/// до 128 символов. Например, `module.started`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct EventType(String);

impl EventType {
    pub fn new(value: impl Into<String>) -> Result<Self, EventError> {
        let value = value.into();
        let invalid = |reason| EventError::InvalidType {
            value: value.clone(),
            reason,
        };
        if value.len() > MAX_TYPE_LEN {
            return Err(invalid("длиннее 128 символов"));
        }
        let segments: Vec<&str> = value.split('.').collect();
        if segments.len() < 2 {
            return Err(invalid("нужно не меньше двух сегментов через точку"));
        }
        if !segments.iter().all(|s| is_valid_segment(s)) {
            return Err(invalid("сегмент должен иметь вид [a-z][a-z0-9_]*"));
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for EventType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

fn is_valid_segment(segment: &str) -> bool {
    segment.starts_with(|c: char| c.is_ascii_lowercase())
        && segment
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// Важность события. Предварительная классификация (§8.3, TBD).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Severity {
    Info,
    Warning,
    Error,
    Critical,
}

/// Событие, подготовленное к публикации: всё, что задаёт отправитель.
#[derive(Debug, Clone)]
pub struct NewEvent {
    event_type: EventType,
    schema_version: u32,
    severity: Severity,
    correlation_id: CorrelationId,
    payload: serde_json::Value,
}

impl NewEvent {
    /// Событие версии схемы 1, важность `Info`, без данных.
    pub fn new(event_type: EventType, correlation_id: CorrelationId) -> Self {
        Self {
            event_type,
            schema_version: 1,
            severity: Severity::Info,
            correlation_id,
            payload: serde_json::Value::Null,
        }
    }

    #[must_use]
    pub fn with_schema_version(mut self, version: u32) -> Self {
        self.schema_version = version;
        self
    }

    #[must_use]
    pub fn with_severity(mut self, severity: Severity) -> Self {
        self.severity = severity;
        self
    }

    /// Данные события. Размер проверяется при публикации.
    #[must_use]
    pub fn with_payload(mut self, payload: serde_json::Value) -> Self {
        self.payload = payload;
        self
    }
}

/// Опубликованное событие (§8.3). Неизменяемо.
#[derive(Debug, Clone)]
pub struct Event {
    id: EventId,
    event_type: EventType,
    occurred_at: SystemTime,
    source: ComponentId,
    schema_version: u32,
    correlation_id: CorrelationId,
    severity: Severity,
    payload: serde_json::Value,
}

impl Event {
    pub fn id(&self) -> EventId {
        self.id
    }
    pub fn event_type(&self) -> &EventType {
        &self.event_type
    }
    pub fn occurred_at(&self) -> SystemTime {
        self.occurred_at
    }
    /// Компонент-источник; проставляется ядром, а не отправителем.
    pub fn source(&self) -> &ComponentId {
        &self.source
    }
    pub fn schema_version(&self) -> u32 {
        self.schema_version
    }
    pub fn correlation_id(&self) -> CorrelationId {
        self.correlation_id
    }
    pub fn severity(&self) -> Severity {
        self.severity
    }
    pub fn payload(&self) -> &serde_json::Value {
        &self.payload
    }
}

/// Ошибка создания или публикации события.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EventError {
    #[error("некорректный тип события `{value}`: {reason}")]
    InvalidType { value: String, reason: &'static str },

    #[error("некорректный фильтр событий `{value}`: {reason}")]
    InvalidFilter { value: String, reason: &'static str },

    #[error("данные события `{event_type}` занимают {size} байт, допустимо не больше {limit}")]
    PayloadTooLarge {
        event_type: EventType,
        size: usize,
        limit: usize,
    },
}

/// Ошибка получения события.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RecvError {
    /// Подписчик не успевал обрабатывать события; столько событий потеряно.
    #[error("пропущено событий: {0}")]
    Lagged(u64),
    /// Шина закрыта: ядро остановлено.
    #[error("шина событий закрыта")]
    Closed,
}

/// Шина событий. Создаётся ядром; компоненты получают доступ через
/// [`EventPublisher`] и [`EventBus::subscribe`].
#[derive(Debug, Clone)]
pub struct EventBus {
    sender: broadcast::Sender<Arc<Event>>,
}

impl EventBus {
    /// `capacity` — сколько последних событий хранится для отстающих подписчиков.
    pub(crate) fn new(capacity: usize) -> Self {
        let (sender, _) = broadcast::channel(capacity.max(1));
        Self { sender }
    }

    /// Публикатор, привязанный к источнику. Выдаётся только ядром.
    pub(crate) fn publisher(&self, source: ComponentId) -> EventPublisher {
        EventPublisher {
            source,
            sender: self.sender.clone(),
        }
    }

    /// Подписка на события, подходящие под фильтр. Получает только события,
    /// опубликованные после подписки. Отписка — удаление [`Subscription`].
    pub fn subscribe(&self, subscriber: ComponentId, filter: EventFilter) -> Subscription {
        Subscription {
            subscriber,
            filter,
            receiver: self.sender.subscribe(),
        }
    }
}

/// Право публиковать события от имени одного источника.
#[derive(Debug, Clone)]
pub struct EventPublisher {
    source: ComponentId,
    sender: broadcast::Sender<Arc<Event>>,
}

impl EventPublisher {
    /// Публикует событие. Не блокирует. Отсутствие подписчиков ошибкой не является.
    pub fn publish(&self, event: NewEvent) -> Result<EventId, EventError> {
        let size = serde_json::to_vec(&event.payload).map_or(usize::MAX, |b| b.len());
        if size > MAX_PAYLOAD_BYTES {
            return Err(EventError::PayloadTooLarge {
                event_type: event.event_type,
                size,
                limit: MAX_PAYLOAD_BYTES,
            });
        }
        let event = Event {
            id: EventId::generate(),
            event_type: event.event_type,
            occurred_at: SystemTime::now(),
            source: self.source.clone(),
            schema_version: event.schema_version,
            correlation_id: event.correlation_id,
            severity: event.severity,
            payload: event.payload,
        };
        let id = event.id;
        debug!(
            event_id = %id,
            event_type = %event.event_type,
            source = %event.source,
            correlation_id = %event.correlation_id,
            "событие опубликовано"
        );
        // Ошибка `send` означает только отсутствие подписчиков.
        let _ = self.sender.send(Arc::new(event));
        Ok(id)
    }

    /// Источник, от имени которого публикуются события.
    pub fn source(&self) -> &ComponentId {
        &self.source
    }
}

/// Фильтр по типу события: точный тип (`module.started`) или все типы с
/// префиксом (`module.*`). Пустой список шаблонов не пропускает ничего.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventFilter {
    all: bool,
    exact: Vec<EventType>,
    prefixes: Vec<String>,
}

impl EventFilter {
    /// Все события.
    pub fn all() -> Self {
        Self {
            all: true,
            exact: Vec::new(),
            prefixes: Vec::new(),
        }
    }

    /// События, подходящие хотя бы под один шаблон.
    pub fn of<'a>(patterns: impl IntoIterator<Item = &'a str>) -> Result<Self, EventError> {
        let mut filter = Self {
            all: false,
            exact: Vec::new(),
            prefixes: Vec::new(),
        };
        for pattern in patterns {
            match pattern.strip_suffix(".*") {
                Some(prefix) => {
                    if prefix.is_empty() || !prefix.split('.').all(is_valid_segment) {
                        return Err(EventError::InvalidFilter {
                            value: pattern.to_owned(),
                            reason: "префикс должен состоять из сегментов [a-z][a-z0-9_]*",
                        });
                    }
                    filter.prefixes.push(format!("{prefix}."));
                }
                None => filter.exact.push(EventType::new(pattern)?),
            }
        }
        Ok(filter)
    }

    pub fn matches(&self, event_type: &EventType) -> bool {
        self.all
            || self.exact.contains(event_type)
            || self
                .prefixes
                .iter()
                .any(|p| event_type.as_str().starts_with(p.as_str()))
    }
}

/// Подписка на события.
#[derive(Debug)]
pub struct Subscription {
    subscriber: ComponentId,
    filter: EventFilter,
    receiver: broadcast::Receiver<Arc<Event>>,
}

impl Subscription {
    /// Следующее подходящее событие.
    ///
    /// [`RecvError::Lagged`] сообщает о потерянных событиях; подписка остаётся
    /// рабочей, следующий вызов вернёт самое старое из сохранившихся событий.
    pub async fn recv(&mut self) -> Result<Arc<Event>, RecvError> {
        loop {
            match self.receiver.recv().await {
                Ok(event) if self.filter.matches(event.event_type()) => return Ok(event),
                Ok(_) => {}
                Err(broadcast::error::RecvError::Lagged(missed)) => {
                    warn!(subscriber = %self.subscriber, missed, "подписчик пропустил события");
                    return Err(RecvError::Lagged(missed));
                }
                Err(broadcast::error::RecvError::Closed) => return Err(RecvError::Closed),
            }
        }
    }

    /// Уже поступившее подходящее событие без ожидания, если оно есть.
    pub fn try_recv(&mut self) -> Option<Result<Arc<Event>, RecvError>> {
        loop {
            match self.receiver.try_recv() {
                Ok(event) if self.filter.matches(event.event_type()) => return Some(Ok(event)),
                Ok(_) => {}
                Err(broadcast::error::TryRecvError::Empty) => return None,
                Err(broadcast::error::TryRecvError::Lagged(missed)) => {
                    warn!(subscriber = %self.subscriber, missed, "подписчик пропустил события");
                    return Some(Err(RecvError::Lagged(missed)));
                }
                Err(broadcast::error::TryRecvError::Closed) => return Some(Err(RecvError::Closed)),
            }
        }
    }
}

/// Типы событий, которые публикует само ядро.
pub mod types {
    pub const MODULE_REGISTERED: &str = "module.registered";
    pub const MODULE_STARTED: &str = "module.started";
    pub const MODULE_STOPPED: &str = "module.stopped";
    pub const MODULE_FAILED: &str = "module.failed";
    pub const MODULE_DEGRADED: &str = "module.degraded";
    pub const MODULE_RECOVERED: &str = "module.recovered";
    pub const MODULE_DISABLED: &str = "module.disabled";
    pub const SYSTEM_STARTED: &str = "system.started";
    pub const SYSTEM_SHUTDOWN_REQUESTED: &str = "system.shutdown_requested";
    pub const SYSTEM_STOPPED: &str = "system.stopped";
    pub const SYSTEM_FAILED: &str = "system.failed";
    pub const SYSTEM_DEGRADED: &str = "system.degraded";
    pub const SYSTEM_RECOVERED: &str = "system.recovered";

    /// Все типы ядра — для проверки формата в тестах.
    pub const ALL: [&str; 13] = [
        MODULE_REGISTERED,
        MODULE_STARTED,
        MODULE_STOPPED,
        MODULE_FAILED,
        MODULE_DEGRADED,
        MODULE_RECOVERED,
        MODULE_DISABLED,
        SYSTEM_DEGRADED,
        SYSTEM_RECOVERED,
        SYSTEM_STARTED,
        SYSTEM_SHUTDOWN_REQUESTED,
        SYSTEM_STOPPED,
        SYSTEM_FAILED,
    ];
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(s: &str) -> ComponentId {
        ComponentId::new(s).unwrap()
    }

    fn event(t: &str) -> NewEvent {
        NewEvent::new(EventType::new(t).unwrap(), CorrelationId::new())
    }

    #[test]
    fn core_event_types_are_valid() {
        for t in types::ALL {
            assert!(EventType::new(t).is_ok(), "{t}");
        }
    }

    #[test]
    fn event_type_validation() {
        for ok in ["module.started", "a.b.c", "memory.item_updated", "x1.y2"] {
            assert!(EventType::new(ok).is_ok(), "{ok}");
        }
        let too_long = format!("a.{}", "b".repeat(127));
        for bad in [
            "",
            "module",
            "Module.started",
            "module.",
            ".started",
            "module..started",
            "module.Started",
            "module.1st",
            "module.started!",
            "модуль.запущен",
            too_long.as_str(),
        ] {
            assert!(EventType::new(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn filter_matching() {
        let f = EventFilter::of(["module.*", "system.stopped"]).unwrap();
        let t = |s: &str| EventType::new(s).unwrap();
        assert!(f.matches(&t("module.started")));
        assert!(f.matches(&t("module.health.changed")));
        assert!(f.matches(&t("system.stopped")));
        assert!(!f.matches(&t("system.started")));
        assert!(
            !f.matches(&t("modules.started")),
            "префикс сравнивается по сегментам"
        );
        assert!(EventFilter::all().matches(&t("any.thing")));
        assert!(!EventFilter::of([]).unwrap().matches(&t("any.thing")));
    }

    #[test]
    fn invalid_filters() {
        for bad in ["*", ".*", "Module.*", "module", "module.*.x"] {
            assert!(EventFilter::of([bad]).is_err(), "{bad}");
        }
    }

    #[tokio::test]
    async fn delivers_matching_events_with_source_set_by_core() {
        let bus = EventBus::new(16);
        let mut sub = bus.subscribe(id("observer"), EventFilter::of(["memory.*"]).unwrap());
        let publisher = bus.publisher(id("memory"));
        let corr = CorrelationId::new();

        publisher.publish(event("system.noise")).unwrap();
        let sent = publisher
            .publish(
                NewEvent::new(EventType::new("memory.updated").unwrap(), corr)
                    .with_severity(Severity::Warning)
                    .with_payload(serde_json::json!({"items": 3})),
            )
            .unwrap();

        let got = sub.recv().await.unwrap();
        assert_eq!(got.id(), sent);
        assert_eq!(got.event_type().as_str(), "memory.updated");
        assert_eq!(got.source(), &id("memory"));
        assert_eq!(got.correlation_id(), corr);
        assert_eq!(got.severity(), Severity::Warning);
        assert_eq!(got.schema_version(), 1);
        assert_eq!(got.payload()["items"], 3);
        assert!(sub.try_recv().is_none());
    }

    #[tokio::test]
    async fn every_subscriber_receives_the_event() {
        let bus = EventBus::new(16);
        let mut a = bus.subscribe(id("a"), EventFilter::all());
        let mut b = bus.subscribe(id("b"), EventFilter::all());
        bus.publisher(id("src")).publish(event("x.y")).unwrap();
        assert_eq!(a.recv().await.unwrap().event_type().as_str(), "x.y");
        assert_eq!(b.recv().await.unwrap().event_type().as_str(), "x.y");
    }

    #[test]
    fn publishing_without_subscribers_is_ok() {
        let bus = EventBus::new(16);
        assert!(bus.publisher(id("src")).publish(event("x.y")).is_ok());
    }

    #[test]
    fn event_ids_are_unique_and_ordered() {
        let bus = EventBus::new(16);
        let p = bus.publisher(id("src"));
        let ids: Vec<EventId> = (0..100).map(|_| p.publish(event("x.y")).unwrap()).collect();
        let mut sorted = ids.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted, ids, "UUIDv7 монотонны в пределах процесса");
    }

    #[test]
    fn oversized_payload_is_rejected() {
        let bus = EventBus::new(16);
        let mut sub = bus.subscribe(id("observer"), EventFilter::all());
        let big = "x".repeat(MAX_PAYLOAD_BYTES);
        let err = bus
            .publisher(id("src"))
            .publish(event("x.y").with_payload(serde_json::json!(big)))
            .unwrap_err();
        assert!(matches!(err, EventError::PayloadTooLarge { .. }));
        assert!(
            sub.try_recv().is_none(),
            "отклонённое событие не доставляется"
        );
    }

    #[test]
    fn lagging_subscriber_is_told_how_many_events_it_lost() {
        let bus = EventBus::new(16);
        let mut sub = bus.subscribe(id("slow"), EventFilter::all());
        let p = bus.publisher(id("src"));
        for _ in 0..20 {
            p.publish(event("x.y")).unwrap();
        }
        assert!(matches!(sub.try_recv(), Some(Err(RecvError::Lagged(4)))));
        // Подписка продолжает работать с самого старого сохранившегося события.
        let mut rest = 0;
        while let Some(Ok(_)) = sub.try_recv() {
            rest += 1;
        }
        assert_eq!(rest, 16);
    }

    #[tokio::test]
    async fn closed_bus_is_reported() {
        let bus = EventBus::new(16);
        let mut sub = bus.subscribe(id("observer"), EventFilter::all());
        drop(bus);
        assert_eq!(sub.recv().await.unwrap_err(), RecvError::Closed);
    }
}
