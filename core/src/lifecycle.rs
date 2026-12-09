//! Состояния системы (`CORE_ARCHITECTURE.md` §6.1) и допустимые переходы между ними.

/// Состояние системы в целом.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SystemState {
    Uninitialized,
    Initializing,
    Recovering,
    Starting,
    Ready,
    Running,
    Degraded,
    Maintenance,
    ShuttingDown,
    Stopped,
    Failed,
}

impl SystemState {
    /// Разрешён ли переход в состояние `next`.
    ///
    /// `Stopped` и `Failed` — конечные: новый запуск означает новый процесс,
    /// а не возврат старого (запрет автоматического возобновления, §6.3).
    /// Ошибка запуска проходит через `ShuttingDown`, чтобы остановить уже
    /// запущенные компоненты, и затем приводит к `Failed`.
    pub const fn can_transition_to(self, next: Self) -> bool {
        use SystemState::*;
        matches!(
            (self, next),
            (Uninitialized, Initializing)
                | (Initializing, Recovering | Starting | ShuttingDown | Failed)
                | (Recovering, Starting | ShuttingDown | Failed)
                | (Starting, Ready | ShuttingDown | Failed)
                | (Ready, Running | ShuttingDown | Failed)
                | (Running, Degraded | Maintenance | ShuttingDown | Failed)
                | (Degraded, Running | Maintenance | ShuttingDown | Failed)
                | (Maintenance, Running | ShuttingDown | Failed)
                | (ShuttingDown, Stopped | Failed)
        )
    }

    /// Можно ли выполнять обычные задачи в этом состоянии.
    pub const fn accepts_work(self) -> bool {
        matches!(self, Self::Running | Self::Degraded)
    }
}

#[cfg(test)]
mod tests {
    use super::SystemState::*;

    #[test]
    fn normal_path_is_allowed() {
        let path = [
            Uninitialized,
            Initializing,
            Starting,
            Ready,
            Running,
            ShuttingDown,
            Stopped,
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
    fn terminal_states_have_no_exits() {
        let all = [
            Uninitialized,
            Initializing,
            Recovering,
            Starting,
            Ready,
            Running,
            Degraded,
            Maintenance,
            ShuttingDown,
            Stopped,
            Failed,
        ];
        for next in all {
            assert!(!Stopped.can_transition_to(next), "Stopped -> {next:?}");
            assert!(!Failed.can_transition_to(next), "Failed -> {next:?}");
        }
    }

    #[test]
    fn work_is_not_accepted_before_running() {
        for s in [
            Uninitialized,
            Initializing,
            Recovering,
            Starting,
            Ready,
            ShuttingDown,
            Stopped,
            Failed,
        ] {
            assert!(!s.accepts_work(), "{s:?}");
        }
        assert!(Running.accepts_work());
    }
}
