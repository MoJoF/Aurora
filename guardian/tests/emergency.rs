//! Испытания протокола аварийной остановки (`EMERGENCY_STOP_PROTOCOL.md` §13).
//! Дочерний процесс — `/bin/sh`, поэтому испытания выполняются только на Unix (CI: ubuntu, контейнер).
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;
use std::time::Duration;

use aurora_guardian::audit;
use aurora_guardian::config::Config;
use aurora_guardian::controller::{AUDIT_FILE, Guardian};
use aurora_guardian::server;
use aurora_guardian::store::Lock;
use aurora_owner_auth::{
    CoreAction, Envelope, GuardianAction, KeyId, NodeId, OwnerSigningKey, Payload, Reason, Reply,
    ReplyStatus, StopLevel, unix_now,
};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::sync::mpsc;

const NODE: &str = "aurora-test";
/// `aurora`, которая работает, пока её не остановят, и игнорирует SIGTERM, если задано `IGNORE_TERM`.
const AURORA: &str = r#"if [ -n "$IGNORE_TERM" ]; then trap '' TERM; else trap 'exit 0' TERM; fi; while :; do sleep 0.05; done"#;

struct Setup {
    dir: tempfile::TempDir,
    owner: OwnerSigningKey,
}

impl Setup {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
            owner: OwnerSigningKey::generate(KeyId::new("owner").unwrap()).unwrap(),
        }
    }

    fn state_dir(&self) -> std::path::PathBuf {
        self.dir.path().join("state")
    }

    fn config_with(&self, script: &str, extra_env: &str) -> Config {
        let text = format!(
            r#"
node = "{NODE}"
listen = "127.0.0.1:0"
state_dir = "{state}"
grace_period_secs = 1

[aurora]
program = "/bin/sh"
args = ["-c", {script:?}]
env = {{ PATH = "/usr/bin:/bin" {extra_env} }}

[[owner_keys]]
id = "owner"
public_key = "{key}"
"#,
            state = self.state_dir().display(),
            key = self.owner.public_key().to_base64(),
        );
        Config::parse(&text, Path::new("guardian.toml")).unwrap()
    }

    fn config(&self) -> Config {
        self.config_with(AURORA, "")
    }

    fn start(&self) -> Guardian {
        Guardian::start(self.config()).unwrap()
    }

    fn command(&self, action: GuardianAction) -> Vec<u8> {
        signed(&self.owner, NODE, action)
    }

    fn audit_events(&self) -> Vec<String> {
        let path = self.state_dir().join(AUDIT_FILE);
        audit::verify_file(&path).expect("цепочка аварийного журнала нарушена");
        std::fs::read_to_string(path)
            .unwrap()
            .lines()
            .map(|line| {
                let value: serde_json::Value = serde_json::from_str(line).unwrap();
                value["entry"]["event"].as_str().unwrap().to_string()
            })
            .collect()
    }
}

fn signed<A: aurora_owner_auth::Action>(key: &OwnerSigningKey, node: &str, action: A) -> Vec<u8> {
    let payload = Payload::new(NodeId::new(node).unwrap(), action, unix_now(), 120);
    Envelope::sign(key, &payload)
        .unwrap()
        .to_line()
        .unwrap()
        .into_bytes()
}

fn stop() -> GuardianAction {
    GuardianAction::EmergencyStop {
        level: StopLevel::LEVEL_3,
        reason: Some(Reason::new("испытание").unwrap()),
    }
}

fn release() -> GuardianAction {
    GuardianAction::Release { reason: None }
}

fn process_alive(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/status"))
        .map(|s| {
            !s.lines()
                .any(|l| l.starts_with("State:") && l.contains('Z'))
        })
        .unwrap_or(false)
}

#[tokio::test]
async fn emergency_stop_locks_and_terminates_aurora() {
    let setup = Setup::new();
    let mut guardian = setup.start();
    let pid = guardian.aurora_pid().expect("aurora должна быть запущена");
    tokio::time::sleep(Duration::from_millis(200)).await;

    let reply = guardian.handle(&setup.command(stop())).await;
    assert_eq!(reply.status, ReplyStatus::Ok, "{reply:?}");
    assert_eq!(guardian.lock(), Lock::Locked);
    assert_eq!(guardian.aurora_pid(), None);
    assert!(!process_alive(pid));
    assert_eq!(reply.data["lock_persisted"], true);
    assert_eq!(reply.data["stop"]["forced"], false);
    let head = reply.audit_head.expect("ответ содержит голову журнала");
    let events = setup.audit_events();
    assert_eq!(head.seq, events.len() as u64);
    assert_eq!(
        events,
        [
            "guardian_started",
            "aurora_started",
            "emergency_stop_started",
            "emergency_stop_completed"
        ]
    );
}

#[tokio::test]
async fn aurora_ignoring_sigterm_is_killed() {
    let setup = Setup::new();
    let mut guardian = Guardian::start(setup.config_with(AURORA, ", IGNORE_TERM = \"1\"")).unwrap();
    let pid = guardian.aurora_pid().unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let reply = guardian.handle(&setup.command(stop())).await;
    assert_eq!(reply.status, ReplyStatus::Ok, "{reply:?}");
    assert_eq!(reply.data["stop"]["forced"], true);
    assert!(!process_alive(pid));
}

#[tokio::test]
async fn lock_survives_guardian_restart() {
    let setup = Setup::new();
    let mut guardian = setup.start();
    guardian.handle(&setup.command(stop())).await;
    drop(guardian);

    let guardian = setup.start();
    assert_eq!(guardian.lock(), Lock::Locked);
    assert_eq!(
        guardian.aurora_pid(),
        None,
        "aurora не должна запускаться при активной блокировке"
    );
}

#[tokio::test]
async fn release_restarts_aurora_only_by_signed_command() {
    let setup = Setup::new();
    let mut guardian = setup.start();
    guardian.handle(&setup.command(stop())).await;

    // Посторонний ключ и мусор не снимают блокировку.
    let intruder = OwnerSigningKey::generate(KeyId::new("owner").unwrap()).unwrap();
    for request in [
        signed(&intruder, NODE, release()),
        b"{}".to_vec(),
        b"release".to_vec(),
    ] {
        let reply = guardian.handle(&request).await;
        assert_eq!(reply.status, ReplyStatus::Rejected);
        assert_eq!(guardian.lock(), Lock::Locked);
    }
    // Команда ядру и команда другому узлу тоже.
    let core = signed(&setup.owner, NODE, CoreAction::SystemStatus);
    assert_eq!(guardian.handle(&core).await.status, ReplyStatus::Rejected);
    let other = signed(&setup.owner, "other-node", release());
    assert_eq!(guardian.handle(&other).await.status, ReplyStatus::Rejected);
    assert_eq!(guardian.lock(), Lock::Locked);

    let reply = guardian.handle(&setup.command(release())).await;
    assert_eq!(reply.status, ReplyStatus::Ok, "{reply:?}");
    assert_eq!(guardian.lock(), Lock::Running);
    let pid = guardian.aurora_pid().expect("aurora запущена после снятия");
    assert!(process_alive(pid));
    drop(guardian);
    assert_eq!(setup.start().lock(), Lock::Running);
}

#[tokio::test]
async fn unauthenticated_requests_do_not_reach_the_audit_log() {
    let setup = Setup::new();
    let mut guardian = setup.start();
    let before = setup.audit_events().len();
    let stranger = OwnerSigningKey::generate(KeyId::new("stranger").unwrap()).unwrap();
    for request in [signed(&stranger, NODE, stop()), b"garbage".to_vec()] {
        let reply = guardian.handle(&request).await;
        assert_eq!(reply.status, ReplyStatus::Rejected);
        assert!(reply.audit_head.is_none());
    }
    assert_eq!(setup.audit_events().len(), before);
    assert_eq!(guardian.lock(), Lock::Running);
}

#[tokio::test]
async fn replayed_command_is_rejected_even_after_restart() {
    let setup = Setup::new();
    let mut guardian = setup.start();
    let stop_cmd = setup.command(stop());
    guardian.handle(&stop_cmd).await;
    let release_cmd = setup.command(release());
    assert_eq!(guardian.handle(&release_cmd).await.status, ReplyStatus::Ok);
    assert_eq!(
        guardian.handle(&stop_cmd).await.status,
        ReplyStatus::Rejected
    );
    drop(guardian);

    let mut guardian = setup.start();
    guardian.handle(&setup.command(stop())).await;
    // Повтор старой команды снятия после перезапуска guardian не снимает блокировку.
    let reply = guardian.handle(&release_cmd).await;
    assert_eq!(reply.status, ReplyStatus::Rejected, "{reply:?}");
    assert_eq!(guardian.lock(), Lock::Locked);
    assert!(
        setup
            .audit_events()
            .contains(&"command_rejected".to_string())
    );
}

#[tokio::test]
async fn corrupt_replay_cache_rejects_commands_issued_before_start() {
    let setup = Setup::new();
    let mut guardian = setup.start();
    guardian.handle(&setup.command(stop())).await;
    let old_release = setup.command(release());
    drop(guardian);
    std::fs::write(setup.state_dir().join("replay.json"), b"garbage").unwrap();
    // Команда выдана в ту же секунду, что и запуск, — сдвигаем запуск на секунду позже.
    tokio::time::sleep(Duration::from_millis(1100)).await;

    let mut guardian = setup.start();
    assert_eq!(
        guardian.handle(&old_release).await.status,
        ReplyStatus::Rejected
    );
    assert_eq!(guardian.lock(), Lock::Locked);
    assert_eq!(
        guardian.handle(&setup.command(release())).await.status,
        ReplyStatus::Ok
    );
}

#[tokio::test]
async fn release_and_stop_respect_state() {
    let setup = Setup::new();
    let mut guardian = setup.start();
    // Снятие без блокировки отклоняется.
    assert_eq!(
        guardian.handle(&setup.command(release())).await.status,
        ReplyStatus::Rejected
    );
    assert_eq!(guardian.lock(), Lock::Running);
    // Повторная остановка безопасна.
    assert_eq!(
        guardian.handle(&setup.command(stop())).await.status,
        ReplyStatus::Ok
    );
    let again = guardian.handle(&setup.command(stop())).await;
    assert_eq!(again.status, ReplyStatus::Ok, "{again:?}");
    assert_eq!(again.data["stop"]["was_running"], false);
    // Состояние доступно владельцу.
    let status = guardian
        .handle(&setup.command(GuardianAction::Status))
        .await;
    assert_eq!(status.status, ReplyStatus::Ok);
    assert_eq!(status.data["state"]["state"], "locked");
    assert_eq!(status.data["state"]["level"], 3);
}

#[tokio::test]
async fn corrupt_state_file_fails_secure() {
    let setup = Setup::new();
    std::fs::create_dir_all(setup.state_dir()).unwrap();
    std::fs::write(setup.state_dir().join("state.json"), b"{broken").unwrap();
    let guardian = setup.start();
    assert_eq!(guardian.lock(), Lock::Locked);
    assert_eq!(guardian.aurora_pid(), None);
}

#[tokio::test]
async fn guardian_exits_with_aurora_exit_code() {
    let setup = Setup::new();
    let guardian = Guardian::start(setup.config_with("exit 3", "")).unwrap();
    let (_tx, rx) = mpsc::channel(1);
    let code = tokio::time::timeout(
        Duration::from_secs(10),
        guardian.run(rx, std::future::pending()),
    )
    .await
    .unwrap();
    assert_eq!(code, 3);
    assert_eq!(
        setup.audit_events().last().map(String::as_str),
        Some("aurora_exited")
    );
}

#[tokio::test]
async fn regular_shutdown_stops_aurora_without_locking() {
    let setup = Setup::new();
    let guardian = setup.start();
    let pid = guardian.aurora_pid().unwrap();
    let (_tx, rx) = mpsc::channel(1);
    let code = guardian
        .run(rx, tokio::time::sleep(Duration::from_millis(300)))
        .await;
    assert_eq!(code, 0);
    assert!(!process_alive(pid));
    assert_eq!(setup.start().lock(), Lock::Running);
}

async fn send_line(address: std::net::SocketAddr, line: &[u8]) -> Reply {
    let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
    stream.write_all(line).await.unwrap();
    stream.write_all(b"\n").await.unwrap();
    let mut response = String::new();
    BufReader::new(stream)
        .read_line(&mut response)
        .await
        .unwrap();
    serde_json::from_str(&response).unwrap()
}

#[tokio::test]
async fn commands_work_over_tcp() {
    let setup = Setup::new();
    let guardian = setup.start();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (tx, rx) = mpsc::channel(4);
    tokio::spawn(server::serve(listener, tx));
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    let run = tokio::spawn(guardian.run(rx, async {
        let _ = stop_rx.await;
    }));

    let reply = send_line(address, &setup.command(stop())).await;
    assert_eq!(reply.status, ReplyStatus::Ok, "{reply:?}");
    let reply = send_line(address, &setup.command(GuardianAction::Status)).await;
    assert_eq!(reply.data["state"]["state"], "locked");
    let oversized = vec![b'x'; aurora_owner_auth::MAX_REQUEST_BYTES + 10];
    let reply = send_line(address, &oversized).await;
    assert_eq!(reply.status, ReplyStatus::Rejected);

    stop_tx.send(()).unwrap();
    assert_eq!(run.await.unwrap(), 0);
}
