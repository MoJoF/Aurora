//! Точка входа процесса `aurora`.
//!
//! Последовательность: окружение (`AURORA_ENV`) → конфигурация → журналирование →
//! асинхронная среда → запуск компонентов → ожидание сигнала остановки → штатная остановка.
//!
//! Коды выхода: 0 — штатное завершение, 78 — ошибка конфигурации, 70 — прочие ошибки.

use std::path::PathBuf;
use std::process::ExitCode;

use aurora_core::config::{self, DEFAULT_CONFIG_DIR, ENV_VAR_CONFIG_DIR, ENV_VAR_ENVIRONMENT};
use aurora_core::{COMPONENT_NAME, CoreError, Environment, Launcher, VERSION, logging};
use tracing::{error, info};

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            // Журналирование могло не успеть инициализироваться — дублируем в stderr.
            eprintln!("{COMPONENT_NAME}: {e}");
            ExitCode::from(e.exit_code())
        }
    }
}

fn run() -> Result<(), CoreError> {
    let environment =
        Environment::from_env_value(std::env::var(ENV_VAR_ENVIRONMENT).ok().as_deref())?;
    let config_dir = std::env::var_os(ENV_VAR_CONFIG_DIR)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_CONFIG_DIR));
    let config = config::load_from_dir(&config_dir, environment)?;

    logging::init(&config.logging)?;
    info!(
        version = VERSION,
        environment = %environment,
        config = %config::config_path(&config_dir, environment).display(),
        "запуск {COMPONENT_NAME}"
    );

    // Однопоточная среда: минимум памяти для слабого VPS (ADR-0002).
    // Работа ядра — ввод-вывод и координация, а не вычисления.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(CoreError::Runtime)?;

    let result = runtime.block_on(async {
        let mut launcher = Launcher::new(
            config.shutdown.component_timeout(),
            config.event_bus.capacity,
        );
        // Компоненты подсистем добавляются здесь по мере их реализации (PHASE-02+).
        launcher.run(shutdown_signal()).await
    });

    if let Err(e) = &result {
        error!(error = %e, error_code = e.category().code(), "{COMPONENT_NAME} завершился с ошибкой");
    }
    result
}

/// Ожидает запроса штатной остановки: Ctrl+C, а на Unix также SIGTERM (`docker stop`, systemd).
///
/// Если обработчик сигнала установить не удалось, процесс нельзя будет штатно
/// остановить — поэтому такая ошибка трактуется как запрос остановки.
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
