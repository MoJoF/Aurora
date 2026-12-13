//! Одноразовые коды TOTP (RFC 6238): SHA-1, 6 цифр, шаг 30 с, допуск ±1 шаг, каждый шаг — один раз
//! (`COMMUNICATION_V1.md` §7).

use hmac::{Hmac, KeyInit as _, Mac as _};
use sha1::Sha1;
use zeroize::Zeroizing;

/// Шаг кода, секунды.
pub const STEP_SECS: u64 = 30;
/// Число цифр кода.
pub const DIGITS: usize = 6;
/// Длина секрета, байт (рекомендация RFC 4226).
pub const SECRET_LEN: usize = 20;
/// Допуск по шагам в каждую сторону.
const WINDOW_STEPS: i64 = 1;
/// Издатель в `otpauth://`.
pub const ISSUER: &str = "Aurora";
/// Учётная запись в `otpauth://` (владелец один).
pub const ACCOUNT: &str = "owner";
/// Модуль кода.
const MODULO: u32 = 1_000_000;

type HmacSha1 = Hmac<Sha1>;

/// Ошибка TOTP.
#[derive(Debug, thiserror::Error)]
pub enum TotpError {
    #[error("генератор случайных чисел недоступен")]
    Random,
    #[error("HMAC-SHA1: неверный секрет")]
    Key,
}

/// Новый секрет TOTP; стирается из памяти при удалении.
///
/// # Errors
/// [`TotpError::Random`] — генератор случайных чисел недоступен.
pub fn random_secret() -> Result<Zeroizing<Vec<u8>>, TotpError> {
    let mut secret = Zeroizing::new(vec![0u8; SECRET_LEN]);
    getrandom::fill(&mut secret).map_err(|_| TotpError::Random)?;
    Ok(secret)
}

/// Номер шага в момент времени, секунды Unix.
#[must_use]
pub const fn step_at(unix_secs: u64) -> u64 {
    unix_secs / STEP_SECS
}

/// Код для шага.
///
/// # Errors
/// [`TotpError::Key`] — секрет непригоден для HMAC.
pub fn code(secret: &[u8], step: u64) -> Result<String, TotpError> {
    let mut mac = HmacSha1::new_from_slice(secret).map_err(|_| TotpError::Key)?;
    mac.update(&step.to_be_bytes());
    let digest = mac.finalize().into_bytes();
    let offset = usize::from(digest[digest.len() - 1] & 0x0f);
    let bytes = digest
        .get(offset..offset + 4)
        .ok_or(TotpError::Key)?
        .try_into()
        .map_err(|_| TotpError::Key)?;
    let value = u32::from_be_bytes(bytes) & 0x7fff_ffff;
    Ok(format!("{:06}", value % MODULO))
}

/// Проверяет код: допуск ±1 шаг, шаг должен быть новее последнего принятого.
///
/// Возвращает принятый шаг — его нужно сохранить, чтобы тот же код не приняли второй раз.
///
/// # Errors
/// [`TotpError::Key`] — секрет непригоден для HMAC.
pub fn verify(
    secret: &[u8],
    unix_secs: u64,
    submitted: &str,
    last_step: i64,
) -> Result<Option<i64>, TotpError> {
    if submitted.len() != DIGITS || !submitted.bytes().all(|b| b.is_ascii_digit()) {
        return Ok(None);
    }
    let Ok(now) = i64::try_from(step_at(unix_secs)) else {
        return Ok(None);
    };
    for delta in -WINDOW_STEPS..=WINDOW_STEPS {
        let Some(step) = now.checked_add(delta) else {
            continue;
        };
        let Ok(step_u64) = u64::try_from(step) else {
            continue;
        };
        if step <= last_step {
            continue;
        }
        let expected = code(secret, step_u64)?;
        if constant_eq(expected.as_bytes(), submitted.as_bytes()) {
            return Ok(Some(step));
        }
    }
    Ok(None)
}

/// Адрес для приложения-аутентификатора.
#[must_use]
pub fn otpauth_url(secret: &[u8]) -> String {
    format!(
        "otpauth://totp/{ISSUER}:{ACCOUNT}?secret={}&issuer={ISSUER}&algorithm=SHA1&digits={DIGITS}&period={STEP_SECS}",
        base32(secret)
    )
}

/// Кодирование base32 без выравнивания (RFC 4648, алфавит для `otpauth://`).
#[must_use]
pub fn base32(secret: &[u8]) -> String {
    const ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let mut out = String::with_capacity(secret.len().div_ceil(5) * 8);
    let mut buffer = 0u32;
    let mut bits = 0u32;
    for byte in secret {
        buffer = (buffer << 8) | u32::from(*byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            let index = usize::try_from((buffer >> bits) & 0x1f).unwrap_or(0);
            out.push(char::from(ALPHABET[index]));
        }
    }
    if bits > 0 {
        let index = usize::try_from((buffer << (5 - bits)) & 0x1f).unwrap_or(0);
        out.push(char::from(ALPHABET[index]));
    }
    out
}

/// Сравнение за постоянное время.
fn constant_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Секрет из примеров RFC 6238: ASCII `12345678901234567890`.
    const RFC_SECRET: &[u8] = b"12345678901234567890";

    #[test]
    fn matches_rfc6238_vectors() {
        // RFC 6238, приложение B (SHA-1): 8 цифр; берём младшие 6 — столько отдают приложения.
        let vectors = [
            (59u64, "287082"),
            (1_111_111_109, "081804"),
            (1_111_111_111, "050471"),
            (1_234_567_890, "005924"),
            (2_000_000_000, "279037"),
            (20_000_000_000, "353130"),
        ];
        for (time, expected) in vectors {
            assert_eq!(
                code(RFC_SECRET, step_at(time)).expect("код"),
                expected,
                "T={time}"
            );
        }
    }

    #[test]
    fn accepts_previous_and_next_step_once() {
        let secret = RFC_SECRET;
        let now = 1_111_111_109u64;
        let previous = code(secret, step_at(now) - 1).expect("код");
        let current = code(secret, step_at(now)).expect("код");
        let next = code(secret, step_at(now) + 1).expect("код");

        assert_eq!(
            verify(secret, now, &previous, 0).expect("проверка"),
            Some(i64::try_from(step_at(now) - 1).expect("шаг"))
        );
        let accepted = verify(secret, now, &current, 0)
            .expect("проверка")
            .expect("код принят");
        // Тот же код второй раз — уже использованный шаг.
        assert_eq!(
            verify(secret, now, &current, accepted).expect("проверка"),
            None
        );
        // Следующий шаг принимается, если предыдущий пропущен.
        assert!(verify(secret, now, &next, 0).expect("проверка").is_some());
    }

    #[test]
    fn rejects_wrong_format_and_distant_steps() {
        let now = 1_111_111_109u64;
        assert_eq!(verify(RFC_SECRET, now, "", 0).expect("проверка"), None);
        assert_eq!(verify(RFC_SECRET, now, "12345", 0).expect("проверка"), None);
        assert_eq!(
            verify(RFC_SECRET, now, "abcdef", 0).expect("проверка"),
            None
        );
        let far = code(RFC_SECRET, step_at(now) + 5).expect("код");
        assert_eq!(verify(RFC_SECRET, now, &far, 0).expect("проверка"), None);
    }

    #[test]
    fn secret_is_random_and_of_expected_length() {
        let first = random_secret().expect("секрет");
        let second = random_secret().expect("секрет");
        assert_eq!(first.len(), SECRET_LEN);
        assert_ne!(*first, *second);
    }

    #[test]
    fn base32_and_otpauth_url() {
        // RFC 4648 §10: "foobar" → MZXW6YTBOI.
        assert_eq!(base32(b"foobar"), "MZXW6YTBOI");
        let url = otpauth_url(RFC_SECRET);
        assert!(
            url.starts_with("otpauth://totp/Aurora:owner?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ")
        );
        assert!(url.contains("issuer=Aurora"));
        assert!(url.contains("digits=6"));
    }
}
