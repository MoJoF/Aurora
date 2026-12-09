//! Проверка истории личности без базы (`PERSONALITY_V1.md` §5): корректная история проходит и собирает
//! профиль, каждый вид подделки обнаруживается.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use aurora_identity::event as identity_event;
use aurora_identity::{IdentitySigningKey, Reason, VerifiedIdentity};
use aurora_personality::event::{self, FORMAT, Payload};
use aurora_personality::model::Activity;
use aurora_personality::{
    Change, Element, ElementKey, InitialProfile, Initiator, IntegrityError, Kind, Level,
    RuleViolation, verify,
};
use aurora_storage::Uuid;
use aurora_storage::identity::{EventRecord, IdentityRecord};
use aurora_storage::personality::HeadRecord;

/// Время смены ключа идентичности в тестах.
const ROTATED_AT: i64 = 10_000;

/// Проверенная идентичность: создание в 1 000 и (если `rotated`) смена ключа в 10 000.
fn identity(rotated: bool) -> (VerifiedIdentity, Vec<IdentitySigningKey>) {
    let aurora_id = Uuid::now_v7();
    let keys: Vec<IdentitySigningKey> = (0..2)
        .map(|_| IdentitySigningKey::generate().unwrap())
        .collect();
    let entry = |version: i32, key: &IdentitySigningKey| identity_event::KeyEntry {
        version,
        public_key: key.public_key().to_base64(),
    };
    let payload = |seq: i64, at: i64, prev: Option<&EventRecord>, signer: i32, change| {
        identity_event::Payload {
            format: identity_event::FORMAT,
            aurora_id,
            seq,
            event_id: Uuid::now_v7(),
            prev_hash: prev.map(|p| identity_event::hex(&p.hash)),
            recorded_at_ms: at,
            identity_version: seq,
            key_version: signer,
            initiator: identity_event::Initiator::OwnerConsole,
            reason: None,
            change,
        }
    };
    let genesis = payload(
        1,
        1_000,
        None,
        1,
        identity_event::Change::Created {
            official_name: "Аврора".into(),
            key: entry(1, &keys[0]),
        },
    );
    let mut events = vec![identity_event::seal(&genesis, &keys[0]).unwrap()];
    if rotated {
        let rotation = payload(
            2,
            ROTATED_AT,
            events.last(),
            1,
            identity_event::Change::KeyRotated {
                key: entry(2, &keys[1]),
            },
        );
        events.push(identity_event::seal(&rotation, &keys[0]).unwrap());
    }
    let last = events.last().unwrap();
    let record = IdentityRecord {
        aurora_id,
        official_name: "Аврора".into(),
        created_at_ms: 1_000,
        identity_version: last.seq,
        key_version: if rotated { 2 } else { 1 },
        head_seq: last.seq,
        head_hash: last.hash.clone(),
        version: last.seq,
    };
    (aurora_identity::verify(&record, &events).unwrap(), keys)
}

fn reason() -> Option<Reason> {
    Some(Reason::new("основание").unwrap())
}

fn interest(level: u8) -> Element {
    Element::Interest {
        key: ElementKey::new("music").unwrap(),
        name: "Музыка".into(),
        description: String::new(),
        level: Level::new(level).unwrap(),
        status: Activity::Active,
    }
}

struct Chain {
    identity: VerifiedIdentity,
    keys: Vec<IdentitySigningKey>,
    events: Vec<EventRecord>,
}

impl Chain {
    fn head(&self) -> HeadRecord {
        let last = self.events.last().unwrap();
        HeadRecord {
            aurora_id: self.identity.aurora_id,
            head_seq: last.seq,
            head_hash: last.hash.clone(),
            version: last.seq,
        }
    }

    fn verify(&self) -> Result<Option<aurora_personality::VerifiedPersonality>, IntegrityError> {
        verify(&self.identity, Some(&self.head()), &self.events)
    }

    fn payload(&self, index: usize) -> Payload {
        serde_json::from_slice(&self.events[index].payload).unwrap()
    }

    /// Пересобирает событие `index` с изменённой нагрузкой и подписывает ключом `signer` (подделка с
    /// доступом к ключу или без него).
    fn reseal(&mut self, index: usize, signer: usize, change: impl FnOnce(&mut Payload)) {
        let mut p = self.payload(index);
        change(&mut p);
        self.events[index] = event::seal(&p, &self.keys[signer]).unwrap();
    }

    /// Добавляет событие, подписанное ключом версии `key_version`.
    fn push(&mut self, at: i64, key_version: i32, initiator: Initiator, change: Change) {
        let seq = i64::try_from(self.events.len()).unwrap() + 1;
        let payload = Payload {
            format: FORMAT,
            aurora_id: self.identity.aurora_id,
            seq,
            event_id: Uuid::now_v7(),
            prev_hash: self.events.last().map(|p| identity_event::hex(&p.hash)),
            recorded_at_ms: at,
            profile_version: seq,
            key_version,
            initiator,
            reason: if seq == 1 { None } else { reason() },
            change,
        };
        let signer = usize::try_from(key_version - 1).unwrap();
        self.events
            .push(event::seal(&payload, &self.keys[signer]).unwrap());
    }
}

/// История: создание профиля (2 000), интерес Авроры (3 000), его рост (4 000); при `rotated` — ещё
/// событие новым ключом после смены (11 000).
fn chain(rotated: bool) -> Chain {
    let (identity, keys) = identity(rotated);
    let mut c = Chain {
        identity,
        keys,
        events: Vec::new(),
    };
    let elements = InitialProfile::builtin().unwrap().elements;
    c.push(
        2_000,
        1,
        Initiator::OwnerConsole,
        Change::ProfileCreated { elements },
    );
    c.push(
        3_000,
        1,
        Initiator::Aurora,
        Change::ElementAdded {
            element: interest(40),
        },
    );
    c.push(
        4_000,
        1,
        Initiator::Aurora,
        Change::ElementUpdated {
            element: interest(60),
        },
    );
    if rotated {
        c.push(
            ROTATED_AT + 1_000,
            2,
            Initiator::OwnerConsole,
            Change::ElementRetired {
                kind: Kind::Interest,
                key: ElementKey::new("music").unwrap(),
            },
        );
    }
    c
}

#[test]
fn valid_history_builds_the_profile() {
    let c = chain(false);
    let verified = c.verify().unwrap().unwrap();
    assert_eq!(verified.aurora_id, c.identity.aurora_id);
    assert_eq!(verified.profile_version, 3);
    assert_eq!(
        (verified.created_at_ms, verified.last_event_at_ms),
        (2_000, 4_000)
    );
    assert_eq!(verified.history.len(), 3);
    assert_eq!(verified.profile.count(Kind::Trait), 16);
    assert_eq!(
        verified
            .profile
            .get(Kind::Interest, &ElementKey::new("music").unwrap()),
        Some(&interest(60))
    );

    // После смены ключа прежние события остаются верными, новые подписаны новым ключом.
    let c = chain(true);
    let verified = c.verify().unwrap().unwrap();
    assert_eq!(verified.profile_version, 4);
    assert_eq!(verified.profile.count(Kind::Interest), 0);
}

#[test]
fn absent_personality_and_inconsistent_head_are_distinguished() {
    let c = chain(false);
    assert_eq!(verify(&c.identity, None, &[]), Ok(None));
    assert_eq!(
        verify(&c.identity, None, &c.events),
        Err(IntegrityError::MissingHead)
    );
    assert_eq!(
        verify(&c.identity, Some(&c.head()), &[]),
        Err(IntegrityError::EmptyHistory)
    );
    let mut head = c.head();
    head.head_seq = 2;
    assert_eq!(
        verify(&c.identity, Some(&head), &c.events),
        Err(IntegrityError::Head { field: "head_seq" })
    );
    let mut head = c.head();
    head.head_hash = c.events[1].hash.clone();
    assert_eq!(
        verify(&c.identity, Some(&head), &c.events),
        Err(IntegrityError::Head { field: "head_hash" })
    );
    let mut head = c.head();
    head.aurora_id = Uuid::now_v7();
    assert_eq!(
        verify(&c.identity, Some(&head), &c.events),
        Err(IntegrityError::Head { field: "aurora_id" })
    );
}

#[test]
fn tampering_is_detected() {
    type Tamper = fn(&mut Chain);
    type Expected = fn(&IntegrityError) -> bool;
    let cases: Vec<(&str, Tamper, Expected)> = vec![
        (
            "нагрузка изменена без пересчёта хеша",
            |c| {
                let text = String::from_utf8(c.events[1].payload.clone()).unwrap();
                c.events[1].payload = text
                    .replacen("\"level\":40", "\"level\":41", 1)
                    .into_bytes();
            },
            |e| matches!(e, IntegrityError::Hash { seq: 2 }),
        ),
        (
            "переподписано чужим ключом",
            |c| {
                c.keys[0] = IdentitySigningKey::generate().unwrap();
                c.reseal(1, 0, |p| p.reason = Reason::new("иначе").ok());
            },
            |e| matches!(e, IntegrityError::Signature { seq: 2 }),
        ),
        (
            "подпись перенесена с другого события",
            |c| c.events[1].signature = c.events[2].signature.clone(),
            |e| matches!(e, IntegrityError::Signature { seq: 2 }),
        ),
        (
            "событие удалено из середины",
            |c| {
                c.events.remove(1);
            },
            |e| {
                matches!(
                    e,
                    IntegrityError::Sequence {
                        seq: 3,
                        expected: 2
                    }
                )
            },
        ),
        (
            "события переставлены",
            |c| c.events.swap(1, 2),
            |e| matches!(e, IntegrityError::Sequence { .. }),
        ),
        (
            "столбец типа не совпадает с нагрузкой",
            |c| c.events[1].event_type = "element.retired".into(),
            |e| {
                matches!(
                    e,
                    IntegrityError::Column {
                        seq: 2,
                        field: "event_type"
                    }
                )
            },
        ),
        (
            "столбец времени не совпадает с нагрузкой",
            |c| c.events[1].recorded_at_ms += 1,
            |e| {
                matches!(
                    e,
                    IntegrityError::Column {
                        seq: 2,
                        field: "recorded_at"
                    }
                )
            },
        ),
        (
            "событие чужой идентичности",
            |c| c.reseal(1, 0, |p| p.aurora_id = Uuid::now_v7()),
            |e| matches!(e, IntegrityError::ForeignEvent { seq: 2, .. }),
        ),
        (
            "цепочка хешей разорвана",
            |c| c.reseal(2, 0, |p| p.prev_hash = Some("00".repeat(32))),
            |e| matches!(e, IntegrityError::BrokenChain { seq: 3 }),
        ),
        (
            "неизвестная версия формата",
            |c| c.reseal(1, 0, |p| p.format = 2),
            |e| matches!(e, IntegrityError::Format { seq: 2, format: 2 }),
        ),
        (
            "версия профиля не равна номеру",
            |c| c.reseal(1, 0, |p| p.profile_version = 5),
            |e| matches!(e, IntegrityError::ProfileVersion { seq: 2 }),
        ),
        (
            "время раньше предыдущего события",
            |c| c.reseal(2, 0, |p| p.recorded_at_ms = 2_500),
            |e| matches!(e, IntegrityError::TimeOrder { seq: 3 }),
        ),
        (
            "версия ключа, которой нет у идентичности",
            |c| c.reseal(1, 0, |p| p.key_version = 3),
            |e| matches!(e, IntegrityError::UnknownKey { seq: 2, version: 3 }),
        ),
        (
            "нарушение правила, подписанное настоящим ключом",
            |c| {
                c.reseal(1, 0, |p| {
                    p.change = Change::ElementRetired {
                        kind: Kind::Value,
                        key: ElementKey::new("honesty").unwrap(),
                    };
                });
            },
            |e| {
                matches!(
                    e,
                    IntegrityError::Rule {
                        seq: 2,
                        violation: RuleViolation::Forbidden { .. }
                    }
                )
            },
        ),
        (
            "изменение без основания",
            |c| c.reseal(1, 0, |p| p.reason = None),
            |e| {
                matches!(
                    e,
                    IntegrityError::Rule {
                        seq: 2,
                        violation: RuleViolation::ReasonRequired
                    }
                )
            },
        ),
        (
            "профиль создан Авророй",
            |c| c.reseal(0, 0, |p| p.initiator = Initiator::Aurora),
            |e| {
                matches!(
                    e,
                    IntegrityError::Rule {
                        seq: 1,
                        violation: RuleViolation::CreationByAurora
                    }
                )
            },
        ),
        (
            "нагрузка не разбирается",
            |c| {
                let mut p = c.payload(1);
                p.reason = None;
                let text = serde_json::to_string(&p).unwrap().replacen(
                    "\"reason\":null",
                    "\"reason\":null,\"mood\":\"x\"",
                    1,
                );
                let mut record = c.events[1].clone();
                record.hash = aurora_identity::event::payload_hash(text.as_bytes()).to_vec();
                record.payload = text.into_bytes();
                c.events[1] = record;
            },
            |e| matches!(e, IntegrityError::Malformed { seq: 2, .. }),
        ),
    ];
    for (name, tamper, expected) in cases {
        let mut c = chain(false);
        tamper(&mut c);
        // Вершина пересчитывается по подделанной истории: нарушение должно найтись и без неё.
        let error = c.verify().expect_err(name);
        assert!(expected(&error), "{name}: {error}");
    }
}

#[test]
fn retired_key_cannot_sign_new_events() {
    // Событие после смены ключа, подписанное прежним ключом (например, украденным), отклоняется.
    let mut c = chain(true);
    c.reseal(3, 0, |p| p.key_version = 1);
    assert_eq!(
        c.verify(),
        Err(IntegrityError::RetiredKey { seq: 4, version: 1 })
    );

    // Новый ключ не действует до своего введения: событие «задним числом» отклоняется.
    let mut c = chain(true);
    c.reseal(3, 1, |p| p.recorded_at_ms = ROTATED_AT - 1);
    assert_eq!(
        c.verify(),
        Err(IntegrityError::PrematureKey { seq: 4, version: 2 })
    );

    // Версия ключа не уменьшается: после события новым ключом прежний не используется.
    let mut c = chain(true);
    c.push(
        ROTATED_AT + 2_000,
        1,
        Initiator::OwnerConsole,
        Change::ElementAdded {
            element: interest(10),
        },
    );
    assert_eq!(
        c.verify(),
        Err(IntegrityError::KeyOrder { seq: 5, version: 1 })
    );
}
