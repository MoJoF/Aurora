//! Aurora Core — центральное ядро Авроры.
//!
//! Спецификация: `docs/02-architecture/CORE_ARCHITECTURE.md`.
//! Архитектура первой версии: модульный монолит + отдельный процесс аварийной
//! остановки (ADR-0005).
//!
//! Состояние: PHASE-01 — конфигурация, журналирование, категории ошибок,
//! интерфейс компонента, состояния системы, запуск и штатная остановка.
//! Реестр модулей, Event Bus, State Manager и др. — PHASE-02.

pub mod component;
pub mod config;
pub mod dependency;
pub mod error;
pub mod launcher;
pub mod lifecycle;
pub mod logging;

pub use component::{BoxFuture, Component, ComponentId, ComponentState};
pub use config::{CoreConfig, Environment};
pub use dependency::DependencyError;
pub use error::{ComponentError, CoreError, ErrorCategory};
pub use launcher::Launcher;
pub use lifecycle::SystemState;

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
