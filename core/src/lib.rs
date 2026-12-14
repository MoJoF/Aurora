//! Aurora Core — центральное ядро Авроры.
//!
//! Спецификация: `docs/02-architecture/CORE_ARCHITECTURE.md`.
//! Архитектура первой версии: модульный монолит + отдельный процесс аварийной
//! остановки (ADR-0005).
//!
//! Состояние: PHASE-01 — конфигурация, журналирование, ошибки, запуск и остановка;
//! PHASE-02 — зависимости, манифест, Event Bus, снимок состояния, наблюдение и восстановление;
//! PHASE-03 — авторизация защищённых операций и аудит (`security`);
//! PHASE-11 — знания и опыт (`knowledge`, `knowledge_admin`, `experience_admin`).

pub mod activity;
pub mod admin;
pub mod ai;
pub mod ai_admin;
pub mod communication;
pub mod component;
pub mod config;
pub mod continuity;
pub mod continuity_admin;
pub mod dependency;
pub mod error;
pub mod error_handler;
pub mod event;
pub mod experience_admin;
pub mod identity;
pub mod identity_admin;
pub mod knowledge;
pub mod knowledge_admin;
pub mod launcher;
pub mod lifecycle;
pub mod logging;
pub mod manifest;
pub mod memory;
pub mod memory_admin;
pub mod personality;
pub mod personality_admin;
pub use aurora_secret as secret;
pub mod security;
pub mod state;
pub mod storage;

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
pub use launcher::{
    ComponentControl, ControlCommand, ControlError, ControlHandle, Launcher, LauncherSettings,
};
pub use lifecycle::SystemState;
pub use manifest::{ComponentManifest, ManifestError, Version};
pub use security::{
    AccessContext, Authorized, Channel, Decision, Denied, PermissionManager, Protected, Subject,
};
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
