//! Слой хранения Авроры (`docs/08-infrastructure/STORAGE_V1.md`, ADR-0013, ADR-0014).
//!
//! - [`Database`] — Database Manager: пул соединений, повтор при недоступности, транзакции;
//! - [`schema`] — встроенные миграции и сверка версии схемы;
//! - [`system`] — Data Access Layer области `system`;
//! - [`identity`] — Data Access Layer области `identity` (байты истории; проверка — `aurora-identity`);
//! - [`personality`] — Data Access Layer области `personality` (байты истории; проверка и правила —
//!   `aurora-personality`);
//! - [`memory`] — Data Access Layer области `memory` (история, воспоминания, связи, поиск; проверка и
//!   правила — `aurora-memory`);
//! - [`knowledge`] — Data Access Layer области `knowledge` (история, сущности, утверждения, связи, опыт,
//!   поиск; проверка и правила — `aurora-knowledge`);
//! - [`intelligence`] — журнал обращений к моделям (без текста запросов и ответов);
//! - [`conversation`] — диалоги, сообщения и уведомления (пишет ядро);
//! - [`web`] — учётные данные владельца, сессии и подписки адаптера веб-канала (роль `aurora_web`);
//! - [`roles`] — роли базы и назначение паролей;
//! - [`StorageError`] — классификация ошибок хранения.
//!
//! Запросы только параметризованные: sqlx принимает как текст запроса лишь строковые константы, а
//! исключения (`AssertSqlSafe`) не содержат входных данных.

pub mod conversation;
pub mod database;
pub mod error;
pub mod identity;
pub mod intelligence;
pub mod knowledge;
pub mod memory;
pub mod personality;
pub mod roles;
pub mod schema;
pub mod system;
#[cfg(feature = "testing")]
pub mod testing;
pub mod web;

pub use database::{ConnectOptions, Database, Transaction};
pub use error::{SchemaError, StorageError};
pub use uuid::Uuid;
