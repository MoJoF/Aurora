//! Защита от повторного исполнения команды (`EMERGENCY_STOP_PROTOCOL.md` §4.3).
//!
//! Кэш хранит идентификаторы команд до истечения их срока. Команда с истёкшим сроком отклоняется
//! проверкой времени, поэтому дольше хранить её не нужно. Кэш сериализуется: guardian сохраняет его
//! между запусками.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Наибольшее число одновременно хранимых команд. Записи появляются только после проверки подписи
/// владельца, поэтому предел защищает от ошибки, а не от постороннего.
pub const MAX_ENTRIES: usize = 10_000;

/// Отказ кэша повторов.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ReplayError {
    #[error("команда уже исполнялась")]
    Replayed,
    #[error("кэш повторов переполнен")]
    Full,
}

/// Идентификаторы исполненных команд и сроки их действия.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReplayCache {
    entries: BTreeMap<Uuid, u64>,
}

impl ReplayCache {
    /// Пустой кэш.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Регистрирует команду. Повтор и переполнение отклоняются (безопасный отказ).
    ///
    /// # Errors
    /// [`ReplayError::Replayed`] или [`ReplayError::Full`].
    pub fn record(
        &mut self,
        command_id: Uuid,
        expires_at: u64,
        now: u64,
    ) -> Result<(), ReplayError> {
        self.prune(now);
        if self.entries.contains_key(&command_id) {
            return Err(ReplayError::Replayed);
        }
        if self.entries.len() >= MAX_ENTRIES {
            return Err(ReplayError::Full);
        }
        self.entries.insert(command_id, expires_at);
        Ok(())
    }

    /// Удаляет записи с истёкшим сроком.
    pub fn prune(&mut self, now: u64) {
        self.entries.retain(|_, expires_at| *expires_at > now);
    }

    /// Число хранимых записей.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Пуст ли кэш.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_command_is_rejected_until_expiry() {
        let mut cache = ReplayCache::new();
        let id = Uuid::now_v7();
        cache.record(id, 200, 100).unwrap();
        assert_eq!(cache.record(id, 200, 150), Err(ReplayError::Replayed));
        // После истечения срока запись удаляется; саму команду отклонит проверка времени.
        cache.prune(200);
        assert!(cache.is_empty());
    }

    #[test]
    fn survives_serialization() {
        let mut cache = ReplayCache::new();
        let id = Uuid::now_v7();
        cache.record(id, 200, 100).unwrap();
        let text = serde_json::to_string(&cache).unwrap();
        let mut restored: ReplayCache = serde_json::from_str(&text).unwrap();
        assert_eq!(restored.record(id, 200, 120), Err(ReplayError::Replayed));
    }

    #[test]
    fn overflow_fails_secure() {
        let mut cache = ReplayCache::new();
        for _ in 0..MAX_ENTRIES {
            cache.record(Uuid::now_v7(), 1_000, 0).unwrap();
        }
        assert_eq!(
            cache.record(Uuid::now_v7(), 1_000, 0),
            Err(ReplayError::Full)
        );
        assert_eq!(cache.len(), MAX_ENTRIES);
    }
}
