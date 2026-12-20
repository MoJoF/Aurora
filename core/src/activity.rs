//! Текущая деятельность Авроры для панели (`COMMUNICATION_V1.md` §8).
//!
//! Пока источник один — подготовка ответа владельцу: на время обращения к модели Аврора «занята». Контракт
//! рассчитан на будущие подсистемы (задачи, агенты, инструменты, обучение, работа с файлами): они отмечают
//! начало и конец своей работы, а панель показывает то же поле `activity` в `GET /internal/v1/status`.
//!
//! Это состояние «сейчас», а не журнал: истории деятельности здесь нет (она появится вместе с целями и задачами,
//! PHASE-14…17). Несколько одновременных работ учитываются счётчиком: пока хотя бы одна идёт, Аврора занята.

use std::sync::{Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

/// Состояние деятельности.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActivityState {
    /// Аврора свободна и ждёт.
    Idle,
    /// Аврора занята: готовит ответ или выполняет задачу.
    Busy,
}

impl ActivityState {
    /// Значение в ответе API.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Busy => "busy",
        }
    }
}

/// Текущая деятельность.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Activity {
    pub state: ActivityState,
    /// Короткое описание: «Готовит ответ», «Читает статью», «Учится редактировать изображения».
    pub title: String,
    /// Подробность для панели; `None` — без подробностей.
    pub detail: Option<String>,
    /// Когда деятельность началась, мс Unix.
    pub since_ms: i64,
}

#[derive(Debug)]
struct Inner {
    busy: usize,
    current: Activity,
}

/// Доска текущей деятельности. Одна на процесс; доступна из компонента канала.
#[derive(Debug)]
pub struct ActivityBoard {
    inner: Mutex<Inner>,
}

impl Default for ActivityBoard {
    fn default() -> Self {
        Self::new()
    }
}

impl ActivityBoard {
    /// Аврора свободна.
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(Inner {
                busy: 0,
                current: idle(now_ms()),
            }),
        }
    }

    /// Отмечает начало работы; вернувшийся сторож завершает её при удалении.
    pub fn working(&self, title: impl Into<String>, detail: Option<String>) -> Working<'_> {
        let mut inner = self.lock();
        inner.busy = inner.busy.saturating_add(1);
        inner.current = Activity {
            state: ActivityState::Busy,
            title: title.into(),
            detail,
            since_ms: now_ms(),
        };
        Working { board: self }
    }

    /// Текущая деятельность.
    #[must_use]
    pub fn snapshot(&self) -> Activity {
        self.lock().current.clone()
    }

    fn finish(&self) {
        let mut inner = self.lock();
        inner.busy = inner.busy.saturating_sub(1);
        if inner.busy == 0 {
            inner.current = idle(now_ms());
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        // Отравление мьютекса не должно останавливать панель: состояние — только отображение.
        match self.inner.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }
}

/// Сторож работы: завершает деятельность при удалении (в том числе при ошибке и раннем возврате).
#[derive(Debug)]
pub struct Working<'a> {
    board: &'a ActivityBoard,
}

impl Drop for Working<'_> {
    fn drop(&mut self) {
        self.board.finish();
    }
}

fn idle(now_ms: i64) -> Activity {
    Activity {
        state: ActivityState::Idle,
        title: "Аврора свободна".to_owned(),
        detail: Some("ждёт сообщения владельца".to_owned()),
        since_ms: now_ms,
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starts_idle() {
        let board = ActivityBoard::new();
        let activity = board.snapshot();
        assert_eq!(activity.state, ActivityState::Idle);
        assert!(activity.title.contains("свободна"));
    }

    #[test]
    fn busy_while_working_and_idle_after() {
        let board = ActivityBoard::new();
        {
            let _working = board.working("Готовит ответ", Some("диалог".into()));
            let activity = board.snapshot();
            assert_eq!(activity.state, ActivityState::Busy);
            assert_eq!(activity.title, "Готовит ответ");
            assert_eq!(activity.detail.as_deref(), Some("диалог"));
        }
        assert_eq!(board.snapshot().state, ActivityState::Idle);
    }

    #[test]
    fn nested_work_keeps_busy_until_the_last_finishes() {
        let board = ActivityBoard::new();
        let first = board.working("Читает статью", None);
        {
            let _second = board.working("Готовит ответ", None);
            assert_eq!(board.snapshot().state, ActivityState::Busy);
        }
        assert_eq!(
            board.snapshot().state,
            ActivityState::Busy,
            "первая работа идёт"
        );
        drop(first);
        assert_eq!(board.snapshot().state, ActivityState::Idle);
    }

    #[test]
    fn states_are_named_for_the_api() {
        assert_eq!(ActivityState::Idle.as_str(), "idle");
        assert_eq!(ActivityState::Busy.as_str(), "busy");
    }
}
