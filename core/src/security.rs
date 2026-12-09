//! Security Module и Permission Manager ядра (`docs/07-security/AUTHORIZATION_PROCESS.md`).
//!
//! Каждая защищённая операция проходит один и тот же порядок: неизменяемые ограничения → контекст →
//! существование ресурса → правила → запрет по умолчанию. Решение записывается в аудит **до** исполнения;
//! без записи операция запрещается. Исполнитель принимает только [`Authorized`], который может создать
//! лишь [`PermissionManager`], — вызвать операцию в обход проверки нельзя (проверяется компилятором).

pub mod audit;

use std::fmt;

use aurora_owner_auth::KeyId;
use serde_json::json;
use uuid::Uuid;

use crate::component::ComponentId;
use crate::event::CorrelationId;
use crate::state::StateView;
use audit::AuditTrail;

/// Кто выполняет действие. Субъект определяется аутентифицированным каналом, а не заявлением в запросе.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Subject {
    /// Владелец, подтверждённый подписью административной команды.
    Owner(KeyId),
    /// Само ядро.
    Core,
    /// Компонент; идентификатор назначен ядром при регистрации.
    Component(ComponentId),
}

impl fmt::Display for Subject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Owner(key) => write!(f, "owner:{key}"),
            Self::Core => f.write_str("core"),
            Self::Component(id) => write!(f, "component:{id}"),
        }
    }
}

/// Канал, по которому пришёл запрос.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Channel {
    /// Административный канал подписанных команд владельца.
    Admin,
    /// Внутренний вызов в процессе.
    Internal,
}

impl Channel {
    const fn name(self) -> &'static str {
        match self {
            Self::Admin => "admin",
            Self::Internal => "internal",
        }
    }
}

/// Защищённое действие.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProtectedAction {
    SystemStatus,
    ComponentStop,
    ComponentRestart,
    ComponentDisable,
}

impl ProtectedAction {
    /// Имя действия в аудите и правилах.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::SystemStatus => "system.status",
            Self::ComponentStop => "component.stop",
            Self::ComponentRestart => "component.restart",
            Self::ComponentDisable => "component.disable",
        }
    }
}

/// Объект действия.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resource {
    System,
    Component(ComponentId),
}

impl fmt::Display for Resource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::System => f.write_str("system"),
            Self::Component(id) => write!(f, "component:{id}"),
        }
    }
}

/// Операция, требующая авторизации.
pub trait Protected {
    fn action(&self) -> ProtectedAction;
    fn resource(&self) -> Resource;
}

/// Запрос состояния системы.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatusQuery;

impl Protected for StatusQuery {
    fn action(&self) -> ProtectedAction {
        ProtectedAction::SystemStatus
    }
    fn resource(&self) -> Resource {
        Resource::System
    }
}

/// Решение с идентификатором сработавшего правила.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Allow { rule: &'static str },
    Deny { rule: &'static str, reason: String },
}

/// Отказ в авторизации.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("доступ запрещён ({rule}): {reason}")]
pub struct Denied {
    pub rule: &'static str,
    pub reason: String,
}

/// Разрешение на одну операцию. Создаётся только [`PermissionManager`] после записи решения в аудит.
#[derive(Debug)]
pub struct Authorized<T> {
    operation: T,
    subject: Subject,
    decision_id: Uuid,
    correlation_id: CorrelationId,
}

impl<T> Authorized<T> {
    /// Разрешённая операция.
    pub fn operation(&self) -> &T {
        &self.operation
    }

    /// Кто получил разрешение.
    pub fn subject(&self) -> &Subject {
        &self.subject
    }

    /// Идентификатор записи о решении в аудите.
    pub fn decision_id(&self) -> Uuid {
        self.decision_id
    }

    /// Идентификатор корреляции операции.
    pub fn correlation_id(&self) -> CorrelationId {
        self.correlation_id
    }

    pub(crate) fn into_operation(self) -> T {
        self.operation
    }

    /// Разрешение без проверки — только для тестов исполнителей.
    #[cfg(test)]
    pub(crate) fn for_tests(operation: T) -> Self {
        Self {
            operation,
            subject: Subject::Core,
            decision_id: Uuid::now_v7(),
            correlation_id: CorrelationId::new(),
        }
    }
}

/// Вычисляет решение (`AUTHORIZATION_PROCESS.md` §3). Чистая функция: побочных эффектов нет.
#[must_use]
pub fn evaluate(
    subject: &Subject,
    channel: Channel,
    action: ProtectedAction,
    resource: &Resource,
    resource_exists: bool,
) -> Decision {
    let deny = |rule, reason: &str| Decision::Deny {
        rule,
        reason: reason.to_string(),
    };
    // §3.2: неизменяемые ограничения — первыми, их не ослабляют правила.
    if matches!(subject, Subject::Component(_)) {
        return deny(
            "immutable.no_component_control",
            "компонент не управляет компонентами и системой",
        );
    }
    // §3, шаг 8: владелец действует только через административный канал.
    if matches!(subject, Subject::Owner(_)) && channel != Channel::Admin {
        return deny(
            "context.owner_admin_channel",
            "команды владельца принимаются только по административному каналу",
        );
    }
    // §3, шаг 5: ресурс существует.
    if !resource_exists {
        return deny("resource.unknown", &format!("ресурс {resource} не найден"));
    }
    // §3.3: правила версии 1.
    let owner_rule = match action {
        ProtectedAction::SystemStatus => "owner.system_status",
        ProtectedAction::ComponentStop
        | ProtectedAction::ComponentRestart
        | ProtectedAction::ComponentDisable => "owner.component_control",
    };
    if matches!(subject, Subject::Owner(_)) {
        return Decision::Allow { rule: owner_rule };
    }
    deny("default.deny", "нет разрешающего правила")
}

/// Permission Manager: решение, обязательный аудит, выдача разрешения.
#[derive(Debug, Clone)]
pub struct PermissionManager {
    audit: AuditTrail,
    state: StateView,
}

/// Параметры запроса на авторизацию.
#[derive(Debug, Clone)]
pub struct AccessContext {
    pub subject: Subject,
    pub channel: Channel,
    pub correlation_id: CorrelationId,
    /// Идентификатор подписанной команды владельца, если запрос пришёл по административному каналу.
    pub command_id: Option<Uuid>,
}

impl PermissionManager {
    /// Создаёт менеджер. `state` нужен для проверки существования ресурса.
    #[must_use]
    pub fn new(audit: AuditTrail, state: StateView) -> Self {
        Self { audit, state }
    }

    /// Журнал аудита.
    #[must_use]
    pub fn audit(&self) -> &AuditTrail {
        &self.audit
    }

    /// Проверяет операцию и записывает решение в аудит.
    ///
    /// # Errors
    /// [`Denied`] — запрещено правилами или аудит недоступен (без записи нет действия, §4).
    pub async fn authorize<T: Protected>(
        &self,
        context: AccessContext,
        operation: T,
    ) -> Result<Authorized<T>, Denied> {
        let action = operation.action();
        let resource = operation.resource();
        let exists = match &resource {
            Resource::System => true,
            Resource::Component(id) => self.state.snapshot().component(id).is_some(),
        };
        let decision = evaluate(&context.subject, context.channel, action, &resource, exists);
        let (result, rule, reason) = match &decision {
            Decision::Allow { rule } => ("allow", *rule, None),
            Decision::Deny { rule, reason } => ("deny", *rule, Some(reason.clone())),
        };
        let decision_id = Uuid::now_v7();
        let recorded = self
            .audit
            .record(
                "authorization",
                "authorization",
                json!({
                    "decision_id": decision_id.to_string(),
                    "subject": context.subject.to_string(),
                    "channel": context.channel.name(),
                    "action": action.name(),
                    "object": resource.to_string(),
                    "result": result,
                    "rule": rule,
                    "reason": reason,
                    "correlation_id": context.correlation_id.to_string(),
                    "command_id": context.command_id.map(|id| id.to_string()),
                }),
            )
            .await;
        if let Err(e) = recorded {
            tracing::error!(error = %e, action = action.name(), "аудит недоступен — операция запрещена");
            return Err(Denied {
                rule: "audit.required",
                reason: format!("аудит недоступен: {e}"),
            });
        }
        match decision {
            Decision::Allow { .. } => Ok(Authorized {
                operation,
                subject: context.subject,
                decision_id,
                correlation_id: context.correlation_id,
            }),
            Decision::Deny { rule, reason } => Err(Denied { rule, reason }),
        }
    }

    /// Записывает результат исполнения разрешённой операции (лучшее усилие: решение уже записано).
    pub async fn record_outcome<T: Protected>(
        &self,
        authorized_operation: &T,
        decision_id: Uuid,
        correlation_id: CorrelationId,
        outcome: &Result<(), String>,
    ) {
        let (result, error) = match outcome {
            Ok(()) => ("success", None),
            Err(e) => ("failure", Some(e.clone())),
        };
        if let Err(e) = self
            .audit
            .record(
                "operation",
                "operation",
                json!({
                    "decision_id": decision_id.to_string(),
                    "action": authorized_operation.action().name(),
                    "object": authorized_operation.resource().to_string(),
                    "result": result,
                    "error": error,
                    "correlation_id": correlation_id.to_string(),
                }),
            )
            .await
        {
            tracing::error!(error = %e, "не удалось записать результат операции в аудит");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::security::audit::testing::{FailingSink, MemorySink};
    use crate::state::StateManager;
    use std::sync::Arc;

    fn owner() -> Subject {
        Subject::Owner(KeyId::new("owner").unwrap())
    }

    fn component(name: &str) -> Resource {
        Resource::Component(ComponentId::new(name).unwrap())
    }

    #[test]
    fn owner_is_allowed_only_through_admin_channel() {
        let r = component("memory");
        assert!(matches!(
            evaluate(
                &owner(),
                Channel::Admin,
                ProtectedAction::ComponentStop,
                &r,
                true
            ),
            Decision::Allow {
                rule: "owner.component_control"
            }
        ));
        assert!(matches!(
            evaluate(
                &owner(),
                Channel::Internal,
                ProtectedAction::ComponentStop,
                &r,
                true
            ),
            Decision::Deny {
                rule: "context.owner_admin_channel",
                ..
            }
        ));
    }

    #[test]
    fn components_can_never_control_even_via_admin_channel() {
        let subject = Subject::Component(ComponentId::new("agent").unwrap());
        for action in [
            ProtectedAction::SystemStatus,
            ProtectedAction::ComponentStop,
            ProtectedAction::ComponentRestart,
            ProtectedAction::ComponentDisable,
        ] {
            for channel in [Channel::Admin, Channel::Internal] {
                assert!(matches!(
                    evaluate(&subject, channel, action, &component("agent"), true),
                    Decision::Deny {
                        rule: "immutable.no_component_control",
                        ..
                    }
                ));
            }
        }
    }

    #[test]
    fn unknown_resource_and_other_subjects_are_denied() {
        assert!(matches!(
            evaluate(
                &owner(),
                Channel::Admin,
                ProtectedAction::ComponentRestart,
                &component("ghost"),
                false
            ),
            Decision::Deny {
                rule: "resource.unknown",
                ..
            }
        ));
        assert!(matches!(
            evaluate(
                &Subject::Core,
                Channel::Internal,
                ProtectedAction::ComponentStop,
                &component("x"),
                true
            ),
            Decision::Deny {
                rule: "default.deny",
                ..
            }
        ));
    }

    fn manager(sink: Arc<dyn audit::AuditSink>) -> PermissionManager {
        let states = StateManager::new();
        PermissionManager::new(AuditTrail::new(sink), states.view())
    }

    fn context(subject: Subject) -> AccessContext {
        AccessContext {
            subject,
            channel: Channel::Admin,
            correlation_id: CorrelationId::new(),
            command_id: Some(Uuid::now_v7()),
        }
    }

    #[tokio::test]
    async fn every_decision_is_audited_before_permission_is_issued() {
        let sink = Arc::new(MemorySink::default());
        let manager = manager(sink.clone());
        let allowed = manager
            .authorize(context(owner()), StatusQuery)
            .await
            .unwrap();
        let denied = manager
            .authorize(context(Subject::Core), StatusQuery)
            .await
            .unwrap_err();
        assert_eq!(denied.rule, "default.deny");
        let entries = sink.entries();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0]["result"], "allow");
        assert_eq!(entries[0]["decision_id"], allowed.decision_id().to_string());
        assert_eq!(entries[0]["subject"], "owner:owner");
        assert_eq!(entries[1]["result"], "deny");
        assert_eq!(entries[1]["rule"], "default.deny");
        for entry in entries {
            for field in [
                "event_id",
                "event",
                "category",
                "time_unix",
                "source",
                "subject",
                "object",
                "action",
                "result",
                "severity",
                "correlation_id",
            ] {
                assert!(
                    entry.get(field).is_some(),
                    "нет поля {field} (AUDIT_AND_PRIVACY.md §5.1)"
                );
            }
        }
    }

    #[tokio::test]
    async fn no_audit_means_no_permission() {
        let manager = manager(Arc::new(FailingSink));
        let denied = manager
            .authorize(context(owner()), StatusQuery)
            .await
            .unwrap_err();
        assert_eq!(denied.rule, "audit.required");
    }
}
