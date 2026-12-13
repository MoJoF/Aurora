//! Запуск адаптера: секреты, база, HTTP-сервер.

use std::sync::Arc;
use std::time::Duration;

use aurora_storage::Database;
use tokio::net::TcpListener;
use tracing::{info, warn};

use crate::api::{self, AppState};
use crate::auth::{Accounts, SessionPolicy};
use crate::core_client::CoreClient;
use crate::error::OpError;
use crate::secretbox::SecretBox;
use crate::settings::{Config, SECRET_CHANNEL_TOKEN, SECRET_DB_PASSWORD, SECRET_WEB_KEY};
use crate::static_ui::Ui;

/// Запускает адаптер и работает до штатной остановки.
///
/// # Errors
/// [`OpError`] — секрет не загружен, база недоступна, схема не совпадает, адрес не открыт.
pub async fn serve(config: &Config, env: impl Fn(&str) -> Option<String>) -> Result<(), OpError> {
    let token = aurora_secret::load(SECRET_CHANNEL_TOKEN, &env)?;
    let key_secret = aurora_secret::load(SECRET_WEB_KEY, &env)?;
    let key = SecretBox::from_secret(&key_secret)
        .map_err(|e| OpError::Config(format!("{SECRET_WEB_KEY}: {e}")))?;
    let db_password = aurora_secret::load(SECRET_DB_PASSWORD, &env)?;
    let db = Database::connect_with_retry(
        &config.database.connect_options(),
        db_password.expose(),
        config.database.connect_timeout(),
    )
    .await?;
    let schema_version = aurora_storage::schema::verify(&db).await?;
    info!(schema_version, "схема базы проверена");
    let core = CoreClient::new(
        config.core.url.clone(),
        token,
        Duration::from_secs(config.core.timeout_secs),
    )
    .map_err(|e| OpError::Internal(e.0))?;
    let policy: SessionPolicy = config.session.policy();
    let state = AppState {
        accounts: Arc::new(Accounts::new(db, key, policy)),
        core: Arc::new(core),
        config: Arc::new(config.clone()),
        ui: config
            .server
            .ui_dir
            .clone()
            .map(|dir| Arc::new(Ui::new(dir))),
    };
    if config.server.auth == crate::settings::AuthMode::None {
        warn!(
            "вход владельца отключён (server.auth = \"none\"): только локальная разработка, ADR-0027"
        );
    }
    let app = api::router(state);
    let listener = TcpListener::bind(config.server.listen)
        .await
        .map_err(|e| OpError::Internal(format!("адрес {} не открыт: {e}", config.server.listen)))?;
    info!(
        listen = %config.server.listen,
        public_origin = %config.server.public_origin,
        "адаптер веб-канала открыт"
    );
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .map_err(|e| OpError::Internal(format!("HTTP-сервер: {e}")))?;
    info!("адаптер веб-канала остановлен");
    Ok(())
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
                tracing::error!(error = %e, "SIGTERM недоступен, ожидаю Ctrl+C");
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
