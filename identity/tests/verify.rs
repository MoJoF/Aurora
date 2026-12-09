//! Проверка целостности истории без базы (`IDENTITY_V1.md` §6): корректная история проходит,
//! каждый вид подделки обнаруживается.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use aurora_identity::event::{self, Change, FORMAT, Initiator, KeyEntry, Payload};
use aurora_identity::{IdentitySigningKey, IntegrityError, KeyMismatch, verify};
use aurora_storage::Uuid;
use aurora_storage::identity::{EventRecord, IdentityRecord};

struct Chain {
    record: IdentityRecord,
    events: Vec<EventRecord>,
    keys: Vec<IdentitySigningKey>,
}

fn payload(
    aurora_id: Uuid,
    seq: i64,
    prev: Option<&EventRecord>,
    signer: i32,
    change: Change,
) -> Payload {
    Payload {
        format: FORMAT,
        aurora_id,
        seq,
        event_id: Uuid::now_v7(),
        prev_hash: prev.map(|p| event::hex(&p.hash)),
        recorded_at_ms: 1_000 + seq,
        identity_version: seq,
        key_version: signer,
        initiator: Initiator::OwnerConsole,
        reason: None,
        change,
    }
}

fn entry(version: i32, key: &IdentitySigningKey) -> KeyEntry {
    KeyEntry {
        version,
        public_key: key.public_key().to_base64(),
    }
}

/// История: создание и `rotations` смен ключа.
fn chain(rotations: usize) -> Chain {
    let aurora_id = Uuid::now_v7();
    let keys: Vec<IdentitySigningKey> = (0..=rotations)
        .map(|_| IdentitySigningKey::generate().unwrap())
        .collect();
    let genesis = payload(
        aurora_id,
        1,
        None,
        1,
        Change::Created {
            official_name: "Аврора".into(),
            key: entry(1, &keys[0]),
        },
    );
    let mut events = vec![event::seal(&genesis, &keys[0]).unwrap()];
    for i in 1..=rotations {
        let version = i32::try_from(i).unwrap();
        let seq = i64::from(version) + 1;
        let p = payload(
            aurora_id,
            seq,
            events.last(),
            version,
            Change::KeyRotated {
                key: entry(version + 1, &keys[i]),
            },
        );
        events.push(event::seal(&p, &keys[i - 1]).unwrap());
    }
    let last = events.last().unwrap();
    let record = IdentityRecord {
        aurora_id,
        official_name: "Аврора".into(),
        created_at_ms: 1_001,
        identity_version: last.seq,
        key_version: i32::try_from(keys.len()).unwrap(),
        head_seq: last.seq,
        head_hash: last.hash.clone(),
        version: last.seq,
    };
    Chain {
        record,
        events,
        keys,
    }
}

fn reseal(chain: &mut Chain, index: usize, signer: usize, change: impl FnOnce(&mut Payload)) {
    let mut p: Payload = serde_json::from_slice(&chain.events[index].payload).unwrap();
    change(&mut p);
    chain.events[index] = event::seal(&p, &chain.keys[signer]).unwrap();
}

#[test]
fn valid_history_verifies_and_anchors_to_current_key() {
    let c = chain(2);
    let verified = verify(&c.record, &c.events).unwrap();
    assert_eq!(verified.aurora_id, c.record.aurora_id);
    assert_eq!(verified.official_name, "Аврора");
    assert_eq!(verified.key_version(), 3);
    assert_eq!(verified.head.seq, 3);
    assert_eq!(verified.created_at_ms, 1_001);
    assert!(verified.check_key(&c.keys[2]).is_ok());
    assert_eq!(
        verified.check_key(&c.keys[0]),
        Err(KeyMismatch::Outdated {
            used: 1,
            current: 3
        })
    );
    let stranger = IdentitySigningKey::generate().unwrap();
    assert_eq!(
        verified.check_key(&stranger),
        Err(KeyMismatch::Unknown { current: 3 })
    );
}

#[test]
fn forged_history_with_another_key_fails_the_anchor() {
    // Самосогласованная подделка проходит проверку истории, но не якорь доверия.
    let real = chain(0);
    let forged = chain(0);
    let verified = verify(&forged.record, &forged.events).unwrap();
    assert!(matches!(
        verified.check_key(&real.keys[0]),
        Err(KeyMismatch::Unknown { .. })
    ));
}

type Tamper = fn(&mut Chain);
type Expected = fn(&IntegrityError) -> bool;

#[test]
fn every_kind_of_tampering_is_detected() {
    let cases: Vec<(&str, Tamper, Expected)> = vec![
        (
            "изменён байт нагрузки",
            |c| c.events[1].payload[10] ^= 1,
            |e| matches!(e, IntegrityError::Hash { seq: 2 }),
        ),
        (
            "нагрузка и хеш изменены без ключа",
            |c| {
                let text = String::from_utf8(c.events[0].payload.clone()).unwrap();
                let changed = text.replace("Аврора", "Другая").into_bytes();
                c.events[0].hash = event::payload_hash(&changed).to_vec();
                c.events[0].payload = changed;
            },
            |e| matches!(e, IntegrityError::Signature { seq: 1 }),
        ),
        (
            "испорчена подпись",
            |c| c.events[2].signature[0] ^= 1,
            |e| matches!(e, IntegrityError::Signature { seq: 3 }),
        ),
        (
            "удалено событие из середины",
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
            "отброшено последнее событие",
            |c| {
                c.events.pop();
            },
            |e| {
                matches!(
                    e,
                    IntegrityError::Record {
                        field: "identity_version"
                    }
                )
            },
        ),
        (
            "пустая история",
            |c| c.events.clear(),
            |e| matches!(e, IntegrityError::EmptyHistory),
        ),
        (
            "столбец типа не совпадает с нагрузкой",
            |c| c.events[1].event_type = "identity.created".into(),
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
            |c| c.events[0].recorded_at_ms += 1,
            |e| {
                matches!(
                    e,
                    IntegrityError::Column {
                        seq: 1,
                        field: "recorded_at"
                    }
                )
            },
        ),
        (
            "изменено имя в записи",
            |c| c.record.official_name = "Другая".into(),
            |e| {
                matches!(
                    e,
                    IntegrityError::Record {
                        field: "official_name"
                    }
                )
            },
        ),
        (
            "изменено время создания в записи",
            |c| c.record.created_at_ms = 0,
            |e| {
                matches!(
                    e,
                    IntegrityError::Record {
                        field: "created_at"
                    }
                )
            },
        ),
        (
            "изменена версия ключа в записи",
            |c| c.record.key_version = 1,
            |e| {
                matches!(
                    e,
                    IntegrityError::Record {
                        field: "key_version"
                    }
                )
            },
        ),
        (
            "изменена вершина в записи",
            |c| c.record.head_hash[0] ^= 1,
            |e| matches!(e, IntegrityError::Record { field: "head_hash" }),
        ),
        (
            "событие чужой идентичности",
            |c| reseal(c, 1, 0, |p| p.aurora_id = Uuid::now_v7()),
            |e| matches!(e, IntegrityError::ForeignEvent { seq: 2, .. }),
        ),
        (
            "цепочка хешей разорвана (переподписано верным ключом)",
            |c| reseal(c, 1, 0, |p| p.prev_hash = Some("00".repeat(32))),
            |e| matches!(e, IntegrityError::BrokenChain { seq: 2 }),
        ),
        (
            "смена ключа подписана новым ключом вместо прежнего",
            |c| reseal(c, 1, 1, |_| {}),
            |e| matches!(e, IntegrityError::Signature { seq: 2 }),
        ),
        (
            "пропуск версии ключа",
            |c| {
                reseal(c, 1, 0, |p| {
                    if let Change::KeyRotated { key } = &mut p.change {
                        key.version = 3;
                    }
                });
            },
            |e| matches!(e, IntegrityError::UnexpectedChange { seq: 2, .. }),
        ),
        (
            "повторное создание идентичности",
            |c| {
                reseal(c, 1, 0, |p| {
                    p.change = Change::Created {
                        official_name: "Аврора".into(),
                        key: KeyEntry {
                            version: 1,
                            public_key: "x".into(),
                        },
                    };
                });
            },
            |e| matches!(e, IntegrityError::UnexpectedChange { seq: 2, .. }),
        ),
        (
            "повторное использование прежнего ключа",
            |c| {
                let old = c.keys[0].public_key().to_base64();
                reseal(c, 2, 1, |p| {
                    if let Change::KeyRotated { key } = &mut p.change {
                        key.public_key = old;
                    }
                });
            },
            |e| matches!(e, IntegrityError::UnexpectedChange { seq: 3, .. }),
        ),
        (
            "неизвестная версия формата",
            |c| reseal(c, 0, 0, |p| p.format = 2),
            |e| matches!(e, IntegrityError::Format { seq: 1, format: 2 }),
        ),
        (
            "нагрузка не JSON",
            |c| {
                c.events[0].payload = b"not json".to_vec();
                c.events[0].hash = event::payload_hash(b"not json").to_vec();
            },
            |e| matches!(e, IntegrityError::Malformed { seq: 1, .. }),
        ),
    ];
    for (name, tamper, expected) in cases {
        let mut c = chain(2);
        tamper(&mut c);
        match verify(&c.record, &c.events) {
            Ok(_) => panic!("не обнаружено: {name}"),
            Err(e) => assert!(expected(&e), "{name}: неожиданная ошибка {e:?}"),
        }
    }
}

#[test]
fn history_must_start_with_creation() {
    let mut c = chain(1);
    c.events.remove(0);
    c.events[0].seq = 1;
    assert!(verify(&c.record, &c.events).is_err());
}
