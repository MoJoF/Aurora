//! Web Push: шифрование сообщений (RFC 8291) и VAPID (RFC 8292).
//!
//! Уведомления идут владельцу на компьютер и телефон, даже когда страница закрыта (`COMMUNICATION_V1.md` §9).
//! Содержимое шифруется для подписки браузера: служба доставки (Google, Mozilla, Apple) видит только адрес и
//! зашифрованные данные. Ключ VAPID подписывает запрос и подтверждает, что его отправила Аврора.
//!
//! Реализация — на RustCrypto (`p256`, `aes-gcm`, `hmac`, `sha2`), без внешнего клиента. Проверено вектором
//! RFC 8291, приложение A.

use aes_gcm::aead::{Aead as _, KeyInit as _};
use aes_gcm::{Aes128Gcm, Nonce};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use hmac::{Hmac, Mac as _};
use p256::ecdsa::signature::Signer as _;
use p256::ecdsa::{Signature, SigningKey};
use p256::elliptic_curve::sec1::ToSec1Point as _;
use p256::{PublicKey, SecretKey};
use serde_json::json;
use sha2::Sha256;
use zeroize::Zeroizing;

use aurora_secret::Secret;

/// Длина ключа подписки браузера (несжатая точка P-256), байт.
pub const P256DH_LEN: usize = 65;
/// Длина секрета аутентификации подписки, байт.
pub const AUTH_LEN: usize = 16;
/// Длина соли шифрования, байт.
pub const SALT_LEN: usize = 16;
/// Размер записи aes128gcm (RFC 8188): одно сообщение целиком.
const RECORD_SIZE: u32 = 4096;
/// Срок действия VAPID-подписи, секунды.
const VAPID_TTL_SECS: u64 = 12 * 60 * 60;

/// Имя секрета с ключом VAPID (`AURORA_WEB_VAPID_KEY` / `AURORA_WEB_VAPID_KEY_FILE`).
pub const ENV_VAPID_KEY: &str = "AURORA_WEB_VAPID_KEY";

/// Ошибка шифрования или подписи. Значения ключей в неё не попадают.
#[derive(Debug, thiserror::Error)]
pub enum PushError {
    #[error("подписка: неверная длина открытого ключа браузера (ожидается {P256DH_LEN})")]
    InvalidPublicKey,
    #[error("подписка: неверная длина секрета аутентификации (ожидается {AUTH_LEN})")]
    InvalidAuth,
    #[error("подписка: открытый ключ не на кривой P-256")]
    BadPoint,
    #[error("ключ VAPID: ожидается 32 байта в base64")]
    InvalidVapidKey,
    #[error("генератор случайных чисел недоступен")]
    Random,
    #[error("шифрование сообщения не удалось")]
    Encrypt,
    #[error("подпись VAPID не удалась")]
    Sign,
    #[error("адрес службы доставки неверен: {0}")]
    BadEndpoint(String),
}

/// Подписка браузера на уведомления.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Subscription {
    pub endpoint: String,
    /// Открытый ключ браузера: несжатая точка P-256, 65 байт.
    pub p256dh: Vec<u8>,
    /// Секрет аутентификации, 16 байт.
    pub auth: Vec<u8>,
}

impl Subscription {
    /// Проверяет длины ключей.
    ///
    /// # Errors
    /// [`PushError::InvalidPublicKey`], [`PushError::InvalidAuth`].
    pub fn validate(&self) -> Result<(), PushError> {
        if self.p256dh.len() != P256DH_LEN {
            return Err(PushError::InvalidPublicKey);
        }
        if self.auth.len() != AUTH_LEN {
            return Err(PushError::InvalidAuth);
        }
        Ok(())
    }
}

/// Ключ VAPID: личный ключ P-256 и производный открытый.
pub struct Vapid {
    private: Zeroizing<[u8; 32]>,
    public: Vec<u8>,
}

impl Vapid {
    /// Ключ из секрета: 32 байта в base64 (стандартный алфавит).
    ///
    /// # Errors
    /// [`PushError::InvalidVapidKey`] — не base64, не 32 байта или не скаляр P-256.
    pub fn from_secret(secret: &Secret) -> Result<Self, PushError> {
        let decoded = STANDARD
            .decode(secret.expose().trim().as_bytes())
            .map_err(|_| PushError::InvalidVapidKey)?;
        let bytes: [u8; 32] = decoded
            .as_slice()
            .try_into()
            .map_err(|_| PushError::InvalidVapidKey)?;
        let key = SecretKey::from_slice(&bytes).map_err(|_| PushError::InvalidVapidKey)?;
        let public = key.public_key().to_sec1_point(false).as_bytes().to_vec();
        Ok(Self {
            private: Zeroizing::new(bytes),
            public,
        })
    }

    /// Новый ключ VAPID: 32 байта в base64. Значение печатается один раз при создании.
    ///
    /// # Errors
    /// [`PushError::Random`] — генератор случайных чисел недоступен.
    pub fn random_secret() -> Result<String, PushError> {
        loop {
            let mut bytes = [0u8; 32];
            getrandom::fill(&mut bytes).map_err(|_| PushError::Random)?;
            if SecretKey::from_slice(&bytes).is_ok() {
                return Ok(STANDARD.encode(bytes));
            }
        }
    }

    /// Открытый ключ для страницы: base64url несжатой точки.
    #[must_use]
    pub fn public_key(&self) -> String {
        URL_SAFE_NO_PAD.encode(&self.public)
    }

    /// Заголовок `Authorization` для службы доставки подписки.
    ///
    /// # Errors
    /// [`PushError::BadEndpoint`] — адрес не разбирается; [`PushError::Sign`] — подпись не создана.
    pub fn authorization(
        &self,
        endpoint: &str,
        subject: &str,
        now_secs: u64,
    ) -> Result<String, PushError> {
        let url = reqwest::Url::parse(endpoint)
            .map_err(|error| PushError::BadEndpoint(error.to_string()))?;
        let audience = url.origin().ascii_serialization();
        let token = self.jwt(&audience, subject, now_secs)?;
        Ok(format!("vapid t={token}, k={}", self.public_key()))
    }

    /// Подписанный JWT (ES256) для службы доставки.
    fn jwt(&self, audience: &str, subject: &str, now_secs: u64) -> Result<String, PushError> {
        let header = URL_SAFE_NO_PAD.encode(br#"{"typ":"JWT","alg":"ES256"}"#);
        let claims = URL_SAFE_NO_PAD.encode(
            json!({
                "aud": audience,
                "exp": now_secs.saturating_add(VAPID_TTL_SECS),
                "sub": subject,
            })
            .to_string(),
        );
        let signing_input = format!("{header}.{claims}");
        let key = SigningKey::from_slice(&*self.private).map_err(|_| PushError::Sign)?;
        let signature: Signature = key.sign(signing_input.as_bytes());
        Ok(format!(
            "{signing_input}.{}",
            URL_SAFE_NO_PAD.encode(signature.to_bytes())
        ))
    }
}

/// Новый ключ VAPID: личный (для секрета) и открытый (для страницы, base64url).
///
/// # Errors
/// [`PushError::Random`] — генератор случайных чисел недоступен; [`PushError::InvalidVapidKey`] — ключ не
/// разбирается (не должно случаться).
pub fn keygen() -> Result<(String, String), PushError> {
    let secret = Vapid::random_secret()?;
    let vapid = Vapid::from_secret(&Secret::new(secret.clone()))?;
    Ok((secret, vapid.public_key()))
}

/// Шифрует сообщение для подписки (RFC 8291); соль и ключ — случайные.
///
/// # Errors
/// [`PushError`] — неверная подписка, нет случайных чисел или шифрование не удалось.
pub fn encrypt(subscription: &Subscription, payload: &[u8]) -> Result<Vec<u8>, PushError> {
    let mut salt = [0u8; SALT_LEN];
    getrandom::fill(&mut salt).map_err(|_| PushError::Random)?;
    let mut ephemeral = Zeroizing::new([0u8; 32]);
    loop {
        getrandom::fill(&mut *ephemeral).map_err(|_| PushError::Random)?;
        if SecretKey::from_slice(&*ephemeral).is_ok() {
            break;
        }
    }
    encrypt_with(subscription, payload, &salt, &ephemeral)
}

/// Шифрование с заданными солью и эфемерным ключом; нужно проверкам (вектор RFC 8291).
fn encrypt_with(
    subscription: &Subscription,
    payload: &[u8],
    salt: &[u8; SALT_LEN],
    ephemeral: &[u8; 32],
) -> Result<Vec<u8>, PushError> {
    subscription.validate()?;
    let user_agent =
        PublicKey::from_sec1_bytes(&subscription.p256dh).map_err(|_| PushError::BadPoint)?;
    let ephemeral = SecretKey::from_slice(ephemeral).map_err(|_| PushError::InvalidVapidKey)?;
    let shared = p256::ecdh::diffie_hellman(ephemeral.to_nonzero_scalar(), user_agent.as_affine());
    let application_server = ephemeral
        .public_key()
        .to_sec1_point(false)
        .as_bytes()
        .to_vec();

    // PRK_key = HKDF-Extract(auth_secret, ecdh_secret)
    let prk_key = hmac_sha256(&subscription.auth, shared.raw_secret_bytes())?;
    // IKM = HKDF-Expand(PRK_key, "WebPush: info" || 0x00 || ua_public || as_public, 32)
    let mut key_info = b"WebPush: info\x00".to_vec();
    key_info.extend_from_slice(&subscription.p256dh);
    key_info.extend_from_slice(&application_server);
    let mut ikm = Zeroizing::new([0u8; 32]);
    hkdf_expand(&prk_key, &key_info, &mut *ikm)?;

    // PRK = HKDF-Extract(salt, IKM); ключ и nonce — из RFC 8188.
    let prk = hmac_sha256(salt, &*ikm)?;
    let mut cek = Zeroizing::new([0u8; 16]);
    hkdf_expand(&prk, b"Content-Encoding: aes128gcm\x00", &mut *cek)?;
    let mut nonce_bytes = [0u8; 12];
    hkdf_expand(&prk, b"Content-Encoding: nonce\x00", &mut nonce_bytes)?;

    let mut plaintext = Zeroizing::new(payload.to_vec());
    // Разделитель последней записи: одно сообщение (RFC 8291 §4).
    plaintext.push(0x02);
    let cipher = Aes128Gcm::new_from_slice(&*cek).map_err(|_| PushError::Encrypt)?;
    let nonce = Nonce::try_from(nonce_bytes.as_slice()).map_err(|_| PushError::Encrypt)?;
    let ciphertext = cipher
        .encrypt(&nonce, plaintext.as_slice())
        .map_err(|_| PushError::Encrypt)?;

    // Заголовок aes128gcm: salt || rs || idlen || keyid.
    let mut body = Vec::with_capacity(SALT_LEN + 4 + 1 + P256DH_LEN + ciphertext.len());
    body.extend_from_slice(salt);
    body.extend_from_slice(&RECORD_SIZE.to_be_bytes());
    body.push(u8::try_from(P256DH_LEN).unwrap_or(u8::MAX));
    body.extend_from_slice(&application_server);
    body.extend_from_slice(&ciphertext);
    Ok(body)
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Result<[u8; 32], PushError> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).map_err(|_| PushError::Sign)?;
    mac.update(data);
    Ok(mac.finalize().into_bytes().into())
}

/// HKDF-Expand (RFC 5869) для SHA-256.
fn hkdf_expand(prk: &[u8], info: &[u8], out: &mut [u8]) -> Result<(), PushError> {
    let mut previous: Vec<u8> = Vec::new();
    let mut written = 0;
    let mut counter: u8 = 1;
    while written < out.len() {
        let mut block = previous.clone();
        block.extend_from_slice(info);
        block.push(counter);
        previous = hmac_sha256(prk, &block)?.to_vec();
        let take = (out.len() - written).min(previous.len());
        out[written..written + take].copy_from_slice(&previous[..take]);
        written += take;
        counter = counter.wrapping_add(1);
        if counter == 0 {
            return Err(PushError::Sign);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use p256::ecdsa::VerifyingKey;

    fn decode(text: &str) -> Vec<u8> {
        let clean: String = text.chars().filter(|c| !c.is_whitespace()).collect();
        URL_SAFE_NO_PAD.decode(clean.as_bytes()).expect("base64url")
    }

    /// RFC 8291, §5 и приложение A: полный вектор шифрования.
    #[test]
    fn matches_rfc8291_vector() {
        let subscription = Subscription {
            endpoint: "https://push.example.net/push/JzLQ3raZJfFBR0aqvOMsLrt54w4rJUsV".into(),
            p256dh: decode(
                "BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcx aOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4",
            ),
            auth: decode("BTBZMqHH6r4Tts7J_aSIgg"),
        };
        let salt: [u8; 16] = decode("DGv6ra1nlYgDCS1FRnbzlw").try_into().expect("соль");
        let ephemeral: [u8; 32] = decode("yfWPiYE-n46HLnH0KqZOF1fJJU3MYrct3AELtAQ-oRw")
            .try_into()
            .expect("ключ");
        let payload = b"When I grow up, I want to be a watermelon";
        let body = encrypt_with(&subscription, payload, &salt, &ephemeral).expect("шифрование");
        let expected = decode(
            "DGv6ra1nlYgDCS1FRnbzlwAAEABBBP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27ml\
             mlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A_yl95bQpu6cVPT\
             pK4Mqgkf1CXztLVBSt2Ks3oZwbuwXPXLWyouBWLVWGNWQexSgSxsj_Qulcy4a-fN",
        );
        assert_eq!(body, expected, "тело сообщения должно совпасть с RFC 8291");
    }

    #[test]
    fn rejects_bad_subscription_keys() {
        let valid = Subscription {
            endpoint: "https://push.example.net/x".into(),
            p256dh: vec![4; 65],
            auth: vec![0; 16],
        };
        assert!(valid.validate().is_ok());
        let mut short = valid.clone();
        short.p256dh.pop();
        assert!(matches!(short.validate(), Err(PushError::InvalidPublicKey)));
        let mut short = valid;
        short.auth.pop();
        assert!(matches!(short.validate(), Err(PushError::InvalidAuth)));
    }

    #[test]
    fn vapid_secret_is_valid_and_reusable() {
        let secret = Vapid::random_secret().expect("ключ");
        let typical = Vapid::from_secret(&Secret::new(secret.clone())).expect("разбор");
        assert_eq!(typical.public_key().len(), 87, "65 байт в base64url");
        let authorization = typical
            .authorization(
                "https://push.example.net/push/1",
                "mailto:owner@example.org",
                1_000,
            )
            .expect("заголовок");
        assert!(authorization.starts_with("vapid t="));
        assert!(authorization.contains(", k="));

        // Подпись проверяется открытым ключом и покрывает ровно header.claims.
        let token = authorization
            .trim_start_matches("vapid t=")
            .split(", k=")
            .next()
            .expect("токен");
        let (signing_input, signature) = token.rsplit_once('.').expect("три части");
        let signature = URL_SAFE_NO_PAD
            .decode(signature.as_bytes())
            .expect("подпись");
        let public = URL_SAFE_NO_PAD
            .decode(typical.public_key().as_bytes())
            .expect("ключ");
        let verifying = VerifyingKey::from_sec1_bytes(&public).expect("открытый ключ");
        let signature = Signature::from_slice(&signature).expect("формат подписи");
        use p256::ecdsa::signature::Verifier as _;
        verifying
            .verify(signing_input.as_bytes(), &signature)
            .expect("подпись VAPID");

        // Другой ключ даёт другую подпись и другой открытый ключ.
        let other = Vapid::from_secret(&Secret::new(Vapid::random_secret().expect("ключ")))
            .expect("разбор");
        assert_ne!(other.public_key(), typical.public_key());
    }

    #[test]
    fn vapid_secret_format_is_checked() {
        for bad in ["не base64", "", "AAAA"] {
            assert!(
                Vapid::from_secret(&Secret::new(bad.to_owned())).is_err(),
                "{bad}"
            );
        }
        assert!(
            Vapid::from_secret(&Secret::new(STANDARD.encode([0u8; 32]))).is_err(),
            "ноль — не скаляр"
        );
    }

    #[test]
    fn endpoint_must_be_absolute_url() {
        let vapid = Vapid::from_secret(&Secret::new(Vapid::random_secret().expect("ключ")))
            .expect("разбор");
        assert!(vapid.authorization("not-a-url", "mailto:x@y", 0).is_err());
        assert!(
            vapid
                .authorization("https://push.example.net/a", "mailto:x@y", 0)
                .is_ok()
        );
    }
}
