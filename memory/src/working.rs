//! Рабочая память и сборка контекста (`MEMORY_V1.md` §8).
//!
//! Рабочая память живёт в памяти процесса, ограничена числом элементов и объёмом и после перезапуска пуста.
//! В долговременную память её содержимое попадает только явной записью.

use std::collections::VecDeque;

use uuid::Uuid;

use crate::model::Memory;
use crate::time::format_utc;

/// Число элементов по умолчанию.
pub const DEFAULT_MAX_ITEMS: usize = 50;
/// Общий объём по умолчанию, символов.
pub const DEFAULT_MAX_CHARS: usize = 16_000;

/// Вид элемента рабочей памяти.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ItemKind {
    /// Сообщение участника (ключ участника: `owner`, `aurora`, …).
    Message { from: String },
    /// Заметка или промежуточный результат.
    Note,
}

/// Элемент рабочей памяти.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkingItem {
    pub at_ms: i64,
    pub kind: ItemKind,
    pub text: String,
}

impl WorkingItem {
    fn chars(&self) -> usize {
        self.text.chars().count()
    }
}

/// Рабочая память: самые старые элементы вытесняются при переполнении.
#[derive(Debug, Clone)]
pub struct WorkingMemory {
    max_items: usize,
    max_chars: usize,
    items: VecDeque<WorkingItem>,
    chars: usize,
}

impl Default for WorkingMemory {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_ITEMS, DEFAULT_MAX_CHARS)
    }
}

impl WorkingMemory {
    /// Пустая рабочая память с пределами (не меньше 1).
    #[must_use]
    pub fn new(max_items: usize, max_chars: usize) -> Self {
        Self {
            max_items: max_items.max(1),
            max_chars: max_chars.max(1),
            items: VecDeque::new(),
            chars: 0,
        }
    }

    /// Добавляет элемент и вытесняет старые. Текст длиннее предела объёма укорачивается до него.
    /// Возвращает вытесненные элементы.
    pub fn push(&mut self, mut item: WorkingItem) -> Vec<WorkingItem> {
        if item.chars() > self.max_chars {
            item.text = item.text.chars().take(self.max_chars).collect();
        }
        self.chars += item.chars();
        self.items.push_back(item);
        let mut evicted = Vec::new();
        while self.items.len() > self.max_items || self.chars > self.max_chars {
            let Some(old) = self.items.pop_front() else {
                break;
            };
            self.chars -= old.chars();
            evicted.push(old);
        }
        evicted
    }

    /// Элементы от старых к новым.
    pub fn items(&self) -> impl Iterator<Item = &WorkingItem> {
        self.items.iter()
    }

    /// Число элементов.
    #[must_use]
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Пуста ли.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Текущий объём, символов.
    #[must_use]
    pub fn chars(&self) -> usize {
        self.chars
    }

    /// Очищает.
    pub fn clear(&mut self) {
        self.items.clear();
        self.chars = 0;
    }
}

/// Собранный контекст.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Context {
    pub text: String,
    /// Воспоминания, вошедшие в контекст, в порядке включения.
    pub memories: Vec<Uuid>,
    /// Элементов рабочей памяти вошло.
    pub working_items: usize,
    /// Что-то не поместилось.
    pub truncated: bool,
}

/// Одно воспоминание в контексте: вид, время, происхождение и достоверность видны потребителю.
#[must_use]
pub fn render_memory(memory: &Memory) -> Option<String> {
    let content = memory.content.as_ref()?;
    let meta = &memory.meta;
    let mut line = format!(
        "[воспоминание {} | {} | {} | источник: {} | достоверность: {}",
        meta.record_id,
        meta.kind.as_str(),
        format_utc(memory.at_ms()),
        meta.source.as_str(),
        meta.basis.as_str(),
    );
    if let Some(confidence) = meta.confidence {
        line.push_str(&format!(" | уверенность: {confidence}"));
    }
    line.push_str("]\n");
    line.push_str(&content.summary);
    if let (Some(subject), Some(attribute)) = (&content.subject, &content.attribute) {
        line.push_str(&format!(
            "\n{}.{} = {}",
            subject.as_str(),
            attribute.as_str(),
            content.value.as_deref().unwrap_or("—")
        ));
    }
    if !content.details.is_empty() {
        line.push('\n');
        line.push_str(&content.details);
    }
    Some(line)
}

fn render_item(item: &WorkingItem) -> String {
    let who = match &item.kind {
        ItemKind::Message { from } => format!("сообщение {from}"),
        ItemKind::Note => "заметка".into(),
    };
    format!("[{} | {}]\n{}", who, format_utc(item.at_ms), item.text)
}

/// Собирает контекст не больше `budget_chars` символов: сначала воспоминания в порядке значимости (как их
/// вернул поиск), не больше половины объёма; затем самые новые элементы рабочей памяти. Не поместившееся
/// целиком не включается.
#[must_use]
pub fn assemble_context(
    working: &WorkingMemory,
    memories: &[Memory],
    budget_chars: usize,
) -> Context {
    let separator = "\n\n";
    let mut used = 0usize;
    let mut truncated = false;
    let mut memory_blocks = Vec::new();
    let mut included = Vec::new();
    let memory_budget = budget_chars / 2;
    for memory in memories {
        let Some(block) = render_memory(memory) else {
            continue;
        };
        let cost = block.chars().count() + separator.len();
        if used + cost > memory_budget {
            truncated = true;
            continue;
        }
        used += cost;
        included.push(memory.meta.record_id);
        memory_blocks.push(block);
    }
    let mut item_blocks = Vec::new();
    for item in working.items.iter().rev() {
        let block = render_item(item);
        let cost = block.chars().count() + separator.len();
        if used + cost > budget_chars {
            truncated = true;
            break;
        }
        used += cost;
        item_blocks.push(block);
    }
    let working_items = item_blocks.len();
    item_blocks.reverse();
    let text = memory_blocks
        .into_iter()
        .chain(item_blocks)
        .collect::<Vec<_>>()
        .join(separator);
    Context {
        text,
        memories: included,
        working_items,
        truncated,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Basis, Content, Kind, NONCE_LEN, RecordMeta, Sensitivity, Source, Status};

    fn item(at_ms: i64, text: &str) -> WorkingItem {
        WorkingItem {
            at_ms,
            kind: ItemKind::Message {
                from: "owner".into(),
            },
            text: text.into(),
        }
    }

    #[test]
    fn evicts_oldest_by_count_and_size() {
        let mut wm = WorkingMemory::new(2, 100);
        assert!(wm.push(item(1, "а")).is_empty());
        assert!(wm.push(item(2, "б")).is_empty());
        let evicted = wm.push(item(3, "в"));
        assert_eq!(evicted, vec![item(1, "а")]);
        assert_eq!(wm.len(), 2);

        let mut wm = WorkingMemory::new(10, 5);
        wm.push(item(1, "абв"));
        wm.push(item(2, "где"));
        assert_eq!(wm.len(), 1);
        assert_eq!(wm.chars(), 3);
        wm.push(item(3, "очень длинный текст"));
        assert_eq!(wm.chars(), 5);
        assert_eq!(wm.items().next().map(|i| i.text.as_str()), Some("очень"));
        wm.clear();
        assert!(wm.is_empty());
        assert_eq!(wm.chars(), 0);
    }

    fn memory(summary: &str, basis: Basis) -> Memory {
        Memory {
            meta: RecordMeta {
                record_id: Uuid::now_v7(),
                kind: Kind::Fact,
                source: Source::Model,
                basis,
                confidence: Some(40),
                importance: 50,
                sensitivity: Sensitivity::Normal,
                occurred_at_ms: None,
                ended_at_ms: None,
                supersedes: None,
                sources: vec![],
                content_hash: "0".repeat(64),
            },
            recorded_seq: 1,
            recorded_at_ms: 0,
            status: Status::Active,
            content: Some(Content {
                nonce: [0; NONCE_LEN],
                summary: summary.into(),
                details: String::new(),
                subject: None,
                attribute: None,
                value: None,
                participants: vec![],
                source_ref: None,
            }),
        }
    }

    #[test]
    fn context_respects_budget_and_shows_provenance() {
        let mut wm = WorkingMemory::default();
        wm.push(item(1, "старое сообщение"));
        wm.push(item(2, "новое сообщение"));
        let memories = vec![
            memory("Владелец, возможно, любит джаз", Basis::Hypothesis),
            memory(&"x".repeat(5000), Basis::Generated),
        ];
        let context = assemble_context(&wm, &memories, 1000);
        assert!(context.text.chars().count() <= 1000);
        assert_eq!(context.memories, vec![memories[0].meta.record_id]);
        assert!(context.truncated);
        assert!(
            context
                .text
                .contains("источник: model | достоверность: hypothesis")
        );
        assert!(context.text.contains("уверенность: 40"));
        assert_eq!(context.working_items, 2);
        let old = context.text.find("старое").unwrap();
        let new = context.text.find("новое").unwrap();
        assert!(old < new, "рабочая память в хронологическом порядке");

        let tiny = assemble_context(&wm, &memories, 100);
        assert!(tiny.text.chars().count() <= 100);
        assert_eq!(tiny.working_items, 1);
        assert!(
            tiny.text.contains("новое"),
            "в узкий контекст попадает самое новое"
        );

        let mut erased = memories[0].clone();
        erased.content = None;
        assert!(assemble_context(&wm, &[erased], 1000).memories.is_empty());
    }
}
