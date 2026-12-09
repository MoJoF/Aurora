//! Компонент ядра `identity`: идентичность при запуске и экземпляр ядра как её представитель
//! (`IDENTITY_V1.md` §6, §8, §9; ADR-0015, ADR-0016).
//!
//! - `initialize` — загрузка идентичности, полная проверка истории и якоря доверия (ключ из секрета ядра
//!   должен быть текущим ключом идентичности). Нет идентичности — запуск отклоняется (её создаёт только
//!   владелец); нарушение целостности или чужой ключ — запуск отклоняется как критическая ошибка;
//! - `start` — регистрация экземпляра с `aurora_id`;
//! - `check_health` — отметка экземпляра;
//! - `stop` — отметка штатной остановки.
//!
//! Ядро никогда не создаёт и не изменяет идентичность.

use std::str::FromStr as _;

use aurora_identity::{IdentityError, IdentitySigningKey, VerifiedIdentity};
use aurora_storage::system::{Instance, InstanceEnvironment, NewInstance, NodeName};
use tracing::{error, info, warn};

use crate::component::{BoxFuture, Component, ComponentContext, ComponentId, Health};
use crate::error::{ComponentError, ErrorCategory};
use crate::manifest::{ComponentManifest, Version};
use crate::storage::{self, DatabaseHandle, component_error};

/// Секрет с закрытым ключом Авроры.
pub const ENV_IDENTITY_KEY: &str = "AURORA_IDENTITY_KEY";
/// Идентификатор компонента.
pub const COMPONENT_ID: &str = "identity";

/// Категория ошибки ядра для ошибки идентичности.
fn identity_error(error: &IdentityError) -> ComponentError {
    let category = match error {
        // Создать идентичность может только владелец: перезапуск бесполезен.
        IdentityError::NotCreated => ErrorCategory::Configuration,
        // Подмена или чужой ключ: безопасное состояние версии 1 — отказ в работе (IDENTITY_V1.md §6).
        IdentityError::Integrity(_) | IdentityError::Key(_) | IdentityError::KeyReused(_) => {
            ErrorCategory::Critical
        }
        IdentityError::Storage(e) => return component_error(e),
        IdentityError::AlreadyExists(_) | IdentityError::Internal(_) => ErrorCategory::Internal,
    };
    ComponentError::new(category, error.to_string())
}

/// Компонент идентичности.
pub struct IdentityComponent {
    manifest: ComponentManifest,
    key: IdentitySigningKey,
    db: DatabaseHandle,
    environment: InstanceEnvironment,
    node: NodeName,
    identity: Option<VerifiedIdentity>,
    instance: Option<Instance>,
}

impl IdentityComponent {
    /// Создаёт компонент; он зависит от `storage`.
    ///
    /// # Errors
    /// [`ComponentError`] — манифест не создан (внутренняя ошибка).
    pub fn new(
        key: IdentitySigningKey,
        db: DatabaseHandle,
        environment: InstanceEnvironment,
        node: NodeName,
    ) -> Result<Self, ComponentError> {
        let internal =
            |e: &dyn std::fmt::Display| ComponentError::new(ErrorCategory::Internal, e.to_string());
        let id = ComponentId::new(COMPONENT_ID).map_err(|e| internal(&e))?;
        let storage = ComponentId::new(storage::COMPONENT_ID).map_err(|e| internal(&e))?;
        let version = Version::from_str(crate::VERSION).map_err(|e| internal(&e))?;
        let manifest = ComponentManifest::new(
            id,
            version,
            "Проверка идентичности Авроры и учёт экземпляра ядра",
        )
        .map_err(|e| internal(&e))?
        .with_dependencies([storage]);
        Ok(Self {
            manifest,
            key,
            db,
            environment,
            node,
            identity: None,
            instance: None,
        })
    }

    /// Проверенная идентичность (после `initialize`).
    #[must_use]
    pub fn identity(&self) -> Option<&VerifiedIdentity> {
        self.identity.as_ref()
    }

    /// Зарегистрированный экземпляр (после `start`).
    #[must_use]
    pub fn instance(&self) -> Option<&Instance> {
        self.instance.as_ref()
    }
}

impl Component for IdentityComponent {
    fn manifest(&self) -> &ComponentManifest {
        &self.manifest
    }

    fn initialize(
        &mut self,
        _context: ComponentContext,
    ) -> BoxFuture<'_, Result<(), ComponentError>> {
        Box::pin(async move {
            let db = self.db.require()?;
            let result = match aurora_identity::load(&db).await {
                Ok(Some(identity)) => identity
                    .check_key(&self.key)
                    .map(|()| identity)
                    .map_err(IdentityError::from),
                Ok(None) => Err(IdentityError::NotCreated),
                Err(e) => Err(e),
            };
            match result {
                Ok(identity) => {
                    info!(
                        aurora_id = %identity.aurora_id,
                        identity_version = identity.identity_version,
                        key_version = identity.key_version(),
                        "идентичность проверена"
                    );
                    self.identity = Some(identity);
                    Ok(())
                }
                Err(e) => {
                    error!(error = %e, "идентичность не подтверждена, работа невозможна");
                    Err(identity_error(&e))
                }
            }
        })
    }

    fn start(&mut self) -> BoxFuture<'_, Result<(), ComponentError>> {
        Box::pin(async move {
            let aurora_id = self
                .identity
                .as_ref()
                .map(|identity| identity.aurora_id)
                .ok_or_else(|| {
                    ComponentError::new(ErrorCategory::Internal, "идентичность не проверена")
                })?;
            let new = NewInstance {
                aurora_id,
                environment: self.environment,
                node: self.node.clone(),
                core_version: crate::VERSION.to_owned(),
            };
            let db = self.db.require()?;
            let mut tx = db.begin().await.map_err(|e| component_error(&e))?;
            let instance = tx
                .instances()
                .register(&new)
                .await
                .map_err(|e| component_error(&e))?;
            tx.commit().await.map_err(|e| component_error(&e))?;
            info!(instance_id = %instance.id, %aurora_id, node = %self.node, "экземпляр зарегистрирован");
            self.instance = Some(instance);
            Ok(())
        })
    }

    fn stop(&mut self) -> BoxFuture<'_, Result<(), ComponentError>> {
        Box::pin(async move {
            let (Some(instance), Some(db)) = (self.instance.take(), self.db.get()) else {
                return Ok(());
            };
            let result = async {
                let mut tx = db.begin().await?;
                tx.instances()
                    .mark_stopped(instance.id, instance.version)
                    .await?;
                tx.commit().await
            }
            .await;
            match result {
                Ok(()) => info!(instance_id = %instance.id, "экземпляр отмечен остановленным"),
                // Остановка продолжается в любом случае.
                Err(e) => {
                    warn!(instance_id = %instance.id, error = %e, "не удалось отметить остановку экземпляра");
                }
            }
            Ok(())
        })
    }

    fn check_health(&mut self) -> BoxFuture<'_, Result<Health, ComponentError>> {
        Box::pin(async move {
            let instance = self.instance.as_ref().ok_or_else(|| {
                ComponentError::new(ErrorCategory::Internal, "экземпляр не зарегистрирован")
            })?;
            let (id, version) = (instance.id, instance.version);
            let db = self.db.require()?;
            let mut tx = db.begin().await.map_err(|e| component_error(&e))?;
            let updated = tx
                .instances()
                .heartbeat(id, version)
                .await
                .map_err(|e| component_error(&e))?;
            tx.commit().await.map_err(|e| component_error(&e))?;
            self.instance = Some(updated);
            Ok(Health::Healthy)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aurora_identity::{IntegrityError, KeyMismatch};

    #[test]
    fn error_categories() {
        let c = |e: IdentityError| identity_error(&e).category();
        assert_eq!(c(IdentityError::NotCreated), ErrorCategory::Configuration);
        assert_eq!(
            c(IdentityError::Integrity(IntegrityError::EmptyHistory)),
            ErrorCategory::Critical
        );
        assert_eq!(
            c(IdentityError::Key(KeyMismatch::Unknown { current: 1 })),
            ErrorCategory::Critical
        );
        assert_eq!(
            c(IdentityError::Storage(
                aurora_storage::StorageError::Unavailable(String::new())
            )),
            ErrorCategory::Storage
        );
    }
}
