//! Состояние памяти и правила её изменения (`MEMORY_V1.md` §5–7).
//!
//! Одни и те же правила применяются при записи и при повторной проверке истории (`crate::verify`).

use std::collections::{BTreeMap, BTreeSet, HashMap};

use aurora_identity::Reason;
use uuid::Uuid;

use crate::event::{Change, Initiator};
use crate::model::{Content, Kind, Link, LinkType, Memory, RecordMeta, Status};

/// Нарушение правила.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RuleViolation {
    #[error("требуется основание")]
    ReasonRequired,
    #[error("недопустимая запись: {0}")]
    Invalid(String),
    #[error("хеш содержания не совпадает со сведениями о записи")]
    ContentHash,
    #[error("воспоминание {0} уже есть")]
    AlreadyExists(Uuid),
    #[error("воспоминания {0} нет")]
    NotFound(Uuid),
    #[error("воспоминание {0} стёрто")]
    Erased(Uuid),
    #[error("такое воспоминание уже есть среди действующих: {0}")]
    Duplicate(Uuid),
    #[error("заменить можно только действующее воспоминание того же вида; {0} не подходит")]
    SupersedeTarget(Uuid),
    #[error("переход из состояния `{from}` недопустим для этого действия")]
    Transition { from: &'static str },
    #[error("связь {0} уже есть")]
    LinkExists(Uuid),
    #[error("такая связь уже есть")]
    DuplicateLink,
    #[error("связь воспоминания с самим собой недопустима")]
    SelfLink,
    #[error("стирать воспоминания может только владелец")]
    EraseForbidden,
}

/// Связь с номером события, которым она создана.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredLink {
    pub link: Link,
    pub created_seq: i64,
}

/// Текущее состояние памяти.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct State {
    records: BTreeMap<Uuid, Memory>,
    links: BTreeMap<Uuid, StoredLink>,
    link_keys: BTreeSet<(Uuid, Uuid, LinkType)>,
    /// Ключ дубликата → действующее воспоминание.
    active: HashMap<[u8; 32], Uuid>,
}

/// Контекст события: номер, время, инициатор, основание.
#[derive(Debug, Clone, Copy)]
pub struct EventContext<'a> {
    pub seq: i64,
    pub recorded_at_ms: i64,
    pub initiator: Initiator,
    pub reason: Option<&'a Reason>,
}

/// Причина противоречия (§7).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConflictCause {
    /// Одинаковые `subject`/`attribute`, разные `value`.
    Property { subject: String, attribute: String },
    /// Связь `contradicts`.
    Link(Uuid),
}

/// Противоречие между двумя действующими воспоминаниями.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict {
    pub first: Uuid,
    pub second: Uuid,
    pub cause: ConflictCause,
}

impl Conflict {
    /// Касается ли противоречие воспоминания.
    #[must_use]
    pub fn involves(&self, record_id: Uuid) -> bool {
        self.first == record_id || self.second == record_id
    }
}

impl State {
    /// Воспоминание по идентификатору.
    #[must_use]
    pub fn get(&self, record_id: Uuid) -> Option<&Memory> {
        self.records.get(&record_id)
    }

    /// Все воспоминания по идентификатору.
    pub fn records(&self) -> impl Iterator<Item = &Memory> {
        self.records.values()
    }

    /// Все связи по идентификатору.
    pub fn links(&self) -> impl Iterator<Item = &StoredLink> {
        self.links.values()
    }

    /// Число воспоминаний в каждом состоянии.
    #[must_use]
    pub fn counts(&self) -> BTreeMap<Status, usize> {
        let mut counts = BTreeMap::new();
        for memory in self.records.values() {
            *counts.entry(memory.status).or_insert(0) += 1;
        }
        counts
    }

    /// Добавляет воспоминание как есть, без правил (сборка состояния из таблиц для записи, ADR-0020 п. 4).
    ///
    /// # Errors
    /// [`RuleViolation::AlreadyExists`]; [`RuleViolation::Duplicate`] — два действующих с одним ключом.
    pub fn insert_loaded(&mut self, memory: Memory) -> Result<(), RuleViolation> {
        let id = memory.meta.record_id;
        if self.records.contains_key(&id) {
            return Err(RuleViolation::AlreadyExists(id));
        }
        if memory.status == Status::Active
            && let Some(dedup) = memory.dedup_hash()
            && let Some(existing) = self.active.insert(dedup, id)
        {
            return Err(RuleViolation::Duplicate(existing));
        }
        self.records.insert(id, memory);
        Ok(())
    }

    /// Добавляет связь как есть, без правил.
    ///
    /// # Errors
    /// [`RuleViolation::LinkExists`], [`RuleViolation::DuplicateLink`].
    pub fn insert_loaded_link(&mut self, link: StoredLink) -> Result<(), RuleViolation> {
        let key = (link.link.from, link.link.to, link.link.link_type);
        if self.links.contains_key(&link.link.link_id) {
            return Err(RuleViolation::LinkExists(link.link.link_id));
        }
        if !self.link_keys.insert(key) {
            return Err(RuleViolation::DuplicateLink);
        }
        self.links.insert(link.link.link_id, link);
        Ok(())
    }

    fn existing(&self, record_id: Uuid) -> Result<&Memory, RuleViolation> {
        let memory = self
            .records
            .get(&record_id)
            .ok_or(RuleViolation::NotFound(record_id))?;
        if memory.status == Status::Erased {
            return Err(RuleViolation::Erased(record_id));
        }
        Ok(memory)
    }

    fn set_status(&mut self, record_id: Uuid, status: Status) {
        if let Some(memory) = self.records.get_mut(&record_id) {
            if memory.status == Status::Active
                && let Some(dedup) = memory.dedup_hash()
            {
                self.active.remove(&dedup);
            }
            memory.status = status;
            if status == Status::Erased {
                memory.content = None;
            }
            if status == Status::Active
                && let Some(dedup) = memory.dedup_hash()
            {
                self.active.insert(dedup, record_id);
            }
        }
    }

    /// Применяет изменение по правилам (§6). `content` — содержание записываемого воспоминания; `None` при
    /// проверке истории, если оно с тех пор стёрто (тогда проверка дубликата для него невозможна).
    ///
    /// # Errors
    /// [`RuleViolation`] — изменение не применено, состояние не изменилось.
    pub fn apply(
        &mut self,
        ctx: EventContext<'_>,
        change: &Change,
        content: Option<&Content>,
    ) -> Result<(), RuleViolation> {
        if !matches!(change, Change::Recorded { .. }) && ctx.reason.is_none() {
            return Err(RuleViolation::ReasonRequired);
        }
        match change {
            Change::Recorded { record } => self.record(ctx, record, content),
            Change::Linked { link } => self.link(ctx, link),
            Change::Archived { record_id } => {
                self.transition(*record_id, &[Status::Active], Status::Archived)
            }
            Change::Forgotten { record_id } => self.transition(
                *record_id,
                &[Status::Active, Status::Archived],
                Status::Forgotten,
            ),
            Change::Restored { record_id } => {
                let memory = self.existing(*record_id)?;
                if !matches!(memory.status, Status::Archived | Status::Forgotten) {
                    return Err(RuleViolation::Transition {
                        from: memory.status.as_str(),
                    });
                }
                if let Some(dedup) = memory.dedup_hash()
                    && let Some(existing) = self.active.get(&dedup)
                {
                    return Err(RuleViolation::Duplicate(*existing));
                }
                self.set_status(*record_id, Status::Active);
                Ok(())
            }
            Change::Erased { record_id } => {
                if ctx.initiator != Initiator::OwnerConsole {
                    return Err(RuleViolation::EraseForbidden);
                }
                self.existing(*record_id)?;
                self.set_status(*record_id, Status::Erased);
                Ok(())
            }
        }
    }

    fn transition(
        &mut self,
        record_id: Uuid,
        from: &[Status],
        to: Status,
    ) -> Result<(), RuleViolation> {
        let memory = self.existing(record_id)?;
        if !from.contains(&memory.status) {
            return Err(RuleViolation::Transition {
                from: memory.status.as_str(),
            });
        }
        self.set_status(record_id, to);
        Ok(())
    }

    fn record(
        &mut self,
        ctx: EventContext<'_>,
        meta: &RecordMeta,
        content: Option<&Content>,
    ) -> Result<(), RuleViolation> {
        meta.validate().map_err(RuleViolation::Invalid)?;
        if let Some(content) = content {
            content.validate().map_err(RuleViolation::Invalid)?;
            if aurora_identity::event::hex(&content.hash()) != meta.content_hash {
                return Err(RuleViolation::ContentHash);
            }
        }
        let id = meta.record_id;
        if self.records.contains_key(&id) {
            return Err(RuleViolation::AlreadyExists(id));
        }
        for source in &meta.sources {
            self.existing(*source)?;
        }
        if let Some(target) = meta.supersedes {
            let old = self.existing(target)?;
            if old.status != Status::Active || old.meta.kind != meta.kind {
                return Err(RuleViolation::SupersedeTarget(target));
            }
        }
        if let Some(content) = content
            && let Some(existing) = self.active.get(&content.dedup_hash(meta.kind))
            && Some(*existing) != meta.supersedes
        {
            return Err(RuleViolation::Duplicate(*existing));
        }
        if let Some(target) = meta.supersedes {
            self.set_status(target, Status::Superseded);
        }
        let memory = Memory {
            meta: meta.clone(),
            recorded_seq: ctx.seq,
            recorded_at_ms: ctx.recorded_at_ms,
            status: Status::Active,
            content: content.cloned(),
        };
        if let Some(dedup) = memory.dedup_hash() {
            self.active.insert(dedup, id);
        }
        self.records.insert(id, memory);
        Ok(())
    }

    fn link(&mut self, ctx: EventContext<'_>, link: &Link) -> Result<(), RuleViolation> {
        if link.from == link.to {
            return Err(RuleViolation::SelfLink);
        }
        self.existing(link.from)?;
        self.existing(link.to)?;
        if self.links.contains_key(&link.link_id) {
            return Err(RuleViolation::LinkExists(link.link_id));
        }
        if self
            .link_keys
            .contains(&(link.from, link.to, link.link_type))
        {
            return Err(RuleViolation::DuplicateLink);
        }
        self.insert_loaded_link(StoredLink {
            link: link.clone(),
            created_seq: ctx.seq,
        })
    }

    /// Противоречия между действующими воспоминаниями (§7).
    #[must_use]
    pub fn conflicts(&self) -> Vec<Conflict> {
        let mut by_property: BTreeMap<(&str, &str), Vec<&Memory>> = BTreeMap::new();
        for memory in self.records.values() {
            if memory.status != Status::Active {
                continue;
            }
            if let Some(content) = &memory.content
                && let (Some(subject), Some(attribute)) = (&content.subject, &content.attribute)
            {
                by_property
                    .entry((subject.as_str(), attribute.as_str()))
                    .or_default()
                    .push(memory);
            }
        }
        let mut conflicts = Vec::new();
        for ((subject, attribute), memories) in by_property {
            for (i, a) in memories.iter().enumerate() {
                for b in &memories[i + 1..] {
                    let value = |m: &Memory| m.content.as_ref().and_then(|c| c.value.clone());
                    if value(a) != value(b) {
                        conflicts.push(Conflict {
                            first: a.meta.record_id,
                            second: b.meta.record_id,
                            cause: ConflictCause::Property {
                                subject: subject.to_owned(),
                                attribute: attribute.to_owned(),
                            },
                        });
                    }
                }
            }
        }
        let active = |id: &Uuid| {
            self.records
                .get(id)
                .is_some_and(|m| m.status == Status::Active)
        };
        for stored in self.links.values() {
            let link = &stored.link;
            if link.link_type == LinkType::Contradicts && active(&link.from) && active(&link.to) {
                conflicts.push(Conflict {
                    first: link.from,
                    second: link.to,
                    cause: ConflictCause::Link(link.link_id),
                });
            }
        }
        conflicts
    }

    /// Связанные воспоминания на глубину `depth` (1 или 2) в обе стороны, без исходного.
    #[must_use]
    pub fn related(&self, record_id: Uuid, depth: u8) -> Vec<(Uuid, u8)> {
        let mut seen: BTreeMap<Uuid, u8> = BTreeMap::new();
        let mut frontier = vec![record_id];
        for level in 1..=depth.clamp(1, 2) {
            let mut next = Vec::new();
            for id in &frontier {
                for stored in self.links.values() {
                    let other = match (stored.link.from == *id, stored.link.to == *id) {
                        (true, _) => stored.link.to,
                        (_, true) => stored.link.from,
                        _ => continue,
                    };
                    if other != record_id && !seen.contains_key(&other) {
                        seen.insert(other, level);
                        next.push(other);
                    }
                }
            }
            frontier = next;
        }
        seen.into_iter().collect()
    }

    /// Вид воспоминания (для проверок вызывающего).
    #[must_use]
    pub fn kind_of(&self, record_id: Uuid) -> Option<Kind> {
        self.records.get(&record_id).map(|m| m.meta.kind)
    }
}
