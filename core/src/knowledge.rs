//! Компонент ядра `knowledge`: проверка знаний и опыта при запуске (`KNOWLEDGE_V1.md` §12).
//!
//! `initialize` загружает идентичность и знания и полностью проверяет историю и совпадение таблиц с ней.
//! Пустые знания — нормальное состояние. Нарушение целостности — критическая ошибка.
//!
//! Ядро пока не записывает знания: знания и опыт записывает владелец командами, Аврора — вместе с автономной
//! деятельностью.

use std::str::FromStr as _;

use aurora_knowledge::{KnowledgeError, VerifiedKnowledge};
use tracing::{error, info};

use crate::component::{BoxFuture, Component, ComponentContext, ComponentId, Health};
use crate::error::{ComponentError, ErrorCategory};
use crate::identity;
use crate::manifest::{ComponentManifest, Version};
use crate::storage::{DatabaseHandle, component_error};

/// Идентификатор компонента.
pub const COMPONENT_ID: &str = "knowledge";

/// Категория ошибки ядра для ошибки знаний.
pub(crate) fn knowledge_error(error: &KnowledgeError) -> ComponentError {
    let category = match error {
        // Подмена истории или таблиц, нарушение правил в истории: безопасное состояние — отказ в работе.
        KnowledgeError::Integrity(_) | KnowledgeError::Rule(_) => ErrorCategory::Critical,
        KnowledgeError::Identity(aurora_identity::IdentityError::NotCreated) => {
            ErrorCategory::Configuration
        }
        KnowledgeError::Identity(aurora_identity::IdentityError::Storage(e))
        | KnowledgeError::Storage(e) => return component_error(e),
        KnowledgeError::Identity(_) => ErrorCategory::Critical,
        KnowledgeError::Input(_) | KnowledgeError::Internal(_) => ErrorCategory::Internal,
    };
    ComponentError::new(category, error.to_string())
}

/// Компонент знаний и опыта.
pub struct KnowledgeComponent {
    manifest: ComponentManifest,
    db: DatabaseHandle,
    knowledge: Option<VerifiedKnowledge>,
}

impl KnowledgeComponent {
    /// Создаёт компонент; он зависит от `memory` (а через неё — от `identity`).
    ///
    /// # Errors
    /// [`ComponentError`] — манифест не создан (внутренняя ошибка).
    pub fn new(db: DatabaseHandle) -> Result<Self, ComponentError> {
        let internal =
            |e: &dyn std::fmt::Display| ComponentError::new(ErrorCategory::Internal, e.to_string());
        let id = ComponentId::new(COMPONENT_ID).map_err(|e| internal(&e))?;
        let memory = ComponentId::new(crate::memory::COMPONENT_ID).map_err(|e| internal(&e))?;
        let version = Version::from_str(crate::VERSION).map_err(|e| internal(&e))?;
        let manifest = ComponentManifest::new(
            id,
            version,
            "Проверка знаний Авроры: подписанная история, совпадение сущностей, утверждений и опыта с ней",
        )
        .map_err(|e| internal(&e))?
        .with_dependencies([memory]);
        Ok(Self {
            manifest,
            db,
            knowledge: None,
        })
    }

    /// Проверенные знания (после `initialize`).
    #[must_use]
    pub fn knowledge(&self) -> Option<&VerifiedKnowledge> {
        self.knowledge.as_ref()
    }
}

impl Component for KnowledgeComponent {
    fn manifest(&self) -> &ComponentManifest {
        &self.manifest
    }

    fn initialize(
        &mut self,
        _context: ComponentContext,
    ) -> BoxFuture<'_, Result<(), ComponentError>> {
        Box::pin(async move {
            let db = self.db.require()?;
            match aurora_knowledge::load(&db).await {
                Ok(loaded) => {
                    let knowledge = loaded.knowledge;
                    let entities = knowledge.state.entity_counts();
                    let claims = knowledge.state.claim_counts();
                    let experiences = knowledge.state.experience_counts();
                    info!(
                        aurora_id = %knowledge.aurora_id,
                        events = knowledge.history.len(),
                        entities = entities.values().sum::<usize>(),
                        claims = claims.values().sum::<usize>() + 0,
                        experiences = experiences.values().sum::<usize>(),
                        "знания проверены"
                    );
                    self.knowledge = Some(knowledge);
                    Ok(())
                }
                Err(e) => {
                    error!(error = %e, "знания не подтверждены, работа невозможна");
                    Err(knowledge_error(&e))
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
            if self.knowledge.is_some() {
                Ok(Health::Healthy)
            } else {
                Err(ComponentError::new(
                    ErrorCategory::Internal,
                    "знания не загружены",
                ))
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aurora_identity::IdentityError;
    use aurora_knowledge::{IntegrityError, RuleViolation};

    #[test]
    fn error_categories() {
        let c = |e: KnowledgeError| knowledge_error(&e).category();
        assert_eq!(
            c(KnowledgeError::Identity(IdentityError::NotCreated)),
            ErrorCategory::Configuration
        );
        assert_eq!(
            c(KnowledgeError::Integrity(IntegrityError::Orphans)),
            ErrorCategory::Critical
        );
        assert_eq!(
            c(KnowledgeError::Rule(RuleViolation::EraseForbidden)),
            ErrorCategory::Critical
        );
        assert_eq!(
            c(KnowledgeError::Storage(
                aurora_storage::StorageError::Unavailable(String::new())
            )),
            ErrorCategory::Storage
        );
    }
}
