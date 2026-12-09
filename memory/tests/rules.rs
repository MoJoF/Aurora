//! Правила памяти для обоих инициаторов (`MEMORY_V1.md` §6–7), без базы.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use aurora_identity::Reason;
use aurora_memory::model::NONCE_LEN;
use aurora_memory::rules::EventContext;
use aurora_memory::{
    Basis, Change, ConflictCause, Content, Initiator, Key, Kind, Link, LinkType, RecordMeta,
    RuleViolation, Sensitivity, Source, State, Status,
};
use uuid::Uuid;

struct Fixture {
    state: State,
    seq: i64,
    reason: Reason,
}

impl Fixture {
    fn new() -> Self {
        Self {
            state: State::default(),
            seq: 0,
            reason: Reason::new("основание").unwrap(),
        }
    }

    fn apply(
        &mut self,
        initiator: Initiator,
        reason: bool,
        change: &Change,
        content: Option<&Content>,
    ) -> Result<(), RuleViolation> {
        let seq = self.seq + 1;
        let before = self.state.clone();
        let result = self.state.apply(
            EventContext {
                seq,
                recorded_at_ms: seq * 1000,
                initiator,
                reason: reason.then_some(&self.reason),
            },
            change,
            content,
        );
        match result {
            Ok(()) => self.seq = seq,
            Err(_) => assert_eq!(
                self.state, before,
                "отклонённое изменение не меняет состояние"
            ),
        }
        result
    }

    /// Записывает знание о свойстве `owner.<attribute> = value`.
    fn fact(
        &mut self,
        summary: &str,
        property: Option<(&str, &str)>,
    ) -> Result<Uuid, RuleViolation> {
        let (meta, content) = fact(summary, property);
        let id = meta.record_id;
        self.apply(
            Initiator::Aurora,
            false,
            &Change::Recorded { record: meta },
            Some(&content),
        )?;
        Ok(id)
    }

    fn status(&self, id: Uuid) -> Status {
        self.state.get(id).unwrap().status
    }
}

fn content(summary: &str, property: Option<(&str, &str)>) -> Content {
    Content {
        nonce: [1; NONCE_LEN],
        summary: summary.into(),
        details: String::new(),
        subject: property.map(|_| Key::new("owner").unwrap()),
        attribute: property.map(|(a, _)| Key::new(a).unwrap()),
        value: property.map(|(_, v)| v.to_owned()),
        participants: vec![],
        source_ref: None,
    }
}

fn meta_for(content: &Content, kind: Kind) -> RecordMeta {
    RecordMeta {
        record_id: Uuid::now_v7(),
        kind,
        source: Source::Aurora,
        basis: Basis::Inferred,
        confidence: Some(70),
        importance: 50,
        sensitivity: Sensitivity::Personal,
        occurred_at_ms: (kind == Kind::Episode).then_some(500),
        ended_at_ms: None,
        supersedes: None,
        sources: vec![],
        content_hash: aurora_identity::event::hex(&content.hash()),
    }
}

fn fact(summary: &str, property: Option<(&str, &str)>) -> (RecordMeta, Content) {
    let content = content(summary, property);
    (meta_for(&content, Kind::Fact), content)
}

#[test]
fn recording_requires_valid_unique_content() {
    let mut f = Fixture::new();
    let first = f
        .fact("Владелец любит джаз", Some(("favorite-music", "джаз")))
        .unwrap();

    // Тот же смысл с другим регистром и пробелами — дубликат.
    let err = f
        .fact("владелец  ЛЮБИТ джаз", Some(("favorite-music", "джаз")))
        .unwrap_err();
    assert_eq!(err, RuleViolation::Duplicate(first));

    // Хеш содержания должен совпадать со сведениями.
    let (meta, mut content) = fact("Другое", None);
    content.summary = "Подменено".into();
    assert_eq!(
        f.apply(
            Initiator::Aurora,
            false,
            &Change::Recorded { record: meta },
            Some(&content)
        ),
        Err(RuleViolation::ContentHash)
    );

    // Повтор идентификатора.
    let (mut meta, content) = fact("Третье", None);
    meta.record_id = first;
    assert_eq!(
        f.apply(
            Initiator::Aurora,
            false,
            &Change::Recorded { record: meta },
            Some(&content)
        ),
        Err(RuleViolation::AlreadyExists(first))
    );

    // Вывод модели не становится подтверждённым фактом.
    let (mut meta, content) = fact("Модель уверена", None);
    meta.source = Source::Model;
    meta.basis = Basis::Confirmed;
    assert!(matches!(
        f.apply(
            Initiator::Aurora,
            false,
            &Change::Recorded { record: meta },
            Some(&content)
        ),
        Err(RuleViolation::Invalid(_))
    ));
}

#[test]
fn correction_supersedes_and_keeps_history() {
    let mut f = Fixture::new();
    let old = f
        .fact("Владелец любит джаз", Some(("favorite-music", "джаз")))
        .unwrap();
    let (mut meta, content) = fact("Владелец теперь любит рок", Some(("favorite-music", "рок")));
    meta.supersedes = Some(old);
    let new = meta.record_id;
    f.apply(
        Initiator::Aurora,
        false,
        &Change::Recorded { record: meta },
        Some(&content),
    )
    .unwrap();
    assert_eq!(f.status(old), Status::Superseded);
    assert_eq!(f.status(new), Status::Active);
    assert!(
        f.state.conflicts().is_empty(),
        "заменённое не противоречит новому"
    );

    // Заменить можно только действующее того же вида.
    let (mut meta, content) = fact("Ещё одна замена", None);
    meta.supersedes = Some(old);
    assert_eq!(
        f.apply(
            Initiator::Aurora,
            false,
            &Change::Recorded { record: meta },
            Some(&content)
        ),
        Err(RuleViolation::SupersedeTarget(old))
    );
    let episode_content = content_with_kind("Разговор о музыке");
    let mut episode = meta_for(&episode_content, Kind::Episode);
    episode.supersedes = Some(new);
    assert_eq!(
        f.apply(
            Initiator::Aurora,
            false,
            &Change::Recorded { record: episode },
            Some(&episode_content)
        ),
        Err(RuleViolation::SupersedeTarget(new))
    );

    // Исправление только важности с тем же содержанием — не дубликат заменяемого.
    let (mut meta, content) = fact("Владелец теперь любит рок", Some(("favorite-music", "рок")));
    meta.importance = 90;
    meta.supersedes = Some(new);
    f.apply(
        Initiator::Aurora,
        false,
        &Change::Recorded { record: meta },
        Some(&content),
    )
    .unwrap();
    assert_eq!(f.status(new), Status::Superseded);
}

fn content_with_kind(summary: &str) -> Content {
    content(summary, None)
}

#[test]
fn lifecycle_transitions_and_reasons() {
    let mut f = Fixture::new();
    let id = f.fact("Сведение", None).unwrap();
    let archive = Change::Archived { record_id: id };
    assert_eq!(
        f.apply(Initiator::Aurora, false, &archive, None),
        Err(RuleViolation::ReasonRequired)
    );
    f.apply(Initiator::Aurora, true, &archive, None).unwrap();
    assert_eq!(f.status(id), Status::Archived);
    assert_eq!(
        f.apply(Initiator::Aurora, true, &archive, None),
        Err(RuleViolation::Transition { from: "archived" })
    );
    f.apply(
        Initiator::Aurora,
        true,
        &Change::Forgotten { record_id: id },
        None,
    )
    .unwrap();
    assert_eq!(f.status(id), Status::Forgotten);

    // Пока забыто, такое же воспоминание можно записать снова; тогда возврат забытого — дубликат.
    let again = f.fact("Сведение", None).unwrap();
    assert_eq!(
        f.apply(
            Initiator::Aurora,
            true,
            &Change::Restored { record_id: id },
            None
        ),
        Err(RuleViolation::Duplicate(again))
    );
    f.apply(
        Initiator::Aurora,
        true,
        &Change::Archived { record_id: again },
        None,
    )
    .unwrap();
    f.apply(
        Initiator::OwnerConsole,
        true,
        &Change::Restored { record_id: id },
        None,
    )
    .unwrap();
    assert_eq!(f.status(id), Status::Active);
    assert_eq!(
        f.apply(
            Initiator::Aurora,
            true,
            &Change::Restored { record_id: id },
            None
        ),
        Err(RuleViolation::Transition { from: "active" })
    );
    let missing = Uuid::now_v7();
    assert_eq!(
        f.apply(
            Initiator::Aurora,
            true,
            &Change::Archived { record_id: missing },
            None
        ),
        Err(RuleViolation::NotFound(missing))
    );
}

#[test]
fn only_owner_erases() {
    let mut f = Fixture::new();
    let id = f.fact("Личное", Some(("secret", "x"))).unwrap();
    let erase = Change::Erased { record_id: id };
    assert_eq!(
        f.apply(Initiator::Aurora, true, &erase, None),
        Err(RuleViolation::EraseForbidden)
    );
    assert_eq!(
        f.apply(Initiator::OwnerConsole, false, &erase, None),
        Err(RuleViolation::ReasonRequired)
    );
    f.apply(Initiator::OwnerConsole, true, &erase, None)
        .unwrap();
    let memory = f.state.get(id).unwrap();
    assert_eq!(memory.status, Status::Erased);
    assert!(memory.content.is_none(), "содержание стёрто");
    assert!(
        !memory.meta.content_hash.is_empty(),
        "сведения и хеш остаются"
    );
    assert_eq!(
        f.apply(Initiator::OwnerConsole, true, &erase, None),
        Err(RuleViolation::Erased(id))
    );
    assert_eq!(
        f.apply(
            Initiator::OwnerConsole,
            true,
            &Change::Restored { record_id: id },
            None
        ),
        Err(RuleViolation::Erased(id))
    );
    // Стёртое не мешает записать то же самое заново.
    f.fact("Личное", Some(("secret", "x"))).unwrap();
}

#[test]
fn links_and_summaries_reference_existing_memories() {
    let mut f = Fixture::new();
    let a = f.fact("Первое", None).unwrap();
    let b = f.fact("Второе", None).unwrap();
    let link = |from, to, link_type| Change::Linked {
        link: Link {
            link_id: Uuid::now_v7(),
            from,
            to,
            link_type,
        },
    };
    assert_eq!(
        f.apply(
            Initiator::Aurora,
            false,
            &link(a, b, LinkType::Supports),
            None
        ),
        Err(RuleViolation::ReasonRequired)
    );
    f.apply(
        Initiator::Aurora,
        true,
        &link(a, b, LinkType::Supports),
        None,
    )
    .unwrap();
    assert_eq!(
        f.apply(
            Initiator::Aurora,
            true,
            &link(a, b, LinkType::Supports),
            None
        ),
        Err(RuleViolation::DuplicateLink)
    );
    f.apply(
        Initiator::Aurora,
        true,
        &link(b, a, LinkType::Supports),
        None,
    )
    .unwrap();
    assert_eq!(
        f.apply(
            Initiator::Aurora,
            true,
            &link(a, a, LinkType::RelatedTo),
            None
        ),
        Err(RuleViolation::SelfLink)
    );
    let missing = Uuid::now_v7();
    assert_eq!(
        f.apply(
            Initiator::Aurora,
            true,
            &link(a, missing, LinkType::RelatedTo),
            None
        ),
        Err(RuleViolation::NotFound(missing))
    );

    // Обобщение ссылается на существующие источники и не удаляет их.
    let summary_content = content("Итог двух сведений", None);
    let mut summary = meta_for(&summary_content, Kind::Summary);
    summary.source = Source::Consolidation;
    summary.sources = vec![a, missing];
    assert_eq!(
        f.apply(
            Initiator::Aurora,
            false,
            &Change::Recorded {
                record: summary.clone()
            },
            Some(&summary_content)
        ),
        Err(RuleViolation::NotFound(missing))
    );
    summary.sources = vec![a, b];
    f.apply(
        Initiator::Aurora,
        false,
        &Change::Recorded {
            record: summary.clone(),
        },
        Some(&summary_content),
    )
    .unwrap();
    assert_eq!(f.status(a), Status::Active);

    // Стёртое нельзя связать.
    f.apply(
        Initiator::OwnerConsole,
        true,
        &Change::Erased { record_id: b },
        None,
    )
    .unwrap();
    assert_eq!(
        f.apply(
            Initiator::Aurora,
            true,
            &link(a, b, LinkType::RelatedTo),
            None
        ),
        Err(RuleViolation::Erased(b))
    );

    // Связи в обе стороны на глубину 2.
    let related = f.state.related(summary.record_id, 2);
    assert!(related.is_empty(), "у обобщения нет связей");
    let c = f.fact("Третье", None).unwrap();
    f.apply(
        Initiator::Aurora,
        true,
        &link(c, a, LinkType::Follows),
        None,
    )
    .unwrap();
    assert_eq!(f.state.related(c, 1), vec![(a, 1)]);
    let mut deep = f.state.related(c, 2);
    deep.sort();
    let mut expected = vec![(a, 1), (b, 2)];
    expected.sort();
    assert_eq!(deep, expected);
}

#[test]
fn conflicts_are_detected_not_resolved() {
    let mut f = Fixture::new();
    let jazz = f
        .fact("Любит джаз", Some(("favorite-music", "джаз")))
        .unwrap();
    let rock = f
        .fact("Любит рок", Some(("favorite-music", "рок")))
        .unwrap();
    f.fact("Живёт в Москве", Some(("city", "Москва"))).unwrap();
    let conflicts = f.state.conflicts();
    assert_eq!(conflicts.len(), 1);
    assert!(conflicts[0].involves(jazz) && conflicts[0].involves(rock));
    assert_eq!(
        conflicts[0].cause,
        ConflictCause::Property {
            subject: "owner".into(),
            attribute: "favorite-music".into()
        }
    );
    // Оба остаются действующими: противоречие не разрешается автоматически.
    assert_eq!(f.status(jazz), Status::Active);
    assert_eq!(f.status(rock), Status::Active);

    // Связь `contradicts` — тоже противоречие; архивирование снимает оба.
    let x = f.fact("Сведение X", None).unwrap();
    let y = f.fact("Сведение Y", None).unwrap();
    f.apply(
        Initiator::Aurora,
        true,
        &Change::Linked {
            link: Link {
                link_id: Uuid::now_v7(),
                from: x,
                to: y,
                link_type: LinkType::Contradicts,
            },
        },
        None,
    )
    .unwrap();
    assert_eq!(f.state.conflicts().len(), 2);
    f.apply(
        Initiator::Aurora,
        true,
        &Change::Archived { record_id: jazz },
        None,
    )
    .unwrap();
    f.apply(
        Initiator::Aurora,
        true,
        &Change::Forgotten { record_id: y },
        None,
    )
    .unwrap();
    assert!(f.state.conflicts().is_empty());
}
