//! Admin Control ядра: канал подписанных команд владельца (`AUTHORIZATION_PROCESS.md` §5).
//!
//! Порядок: подпись, срок, узел, получатель → повтор → Permission Manager (решение в аудите) →
//! исполнение через [`ControlHandle`] → результат в аудите. Узел и открытые ключи владельца передаёт
//! guardian (`AURORA_NODE`, `AURORA_OWNER_KEYS`): у ядра нет собственного способа их изменить.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use aurora_owner_auth::{
    CoreAction, KeyId, MAX_REQUEST_BYTES, NodeId, OwnerPublicKey, Rejected, ReplayCache, Reply,
    ReplyStatus, Verifier, unix_now,
};
use serde_json::json;
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;
use tracing::{info, warn};

use crate::component::ComponentId;
use crate::error::CoreError;
use crate::event::CorrelationId;
use crate::launcher::{ComponentControl, ControlCommand, ControlHandle};
use crate::security::{AccessContext, Channel, PermissionManager, StatusQuery, Subject};
use crate::state::StateView;

/// Переменная окружения с идентификатором узла (задаёт guardian).
pub const ENV_NODE: &str = "AURORA_NODE";
/// Переменная окружения с открытыми ключами владельца: `id=base64[,id=base64...]` (задаёт guardian).
pub const ENV_OWNER_KEYS: &str = "AURORA_OWNER_KEYS";

const MAX_CONNECTIONS: usize = 8;
const READ_TIMEOUT: Duration = Duration::from_secs(10);

/// Разбирает узел и ключи владельца.
///
/// # Errors
/// [`CoreError::Config`] при отсутствии или ошибке значения.
pub fn verifier_from_env(
    node: Option<String>,
    keys: Option<String>,
) -> Result<Verifier, CoreError> {
    let invalid = |reason: String| {
        CoreError::Config(crate::config::ConfigError::Invalid {
            field: "admin",
            reason,
        })
    };
    let node = node.ok_or_else(|| invalid(format!("не задана {ENV_NODE} (её задаёт guardian)")))?;
    let node = NodeId::new(node).map_err(|e| invalid(format!("{ENV_NODE}: {e}")))?;
    let keys =
        keys.ok_or_else(|| invalid(format!("не задана {ENV_OWNER_KEYS} (её задаёт guardian)")))?;
    let mut parsed = Vec::new();
    for item in keys.split(',').filter(|s| !s.trim().is_empty()) {
        let (id, key) = item
            .split_once('=')
            .ok_or_else(|| invalid(format!("{ENV_OWNER_KEYS}: ожидается id=ключ")))?;
        let id = KeyId::new(id.trim()).map_err(|e| invalid(format!("{ENV_OWNER_KEYS}: {e}")))?;
        let key = OwnerPublicKey::from_base64(key.trim())
            .map_err(|e| invalid(format!("{ENV_OWNER_KEYS}: ключ {id}: {e}")))?;
        parsed.push((id, key));
    }
    if parsed.is_empty() {
        return Err(invalid(format!("{ENV_OWNER_KEYS}: нет ни одного ключа")));
    }
    Ok(Verifier::new(node, parsed))
}

/// Обработчик административных команд.
#[derive(Debug)]
pub struct AdminService {
    verifier: Verifier,
    replay: Mutex<ReplayCache>,
    permissions: PermissionManager,
    control: ControlHandle,
    state: StateView,
}

impl AdminService {
    #[must_use]
    pub fn new(
        verifier: Verifier,
        permissions: PermissionManager,
        control: ControlHandle,
        state: StateView,
    ) -> Self {
        Self {
            verifier,
            // Кэш повторов в памяти (до PHASE-04): см. AUTHORIZATION_PROCESS.md §5.
            replay: Mutex::new(ReplayCache::new()),
            permissions,
            control,
            state,
        }
    }

    /// Обрабатывает строку запроса.
    pub async fn handle(&self, request: &[u8]) -> Reply {
        let now = unix_now();
        let command = match self.verifier.verify::<CoreAction>(request, now) {
            Ok(command) => command,
            Err(rejected) => return self.reject(&rejected).await,
        };
        let replayed = self.replay.lock().map_or(true, |mut cache| {
            cache
                .record(command.command_id, command.expires_at, now)
                .is_err()
        });
        if replayed {
            let rejected = Rejected {
                reason: aurora_owner_auth::VerifyError::Replayed,
                authenticated_by: Some(command.key_id.clone()),
                command_id: Some(command.command_id),
            };
            return self.reject(&rejected).await;
        }

        let context = AccessContext {
            subject: Subject::Owner(command.key_id.clone()),
            channel: Channel::Admin,
            correlation_id: CorrelationId::new(),
            command_id: Some(command.command_id),
        };
        let (control, component) = match &command.action {
            CoreAction::SystemStatus => return self.status(context).await,
            CoreAction::ComponentStop { component } => (ControlCommand::Stop, component),
            CoreAction::ComponentRestart { component } => (ControlCommand::Restart, component),
            CoreAction::ComponentDisable { component } => (ControlCommand::Disable, component),
        };
        let component = match ComponentId::new(component.as_str()) {
            Ok(id) => id,
            Err(e) => {
                let rejected = Rejected {
                    reason: aurora_owner_auth::VerifyError::MalformedPayload(e.to_string()),
                    authenticated_by: Some(command.key_id.clone()),
                    command_id: Some(command.command_id),
                };
                return self.reject(&rejected).await;
            }
        };
        let operation = ComponentControl {
            command: control,
            component,
        };
        let authorized = match self.permissions.authorize(context, operation.clone()).await {
            Ok(authorized) => authorized,
            Err(denied) => {
                return Reply::new(ReplyStatus::Rejected, denied.to_string())
                    .with_data(json!({ "rule": denied.rule }));
            }
        };
        let decision_id = authorized.decision_id();
        let correlation_id = authorized.correlation_id();
        info!(%correlation_id, command = ?operation.command, component = %operation.component, "команда владельца");
        let outcome = self
            .control
            .send(authorized)
            .await
            .map_err(|e| e.to_string());
        self.permissions
            .record_outcome(&operation, decision_id, correlation_id, &outcome)
            .await;
        match outcome {
            Ok(()) => Reply::new(ReplyStatus::Ok, "команда выполнена")
                .with_data(json!({ "correlation_id": correlation_id.to_string() })),
            Err(e) => Reply::new(ReplyStatus::Error, e)
                .with_data(json!({ "correlation_id": correlation_id.to_string() })),
        }
    }

    async fn status(&self, context: AccessContext) -> Reply {
        let authorized = match self.permissions.authorize(context, StatusQuery).await {
            Ok(authorized) => authorized,
            Err(denied) => return Reply::new(ReplyStatus::Rejected, denied.to_string()),
        };
        let snapshot = self.state.snapshot();
        let components: Vec<_> = snapshot
            .components
            .iter()
            .map(|c| json!({ "id": c.id.as_str(), "version": c.version.to_string(), "state": format!("{:?}", c.state) }))
            .collect();
        self.permissions
            .record_outcome(
                &StatusQuery,
                authorized.decision_id(),
                authorized.correlation_id(),
                &Ok(()),
            )
            .await;
        Reply::new(ReplyStatus::Ok, "состояние ядра").with_data(json!({
            "revision": snapshot.revision,
            "system": format!("{:?}", snapshot.system),
            "components": components,
        }))
    }

    /// Отклоняет команду; подписанные отклонённые команды попадают в аудит.
    async fn reject(&self, rejected: &Rejected) -> Reply {
        let message = format!("команда отклонена: {}", rejected.reason);
        match &rejected.authenticated_by {
            None => {
                warn!(reason = %rejected.reason, "отклонён неподтверждённый административный запрос")
            }
            Some(key_id) => {
                warn!(reason = %rejected.reason, %key_id, "отклонена команда владельца");
                if let Err(e) = self
                    .permissions
                    .audit()
                    .record(
                        "command_rejected",
                        "authorization",
                        json!({
                            "subject": Subject::Owner(key_id.clone()).to_string(),
                            "channel": "admin",
                            "action": "admin.command",
                            "object": "core",
                            "result": "rejected",
                            "reason": rejected.reason.to_string(),
                            "command_id": rejected.command_id.map(|id| id.to_string()),
                            "correlation_id": CorrelationId::new().to_string(),
                        }),
                    )
                    .await
                {
                    warn!(error = %e, "отклонённая команда не записана в аудит");
                }
            }
        }
        Reply::new(ReplyStatus::Rejected, message)
    }
}

/// Принимает соединения административного канала.
pub async fn serve(listener: TcpListener, service: Arc<AdminService>) {
    let limit = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    loop {
        let (stream, peer) = match listener.accept().await {
            Ok(accepted) => accepted,
            Err(e) => {
                warn!(error = %e, "ошибка приёма административного соединения");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let Ok(permit) = Arc::clone(&limit).try_acquire_owned() else {
            warn!(%peer, "слишком много административных соединений");
            continue;
        };
        let service = Arc::clone(&service);
        tokio::spawn(async move {
            handle_connection(stream, &service).await;
            drop(permit);
        });
    }
}

async fn handle_connection(stream: TcpStream, service: &AdminService) {
    let (read, mut write) = stream.into_split();
    let limit = u64::try_from(MAX_REQUEST_BYTES).unwrap_or(u64::MAX) + 1;
    let mut reader = BufReader::new(read.take(limit));
    let mut bytes = Vec::new();
    let reply = match tokio::time::timeout(READ_TIMEOUT, reader.read_until(b'\n', &mut bytes)).await
    {
        Err(_) => Reply::new(ReplyStatus::Rejected, "истекло время получения запроса"),
        Ok(Err(e)) => Reply::new(ReplyStatus::Rejected, format!("ошибка чтения: {e}")),
        Ok(Ok(_)) if bytes.last() != Some(&b'\n') && bytes.len() > MAX_REQUEST_BYTES => {
            Reply::new(ReplyStatus::Rejected, "запрос больше допустимого размера")
        }
        Ok(Ok(_)) => {
            if bytes.last() == Some(&b'\n') {
                bytes.pop();
            }
            service.handle(&bytes).await
        }
    };
    if let Ok(mut line) = serde_json::to_string(&reply) {
        line.push('\n');
        let _ = write.write_all(line.as_bytes()).await;
        let _ = write.shutdown().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::component::{BoxFuture, Component, ComponentContext, Health};
    use crate::error::ComponentError;
    use crate::launcher::{Launcher, LauncherSettings};
    use crate::manifest::{ComponentManifest, Version};
    use crate::security::audit::AuditTrail;
    use crate::security::audit::testing::{FailingSink, MemorySink};
    use aurora_owner_auth::{ComponentName, Envelope, GuardianAction, OwnerSigningKey, Payload};

    const NODE: &str = "aurora-test";

    struct Dummy(ComponentManifest);

    impl Component for Dummy {
        fn manifest(&self) -> &ComponentManifest {
            &self.0
        }
        fn initialize(&mut self, _: ComponentContext) -> BoxFuture<'_, Result<(), ComponentError>> {
            Box::pin(async { Ok(()) })
        }
        fn start(&mut self) -> BoxFuture<'_, Result<(), ComponentError>> {
            Box::pin(async { Ok(()) })
        }
        fn stop(&mut self) -> BoxFuture<'_, Result<(), ComponentError>> {
            Box::pin(async { Ok(()) })
        }
        fn check_health(&mut self) -> BoxFuture<'_, Result<Health, ComponentError>> {
            Box::pin(async { Ok(Health::Healthy) })
        }
    }

    fn signed<A: aurora_owner_auth::Action>(key: &OwnerSigningKey, action: A) -> Vec<u8> {
        let payload = Payload::new(NodeId::new(NODE).unwrap(), action, unix_now(), 60);
        Envelope::sign(key, &payload)
            .unwrap()
            .to_line()
            .unwrap()
            .into_bytes()
    }

    fn restart(name: &str) -> CoreAction {
        CoreAction::ComponentRestart {
            component: ComponentName::new(name).unwrap(),
        }
    }

    struct Harness {
        owner: OwnerSigningKey,
        sink: Arc<MemorySink>,
        service: AdminService,
        shutdown: tokio::sync::oneshot::Sender<()>,
        run: tokio::task::JoinHandle<Result<(), CoreError>>,
    }

    async fn harness(audit_works: bool) -> Harness {
        let owner = OwnerSigningKey::generate(KeyId::new("owner").unwrap()).unwrap();
        let verifier = verifier_from_env(
            Some(NODE.into()),
            Some(format!("{}={}", owner.id(), owner.public_key().to_base64())),
        )
        .unwrap();
        let settings = LauncherSettings {
            operation_timeout: Duration::from_secs(5),
            event_bus_capacity: 64,
            health_check_interval: Duration::from_secs(600),
            restart_policy: crate::error_handler::RestartPolicy {
                max_restarts: 1,
                window: Duration::from_secs(60),
            },
        };
        let mut launcher = Launcher::new(settings);
        let manifest = ComponentManifest::new(
            ComponentId::new("memory").unwrap(),
            Version::new(0, 1, 0),
            "испытательный компонент",
        )
        .unwrap();
        launcher.add(Box::new(Dummy(manifest))).unwrap();
        let sink = Arc::new(MemorySink::default());
        let audit: Arc<dyn crate::security::audit::AuditSink> = if audit_works {
            sink.clone()
        } else {
            Arc::new(FailingSink)
        };
        let permissions = PermissionManager::new(AuditTrail::new(audit), launcher.state_view());
        let service = AdminService::new(
            verifier,
            permissions,
            launcher.control(),
            launcher.state_view(),
        );
        let (shutdown, stop) = tokio::sync::oneshot::channel::<()>();
        let run = tokio::spawn(async move {
            launcher
                .run(async {
                    let _ = stop.await;
                })
                .await
        });
        Harness {
            owner,
            sink,
            service,
            shutdown,
            run,
        }
    }

    #[tokio::test]
    async fn owner_command_is_authorized_audited_and_executed() {
        let h = harness(true).await;
        let reply = h.service.handle(&signed(&h.owner, restart("memory"))).await;
        assert_eq!(reply.status, ReplyStatus::Ok, "{reply:?}");
        let status = h
            .service
            .handle(&signed(&h.owner, CoreAction::SystemStatus))
            .await;
        assert_eq!(status.status, ReplyStatus::Ok);
        assert_eq!(status.data["components"][0]["state"], "Active");
        let events: Vec<_> = h
            .sink
            .entries()
            .iter()
            .map(|e| {
                (
                    e["event"].as_str().unwrap().to_string(),
                    e["result"].as_str().unwrap().to_string(),
                )
            })
            .collect();
        assert_eq!(
            events,
            [
                ("authorization".into(), "allow".into()),
                ("operation".into(), "success".into()),
                ("authorization".into(), "allow".into()),
                ("operation".into(), "success".into()),
            ]
        );
        h.shutdown.send(()).unwrap();
        h.run.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn forged_replayed_and_foreign_commands_are_rejected() {
        let h = harness(true).await;
        let intruder = OwnerSigningKey::generate(KeyId::new("owner").unwrap()).unwrap();
        assert_eq!(
            h.service
                .handle(&signed(&intruder, restart("memory")))
                .await
                .status,
            ReplyStatus::Rejected
        );
        assert_eq!(
            h.service.handle(b"garbage").await.status,
            ReplyStatus::Rejected
        );
        // Команда guardian ядром не исполняется.
        assert_eq!(
            h.service
                .handle(&signed(&h.owner, GuardianAction::Status))
                .await
                .status,
            ReplyStatus::Rejected
        );
        // Повтор.
        let command = signed(&h.owner, restart("memory"));
        assert_eq!(h.service.handle(&command).await.status, ReplyStatus::Ok);
        assert_eq!(
            h.service.handle(&command).await.status,
            ReplyStatus::Rejected
        );
        // Несуществующий компонент запрещён Permission Manager.
        let reply = h.service.handle(&signed(&h.owner, restart("ghost"))).await;
        assert_eq!(reply.status, ReplyStatus::Rejected);
        assert_eq!(reply.data["rule"], "resource.unknown");
        let results: Vec<_> = h
            .sink
            .entries()
            .iter()
            .map(|e| e["result"].as_str().unwrap().to_string())
            .collect();
        // Неподтверждённые запросы (чужой ключ, мусор) в аудит не попадают; подписанные отказы — попадают.
        assert_eq!(
            results,
            ["rejected", "allow", "success", "rejected", "deny"]
        );
        h.shutdown.send(()).unwrap();
        h.run.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn without_audit_nothing_is_executed() {
        let h = harness(false).await;
        let reply = h.service.handle(&signed(&h.owner, restart("memory"))).await;
        assert_eq!(reply.status, ReplyStatus::Rejected);
        assert_eq!(reply.data["rule"], "audit.required");
        h.shutdown.send(()).unwrap();
        h.run.await.unwrap().unwrap();
    }

    #[test]
    fn owner_keys_from_environment() {
        let key = OwnerSigningKey::generate(KeyId::new("a").unwrap()).unwrap();
        let good = format!("a={}", key.public_key().to_base64());
        assert!(verifier_from_env(Some("n".into()), Some(good.clone())).is_ok());
        for (node, keys) in [
            (None, Some(good.clone())),
            (Some("n".into()), None),
            (Some("N!".into()), Some(good.clone())),
            (Some("n".into()), Some(String::new())),
            (Some("n".into()), Some("a".into())),
            (Some("n".into()), Some("a=AAAA".into())),
        ] {
            assert!(verifier_from_env(node, keys).is_err());
        }
    }
}
