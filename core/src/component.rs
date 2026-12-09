//! Базовый интерфейс компонента и его жизненный цикл (`CORE_ARCHITECTURE.md` §6.2–6.3).
//!
//! Переходы состояний проверяются явно: недопустимый переход — ошибка, а не молчаливое
//! изменение. Реестр модулей, зависимости и мониторинг состояния — PHASE-02.

use std::fmt;
use std::future::Future;
use std::pin::Pin;

use crate::error::ComponentError;

/// Упакованный future: делает трейт [`Component`] пригодным для `dyn` без макросов.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Максимальная длина идентификатора компонента.
const MAX_ID_LEN: usize = 64;

/// Идентификатор компонента: `a-z`, `0-9`, `-`, `.`, начинается с буквы, до 64 символов.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ComponentId(String);

/// Некорректный идентификатор компонента.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("некорректный идентификатор компонента `{value}`: {reason}")]
pub struct InvalidComponentId {
    value: String,
    reason: &'static str,
}

impl ComponentId {
    /// Создаёт идентификатор с проверкой формата.
    pub fn new(value: impl Into<String>) -> Result<Self, InvalidComponentId> {
        let value = value.into();
        let invalid = |reason| InvalidComponentId {
            value: value.clone(),
            reason,
        };
        if value.is_empty() || value.len() > MAX_ID_LEN {
            return Err(invalid("длина должна быть от 1 до 64 символов"));
        }
        if !value.starts_with(|c: char| c.is_ascii_lowercase()) {
            return Err(invalid("должен начинаться со строчной латинской буквы"));
        }
        let allowed =
            |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '.';
        if !value.chars().all(allowed) {
            return Err(invalid("допустимы только a-z, 0-9, '-' и '.'"));
        }
        Ok(Self(value))
    }

    /// Строковое представление.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ComponentId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Состояние жизненного цикла компонента.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ComponentState {
    Registered,
    Initializing,
    Starting,
    Active,
    Degraded,
    Stopping,
    Stopped,
    Failed,
    Disabled,
}

impl ComponentState {
    /// Разрешён ли переход в состояние `next`.
    ///
    /// Перезапуск возможен только через `Stopped`; из `Failed` компонент не
    /// возобновляет работу автоматически (`CORE_ARCHITECTURE.md` §6.3).
    pub const fn can_transition_to(self, next: Self) -> bool {
        use ComponentState::*;
        matches!(
            (self, next),
            (Registered, Initializing | Disabled)
                | (Initializing, Starting | Stopping | Failed)
                | (Starting, Active | Failed)
                | (Active, Degraded | Stopping | Failed)
                | (Degraded, Active | Stopping | Failed)
                | (Stopping, Stopped | Failed)
                | (Stopped, Initializing | Disabled)
                | (Failed, Stopped | Disabled)
                | (Disabled, Registered)
        )
    }

    /// Нужно ли вызывать `stop` у компонента в этом состоянии при остановке системы.
    pub const fn requires_stop(self) -> bool {
        matches!(self, Self::Initializing | Self::Active | Self::Degraded)
    }
}

/// Компонент Авроры, управляемый ядром.
///
/// Порядок вызовов: `initialize` → `start` → … → `stop`. Ядро гарантирует, что
/// методы не вызываются конкурентно и что `stop` вызывается только после успешного
/// `initialize`. Каждый вызов ограничен тайм-аутом ядра.
pub trait Component: Send {
    /// Постоянный идентификатор компонента.
    fn id(&self) -> &ComponentId;

    /// Обязательные зависимости: компоненты, которые должны быть запущены раньше
    /// этого и остановлены позже. Список не должен меняться после добавления
    /// компонента в ядро. По умолчанию зависимостей нет.
    fn dependencies(&self) -> &[ComponentId] {
        &[]
    }

    /// Подготовка ресурсов без начала деятельности.
    fn initialize(&mut self) -> BoxFuture<'_, Result<(), ComponentError>>;

    /// Начало работы.
    fn start(&mut self) -> BoxFuture<'_, Result<(), ComponentError>>;

    /// Штатная остановка: завершить или сохранить текущие операции и освободить ресурсы.
    fn stop(&mut self) -> BoxFuture<'_, Result<(), ComponentError>>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use ComponentState::*;

    const ALL: [ComponentState; 9] = [
        Registered,
        Initializing,
        Starting,
        Active,
        Degraded,
        Stopping,
        Stopped,
        Failed,
        Disabled,
    ];

    #[test]
    fn valid_ids() {
        for id in ["core", "memory", "ai-gateway", "agent.research-1"] {
            assert!(ComponentId::new(id).is_ok(), "{id}");
        }
    }

    #[test]
    fn invalid_ids() {
        let too_long = "a".repeat(65);
        for id in [
            "",
            "Memory",
            "1core",
            "-core",
            "core module",
            "ядро",
            too_long.as_str(),
        ] {
            assert!(ComponentId::new(id).is_err(), "{id}");
        }
    }

    #[test]
    fn normal_lifecycle_is_allowed() {
        let path = [
            Registered,
            Initializing,
            Starting,
            Active,
            Stopping,
            Stopped,
            Initializing,
        ];
        for pair in path.windows(2) {
            assert!(
                pair[0].can_transition_to(pair[1]),
                "{:?} -> {:?}",
                pair[0],
                pair[1]
            );
        }
    }

    #[test]
    fn failed_component_does_not_resume_by_itself() {
        for next in [Initializing, Starting, Active, Degraded] {
            assert!(!Failed.can_transition_to(next), "Failed -> {next:?}");
        }
    }

    #[test]
    fn no_self_transitions() {
        for s in ALL {
            assert!(!s.can_transition_to(s), "{s:?}");
        }
    }

    #[test]
    fn active_cannot_skip_stopping() {
        assert!(!Active.can_transition_to(Stopped));
        assert!(!Starting.can_transition_to(Stopped));
    }
}
