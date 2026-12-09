//! State Manager — согласованный снимок общесистемного состояния
//! (`CORE_ARCHITECTURE.md` §9).
//!
//! Снимок содержит состояние системы и каждого зарегистрированного компонента.
//! Изменяет его только ядро; компоненты и наблюдатели получают [`StateView`] —
//! доступ только на чтение. Каждое изменение увеличивает номер ревизии.
//!
//! State Manager не хранит данные подсистем (память, личность, финансы — §9.3).
//! Сохранение критических изменений в постоянном хранилище (§9.4) — PHASE-04.
//! Активные процессы, задачи, ресурсы и предупреждения (§9.2) появятся вместе
//! с соответствующими компонентами.

use tokio::sync::watch;

use crate::component::{ComponentId, ComponentState};
use crate::lifecycle::SystemState;
use crate::manifest::Version;

/// Состояние одного компонента в снимке.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComponentStatus {
    pub id: ComponentId,
    pub version: Version,
    pub state: ComponentState,
}

/// Снимок состояния системы.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemSnapshot {
    /// Номер ревизии: растёт с каждым изменением.
    pub revision: u64,
    pub system: SystemState,
    /// Компоненты в порядке регистрации.
    pub components: Vec<ComponentStatus>,
}

impl SystemSnapshot {
    /// Состояние компонента по идентификатору.
    pub fn component(&self, id: &ComponentId) -> Option<&ComponentStatus> {
        self.components.iter().find(|c| &c.id == id)
    }

    /// Компоненты в указанном состоянии.
    pub fn in_state(&self, state: ComponentState) -> impl Iterator<Item = &ComponentStatus> {
        self.components.iter().filter(move |c| c.state == state)
    }
}

/// Владелец снимка. Принадлежит ядру.
#[derive(Debug)]
pub(crate) struct StateManager {
    sender: watch::Sender<SystemSnapshot>,
}

impl StateManager {
    pub(crate) fn new() -> Self {
        let (sender, _) = watch::channel(SystemSnapshot {
            revision: 0,
            system: SystemState::Uninitialized,
            components: Vec::new(),
        });
        Self { sender }
    }

    pub(crate) fn view(&self) -> StateView {
        StateView {
            receiver: self.sender.subscribe(),
        }
    }

    pub(crate) fn set_system(&self, state: SystemState) {
        self.modify(|s| s.system = state);
    }

    pub(crate) fn add_component(&self, id: ComponentId, version: Version) {
        self.modify(|s| {
            s.components.push(ComponentStatus {
                id,
                version,
                state: ComponentState::Registered,
            });
        });
    }

    pub(crate) fn set_component(&self, id: &ComponentId, state: ComponentState) {
        self.modify(|s| {
            if let Some(c) = s.components.iter_mut().find(|c| &c.id == id) {
                c.state = state;
            }
        });
    }

    fn modify(&self, change: impl FnOnce(&mut SystemSnapshot)) {
        // `send_modify` обновляет значение и при отсутствии читателей.
        self.sender.send_modify(|s| {
            change(s);
            s.revision += 1;
        });
    }
}

/// Доступ к состоянию системы только на чтение.
#[derive(Debug, Clone)]
pub struct StateView {
    receiver: watch::Receiver<SystemSnapshot>,
}

impl StateView {
    /// Текущий снимок.
    pub fn snapshot(&self) -> SystemSnapshot {
        self.receiver.borrow().clone()
    }

    /// Ждёт следующего изменения и возвращает новый снимок. Промежуточные
    /// изменения могут быть объединены: гарантируется только актуальность.
    /// `None` — ядро завершило работу и изменений больше не будет.
    pub async fn changed(&mut self) -> Option<SystemSnapshot> {
        self.receiver.changed().await.ok()?;
        Some(self.receiver.borrow_and_update().clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(s: &str) -> ComponentId {
        ComponentId::new(s).unwrap()
    }

    #[test]
    fn tracks_system_and_components() {
        let manager = StateManager::new();
        let view = manager.view();
        assert_eq!(view.snapshot().revision, 0);

        manager.add_component(id("memory"), Version::new(0, 1, 0));
        manager.set_system(SystemState::Initializing);
        manager.set_component(&id("memory"), ComponentState::Initializing);

        let snap = view.snapshot();
        assert_eq!(snap.revision, 3);
        assert_eq!(snap.system, SystemState::Initializing);
        assert_eq!(
            snap.component(&id("memory")).map(|c| c.state),
            Some(ComponentState::Initializing)
        );
        assert_eq!(snap.in_state(ComponentState::Initializing).count(), 1);
    }

    #[test]
    fn unknown_component_update_is_ignored() {
        let manager = StateManager::new();
        manager.set_component(&id("ghost"), ComponentState::Active);
        let snap = manager.view().snapshot();
        assert!(snap.components.is_empty());
    }

    #[tokio::test]
    async fn view_is_notified_and_closes_with_core() {
        let manager = StateManager::new();
        let mut view = manager.view();
        manager.set_system(SystemState::Initializing);
        let snap = view.changed().await.unwrap();
        assert_eq!(snap.system, SystemState::Initializing);

        drop(manager);
        assert!(view.changed().await.is_none());
    }
}
