//! Преобразование между строками `aurora-storage` и моделью памяти.

use aurora_storage::memory::{ContentRow, LinkRow, MemoryRow};

use crate::model::{
    Basis, Content, Key, Kind, Link, LinkType, Memory, NONCE_LEN, RecordMeta, Sensitivity, Source,
    Status,
};
use crate::rules::StoredLink;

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

fn optional_key(field: &str, value: Option<&String>) -> Result<Option<Key>, String> {
    value
        .map(|v| Key::new(v.clone()).map_err(|e| format!("{field}: {e}")))
        .transpose()
}

/// Содержание из строки.
///
/// # Errors
/// Текст ошибки, если строка не соответствует модели.
pub fn content_from_row(row: &ContentRow) -> Result<Content, String> {
    let nonce: [u8; NONCE_LEN] = row
        .nonce
        .as_slice()
        .try_into()
        .map_err(|_| format!("nonce: ожидалось {NONCE_LEN} байт"))?;
    Ok(Content {
        nonce,
        summary: row.summary.clone(),
        details: row.details.clone(),
        subject: optional_key("subject", row.subject.as_ref())?,
        attribute: optional_key("attribute", row.attribute.as_ref())?,
        value: row.value.clone(),
        participants: keys("participants", &row.participants)?,
        source_ref: row.source_ref.clone(),
    })
}

/// Воспоминание из строки (без проверки хеша содержания — это делает вызывающий).
///
/// # Errors
/// Текст ошибки, если строка не соответствует модели.
pub fn memory_from_row(row: &MemoryRow) -> Result<Memory, String> {
    let meta = RecordMeta {
        record_id: row.record_id,
        kind: Kind::parse(&row.kind)?,
        source: Source::parse(&row.source)?,
        basis: Basis::parse(&row.basis)?,
        confidence: row
            .confidence
            .map(|c| percent("confidence", c))
            .transpose()?,
        importance: percent("importance", row.importance)?,
        sensitivity: Sensitivity::parse(&row.sensitivity)?,
        occurred_at_ms: row.occurred_at_ms,
        ended_at_ms: row.ended_at_ms,
        supersedes: row.supersedes,
        sources: row.sources.clone(),
        content_hash: aurora_identity::event::hex(&row.content_hash),
    };
    Ok(Memory {
        meta,
        recorded_seq: row.recorded_seq,
        recorded_at_ms: row.recorded_at_ms,
        status: Status::parse(&row.status)?,
        content: row.content.as_ref().map(content_from_row).transpose()?,
    })
}

/// Строка из воспоминания.
///
/// # Errors
/// Текст ошибки, если хеш содержания в сведениях не шестнадцатеричный.
pub fn row_from_memory(memory: &Memory) -> Result<MemoryRow, String> {
    let meta = &memory.meta;
    Ok(MemoryRow {
        record_id: meta.record_id,
        recorded_seq: memory.recorded_seq,
        recorded_at_ms: memory.recorded_at_ms,
        kind: meta.kind.as_str().into(),
        status: memory.status.as_str().into(),
        source: meta.source.as_str().into(),
        basis: meta.basis.as_str().into(),
        confidence: meta.confidence.map(i16::from),
        importance: i16::from(meta.importance),
        sensitivity: meta.sensitivity.as_str().into(),
        occurred_at_ms: meta.occurred_at_ms,
        ended_at_ms: meta.ended_at_ms,
        supersedes: meta.supersedes,
        sources: meta.sources.clone(),
        content_hash: unhex(&meta.content_hash)?,
        content: memory.content.as_ref().map(|c| ContentRow {
            nonce: c.nonce.to_vec(),
            summary: c.summary.clone(),
            details: c.details.clone(),
            subject: c.subject.clone().map(String::from),
            attribute: c.attribute.clone().map(String::from),
            value: c.value.clone(),
            participants: c.participants.iter().cloned().map(String::from).collect(),
            source_ref: c.source_ref.clone(),
        }),
        dedup_hash: memory.dedup_hash().map(|h| h.to_vec()),
    })
}

/// Связь из строки.
///
/// # Errors
/// Текст ошибки, если тип связи неизвестен.
pub fn link_from_row(row: &LinkRow) -> Result<StoredLink, String> {
    Ok(StoredLink {
        link: Link {
            link_id: row.link_id,
            from: row.from_id,
            to: row.to_id,
            link_type: LinkType::parse(&row.link_type)?,
        },
        created_seq: row.created_seq,
    })
}

/// Строка из связи.
#[must_use]
pub fn row_from_link(stored: &StoredLink) -> LinkRow {
    LinkRow {
        link_id: stored.link.link_id,
        from_id: stored.link.from,
        to_id: stored.link.to,
        link_type: stored.link.link_type.as_str().into(),
        created_seq: stored.created_seq,
    }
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
