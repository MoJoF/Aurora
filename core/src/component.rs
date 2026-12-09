//! Базовый интерфейс компонента и его жизненный цикл (`CORE_ARCHITECTURE.md` §6.2–6.3).
//!
//! Переходы состояний проверяются явно: недопустимый переход — ошибка, а не молчаливое
//! изменение. Сведения о компоненте — в манифесте (`manifest.rs`).

use std::fmt;
use std::future::Future;
use std::pin::Pin;

use crate::error::ComponentError;
use crate::event::{EventBus, EventFilter, EventPublisher, Subscription};
use crate::manifest::ComponentManifest;
use crate::state::StateView;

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

    /// Зарезервированный идентификатор, заданный самим ядром.
    pub(crate) fn reserved(value: &'static str) -> Self {
        debug_assert!(
            Self::new(value).is_ok(),
            "некорректный зарезервированный id"
        );
        Self(value.to_owned())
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

/// Результат проверки состояния работающего компонента (`CORE_ARCHITECTURE.md` §14).
///
/// Неисправность сообщается ошибкой [`ComponentError`]: её категория определяет,
/// поможет ли перезапуск.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Health {
    /// Компонент полностью работоспособен.
    Healthy,
    /// Компонент работает с ограничениями; причина попадает в журнал и события.
    Degraded(String),
}

/// Права, которые ядро выдаёт компоненту при инициализации.
///
/// Компонент получает только то, что здесь есть: публикацию событий от своего
/// имени, подписку на события и чтение состояния системы (`CORE_ARCHITECTURE.md` §7.3). Права проверки
/// полномочий и доступ к хранилищам добавятся в PHASE-03/04.
#[derive(Debug, Clone)]
pub struct ComponentContext {
    publisher: EventPublisher,
    bus: EventBus,
    state: StateView,
}

impl ComponentContext {
    pub(crate) fn new(publisher: EventPublisher, bus: EventBus, state: StateView) -> Self {
        Self {
            publisher,
            bus,
            state,
        }
    }

    /// Состояние системы и компонентов, только чтение.
    pub fn state(&self) -> &StateView {
        &self.state
    }

    /// Идентификатор компонента, которому выдан контекст.
    pub fn component_id(&self) -> &ComponentId {
        self.publisher.source()
    }

    /// Публикатор событий от имени компонента; можно клонировать в задачи.
    pub fn publisher(&self) -> &EventPublisher {
        &self.publisher
    }

    /// Подписка на события.
    pub fn subscribe(&self, filter: EventFilter) -> Subscription {
        self.bus.subscribe(self.component_id().clone(), filter)
    }
}

/// Компонент Авроры, управляемый ядром.
///
/// Порядок вызовов: `initialize` → `start` → … → `stop`. Ядро гарантирует, что
/// методы не вызываются конкурентно и что `stop` вызывается только после успешного
/// `initialize`. Каждый вызов ограничен тайм-аутом ядра.
pub trait Component: Send {
    /// Манифест: идентификатор, версия, назначение, зависимости.
    ///
    /// Ядро копирует манифест при регистрации; последующие изменения не учитываются.
    fn manifest(&self) -> &ComponentManifest;

    /// Подготовка ресурсов без начала деятельности. `context` — права, выданные
    /// ядром на время работы; компонент хранит его, если они нужны.
    fn initialize(
        &mut self,
        context: ComponentContext,
    ) -> BoxFuture<'_, Result<(), ComponentError>>;

    /// Начало работы.
    fn start(&mut self) -> BoxFuture<'_, Result<(), ComponentError>>;

    /// Штатная остановка: завершить или сохранить текущие операции и освободить ресурсы.
    fn stop(&mut self) -> BoxFuture<'_, Result<(), ComponentError>>;

    /// Проверка состояния работающего компонента. Вызывается периодически, только
    /// в состояниях `Active`/`Degraded`, с тем же тайм-аутом, что и остальные операции.
    /// Обязательна: успешный запуск ещё не означает исправность (§6.3).
    fn check_health(&mut self) -> BoxFuture<'_, Result<Health, ComponentError>>;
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
