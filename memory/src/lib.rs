//! Память Авроры (`docs/03-identity-memory/MEMORY_V1.md`, ADR-0019, ADR-0020).
//!
//! - [`model`] — воспоминания, содержание, сведения о записи, связи;
//! - [`event`] — подписанные события истории памяти;
//! - [`rules`] — состояние памяти, правила изменения, противоречия;
//! - [`verify`] — полная проверка истории и совпадения таблиц с ней;
//! - [`ops`] — запись, поиск и загрузка в базе (через `aurora-storage`);
//! - [`working`] — рабочая память и сборка контекста;
//! - [`time`] — время в формате владельца.
//!
//! Память принадлежит Авроре, а не языковой модели: здесь нет ни модели, ни зависимостей от неё.

pub mod convert;
pub mod event;
pub mod model;
pub mod ops;
pub mod rules;
pub mod time;
pub mod verify;
pub mod working;

pub use event::{Change, Initiator, Payload};
pub use model::{
    Basis, Content, Key, Kind, Link, LinkType, Memory, NewMemory, RecordMeta, Sensitivity, Source,
    Status,
};
pub use ops::{
    Lifecycle, Loaded, MemoryError, Written, current_state, lifecycle, link, load, remember, search,
};
pub use rules::{Conflict, ConflictCause, RuleViolation, State};
pub use verify::{IntegrityError, VerifiedMemory, verify};
pub use working::{Context, ItemKind, WorkingItem, WorkingMemory, assemble_context};
