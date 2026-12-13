//! Учётные данные владельца, вход и сессии (`COMMUNICATION_V1.md` §7).
//!
//! Правила сроков и блокировок — чистые функции: время передаёт вызывающий, поэтому они проверяются без базы
//! и без часов. Вход не выдаёт, чем именно он неверен: неверный пароль и неверный код дают один ответ.

use std::time::Duration;

use aurora_storage::web::{OwnerRow, SessionRow};
use aurora_storage::{Database, StorageError};

use crate::cookie;
use crate::password;
use crate::secretbox::SecretBox;
use crate::totp;

/// Неудачных попыток подряд до блокировки.
pub const MAX_FAILURES: i32 = 5;
/// Первая блокировка, секунды; далее удваивается.
pub const BASE_LOCK_SECS: i64 = 60;
/// Предел блокировки, секунды.
pub const MAX_LOCK_SECS: i64 = 3600;

/// Сроки сессий.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionPolicy {
    /// Завершение после столького времени без обращений.
    pub idle: Duration,
    /// Завершение не позже этого времени после входа.
    pub max: Duration,
}

impl SessionPolicy {
    /// Когда истекает сессия при обращении в `now_ms`. `None` — сессия уже недействительна.
    #[must_use]
    pub fn expires_at(&self, created_ms: i64, now_ms: i64) -> Option<i64> {
        let max = i64::try_from(self.max.as_millis()).unwrap_or(i64::MAX);
        let idle = i64::try_from(self.idle.as_millis()).unwrap_or(i64::MAX);
        let hard_limit = created_ms.checked_add(max)?;
        if now_ms >= hard_limit || now_ms < created_ms {
            return None;
        }
        Some(now_ms.saturating_add(idle).min(hard_limit))
    }

    /// Прошло ли больше `idle` с последнего обращения: тогда сессия завершена.
    #[must_use]
    pub fn idle_expired(&self, last_seen_ms: i64, now_ms: i64) -> bool {
        let idle = i64::try_from(self.idle.as_millis()).unwrap_or(i64::MAX);
        now_ms.saturating_sub(last_seen_ms) > idle
    }
}

/// Момент снятия блокировки после `failures` неудач подряд: 1 минута, затем удвоение до 1 часа.
#[must_use]
pub fn locked_until(failures: i32, now_ms: i64) -> Option<i64> {
    if failures < MAX_FAILURES {
        return None;
    }
    let shift = u32::try_from(failures - MAX_FAILURES).unwrap_or(16).min(16);
    let seconds = (BASE_LOCK_SECS << shift).min(MAX_LOCK_SECS);
    Some(now_ms.saturating_add(seconds * 1000))
}

/// Вход не выполнен.
#[derive(Debug, thiserror::Error)]
pub enum LoginError {
    #[error("вход не настроен: выполните aurora-web owner init")]
    NotConfigured,
    #[error("вход временно заблокирован: повторите через {seconds} с")]
    Locked { seconds: i64 },
    #[error("неверный пароль или код")]
    InvalidCredentials,
    #[error("ошибка хранения: {0}")]
    Storage(#[from] StorageError),
    /// Данные учётных записей повреждены (ключ шифрования не тот, секрет TOTP испорчен).
    #[error("учётные данные повреждены: {0}")]
    Damaged(String),
}

/// Настройка учётных данных: адрес для приложения-аутентификатора.
#[derive(Debug)]
pub struct Setup {
    pub otpauth_url: String,
    /// Секрет TOTP на время настройки: печатается один раз, в базу попадает только зашифрованным.
    pub secret: zeroize::Zeroizing<Vec<u8>>,
}

/// Настройка не выполнена.
#[derive(Debug, thiserror::Error)]
pub enum SetupError {
    #[error("вход уже настроен: для новых пароля и кода выполните aurora-web owner reset")]
    AlreadyConfigured,
    #[error("{0}")]
    Password(#[from] password::PasswordError),
    #[error("ошибка хранения: {0}")]
    Storage(#[from] StorageError),
    #[error("{0}")]
    Internal(String),
}

/// Выданная сессия.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Login {
    pub token: [u8; cookie::TOKEN_LEN],
    pub expires_at_ms: i64,
}

/// Действующая сессия.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionInfo {
    pub created_at_ms: i64,
    pub last_seen_at_ms: i64,
    pub expires_at_ms: i64,
    pub user_agent: Option<String>,
}

/// Учётные данные владельца и сессии.
pub struct Accounts {
    db: Database,
    key: SecretBox,
    policy: SessionPolicy,
}

impl Accounts {
    #[must_use]
    pub fn new(db: Database, key: SecretBox, policy: SessionPolicy) -> Self {
        Self { db, key, policy }
    }

    /// База адаптера (для команд владельца и подсистемы уведомлений).
    #[must_use]
    pub fn db(&self) -> &Database {
        &self.db
    }

    /// Сроки сессий.
    #[must_use]
    pub fn policy(&self) -> SessionPolicy {
        self.policy
    }

    /// Задаёт пароль и секрет TOTP. `reset` разрешает перезаписать настроенные данные и завершает все сессии.
    ///
    /// # Errors
    /// [`SetupError::AlreadyConfigured`] — `owner init` при настроенных данных;
    /// [`SetupError::Password`] — пароль не проходит правила; [`SetupError::Storage`] — ошибки базы.
    pub async fn setup(&self, password: &str, reset: bool) -> Result<Setup, SetupError> {
        let password_hash = password::hash(password)?;
        let secret = totp::random_secret().map_err(|e| SetupError::Internal(e.to_string()))?;
        let sealed = self
            .key
            .seal(&secret)
            .map_err(|e| SetupError::Internal(e.to_string()))?;
        let otpauth_url = totp::otpauth_url(&secret);

        let mut tx = self.db.begin().await?;
        let exists = tx.web().owner().await?.is_some();
        if exists && !reset {
            tx.rollback().await?;
            return Err(SetupError::AlreadyConfigured);
        }
        tx.web().set_owner(&password_hash, &sealed).await?;
        tx.web().delete_all_sessions().await?;
        tx.web()
            .record_auth_event(if reset { "owner_reset" } else { "owner_init" }, None, None)
            .await?;
        tx.commit().await?;
        Ok(Setup {
            otpauth_url,
            secret,
        })
    }

    /// Вход по паролю и коду. Успешный вход сбрасывает счётчик неудач; каждый код принимается один раз.
    ///
    /// # Errors
    /// [`LoginError`] — вход не настроен, заблокирован, данные неверны или база недоступна.
    pub async fn login(
        &self,
        password: &str,
        code: &str,
        now_ms: i64,
        address: Option<&str>,
        user_agent: Option<&str>,
    ) -> Result<Login, LoginError> {
        let address = address.map(|a| clip(a, 100));
        let user_agent = user_agent.map(|u| clip(u, 300));
        let address = address.as_deref();
        let user_agent = user_agent.as_deref();

        let mut tx = self.db.begin().await?;
        let Some(owner) = tx.web().owner().await? else {
            tx.web()
                .record_auth_event("login_failed", address, user_agent)
                .await?;
            tx.commit().await?;
            return Err(LoginError::NotConfigured);
        };
        if let Some(until) = owner.locked_until_ms.filter(|until| *until > now_ms) {
            tx.web()
                .record_auth_event("login_locked", address, user_agent)
                .await?;
            tx.commit().await?;
            return Err(LoginError::Locked {
                seconds: (until - now_ms + 999) / 1000,
            });
        }
        if !password::verify(&owner.password_hash, password) {
            return Err(reject(tx, &owner, now_ms, address, user_agent).await);
        }
        let secret = match self.key.open(&owner.totp_secret) {
            Ok(secret) => secret,
            Err(error) => {
                tx.rollback().await?;
                return Err(LoginError::Damaged(error.to_string()));
            }
        };
        let now_secs = u64::try_from(now_ms / 1000).unwrap_or(0);
        let step = match totp::verify(&secret, now_secs, code, owner.totp_last_step) {
            Ok(Some(step)) => step,
            Ok(None) => {
                return Err(reject(tx, &owner, now_ms, address, user_agent).await);
            }
            Err(error) => {
                tx.rollback().await?;
                return Err(LoginError::Damaged(error.to_string()));
            }
        };
        // Шаг уже принят другим входом — код использован.
        if !tx.web().accept_totp_step(step).await? {
            return Err(reject(tx, &owner, now_ms, address, user_agent).await);
        }
        tx.web().set_failures(0, None).await?;
        if !owner.totp_confirmed {
            tx.web()
                .record_auth_event("totp_confirmed", address, user_agent)
                .await?;
        }
        let token = cookie::new_token().map_err(|e| LoginError::Damaged(e.to_string()))?;
        let expires_at_ms = self
            .policy
            .expires_at(now_ms, now_ms)
            .ok_or_else(|| LoginError::Damaged("сроки сессии заданы неверно".into()))?;
        tx.web()
            .create_session(&SessionRow {
                token_hash: cookie::hash_token(&token).to_vec(),
                created_at_ms: now_ms,
                last_seen_at_ms: now_ms,
                expires_at_ms,
                user_agent: user_agent.map(str::to_owned),
            })
            .await?;
        tx.web()
            .record_auth_event("login_ok", address, user_agent)
            .await?;
        tx.commit().await?;
        Ok(Login {
            token,
            expires_at_ms,
        })
    }

    /// Действующая сессия по токену; продлевает её.
    ///
    /// # Errors
    /// [`StorageError`] — база недоступна.
    pub async fn session(
        &self,
        token: &[u8; cookie::TOKEN_LEN],
        now_ms: i64,
    ) -> Result<Option<SessionInfo>, StorageError> {
        let token_hash = cookie::hash_token(token);
        let mut tx = self.db.begin().await?;
        tx.web().delete_expired_sessions(now_ms).await?;
        let Some(row) = tx.web().session(&token_hash).await? else {
            tx.commit().await?;
            return Ok(None);
        };
        let idle_expired = self.policy.idle_expired(row.last_seen_at_ms, now_ms);
        let expires_at = self.policy.expires_at(row.created_at_ms, now_ms);
        let Some(expires_at) = expires_at.filter(|_| !idle_expired) else {
            tx.web().delete_session(&token_hash).await?;
            tx.commit().await?;
            return Ok(None);
        };
        if !tx
            .web()
            .touch_session(&token_hash, now_ms, expires_at)
            .await?
        {
            tx.commit().await?;
            return Ok(None);
        }
        tx.commit().await?;
        Ok(Some(SessionInfo {
            created_at_ms: row.created_at_ms,
            last_seen_at_ms: now_ms,
            expires_at_ms: expires_at,
            user_agent: row.user_agent,
        }))
    }

    /// Завершает сессию. `false` — её не было.
    ///
    /// # Errors
    /// [`StorageError`] — база недоступна.
    pub async fn logout(
        &self,
        token: &[u8; cookie::TOKEN_LEN],
        address: Option<&str>,
        user_agent: Option<&str>,
    ) -> Result<bool, StorageError> {
        let mut tx = self.db.begin().await?;
        let removed = tx.web().delete_session(&cookie::hash_token(token)).await?;
        if removed {
            tx.web()
                .record_auth_event("logout", address, user_agent)
                .await?;
        }
        tx.commit().await?;
        Ok(removed)
    }

    /// Завершает все сессии. Возвращает их число.
    ///
    /// # Errors
    /// [`StorageError`] — база недоступна.
    pub async fn revoke_all(&self, address: Option<&str>) -> Result<u64, StorageError> {
        let mut tx = self.db.begin().await?;
        let removed = tx.web().delete_all_sessions().await?;
        tx.web()
            .record_auth_event("sessions_revoked", address, None)
            .await?;
        tx.commit().await?;
        Ok(removed)
    }

    /// Действующие сессии, новые сверху.
    ///
    /// # Errors
    /// [`StorageError`] — база недоступна.
    pub async fn sessions(&self, limit: i64) -> Result<Vec<SessionRow>, StorageError> {
        let mut tx = self.db.begin().await?;
        let rows = tx.web().sessions(limit).await?;
        tx.rollback().await?;
        Ok(rows)
    }
}

/// Обрезает строку до `max` символов (ограничения базы на длину адреса и user-agent).
fn clip(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

/// Отмечает неудачную попытку и, при достижении предела, блокировку. Транзакция завершается здесь же;
/// возвращается ошибка входа, которая уйдёт владельцу (причина не раскрывается).
async fn reject(
    tx: aurora_storage::Transaction,
    owner: &OwnerRow,
    now_ms: i64,
    address: Option<&str>,
    user_agent: Option<&str>,
) -> LoginError {
    let failures = owner.failures.saturating_add(1);
    let until = locked_until(failures, now_ms);
    let result = async {
        let mut tx = tx;
        tx.web().set_failures(failures, until).await?;
        tx.web()
            .record_auth_event(
                if until.is_some() {
                    "login_locked"
                } else {
                    "login_failed"
                },
                address,
                user_agent,
            )
            .await?;
        tx.commit().await
    }
    .await;
    match result {
        Ok(()) => LoginError::InvalidCredentials,
        Err(error) => LoginError::Storage(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: i64 = 86_400_000;

    fn policy() -> SessionPolicy {
        SessionPolicy {
            idle: Duration::from_secs(7 * 86_400),
            max: Duration::from_secs(30 * 86_400),
        }
    }

    #[test]
    fn session_expires_by_absolute_limit_and_extends_within_it() {
        let created = 1_000_000_i64;
        assert_eq!(
            policy().expires_at(created, created),
            Some(created + 7 * DAY)
        );
        // Обращение через 8 дней продлевает сессию: предельный срок — 30 дней от входа.
        assert_eq!(
            policy().expires_at(created, created + 8 * DAY),
            Some(created + 15 * DAY)
        );
        // На 29-й день продление ограничено 30-м днём от входа.
        assert_eq!(
            policy().expires_at(created, created + 29 * DAY),
            Some(created + 30 * DAY)
        );
        assert_eq!(policy().expires_at(created, created + 30 * DAY), None);
        // Время обращения раньше создания — недействительная сессия.
        assert_eq!(policy().expires_at(created, created - 1), None);
    }

    #[test]
    fn session_expires_after_idle_timeout() {
        let last_seen = 1_000_000_i64;
        assert!(!policy().idle_expired(last_seen, last_seen));
        assert!(!policy().idle_expired(last_seen, last_seen + 7 * DAY));
        assert!(policy().idle_expired(last_seen, last_seen + 7 * DAY + 1));
        assert!(policy().idle_expired(last_seen, last_seen + 30 * DAY));
    }

    #[test]
    fn lock_grows_from_minute_to_hour() {
        let now = 1_000_000_i64;
        assert_eq!(locked_until(0, now), None);
        assert_eq!(locked_until(MAX_FAILURES - 1, now), None);
        assert_eq!(locked_until(MAX_FAILURES, now), Some(now + 60_000));
        assert_eq!(locked_until(MAX_FAILURES + 1, now), Some(now + 120_000));
        assert_eq!(locked_until(MAX_FAILURES + 2, now), Some(now + 240_000));
        // Предел — 1 час.
        assert_eq!(locked_until(MAX_FAILURES + 20, now), Some(now + 3_600_000));
    }

    #[test]
    fn clips_long_headers() {
        assert_eq!(clip("абв", 2), "аб");
        assert_eq!(clip("abc", 10), "abc");
    }
}
