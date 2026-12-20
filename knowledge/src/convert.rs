//! Преобразование между строками `aurora-storage` и моделью знаний и опыта.

use crate::model::{
    Claim, ClaimContent, ClaimMeta, ClaimStatus, Entity, EntityContent, EntityKind, EntityMeta,
    EntityStatus, Experience, ExperienceContent, ExperienceMeta, ExperienceStatus, NONCE_LEN,
    Outcome, Relation, RelationType,
};
use aurora_memory::{Basis, Key, Sensitivity, Source};
use aurora_storage::knowledge::{
    ClaimContentRow, ClaimRow, EntityContentRow, EntityRow, ExperienceContentRow, ExperienceRow,
    RelationRow,
};

fn percent(field: &str, value: i16) -> Result<u8, String> {
    u8::try_from(value)
        .ok()
        .filter(|v| *v <= 100)
        .ok_or_else(|| format!("{field}: {value} вне 0–100"))
}

fn keys(field: &str, values: &[String]) -> Result<Vec<Key>, String> {
    values
        .iter()
        .map(|v| Key::new(v.clone()).map_err(|e| format!("{field}: {e}")))
        .collect()
}

fn nonce(bytes: &[u8]) -> Result<[u8; NONCE_LEN], String> {
    bytes
        .try_into()
        .map_err(|_| format!("nonce: ожидалось {NONCE_LEN} байт"))
}

/// Содержание сущности из строки.
///
/// # Errors
/// Текст ошибки, если строка не соответствует модели.
pub fn entity_content_from_row(row: &EntityContentRow) -> Result<EntityContent, String> {
    Ok(EntityContent {
        nonce: nonce(&row.nonce)?,
        title: row.title.clone(),
        description: row.description.clone(),
        domain: Key::new(row.domain.clone()).map_err(|e| format!("domain: {e}"))?,
        aliases: keys("aliases", &row.aliases)?,
        source_ref: row.source_ref.clone(),
    })
}

/// Сущность из строки (без проверки хеша содержания — это делает вызывающий).
///
/// # Errors
/// Текст ошибки, если строка не соответствует модели.
pub fn entity_from_row(row: &EntityRow) -> Result<Entity, String> {
    Ok(Entity {
        meta: EntityMeta {
            entity_id: row.entity_id,
            kind: EntityKind::parse(&row.kind)?,
            name: Key::new(row.name.clone()).map_err(|e| format!("name: {e}"))?,
            source: Source::parse(&row.source)?,
            basis: Basis::parse(&row.basis)?,
            confidence: row
                .confidence
                .map(|c| percent("confidence", c))
                .transpose()?,
            sensitivity: Sensitivity::parse(&row.sensitivity)?,
            content_hash: aurora_identity::event::hex(&row.content_hash),
        },
        created_seq: row.created_seq,
        created_at_ms: row.created_at_ms,
        status: EntityStatus::parse(&row.status)?,
        content: row
            .content
            .as_ref()
            .map(entity_content_from_row)
            .transpose()?,
    })
}

/// Строка из сущности.
///
/// # Errors
/// Текст ошибки, если хеш содержания в сведениях не шестнадцатеричный.
pub fn row_from_entity(entity: &Entity) -> Result<EntityRow, String> {
    Ok(EntityRow {
        entity_id: entity.meta.entity_id,
        created_seq: entity.created_seq,
        created_at_ms: entity.created_at_ms,
        status: entity.status.as_str().into(),
        kind: entity.meta.kind.as_str().into(),
        name: entity.meta.name.as_str().into(),
        source: entity.meta.source.as_str().into(),
        basis: entity.meta.basis.as_str().into(),
        confidence: entity.meta.confidence.map(i16::from),
        sensitivity: entity.meta.sensitivity.as_str().into(),
        content_hash: unhex(&entity.meta.content_hash)?,
        content: entity.content.as_ref().map(|c| EntityContentRow {
            nonce: c.nonce.to_vec(),
            title: c.title.clone(),
            description: c.description.clone(),
            domain: c.domain.as_str().into(),
            aliases: c.aliases.iter().map(|k| k.as_str().to_owned()).collect(),
            source_ref: c.source_ref.clone(),
        }),
    })
}

/// Содержание утверждения из строки.
///
/// # Errors
/// Текст ошибки, если строка не соответствует модели.
pub fn claim_content_from_row(row: &ClaimContentRow) -> Result<ClaimContent, String> {
    Ok(ClaimContent {
        nonce: nonce(&row.nonce)?,
        object_id: row.object_id,
        value: row.value.clone(),
        statement: row.statement.clone(),
        source_ref: row.source_ref.clone(),
    })
}

/// Утверждение из строки.
///
/// # Errors
/// Текст ошибки, если строка не соответствует модели.
pub fn claim_from_row(row: &ClaimRow) -> Result<Claim, String> {
    Ok(Claim {
        meta: ClaimMeta {
            claim_id: row.claim_id,
            subject_id: row.subject_id,
            predicate: Key::new(row.predicate.clone()).map_err(|e| format!("predicate: {e}"))?,
            source: Source::parse(&row.source)?,
            basis: Basis::parse(&row.basis)?,
            confidence: row
                .confidence
                .map(|c| percent("confidence", c))
                .transpose()?,
            sensitivity: Sensitivity::parse(&row.sensitivity)?,
            valid_from_ms: row.valid_from_ms,
            valid_until_ms: row.valid_until_ms,
            supersedes: row.supersedes,
            evidence: row.evidence.clone(),
            content_hash: aurora_identity::event::hex(&row.content_hash),
        },
        created_seq: row.created_seq,
        created_at_ms: row.created_at_ms,
        status: ClaimStatus::parse(&row.status)?,
        content: row
            .content
            .as_ref()
            .map(claim_content_from_row)
            .transpose()?,
    })
}

/// Строка из утверждения.
///
/// # Errors
/// Текст ошибки, если хеш содержания в сведениях не шестнадцатеричный.
pub fn row_from_claim(claim: &Claim) -> Result<ClaimRow, String> {
    Ok(ClaimRow {
        claim_id: claim.meta.claim_id,
        created_seq: claim.created_seq,
        created_at_ms: claim.created_at_ms,
        status: claim.status.as_str().into(),
        subject_id: claim.meta.subject_id,
        predicate: claim.meta.predicate.as_str().into(),
        source: claim.meta.source.as_str().into(),
        basis: claim.meta.basis.as_str().into(),
        confidence: claim.meta.confidence.map(i16::from),
        sensitivity: claim.meta.sensitivity.as_str().into(),
        valid_from_ms: claim.meta.valid_from_ms,
        valid_until_ms: claim.meta.valid_until_ms,
        supersedes: claim.meta.supersedes,
        evidence: claim.meta.evidence.clone(),
        content_hash: unhex(&claim.meta.content_hash)?,
        content: claim.content.as_ref().map(|c| ClaimContentRow {
            nonce: c.nonce.to_vec(),
            object_id: c.object_id,
            value: c.value.clone(),
            statement: c.statement.clone(),
            source_ref: c.source_ref.clone(),
        }),
        dedup_hash: claim.dedup_hash().map(|h| h.to_vec()),
    })
}

/// Связь из строки.
///
/// # Errors
/// Текст ошибки, если тип связи неизвестен.
pub fn relation_from_row(row: &RelationRow) -> Result<Relation, String> {
    Ok(Relation {
        relation_id: row.relation_id,
        from: row.from_id,
        to: row.to_id,
        relation_type: RelationType::parse(&row.relation_type)?,
        source: Source::parse(&row.source)?,
        basis: Basis::parse(&row.basis)?,
        confidence: row
            .confidence
            .map(|c| percent("confidence", c))
            .transpose()?,
        evidence: row.evidence.clone(),
    })
}

/// Строка из связи.
#[must_use]
pub fn row_from_relation(relation: &Relation) -> RelationRow {
    RelationRow {
        relation_id: relation.relation_id,
        created_seq: 0,
        created_at_ms: 0,
        from_id: relation.from,
        to_id: relation.to,
        relation_type: relation.relation_type.as_str().into(),
        source: relation.source.as_str().into(),
        basis: relation.basis.as_str().into(),
        confidence: relation.confidence.map(i16::from),
        evidence: relation.evidence.clone(),
    }
}

/// Строка связи из записи состояния (с номером события и временем).
#[must_use]
pub fn row_from_stored_relation(
    relation: &Relation,
    created_seq: i64,
    created_at_ms: i64,
) -> RelationRow {
    RelationRow {
        created_seq,
        created_at_ms,
        ..row_from_relation(relation)
    }
}

/// Содержание записи опыта из строки.
///
/// # Errors
/// Текст ошибки, если строка не соответствует модели.
pub fn experience_content_from_row(
    row: &ExperienceContentRow,
) -> Result<ExperienceContent, String> {
    Ok(ExperienceContent {
        nonce: nonce(&row.nonce)?,
        situation: row.situation.clone(),
        action: row.action.clone(),
        lesson: row.lesson.clone(),
        applies_to: keys("applies_to", &row.applies_to)?,
        domain: row
            .domain
            .as_ref()
            .map(|d| Key::new(d.clone()).map_err(|e| format!("domain: {e}")))
            .transpose()?,
    })
}

/// Запись опыта из строки.
///
/// # Errors
/// Текст ошибки, если строка не соответствует модели.
pub fn experience_from_row(row: &ExperienceRow) -> Result<Experience, String> {
    Ok(Experience {
        meta: ExperienceMeta {
            experience_id: row.experience_id,
            outcome: Outcome::parse(&row.outcome)?,
            source: Source::parse(&row.source)?,
            basis: Basis::parse(&row.basis)?,
            confidence: row
                .confidence
                .map(|c| percent("confidence", c))
                .transpose()?,
            sensitivity: Sensitivity::parse(&row.sensitivity)?,
            memory_refs: row.memory_refs.clone(),
            content_hash: aurora_identity::event::hex(&row.content_hash),
        },
        created_seq: row.created_seq,
        created_at_ms: row.created_at_ms,
        status: ExperienceStatus::parse(&row.status)?,
        content: row
            .content
            .as_ref()
            .map(experience_content_from_row)
            .transpose()?,
    })
}

/// Строка из записи опыта.
///
/// # Errors
/// Текст ошибки, если хеш содержания в сведениях не шестнадцатеричный.
pub fn row_from_experience(experience: &Experience) -> Result<ExperienceRow, String> {
    Ok(ExperienceRow {
        experience_id: experience.meta.experience_id,
        created_seq: experience.created_seq,
        created_at_ms: experience.created_at_ms,
        status: experience.status.as_str().into(),
        outcome: experience.meta.outcome.as_str().into(),
        source: experience.meta.source.as_str().into(),
        basis: experience.meta.basis.as_str().into(),
        confidence: experience.meta.confidence.map(i16::from),
        sensitivity: experience.meta.sensitivity.as_str().into(),
        memory_refs: experience.meta.memory_refs.clone(),
        content_hash: unhex(&experience.meta.content_hash)?,
        content: experience.content.as_ref().map(|c| ExperienceContentRow {
            nonce: c.nonce.to_vec(),
            situation: c.situation.clone(),
            action: c.action.clone(),
            lesson: c.lesson.clone(),
            applies_to: c.applies_to.iter().map(|k| k.as_str().to_owned()).collect(),
            domain: c.domain.as_ref().map(|d| d.as_str().to_owned()),
        }),
    })
}

fn unhex(text: &str) -> Result<Vec<u8>, String> {
    if !text.len().is_multiple_of(2) {
        return Err("нечётная длина шестнадцатеричной записи".into());
    }
    (0..text.len())
        .step_by(2)
        .map(|i| {
            text.get(i..i + 2)
                .and_then(|pair| u8::from_str_radix(pair, 16).ok())
                .ok_or_else(|| "недопустимая шестнадцатеричная запись".to_owned())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{EntityKind, random_nonce};
    use uuid::Uuid;

    #[test]
    fn entity_round_trip() {
        let content = EntityContent {
            nonce: random_nonce().unwrap(),
            title: "Rust".into(),
            description: "Язык".into(),
            domain: Key::new("programming").unwrap(),
            aliases: vec![Key::new("rust-lang").unwrap()],
            source_ref: None,
        };
        let entity = Entity {
            meta: EntityMeta {
                entity_id: Uuid::now_v7(),
                kind: EntityKind::Tool,
                name: Key::new("rust").unwrap(),
                source: Source::Owner,
                basis: Basis::Confirmed,
                confidence: Some(80),
                sensitivity: Sensitivity::Normal,
                content_hash: aurora_identity::event::hex(&content.hash()),
            },
            created_seq: 1,
            created_at_ms: 5,
            status: EntityStatus::Active,
            content: Some(content),
        };
        let row = row_from_entity(&entity).unwrap();
        assert_eq!(entity_from_row(&row).unwrap(), entity);
        // Длина хеша не проверяется преобразованием: несовпадение обнаруживает сверка с историей.
        let mut broken = row;
        broken.content_hash = vec![0; 31];
        assert_ne!(
            entity_from_row(&broken).unwrap().meta.content_hash,
            entity.meta.content_hash
        );
    }

    #[test]
    fn relation_round_trip() {
        let relation = Relation {
            relation_id: Uuid::now_v7(),
            from: Uuid::now_v7(),
            to: Uuid::now_v7(),
            relation_type: RelationType::PartOf,
            source: Source::Aurora,
            basis: Basis::Inferred,
            confidence: None,
            evidence: vec![],
        };
        let row = row_from_stored_relation(&relation, 3, 7);
        assert_eq!(row.created_seq, 3);
        assert_eq!(relation_from_row(&row).unwrap(), relation);
    }
}
