//! Личность Авроры (`docs/03-identity-memory/PERSONALITY_V1.md`, ADR-0017, ADR-0018).
//!
//! - [`model`] — элементы личности, профиль, начальный профиль владельца;
//! - [`event`] — подписанные события истории изменений;
//! - [`rules`] — правила изменения (кто и что может менять, постепенность);
//! - [`verify`] — проверка истории и сборка профиля из неё;
//! - [`ops`] — загрузка, создание и изменение в базе (через `aurora-storage`).
//!
//! Личность не зависит от модели ИИ и от системного промпта: она хранится здесь как структурированные данные,
//! а модель получает лишь её описание для конкретной операции (с PHASE-09).

pub mod event;
pub mod model;
pub mod ops;
pub mod rules;
pub mod verify;

pub use event::{Change, Initiator};
pub use model::{Element, ElementKey, INITIAL_PROFILE, InitialProfile, Kind, Level, Profile};
pub use ops::{Loaded, PersonalityError, change, create, load};
pub use rules::RuleViolation;
pub use verify::{IntegrityError, VerifiedPersonality, verify};
