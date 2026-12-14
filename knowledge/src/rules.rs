//! Состояние знаний и опыта, правила их изменения и противоречия (`KNOWLEDGE_V1.md` §6–7).
//!
//! Одни и те же правила применяются при записи и при повторной проверке истории (`crate::verify`).

use std::collections::{BTreeMap, BTreeSet, HashMap};

use aurora_identity::Reason;
use aurora_memory::Key;
use uuid::Uuid;

use crate::event::{Change, Initiator};
use crate::model::{
    Claim, ClaimContent, ClaimStatus, ClaimTarget, Entity, EntityContent, EntityStatus, Experience,
    ExperienceContent, ExperienceStatus, Relation, RelationType,
};

/// Нарушение правила.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RuleViolation {
    #[error("требуется основание")]
    ReasonRequired,
    #[error("недопустимая запись: {0}")]
    Invalid(String),
    #[error("хеш содержания не совпадает со сведениями о записи")]
    ContentHash,
    #[error("сведения и содержание записи не соответствуют друг другу")]
    ContentMismatch,
    #[error("запись {0} уже есть")]
    AlreadyExists(Uuid),
    #[error("записи {0} нет")]
    NotFound(Uuid),
    #[error("запись {0} стёрта")]
    Erased(Uuid),
    #[error("действующая сущность с именем `{0}` уже есть")]
    DuplicateName(String),
    #[error("такая запись уже есть: {0}")]
    Duplicate(Uuid),
    #[error(
        "заменить можно только действующее утверждение с теми же субъектом и свойством; {0} не подходит"
    )]
    SupersedeTarget(Uuid),
    #[error("переход из состояния `{from}` недопустим для этого действия")]
    Transition { from: &'static str },
    #[error("такая связь уже есть")]
    DuplicateRelation,
    #[error("связь сущности с самой собой недопустима")]
    SelfRelation,
    #[error("стирать содержание может только владелец")]
    EraseForbidden,
}

/// Содержание записи, передаваемое вместе с изменением.
#[derive(Debug, Clone, Copy)]
pub enum Content<'a> {
    Entity(&'a EntityContent),
    Claim(&'a ClaimContent),
    Experience(&'a ExperienceContent),
}

/// Контекст события: номер, время, инициатор, основание.
#[derive(Debug, Clone, Copy)]
pub struct EventContext<'a> {
    pub seq: i64,
    pub recorded_at_ms: i64,
    pub initiator: Initiator,
    pub reason: Option<&'a Reason>,
}

/// Причина противоречия.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConflictCause {
    /// Одинаковые субъект и свойство, разные значения.
    Claim { subject: Uuid, predicate: String },
    /// Связь `contradicts` между сущностями.
    Relation(Uuid),
}

/// Противоречие между двумя записями.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict {
    pub first: Uuid,
    pub second: Uuid,
    pub cause: ConflictCause,
}

impl Conflict {
    /// Касается ли противоречие записи.
    #[must_use]
    pub fn involves(&self, id: Uuid) -> bool {
        self.first == id || self.second == id
    }
}

/// Связь с номером события, которым она создана.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredRelation {
    pub relation: Relation,
    pub created_seq: i64,
    pub created_at_ms: i64,
}

/// Текущее состояние знаний и опыта.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct State {
    entities: BTreeMap<Uuid, Entity>,
    claims: BTreeMap<Uuid, Claim>,
    relations: BTreeMap<Uuid, StoredRelation>,
    relation_keys: BTreeSet<(Uuid, Uuid, RelationType)>,
    experiences: BTreeMap<Uuid, Experience>,
    /// Имя действующей сущности → сущность.
    active_names: HashMap<Key, Uuid>,
    /// Ключ утверждения → действующее утверждение.
    active_claims: HashMap<[u8; 32], Uuid>,
    /// Ключ записи опыта → действующая запись.
    active_experiences: HashMap<[u8; 32], Uuid>,
}

impl State {
    /// Сущность по идентификатору.
    #[must_use]
    pub fn entity(&self, entity_id: Uuid) -> Option<&Entity> {
        self.entities.get(&entity_id)
    }

    /// Сущность по имени среди не стёртых.
    #[must_use]
    pub fn entity_by_name(&self, name: &str) -> Option<&Entity> {
        self.entities
            .values()
            .find(|e| e.status != EntityStatus::Erased && e.meta.name.as_str() == name)
    }

    /// Все сущности.
    pub fn entities(&self) -> impl Iterator<Item = &Entity> {
        self.entities.values()
    }

    /// Утверждение по идентификатору.
    #[must_use]
    pub fn claim(&self, claim_id: Uuid) -> Option<&Claim> {
        self.claims.get(&claim_id)
    }

    /// Все утверждения.
    pub fn claims(&self) -> impl Iterator<Item = &Claim> {
        self.claims.values()
    }

    /// Все связи.
    pub fn relations(&self) -> impl Iterator<Item = &StoredRelation> {
        self.relations.values()
    }

    /// Запись опыта по идентификатору.
    #[must_use]
    pub fn experience(&self, experience_id: Uuid) -> Option<&Experience> {
        self.experiences.get(&experience_id)
    }

    /// Все записи опыта.
    pub fn experiences(&self) -> impl Iterator<Item = &Experience> {
        self.experiences.values()
    }

    /// Число сущностей в каждом состоянии.
    #[must_use]
    pub fn entity_counts(&self) -> BTreeMap<EntityStatus, usize> {
        let mut counts = BTreeMap::new();
        for entity in self.entities.values() {
            *counts.entry(entity.status).or_insert(0) += 1;
        }
        counts
    }

    /// Число утверждений в каждом состоянии.
    #[must_use]
    pub fn claim_counts(&self) -> BTreeMap<ClaimStatus, usize> {
        let mut counts = BTreeMap::new();
        for claim in self.claims.values() {
            *counts.entry(claim.status).or_insert(0) += 1;
        }
        counts
    }

    /// Число записей опыта в каждом состоянии.
    #[must_use]
    pub fn experience_counts(&self) -> BTreeMap<ExperienceStatus, usize> {
        let mut counts = BTreeMap::new();
        for experience in self.experiences.values() {
            *counts.entry(experience.status).or_insert(0) += 1;
        }
        counts
    }

    fn insert_entity(&mut self, entity: Entity) -> Result<(), RuleViolation> {
        let id = entity.meta.entity_id;
        if self.entities.contains_key(&id) {
            return Err(RuleViolation::AlreadyExists(id));
        }
        if entity.status == EntityStatus::Active
            && let Some(existing) = self.active_names.insert(entity.meta.name.clone(), id)
        {
            return Err(RuleViolation::Duplicate(existing));
        }
        self.entities.insert(id, entity);
        Ok(())
    }

    /// Добавляет сущность как есть, без правил (сборка состояния из таблиц для записи).
    ///
    /// # Errors
    /// [`RuleViolation::AlreadyExists`], [`RuleViolation::Duplicate`] — два действующих с одним именем.
    pub fn insert_loaded_entity(&mut self, entity: Entity) -> Result<(), RuleViolation> {
        self.insert_entity(entity)
    }

    fn insert_claim(&mut self, claim: Claim) -> Result<(), RuleViolation> {
        let id = claim.meta.claim_id;
        if self.claims.contains_key(&id) {
            return Err(RuleViolation::AlreadyExists(id));
        }
        if claim.status == ClaimStatus::Active
            && let Some(dedup) = claim.dedup_hash()
            && let Some(existing) = self.active_claims.insert(dedup, id)
        {
            return Err(RuleViolation::Duplicate(existing));
        }
        self.claims.insert(id, claim);
        Ok(())
    }

    /// Добавляет утверждение как есть, без правил.
    ///
    /// # Errors
    /// [`RuleViolation::AlreadyExists`], [`RuleViolation::Duplicate`].
    pub fn insert_loaded_claim(&mut self, claim: Claim) -> Result<(), RuleViolation> {
        self.insert_claim(claim)
    }

    fn insert_experience(&mut self, experience: Experience) -> Result<(), RuleViolation> {
        let id = experience.meta.experience_id;
        if self.experiences.contains_key(&id) {
            return Err(RuleViolation::AlreadyExists(id));
        }
        if experience.status == ExperienceStatus::Active
            && let Some(dedup) = experience.dedup_hash()
            && let Some(existing) = self.active_experiences.insert(dedup, id)
        {
            return Err(RuleViolation::Duplicate(existing));
        }
        self.experiences.insert(id, experience);
        Ok(())
    }

    /// Добавляет запись опыта как есть, без правил.
    ///
    /// # Errors
    /// [`RuleViolation::AlreadyExists`], [`RuleViolation::Duplicate`].
    pub fn insert_loaded_experience(
        &mut self,
        experience: Experience,
    ) -> Result<(), RuleViolation> {
        self.insert_experience(experience)
    }

    /// Добавляет связь как есть, без правил.
    ///
    /// # Errors
    /// [`RuleViolation::AlreadyExists`], [`RuleViolation::DuplicateRelation`].
    pub fn insert_loaded_relation(&mut self, stored: StoredRelation) -> Result<(), RuleViolation> {
        let id = stored.relation.relation_id;
        if self.relations.contains_key(&id) {
            return Err(RuleViolation::AlreadyExists(id));
        }
        if !self.relation_keys.insert((
            stored.relation.from,
            stored.relation.to,
            stored.relation.relation_type,
        )) {
            return Err(RuleViolation::DuplicateRelation);
        }
        self.relations.insert(id, stored);
        Ok(())
    }

    fn entity_mut(&mut self, entity_id: Uuid) -> Result<&Entity, RuleViolation> {
        let entity = self
            .entities
            .get(&entity_id)
            .ok_or(RuleViolation::NotFound(entity_id))?;
        if entity.status == EntityStatus::Erased {
            return Err(RuleViolation::Erased(entity_id));
        }
        Ok(entity)
    }

    fn claim_ref(&self, claim_id: Uuid) -> Result<&Claim, RuleViolation> {
        let claim = self
            .claims
            .get(&claim_id)
            .ok_or(RuleViolation::NotFound(claim_id))?;
        if claim.status == ClaimStatus::Erased {
            return Err(RuleViolation::Erased(claim_id));
        }
        Ok(claim)
    }

    fn experience_ref(&self, experience_id: Uuid) -> Result<&Experience, RuleViolation> {
        let experience = self
            .experiences
            .get(&experience_id)
            .ok_or(RuleViolation::NotFound(experience_id))?;
        if experience.status == ExperienceStatus::Erased {
            return Err(RuleViolation::Erased(experience_id));
        }
        Ok(experience)
    }

    fn set_entity_status(&mut self, entity_id: Uuid, status: EntityStatus) {
        if let Some(entity) = self.entities.get_mut(&entity_id) {
            if entity.status == EntityStatus::Active {
                self.active_names.remove(&entity.meta.name);
            }
            entity.status = status;
            if status == EntityStatus::Erased {
                entity.content = None;
            }
            if status == EntityStatus::Active {
                self.active_names
                    .insert(entity.meta.name.clone(), entity_id);
            }
        }
    }

    fn set_claim_status(&mut self, claim_id: Uuid, status: ClaimStatus) {
        if let Some(claim) = self.claims.get_mut(&claim_id) {
            if claim.status == ClaimStatus::Active
                && let Some(dedup) = claim.dedup_hash()
            {
                self.active_claims.remove(&dedup);
            }
            claim.status = status;
            if status == ClaimStatus::Erased {
                claim.content = None;
            }
            if status == ClaimStatus::Active
                && let Some(dedup) = claim.dedup_hash()
            {
                self.active_claims.insert(dedup, claim_id);
            }
        }
    }

    fn set_experience_status(&mut self, experience_id: Uuid, status: ExperienceStatus) {
        if let Some(experience) = self.experiences.get_mut(&experience_id) {
            if experience.status == ExperienceStatus::Active
                && let Some(dedup) = experience.dedup_hash()
            {
                self.active_experiences.remove(&dedup);
            }
            experience.status = status;
            if status == ExperienceStatus::Erased {
                experience.content = None;
            }
            if status == ExperienceStatus::Active
                && let Some(dedup) = experience.dedup_hash()
            {
                self.active_experiences.insert(dedup, experience_id);
            }
        }
    }

    /// Применяет изменение по правилам (§6). `content` — содержание записываемой записи; `None` при
    /// проверке истории, если оно с тех пор стёрто.
    ///
    /// # Errors
    /// [`RuleViolation`] — изменение не применено, состояние не изменилось.
    pub fn apply(
        &mut self,
        ctx: EventContext<'_>,
        change: &Change,
        content: Option<Content<'_>>,
    ) -> Result<(), RuleViolation> {
        let adding = matches!(
            change,
            Change::EntityAdded { .. }
                | Change::ClaimAdded { .. }
                | Change::RelationAdded { .. }
                | Change::ExperienceRecorded { .. }
        );
        if !adding && ctx.reason.is_none() {
            return Err(RuleViolation::ReasonRequired);
        }
        match change {
            Change::EntityAdded { entity } => {
                let content = match content {
                    Some(Content::Entity(content)) => Some(content),
                    None => None,
                    Some(_) => return Err(RuleViolation::ContentMismatch),
                };
                self.add_entity(ctx, entity, content)
            }
            Change::EntityArchived { entity_id } => {
                self.move_entity(*entity_id, &[EntityStatus::Active], EntityStatus::Archived)
            }
            Change::EntityRestored { entity_id } => {
                let entity = self.entity_mut(*entity_id)?;
                if entity.status != EntityStatus::Archived {
                    return Err(RuleViolation::Transition {
                        from: entity.status.as_str(),
                    });
                }
                let name = entity.meta.name.clone();
                if let Some(existing) = self.active_names.get(&name) {
                    return Err(RuleViolation::Duplicate(*existing));
                }
                self.set_entity_status(*entity_id, EntityStatus::Active);
                Ok(())
            }
            Change::EntityErased { entity_id } => {
                if ctx.initiator != Initiator::OwnerConsole {
                    return Err(RuleViolation::EraseForbidden);
                }
                self.entity_mut(*entity_id)?;
                self.set_entity_status(*entity_id, EntityStatus::Erased);
                Ok(())
            }
            Change::ClaimAdded { claim } => {
                let content = match content {
                    Some(Content::Claim(content)) => Some(content),
                    None => None,
                    Some(_) => return Err(RuleViolation::ContentMismatch),
                };
                self.add_claim(ctx, claim, content)
            }
            Change::ClaimArchived { claim_id } => {
                self.move_claim(*claim_id, &[ClaimStatus::Active], ClaimStatus::Archived)
            }
            Change::ClaimRestored { claim_id } => {
                let claim = self.claim_ref(*claim_id)?;
                if claim.status != ClaimStatus::Archived {
                    return Err(RuleViolation::Transition {
                        from: claim.status.as_str(),
                    });
                }
                if let Some(dedup) = claim.dedup_hash()
                    && let Some(existing) = self.active_claims.get(&dedup)
                {
                    return Err(RuleViolation::Duplicate(*existing));
                }
                self.set_claim_status(*claim_id, ClaimStatus::Active);
                Ok(())
            }
            Change::ClaimErased { claim_id } => {
                if ctx.initiator != Initiator::OwnerConsole {
                    return Err(RuleViolation::EraseForbidden);
                }
                self.claim_ref(*claim_id)?;
                self.set_claim_status(*claim_id, ClaimStatus::Erased);
                Ok(())
            }
            Change::RelationAdded { relation } => self.add_relation(ctx, relation),
            Change::ExperienceRecorded { experience } => {
                let content = match content {
                    Some(Content::Experience(content)) => Some(content),
                    None => None,
                    Some(_) => return Err(RuleViolation::ContentMismatch),
                };
                self.add_experience(ctx, experience, content)
            }
            Change::ExperienceArchived { experience_id } => self.move_experience(
                *experience_id,
                &[ExperienceStatus::Active],
                ExperienceStatus::Archived,
            ),
            Change::ExperienceRestored { experience_id } => {
                let experience = self.experience_ref(*experience_id)?;
                if experience.status != ExperienceStatus::Archived {
                    return Err(RuleViolation::Transition {
                        from: experience.status.as_str(),
                    });
                }
                if let Some(dedup) = experience.dedup_hash()
                    && let Some(existing) = self.active_experiences.get(&dedup)
                {
                    return Err(RuleViolation::Duplicate(*existing));
                }
                self.set_experience_status(*experience_id, ExperienceStatus::Active);
                Ok(())
            }
            Change::ExperienceErased { experience_id } => {
                if ctx.initiator != Initiator::OwnerConsole {
                    return Err(RuleViolation::EraseForbidden);
                }
                self.experience_ref(*experience_id)?;
                self.set_experience_status(*experience_id, ExperienceStatus::Erased);
                Ok(())
            }
        }
    }

    fn add_entity(
        &mut self,
        ctx: EventContext<'_>,
        meta: &crate::model::EntityMeta,
        content: Option<&EntityContent>,
    ) -> Result<(), RuleViolation> {
        meta.validate().map_err(RuleViolation::Invalid)?;
        if let Some(content) = content {
            content.validate().map_err(RuleViolation::Invalid)?;
            if aurora_identity::event::hex(&content.hash()) != meta.content_hash {
                return Err(RuleViolation::ContentHash);
            }
        }
        if self.active_names.contains_key(&meta.name) {
            return Err(RuleViolation::DuplicateName(meta.name.as_str().to_owned()));
        }
        self.insert_entity(Entity {
            meta: meta.clone(),
            created_seq: ctx.seq,
            created_at_ms: ctx.recorded_at_ms,
            status: EntityStatus::Active,
            content: content.cloned(),
        })
    }

    fn add_claim(
        &mut self,
        ctx: EventContext<'_>,
        meta: &crate::model::ClaimMeta,
        content: Option<&ClaimContent>,
    ) -> Result<(), RuleViolation> {
        meta.validate().map_err(RuleViolation::Invalid)?;
        if let Some(content) = content {
            content.validate().map_err(RuleViolation::Invalid)?;
            if aurora_identity::event::hex(&content.hash()) != meta.content_hash {
                return Err(RuleViolation::ContentHash);
            }
            if let Some(object_id) = content.object_id {
                let object = self.entity_mut(object_id)?;
                if object.status == EntityStatus::Erased {
                    return Err(RuleViolation::Erased(object_id));
                }
            }
        }
        self.entity_mut(meta.subject_id)?;
        let id = meta.claim_id;
        if self.claims.contains_key(&id) {
            return Err(RuleViolation::AlreadyExists(id));
        }
        if let Some(target) = meta.supersedes {
            let old = self.claim_ref(target)?;
            if old.status != ClaimStatus::Active
                || old.meta.subject_id != meta.subject_id
                || old.meta.predicate != meta.predicate
            {
                return Err(RuleViolation::SupersedeTarget(target));
            }
        }
        if let Some(content) = content {
            let dedup = crate::model::claim_dedup_hash(
                meta.subject_id,
                &meta.predicate,
                content.object_id,
                content.value.as_deref(),
            );
            if let Some(existing) = self.active_claims.get(&dedup)
                && Some(*existing) != meta.supersedes
            {
                return Err(RuleViolation::Duplicate(*existing));
            }
        }
        if let Some(target) = meta.supersedes {
            self.set_claim_status(target, ClaimStatus::Superseded);
        }
        self.insert_claim(Claim {
            meta: meta.clone(),
            created_seq: ctx.seq,
            created_at_ms: ctx.recorded_at_ms,
            status: ClaimStatus::Active,
            content: content.cloned(),
        })
    }

    fn add_relation(
        &mut self,
        ctx: EventContext<'_>,
        relation: &Relation,
    ) -> Result<(), RuleViolation> {
        relation.validate().map_err(RuleViolation::Invalid)?;
        if relation.from == relation.to {
            return Err(RuleViolation::SelfRelation);
        }
        self.entity_mut(relation.from)?;
        self.entity_mut(relation.to)?;
        if self.relations.contains_key(&relation.relation_id) {
            return Err(RuleViolation::AlreadyExists(relation.relation_id));
        }
        if self
            .relation_keys
            .contains(&(relation.from, relation.to, relation.relation_type))
        {
            return Err(RuleViolation::DuplicateRelation);
        }
        self.insert_loaded_relation(StoredRelation {
            relation: relation.clone(),
            created_seq: ctx.seq,
            created_at_ms: ctx.recorded_at_ms,
        })
    }

    fn add_experience(
        &mut self,
        ctx: EventContext<'_>,
        meta: &crate::model::ExperienceMeta,
        content: Option<&ExperienceContent>,
    ) -> Result<(), RuleViolation> {
        meta.validate().map_err(RuleViolation::Invalid)?;
        if let Some(content) = content {
            content.validate().map_err(RuleViolation::Invalid)?;
            if aurora_identity::event::hex(&content.hash()) != meta.content_hash {
                return Err(RuleViolation::ContentHash);
            }
        }
        let id = meta.experience_id;
        if self.experiences.contains_key(&id) {
            return Err(RuleViolation::AlreadyExists(id));
        }
        if let Some(content) = content {
            let dedup = crate::model::experience_dedup_hash(content, meta.outcome);
            if let Some(existing) = self.active_experiences.get(&dedup) {
                return Err(RuleViolation::Duplicate(*existing));
            }
        }
        self.insert_experience(Experience {
            meta: meta.clone(),
            created_seq: ctx.seq,
            created_at_ms: ctx.recorded_at_ms,
            status: ExperienceStatus::Active,
            content: content.cloned(),
        })
    }

    fn move_entity(
        &mut self,
        entity_id: Uuid,
        from: &[EntityStatus],
        to: EntityStatus,
    ) -> Result<(), RuleViolation> {
        let entity = self.entity_mut(entity_id)?;
        if !from.contains(&entity.status) {
            return Err(RuleViolation::Transition {
                from: entity.status.as_str(),
            });
        }
        self.set_entity_status(entity_id, to);
        Ok(())
    }

    fn move_claim(
        &mut self,
        claim_id: Uuid,
        from: &[ClaimStatus],
        to: ClaimStatus,
    ) -> Result<(), RuleViolation> {
        let claim = self.claim_ref(claim_id)?;
        if !from.contains(&claim.status) {
            return Err(RuleViolation::Transition {
                from: claim.status.as_str(),
            });
        }
        self.set_claim_status(claim_id, to);
        Ok(())
    }

    fn move_experience(
        &mut self,
        experience_id: Uuid,
        from: &[ExperienceStatus],
        to: ExperienceStatus,
    ) -> Result<(), RuleViolation> {
        let experience = self.experience_ref(experience_id)?;
        if !from.contains(&experience.status) {
            return Err(RuleViolation::Transition {
                from: experience.status.as_str(),
            });
        }
        self.set_experience_status(experience_id, to);
        Ok(())
    }

    /// Противоречия между действующими утверждениями и связями `contradicts` (§7).
    #[must_use]
    pub fn conflicts(&self) -> Vec<Conflict> {
        let mut by_property: BTreeMap<(Uuid, &str), Vec<&Claim>> = BTreeMap::new();
        for claim in self.claims.values() {
            if claim.status != ClaimStatus::Active {
                continue;
            }
            by_property
                .entry((claim.meta.subject_id, claim.meta.predicate.as_str()))
                .or_default()
                .push(claim);
        }
        let mut conflicts = Vec::new();
        for ((subject, predicate), claims) in by_property {
            for (i, a) in claims.iter().enumerate() {
                for b in &claims[i + 1..] {
                    let target = |c: &Claim| c.target();
                    if target(a).is_some() && target(a) != target(b) {
                        conflicts.push(Conflict {
                            first: a.meta.claim_id,
                            second: b.meta.claim_id,
                            cause: ConflictCause::Claim {
                                subject,
                                predicate: predicate.to_owned(),
                            },
                        });
                    }
                }
            }
        }
        let present = |id: &Uuid| {
            self.entities
                .get(id)
                .is_some_and(|e| e.status != EntityStatus::Erased)
        };
        for stored in self.relations.values() {
            let relation = &stored.relation;
            if relation.relation_type == RelationType::Contradicts
                && present(&relation.from)
                && present(&relation.to)
            {
                conflicts.push(Conflict {
                    first: relation.from,
                    second: relation.to,
                    cause: ConflictCause::Relation(relation.relation_id),
                });
            }
        }
        conflicts
    }

    /// Связи сущности в обе стороны.
    pub fn relations_of(&self, entity_id: Uuid) -> impl Iterator<Item = &StoredRelation> {
        self.relations
            .values()
            .filter(move |s| s.relation.from == entity_id || s.relation.to == entity_id)
    }

    /// Действующие утверждения сущности.
    pub fn claims_of(&self, entity_id: Uuid) -> impl Iterator<Item = &Claim> {
        self.claims.values().filter(move |c| {
            c.meta.subject_id == entity_id || c.target() == Some(ClaimTarget::Entity(entity_id))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ClaimMeta, EntityKind, EntityMeta, ExperienceMeta, Outcome, random_nonce};
    use crate::{Basis, Sensitivity, Source};

    fn ctx(seq: i64) -> EventContext<'static> {
        static REASON: std::sync::OnceLock<Reason> = std::sync::OnceLock::new();
        EventContext {
            seq,
            recorded_at_ms: seq * 1000,
            initiator: Initiator::OwnerConsole,
            reason: Some(REASON.get_or_init(|| Reason::new("проверка").unwrap())),
        }
    }

    fn entity(name: &str, id: Uuid) -> (EntityMeta, EntityContent) {
        let content = EntityContent {
            nonce: random_nonce().unwrap(),
            title: name.to_owned(),
            description: String::new(),
            domain: Key::new("test").unwrap(),
            aliases: vec![],
            source_ref: None,
        };
        let meta = EntityMeta {
            entity_id: id,
            kind: EntityKind::Concept,
            name: Key::new(name).unwrap(),
            source: Source::Owner,
            basis: Basis::Confirmed,
            confidence: Some(90),
            sensitivity: Sensitivity::Normal,
            content_hash: aurora_identity::event::hex(&content.hash()),
        };
        (meta, content)
    }

    fn add_entity(state: &mut State, name: &str, id: Uuid) {
        let (meta, content) = entity(name, id);
        state
            .apply(
                ctx(1),
                &Change::EntityAdded { entity: meta },
                Some(Content::Entity(&content)),
            )
            .unwrap();
    }

    fn claim_meta(subject: Uuid, predicate: &str, id: Uuid, content: &ClaimContent) -> ClaimMeta {
        ClaimMeta {
            claim_id: id,
            subject_id: subject,
            predicate: Key::new(predicate).unwrap(),
            source: Source::Owner,
            basis: Basis::Confirmed,
            confidence: None,
            sensitivity: Sensitivity::Normal,
            valid_from_ms: None,
            valid_until_ms: None,
            supersedes: None,
            evidence: vec![],
            content_hash: aurora_identity::event::hex(&content.hash()),
        }
    }

    fn claim_content(value: &str) -> ClaimContent {
        ClaimContent {
            nonce: random_nonce().unwrap(),
            object_id: None,
            value: Some(value.into()),
            statement: None,
            source_ref: None,
        }
    }

    #[test]
    fn entity_names_are_unique_among_active() {
        let mut state = State::default();
        let first = Uuid::now_v7();
        add_entity(&mut state, "rust", first);
        let (meta, content) = entity("rust", Uuid::now_v7());
        let error = state
            .apply(
                ctx(2),
                &Change::EntityAdded { entity: meta },
                Some(Content::Entity(&content)),
            )
            .unwrap_err();
        assert!(matches!(error, RuleViolation::DuplicateName(_)));
        // Архив освобождает имя.
        state
            .apply(ctx(3), &Change::EntityArchived { entity_id: first }, None)
            .unwrap();
        let (meta, content) = entity("rust", Uuid::now_v7());
        assert!(
            state
                .apply(
                    ctx(4),
                    &Change::EntityAdded { entity: meta },
                    Some(Content::Entity(&content))
                )
                .is_ok()
        );
    }

    #[test]
    fn erasing_requires_owner() {
        let mut state = State::default();
        let id = Uuid::now_v7();
        add_entity(&mut state, "rust", id);
        let mut aurora = ctx(2);
        aurora.initiator = Initiator::Aurora;
        assert_eq!(
            state
                .apply(aurora, &Change::EntityErased { entity_id: id }, None)
                .unwrap_err(),
            RuleViolation::EraseForbidden
        );
        state
            .apply(ctx(3), &Change::EntityErased { entity_id: id }, None)
            .unwrap();
        assert_eq!(
            state.entity(id).map(|e| e.status),
            Some(EntityStatus::Erased)
        );
        assert!(state.entity(id).is_some_and(|e| e.content.is_none()));
    }

    #[test]
    fn contradictions_and_supersede() {
        let mut state = State::default();
        let subject = Uuid::now_v7();
        add_entity(&mut state, "rust", subject);
        let first = Uuid::now_v7();
        let content = claim_content("2015");
        let meta = claim_meta(subject, "released-in", first, &content);
        state
            .apply(
                ctx(2),
                &Change::ClaimAdded { claim: meta },
                Some(Content::Claim(&content)),
            )
            .unwrap();
        let second = Uuid::now_v7();
        let content = claim_content("2010");
        let meta = claim_meta(subject, "released-in", second, &content);
        state
            .apply(
                ctx(3),
                &Change::ClaimAdded { claim: meta },
                Some(Content::Claim(&content)),
            )
            .unwrap();
        let conflicts = state.conflicts();
        assert_eq!(conflicts.len(), 1, "{conflicts:?}");
        assert!(conflicts[0].involves(first) && conflicts[0].involves(second));

        // Замена обновляет утверждение, оставляя прежнее в истории; противоречие с первым остаётся.
        let third = Uuid::now_v7();
        let content = claim_content("2012");
        let mut meta = claim_meta(subject, "released-in", third, &content);
        meta.supersedes = Some(second);
        state
            .apply(
                ctx(4),
                &Change::ClaimAdded { claim: meta },
                Some(Content::Claim(&content)),
            )
            .unwrap();
        assert_eq!(
            state.claim(second).map(|c| c.status),
            Some(ClaimStatus::Superseded)
        );
        let conflicts = state.conflicts();
        assert_eq!(conflicts.len(), 1, "первое и третье расходятся");
        assert!(conflicts[0].involves(first) && conflicts[0].involves(third));
        // Дубликат действующего утверждения отклоняется.
        let content = claim_content("2012");
        let meta = claim_meta(subject, "released-in", Uuid::now_v7(), &content);
        let error = state
            .apply(
                ctx(5),
                &Change::ClaimAdded { claim: meta },
                Some(Content::Claim(&content)),
            )
            .unwrap_err();
        assert!(matches!(error, RuleViolation::Duplicate(_)), "{error:?}");
    }

    #[test]
    fn claim_requires_live_subject_and_object() {
        let mut state = State::default();
        let subject = Uuid::now_v7();
        let object = Uuid::now_v7();
        add_entity(&mut state, "rust", subject);
        add_entity(&mut state, "mozilla", object);
        state
            .apply(ctx(3), &Change::EntityErased { entity_id: object }, None)
            .unwrap();
        let content = ClaimContent {
            nonce: random_nonce().unwrap(),
            object_id: Some(object),
            value: None,
            statement: None,
            source_ref: None,
        };
        let mut meta = claim_meta(subject, "created-by", Uuid::now_v7(), &content);
        meta.content_hash = aurora_identity::event::hex(&content.hash());
        let error = state
            .apply(
                ctx(4),
                &Change::ClaimAdded { claim: meta },
                Some(Content::Claim(&content)),
            )
            .unwrap_err();
        assert_eq!(error, RuleViolation::Erased(object));
    }

    #[test]
    fn experiences_reject_duplicates_and_need_truthful_basis() {
        let mut state = State::default();
        let content = ExperienceContent {
            nonce: random_nonce().unwrap(),
            situation: "Сборка образа".into(),
            action: "docker build".into(),
            lesson: "кэш ускоряет".into(),
            applies_to: vec![Key::new("build").unwrap()],
            domain: None,
        };
        let meta = ExperienceMeta {
            experience_id: Uuid::now_v7(),
            outcome: Outcome::Success,
            source: Source::Model,
            basis: Basis::Generated,
            confidence: Some(50),
            sensitivity: Sensitivity::Normal,
            memory_refs: vec![],
            content_hash: aurora_identity::event::hex(&content.hash()),
        };
        state
            .apply(
                ctx(1),
                &Change::ExperienceRecorded {
                    experience: meta.clone(),
                },
                Some(Content::Experience(&content)),
            )
            .unwrap();
        let mut duplicate = meta.clone();
        duplicate.experience_id = Uuid::now_v7();
        let error = state
            .apply(
                ctx(2),
                &Change::ExperienceRecorded {
                    experience: duplicate,
                },
                Some(Content::Experience(&content)),
            )
            .unwrap_err();
        assert!(matches!(error, RuleViolation::Duplicate(_)));

        let mut confirmed = meta;
        confirmed.experience_id = Uuid::now_v7();
        confirmed.basis = Basis::Confirmed;
        assert_eq!(
            state
                .apply(
                    ctx(3),
                    &Change::ExperienceRecorded {
                        experience: confirmed
                    },
                    Some(Content::Experience(&content)),
                )
                .unwrap_err(),
            RuleViolation::Invalid("вывод модели не может быть записан как подтверждённый".into())
        );
    }
}
