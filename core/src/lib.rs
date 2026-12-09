//! Aurora Core — центральное ядро Авроры.
//!
//! Спецификация: `docs/02-architecture/CORE_ARCHITECTURE.md`.
//! Состояние: PHASE-00 — каркас сборки. Компоненты ядра (Bootstrap, Lifecycle,
//! Module Registry, Event Bus и др.) реализуются в PHASE-01/PHASE-02.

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
