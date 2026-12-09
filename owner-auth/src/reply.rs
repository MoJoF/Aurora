//! Ответ на команду владельца.

use serde::{Deserialize, Serialize};

/// Итог обработки команды.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplyStatus {
    /// Команда исполнена.
    Ok,
    /// Команда отклонена проверкой (подпись, срок, повтор, состояние).
    Rejected,
    /// Команда принята, но исполнение завершилось с ошибкой.
    Error,
}

/// Голова журнала аудита: позволяет владельцу заметить удаление последних записей (протокол §10).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuditHead {
    pub seq: u64,
    pub hash: String,
}

/// Ответ получателя: одна строка JSON.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reply {
    pub status: ReplyStatus,
    pub message: String,
    #[serde(default)]
    pub data: serde_json::Value,
    #[serde(default)]
    pub audit_head: Option<AuditHead>,
}

impl Reply {
    /// Ответ без данных.
    #[must_use]
    pub fn new(status: ReplyStatus, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
            data: serde_json::Value::Null,
            audit_head: None,
        }
    }

    /// Добавляет данные.
    #[must_use]
    pub fn with_data(mut self, data: serde_json::Value) -> Self {
        self.data = data;
        self
    }

    /// Добавляет голову журнала аудита.
    #[must_use]
    pub fn with_audit_head(mut self, head: Option<AuditHead>) -> Self {
        self.audit_head = head;
        self
    }
}
