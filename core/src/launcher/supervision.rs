//! Наблюдение за работающей системой: Health Monitor, реакция на ошибки и
//! Module Manager (`CORE_ARCHITECTURE.md` §7.2, §14, §15).
//!
//! Правило зависимостей сохраняется и во время работы: при остановке,
//! перезапуске или изоляции компонента вместе с ним останавливаются все
//! зависящие от него компоненты. Компонент не запускается, пока не работают
//! все его зависимости.
//!
//! Команды управления ([`ControlHandle`]) — административная возможность.
//! Ядро не выдаёт её компонентам, а исполняет только команды с разрешением
//! [`Authorized`] от Permission Manager (`AUTHORIZATION_PROCESS.md` §3.1).

use std::time::Instant;

use serde_json::json;
use tokio::sync::{mpsc, oneshot};
use tracing::{error, info, warn};

use super::{Launcher, Managed, Operation, emit, emit_module_failed};
use crate::component::{ComponentContext, ComponentId, ComponentState, Health};
use crate::error::CoreError;
use crate::error_handler::Recovery;
use crate::event::{CorrelationId, Severity, types};
use crate::lifecycle::SystemState;
use crate::security::{Authorized, Protected, ProtectedAction, Resource};

/// Ёмкость очереди команд управления.
pub(super) const CONTROL_QUEUE: usize = 16;

/// Команда управления отдельным компонентом.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlCommand {
    /// Остановить компонент и зависящие от него. Автоматически не перезапускаются.
    Stop,
    /// Перезапустить компонент (в том числе из `Stopped`, `Failed`, `Disabled`)
    /// и работавшие зависящие от него.
    Restart,
    /// Остановить и отключить компонент; зависящие от него останавливаются.
    Disable,
}

impl ControlCommand {
    const fn name(self) -> &'static str {
        match self {
            Self::Stop => "stop",
            Self::Restart => "restart",
            Self::Disable => "disable",
        }
    }
}

/// Команда управления конкретным компонентом — защищённая операция.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComponentControl {
    pub command: ControlCommand,
    pub component: ComponentId,
}

impl Protected for ComponentControl {
    fn action(&self) -> ProtectedAction {
        match self.command {
            ControlCommand::Stop => ProtectedAction::ComponentStop,
            ControlCommand::Restart => ProtectedAction::ComponentRestart,
            ControlCommand::Disable => ProtectedAction::ComponentDisable,
        }
    }
    fn resource(&self) -> Resource {
        Resource::Component(self.component.clone())
    }
}

/// Ошибка выполнения команды управления.
#[derive(Debug, thiserror::Error)]
pub enum ControlError {
    #[error("система не принимает команды управления (не запущена или остановлена)")]
    NotRunning,
    #[error("компонент `{0}` не зарегистрирован")]
    UnknownComponent(ComponentId),
    #[error("команда `{command}` не выполнена: {source}")]
    Failed {
        command: &'static str,
        #[source]
        source: Box<CoreError>,
    },
}

pub(super) struct ControlRequest {
    command: ControlCommand,
    component: ComponentId,
    reply: oneshot::Sender<Result<(), ControlError>>,
}

/// Административное управление компонентами работающей системы.
#[derive(Debug, Clone)]
pub struct ControlHandle {
    sender: mpsc::Sender<ControlRequest>,
}

impl ControlHandle {
    pub(super) fn new(sender: mpsc::Sender<ControlRequest>) -> Self {
        Self { sender }
    }

    /// Выполняет разрешённую команду и ждёт результата. Команды, отправленные до запуска
    /// системы, выполняются после её перехода в рабочее состояние.
    pub async fn send(&self, authorized: Authorized<ComponentControl>) -> Result<(), ControlError> {
        let ComponentControl { command, component } = authorized.into_operation();
        let (reply, response) = oneshot::channel();
        self.sender
            .send(ControlRequest {
                command,
                component,
                reply,
            })
            .await
            .map_err(|_| ControlError::NotRunning)?;
        response.await.map_err(|_| ControlError::NotRunning)?
    }
}

impl std::fmt::Debug for ControlRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ControlRequest")
            .field("command", &self.command)
            .field("component", &self.component)
            .finish_non_exhaustive()
    }
}

impl Managed {
    async fn health(&mut self, timeout: std::time::Duration) -> Result<Health, CoreError> {
        let component = self.id().clone();
        match tokio::time::timeout(timeout, self.component.check_health()).await {
            Ok(Ok(health)) => Ok(health),
            Ok(Err(source)) => Err(CoreError::Component {
                component,
                operation: "check_health",
                source,
            }),
            Err(_elapsed) => Err(CoreError::Timeout {
                component,
                operation: "check_health",
                timeout,
            }),
        }
    }

    fn is_running(&self) -> bool {
        matches!(
            self.state,
            ComponentState::Active | ComponentState::Degraded
        )
    }

    /// Переход с записью ошибки в журнал вместо её возврата: используется там,
    /// где недопустимый переход означает гонку, а не повод прерывать наблюдение.
    fn try_transition(&mut self, to: ComponentState) -> bool {
        match self.transition(to) {
            Ok(()) => true,
            Err(e) => {
                warn!(error = %e, "переход состояния компонента пропущен");
                false
            }
        }
    }
}

impl Launcher {
    /// Обрабатывает одну команду управления.
    pub(super) async fn handle_control(
        &mut self,
        request: ControlRequest,
        correlation_id: CorrelationId,
    ) {
        let ControlRequest {
            command,
            component,
            reply,
        } = request;
        info!(command = command.name(), component = %component, "команда управления");
        let result = match self.index_of(&component) {
            None => Err(ControlError::UnknownComponent(component)),
            Some(index) => {
                let outcome = match command {
                    ControlCommand::Stop => self.stop_group(index, correlation_id).await,
                    ControlCommand::Restart => self.restart_group(index, correlation_id).await,
                    ControlCommand::Disable => self.disable(index, correlation_id).await,
                };
                outcome.map_err(|source| ControlError::Failed {
                    command: command.name(),
                    source: Box::new(source),
                })
            }
        };
        if let Err(e) = &result {
            warn!(command = command.name(), error = %e, "команда управления не выполнена");
        }
        self.update_system_health(correlation_id);
        // Отправитель мог перестать ждать ответа — это не ошибка ядра.
        let _ = reply.send(result);
    }

    /// Проверяет состояние работающих компонентов и реагирует на неисправности.
    pub(super) async fn check_health(&mut self, correlation_id: CorrelationId) {
        let timeout = self.settings.operation_timeout;
        let mut failures = Vec::new();

        for (index, managed) in self.components.iter_mut().enumerate() {
            if !managed.is_running() {
                continue;
            }
            match managed.health(timeout).await {
                Ok(Health::Healthy) => {
                    if managed.state == ComponentState::Degraded
                        && managed.try_transition(ComponentState::Active)
                    {
                        info!(component = %managed.id(), "компонент восстановился");
                        emit(
                            &self.publisher,
                            types::MODULE_RECOVERED,
                            correlation_id,
                            Severity::Info,
                            json!({ "component": managed.id().as_str() }),
                        );
                    }
                }
                Ok(Health::Degraded(reason)) => {
                    if managed.state == ComponentState::Active
                        && managed.try_transition(ComponentState::Degraded)
                    {
                        warn!(component = %managed.id(), %reason, "компонент работает с ограничениями");
                        emit(
                            &self.publisher,
                            types::MODULE_DEGRADED,
                            correlation_id,
                            Severity::Warning,
                            json!({ "component": managed.id().as_str(), "reason": reason }),
                        );
                    }
                }
                Err(e) => failures.push((index, e)),
            }
        }

        for (index, cause) in failures {
            // Состояние могло измениться при обработке предыдущей неисправности.
            if self.components[index].is_running() {
                self.recover(index, &cause, correlation_id).await;
            }
        }
        self.update_system_health(correlation_id);
    }

    /// Реакция на неисправность работающего компонента по решению Error Handler.
    async fn recover(&mut self, index: usize, cause: &CoreError, correlation_id: CorrelationId) {
        let id = self.components[index].id().clone();
        let recovery = self
            .errors
            .handle(&id, cause, correlation_id, Instant::now());
        emit_module_failed(
            &self.publisher,
            correlation_id,
            &id,
            cause,
            Some(recovery.name()),
        );
        let result = match recovery {
            Recovery::Restart => self.restart_group(index, correlation_id).await,
            Recovery::Isolate => {
                self.isolate(index, correlation_id).await;
                Ok(())
            }
        };
        if let Err(e) = result {
            // Повторная неудача не перезапускается снова: компонент остаётся Failed.
            error!(component = %id, error = %e, "восстановление не удалось");
        }
    }

    /// Компонент и все зависящие от него — индексы в порядке запуска.
    fn group(&self, root: usize) -> Vec<usize> {
        let mut in_group = vec![false; self.components.len()];
        in_group[root] = true;
        // Компоненты упорядочены по зависимостям: зависящие идут после root.
        for j in root + 1..self.components.len() {
            let depends = self.components[j]
                .manifest
                .dependencies()
                .iter()
                .any(|dep| self.index_of(dep).is_some_and(|k| in_group[k]));
            in_group[j] = depends;
        }
        (0..self.components.len())
            .filter(|&i| in_group[i])
            .collect()
    }

    fn index_of(&self, id: &ComponentId) -> Option<usize> {
        self.components.iter().position(|m| m.id() == id)
    }

    /// Останавливает компонент и зависящие от него в обратном порядке.
    async fn stop_group(
        &mut self,
        root: usize,
        correlation_id: CorrelationId,
    ) -> Result<(), CoreError> {
        let mut first_error = None;
        for &i in self.group(root).iter().rev() {
            if let Err(e) = self.stop_one(i, correlation_id).await {
                first_error.get_or_insert(e);
            }
        }
        first_error.map_or(Ok(()), Err)
    }

    /// Перезапускает компонент; зависящие от него, которые работали, останавливаются
    /// до него и запускаются после.
    async fn restart_group(
        &mut self,
        root: usize,
        correlation_id: CorrelationId,
    ) -> Result<(), CoreError> {
        let group = self.group(root);
        let to_start: Vec<usize> = group
            .iter()
            .copied()
            .filter(|&i| i == root || self.components[i].state.requires_stop())
            .collect();

        for &i in group.iter().rev() {
            // Ошибка остановки уже записана; компонент будет запущен заново из Failed.
            let _ = self.stop_one(i, correlation_id).await;
        }

        let mut result = Ok(());
        for i in to_start {
            if let Err(e) = self.start_one(i, correlation_id).await {
                if i == root {
                    result = Err(e);
                } else {
                    warn!(component = %self.components[i].id(), error = %e, "зависящий компонент не запущен");
                }
            }
        }
        result
    }

    /// Останавливает и отключает компонент; зависящие от него останавливаются.
    async fn disable(
        &mut self,
        root: usize,
        correlation_id: CorrelationId,
    ) -> Result<(), CoreError> {
        let stopped = self.stop_group(root, correlation_id).await;
        let managed = &mut self.components[root];
        if managed.state == ComponentState::Disabled {
            return stopped;
        }
        managed.transition(ComponentState::Disabled)?;
        info!(component = %managed.id(), "компонент отключён");
        emit(
            &self.publisher,
            types::MODULE_DISABLED,
            correlation_id,
            Severity::Warning,
            json!({ "component": managed.id().as_str() }),
        );
        stopped
    }

    /// Изолирует неисправный компонент: останавливает зависящие от него, вызывает
    /// его `stop` для освобождения ресурсов и оставляет в `Failed`.
    async fn isolate(&mut self, root: usize, correlation_id: CorrelationId) {
        let group = self.group(root);
        for &i in group.iter().rev().filter(|&&i| i != root) {
            let _ = self.stop_one(i, correlation_id).await;
        }
        let timeout = self.settings.operation_timeout;
        let managed = &mut self.components[root];
        if managed.is_running() && managed.try_transition(ComponentState::Stopping) {
            if let Err(e) = managed.invoke(Operation::Stop, timeout).await {
                warn!(component = %managed.id(), error = %e, "изолированный компонент не остановился штатно");
            }
            managed.try_transition(ComponentState::Failed);
        }
    }

    /// Останавливает один компонент, если он работает.
    async fn stop_one(
        &mut self,
        index: usize,
        correlation_id: CorrelationId,
    ) -> Result<(), CoreError> {
        let timeout = self.settings.operation_timeout;
        let managed = &mut self.components[index];
        if !managed.state.requires_stop() {
            return Ok(());
        }
        managed.transition(ComponentState::Stopping)?;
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
                Ok(())
            }
            Err(e) => {
                managed.mark_failed();
                emit_module_failed(&self.publisher, correlation_id, managed.id(), &e, None);
                Err(e)
            }
        }
    }

    /// Запускает один остановленный компонент, если работают все его зависимости.
    async fn start_one(
        &mut self,
        index: usize,
        correlation_id: CorrelationId,
    ) -> Result<(), CoreError> {
        let missing = self.components[index]
            .manifest
            .dependencies()
            .iter()
            .find(|dep| {
                self.index_of(dep)
                    .is_none_or(|k| !self.components[k].is_running())
            })
            .cloned();
        if let Some(dependency) = missing {
            return Err(CoreError::DependencyNotRunning {
                component: self.components[index].id().clone(),
                dependency,
            });
        }

        let timeout = self.settings.operation_timeout;
        let managed = &mut self.components[index];
        match managed.state {
            ComponentState::Failed => managed.transition(ComponentState::Stopped)?,
            ComponentState::Disabled => managed.transition(ComponentState::Registered)?,
            _ => {}
        }
        managed.transition(ComponentState::Initializing)?;
        let context = ComponentContext::new(
            self.bus.publisher(managed.id().clone()),
            self.bus.clone(),
            self.states.view(),
        );
        let started = async {
            managed
                .invoke(Operation::Initialize(context), timeout)
                .await?;
            managed.transition(ComponentState::Starting)?;
            managed.invoke(Operation::Start, timeout).await
        }
        .await;
        if let Err(e) = started {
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
        Ok(())
    }

    /// `Running`, если работают все компоненты, кроме отключённых владельцем;
    /// иначе `Degraded` (§6.4: работа продолжается с оставшимися компонентами).
    pub(super) fn update_system_health(&mut self, correlation_id: CorrelationId) {
        let all_up = self
            .components
            .iter()
            .all(|m| matches!(m.state, ComponentState::Active | ComponentState::Disabled));
        let (target, event, severity) = match (self.state, all_up) {
            (SystemState::Running, false) => (
                SystemState::Degraded,
                types::SYSTEM_DEGRADED,
                Severity::Warning,
            ),
            (SystemState::Degraded, true) => (
                SystemState::Running,
                types::SYSTEM_RECOVERED,
                Severity::Info,
            ),
            _ => return,
        };
        if let Err(e) = self.set_state(target) {
            warn!(error = %e, "состояние системы не обновлено");
            return;
        }
        emit(
            &self.publisher,
            event,
            correlation_id,
            severity,
            serde_json::Value::Null,
        );
    }
}
