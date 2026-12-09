//! Aurora Core — центральное ядро Авроры.
//!
//! Спецификация: `docs/02-architecture/CORE_ARCHITECTURE.md`.
//! Архитектура первой версии: модульный монолит + отдельный процесс аварийной
//! остановки (ADR-0005).
//!
//! Состояние: PHASE-01 — конфигурация, журналирование, категории ошибок,
//! интерфейс компонента, состояния системы, запуск и штатная остановка.
//! PHASE-02 (в работе) — манифест компонента, проверка зависимостей, Event Bus,
//! State Manager. Health Monitor, Error Handler — ещё не реализованы.

pub mod component;
pub mod config;
pub mod dependency;
pub mod error;
pub mod error_handler;
pub mod event;
pub mod launcher;
pub mod lifecycle;
pub mod logging;
pub mod manifest;
pub mod state;

pub use component::Health;
pub use component::{BoxFuture, Component, ComponentContext, ComponentId, ComponentState};
pub use config::{CoreConfig, Environment};
pub use dependency::DependencyError;
pub use error::{ComponentError, CoreError, ErrorCategory};
pub use error_handler::{Recovery, RestartPolicy};
pub use event::{
    CorrelationId, Event, EventError, EventFilter, EventId, EventPublisher, EventType, NewEvent,
    RecvError, Severity, Subscription,
};
pub use launcher::{ControlCommand, ControlError, ControlHandle, Launcher, LauncherSettings};
pub use lifecycle::SystemState;
pub use manifest::{ComponentManifest, ManifestError, Version};
pub use state::{ComponentStatus, StateView, SystemSnapshot};

/// Версия сборки ядра (из `Cargo.toml` workspace).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Имя компонента для журналов и аудита.
pub const COMPONENT_NAME: &str = "aurora-core";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_is_semver_like() {
        let parts: Vec<&str> = VERSION.split('.').collect();
        assert_eq!(parts.len(), 3, "версия должна иметь вид MAJOR.MINOR.PATCH");
        assert!(parts.iter().all(|p| p.parse::<u64>().is_ok()));
    }
}
