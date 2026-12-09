//! Структурированное журналирование (`CODING_STANDARDS.md` §11).
//!
//! Уровень и формат задаются только конфигурацией: переменная `RUST_LOG` намеренно
//! не используется, чтобы уровень журналирования production менялся контролируемо.
//! Секреты в журналы не передаются: компоненты обязаны не включать их в поля событий.

use tracing_subscriber::EnvFilter;

use crate::config::{LogFormat, LoggingConfig};

/// Не удалось инициализировать журналирование.
#[derive(Debug, thiserror::Error)]
#[error("не удалось инициализировать журналирование: {0}")]
pub struct LoggingError(String);

/// Устанавливает глобальный обработчик журналов. Вызывается один раз за процесс.
pub fn init(config: &LoggingConfig) -> Result<(), LoggingError> {
    let filter = EnvFilter::new(config.level.as_str());
    let builder = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(true);

    let result = match config.format {
        LogFormat::Json => builder
            .json()
            .flatten_event(true)
            .with_current_span(true)
            .with_span_list(false)
            .with_ansi(false)
            .try_init(),
        LogFormat::Pretty => builder.with_ansi(true).try_init(),
    };
    result.map_err(|e| LoggingError(e.to_string()))
}
