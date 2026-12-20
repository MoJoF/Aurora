//! `aurora-backup` — резервное копирование, проверка и восстановление базы; миграции по команде владельца.
//!
//! Команды:
//! - `serve` — плановые копии по расписанию (роль `aurora_backup`);
//! - `create` — копия по команде владельца и её проверка;
//! - `verify <id>` — повторная проверка копии;
//! - `list` — копии по каталогу (JSON, по строке на копию);
//! - `check` — проверка целостности каталога, копий и схемы рабочей базы;
//! - `migrate` — миграции схемы с обязательной проверенной копией перед ними (администратор);
//! - `provision-roles` — пароли ролей `aurora_app`, `aurora_backup` и (если задан секрет) `aurora_web` (администратор);
//! - `restore <id>` — восстановление рабочей базы из проверенной копии (администратор).
//!
//! Коды выхода: 0 — успех, 1 — отказ или непройденная проверка, 2 — неверная команда,
//! 78 — параметры или секреты, 70 — прочие ошибки.

use std::process::ExitCode;

use aurora_backup::catalog::{BackupKind, Verification};
use aurora_backup::settings::Settings;
use aurora_backup::{Backup, OpError};
use tracing::error;

const USAGE: &str = "использование: aurora-backup <serve | create | verify <id> | list | check | migrate | provision-roles | restore <id>>";

fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .json()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_writer(std::io::stderr)
        .init();

    let args: Vec<String> = std::env::args().skip(1).collect();
    let command: Vec<&str> = args.iter().map(String::as_str).collect();
    if !matches!(
        command.as_slice(),
        ["serve" | "create" | "list" | "check" | "migrate" | "provision-roles"]
            | ["verify" | "restore", _]
    ) {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    }

    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => {
            error!(error = %e, "не удалось создать среду выполнения");
            return ExitCode::from(70);
        }
    };
    match runtime.block_on(run(&command)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            error!(error = %e, "команда не выполнена");
            eprintln!("aurora-backup: {e}");
            ExitCode::from(e.exit_code())
        }
    }
}

async fn run(command: &[&str]) -> Result<(), OpError> {
    let settings = Settings::from_env(|name| std::env::var(name).ok())?;
    let backup = Backup::new(settings);
    match command {
        ["serve"] => backup.serve(shutdown_signal()).await,
        ["create"] => match backup.create(BackupKind::Manual).await? {
            (id, Verification::Verified) => {
                println!("{id}");
                Ok(())
            }
            (id, other) => Err(OpError::CheckFailed(format!("копия {id}: {other:?}"))),
        },
        ["verify", id] => match backup.verify(id).await? {
            Verification::Verified => Ok(()),
            other => Err(OpError::CheckFailed(format!("копия {id}: {other:?}"))),
        },
        ["list"] => {
            for copy in backup.list().await? {
                let verification = match &copy.verification {
                    Verification::Unverified => "unverified".to_owned(),
                    Verification::Verified => "verified".to_owned(),
                    Verification::Failed(reason) => format!("failed: {reason}"),
                };
                println!(
                    "{}",
                    serde_json::json!({
                        "backup_id": copy.id,
                        "kind": copy.kind,
                        "created_unix": copy.created_unix,
                        "size_bytes": copy.size_bytes,
                        "schema_version": copy.schema_version,
                        "aurora_id": copy.identity.as_ref().map(|m| m.aurora_id),
                        "identity_head_seq": copy.identity.as_ref().map(|m| m.head_seq),
                        "profile_version": copy.personality.as_ref().map(|m| m.head_seq),
                        "memory_events": copy.memory.as_ref().map(|m| m.head_seq),
                        "verification": verification,
                        "deleted": copy.deleted,
                    })
                );
            }
            Ok(())
        }
        ["check"] => backup.check().await,
        ["migrate"] => {
            let versions = backup.migrate().await?;
            println!("{}", serde_json::json!({ "applied": versions }));
            Ok(())
        }
        ["provision-roles"] => backup.provision_roles().await,
        ["restore", id] => {
            let previous = backup.restore(id).await?;
            println!(
                "{}",
                serde_json::json!({ "restored": id, "previous_kept_as": previous })
            );
            Ok(())
        }
        _ => unreachable!("команда проверена в main"),
    }
}

/// SIGTERM (`docker stop`) или Ctrl+C.
async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut term) => {
                tokio::select! {
                    _ = term.recv() => {}
                    _ = tokio::signal::ctrl_c() => {}
                }
            }
            Err(e) => {
                error!(error = %e, "SIGTERM недоступен, ожидаю Ctrl+C");
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
