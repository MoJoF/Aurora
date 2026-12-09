//! Начальный механизм запуска и штатной остановки (PHASE-01).
//!
//! Запускает компоненты в порядке добавления и останавливает в обратном порядке,
//! ограничивая каждую операцию тайм-аутом (`CORE_ARCHITECTURE.md` §21.1,
//! `CODING_STANDARDS.md` §8.5). При сбое запуска уже подготовленные компоненты
//! останавливаются, система переходит в `Failed` и не возобновляет работу сама.
//!
//! Вне рамок PHASE-01: реестр модулей, граф зависимостей, Health Monitor,
//! Error Handler с политиками повторов (PHASE-02); аварийная остановка — отдельный
//! процесс `aurora-guardian` (ADR-0005, PHASE-03).

use std::future::Future;
use std::time::Duration;

use tracing::{debug, error, info, warn};

use crate::component::{BoxFuture, Component, ComponentId, ComponentState};
use crate::error::{ComponentError, CoreError};
use crate::lifecycle::SystemState;

/// Операция над компонентом.
#[derive(Debug, Clone, Copy)]
enum Operation {
    Initialize,
    Start,
    Stop,
}

impl Operation {
    const fn name(self) -> &'static str {
        match self {
            Self::Initialize => "initialize",
            Self::Start => "start",
            Self::Stop => "stop",
        }
    }
}

/// Компонент вместе с его состоянием, которым владеет ядро.
struct Managed {
    component: Box<dyn Component>,
    state: ComponentState,
}

impl Managed {
    fn id(&self) -> &ComponentId {
        self.component.id()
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
        let future: BoxFuture<'_, Result<(), ComponentError>> = match operation {
            Operation::Initialize => self.component.initialize(),
            Operation::Start => self.component.start(),
            Operation::Stop => self.component.stop(),
        };
        match tokio::time::timeout(timeout, future).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(source)) => Err(CoreError::Component {
                component,
                operation: operation.name(),
                source,
            }),
            // Future прерван: состояние компонента неизвестно, далее он считается Failed.
            Err(_elapsed) => Err(CoreError::Timeout {
                component,
                operation: operation.name(),
                timeout,
            }),
        }
    }
}

/// Запускает и останавливает набор компонентов.
pub struct Launcher {
    state: SystemState,
    components: Vec<Managed>,
    operation_timeout: Duration,
}

impl Launcher {
    /// `operation_timeout` ограничивает каждую операцию `initialize`/`start`/`stop`.
    pub fn new(operation_timeout: Duration) -> Self {
        Self {
            state: SystemState::Uninitialized,
            components: Vec::new(),
            operation_timeout,
        }
    }

    /// Добавляет компонент. Допустимо только до запуска; идентификаторы уникальны.
    pub fn add(&mut self, component: Box<dyn Component>) -> Result<(), CoreError> {
        if self.state != SystemState::Uninitialized {
            return Err(CoreError::InvalidSystemTransition {
                from: self.state,
                to: SystemState::Uninitialized,
            });
        }
        if self.components.iter().any(|m| m.id() == component.id()) {
            return Err(CoreError::DuplicateComponent(component.id().clone()));
        }
        self.components.push(Managed {
            component,
            state: ComponentState::Registered,
        });
        Ok(())
    }

    /// Текущее состояние системы.
    pub fn state(&self) -> SystemState {
        self.state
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

        if let Err(start_error) = self.start_all().await {
            error!(
                error = %start_error,
                error_code = start_error.category().code(),
                "запуск не удался, останавливаю подготовленные компоненты"
            );
            self.set_state(SystemState::ShuttingDown)?;
            if let Err(stop_error) = self.stop_all().await {
                error!(error = %stop_error, "остановка после неудачного запуска не завершена");
            }
            self.set_state(SystemState::Failed)?;
            return Err(start_error);
        }

        self.set_state(SystemState::Ready)?;
        self.set_state(SystemState::Running)?;
        info!(components = self.components.len(), "система работает");

        shutdown.await;
        info!("получен запрос штатной остановки");

        self.set_state(SystemState::ShuttingDown)?;
        match self.stop_all().await {
            Ok(()) => {
                self.set_state(SystemState::Stopped)?;
                info!("система остановлена");
                Ok(())
            }
            Err(e) => {
                self.set_state(SystemState::Failed)?;
                Err(e)
            }
        }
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
        Ok(())
    }

    async fn start_all(&mut self) -> Result<(), CoreError> {
        let timeout = self.operation_timeout;

        for managed in &mut self.components {
            managed.transition(ComponentState::Initializing)?;
            if let Err(e) = managed.invoke(Operation::Initialize, timeout).await {
                managed.mark_failed();
                return Err(e);
            }
        }

        self.set_state(SystemState::Starting)?;

        for managed in &mut self.components {
            managed.transition(ComponentState::Starting)?;
            if let Err(e) = managed.invoke(Operation::Start, timeout).await {
                managed.mark_failed();
                return Err(e);
            }
            managed.transition(ComponentState::Active)?;
            info!(component = %managed.id(), "компонент запущен");
        }
        Ok(())
    }

    /// Останавливает в обратном порядке все компоненты, которым это требуется.
    /// Сбой одного компонента не прерывает остановку остальных.
    async fn stop_all(&mut self) -> Result<(), CoreError> {
        let timeout = self.operation_timeout;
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
                }
                Err(e) => {
                    error!(
                        component = %managed.id(),
                        error = %e,
                        error_code = e.category().code(),
                        "компонент не остановился штатно"
                    );
                    managed.mark_failed();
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

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::error::ErrorCategory;

    type Journal = Arc<Mutex<Vec<String>>>;

    struct TestComponent {
        id: ComponentId,
        journal: Journal,
        fail_on: Option<&'static str>,
        stop_delay: Option<Duration>,
    }

    impl TestComponent {
        fn boxed(id: &str, journal: &Journal) -> Box<Self> {
            Box::new(Self {
                id: ComponentId::new(id).unwrap(),
                journal: Arc::clone(journal),
                fail_on: None,
                stop_delay: None,
            })
        }

        fn failing_on(mut self: Box<Self>, op: &'static str) -> Box<Self> {
            self.fail_on = Some(op);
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
                .push(format!("{op} {}", self.id));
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
        fn id(&self) -> &ComponentId {
            &self.id
        }

        fn initialize(&mut self) -> BoxFuture<'_, Result<(), ComponentError>> {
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
    }

    fn id(s: &str) -> ComponentId {
        ComponentId::new(s).unwrap()
    }

    fn entries(journal: &Journal) -> Vec<String> {
        journal.lock().unwrap().clone()
    }

    const TIMEOUT: Duration = Duration::from_secs(5);

    #[tokio::test]
    async fn starts_in_order_and_stops_in_reverse() {
        let journal = Journal::default();
        let mut launcher = Launcher::new(TIMEOUT);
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
        let mut launcher = Launcher::new(TIMEOUT);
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
        let mut launcher = Launcher::new(TIMEOUT);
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
        let mut launcher = Launcher::new(TIMEOUT);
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
        let mut launcher = Launcher::new(Duration::from_millis(50));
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
        let mut launcher = Launcher::new(TIMEOUT);
        launcher
            .add(TestComponent::boxed("a", &journal).failing_on("stop"))
            .unwrap();

        let err = launcher.run(async {}).await.unwrap_err();
        assert!(matches!(err, CoreError::ShutdownIncomplete(_)));
        assert_eq!(launcher.state(), SystemState::Failed);
    }

    #[tokio::test]
    async fn empty_system_runs_and_stops() {
        let mut launcher = Launcher::new(TIMEOUT);
        launcher.run(async {}).await.unwrap();
        assert_eq!(launcher.state(), SystemState::Stopped);
    }

    #[tokio::test]
    async fn duplicate_ids_are_rejected() {
        let journal = Journal::default();
        let mut launcher = Launcher::new(TIMEOUT);
        launcher.add(TestComponent::boxed("a", &journal)).unwrap();
        assert!(matches!(
            launcher.add(TestComponent::boxed("a", &journal)),
            Err(CoreError::DuplicateComponent(_))
        ));
    }

    #[tokio::test]
    async fn cannot_run_twice_or_add_after_run() {
        let journal = Journal::default();
        let mut launcher = Launcher::new(TIMEOUT);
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
}
