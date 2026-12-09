//! Запуск и штатная остановка компонентов; реестр зарегистрированных компонентов.
//!
//! Запускает компоненты в порядке зависимостей (без них — в порядке добавления)
//! и останавливает в обратном порядке, ограничивая каждую операцию тайм-аутом
//! (`CORE_ARCHITECTURE.md` §21.1, `CODING_STANDARDS.md` §8.5). При сбое запуска уже
//! подготовленные компоненты останавливаются, система переходит в `Failed` и не
//! возобновляет работу сама. Зависимости проверяются до первого вызова компонента.
//!
//! Реестр: копия манифеста и состояние каждого компонента. Каждый компонент при
//! инициализации получает [`ComponentContext`] с публикатором, привязанным к его id.
//! Изменения жизненного цикла публикуются как события (`event::types`); запуск и
//! остановка имеют свои идентификаторы корреляции — в событиях и в журнале.
//!
//! Во время работы `run` периодически проверяет состояние компонентов, реагирует
//! на неисправности по решению Error Handler и выполняет команды управления
//! (модуль `supervision`).
//!
//! Аварийная остановка — отдельный процесс `aurora-guardian` (ADR-0005, PHASE-03).

mod supervision;

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc;
use tokio::time::MissedTickBehavior;

use serde_json::json;
use tracing::{Instrument, debug, error, info, info_span, warn};

use crate::component::{BoxFuture, Component, ComponentContext, ComponentId, ComponentState};
use crate::config::CoreConfig;
use crate::dependency::{Node, start_order};
use crate::error::{ComponentError, CoreError};
use crate::error_handler::{ErrorHandler, RestartPolicy};
use crate::event::{
    CorrelationId, EventBus, EventFilter, EventPublisher, EventType, NewEvent, Severity,
    Subscription, types,
};
use crate::lifecycle::SystemState;
use crate::manifest::ComponentManifest;
use crate::state::{StateManager, StateView};

use supervision::{CONTROL_QUEUE, ControlRequest};
pub use supervision::{ComponentControl, ControlCommand, ControlError, ControlHandle};

/// Параметры работы ядра.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LauncherSettings {
    /// Тайм-аут каждой операции компонента (`initialize`, `start`, `stop`, `check_health`).
    pub operation_timeout: Duration,
    /// Ёмкость очереди шины событий.
    pub event_bus_capacity: usize,
    /// Интервал проверки состояния компонентов.
    pub health_check_interval: Duration,
    /// Ограничение автоматических перезапусков.
    pub restart_policy: RestartPolicy,
}

impl LauncherSettings {
    pub fn from_config(config: &CoreConfig) -> Self {
        Self {
            operation_timeout: config.shutdown.component_timeout(),
            event_bus_capacity: config.event_bus.capacity,
            health_check_interval: config.health.check_interval(),
            restart_policy: RestartPolicy {
                max_restarts: config.recovery.max_restarts,
                window: config.recovery.window(),
            },
        }
    }
}

/// Идентификатор, от имени которого ядро публикует события. Зарезервирован.
pub const CORE_SOURCE_ID: &str = "core";

/// Операция над компонентом.
enum Operation {
    Initialize(ComponentContext),
    Start,
    Stop,
}

impl Operation {
    const fn name(&self) -> &'static str {
        match self {
            Self::Initialize(_) => "initialize",
            Self::Start => "start",
            Self::Stop => "stop",
        }
    }
}

/// Компонент вместе с его состоянием, которым владеет ядро.
struct Managed {
    component: Box<dyn Component>,
    /// Копия манифеста на момент регистрации: компонент не может изменить
    /// свои зависимости после добавления.
    manifest: ComponentManifest,
    state: ComponentState,
    /// Каждый переход сразу отражается в общем снимке состояния.
    states: Arc<StateManager>,
}

impl Managed {
    fn id(&self) -> &ComponentId {
        self.manifest.id()
    }

    fn transition(&mut self, to: ComponentState) -> Result<(), CoreError> {
        if !self.state.can_transition_to(to) {
            return Err(CoreError::InvalidComponentTransition {
                component: self.id().clone(),
                from: self.state,
                to,
            });
        }
        debug!(component = %self.id(), from = ?self.state, to = ?to, "переход состояния компонента");
        self.state = to;
        self.states.set_component(self.manifest.id(), to);
        Ok(())
    }

    /// Переводит компонент в `Failed`, если это допустимо из текущего состояния.
    fn mark_failed(&mut self) {
        if let Err(e) = self.transition(ComponentState::Failed) {
            warn!(component = %self.id(), error = %e, "не удалось отметить компонент как Failed");
        }
    }

    async fn invoke(&mut self, operation: Operation, timeout: Duration) -> Result<(), CoreError> {
        let component = self.id().clone();
        let name = operation.name();
        let future: BoxFuture<'_, Result<(), ComponentError>> = match operation {
            Operation::Initialize(context) => self.component.initialize(context),
            Operation::Start => self.component.start(),
            Operation::Stop => self.component.stop(),
        };
        match tokio::time::timeout(timeout, future).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(source)) => Err(CoreError::Component {
                component,
                operation: name,
                source,
            }),
            // Future прерван: состояние компонента неизвестно, далее он считается Failed.
            Err(_elapsed) => Err(CoreError::Timeout {
                component,
                operation: name,
                timeout,
            }),
        }
    }
}

/// Публикует событие ядра. Сбой публикации не прерывает управление жизненным
/// циклом, но записывается в журнал.
fn emit(
    publisher: &EventPublisher,
    event_type: &'static str,
    correlation_id: CorrelationId,
    severity: Severity,
    payload: serde_json::Value,
) {
    let result = EventType::new(event_type).and_then(|t| {
        publisher.publish(
            NewEvent::new(t, correlation_id)
                .with_severity(severity)
                .with_payload(payload),
        )
    });
    if let Err(e) = result {
        warn!(event_type, error = %e, "событие ядра не опубликовано");
    }
}

/// Запускает и останавливает набор компонентов.
pub struct Launcher {
    state: SystemState,
    components: Vec<Managed>,
    settings: LauncherSettings,
    bus: EventBus,
    publisher: EventPublisher,
    states: Arc<StateManager>,
    errors: ErrorHandler,
    control_sender: mpsc::Sender<ControlRequest>,
    control_receiver: mpsc::Receiver<ControlRequest>,
}

impl Launcher {
    pub fn new(settings: LauncherSettings) -> Self {
        let bus = EventBus::new(settings.event_bus_capacity);
        let publisher = bus.publisher(ComponentId::reserved(CORE_SOURCE_ID));
        let (control_sender, control_receiver) = mpsc::channel(CONTROL_QUEUE);
        Self {
            state: SystemState::Uninitialized,
            components: Vec::new(),
            settings,
            bus,
            publisher,
            states: Arc::new(StateManager::new()),
            errors: ErrorHandler::new(settings.restart_policy),
            control_sender,
            control_receiver,
        }
    }

    /// Административное управление компонентами во время работы. Не передавайте
    /// его компонентам: это право владельца (проверка полномочий — PHASE-03).
    pub fn control(&self) -> ControlHandle {
        ControlHandle::new(self.control_sender.clone())
    }

    /// Сколько ошибок компонента зарегистрировано за время работы процесса.
    pub fn error_count(&self, id: &ComponentId) -> u64 {
        self.errors.error_count(id)
    }

    /// Добавляет компонент. Допустимо только до запуска; идентификаторы уникальны,
    /// идентификатор ядра (`core`) занимать нельзя.
    pub fn add(&mut self, component: Box<dyn Component>) -> Result<(), CoreError> {
        if self.state != SystemState::Uninitialized {
            return Err(CoreError::InvalidSystemTransition {
                from: self.state,
                to: SystemState::Uninitialized,
            });
        }
        let manifest = component.manifest().clone();
        if manifest.id().as_str() == CORE_SOURCE_ID {
            return Err(CoreError::ReservedComponentId(manifest.id().clone()));
        }
        if self.components.iter().any(|m| m.id() == manifest.id()) {
            return Err(CoreError::DuplicateComponent(manifest.id().clone()));
        }
        let dependencies: Vec<&str> = manifest
            .dependencies()
            .iter()
            .map(ComponentId::as_str)
            .collect();
        info!(
            component = %manifest.id(),
            version = %manifest.version(),
            ?dependencies,
            "компонент зарегистрирован"
        );
        emit(
            &self.publisher,
            types::MODULE_REGISTERED,
            CorrelationId::new(),
            Severity::Info,
            json!({
                "component": manifest.id().as_str(),
                "version": manifest.version().to_string(),
                "dependencies": dependencies,
            }),
        );
        self.states
            .add_component(manifest.id().clone(), manifest.version());
        self.components.push(Managed {
            component,
            manifest,
            state: ComponentState::Registered,
            states: Arc::clone(&self.states),
        });
        Ok(())
    }

    /// Подписка на события шины — для наблюдателей вне компонентов
    /// (журналы, административные инструменты, тесты).
    pub fn subscribe(&self, subscriber: ComponentId, filter: EventFilter) -> Subscription {
        self.bus.subscribe(subscriber, filter)
    }

    /// Доступ к снимку состояния системы только на чтение; действует и во
    /// время `run`, когда сам `Launcher` занят.
    pub fn state_view(&self) -> StateView {
        self.states.view()
    }

    /// Текущее состояние системы.
    pub fn state(&self) -> SystemState {
        self.state
    }

    /// Манифест зарегистрированного компонента.
    pub fn manifest(&self, id: &ComponentId) -> Option<&ComponentManifest> {
        self.components
            .iter()
            .find(|m| m.id() == id)
            .map(|m| &m.manifest)
    }

    /// Состояние компонента по идентификатору.
    pub fn component_state(&self, id: &ComponentId) -> Option<ComponentState> {
        self.components
            .iter()
            .find(|m| m.id() == id)
            .map(|m| m.state)
    }

    /// Запускает компоненты, работает до завершения `shutdown`, затем штатно останавливается.
    ///
    /// Может быть вызван один раз. Возвращает ошибку, если запуск не удался или
    /// хотя бы один компонент не остановился штатно.
    pub async fn run<F>(&mut self, shutdown: F) -> Result<(), CoreError>
    where
        F: Future<Output = ()>,
    {
        self.set_state(SystemState::Initializing)?;

        let startup = CorrelationId::new();
        self.startup(startup)
            .instrument(info_span!("startup", correlation_id = %startup))
            .await?;

        self.supervise(shutdown).await;

        let stop = CorrelationId::new();
        self.shutdown(stop)
            .instrument(info_span!("shutdown", correlation_id = %stop))
            .await
    }

    /// Работа до запроса остановки: проверки состояния и команды управления.
    /// Каждое действие получает свой идентификатор корреляции.
    async fn supervise<F>(&mut self, shutdown: F)
    where
        F: Future<Output = ()>,
    {
        let mut shutdown = std::pin::pin!(shutdown);
        let interval = self.settings.health_check_interval;
        let mut ticker = tokio::time::interval_at(tokio::time::Instant::now() + interval, interval);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);

        loop {
            tokio::select! {
                // Запрос остановки важнее очередной проверки или команды.
                biased;
                () = &mut shutdown => break,
                Some(request) = self.control_receiver.recv() => {
                    let correlation_id = CorrelationId::new();
                    self.handle_control(request, correlation_id)
                        .instrument(info_span!("control", correlation_id = %correlation_id))
                        .await;
                }
                _ = ticker.tick() => {
                    let correlation_id = CorrelationId::new();
                    self.check_health(correlation_id)
                        .instrument(info_span!("health", correlation_id = %correlation_id))
                        .await;
                }
            }
        }
    }

    async fn startup(&mut self, correlation_id: CorrelationId) -> Result<(), CoreError> {
        // Зависимости проверяются до вызова любого компонента (§5.2, шаг 7).
        if let Err(e) = self.order_by_dependencies() {
            error!(error = %e, error_code = e.category().code(), "состав системы некорректен");
            self.fail(correlation_id, &e)?;
            return Err(e);
        }

        if let Err(start_error) = self.start_all(correlation_id).await {
            error!(
                error = %start_error,
                error_code = start_error.category().code(),
                "запуск не удался, останавливаю подготовленные компоненты"
            );
            self.set_state(SystemState::ShuttingDown)?;
            if let Err(stop_error) = self.stop_all(correlation_id).await {
                error!(error = %stop_error, "остановка после неудачного запуска не завершена");
            }
            self.fail(correlation_id, &start_error)?;
            return Err(start_error);
        }

        self.set_state(SystemState::Ready)?;
        self.set_state(SystemState::Running)?;
        info!(components = self.components.len(), "система работает");
        emit(
            &self.publisher,
            types::SYSTEM_STARTED,
            correlation_id,
            Severity::Info,
            json!({ "components": self.components.len() }),
        );
        Ok(())
    }

    async fn shutdown(&mut self, correlation_id: CorrelationId) -> Result<(), CoreError> {
        info!("получен запрос штатной остановки");
        emit(
            &self.publisher,
            types::SYSTEM_SHUTDOWN_REQUESTED,
            correlation_id,
            Severity::Info,
            serde_json::Value::Null,
        );
        self.set_state(SystemState::ShuttingDown)?;
        match self.stop_all(correlation_id).await {
            Ok(()) => {
                self.set_state(SystemState::Stopped)?;
                info!("система остановлена");
                emit(
                    &self.publisher,
                    types::SYSTEM_STOPPED,
                    correlation_id,
                    Severity::Info,
                    serde_json::Value::Null,
                );
                Ok(())
            }
            Err(e) => {
                self.fail(correlation_id, &e)?;
                Err(e)
            }
        }
    }

    /// Переводит систему в `Failed` и сообщает об этом событием.
    fn fail(&mut self, correlation_id: CorrelationId, cause: &CoreError) -> Result<(), CoreError> {
        self.set_state(SystemState::Failed)?;
        emit(
            &self.publisher,
            types::SYSTEM_FAILED,
            correlation_id,
            Severity::Critical,
            json!({ "error": cause.to_string(), "error_code": cause.category().code() }),
        );
        Ok(())
    }

    fn set_state(&mut self, to: SystemState) -> Result<(), CoreError> {
        if !self.state.can_transition_to(to) {
            return Err(CoreError::InvalidSystemTransition {
                from: self.state,
                to,
            });
        }
        info!(from = ?self.state, to = ?to, "переход состояния системы");
        self.state = to;
        self.states.set_system(to);
        Ok(())
    }

    /// Переупорядочивает компоненты так, чтобы зависимости запускались первыми
    /// (а при остановке в обратном порядке — останавливались последними).
    fn order_by_dependencies(&mut self) -> Result<(), CoreError> {
        let order = {
            let nodes: Vec<Node<'_>> = self
                .components
                .iter()
                .map(|m| (m.id(), m.manifest.dependencies()))
                .collect();
            start_order(&nodes)?
        };
        let mut slots: Vec<Option<Managed>> = self.components.drain(..).map(Some).collect();
        self.components = order
            .into_iter()
            .filter_map(|i| slots.get_mut(i).and_then(Option::take))
            .collect();
        debug!(
            order = ?self.components.iter().map(|m| m.id().as_str()).collect::<Vec<_>>(),
            "порядок запуска компонентов"
        );
        Ok(())
    }

    async fn start_all(&mut self, correlation_id: CorrelationId) -> Result<(), CoreError> {
        let timeout = self.settings.operation_timeout;

        for managed in &mut self.components {
            managed.transition(ComponentState::Initializing)?;
            let context = ComponentContext::new(
                self.bus.publisher(managed.id().clone()),
                self.bus.clone(),
                self.states.view(),
            );
            if let Err(e) = managed
                .invoke(Operation::Initialize(context), timeout)
                .await
            {
                managed.mark_failed();
                emit_module_failed(&self.publisher, correlation_id, managed.id(), &e, None);
                return Err(e);
            }
        }

        self.set_state(SystemState::Starting)?;

        for managed in &mut self.components {
            managed.transition(ComponentState::Starting)?;
            if let Err(e) = managed.invoke(Operation::Start, timeout).await {
                managed.mark_failed();
                emit_module_failed(&self.publisher, correlation_id, managed.id(), &e, None);
                return Err(e);
            }
            managed.transition(ComponentState::Active)?;
            info!(component = %managed.id(), "компонент запущен");
            emit(
                &self.publisher,
                types::MODULE_STARTED,
                correlation_id,
                Severity::Info,
                json!({ "component": managed.id().as_str() }),
            );
        }
        Ok(())
    }

    /// Останавливает в обратном порядке все компоненты, которым это требуется.
    /// Сбой одного компонента не прерывает остановку остальных.
    async fn stop_all(&mut self, correlation_id: CorrelationId) -> Result<(), CoreError> {
        let timeout = self.settings.operation_timeout;
        let mut failed = Vec::new();

        for managed in self.components.iter_mut().rev() {
            if !managed.state.requires_stop() {
                continue;
            }
            if let Err(e) = managed.transition(ComponentState::Stopping) {
                error!(error = %e, "компонент нельзя перевести в Stopping");
                failed.push(managed.id().clone());
                continue;
            }
            match managed.invoke(Operation::Stop, timeout).await {
                Ok(()) => {
                    managed.transition(ComponentState::Stopped)?;
                    info!(component = %managed.id(), "компонент остановлен");
                    emit(
                        &self.publisher,
                        types::MODULE_STOPPED,
                        correlation_id,
                        Severity::Info,
                        json!({ "component": managed.id().as_str() }),
                    );
                }
                Err(e) => {
                    error!(
                        component = %managed.id(),
                        error = %e,
                        error_code = e.category().code(),
                        "компонент не остановился штатно"
                    );
                    managed.mark_failed();
                    emit_module_failed(&self.publisher, correlation_id, managed.id(), &e, None);
                    failed.push(managed.id().clone());
                }
            }
        }

        if failed.is_empty() {
            Ok(())
        } else {
            Err(CoreError::ShutdownIncomplete(failed))
        }
    }
}

/// Сообщает о сбое компонента; `action` — выбранная реакция, если она есть.
fn emit_module_failed(
    publisher: &EventPublisher,
    correlation_id: CorrelationId,
    component: &ComponentId,
    cause: &CoreError,
    action: Option<&'static str>,
) {
    emit(
        publisher,
        types::MODULE_FAILED,
        correlation_id,
        Severity::Error,
        json!({
            "component": component.as_str(),
            "error": cause.to_string(),
            "error_code": cause.category().code(),
            "action": action,
        }),
    );
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::component::Health;
    use crate::error::ErrorCategory;
    use crate::manifest::Version;
    use crate::security::Authorized;

    type Journal = Arc<Mutex<Vec<String>>>;

    /// Команда управления с разрешением (проверка полномочий — в тестах `security`).
    fn authorized(command: ControlCommand, component: ComponentId) -> Authorized<ComponentControl> {
        Authorized::for_tests(ComponentControl { command, component })
    }

    /// Сценарий ответа на проверку состояния.
    #[derive(Debug, Clone)]
    enum Probe {
        Degraded,
        Fail(ErrorCategory),
        Hang,
    }

    /// Очередь ответов на проверки; пустая очередь — `Healthy`.
    type Probes = Arc<Mutex<std::collections::VecDeque<Probe>>>;

    fn push(probes: &Probes, items: &[Probe]) {
        probes.lock().unwrap().extend(items.iter().cloned());
    }

    struct TestComponent {
        manifest: ComponentManifest,
        journal: Journal,
        fail_on: Option<&'static str>,
        stop_delay: Option<Duration>,
        probes: Probes,
    }

    impl TestComponent {
        fn boxed(id: &str, journal: &Journal) -> Box<Self> {
            let manifest = ComponentManifest::new(
                ComponentId::new(id).unwrap(),
                Version::new(0, 1, 0),
                "тестовый компонент",
            )
            .unwrap();
            Box::new(Self {
                manifest,
                journal: Arc::clone(journal),
                fail_on: None,
                stop_delay: None,
                probes: Probes::default(),
            })
        }

        fn probing(mut self: Box<Self>, probes: &Probes) -> Box<Self> {
            self.probes = Arc::clone(probes);
            self
        }

        fn failing_on(mut self: Box<Self>, op: &'static str) -> Box<Self> {
            self.fail_on = Some(op);
            self
        }

        fn depending_on(mut self: Box<Self>, deps: &[&str]) -> Box<Self> {
            self.manifest = self
                .manifest
                .clone()
                .with_dependencies(deps.iter().map(|d| ComponentId::new(*d).unwrap()));
            self
        }

        fn slow_stop(mut self: Box<Self>, delay: Duration) -> Box<Self> {
            self.stop_delay = Some(delay);
            self
        }

        fn record(&self, op: &'static str) -> Result<(), ComponentError> {
            self.journal
                .lock()
                .unwrap()
                .push(format!("{op} {}", self.manifest.id()));
            if self.fail_on == Some(op) {
                return Err(ComponentError::new(
                    ErrorCategory::Internal,
                    "тестовый сбой",
                ));
            }
            Ok(())
        }
    }

    impl Component for TestComponent {
        fn manifest(&self) -> &ComponentManifest {
            &self.manifest
        }

        fn initialize(
            &mut self,
            _context: ComponentContext,
        ) -> BoxFuture<'_, Result<(), ComponentError>> {
            Box::pin(async move { self.record("initialize") })
        }

        fn start(&mut self) -> BoxFuture<'_, Result<(), ComponentError>> {
            Box::pin(async move { self.record("start") })
        }

        fn stop(&mut self) -> BoxFuture<'_, Result<(), ComponentError>> {
            Box::pin(async move {
                if let Some(delay) = self.stop_delay {
                    tokio::time::sleep(delay).await;
                }
                self.record("stop")
            })
        }

        fn check_health(&mut self) -> BoxFuture<'_, Result<Health, ComponentError>> {
            Box::pin(async move {
                let probe = self.probes.lock().unwrap().pop_front();
                match probe {
                    None => Ok(Health::Healthy),
                    Some(Probe::Degraded) => Ok(Health::Degraded("тестовая деградация".into())),
                    Some(Probe::Fail(category)) => {
                        Err(ComponentError::new(category, "тестовая неисправность"))
                    }
                    Some(Probe::Hang) => {
                        std::future::pending::<()>().await;
                        Ok(Health::Healthy)
                    }
                }
            })
        }
    }

    fn id(s: &str) -> ComponentId {
        ComponentId::new(s).unwrap()
    }

    fn entries(journal: &Journal) -> Vec<String> {
        journal.lock().unwrap().clone()
    }

    const TIMEOUT: Duration = Duration::from_secs(5);
    /// Интервал проверок в тестах; время в тестах наблюдения управляемое.
    const HEALTH: Duration = Duration::from_secs(10);

    fn settings(operation_timeout: Duration) -> LauncherSettings {
        LauncherSettings {
            operation_timeout,
            event_bus_capacity: 256,
            health_check_interval: HEALTH,
            restart_policy: RestartPolicy {
                max_restarts: 2,
                window: Duration::from_secs(600),
            },
        }
    }

    #[tokio::test]
    async fn starts_in_order_and_stops_in_reverse() {
        let journal = Journal::default();
        let mut launcher = Launcher::new(settings(TIMEOUT));
        launcher.add(TestComponent::boxed("a", &journal)).unwrap();
        launcher.add(TestComponent::boxed("b", &journal)).unwrap();

        launcher.run(async {}).await.unwrap();

        assert_eq!(
            entries(&journal),
            [
                "initialize a",
                "initialize b",
                "start a",
                "start b",
                "stop b",
                "stop a"
            ]
        );
        assert_eq!(launcher.state(), SystemState::Stopped);
        assert_eq!(
            launcher.component_state(&id("a")),
            Some(ComponentState::Stopped)
        );
        assert_eq!(
            launcher.component_state(&id("b")),
            Some(ComponentState::Stopped)
        );
    }

    #[tokio::test]
    async fn runs_until_shutdown_is_requested() {
        let journal = Journal::default();
        let mut launcher = Launcher::new(settings(TIMEOUT));
        launcher.add(TestComponent::boxed("a", &journal)).unwrap();

        let waited = tokio::time::timeout(
            Duration::from_millis(50),
            launcher.run(std::future::pending::<()>()),
        )
        .await;

        assert!(
            waited.is_err(),
            "run не должен завершаться без запроса остановки"
        );
        assert_eq!(entries(&journal), ["initialize a", "start a"]);
    }

    #[tokio::test]
    async fn start_failure_stops_started_components() {
        let journal = Journal::default();
        let mut launcher = Launcher::new(settings(TIMEOUT));
        launcher.add(TestComponent::boxed("a", &journal)).unwrap();
        launcher
            .add(TestComponent::boxed("b", &journal).failing_on("start"))
            .unwrap();
        launcher.add(TestComponent::boxed("c", &journal)).unwrap();

        let err = launcher.run(async {}).await.unwrap_err();

        assert!(matches!(
            err,
            CoreError::Component { ref component, operation: "start", .. } if component.as_str() == "b"
        ));
        assert_eq!(
            entries(&journal),
            [
                "initialize a",
                "initialize b",
                "initialize c",
                "start a",
                "start b",
                // c только подготовлен — его ресурсы тоже освобождаются; b упал и stop не получает.
                "stop c",
                "stop a",
            ]
        );
        assert_eq!(launcher.state(), SystemState::Failed);
        assert_eq!(
            launcher.component_state(&id("b")),
            Some(ComponentState::Failed)
        );
        assert_eq!(
            launcher.component_state(&id("a")),
            Some(ComponentState::Stopped)
        );
    }

    #[tokio::test]
    async fn initialize_failure_releases_prepared_components() {
        let journal = Journal::default();
        let mut launcher = Launcher::new(settings(TIMEOUT));
        launcher.add(TestComponent::boxed("a", &journal)).unwrap();
        launcher
            .add(TestComponent::boxed("b", &journal).failing_on("initialize"))
            .unwrap();

        assert!(launcher.run(async {}).await.is_err());
        assert_eq!(
            entries(&journal),
            ["initialize a", "initialize b", "stop a"]
        );
        assert_eq!(launcher.state(), SystemState::Failed);
    }

    #[tokio::test]
    async fn stop_timeout_does_not_block_other_components() {
        let journal = Journal::default();
        let mut launcher = Launcher::new(settings(Duration::from_millis(50)));
        launcher.add(TestComponent::boxed("a", &journal)).unwrap();
        launcher
            .add(TestComponent::boxed("slow", &journal).slow_stop(Duration::from_secs(30)))
            .unwrap();

        let err = launcher.run(async {}).await.unwrap_err();

        assert!(matches!(err, CoreError::ShutdownIncomplete(ref ids) if ids == &[id("slow")]));
        assert_eq!(err.category(), ErrorCategory::Critical);
        assert_eq!(launcher.state(), SystemState::Failed);
        assert_eq!(
            launcher.component_state(&id("slow")),
            Some(ComponentState::Failed)
        );
        assert_eq!(
            launcher.component_state(&id("a")),
            Some(ComponentState::Stopped)
        );
    }

    #[tokio::test]
    async fn stop_error_is_reported() {
        let journal = Journal::default();
        let mut launcher = Launcher::new(settings(TIMEOUT));
        launcher
            .add(TestComponent::boxed("a", &journal).failing_on("stop"))
            .unwrap();

        let err = launcher.run(async {}).await.unwrap_err();
        assert!(matches!(err, CoreError::ShutdownIncomplete(_)));
        assert_eq!(launcher.state(), SystemState::Failed);
    }

    #[tokio::test]
    async fn empty_system_runs_and_stops() {
        let mut launcher = Launcher::new(settings(TIMEOUT));
        launcher.run(async {}).await.unwrap();
        assert_eq!(launcher.state(), SystemState::Stopped);
    }

    #[tokio::test]
    async fn duplicate_ids_are_rejected() {
        let journal = Journal::default();
        let mut launcher = Launcher::new(settings(TIMEOUT));
        launcher.add(TestComponent::boxed("a", &journal)).unwrap();
        assert!(matches!(
            launcher.add(TestComponent::boxed("a", &journal)),
            Err(CoreError::DuplicateComponent(_))
        ));
    }

    #[tokio::test]
    async fn cannot_run_twice_or_add_after_run() {
        let journal = Journal::default();
        let mut launcher = Launcher::new(settings(TIMEOUT));
        launcher.run(async {}).await.unwrap();

        assert!(matches!(
            launcher.run(async {}).await,
            Err(CoreError::InvalidSystemTransition {
                from: SystemState::Stopped,
                ..
            })
        ));
        assert!(
            launcher
                .add(TestComponent::boxed("late", &journal))
                .is_err()
        );
        assert!(entries(&journal).is_empty());
    }

    #[tokio::test]
    async fn dependencies_start_first_and_stop_last() {
        let journal = Journal::default();
        let mut launcher = Launcher::new(settings(TIMEOUT));
        launcher
            .add(TestComponent::boxed("api", &journal).depending_on(&["memory"]))
            .unwrap();
        launcher
            .add(TestComponent::boxed("memory", &journal).depending_on(&["storage"]))
            .unwrap();
        launcher
            .add(TestComponent::boxed("storage", &journal))
            .unwrap();

        launcher.run(async {}).await.unwrap();

        assert_eq!(
            entries(&journal),
            [
                "initialize storage",
                "initialize memory",
                "initialize api",
                "start storage",
                "start memory",
                "start api",
                "stop api",
                "stop memory",
                "stop storage"
            ]
        );
        assert_eq!(launcher.state(), SystemState::Stopped);
    }

    #[tokio::test]
    async fn missing_dependency_prevents_any_start() {
        let journal = Journal::default();
        let mut launcher = Launcher::new(settings(TIMEOUT));
        launcher
            .add(TestComponent::boxed("storage", &journal))
            .unwrap();
        launcher
            .add(TestComponent::boxed("memory", &journal).depending_on(&["vault"]))
            .unwrap();

        let err = launcher.run(async {}).await.unwrap_err();

        assert!(matches!(err, CoreError::Dependency(_)), "{err}");
        assert_eq!(err.exit_code(), 78);
        assert_eq!(launcher.state(), SystemState::Failed);
        assert!(
            entries(&journal).is_empty(),
            "ни один компонент не должен вызываться"
        );
        assert_eq!(
            launcher.component_state(&id("storage")),
            Some(ComponentState::Registered)
        );
    }

    #[tokio::test]
    async fn dependency_cycle_prevents_any_start() {
        let journal = Journal::default();
        let mut launcher = Launcher::new(settings(TIMEOUT));
        launcher
            .add(TestComponent::boxed("a", &journal).depending_on(&["b"]))
            .unwrap();
        launcher
            .add(TestComponent::boxed("b", &journal).depending_on(&["a"]))
            .unwrap();

        let err = launcher.run(async {}).await.unwrap_err();

        assert!(matches!(err, CoreError::Dependency(_)), "{err}");
        assert_eq!(launcher.state(), SystemState::Failed);
        assert!(entries(&journal).is_empty());
    }

    #[tokio::test]
    async fn dependent_is_not_started_when_dependency_fails() {
        let journal = Journal::default();
        let mut launcher = Launcher::new(settings(TIMEOUT));
        launcher
            .add(TestComponent::boxed("api", &journal).depending_on(&["storage"]))
            .unwrap();
        launcher
            .add(TestComponent::boxed("storage", &journal).failing_on("start"))
            .unwrap();

        launcher.run(async {}).await.unwrap_err();

        let log = entries(&journal);
        assert!(!log.contains(&"start api".to_string()), "{log:?}");
        assert_eq!(launcher.state(), SystemState::Failed);
    }

    #[tokio::test]
    async fn registry_keeps_manifest_copy() {
        let journal = Journal::default();
        let mut launcher = Launcher::new(settings(TIMEOUT));
        launcher
            .add(TestComponent::boxed("memory", &journal).depending_on(&["storage"]))
            .unwrap();

        let manifest = launcher.manifest(&id("memory")).unwrap();
        assert_eq!(manifest.version(), Version::new(0, 1, 0));
        assert_eq!(manifest.dependencies(), [id("storage")]);
        assert!(launcher.manifest(&id("unknown")).is_none());
    }

    /// Собирает уже опубликованные события в виде `тип:компонент`.
    fn drain(sub: &mut Subscription) -> Vec<(String, Arc<crate::event::Event>)> {
        let mut out = Vec::new();
        while let Some(Ok(e)) = sub.try_recv() {
            let who = e.payload()["component"].as_str().unwrap_or("-").to_owned();
            out.push((format!("{}:{who}", e.event_type()), e));
        }
        out
    }

    #[tokio::test]
    async fn lifecycle_is_published_as_events() {
        let journal = Journal::default();
        let mut launcher = Launcher::new(settings(TIMEOUT));
        let mut sub = launcher.subscribe(id("observer"), EventFilter::all());
        launcher
            .add(TestComponent::boxed("api", &journal).depending_on(&["storage"]))
            .unwrap();
        launcher
            .add(TestComponent::boxed("storage", &journal))
            .unwrap();

        launcher.run(async {}).await.unwrap();

        let events = drain(&mut sub);
        let kinds: Vec<&str> = events.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(
            kinds,
            [
                "module.registered:api",
                "module.registered:storage",
                "module.started:storage",
                "module.started:api",
                "system.started:-",
                "system.shutdown_requested:-",
                "module.stopped:api",
                "module.stopped:storage",
                "system.stopped:-",
            ]
        );
        assert!(
            events
                .iter()
                .all(|(_, e)| e.source().as_str() == CORE_SOURCE_ID)
        );

        // Запуск и остановка — две операции, у каждой свой идентификатор корреляции.
        let corr = |k: &str| {
            events
                .iter()
                .find(|(x, _)| x == k)
                .unwrap()
                .1
                .correlation_id()
        };
        assert_eq!(corr("module.started:storage"), corr("system.started:-"));
        assert_eq!(
            corr("system.shutdown_requested:-"),
            corr("system.stopped:-")
        );
        assert_ne!(corr("system.started:-"), corr("system.stopped:-"));
    }

    #[tokio::test]
    async fn start_failure_is_published() {
        let journal = Journal::default();
        let mut launcher = Launcher::new(settings(TIMEOUT));
        let mut sub = launcher.subscribe(
            id("observer"),
            EventFilter::of(["module.failed", "system.failed"]).unwrap(),
        );
        launcher
            .add(TestComponent::boxed("storage", &journal).failing_on("start"))
            .unwrap();

        launcher.run(async {}).await.unwrap_err();

        let events = drain(&mut sub);
        let kinds: Vec<&str> = events.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(kinds, ["module.failed:storage", "system.failed:-"]);
        assert_eq!(events[0].1.severity(), Severity::Error);
        assert_eq!(events[0].1.payload()["error_code"], "internal");
        assert_eq!(events[1].1.severity(), Severity::Critical);
    }

    #[test]
    fn core_id_is_reserved() {
        let journal = Journal::default();
        let mut launcher = Launcher::new(settings(TIMEOUT));
        assert!(matches!(
            launcher.add(TestComponent::boxed(CORE_SOURCE_ID, &journal)),
            Err(CoreError::ReservedComponentId(_))
        ));
    }

    /// Компонент, который публикует событие при запуске.
    struct Announcer {
        manifest: ComponentManifest,
        context: Option<ComponentContext>,
    }

    impl Component for Announcer {
        fn manifest(&self) -> &ComponentManifest {
            &self.manifest
        }
        fn initialize(
            &mut self,
            context: ComponentContext,
        ) -> BoxFuture<'_, Result<(), ComponentError>> {
            self.context = Some(context);
            Box::pin(async { Ok(()) })
        }
        fn start(&mut self) -> BoxFuture<'_, Result<(), ComponentError>> {
            Box::pin(async move {
                let context = self.context.as_ref().unwrap();
                let event = NewEvent::new(
                    EventType::new("memory.ready").unwrap(),
                    CorrelationId::new(),
                );
                context.publisher().publish(event).unwrap();
                Ok(())
            })
        }
        fn stop(&mut self) -> BoxFuture<'_, Result<(), ComponentError>> {
            Box::pin(async { Ok(()) })
        }
        fn check_health(&mut self) -> BoxFuture<'_, Result<Health, ComponentError>> {
            Box::pin(async { Ok(Health::Healthy) })
        }
    }

    #[tokio::test]
    async fn component_publishes_under_its_own_id() {
        let mut launcher = Launcher::new(settings(TIMEOUT));
        let mut sub = launcher.subscribe(id("observer"), EventFilter::of(["memory.*"]).unwrap());
        let manifest =
            ComponentManifest::new(id("memory"), Version::new(0, 1, 0), "память").unwrap();
        launcher
            .add(Box::new(Announcer {
                manifest,
                context: None,
            }))
            .unwrap();

        launcher.run(async {}).await.unwrap();

        let event = sub.try_recv().unwrap().unwrap();
        assert_eq!(event.event_type().as_str(), "memory.ready");
        assert_eq!(event.source(), &id("memory"));
    }

    #[tokio::test]
    async fn state_is_observable_while_running() {
        let journal = Journal::default();
        let mut launcher = Launcher::new(settings(TIMEOUT));
        launcher
            .add(TestComponent::boxed("api", &journal).depending_on(&["storage"]))
            .unwrap();
        launcher
            .add(TestComponent::boxed("storage", &journal))
            .unwrap();
        let view = launcher.state_view();

        let initial = view.snapshot();
        assert_eq!(initial.system, SystemState::Uninitialized);
        let ids: Vec<&str> = initial.components.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["api", "storage"], "порядок регистрации");

        let observer = view.clone();
        launcher
            .run(async move {
                // Во время работы снимок доступен, хотя `Launcher` занят.
                let snap = observer.snapshot();
                assert_eq!(snap.system, SystemState::Running);
                assert_eq!(snap.in_state(ComponentState::Active).count(), 2);
            })
            .await
            .unwrap();

        let last = view.snapshot();
        assert_eq!(last.system, SystemState::Stopped);
        assert!(
            last.components
                .iter()
                .all(|c| c.state == ComponentState::Stopped)
        );
        assert_eq!(
            last.component(&id("api")).unwrap().version,
            Version::new(0, 1, 0)
        );
    }

    #[tokio::test]
    async fn failed_component_is_visible_in_snapshot() {
        let journal = Journal::default();
        let mut launcher = Launcher::new(settings(TIMEOUT));
        launcher
            .add(TestComponent::boxed("storage", &journal).failing_on("start"))
            .unwrap();
        let view = launcher.state_view();

        launcher.run(async {}).await.unwrap_err();

        let snap = view.snapshot();
        assert_eq!(snap.system, SystemState::Failed);
        assert_eq!(
            snap.component(&id("storage")).unwrap().state,
            ComponentState::Failed
        );
        // Снимок согласован с тем, что знает сам Launcher.
        assert_eq!(
            launcher.component_state(&id("storage")),
            Some(ComponentState::Failed)
        );
    }

    // --- Наблюдение во время работы (Health Monitor, Error Handler, Module Manager) ---

    /// Ждёт `n` интервалов проверки (время в этих тестах управляемое).
    async fn ticks(n: u32) {
        tokio::time::sleep(HEALTH * n + Duration::from_millis(1)).await;
    }

    fn state_of(view: &StateView, name: &str) -> ComponentState {
        view.snapshot().component(&id(name)).unwrap().state
    }

    #[tokio::test(start_paused = true)]
    async fn degraded_component_degrades_system_and_recovers() {
        let journal = Journal::default();
        let probes = Probes::default();
        push(&probes, &[Probe::Degraded]);
        let mut launcher = Launcher::new(settings(TIMEOUT));
        launcher
            .add(TestComponent::boxed("memory", &journal).probing(&probes))
            .unwrap();
        let view = launcher.state_view();
        let mut sub = launcher.subscribe(
            id("observer"),
            EventFilter::of(["module.degraded", "module.recovered", "system.*"]).unwrap(),
        );

        launcher
            .run(async {
                ticks(1).await;
                assert_eq!(state_of(&view, "memory"), ComponentState::Degraded);
                assert_eq!(view.snapshot().system, SystemState::Degraded);
                ticks(1).await;
                assert_eq!(state_of(&view, "memory"), ComponentState::Active);
                assert_eq!(view.snapshot().system, SystemState::Running);
            })
            .await
            .unwrap();

        let kinds: Vec<String> = drain(&mut sub).into_iter().map(|(k, _)| k).collect();
        assert_eq!(
            kinds,
            [
                "system.started:-",
                "module.degraded:memory",
                "system.degraded:-",
                "module.recovered:memory",
                "system.recovered:-",
                "system.shutdown_requested:-",
                "system.stopped:-",
            ]
        );
        assert_eq!(
            entries(&journal),
            ["initialize memory", "start memory", "stop memory"],
            "деградация не вызывает перезапуск"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn failing_component_is_restarted_with_its_dependents() {
        let journal = Journal::default();
        let probes = Probes::default();
        push(&probes, &[Probe::Fail(ErrorCategory::Network)]);
        let mut launcher = Launcher::new(settings(TIMEOUT));
        launcher.add(TestComponent::boxed("ui", &journal)).unwrap();
        launcher
            .add(TestComponent::boxed("api", &journal).depending_on(&["storage"]))
            .unwrap();
        launcher
            .add(TestComponent::boxed("storage", &journal).probing(&probes))
            .unwrap();
        let view = launcher.state_view();

        launcher
            .run(async {
                ticks(1).await;
                let snap = view.snapshot();
                assert!(
                    snap.components
                        .iter()
                        .all(|c| c.state == ComponentState::Active)
                );
                assert_eq!(snap.system, SystemState::Running);
            })
            .await
            .unwrap();

        let log = entries(&journal);
        let restart: Vec<&str> = log[6..12].iter().map(String::as_str).collect();
        assert_eq!(
            restart,
            [
                "stop api",
                "stop storage",
                "initialize storage",
                "start storage",
                "initialize api",
                "start api",
            ],
            "независимый `ui` не затронут: {log:?}"
        );
        assert_eq!(launcher.error_count(&id("storage")), 1);
        assert_eq!(launcher.state(), SystemState::Stopped);
    }

    #[tokio::test(start_paused = true)]
    async fn restarts_are_limited_then_component_is_isolated() {
        let journal = Journal::default();
        let probes = Probes::default();
        // Лимит в тестах — 2 перезапуска за окно; третья неисправность — изоляция.
        push(
            &probes,
            &[
                Probe::Fail(ErrorCategory::Resource),
                Probe::Fail(ErrorCategory::Resource),
                Probe::Fail(ErrorCategory::Resource),
            ],
        );
        let mut launcher = Launcher::new(settings(TIMEOUT));
        launcher
            .add(TestComponent::boxed("storage", &journal).probing(&probes))
            .unwrap();
        launcher
            .add(TestComponent::boxed("api", &journal).depending_on(&["storage"]))
            .unwrap();
        launcher.add(TestComponent::boxed("ui", &journal)).unwrap();
        let view = launcher.state_view();

        launcher
            .run(async {
                ticks(5).await;
                let snap = view.snapshot();
                assert_eq!(state_of(&view, "storage"), ComponentState::Failed);
                assert_eq!(state_of(&view, "api"), ComponentState::Stopped);
                assert_eq!(
                    state_of(&view, "ui"),
                    ComponentState::Active,
                    "работа продолжается (§6.4)"
                );
                assert_eq!(snap.system, SystemState::Degraded);
            })
            .await
            .unwrap();

        let starts = entries(&journal)
            .iter()
            .filter(|e| *e == "start storage")
            .count();
        assert_eq!(
            starts, 3,
            "первый запуск + 2 перезапуска, затем без попыток"
        );
        assert_eq!(launcher.error_count(&id("storage")), 3);
        assert_eq!(
            launcher.state(),
            SystemState::Stopped,
            "штатная остановка из Degraded"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn non_retriable_failure_is_isolated_immediately() {
        let journal = Journal::default();
        let probes = Probes::default();
        push(&probes, &[Probe::Fail(ErrorCategory::Permission)]);
        let mut launcher = Launcher::new(settings(TIMEOUT));
        launcher
            .add(TestComponent::boxed("storage", &journal).probing(&probes))
            .unwrap();
        let view = launcher.state_view();
        let mut sub =
            launcher.subscribe(id("observer"), EventFilter::of(["module.failed"]).unwrap());

        launcher
            .run(async {
                ticks(1).await;
                assert_eq!(state_of(&view, "storage"), ComponentState::Failed);
            })
            .await
            .unwrap();

        assert_eq!(
            entries(&journal)
                .iter()
                .filter(|e| *e == "start storage")
                .count(),
            1
        );
        let (_, event) = &drain(&mut sub)[0];
        assert_eq!(event.payload()["action"], "isolate");
        assert_eq!(event.payload()["error_code"], "permission");
    }

    #[tokio::test(start_paused = true)]
    async fn hanging_health_check_counts_as_failure() {
        let journal = Journal::default();
        let probes = Probes::default();
        push(&probes, &[Probe::Hang]);
        let mut launcher = Launcher::new(settings(Duration::from_secs(1)));
        launcher
            .add(TestComponent::boxed("storage", &journal).probing(&probes))
            .unwrap();
        let view = launcher.state_view();

        launcher
            .run(async {
                ticks(2).await;
                assert_eq!(state_of(&view, "storage"), ComponentState::Active);
            })
            .await
            .unwrap();

        assert_eq!(launcher.error_count(&id("storage")), 1);
        assert_eq!(
            entries(&journal)
                .iter()
                .filter(|e| *e == "start storage")
                .count(),
            2,
            "тайм-аут проверки — повод для перезапуска"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn control_stop_restart_and_disable() {
        let journal = Journal::default();
        let mut launcher = Launcher::new(settings(TIMEOUT));
        launcher
            .add(TestComponent::boxed("storage", &journal))
            .unwrap();
        launcher
            .add(TestComponent::boxed("api", &journal).depending_on(&["storage"]))
            .unwrap();
        let view = launcher.state_view();
        let control = launcher.control();

        launcher
            .run(async {
                // Остановка зависимости останавливает зависящий компонент.
                control
                    .send(authorized(ControlCommand::Stop, id("storage")))
                    .await
                    .unwrap();
                assert_eq!(state_of(&view, "storage"), ComponentState::Stopped);
                assert_eq!(state_of(&view, "api"), ComponentState::Stopped);
                assert_eq!(view.snapshot().system, SystemState::Degraded);

                // Остановленные командой не перезапускаются проверками.
                ticks(3).await;
                assert_eq!(state_of(&view, "storage"), ComponentState::Stopped);

                // Нельзя запустить компонент, пока не работает его зависимость.
                let err = control
                    .send(authorized(ControlCommand::Restart, id("api")))
                    .await
                    .unwrap_err();
                assert!(err.to_string().contains("storage"), "{err}");
                assert_eq!(state_of(&view, "api"), ComponentState::Stopped);

                control
                    .send(authorized(ControlCommand::Restart, id("storage")))
                    .await
                    .unwrap();
                control
                    .send(authorized(ControlCommand::Restart, id("api")))
                    .await
                    .unwrap();
                assert_eq!(view.snapshot().system, SystemState::Running);

                // Отключённый владельцем компонент не делает систему Degraded,
                // но зависящий от него остановлен — это уже деградация.
                control
                    .send(authorized(ControlCommand::Disable, id("storage")))
                    .await
                    .unwrap();
                assert_eq!(state_of(&view, "storage"), ComponentState::Disabled);
                assert_eq!(state_of(&view, "api"), ComponentState::Stopped);
                assert_eq!(view.snapshot().system, SystemState::Degraded);

                // Отключённый можно вернуть явной командой.
                control
                    .send(authorized(ControlCommand::Restart, id("storage")))
                    .await
                    .unwrap();
                assert_eq!(state_of(&view, "storage"), ComponentState::Active);

                assert!(matches!(
                    control
                        .send(authorized(ControlCommand::Stop, id("ghost")))
                        .await,
                    Err(ControlError::UnknownComponent(_))
                ));
            })
            .await
            .unwrap();

        assert_eq!(launcher.state(), SystemState::Stopped);
    }

    #[tokio::test]
    async fn control_after_stop_reports_not_running() {
        let mut launcher = Launcher::new(settings(TIMEOUT));
        let control = launcher.control();
        launcher.run(async {}).await.unwrap();
        drop(launcher);
        assert!(matches!(
            control
                .send(authorized(ControlCommand::Stop, id("x")))
                .await,
            Err(ControlError::NotRunning)
        ));
    }

    /// Вызовы каждого компонента образуют последовательность
    /// `(initialize start stop)*`: без пропусков, повторов и вызовов вне порядка.
    fn assert_balanced(journal: &Journal, name: &str) {
        let calls: Vec<String> = entries(journal)
            .into_iter()
            .filter_map(|e| e.strip_suffix(&format!(" {name}")).map(str::to_owned))
            .collect();
        assert_eq!(calls.len() % 3, 0, "{name}: {calls:?}");
        for chunk in calls.chunks(3) {
            assert_eq!(chunk, ["initialize", "start", "stop"], "{name}: {calls:?}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn repeated_restarts_keep_state_consistent() {
        let journal = Journal::default();
        let probes = Probes::default();
        push(&probes, &[Probe::Fail(ErrorCategory::Network)]);
        let mut launcher = Launcher::new(settings(TIMEOUT));
        launcher
            .add(TestComponent::boxed("storage", &journal).probing(&probes))
            .unwrap();
        launcher
            .add(TestComponent::boxed("api", &journal).depending_on(&["storage"]))
            .unwrap();
        let view = launcher.state_view();
        let control = launcher.control();

        launcher
            .run(async {
                for round in 0..20 {
                    let target = if round % 2 == 0 { "storage" } else { "api" };
                    control
                        .send(authorized(ControlCommand::Restart, id(target)))
                        .await
                        .unwrap();
                    let snap = view.snapshot();
                    assert!(
                        snap.components
                            .iter()
                            .all(|c| c.state == ComponentState::Active),
                        "раунд {round}: {snap:?}"
                    );
                    assert_eq!(snap.system, SystemState::Running);
                }
                // Автоматический перезапуск по неисправности в том же цикле.
                ticks(1).await;
                control
                    .send(authorized(ControlCommand::Stop, id("storage")))
                    .await
                    .unwrap();
                control
                    .send(authorized(ControlCommand::Restart, id("storage")))
                    .await
                    .unwrap();
            })
            .await
            .unwrap();

        assert_balanced(&journal, "storage");
        assert_balanced(&journal, "api");
        let snap = view.snapshot();
        assert_eq!(snap.system, SystemState::Stopped);
        for c in &snap.components {
            assert_eq!(
                Some(c.state),
                launcher.component_state(&c.id),
                "снимок согласован с ядром"
            );
            assert_eq!(c.state, ComponentState::Stopped);
        }
        // Повторный `run` того же экземпляра запрещён: новый запуск — новый процесс.
        assert!(launcher.run(async {}).await.is_err());
    }

    #[tokio::test]
    async fn new_launch_after_stop_starts_cleanly() {
        let journal = Journal::default();
        for _ in 0..3 {
            let mut launcher = Launcher::new(settings(TIMEOUT));
            launcher
                .add(TestComponent::boxed("storage", &journal))
                .unwrap();
            launcher.run(async {}).await.unwrap();
            assert_eq!(launcher.state(), SystemState::Stopped);
        }
        assert_balanced(&journal, "storage");
    }
}
