//! Ключи владельца.
//!
//! Закрытый ключ создаётся и хранится только на компьютере владельца. Сервер знает лишь открытые ключи.

use std::fmt;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use ed25519_dalek::{SigningKey, VerifyingKey};

use crate::ident::{IdError, KeyId};

/// Заголовок файла закрытого ключа (формат версии 1).
const SECRET_FILE_TAG: &str = "aurora-owner-secret-key-v1";

/// Ошибка работы с ключом.
#[derive(Debug, thiserror::Error)]
pub enum KeyError {
    #[error("не удалось получить случайные данные: {0}")]
    Random(String),
    #[error("некорректный формат ключа: {0}")]
    Format(&'static str),
    #[error(transparent)]
    Id(#[from] IdError),
    #[error("открытый ключ недопустим (слабый или некорректный)")]
    InvalidPublicKey,
}

/// Закрытый ключ владельца с идентификатором. Содержимое не выводится в `Debug`.
/// Память ключа очищается при удалении (`ed25519-dalek`, возможность `zeroize`).
pub struct OwnerSigningKey {
    id: KeyId,
    key: SigningKey,
}

impl OwnerSigningKey {
    /// Создаёт новый ключ из криптографически стойкого источника ОС.
    ///
    /// # Errors
    /// [`KeyError::Random`], если источник случайных данных недоступен.
    pub fn generate(id: KeyId) -> Result<Self, KeyError> {
        let mut seed = [0u8; ed25519_dalek::SECRET_KEY_LENGTH];
        getrandom::fill(&mut seed).map_err(|e| KeyError::Random(e.to_string()))?;
        let key = SigningKey::from_bytes(&seed);
        seed.fill(0);
        Ok(Self { id, key })
    }

    /// Идентификатор ключа.
    #[must_use]
    pub fn id(&self) -> &KeyId {
        &self.id
    }

    /// Открытый ключ.
    #[must_use]
    pub fn public_key(&self) -> OwnerPublicKey {
        OwnerPublicKey(self.key.verifying_key())
    }

    pub(crate) fn signing_key(&self) -> &SigningKey {
        &self.key
    }

    /// Текст файла закрытого ключа: `<тег> <key_id> <base64>`.
    /// Строку нельзя выводить в журналы: она и есть секрет.
    #[must_use]
    pub fn to_secret_file(&self) -> String {
        format!(
            "{SECRET_FILE_TAG} {} {}\n",
            self.id,
            BASE64.encode(self.key.to_bytes())
        )
    }

    /// Читает ключ из текста файла.
    ///
    /// # Errors
    /// [`KeyError::Format`] при нарушении формата, [`KeyError::Id`] при некорректном идентификаторе.
    pub fn from_secret_file(text: &str) -> Result<Self, KeyError> {
        let mut parts = text.split_ascii_whitespace();
        if parts.next() != Some(SECRET_FILE_TAG) {
            return Err(KeyError::Format("неизвестный тип файла ключа"));
        }
        let id = KeyId::new(parts.next().ok_or(KeyError::Format("нет идентификатора"))?)?;
        let encoded = parts.next().ok_or(KeyError::Format("нет ключа"))?;
        if parts.next().is_some() {
            return Err(KeyError::Format("лишние данные"));
        }
        let mut bytes = BASE64
            .decode(encoded)
            .map_err(|_| KeyError::Format("ключ не в base64"))?;
        let seed: Result<[u8; ed25519_dalek::SECRET_KEY_LENGTH], _> = bytes.as_slice().try_into();
        bytes.fill(0);
        let mut seed = seed.map_err(|_| KeyError::Format("неверная длина ключа"))?;
        let key = SigningKey::from_bytes(&seed);
        seed.fill(0);
        Ok(Self { id, key })
    }
}

impl fmt::Debug for OwnerSigningKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OwnerSigningKey")
            .field("id", &self.id)
            .field("key", &"<скрыт>")
            .finish()
    }
}

/// Открытый ключ владельца.
#[derive(Clone, PartialEq, Eq)]
pub struct OwnerPublicKey(VerifyingKey);

impl OwnerPublicKey {
    /// Разбирает ключ из base64. Слабые ключи (малого порядка) отклоняются.
    ///
    /// # Errors
    /// [`KeyError::Format`] или [`KeyError::InvalidPublicKey`].
    pub fn from_base64(text: &str) -> Result<Self, KeyError> {
        let bytes = BASE64
            .decode(text.trim())
            .map_err(|_| KeyError::Format("открытый ключ не в base64"))?;
        let bytes: [u8; ed25519_dalek::PUBLIC_KEY_LENGTH] = bytes
            .as_slice()
            .try_into()
            .map_err(|_| KeyError::Format("неверная длина открытого ключа"))?;
        let key = VerifyingKey::from_bytes(&bytes).map_err(|_| KeyError::InvalidPublicKey)?;
        if key.is_weak() {
            return Err(KeyError::InvalidPublicKey);
        }
        Ok(Self(key))
    }

    /// Ключ в base64.
    #[must_use]
    pub fn to_base64(&self) -> String {
        BASE64.encode(self.0.as_bytes())
    }

    pub(crate) fn verifying_key(&self) -> &VerifyingKey {
        &self.0
    }
}

impl fmt::Debug for OwnerPublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "OwnerPublicKey({})", self.to_base64())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id() -> KeyId {
        KeyId::new("owner-test").unwrap()
    }

    #[test]
    fn secret_file_round_trip() {
        let key = OwnerSigningKey::generate(id()).unwrap();
        let restored = OwnerSigningKey::from_secret_file(&key.to_secret_file()).unwrap();
        assert_eq!(restored.id(), key.id());
        assert_eq!(restored.public_key(), key.public_key());
    }

    #[test]
    fn generated_keys_differ() {
        let a = OwnerSigningKey::generate(id()).unwrap();
        let b = OwnerSigningKey::generate(id()).unwrap();
        assert_ne!(a.public_key(), b.public_key());
    }

    #[test]
    fn debug_hides_secret() {
        let key = OwnerSigningKey::generate(id()).unwrap();
        let secret = key.to_secret_file();
        let encoded = secret.split_whitespace().nth(2).unwrap();
        assert!(!format!("{key:?}").contains(encoded));
    }

    #[test]
    fn malformed_secret_files_are_rejected() {
        let short = format!("{SECRET_FILE_TAG} owner-test AAAA");
        for text in [
            "",
            "other owner-test AAAA",
            short.as_str(),
            "aurora-owner-secret-key-v1 BAD AAAA",
        ] {
            assert!(OwnerSigningKey::from_secret_file(text).is_err(), "{text}");
        }
    }

    #[test]
    fn public_key_round_trip_and_weak_key_rejected() {
        let key = OwnerSigningKey::generate(id()).unwrap().public_key();
        assert_eq!(OwnerPublicKey::from_base64(&key.to_base64()).unwrap(), key);
        // Нейтральный элемент группы — слабый ключ.
        let mut identity = [0u8; 32];
        identity[0] = 1;
        assert!(OwnerPublicKey::from_base64(&BASE64.encode(identity)).is_err());
        assert!(OwnerPublicKey::from_base64("не base64").is_err());
    }
}
