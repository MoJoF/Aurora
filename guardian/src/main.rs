//! Точка входа `aurora-guardian`.
//!
//! Использование:
//! - `aurora-guardian [--config <путь>]` — работа (путь также из `AURORA_GUARDIAN_CONFIG`);
//! - `aurora-guardian verify-audit <файл>` — проверка цепочки аварийного журнала.
//!
//! Коды выхода: 0 — штатно; 78 — ошибка конфигурации; 70 — внутренняя ошибка;
//! иначе — код выхода `aurora`, если она завершилась сама.

use std::path::PathBuf;
use std::process::ExitCode;

use aurora_guardian::audit;
use aurora_guardian::config::{Config, DEFAULT_CONFIG_PATH, ENV_VAR_CONFIG};
use aurora_guardian::controller::{EXIT_INTERNAL, Guardian};
use aurora_guardian::server;
use tokio::sync::mpsc;
use tracing::{error, info};

const EXIT_CONFIG: u8 = 78;
const USAGE: &str =
    "использование: aurora-guardian [--config <путь>] | aurora-guardian verify-audit <файл>";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["verify-audit", path] => verify_audit(&PathBuf::from(path)),
        [] => run(config_path(None)),
        ["--config", path] => run(config_path(Some(path))),
        _ => {
            eprintln!("{USAGE}");
            ExitCode::from(EXIT_CONFIG)
        }
    }
}

fn config_path(arg: Option<&str>) -> PathBuf {
    arg.map(PathBuf::from)
        .or_else(|| std::env::var_os(ENV_VAR_CONFIG).map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from(DEFAULT_CONFIG_PATH))
}

fn verify_audit(path: &std::path::Path) -> ExitCode {
    match audit::verify_file(path) {
        Ok(Some(head)) => {
            println!(
                "цепочка цела: записей {}, последний хеш {}",
                head.seq, head.hash
            );
            ExitCode::SUCCESS
        }
        Ok(None) => {
            println!("журнал пуст или отсутствует");
            ExitCode::SUCCESS
        }
        Err(e) => {
            println!("цепочка нарушена: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(path: PathBuf) -> ExitCode {
    tracing_subscriber::fmt()
        .json()
        .with_writer(std::io::stderr)
        .with_max_level(tracing::Level::INFO)
        .init();

    let config = match Config::load(&path) {
        Ok(config) => config,
        Err(e) => {
            error!(error = %e, "ошибка конфигурации");
            eprintln!("aurora-guardian: {e}");
            return ExitCode::from(EXIT_CONFIG);
        }
    };
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => {
            eprintln!("aurora-guardian: асинхронная среда: {e}");
            return ExitCode::from(EXIT_INTERNAL);
        }
    };
    ExitCode::from(runtime.block_on(async move {
        // Канал команд открывается до запуска aurora: без него aurora не работает.
        let listener = match tokio::net::TcpListener::bind(config.listen).await {
            Ok(listener) => listener,
            Err(e) => {
                error!(address = %config.listen, error = %e, "не удалось открыть канал команд");
                return EXIT_INTERNAL;
            }
        };
        info!(node = %config.node, address = %config.listen, "aurora-guardian запущен");
        // Приём аудита ядра открывается до запуска aurora (ADR-0012).
        if let Some(socket) = config.audit_socket.clone() {
            if let Err(e) = start_audit_server(&socket, &config.state_dir) {
                error!(socket = %socket.display(), error = %e, "не удалось открыть приём аудита ядра");
                return EXIT_INTERNAL;
            }
        }
        let guardian = match Guardian::start(config) {
            Ok(guardian) => guardian,
            Err(e) => {
                error!(error = %e, "guardian не запущен");
                return EXIT_INTERNAL;
            }
        };
        let (requests_tx, requests_rx) = mpsc::channel(16);
        tokio::spawn(server::serve(listener, requests_tx));
        guardian.run(requests_rx, shutdown_signal()).await
    }))
}

/// Открывает сокет и журнал аудита ядра.
#[cfg(unix)]
fn start_audit_server(
    socket: &std::path::Path,
    state_dir: &std::path::Path,
) -> std::io::Result<()> {
    use aurora_guardian::audit_server;
    // Каталог создаётся с правами 0700, как для состояния guardian.
    aurora_guardian::store::Store::open(state_dir)?;
    let journal = state_dir.join(audit_server::CORE_AUDIT_FILE);
    let (log, outcome) = audit::AuditLog::open(&journal, aurora_owner_auth::unix_now())?;
    if let audit::OpenOutcome::BrokenPreserved {
        error,
        preserved_as,
    } = outcome
    {
        error!(%error, preserved_as = %preserved_as.display(), "журнал аудита ядра нарушен, начат новый");
    }
    let listener = audit_server::bind(socket)?;
    tokio::spawn(audit_server::serve(
        listener,
        std::sync::Arc::new(std::sync::Mutex::new(log)),
    ));
    info!(socket = %socket.display(), "приём аудита ядра открыт");
    Ok(())
}

#[cfg(not(unix))]
fn start_audit_server(_: &std::path::Path, _: &std::path::Path) -> std::io::Result<()> {
    Err(std::io::Error::other(
        "приём аудита ядра поддерживается только на Unix",
    ))
}

/// Запрос штатной остановки: Ctrl+C, а на Unix также SIGTERM.
async fn shutdown_signal() {
    let ctrl_c = async {
        if let Err(e) = tokio::signal::ctrl_c().await {
            error!(error = %e, "не удалось ожидать Ctrl+C, выполняю остановку");
        }
    };
    #[cfg(unix)]
    let terminate = async {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut stream) => {
                stream.recv().await;
            }
            Err(e) => error!(error = %e, "не удалось ожидать SIGTERM, выполняю остановку"),
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        () = ctrl_c => info!("получен Ctrl+C"),
        () = terminate => info!("получен SIGTERM"),
    }
}
