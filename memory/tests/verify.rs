//! Проверка памяти без базы (`MEMORY_V1.md` §4.2): верная история проходит, каждый вид подделки истории и
//! таблиц обнаруживается.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use aurora_identity::chain::ChainError;
use aurora_identity::event as identity_event;
use aurora_identity::{IdentitySigningKey, Reason, SignaturePurpose, VerifiedIdentity};
use aurora_memory::convert::{row_from_link, row_from_memory};
use aurora_memory::event::{self, FORMAT, Payload};
use aurora_memory::model::NONCE_LEN;
use aurora_memory::rules::EventContext;
use aurora_memory::{
    Basis, Change, Content, Initiator, IntegrityError, Key, Kind, Link, LinkType, RecordMeta,
    RuleViolation, Sensitivity, Source, State, Status, verify,
};
use aurora_storage::identity::{EventRecord, IdentityRecord};
use aurora_storage::memory::{HeadRecord, Snapshot};
use uuid::Uuid;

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
    let payload = |seq: i64, at: i64, prev: Option<&EventRecord>, change| identity_event::Payload {
        format: identity_event::FORMAT,
        aurora_id,
        seq,
        event_id: Uuid::now_v7(),
        prev_hash: prev.map(|p| identity_event::hex(&p.hash)),
        recorded_at_ms: at,
        identity_version: seq,
        key_version: 1,
        initiator: identity_event::Initiator::OwnerConsole,
        reason: None,
        change,
    };
    let genesis = payload(
        1,
        1_000,
        None,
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

/// История памяти, которую пишут тесты: состояние, события и время.
struct History {
    identity: VerifiedIdentity,
    keys: Vec<IdentitySigningKey>,
    state: State,
    events: Vec<EventRecord>,
    now: i64,
}

impl History {
    fn new(rotated: bool) -> Self {
        let (identity, keys) = identity(rotated);
        Self {
            identity,
            keys,
            state: State::default(),
            events: Vec::new(),
            now: 2_000,
        }
    }

    /// Записывает событие без проверки правил, подписанное ключом версии `key_version`.
    fn push_raw(
        &mut self,
        initiator: Initiator,
        change: Change,
        key_version: i32,
        purpose_override: Option<SignaturePurpose>,
    ) {
        self.now += 1_000;
        let payload = Payload {
            format: FORMAT,
            aurora_id: self.identity.aurora_id,
            seq: i64::try_from(self.events.len()).unwrap() + 1,
            event_id: Uuid::now_v7(),
            prev_hash: self.events.last().map(|e| identity_event::hex(&e.hash)),
            recorded_at_ms: self.now,
            key_version,
            initiator,
            reason: Some(Reason::new("основание").unwrap()),
            change,
        };
        let key = &self.keys[usize::try_from(key_version - 1).unwrap()];
        let mut sealed = event::seal(&payload, key).unwrap();
        if let Some(purpose) = purpose_override {
            sealed.signature = key.sign_for(purpose, &sealed.payload).to_vec();
        }
        self.events.push(sealed);
    }

    /// Записывает изменение по правилам, подписанное ключом, действующим в момент записи.
    fn write(&mut self, initiator: Initiator, change: Change, content: Option<&Content>) {
        let seq = i64::try_from(self.events.len()).unwrap() + 1;
        let at = self.now + 1_000;
        let reason = Reason::new("основание").unwrap();
        self.state
            .apply(
                EventContext {
                    seq,
                    recorded_at_ms: at,
                    initiator,
                    reason: Some(&reason),
                },
                &change,
                content,
            )
            .unwrap();
        let version = (1..=self.identity.key_version())
            .rev()
            .find(|v| {
                self.identity
                    .key_introduced_at_ms(*v)
                    .is_none_or(|introduced| introduced <= at)
            })
            .unwrap();
        self.push_raw(initiator, change, version, None);
    }

    fn remember(&mut self, summary: &str, property: Option<(&str, &str)>) -> Uuid {
        let content = Content {
            nonce: [3; NONCE_LEN],
            summary: summary.into(),
            details: "подробности".into(),
            subject: property.map(|_| Key::new("owner").unwrap()),
            attribute: property.map(|(a, _)| Key::new(a).unwrap()),
            value: property.map(|(_, v)| v.into()),
            participants: vec![Key::new("owner").unwrap()],
            source_ref: Some("разговор".into()),
        };
        let meta = RecordMeta {
            record_id: Uuid::now_v7(),
            kind: Kind::Fact,
            source: Source::Owner,
            basis: Basis::Reported,
            confidence: None,
            importance: 60,
            sensitivity: Sensitivity::Personal,
            occurred_at_ms: None,
            ended_at_ms: None,
            supersedes: None,
            sources: vec![],
            content_hash: identity_event::hex(&content.hash()),
        };
        let id = meta.record_id;
        self.write(
            Initiator::OwnerConsole,
            Change::Recorded { record: meta },
            Some(&content),
        );
        id
    }

    fn snapshot(&self) -> Snapshot {
        let last = self.events.last();
        Snapshot {
            head: last.map(|e| HeadRecord {
                aurora_id: self.identity.aurora_id,
                head_seq: e.seq,
                head_hash: e.hash.clone(),
                version: e.seq,
            }),
            events: self.events.clone(),
            records: self
                .state
                .records()
                .map(|m| row_from_memory(m).unwrap())
                .collect(),
            links: self.state.links().map(row_from_link).collect(),
        }
    }
}

/// Типичная история: три знания, связь, архив, стирание.
fn sample() -> (History, Uuid, Uuid, Uuid) {
    let mut h = History::new(false);
    let a = h.remember("Владелец любит джаз", Some(("favorite-music", "джаз")));
    let b = h.remember("Владелец живёт в Москве", Some(("city", "Москва")));
    let c = h.remember("Номер карты владельца", None);
    h.write(
        Initiator::OwnerConsole,
        Change::Linked {
            link: Link {
                link_id: Uuid::now_v7(),
                from: a,
                to: b,
                link_type: LinkType::RelatedTo,
            },
        },
        None,
    );
    h.write(Initiator::Aurora, Change::Archived { record_id: b }, None);
    h.write(
        Initiator::OwnerConsole,
        Change::Erased { record_id: c },
        None,
    );
    (h, a, b, c)
}

#[test]
fn valid_history_rebuilds_state() {
    let (h, a, b, c) = sample();
    let verified = verify(&h.identity, &h.snapshot()).unwrap();
    assert_eq!(verified.state, h.state);
    assert_eq!(verified.history.len(), 6);
    assert_eq!(verified.head.unwrap().seq, 6);
    assert_eq!(verified.state.get(a).unwrap().status, Status::Active);
    assert_eq!(verified.state.get(b).unwrap().status, Status::Archived);
    let erased = verified.state.get(c).unwrap();
    assert_eq!(erased.status, Status::Erased);
    assert!(erased.content.is_none());

    let empty = History::new(false);
    let verified = verify(&empty.identity, &empty.snapshot()).unwrap();
    assert!(verified.head.is_none());
    assert_eq!(verified.state, State::default());
}

type Tamper = fn(&mut Snapshot, Uuid, Uuid, Uuid);
type Expected = fn(&IntegrityError) -> bool;

#[test]
fn every_kind_of_table_tampering_is_detected() {
    let cases: Vec<(&str, Tamper, Expected)> = vec![
        (
            "подменено содержание",
            |s, a, _, _| {
                let row = s.records.iter_mut().find(|r| r.record_id == a).unwrap();
                row.content.as_mut().unwrap().summary = "Владелец любит рэп".into();
            },
            |e| matches!(e, IntegrityError::ContentHash { .. }),
        ),
        (
            "подменено значение свойства",
            |s, a, _, _| {
                let row = s.records.iter_mut().find(|r| r.record_id == a).unwrap();
                row.content.as_mut().unwrap().value = Some("рэп".into());
            },
            |e| matches!(e, IntegrityError::ContentHash { .. }),
        ),
        (
            "изменено состояние",
            |s, _, b, _| {
                let row = s.records.iter_mut().find(|r| r.record_id == b).unwrap();
                row.status = "active".into();
            },
            |e| matches!(e, IntegrityError::Mismatch(m) if m.contains("status")),
        ),
        (
            "изменена важность",
            |s, a, _, _| {
                let row = s.records.iter_mut().find(|r| r.record_id == a).unwrap();
                row.importance = 100;
            },
            |e| matches!(e, IntegrityError::Mismatch(m) if m.contains("importance")),
        ),
        (
            "изменена достоверность",
            |s, a, _, _| {
                let row = s.records.iter_mut().find(|r| r.record_id == a).unwrap();
                row.basis = "confirmed".into();
            },
            |e| matches!(e, IntegrityError::Mismatch(m) if m.contains("basis")),
        ),
        (
            "подменён ключ дубликата",
            |s, a, _, _| {
                let row = s.records.iter_mut().find(|r| r.record_id == a).unwrap();
                row.dedup_hash = Some(vec![0; 32]);
            },
            |e| matches!(e, IntegrityError::Mismatch(m) if m.contains("dedup_hash")),
        ),
        (
            "стёртое содержание возвращено",
            |s, a, _, c| {
                let content = s
                    .records
                    .iter()
                    .find(|r| r.record_id == a)
                    .unwrap()
                    .content
                    .clone();
                let row = s.records.iter_mut().find(|r| r.record_id == c).unwrap();
                row.content = content;
            },
            |e| matches!(e, IntegrityError::ContentHash { .. }),
        ),
        (
            "удалено воспоминание",
            |s, a, _, _| s.records.retain(|r| r.record_id != a),
            |e| matches!(e, IntegrityError::Mismatch(m) if m.contains("нет воспоминания")),
        ),
        (
            "добавлено воспоминание",
            |s, a, _, _| {
                let mut row = s.records.iter().find(|r| r.record_id == a).unwrap().clone();
                row.record_id = Uuid::now_v7();
                s.records.push(row);
            },
            |e| matches!(e, IntegrityError::Mismatch(m) if m.contains("не записано")),
        ),
        (
            "удалена связь",
            |s, _, _, _| s.links.clear(),
            |e| matches!(e, IntegrityError::Mismatch(m) if m.contains("нет связи")),
        ),
        (
            "изменён тип связи",
            |s, _, _, _| s.links[0].link_type = "contradicts".into(),
            |e| matches!(e, IntegrityError::Mismatch(m) if m.contains("изменена")),
        ),
        (
            "добавлена связь",
            |s, a, b, _| {
                let mut link = s.links[0].clone();
                link.link_id = Uuid::now_v7();
                link.from_id = b;
                link.to_id = a;
                s.links.push(link);
            },
            |e| matches!(e, IntegrityError::Mismatch(m) if m.contains("не записана")),
        ),
        (
            "изменена нагрузка события",
            |s, _, _, _| s.events[1].payload[10] ^= 1,
            |e| matches!(e, IntegrityError::Chain(ChainError::Hash { seq: 2 })),
        ),
        (
            "удалено последнее событие",
            |s, _, _, _| {
                s.events.pop();
            },
            |e| matches!(e, IntegrityError::Head { .. } | IntegrityError::Mismatch(_)),
        ),
        (
            "удалено событие из середины",
            |s, _, _, _| {
                s.events.remove(2);
            },
            |e| {
                matches!(
                    e,
                    IntegrityError::Chain(ChainError::Sequence {
                        seq: 4,
                        expected: 3
                    })
                )
            },
        ),
        (
            "нет вершины",
            |s, _, _, _| s.head = None,
            |e| matches!(e, IntegrityError::MissingHead),
        ),
        (
            "вершина указывает не на последнее событие",
            |s, _, _, _| s.head.as_mut().unwrap().head_hash = vec![1; 32],
            |e| matches!(e, IntegrityError::Head { field: "head_hash" }),
        ),
        (
            "строки без истории",
            |s, _, _, _| {
                s.events.clear();
                s.head = None;
            },
            |e| matches!(e, IntegrityError::Orphans),
        ),
    ];
    for (name, tamper, expected) in cases {
        let (h, a, b, c) = sample();
        let mut snapshot = h.snapshot();
        tamper(&mut snapshot, a, b, c);
        let err = verify(&h.identity, &snapshot).expect_err(name);
        assert!(expected(&err), "{name}: {err:?}");
    }
}

#[test]
fn forged_events_are_detected() {
    // Подпись с назначением личности не подходит к памяти.
    let mut h = History::new(false);
    let a = h.remember("Сведение", None);
    h.push_raw(
        Initiator::OwnerConsole,
        Change::Archived { record_id: a },
        1,
        Some(SignaturePurpose::PersonalityEvent),
    );
    let mut snapshot = h.snapshot();
    snapshot.records[0].status = "archived".into();
    assert_eq!(
        verify(&h.identity, &snapshot).unwrap_err(),
        IntegrityError::Chain(ChainError::Signature { seq: 2 })
    );

    // Подписанное ключом событие стирания от имени Авроры нарушает правила.
    let mut h = History::new(false);
    let a = h.remember("Сведение", None);
    h.push_raw(Initiator::Aurora, Change::Erased { record_id: a }, 1, None);
    assert_eq!(
        verify(&h.identity, &h.snapshot()).unwrap_err(),
        IntegrityError::Rule {
            seq: 2,
            violation: RuleViolation::EraseForbidden
        }
    );

    // Память чужой идентичности.
    let (h, ..) = sample();
    let (other, _) = identity(false);
    let err = verify(&other, &h.snapshot()).unwrap_err();
    assert_eq!(err, IntegrityError::Head { field: "aurora_id" });
}

#[test]
fn key_rotation_window_is_enforced() {
    // До смены ключа в 10 000 — ключ версии 1; после — только версии 2.
    let mut h = History::new(true);
    h.remember("До смены ключа", None);
    h.now = ROTATED_AT;
    let after = h.remember("После смены ключа", None);
    assert!(verify(&h.identity, &h.snapshot()).is_ok());
    assert_eq!(h.identity.key_version(), 2);

    let archived = |h: &History, id: Uuid| {
        let mut snapshot = h.snapshot();
        let row = snapshot
            .records
            .iter_mut()
            .find(|r| r.record_id == id)
            .unwrap();
        row.status = "archived".into();
        snapshot
    };

    // После событий нового ключа старый не принимается.
    let mut later = History::new(true);
    later.identity = h.identity.clone();
    std::mem::swap(&mut later.keys, &mut h.keys);
    later.state = h.state.clone();
    later.events = h.events.clone();
    later.now = h.now;
    later.push_raw(
        Initiator::OwnerConsole,
        Change::Archived { record_id: after },
        1,
        None,
    );
    let err = verify(&later.identity, &archived(&later, after)).unwrap_err();
    assert_eq!(
        err,
        IntegrityError::Chain(ChainError::KeyOrder { seq: 3, version: 1 })
    );

    // Заменённый ключ после смены отклоняется, даже если новым ещё ничего не подписано.
    let mut stale = History::new(true);
    let id = stale.remember("До смены ключа", None);
    stale.now = ROTATED_AT;
    stale.push_raw(
        Initiator::OwnerConsole,
        Change::Archived { record_id: id },
        1,
        None,
    );
    let err = verify(&stale.identity, &archived(&stale, id)).unwrap_err();
    assert_eq!(
        err,
        IntegrityError::Chain(ChainError::RetiredKey { seq: 2, version: 1 })
    );

    // Новый ключ до его введения отклоняется.
    let mut early = History::new(true);
    let id = early.remember("До смены ключа", None);
    early.push_raw(
        Initiator::OwnerConsole,
        Change::Archived { record_id: id },
        2,
        None,
    );
    let err = verify(&early.identity, &archived(&early, id)).unwrap_err();
    assert_eq!(
        err,
        IntegrityError::Chain(ChainError::PrematureKey { seq: 2, version: 2 })
    );
}
