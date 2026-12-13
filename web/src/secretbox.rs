//! Шифрование секрета TOTP для хранения в базе: XChaCha20-Poly1305 (`COMMUNICATION_V1.md` §7).
//!
//! Ключ — 32 байта в base64 из секрет-файла `AURORA_WEB_KEY_FILE`. Копия базы без этого файла секрет TOTP не
//! раскрывает. В базе лежит `nonce || шифротекст` (24 + 16 байт служебных данных).

use aurora_secret::Secret;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use chacha20poly1305::aead::{Aead as _, KeyInit as _};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use zeroize::Zeroizing;

/// Длина ключа, байт.
pub const KEY_LEN: usize = 32;
/// Длина nonce XChaCha20, байт.
pub const NONCE_LEN: usize = 24;
/// Длина тега Poly1305, байт.
pub const TAG_LEN: usize = 16;

/// Ошибка ключа или шифрования. Значения секрета в неё не попадают.
#[derive(Debug, thiserror::Error)]
pub enum KeyError {
    #[error("ключ шифрования: ожидается 32 байта в base64")]
    InvalidKey,
    #[error("генератор случайных чисел недоступен")]
    Random,
    #[error("секрет TOTP: данные повреждены или ключ не тот")]
    Corrupted,
    #[error("секрет TOTP: слишком короткие данные")]
    TooShort,
}

/// Ключ шифрования секрета TOTP.
pub struct SecretBox {
    key: Zeroizing<[u8; KEY_LEN]>,
}

impl SecretBox {
    /// Ключ из секрета (`AURORA_WEB_KEY`): 32 байта в base64.
    ///
    /// # Errors
    /// [`KeyError::InvalidKey`] — значение не base64 или не 32 байта.
    pub fn from_secret(secret: &Secret) -> Result<Self, KeyError> {
        let decoded = BASE64
            .decode(secret.expose().trim().as_bytes())
            .map_err(|_| KeyError::InvalidKey)?;
        let key =
            <[u8; KEY_LEN]>::try_from(decoded.as_slice()).map_err(|_| KeyError::InvalidKey)?;
        Ok(Self {
            key: Zeroizing::new(key),
        })
    }

    /// Новый случайный ключ в base64 — для `aurora-web keygen` и развёртывания.
    ///
    /// # Errors
    /// [`KeyError::Random`] — генератор случайных чисел недоступен.
    pub fn random_key() -> Result<String, KeyError> {
        let mut key = [0u8; KEY_LEN];
        getrandom::fill(&mut key).map_err(|_| KeyError::Random)?;
        Ok(BASE64.encode(key))
    }

    /// Шифрует значение.
    ///
    /// # Errors
    /// [`KeyError::Random`] — нет случайного nonce; [`KeyError::Corrupted`] — шифрование не удалось.
    pub fn seal(&self, plaintext: &[u8]) -> Result<Vec<u8>, KeyError> {
        let mut nonce = [0u8; NONCE_LEN];
        getrandom::fill(&mut nonce).map_err(|_| KeyError::Random)?;
        let cipher =
            XChaCha20Poly1305::new_from_slice(&*self.key).map_err(|_| KeyError::Corrupted)?;
        let nonce = XNonce::try_from(nonce.as_slice()).map_err(|_| KeyError::Corrupted)?;
        let sealed = cipher
            .encrypt(&nonce, plaintext)
            .map_err(|_| KeyError::Corrupted)?;
        let mut out = Vec::with_capacity(NONCE_LEN + sealed.len());
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&sealed);
        Ok(out)
    }

    /// Расшифровывает значение; результат стирается из памяти при удалении.
    ///
    /// # Errors
    /// [`KeyError::TooShort`] — данных меньше nonce и тега; [`KeyError::Corrupted`] — подмена или чужой ключ.
    pub fn open(&self, sealed: &[u8]) -> Result<Zeroizing<Vec<u8>>, KeyError> {
        if sealed.len() < NONCE_LEN + TAG_LEN {
            return Err(KeyError::TooShort);
        }
        let (nonce, ciphertext) = sealed.split_at(NONCE_LEN);
        let cipher =
            XChaCha20Poly1305::new_from_slice(&*self.key).map_err(|_| KeyError::Corrupted)?;
        let nonce = XNonce::try_from(nonce).map_err(|_| KeyError::Corrupted)?;
        let plaintext = cipher
            .decrypt(&nonce, ciphertext)
            .map_err(|_| KeyError::Corrupted)?;
        Ok(Zeroizing::new(plaintext))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn boxed() -> SecretBox {
        let key = SecretBox::random_key().expect("ключ");
        SecretBox::from_secret(&Secret::new(key)).expect("секрет")
    }

    #[test]
    fn seals_and_opens() {
        let key = boxed();
        let secret = b"totp-secret-20-bytes";
        let sealed = key.seal(secret).expect("шифрование");
        assert_eq!(sealed.len(), NONCE_LEN + TAG_LEN + secret.len());
        assert_ne!(
            &sealed[NONCE_LEN..],
            secret,
            "шифротекст не равен открытому"
        );
        assert_eq!(&*key.open(&sealed).expect("расшифровка"), secret);
    }

    #[test]
    fn tampering_and_foreign_key_are_detected() {
        let key = boxed();
        let sealed = key.seal(b"secret").expect("шифрование");

        let mut tampered = sealed.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0x01;
        assert!(matches!(key.open(&tampered), Err(KeyError::Corrupted)));

        let other = boxed();
        assert!(matches!(other.open(&sealed), Err(KeyError::Corrupted)));
        assert!(matches!(key.open(&sealed[..10]), Err(KeyError::TooShort)));
    }

    #[test]
    fn key_must_be_32_base64_bytes() {
        assert!(SecretBox::from_secret(&Secret::new("не base64".into())).is_err());
        assert!(SecretBox::from_secret(&Secret::new(BASE64.encode([0u8; 16]))).is_err());
        assert!(SecretBox::from_secret(&Secret::new(BASE64.encode([1u8; 32]))).is_ok());
        assert_ne!(
            SecretBox::random_key().expect("ключ"),
            SecretBox::random_key().expect("ключ")
        );
    }
}
