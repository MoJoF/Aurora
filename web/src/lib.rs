//! Адаптер веб-канала Авроры (`docs/05-world-interaction/COMMUNICATION_V1.md` §2, §7–8; ADR-0025).
//!
//! Отдельный процесс: разбирает запросы из интернета, но не имеет ни ключа Авроры, ни ключа модели, ни
//! доступа к данным Авроры. Вход владельца (пароль и TOTP), сессии и публичный API — здесь; всё, что
//! касается Авроры, адаптер делает через внутренний API ядра с токеном канала.
//!
//! - [`settings`] — конфигурация окружения (`configs/web/<окружение>.toml`);
//! - [`auth`] — учётные данные владельца, вход, блокировка и сессии;
//! - [`password`] — Argon2id; [`totp`] — коды RFC 6238; [`secretbox`] — шифрование секрета TOTP;
//! - [`cookie`] — cookie сессии и её хеш;
//! - [`core_client`] — клиент внутреннего API ядра;
//! - [`api`] — публичный API и защита запросов; [`static_ui`] — файлы страницы;
//! - [`server`] — запуск; [`admin`] — команды владельца на сервере.
//!
//! Команды: `serve`, `owner init`, `owner reset`, `sessions list`, `sessions revoke-all`, `keygen`.

pub mod admin;
pub mod api;
pub mod auth;
pub mod cookie;
pub mod core_client;
pub mod error;
pub mod password;
pub mod push;
pub mod push_worker;
pub mod secretbox;
pub mod server;
pub mod settings;
pub mod static_ui;
pub mod time;
pub mod totp;

/// Версия программы.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
