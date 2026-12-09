//! Запуск и остановка процесса `aurora` (`EMERGENCY_STOP_PROTOCOL.md` §7 этап 5, §8).

use std::io;
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use serde::Serialize;
use tokio::process::{Child, Command};

use crate::config::AuroraLaunch;

/// Наибольшее число проходов зачистки.
#[cfg(target_os = "linux")]
const MAX_SWEEP_PASSES: u32 = 50;

/// Запускает `aurora` с явным окружением, без стандартного ввода, в собственной группе процессов
/// и (если задано) под отдельным пользователем ОС.
///
/// # Errors
/// Ошибка запуска процесса.
pub fn spawn(launch: &AuroraLaunch) -> io::Result<Child> {
    let mut command = Command::new(&launch.program);
    command
        .args(&launch.args)
        .env_clear()
        .envs(&launch.env)
        .stdin(Stdio::null())
        .kill_on_drop(true);
    #[cfg(unix)]
    {
        command.process_group(0);
        if let Some((uid, gid)) = launch.user {
            command.uid(uid).gid(gid);
        }
    }
    command.spawn()
}

/// Итог остановки процесса.
#[derive(Debug, Clone, Default, Serialize)]
pub struct StopReport {
    /// Был ли процесс запущен.
    pub was_running: bool,
    pub pid: Option<u32>,
    /// Пришлось ли применить принудительное завершение.
    pub forced: bool,
    /// Код выхода или описание сигнала.
    pub exit: Option<String>,
    /// Ошибки при остановке.
    pub errors: Vec<String>,
}

/// Описывает статус завершения.
#[must_use]
pub fn describe_exit(status: ExitStatus) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt as _;
        if let Some(signal) = status.signal() {
            return format!("сигнал {signal}");
        }
    }
    status
        .code()
        .map_or_else(|| "неизвестно".to_string(), |code| format!("код {code}"))
}

/// Останавливает процесс: запрос штатной остановки, ожидание `grace`, затем принудительное завершение
/// всей его группы процессов.
pub async fn stop(child: Option<Child>, grace: Duration) -> StopReport {
    let Some(mut child) = child else {
        return StopReport::default();
    };
    let mut report = StopReport {
        was_running: true,
        pid: child.id(),
        ..StopReport::default()
    };
    if let Ok(Some(status)) = child.try_wait() {
        report.exit = Some(describe_exit(status));
        return report;
    }
    if let Err(e) = request_termination(&mut child) {
        report.errors.push(format!("запрос остановки: {e}"));
    }
    match tokio::time::timeout(grace, child.wait()).await {
        Ok(Ok(status)) => report.exit = Some(describe_exit(status)),
        Ok(Err(e)) => report.errors.push(format!("ожидание: {e}")),
        Err(_) => {
            report.forced = true;
            force_kill(&mut child, &mut report.errors);
            match child.wait().await {
                Ok(status) => report.exit = Some(describe_exit(status)),
                Err(e) => report.errors.push(format!("ожидание после SIGKILL: {e}")),
            }
        }
    }
    // Процессы, оставшиеся в группе (дочерние `aurora`), завершаются в любом случае.
    kill_group(report.pid, &mut report.errors);
    report
}

/// `SIGTERM` на Unix; на других ОС штатного сигнала нет — сразу принудительное завершение.
fn request_termination(child: &mut Child) -> io::Result<()> {
    #[cfg(unix)]
    {
        use rustix::process::{Pid, Signal, kill_process};
        let pid = child
            .id()
            .and_then(|id| i32::try_from(id).ok())
            .and_then(Pid::from_raw)
            .ok_or_else(|| io::Error::other("нет идентификатора процесса"))?;
        kill_process(pid, Signal::TERM).map_err(io::Error::from)
    }
    #[cfg(not(unix))]
    {
        child.start_kill()
    }
}

fn force_kill(child: &mut Child, errors: &mut Vec<String>) {
    if let Err(e) = child.start_kill() {
        errors.push(format!("принудительное завершение: {e}"));
    }
}

/// `SIGKILL` всей группе процессов `aurora` (группа создаётся при запуске, её id равен pid).
fn kill_group(pid: Option<u32>, errors: &mut Vec<String>) {
    #[cfg(unix)]
    {
        use rustix::process::{Pid, Signal, kill_process_group};
        let Some(pid) = pid
            .and_then(|id| i32::try_from(id).ok())
            .and_then(Pid::from_raw)
        else {
            return;
        };
        match kill_process_group(pid, Signal::KILL) {
            Ok(()) => {}
            Err(e) if e == rustix::io::Errno::SRCH => {}
            Err(e) => errors.push(format!("завершение группы процессов: {e}")),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (pid, errors);
    }
}

/// Итог зачистки процессов пользователя `aurora`.
#[derive(Debug, Clone, Default, Serialize)]
pub struct SweepReport {
    /// Выполнялась ли зачистка (только если `aurora` запускается под отдельным пользователем).
    pub performed: bool,
    pub killed: u32,
    pub passes: u32,
    /// Сколько процессов осталось после последнего прохода (должно быть 0).
    pub remaining: u32,
    pub errors: Vec<String>,
}

/// Завершает все процессы пользователя `uid`, включая отделившиеся от группы (`setsid`).
/// Свой собственный uid никогда не зачищается.
#[must_use]
pub fn sweep(user: Option<(u32, u32)>) -> SweepReport {
    let mut report = SweepReport::default();
    let Some((uid, _)) = user else {
        return report;
    };
    sweep_uid(uid, &mut report);
    report
}

#[cfg(target_os = "linux")]
fn sweep_uid(uid: u32, report: &mut SweepReport) {
    use rustix::process::{Pid, Signal, getuid, kill_process};
    if getuid().as_raw() == uid {
        report
            .errors
            .push("зачистка собственного пользователя запрещена".into());
        return;
    }
    report.performed = true;
    for _ in 0..MAX_SWEEP_PASSES {
        let pids = match processes_of(uid) {
            Ok(pids) => pids,
            Err(e) => {
                report.errors.push(format!("чтение /proc: {e}"));
                return;
            }
        };
        report.remaining = u32::try_from(pids.len()).unwrap_or(u32::MAX);
        if pids.is_empty() {
            return;
        }
        report.passes += 1;
        for pid in pids {
            match Pid::from_raw(pid).map(|p| kill_process(p, Signal::KILL)) {
                Some(Ok(())) => report.killed += 1,
                Some(Err(e)) if e == rustix::io::Errno::SRCH => {}
                Some(Err(e)) => report.errors.push(format!("SIGKILL {pid}: {e}")),
                None => {}
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    report.remaining =
        processes_of(uid).map_or(u32::MAX, |p| u32::try_from(p.len()).unwrap_or(u32::MAX));
}

#[cfg(not(target_os = "linux"))]
fn sweep_uid(_uid: u32, report: &mut SweepReport) {
    report
        .errors
        .push("зачистка по пользователю поддерживается только в Linux".into());
}

/// Процессы, реальный или действующий uid которых равен `uid`. Завершившиеся («зомби») не учитываются:
/// они уже не выполняются, их соберёт init.
#[cfg(target_os = "linux")]
pub fn processes_of(uid: u32) -> io::Result<Vec<i32>> {
    let mut pids = Vec::new();
    for entry in std::fs::read_dir("/proc")? {
        let entry = entry?;
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|n| n.parse::<i32>().ok())
        else {
            continue;
        };
        // Процесс мог завершиться между чтением каталога и файла — это не ошибка.
        let Ok(status) = std::fs::read_to_string(entry.path().join("status")) else {
            continue;
        };
        let zombie = status
            .lines()
            .any(|l| l.starts_with("State:") && l.contains('Z'));
        let owned = status
            .lines()
            .find_map(|l| l.strip_prefix("Uid:"))
            .is_some_and(|ids| {
                ids.split_whitespace()
                    .take(2)
                    .any(|id| id.parse::<u32>().ok() == Some(uid))
            });
        if owned && !zombie {
            pids.push(pid);
        }
    }
    Ok(pids)
}

/// Есть ли работающие процессы пользователя `aurora` (проверка перед снятием блокировки, протокол §9).
#[must_use]
pub fn aurora_processes_remaining(user: Option<(u32, u32)>) -> Option<usize> {
    #[cfg(target_os = "linux")]
    {
        user.map(|(uid, _)| processes_of(uid).map_or(usize::MAX, |p| p.len()))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = user;
        None
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    fn shell(script: &str) -> AuroraLaunch {
        AuroraLaunch {
            program: PathBuf::from("/bin/sh"),
            args: vec!["-c".into(), script.into()],
            env: BTreeMap::from([("PATH".into(), "/usr/bin:/bin".into())]),
            user: None,
        }
    }

    #[tokio::test]
    async fn cooperative_process_stops_on_sigterm() {
        let child = spawn(&shell("trap 'exit 0' TERM; while :; do sleep 0.05; done")).unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        let report = stop(Some(child), Duration::from_secs(5)).await;
        assert!(report.was_running);
        assert!(!report.forced, "{report:?}");
        assert_eq!(report.exit.as_deref(), Some("код 0"));
    }

    #[tokio::test]
    async fn process_ignoring_sigterm_is_killed() {
        let child = spawn(&shell("trap '' TERM; while :; do sleep 0.05; done")).unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        let report = stop(Some(child), Duration::from_millis(300)).await;
        assert!(report.forced, "{report:?}");
        assert_eq!(report.exit.as_deref(), Some("сигнал 9"));
    }

    #[tokio::test]
    async fn group_members_are_killed_with_the_process() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("child.pid");
        // Фоновый потомок в той же группе, игнорирующий SIGTERM.
        let script = format!(
            "sh -c 'trap \"\" TERM; echo $$ > {}; while :; do sleep 0.05; done' & wait",
            marker.display()
        );
        let child = spawn(&shell(&script)).unwrap();
        let mut pid = None;
        for _ in 0..100 {
            if let Ok(text) = std::fs::read_to_string(&marker) {
                pid = text.trim().parse::<i32>().ok();
                if pid.is_some() {
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let pid = pid.expect("потомок не запустился");
        stop(Some(child), Duration::from_millis(300)).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        let alive = std::fs::read_to_string(format!("/proc/{pid}/status"))
            .map(|s| {
                !s.lines()
                    .any(|l| l.starts_with("State:") && l.contains('Z'))
            })
            .unwrap_or(false);
        assert!(!alive, "потомок {pid} пережил остановку группы");
    }

    #[tokio::test]
    async fn environment_is_explicit() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("env.txt");
        let mut launch = shell(&format!("env > {}", out.display()));
        launch.env.insert("AURORA_ENV".into(), "test".into());
        let mut child = spawn(&launch).unwrap();
        child.wait().await.unwrap();
        let env = std::fs::read_to_string(&out).unwrap();
        assert!(env.contains("AURORA_ENV=test"));
        assert!(!env.contains("HOME="), "{env}");
    }

    #[test]
    fn sweep_without_user_does_nothing_and_never_targets_own_uid() {
        assert!(!sweep(None).performed);
        let own = rustix::process::getuid().as_raw();
        let report = sweep(Some((own, own)));
        assert!(!report.performed);
        assert!(!report.errors.is_empty());
    }
}
