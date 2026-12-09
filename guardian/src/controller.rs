//! Аварийный контроллер: обработка команд владельца и наблюдение за `aurora`
//! (`EMERGENCY_STOP_PROTOCOL.md` §6–9).

use std::future::Future;
use std::io;
use std::process::ExitStatus;

use aurora_owner_auth::{
    GuardianAction, Reason, Rejected, ReplayCache, Reply, ReplyStatus, StopLevel, VerifiedCommand,
    Verifier, VerifyError, unix_now,
};
use serde_json::json;
use tokio::process::Child;
use tokio::sync::{mpsc, oneshot};
use tracing::{error, info, warn};
use uuid::Uuid;

use crate::config::Config;
use crate::process;
use crate::store::{LoadOutcome, Lock, StateRecord, Store};
use aurora_audit_chain::{AuditLog, OpenOutcome};

/// Имя файла аварийного журнала в каталоге состояния.
pub const AUDIT_FILE: &str = "emergency-audit.jsonl";

/// Код выхода guardian при внутренней ошибке.
pub const EXIT_INTERNAL: u8 = 70;

/// Запрос из канала команд.
#[derive(Debug)]
pub struct Request {
    pub bytes: Vec<u8>,
    pub reply: oneshot::Sender<Reply>,
}

/// Ошибка запуска контроллера.
#[derive(Debug, thiserror::Error)]
pub enum StartError {
    #[error("каталог состояния {path}: {source}")]
    StateDir { path: String, source: io::Error },
    #[error("аварийный журнал: {0}")]
    Audit(io::Error),
    #[error("не удалось запустить aurora: {0}")]
    Spawn(io::Error),
}

/// Аварийный контроллер.
#[derive(Debug)]
pub struct Guardian {
    config: Config,
    verifier: Verifier,
    store: Store,
    record: StateRecord,
    replay: ReplayCache,
    /// Команды, выданные раньше, отклоняются: кэш повторов был повреждён, и повтор нельзя исключить.
    replay_not_before: u64,
    audit: AuditLog,
    child: Option<Child>,
    /// Завершить работу после ответа на текущую команду.
    pending_exit: Option<u8>,
}

impl Guardian {
    /// Открывает состояние и журнал. Если блокировки нет — запускает `aurora`.
    ///
    /// # Errors
    /// [`StartError`]: без каталога состояния и журнала контроллер не работает,
    /// а без контроллера не запускается и `aurora` (безопасный отказ).
    pub fn start(config: Config) -> Result<Self, StartError> {
        let now = unix_now();
        let store = Store::open(&config.state_dir).map_err(|source| StartError::StateDir {
            path: config.state_dir.display().to_string(),
            source,
        })?;
        let (audit, audit_outcome) =
            AuditLog::open(&store.dir().join(AUDIT_FILE), now).map_err(StartError::Audit)?;
        let (record, load_outcome) = store.load_state(now);
        let (replay, replay_not_before, replay_status) = match store.load_replay() {
            Ok(cache) => (cache, 0, "загружен".to_string()),
            Err(e) => (
                ReplayCache::new(),
                now,
                format!("повреждён ({e}): команды до запуска не принимаются"),
            ),
        };

        let mut guardian = Self {
            verifier: config.verifier(),
            config,
            store,
            record,
            replay,
            replay_not_before,
            audit,
            child: None,
            pending_exit: None,
        };

        let mut errors = Vec::new();
        if let OpenOutcome::BrokenPreserved {
            error,
            preserved_as,
        } = audit_outcome
        {
            error!(%error, preserved_as = %preserved_as.display(), "аварийный журнал нарушен, начат новый");
            guardian.audit_event(
                "audit_chain_broken",
                json!({ "error": error.to_string(), "preserved_as": preserved_as.display().to_string() }),
                &mut errors,
            );
        }
        let load = match &load_outcome {
            LoadOutcome::Fresh => "первый запуск".to_string(),
            LoadOutcome::Loaded => "загружено".to_string(),
            LoadOutcome::Corrupt(e) => format!("повреждено ({e}): принято LOCKED"),
        };
        if matches!(load_outcome, LoadOutcome::Corrupt(_)) {
            error!(%load, "файл состояния повреждён, аварийная блокировка активна");
        }
        guardian.audit_event(
            "guardian_started",
            json!({
                "version": env!("CARGO_PKG_VERSION"),
                "state": guardian.record.state,
                "state_load": load,
                "replay_cache": replay_status,
            }),
            &mut errors,
        );
        if !errors.is_empty() {
            // Без записи о запуске работа возможна: аварийная остановка важнее аудита.
            // Снятие блокировки при недоступном журнале всё равно будет отклонено.
            error!(?errors, "не удалось записать запуск в аварийный журнал");
        }

        match guardian.record.state {
            Lock::Locked => {
                warn!("аварийная блокировка активна: aurora не запускается");
            }
            Lock::Running => {
                guardian.spawn_aurora().map_err(StartError::Spawn)?;
            }
        }
        Ok(guardian)
    }

    /// Текущее состояние блокировки.
    #[must_use]
    pub fn lock(&self) -> Lock {
        self.record.state
    }

    /// Идентификатор процесса `aurora`, если она запущена.
    #[must_use]
    pub fn aurora_pid(&self) -> Option<u32> {
        self.child.as_ref().and_then(Child::id)
    }

    /// Главный цикл. Возвращает код выхода guardian.
    pub async fn run(
        mut self,
        mut requests: mpsc::Receiver<Request>,
        shutdown: impl Future<Output = ()>,
    ) -> u8 {
        let mut shutdown = std::pin::pin!(shutdown);
        loop {
            let exit = tokio::select! {
                biased;
                () = &mut shutdown => Some(self.shutdown().await),
                status = wait_child(&mut self.child) => Some(self.aurora_exited(status)),
                request = requests.recv() => match request {
                    Some(request) => {
                        let reply = self.handle(&request.bytes).await;
                        if request.reply.send(reply).is_err() {
                            warn!("соединение закрыто до ответа");
                        }
                        self.pending_exit.take()
                    }
                    None => {
                        error!("канал команд остановился");
                        Some(EXIT_INTERNAL)
                    }
                },
            };
            if let Some(code) = exit {
                return code;
            }
        }
    }

    /// Обрабатывает строку запроса (протокол §4.2).
    pub async fn handle(&mut self, bytes: &[u8]) -> Reply {
        let now = unix_now();
        let command = match self.verifier.verify::<GuardianAction>(bytes, now) {
            Ok(command) => command,
            Err(rejected) => return self.reject(&rejected),
        };
        if command.issued_at < self.replay_not_before {
            return self.reject(&authenticated(&command, VerifyError::Replayed));
        }
        if self
            .replay
            .record(command.command_id, command.expires_at, now)
            .is_err()
        {
            return self.reject(&authenticated(&command, VerifyError::Replayed));
        }
        let replay_saved = self
            .store
            .save_replay(&self.replay)
            .map_err(|e| format!("кэш повторов не сохранён: {e}"));

        match command.action.clone() {
            GuardianAction::Status => self.status(),
            GuardianAction::EmergencyStop { level, reason } => {
                self.emergency_stop(&command, level, reason, replay_saved)
                    .await
            }
            GuardianAction::Release { reason } => self.release(&command, reason, replay_saved),
        }
    }

    fn reject(&mut self, rejected: &Rejected) -> Reply {
        let message = format!("команда отклонена: {}", rejected.reason);
        match &rejected.authenticated_by {
            // Подлинность не установлена: в аварийный журнал не пишем, чтобы посторонний не мог его засорить.
            None => {
                warn!(reason = %rejected.reason, "отклонён неподтверждённый запрос");
                Reply::new(ReplyStatus::Rejected, message)
            }
            Some(key_id) => {
                warn!(reason = %rejected.reason, %key_id, "отклонена команда владельца");
                let mut errors = Vec::new();
                self.audit_event(
                    "command_rejected",
                    json!({
                        "initiator": key_id,
                        "command_id": rejected.command_id.map(|id| id.to_string()),
                        "reason": rejected.reason.to_string(),
                    }),
                    &mut errors,
                );
                Reply::new(ReplyStatus::Rejected, message)
                    .with_data(json!({ "errors": errors }))
                    .with_audit_head(self.audit.head())
            }
        }
    }

    fn status(&self) -> Reply {
        Reply::new(ReplyStatus::Ok, "состояние")
            .with_data(json!({
                "node": self.config.node,
                "state": self.record,
                "aurora_pid": self.aurora_pid(),
            }))
            .with_audit_head(self.audit.head())
    }

    /// Аварийная остановка LEVEL 3 (протокол §7).
    async fn emergency_stop(
        &mut self,
        command: &VerifiedCommand<GuardianAction>,
        level: StopLevel,
        reason: Option<Reason>,
        replay_saved: Result<(), String>,
    ) -> Reply {
        let mut errors = Vec::new();
        let previous = self.record.state;
        // Этап 3: блокировка фиксируется до любых других действий.
        let record = StateRecord {
            state: Lock::Locked,
            since_unix: unix_now(),
            command_id: Some(command.command_id),
            key_id: Some(command.key_id.clone()),
            level: Some(level.number()),
            reason: reason.map(String::from),
        };
        let persisted = match self.store.save_state(&record) {
            Ok(()) => true,
            Err(e) => {
                errors.push(format!("блокировка не сохранена на диск: {e}"));
                false
            }
        };
        // Этап 4: в памяти блокировка действует в любом случае.
        self.record = record;
        if let Err(e) = replay_saved {
            errors.push(e);
        }
        error!(command_id = %command.command_id, key_id = %command.key_id, "АВАРИЙНАЯ ОСТАНОВКА");
        self.audit_event(
            "emergency_stop_started",
            json!({
                "initiator": command.key_id,
                "channel": "guardian-tcp",
                "command_id": command.command_id.to_string(),
                "level": level.number(),
                "reason": self.record.reason,
                "previous_state": previous,
                "lock_persisted": persisted,
            }),
            &mut errors,
        );

        // Этап 5: прекращение процесса и зачистка.
        let stop = process::stop(self.child.take(), self.config.grace_period).await;
        let user = self.config.aurora.user;
        let sweep = match tokio::task::spawn_blocking(move || process::sweep(user)).await {
            Ok(report) => report,
            Err(e) => {
                errors.push(format!("зачистка не выполнена: {e}"));
                process::SweepReport::default()
            }
        };
        errors.extend(stop.errors.iter().cloned());
        errors.extend(sweep.errors.iter().cloned());
        if sweep.remaining > 0 {
            errors.push(format!("осталось процессов aurora: {}", sweep.remaining));
        }

        // Этап 9: подтверждение результата.
        let details = json!({
            "state": Lock::Locked,
            "lock_persisted": persisted,
            "stop": stop,
            "sweep": sweep,
            "revocation": "не применимо в версии 1",
            "isolation": "не применимо в версии 1",
        });
        self.audit_event(
            "emergency_stop_completed",
            json!({
                "command_id": command.command_id.to_string(),
                "result": if errors.is_empty() { "ok" } else { "completed_with_errors" },
                "details": details,
                "errors": errors,
            }),
            &mut errors,
        );
        let (status, message) = if errors.is_empty() {
            (
                ReplyStatus::Ok,
                "аварийная остановка выполнена, блокировка активна",
            )
        } else {
            (
                ReplyStatus::Error,
                "аварийная остановка выполнена с ошибками, блокировка активна — проверьте отчёт",
            )
        };
        let mut data = details;
        data["errors"] = json!(errors);
        Reply::new(status, message)
            .with_data(data)
            .with_audit_head(self.audit.head())
    }

    /// Снятие блокировки (протокол §9).
    fn release(
        &mut self,
        command: &VerifiedCommand<GuardianAction>,
        reason: Option<Reason>,
        replay_saved: Result<(), String>,
    ) -> Reply {
        if self.record.state != Lock::Locked {
            return self.refuse(command, "аварийная блокировка не активна");
        }
        if let Err(e) = replay_saved {
            return self.refuse(command, &format!("{e} — снятие отклонено"));
        }
        let remaining = process::aurora_processes_remaining(self.config.aurora.user).unwrap_or(0);
        if remaining > 0 {
            return self.refuse(command, &format!("остались процессы aurora: {remaining}"));
        }

        let mut errors = Vec::new();
        self.audit_event(
            "release_started",
            json!({
                "initiator": command.key_id,
                "channel": "guardian-tcp",
                "command_id": command.command_id.to_string(),
                "reason": reason.as_ref().map(Reason::as_str),
                "lock": self.record,
            }),
            &mut errors,
        );
        if !errors.is_empty() {
            // Возобновление без аудита запрещено (безопасный отказ).
            return Reply::new(
                ReplyStatus::Error,
                "аварийный журнал недоступен — снятие блокировки отклонено",
            )
            .with_data(json!({ "errors": errors }));
        }

        let record = StateRecord {
            state: Lock::Running,
            since_unix: unix_now(),
            command_id: Some(command.command_id),
            key_id: Some(command.key_id.clone()),
            level: None,
            reason: reason.map(String::from),
        };
        if let Err(e) = self.store.save_state(&record) {
            errors.push(format!("состояние не сохранено: {e}"));
            self.audit_event(
                "release_failed",
                json!({ "command_id": command.command_id.to_string(), "errors": errors }),
                &mut errors,
            );
            return Reply::new(
                ReplyStatus::Error,
                "снятие блокировки не выполнено, блокировка активна",
            )
            .with_data(json!({ "errors": errors }))
            .with_audit_head(self.audit.head());
        }
        self.record = record;
        info!(command_id = %command.command_id, "аварийная блокировка снята владельцем");

        match self.spawn_aurora() {
            Ok(pid) => {
                self.audit_event(
                    "release_completed",
                    json!({ "command_id": command.command_id.to_string(), "aurora_pid": pid }),
                    &mut errors,
                );
                Reply::new(ReplyStatus::Ok, "блокировка снята, aurora запущена")
                    .with_data(json!({ "aurora_pid": pid, "errors": errors }))
                    .with_audit_head(self.audit.head())
            }
            Err(e) => {
                errors.push(format!("aurora не запустилась: {e}"));
                // Блокировка снята, но процесс не работает: guardian завершается, перезапуск выполнит
                // политика контейнера.
                self.pending_exit = Some(EXIT_INTERNAL);
                Reply::new(
                    ReplyStatus::Error,
                    "блокировка снята, но aurora не запустилась",
                )
                .with_data(json!({ "errors": errors }))
                .with_audit_head(self.audit.head())
            }
        }
    }

    /// Отклоняет команду, допустимую по подписи, но не по состоянию.
    fn refuse(&mut self, command: &VerifiedCommand<GuardianAction>, why: &str) -> Reply {
        let mut errors = Vec::new();
        self.audit_event(
            "command_rejected",
            json!({
                "initiator": command.key_id,
                "command_id": command.command_id.to_string(),
                "reason": why,
            }),
            &mut errors,
        );
        Reply::new(ReplyStatus::Rejected, format!("команда отклонена: {why}"))
            .with_data(json!({ "errors": errors }))
            .with_audit_head(self.audit.head())
    }

    fn spawn_aurora(&mut self) -> io::Result<Option<u32>> {
        let mut errors = Vec::new();
        match process::spawn(&self.config.aurora) {
            Ok(child) => {
                let pid = child.id();
                info!(?pid, "aurora запущена");
                self.audit_event("aurora_started", json!({ "aurora_pid": pid }), &mut errors);
                self.child = Some(child);
                Ok(pid)
            }
            Err(e) => {
                error!(error = %e, "не удалось запустить aurora");
                self.audit_event(
                    "aurora_spawn_failed",
                    json!({ "error": e.to_string() }),
                    &mut errors,
                );
                Err(e)
            }
        }
    }

    fn aurora_exited(&mut self, status: io::Result<ExitStatus>) -> u8 {
        self.child = None;
        let mut errors = Vec::new();
        let (description, code) = match status {
            Ok(status) => (
                process::describe_exit(status),
                status
                    .code()
                    .and_then(|c| u8::try_from(c).ok())
                    .unwrap_or(EXIT_INTERNAL),
            ),
            Err(e) => (format!("ошибка ожидания: {e}"), EXIT_INTERNAL),
        };
        warn!(exit = %description, "aurora завершилась, guardian завершается");
        self.audit_event("aurora_exited", json!({ "exit": description }), &mut errors);
        code
    }

    async fn shutdown(&mut self) -> u8 {
        info!("штатная остановка guardian");
        let mut errors = Vec::new();
        let stop = process::stop(self.child.take(), self.config.grace_period).await;
        self.audit_event("guardian_stopped", json!({ "stop": stop }), &mut errors);
        0
    }

    /// Добавляет запись в аварийный журнал; ошибка записи попадает в `errors` и в журнал процесса.
    fn audit_event(&mut self, event: &str, fields: serde_json::Value, errors: &mut Vec<String>) {
        let mut entry = match fields {
            serde_json::Value::Object(map) => map,
            _ => serde_json::Map::new(),
        };
        entry.insert("event".into(), event.into());
        entry.insert("event_id".into(), Uuid::now_v7().to_string().into());
        entry.insert("time_unix".into(), unix_now().into());
        entry.insert("source".into(), "guardian".into());
        entry.insert("node".into(), self.config.node.as_str().into());
        if let Err(e) = self.audit.append(serde_json::Value::Object(entry)) {
            error!(event, error = %e, "не удалось записать аварийный журнал");
            errors.push(format!("аварийный журнал: {e}"));
        }
    }
}

fn authenticated(command: &VerifiedCommand<GuardianAction>, reason: VerifyError) -> Rejected {
    Rejected {
        reason,
        authenticated_by: Some(command.key_id.clone()),
        command_id: Some(command.command_id),
    }
}

async fn wait_child(child: &mut Option<Child>) -> io::Result<ExitStatus> {
    match child {
        Some(child) => child.wait().await,
        None => std::future::pending().await,
    }
}
