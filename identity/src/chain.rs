//! Проверка цепочки подписанных событий областей, которые подписываются ключом Авроры с отдельным
//! назначением (`SignaturePurpose`): номера подряд с 1, хеши, связь с предыдущим событием, время, версии и
//! окно действия ключа, подпись (`PERSONALITY_V1.md` §5, `MEMORY_V1.md` §4.2).
//!
//! Разбор нагрузки и правила области — дело вызывающего: он передаёт поля «конверта» из своей нагрузки, а
//! здесь проверяется, что они согласованы со строкой, с предыдущими событиями и с идентичностью.

use aurora_storage::identity::EventRecord;
use uuid::Uuid;

use crate::event::{hex, payload_hash};
use crate::key::SignaturePurpose;
use crate::verify::VerifiedIdentity;

/// Поля нагрузки, общие для всех областей с подписанной историей.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Envelope<'a> {
    pub aurora_id: Uuid,
    pub seq: i64,
    pub event_id: Uuid,
    /// Тип события по нагрузке (сверяется со столбцом `event_type`).
    pub event_type: &'a str,
    pub prev_hash: Option<&'a str>,
    pub recorded_at_ms: i64,
    pub key_version: i32,
}

/// Нарушение цепочки. `seq` — номер события, на котором проверка остановилась.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ChainError {
    #[error("событие {seq}: ожидался номер {expected}")]
    Sequence { seq: i64, expected: i64 },
    #[error("событие {seq}: хеш не совпадает с нагрузкой")]
    Hash { seq: i64 },
    #[error("событие {seq}: принадлежит другой идентичности {aurora_id}")]
    ForeignEvent { seq: i64, aurora_id: Uuid },
    #[error("событие {seq}: столбец `{field}` не совпадает с нагрузкой")]
    Column { seq: i64, field: &'static str },
    #[error("событие {seq}: не связано с предыдущим")]
    BrokenChain { seq: i64 },
    #[error("событие {seq}: время раньше предыдущего события")]
    TimeOrder { seq: i64 },
    #[error("событие {seq}: неизвестная версия ключа {version}")]
    UnknownKey { seq: i64, version: i32 },
    #[error("событие {seq}: версия ключа {version} меньше, чем у предыдущего события")]
    KeyOrder { seq: i64, version: i32 },
    #[error("событие {seq}: записано до введения ключа версии {version}")]
    PrematureKey { seq: i64, version: i32 },
    #[error("событие {seq}: ключ версии {version} уже заменён к моменту записи")]
    RetiredKey { seq: i64, version: i32 },
    #[error("событие {seq}: подпись не подтверждается ключом Авроры")]
    Signature { seq: i64 },
}

/// Последовательная проверка истории: события передаются по порядку.
#[derive(Debug)]
pub struct Chain<'i> {
    identity: &'i VerifiedIdentity,
    purpose: SignaturePurpose,
    next_seq: i64,
    prev_hash: Option<String>,
    prev_time: i64,
    prev_key_version: i32,
}

impl<'i> Chain<'i> {
    /// Начало проверки истории идентичности `identity`, подписанной с назначением `purpose`.
    #[must_use]
    pub fn new(identity: &'i VerifiedIdentity, purpose: SignaturePurpose) -> Self {
        Self {
            identity,
            purpose,
            next_seq: 1,
            prev_hash: None,
            prev_time: i64::MIN,
            prev_key_version: 0,
        }
    }

    /// Номер и хеш строки. Вызывается до разбора нагрузки: неверная нагрузка не разбирается вовсе.
    ///
    /// # Errors
    /// [`ChainError::Sequence`], [`ChainError::Hash`].
    pub fn check_row(&self, row: &EventRecord) -> Result<(), ChainError> {
        if row.seq != self.next_seq {
            return Err(ChainError::Sequence {
                seq: row.seq,
                expected: self.next_seq,
            });
        }
        if row.hash != payload_hash(&row.payload) {
            return Err(ChainError::Hash { seq: row.seq });
        }
        Ok(())
    }

    /// Остальные проверки события и переход к следующему. Строка должна была пройти [`Self::check_row`].
    ///
    /// # Errors
    /// Первое найденное нарушение [`ChainError`].
    pub fn check_event(
        &mut self,
        row: &EventRecord,
        envelope: &Envelope<'_>,
    ) -> Result<(), ChainError> {
        self.check_row(row)?;
        let seq = row.seq;
        if envelope.aurora_id != self.identity.aurora_id {
            return Err(ChainError::ForeignEvent {
                seq,
                aurora_id: envelope.aurora_id,
            });
        }
        let column = |field| Err(ChainError::Column { seq, field });
        if envelope.seq != seq {
            return column("seq");
        }
        if envelope.event_id != row.event_id {
            return column("event_id");
        }
        if envelope.event_type != row.event_type {
            return column("event_type");
        }
        if envelope.recorded_at_ms != row.recorded_at_ms {
            return column("recorded_at");
        }
        if envelope.prev_hash != self.prev_hash.as_deref() {
            return Err(ChainError::BrokenChain { seq });
        }
        if envelope.recorded_at_ms < self.prev_time {
            return Err(ChainError::TimeOrder { seq });
        }
        let version = envelope.key_version;
        let key = self
            .identity
            .key(version)
            .ok_or(ChainError::UnknownKey { seq, version })?;
        if version < self.prev_key_version {
            return Err(ChainError::KeyOrder { seq, version });
        }
        // Ключ версии v действует с введения версии v до введения версии v + 1.
        if self
            .identity
            .key_introduced_at_ms(version)
            .is_some_and(|introduced| envelope.recorded_at_ms < introduced)
        {
            return Err(ChainError::PrematureKey { seq, version });
        }
        if self
            .identity
            .key_retired_at_ms(version)
            .is_some_and(|retired| envelope.recorded_at_ms >= retired)
        {
            return Err(ChainError::RetiredKey { seq, version });
        }
        if !key.verify_for(self.purpose, &row.payload, &row.signature) {
            return Err(ChainError::Signature { seq });
        }
        self.next_seq = seq + 1;
        self.prev_hash = Some(hex(&row.hash));
        self.prev_time = envelope.recorded_at_ms;
        self.prev_key_version = version;
        Ok(())
    }

    /// Число проверенных событий.
    #[must_use]
    pub fn len(&self) -> i64 {
        self.next_seq - 1
    }

    /// Проверено ли хотя бы одно событие.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.next_seq == 1
    }
}
