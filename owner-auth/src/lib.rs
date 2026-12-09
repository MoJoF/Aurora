//! Подписанные команды владельца Авроры (`EMERGENCY_STOP_PROTOCOL.md` §4, ADR-0011, ADR-0012).
//!
//! Крейт общий для утилиты владельца (`aurora-admin`), аварийного контроллера (`aurora-guardian`) и
//! административного канала ядра. В нём нет логики Авроры: только формат команды, подпись Ed25519,
//! проверка срока, узла, получателя и защита от повтора.
//!
//! Подпись ставится над **точными байтами** полезной нагрузки. Получатель сначала проверяет подпись,
//! затем разбирает JSON — поэтому канонизация JSON не нужна, а непроверенные данные не разбираются глубже конверта.

mod command;
mod ident;
mod keys;
mod replay;
mod reply;

pub use command::{
    Action, ComponentName, CoreAction, Envelope, GuardianAction, Payload, Reason, Rejected,
    StopLevel, Target, VerifiedCommand, Verifier, VerifyError,
};
pub use ident::{IdError, KeyId, NodeId};
pub use keys::{KeyError, OwnerPublicKey, OwnerSigningKey};
pub use replay::{ReplayCache, ReplayError};
pub use reply::{AuditHead, Reply, ReplyStatus};

/// Версия формата команды.
pub const PROTOCOL_VERSION: u32 = 1;

/// Наибольший размер строки запроса (конверта) в байтах.
pub const MAX_REQUEST_BYTES: usize = 16 * 1024;

/// Наибольший размер строки ответа в байтах.
pub const MAX_REPLY_BYTES: usize = 64 * 1024;

/// Наибольший срок действия команды, секунды.
pub const MAX_VALIDITY_SECS: u64 = 300;

/// Допустимое опережение часов отправителя, секунды.
pub const MAX_CLOCK_SKEW_SECS: u64 = 60;

/// Текущее время в секундах Unix. До 1970 года — 0 (тогда все команды будут считаться выданными «в будущем»).
#[must_use]
pub fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}
