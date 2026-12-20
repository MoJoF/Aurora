//! Знания и опыт Авроры (`docs/03-identity-memory/KNOWLEDGE_V1.md`, ADR-0031, ADR-0032).
//!
//! - [`model`] — сущности, утверждения, связи, опыт и их содержание;
//! - [`event`] — подписанные события истории знаний;
//! - [`rules`] — состояние, правила изменения, противоречия;
//! - [`verify`] — полная проверка истории и совпадения таблиц с ней;
//! - [`ops`] — запись, поиск и загрузка в базе (через `aurora-storage`);
//! - [`convert`] — преобразование строк базы.
//!
//! Знания принадлежат Авроре, а не языковой модели: крейт не зависит от модели.

pub mod convert;
pub mod event;
pub mod model;
pub mod ops;
pub mod rules;
pub mod verify;

pub use aurora_memory::{Basis, Key, Sensitivity, Source};
pub use event::{Change, Initiator, Payload};
pub use model::{
    Claim, ClaimContent, ClaimMeta, ClaimStatus, ClaimTarget, Entity, EntityContent, EntityKind,
    EntityMeta, EntityStatus, Experience, ExperienceContent, ExperienceMeta, ExperienceStatus,
    NewClaim, NewEntity, NewExperience, NewRelation, Outcome, Relation, RelationType,
};
pub use ops::{
    Action, Fact, KnowledgeError, Loaded, Subject, Written, add_claim, add_entity, add_experience,
    add_relation, applicable_experience, current_state, entity_with_details, facts, lifecycle,
    load, search_claims, search_entities, search_experiences,
};
pub use rules::{Conflict, ConflictCause, RuleViolation, State, StoredRelation};
pub use verify::{IntegrityError, VerifiedKnowledge, verify};
