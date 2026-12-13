//! `aurora-web` — адаптер веб-канала: вход владельца, сессии, публичный API и страница чата.
//!
//! Отдельный процесс (`COMMUNICATION_V1.md` §2, ADR-0025): он разбирает запросы из интернета, но не имеет ни
//! ключа Авроры, ни ключа модели, ни доступа к данным Авроры. Диалоги и ответы — через внутренний API ядра.
//!
//! Команды:
//! - `serve` — HTTP-сервер адаптера;
//! - `owner init` — пароль и секрет TOTP (вход разрешён после первого кода);
//! - `owner reset` — новые пароль и секрет, все сессии завершаются;
//! - `sessions list` — действующие сессии;
//! - `sessions revoke-all` — «выйти на всех устройствах»;
//! - `keygen` — ключ шифрования секрета TOTP `AURORA_WEB_KEY`.
//!
//! Коды выхода: 0 — успех, 2 — неверная команда, 78 — параметры и секреты, 70 — прочие ошибки.

use std::path::PathBuf;
use std::process::ExitCode;

use tracing::error;

use aurora_web::admin;
use aurora_web::server;
use aurora_web::settings::{
    Config, DEFAULT_CONFIG_DIR, ENV_CONFIG_DIR, ENV_ENVIRONMENT, ENV_PUBLIC_ORIGIN, LogFormat,
};

const USAGE: &str = "использование: aurora-web <serve | owner init | owner reset | sessions list | sessions revoke-all | keygen | vapid keygen>";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let command: Vec<&str> = args.iter().map(String::as_str).collect();
    if !matches!(
        command.as_slice(),
        ["serve"]
            | ["owner", "init" | "reset"]
            | ["sessions", "list" | "revoke-all"]
            | ["keygen"]
            | ["vapid", "keygen"]
    ) {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    }
    let environment = std::env::var(ENV_ENVIRONMENT).ok();
    let config_dir = std::env::var(ENV_CONFIG_DIR)
        .map_or_else(|_| PathBuf::from(DEFAULT_CONFIG_DIR), PathBuf::from);
    let config = match Config::load(environment.as_deref(), &config_dir).and_then(|config| {
        config.with_public_origin(std::env::var(ENV_PUBLIC_ORIGIN).ok().as_deref())
    }) {
        Ok(config) => config,
        Err(error) => {
            eprintln!("aurora-web: {error}");
            return ExitCode::from(error.exit_code());
        }
    };
    init_logging(&config);
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => {
            error!(error = %e, "не удалось создать среду выполнения");
            return ExitCode::from(70);
        }
    };
    match runtime.block_on(run(&command, &config)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            error!(error = %error, "команда не выполнена");
            eprintln!("aurora-web: {error}");
            ExitCode::from(error.exit_code())
        }
    }
}

async fn run(command: &[&str], config: &Config) -> Result<(), aurora_web::error::OpError> {
    let env = |name: &str| std::env::var(name).ok();
    match command {
        ["serve"] => server::serve(config, env).await,
        ["owner", "init"] => admin::owner(config, false, env).await,
        ["owner", "reset"] => admin::owner(config, true, env).await,
        ["sessions", "list"] => admin::sessions_list(config, env).await,
        ["sessions", "revoke-all"] => admin::sessions_revoke_all(config, env).await,
        ["keygen"] => admin::keygen(),
        ["vapid", "keygen"] => admin::vapid_keygen(),
        _ => unreachable!("команда проверена в main"),
    }
}

fn init_logging(config: &Config) {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(config.logging.level.as_str()));
    let builder = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr);
    match config.logging.format {
        LogFormat::Json => {
            builder.json().init();
        }
        LogFormat::Pretty => {
            builder.init();
        }
    }
}
