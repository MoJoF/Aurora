//! Идентичность Авроры (`docs/03-identity-memory/IDENTITY_V1.md`, ADR-0015, ADR-0016).
//!
//! - [`key`] — ключ Авроры Ed25519 и формат его файла;
//! - [`event`] — подписанные события истории;
//! - [`verify`] — проверка целостности записи и истории, якорь доверия;
//! - [`chain`] — проверка цепочки подписанных событий других областей (личность, память);
//! - [`ops`] — создание, загрузка и смена ключа в базе (через `aurora-storage`).
//!
//! Идентичность не зависит от модели ИИ и экземпляра ядра: здесь нет ни того, ни другого.

pub mod chain;
pub mod event;
pub mod key;
pub mod ops;
pub mod verify;

pub use event::Reason;
pub use key::{IdentityPublicKey, IdentitySigningKey, KeyError, SignaturePurpose};
pub use ops::{IdentityError, OFFICIAL_NAME, create, load, rotate_key};
pub use verify::{HistoryHead, IntegrityError, KeyMismatch, VerifiedIdentity, verify};
