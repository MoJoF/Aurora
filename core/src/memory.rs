//! Компонент ядра `memory`: проверка памяти при запуске (`MEMORY_V1.md` §4.2, §11; ADR-0020).
//!
//! `initialize` загружает идентичность и память и полностью проверяет историю памяти и совпадение таблиц с
//! ней. Пустая память — нормальное состояние. Нарушение целостности — критическая ошибка.
//!
//! Ядро пока не записывает воспоминания: общения и модели, которые решали бы, что запомнить, ещё нет.

use std::str::FromStr as _;

use aurora_memory::{MemoryError, Status, VerifiedMemory};
use tracing::{error, info};

use crate::component::{BoxFuture, Component, ComponentContext, ComponentId, Health};
use crate::error::{ComponentError, ErrorCategory};
use crate::identity;
use crate::manifest::{ComponentManifest, Version};
use crate::storage::{DatabaseHandle, component_error};

/// Идентификатор компонента.
pub const COMPONENT_ID: &str = "memory";

/// Категория ошибки ядра для ошибки памяти.
pub(crate) fn memory_error(error: &MemoryError) -> ComponentError {
    let category = match error {
        // Подмена истории или таблиц, нарушение правил в истории: безопасное состояние — отказ в работе.
        MemoryError::Integrity(_) | MemoryError::Rule(_) => ErrorCategory::Critical,
        MemoryError::Identity(aurora_identity::IdentityError::NotCreated) => {
            ErrorCategory::Configuration
        }
        MemoryError::Identity(aurora_identity::IdentityError::Storage(e))
        | MemoryError::Storage(e) => return component_error(e),
        MemoryError::Identity(_) => ErrorCategory::Critical,
        MemoryError::Input(_) | MemoryError::Internal(_) => ErrorCategory::Internal,
    };
    ComponentError::new(category, error.to_string())
}

/// Компонент памяти.
pub struct MemoryComponent {
    manifest: ComponentManifest,
    db: DatabaseHandle,
    memory: Option<VerifiedMemory>,
}

impl MemoryComponent {
    /// Создаёт компонент; он зависит от `identity` (а через неё — от `storage`).
    ///
    /// # Errors
    /// [`ComponentError`] — манифест не создан (внутренняя ошибка).
    pub fn new(db: DatabaseHandle) -> Result<Self, ComponentError> {
        let internal =
            |e: &dyn std::fmt::Display| ComponentError::new(ErrorCategory::Internal, e.to_string());
        let id = ComponentId::new(COMPONENT_ID).map_err(|e| internal(&e))?;
        let identity = ComponentId::new(identity::COMPONENT_ID).map_err(|e| internal(&e))?;
        let version = Version::from_str(crate::VERSION).map_err(|e| internal(&e))?;
        let manifest = ComponentManifest::new(
            id,
            version,
            "Проверка памяти Авроры: подписанная история, совпадение воспоминаний и связей с ней",
        )
        .map_err(|e| internal(&e))?
        .with_dependencies([identity]);
        Ok(Self {
            manifest,
            db,
            memory: None,
        })
    }

    /// Проверенная память (после `initialize`).
    #[must_use]
    pub fn memory(&self) -> Option<&VerifiedMemory> {
        self.memory.as_ref()
    }
}

impl Component for MemoryComponent {
    fn manifest(&self) -> &ComponentManifest {
        &self.manifest
    }

    fn initialize(
        &mut self,
        _context: ComponentContext,
    ) -> BoxFuture<'_, Result<(), ComponentError>> {
        Box::pin(async move {
            let db = self.db.require()?;
            match aurora_memory::load(&db).await {
                Ok(loaded) => {
                    let memory = loaded.memory;
                    let counts = memory.state.counts();
                    let count = |status| counts.get(&status).copied().unwrap_or(0);
                    info!(
                        aurora_id = %memory.aurora_id,
                        events = memory.history.len(),
                        active = count(Status::Active),
                        total = memory.state.records().count(),
                        "память проверена"
                    );
                    self.memory = Some(memory);
                    Ok(())
                }
                Err(e) => {
                    error!(error = %e, "память не подтверждена, работа невозможна");
                    Err(memory_error(&e))
                }
            }
        })
    }

    fn start(&mut self) -> BoxFuture<'_, Result<(), ComponentError>> {
        Box::pin(async { Ok(()) })
    }

    fn stop(&mut self) -> BoxFuture<'_, Result<(), ComponentError>> {
        Box::pin(async { Ok(()) })
    }

    fn check_health(&mut self) -> BoxFuture<'_, Result<Health, ComponentError>> {
        Box::pin(async move {
            if self.memory.is_some() {
                Ok(Health::Healthy)
            } else {
                Err(ComponentError::new(
                    ErrorCategory::Internal,
                    "память не загружена",
                ))
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aurora_identity::IdentityError;
    use aurora_memory::{IntegrityError, RuleViolation};

    #[test]
    fn error_categories() {
        let c = |e: MemoryError| memory_error(&e).category();
        assert_eq!(
            c(MemoryError::Identity(IdentityError::NotCreated)),
            ErrorCategory::Configuration
        );
        assert_eq!(
            c(MemoryError::Integrity(IntegrityError::Orphans)),
            ErrorCategory::Critical
        );
        assert_eq!(
            c(MemoryError::Rule(RuleViolation::EraseForbidden)),
            ErrorCategory::Critical
        );
        assert_eq!(
            c(MemoryError::Storage(
                aurora_storage::StorageError::Unavailable(String::new())
            )),
            ErrorCategory::Storage
        );
    }
}
