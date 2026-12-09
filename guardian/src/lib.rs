//! `aurora-guardian` — независимый аварийный контроллер Авроры (ADR-0005, ADR-0011,
//! `docs/07-security/EMERGENCY_STOP_PROTOCOL.md`).
//!
//! Guardian — процесс-родитель `aurora`. Он хранит аварийное состояние вне Авроры, принимает подписанные
//! команды владельца, останавливает `aurora` и не даёт ей запуститься, пока владелец не снимет блокировку.
//! Не зависит от `aurora-core`, моделей и памяти.

/// Журнал с цепочкой хешей (общий крейт).
pub use aurora_audit_chain as audit;
#[cfg(unix)]
pub mod audit_server;
pub mod config;
pub mod controller;
pub mod process;
pub mod server;
pub mod store;
