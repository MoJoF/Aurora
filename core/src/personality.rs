//! Компонент ядра `personality`: личность при запуске (`PERSONALITY_V1.md` §5, §7; ADR-0018).
//!
//! `initialize` загружает идентичность и историю личности, проверяет историю (цепочка, подписи ключами
//! идентичности, правила изменения) и собирает профиль. Нет личности — запуск отклоняется: начальный профиль
//! создаёт только владелец. Нарушение целостности — критическая ошибка.
//!
//! Ядро личность не создаёт и не изменяет: механизма, который принимал бы такие решения, ещё нет.

use std::str::FromStr as _;

use aurora_personality::{PersonalityError, VerifiedPersonality};
use tracing::{error, info};

use crate::component::{BoxFuture, Component, ComponentContext, ComponentId, Health};
use crate::error::{ComponentError, ErrorCategory};
use crate::identity;
use crate::manifest::{ComponentManifest, Version};
use crate::storage::{DatabaseHandle, component_error};

/// Идентификатор компонента.
pub const COMPONENT_ID: &str = "personality";

/// Категория ошибки ядра для ошибки личности.
pub(crate) fn personality_error(error: &PersonalityError) -> ComponentError {
    let category = match error {
        // Создать начальный профиль может только владелец: перезапуск бесполезен.
        PersonalityError::NotCreated => ErrorCategory::Configuration,
        // Подмена истории или нарушение правил в ней: безопасное состояние версии 1 — отказ в работе.
        PersonalityError::Integrity(_) | PersonalityError::Rule(_) => ErrorCategory::Critical,
        // Идентичность проверяет компонент `identity`, который запускается раньше; здесь та же оценка.
        PersonalityError::Identity(aurora_identity::IdentityError::NotCreated) => {
            ErrorCategory::Configuration
        }
        PersonalityError::Identity(aurora_identity::IdentityError::Storage(e))
        | PersonalityError::Storage(e) => return component_error(e),
        PersonalityError::Identity(_) => ErrorCategory::Critical,
        PersonalityError::AlreadyExists | PersonalityError::Internal(_) => ErrorCategory::Internal,
    };
    ComponentError::new(category, error.to_string())
}

/// Компонент личности.
pub struct PersonalityComponent {
    manifest: ComponentManifest,
    db: DatabaseHandle,
    personality: Option<VerifiedPersonality>,
}

impl PersonalityComponent {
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
            "Проверка личности Авроры и сборка её профиля из истории изменений",
        )
        .map_err(|e| internal(&e))?
        .with_dependencies([identity]);
        Ok(Self {
            manifest,
            db,
            personality: None,
        })
    }

    /// Проверенная личность (после `initialize`).
    #[must_use]
    pub fn personality(&self) -> Option<&VerifiedPersonality> {
        self.personality.as_ref()
    }
}

impl Component for PersonalityComponent {
    fn manifest(&self) -> &ComponentManifest {
        &self.manifest
    }

    fn initialize(
        &mut self,
        _context: ComponentContext,
    ) -> BoxFuture<'_, Result<(), ComponentError>> {
        Box::pin(async move {
            let db = self.db.require()?;
            let result = aurora_personality::load(&db)
                .await
                .and_then(|loaded| loaded.personality.ok_or(PersonalityError::NotCreated));
            match result {
                Ok(personality) => {
                    info!(
                        aurora_id = %personality.aurora_id,
                        profile_version = personality.profile_version,
                        elements = personality.profile.elements().count(),
                        "личность проверена"
                    );
                    self.personality = Some(personality);
                    Ok(())
                }
                Err(e) => {
                    error!(error = %e, "личность не подтверждена, работа невозможна");
                    Err(personality_error(&e))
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
            if self.personality.is_some() {
                Ok(Health::Healthy)
            } else {
                Err(ComponentError::new(
                    ErrorCategory::Internal,
                    "личность не загружена",
                ))
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aurora_identity::IdentityError;
    use aurora_personality::{IntegrityError, RuleViolation};

    #[test]
    fn error_categories() {
        let c = |e: PersonalityError| personality_error(&e).category();
        assert_eq!(
            c(PersonalityError::NotCreated),
            ErrorCategory::Configuration
        );
        assert_eq!(
            c(PersonalityError::Identity(IdentityError::NotCreated)),
            ErrorCategory::Configuration
        );
        assert_eq!(
            c(PersonalityError::Integrity(IntegrityError::MissingHead)),
            ErrorCategory::Critical
        );
        assert_eq!(
            c(PersonalityError::Rule(RuleViolation::NoChange)),
            ErrorCategory::Critical
        );
        assert_eq!(
            c(PersonalityError::Storage(
                aurora_storage::StorageError::Unavailable(String::new())
            )),
            ErrorCategory::Storage
        );
    }
}
