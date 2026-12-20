//! Ключ Авроры Ed25519 (`IDENTITY_V1.md` §4, ADR-0015).
//!
//! Закрытый ключ хранится вне базы — в секрете ядра; в базе только открытые ключи в событиях истории.

use std::fmt;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use ed25519_dalek::{Signature, Signer as _, SigningKey, VerifyingKey};

/// Заголовок файла закрытого ключа (формат версии 1).
const SECRET_FILE_TAG: &str = "aurora-identity-secret-key-v1";

/// Назначение подписи ключом Авроры для других областей её данных.
///
/// Каждое назначение подписывает сообщение со своим префиксом, поэтому подпись одной области нельзя выдать
/// за подпись другой. События истории идентичности сюда не входят: их подписывает только этот крейт.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum SignaturePurpose {
    /// События истории личности (`PERSONALITY_V1.md` §4).
    PersonalityEvent,
    /// События истории памяти (`MEMORY_V1.md` §4).
    MemoryEvent,
    /// События истории знаний и опыта (`KNOWLEDGE_V1.md` §5).
    KnowledgeEvent,
}

impl SignaturePurpose {
    fn domain(self) -> &'static [u8] {
        match self {
            Self::PersonalityEvent => b"aurora-personality-event-v1\n",
            Self::MemoryEvent => b"aurora-memory-event-v1\n",
            Self::KnowledgeEvent => b"aurora-knowledge-event-v1\n",
        }
    }

    fn message(self, payload: &[u8]) -> Vec<u8> {
        [self.domain(), payload].concat()
    }
}

/// Ошибка работы с ключом.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum KeyError {
    #[error("не удалось получить случайные данные: {0}")]
    Random(String),
    #[error("некорректный формат ключа: {0}")]
    Format(&'static str),
    #[error("открытый ключ недопустим (слабый или некорректный)")]
    InvalidPublicKey,
}

/// Закрытый ключ Авроры. Содержимое не выводится в `Debug`; память очищается при удалении
/// (`ed25519-dalek`, возможность `zeroize`).
pub struct IdentitySigningKey(SigningKey);

impl IdentitySigningKey {
    /// Создаёт новый ключ из криптографически стойкого источника ОС.
    ///
    /// # Errors
    /// [`KeyError::Random`] — источник случайных данных недоступен.
    pub fn generate() -> Result<Self, KeyError> {
        let mut seed = [0u8; ed25519_dalek::SECRET_KEY_LENGTH];
        getrandom::fill(&mut seed).map_err(|e| KeyError::Random(e.to_string()))?;
        let key = SigningKey::from_bytes(&seed);
        seed.fill(0);
        Ok(Self(key))
    }

    /// Открытый ключ.
    #[must_use]
    pub fn public_key(&self) -> IdentityPublicKey {
        IdentityPublicKey(self.0.verifying_key())
    }

    pub(crate) fn sign(&self, message: &[u8]) -> [u8; Signature::BYTE_SIZE] {
        self.0.sign(message).to_bytes()
    }

    /// Подписывает `payload` для назначения `purpose`.
    #[must_use]
    pub fn sign_for(
        &self,
        purpose: SignaturePurpose,
        payload: &[u8],
    ) -> [u8; Signature::BYTE_SIZE] {
        self.sign(&purpose.message(payload))
    }

    /// Текст файла закрытого ключа: `<тег> <base64>`. Это секрет: не выводить в журналы.
    #[must_use]
    pub fn to_secret_file(&self) -> String {
        format!("{SECRET_FILE_TAG} {}\n", BASE64.encode(self.0.to_bytes()))
    }

    /// Читает ключ из текста файла.
    ///
    /// # Errors
    /// [`KeyError::Format`] — нарушен формат.
    pub fn from_secret_file(text: &str) -> Result<Self, KeyError> {
        let mut parts = text.split_ascii_whitespace();
        if parts.next() != Some(SECRET_FILE_TAG) {
            return Err(KeyError::Format("это не файл ключа Авроры"));
        }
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
        Ok(Self(key))
    }
}

impl fmt::Debug for IdentitySigningKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IdentitySigningKey")
            .field("public_key", &self.public_key().to_base64())
            .finish_non_exhaustive()
    }
}

/// Открытый ключ Авроры.
#[derive(Clone, PartialEq, Eq)]
pub struct IdentityPublicKey(VerifyingKey);

impl IdentityPublicKey {
    /// Разбирает ключ из base64. Слабые ключи (малого порядка) отклоняются.
    ///
    /// # Errors
    /// [`KeyError::Format`] или [`KeyError::InvalidPublicKey`].
    pub fn from_base64(text: &str) -> Result<Self, KeyError> {
        let bytes = BASE64
            .decode(text)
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

    /// Проверяет подпись (строгий режим: без допуска некорректных точек).
    pub(crate) fn verify(&self, message: &[u8], signature: &[u8]) -> bool {
        let Ok(bytes) = <[u8; Signature::BYTE_SIZE]>::try_from(signature) else {
            return false;
        };
        self.0
            .verify_strict(message, &Signature::from_bytes(&bytes))
            .is_ok()
    }

    /// Проверяет подпись `payload`, сделанную для назначения `purpose`.
    #[must_use]
    pub fn verify_for(&self, purpose: SignaturePurpose, payload: &[u8], signature: &[u8]) -> bool {
        self.verify(&purpose.message(payload), signature)
    }
}

impl fmt::Debug for IdentityPublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "IdentityPublicKey({})", self.to_base64())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_file_round_trip() {
        let key = IdentitySigningKey::generate().unwrap();
        let restored = IdentitySigningKey::from_secret_file(&key.to_secret_file()).unwrap();
        assert_eq!(restored.public_key(), key.public_key());
        assert_ne!(
            IdentitySigningKey::generate().unwrap().public_key(),
            key.public_key()
        );
    }

    #[test]
    fn debug_hides_secret() {
        let key = IdentitySigningKey::generate().unwrap();
        let secret = key.to_secret_file();
        let encoded = secret.split_whitespace().nth(1).unwrap();
        assert!(!format!("{key:?}").contains(encoded));
    }

    #[test]
    fn malformed_secret_files_are_rejected() {
        let owner_key = "aurora-owner-secret-key-v1 owner AAAA";
        let short = format!("{SECRET_FILE_TAG} AAAA");
        let extra = format!("{SECRET_FILE_TAG} {} x", BASE64.encode([1u8; 32]));
        for text in ["", owner_key, short.as_str(), extra.as_str()] {
            assert!(
                IdentitySigningKey::from_secret_file(text).is_err(),
                "{text}"
            );
        }
    }

    #[test]
    fn signatures_verify_only_for_their_key_and_message() {
        let key = IdentitySigningKey::generate().unwrap();
        let other = IdentitySigningKey::generate().unwrap();
        let signature = key.sign(b"message");
        assert!(key.public_key().verify(b"message", &signature));
        assert!(!key.public_key().verify(b"messagE", &signature));
        assert!(!other.public_key().verify(b"message", &signature));
        assert!(!key.public_key().verify(b"message", &signature[..63]));
    }

    #[test]
    fn purpose_signatures_are_separated_from_identity_events() {
        let key = IdentitySigningKey::generate().unwrap();
        let public = key.public_key();
        let purpose = SignaturePurpose::PersonalityEvent;
        let signature = key.sign_for(purpose, b"{}");
        assert!(public.verify_for(purpose, b"{}", &signature));
        assert!(!public.verify_for(purpose, b"{ }", &signature));
        // Подпись другой области не подходит к событию идентичности и наоборот.
        let identity_message = crate::event::signed_message(b"{}");
        assert!(!public.verify(&identity_message, &signature));
        let identity_signature = key.sign(&identity_message);
        assert!(!public.verify_for(purpose, b"{}", &identity_signature));
        // Подпись личности не подходит к памяти и наоборот.
        let memory = SignaturePurpose::MemoryEvent;
        assert!(!public.verify_for(memory, b"{}", &signature));
        assert!(public.verify_for(memory, b"{}", &key.sign_for(memory, b"{}")));
        // Подпись знаний не подходит ни к памяти, ни к личности.
        let knowledge = SignaturePurpose::KnowledgeEvent;
        assert!(!public.verify_for(knowledge, b"{}", &signature));
        assert!(!public.verify_for(memory, b"{}", &key.sign_for(knowledge, b"{}")));
        assert!(public.verify_for(knowledge, b"{}", &key.sign_for(knowledge, b"{}")));
    }

    #[test]
    fn public_key_round_trip_and_weak_key_rejected() {
        let key = IdentitySigningKey::generate().unwrap().public_key();
        assert_eq!(
            IdentityPublicKey::from_base64(&key.to_base64()).unwrap(),
            key
        );
        let mut identity = [0u8; 32];
        identity[0] = 1;
        assert!(IdentityPublicKey::from_base64(&BASE64.encode(identity)).is_err());
        assert!(IdentityPublicKey::from_base64("не base64").is_err());
    }
}
