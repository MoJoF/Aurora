//! Правила изменения личности без базы (`PERSONALITY_V1.md` §6): что может владелец, что может Аврора,
//! постепенность изменения черт.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use aurora_identity::Reason;
use aurora_personality::model::{Activity, BeliefType, MAX_ELEMENTS_PER_KIND, Polarity, Stability};
use aurora_personality::rules::{self, TRAIT_CHANGE_INTERVAL_MS};
use aurora_personality::{
    Change, Element, ElementKey, InitialProfile, Initiator, Kind, Level, Profile, RuleViolation,
};

const OWNER: Initiator = Initiator::OwnerConsole;
const AURORA: Initiator = Initiator::Aurora;
const DAY: i64 = TRAIT_CHANGE_INTERVAL_MS;

fn key(text: &str) -> ElementKey {
    ElementKey::new(text).unwrap()
}

fn reason() -> Reason {
    Reason::new("основание").unwrap()
}

fn created() -> Profile {
    let mut profile = Profile::default();
    let elements = InitialProfile::builtin().unwrap().elements;
    rules::apply(
        &mut profile,
        true,
        OWNER,
        None,
        &Change::ProfileCreated { elements },
        0,
    )
    .unwrap();
    profile
}

fn apply(
    profile: &mut Profile,
    initiator: Initiator,
    change: Change,
    at: i64,
) -> Result<(), RuleViolation> {
    rules::apply(profile, false, initiator, Some(&reason()), &change, at)
}

fn trait_of(profile: &Profile, name: &str) -> Element {
    profile.get(Kind::Trait, &key(name)).unwrap().clone()
}

fn with_strength(element: &Element, value: u8) -> Element {
    let mut element = element.clone();
    if let Element::Trait { strength, .. } = &mut element {
        *strength = Level::new(value).unwrap();
    }
    element
}

fn interest(name: &str, level: u8) -> Element {
    Element::Interest {
        key: key(name),
        name: "Музыка".into(),
        description: String::new(),
        level: Level::new(level).unwrap(),
        status: Activity::Active,
    }
}

fn belief(basis: Option<&str>) -> Element {
    Element::Belief {
        key: key("open-source"),
        statement: "Открытый код полезен".into(),
        belief_type: BeliefType::Opinion,
        confidence: Level::new(60).unwrap(),
        basis: basis.map(Into::into),
    }
}

fn value(name: &str) -> Element {
    Element::Value {
        key: key(name),
        name: "Ценность".into(),
        description: String::new(),
    }
}

#[test]
fn profile_is_created_once_and_only_by_owner() {
    let elements = InitialProfile::builtin().unwrap().elements;
    let create = Change::ProfileCreated {
        elements: elements.clone(),
    };
    let mut profile = Profile::default();
    assert_eq!(
        rules::apply(&mut profile, true, AURORA, None, &create, 0),
        Err(RuleViolation::CreationByAurora)
    );
    assert!(profile.is_empty());
    let mut profile = created();
    assert_eq!(profile.count(Kind::Trait), 16);
    assert_eq!(
        rules::apply(&mut profile, false, OWNER, Some(&reason()), &create, 1),
        Err(RuleViolation::AlreadyCreated)
    );
    // История начинается только с создания профиля.
    let mut empty = Profile::default();
    let add = Change::ElementAdded {
        element: interest("music", 50),
    };
    assert_eq!(
        rules::apply(&mut empty, true, OWNER, Some(&reason()), &add, 0),
        Err(RuleViolation::NotCreated)
    );
}

#[test]
fn initial_profile_must_be_consistent() {
    let mut duplicate = InitialProfile::builtin().unwrap().elements;
    duplicate.push(duplicate[0].clone());
    let mut profile = Profile::default();
    let result = rules::apply(
        &mut profile,
        true,
        OWNER,
        None,
        &Change::ProfileCreated {
            elements: duplicate,
        },
        0,
    );
    assert!(matches!(result, Err(RuleViolation::AlreadyActive { .. })));
    assert!(profile.is_empty());

    let too_many: Vec<Element> = (0..=MAX_ELEMENTS_PER_KIND)
        .map(|i| Element::Habit {
            key: key(&format!("h{i}")),
            description: "Привычка".into(),
            status: Activity::Active,
        })
        .collect();
    let result = rules::apply(
        &mut profile,
        true,
        OWNER,
        None,
        &Change::ProfileCreated { elements: too_many },
        0,
    );
    assert_eq!(result, Err(RuleViolation::TooMany { kind: Kind::Habit }));

    let invalid = vec![Element::Habit {
        key: key("h"),
        description: "строка\nс переводом".into(),
        status: Activity::Active,
    }];
    let result = rules::apply(
        &mut profile,
        true,
        OWNER,
        None,
        &Change::ProfileCreated { elements: invalid },
        0,
    );
    assert!(matches!(result, Err(RuleViolation::InvalidElement { .. })));
}

#[test]
fn every_change_needs_a_reason() {
    let mut profile = created();
    let add = Change::ElementAdded {
        element: interest("music", 50),
    };
    for initiator in [OWNER, AURORA] {
        assert_eq!(
            rules::apply(&mut profile, false, initiator, None, &add, 1),
            Err(RuleViolation::ReasonRequired)
        );
    }
}

#[test]
fn aurora_cannot_change_values_relationship_or_the_set_of_traits() {
    let mut profile = created();
    let before = profile.clone();
    let forbidden = [
        Change::ElementAdded {
            element: value("new-value"),
        },
        Change::ElementUpdated {
            element: Element::Value {
                key: key("honesty"),
                name: "Честность".into(),
                description: "иначе".into(),
            },
        },
        Change::ElementRetired {
            kind: Kind::Value,
            key: key("honesty"),
        },
        Change::ElementRetired {
            kind: Kind::Relationship,
            key: key("owner"),
        },
        Change::ElementUpdated {
            element: Element::Relationship {
                key: key("owner"),
                basis: aurora_personality::model::RelationshipBasis::Friend,
                description: "иначе".into(),
            },
        },
        Change::ElementRetired {
            kind: Kind::Trait,
            key: key("caution"),
        },
        Change::ElementAdded {
            element: Element::Trait {
                key: key("ambition"),
                name: "Честолюбие".into(),
                description: String::new(),
                strength: Level::new(50).unwrap(),
                stability: Stability::Medium,
            },
        },
    ];
    for change in forbidden {
        let result = apply(&mut profile, AURORA, change.clone(), 1);
        assert!(
            matches!(result, Err(RuleViolation::Forbidden { .. })),
            "{change:?}: {result:?}"
        );
        assert_eq!(profile, before, "отказ не меняет профиль");
    }
    // Владелец может всё это.
    apply(
        &mut profile,
        OWNER,
        Change::ElementAdded {
            element: value("new-value"),
        },
        1,
    )
    .unwrap();
    apply(
        &mut profile,
        OWNER,
        Change::ElementRetired {
            kind: Kind::Trait,
            key: key("caution"),
        },
        2,
    )
    .unwrap();
    assert!(profile.get(Kind::Trait, &key("caution")).is_none());
}

#[test]
fn aurora_changes_traits_gradually() {
    let mut profile = created();
    let curiosity = trait_of(&profile, "curiosity");
    assert!(matches!(
        curiosity,
        Element::Trait {
            stability: Stability::Medium,
            ..
        }
    ));

    // Только сила; шаг не больше 5 при средней устойчивости.
    let mut renamed = curiosity.clone();
    if let Element::Trait { name, .. } = &mut renamed {
        *name = "Пытливость".into();
    }
    assert!(matches!(
        apply(
            &mut profile,
            AURORA,
            Change::ElementUpdated { element: renamed },
            0
        ),
        Err(RuleViolation::TraitFieldsLocked { .. })
    ));
    assert!(matches!(
        apply(
            &mut profile,
            AURORA,
            Change::ElementUpdated {
                element: with_strength(&curiosity, 81)
            },
            0
        ),
        Err(RuleViolation::TraitStep {
            step: 6,
            max: 5,
            ..
        })
    ));
    apply(
        &mut profile,
        AURORA,
        Change::ElementUpdated {
            element: with_strength(&curiosity, 80),
        },
        0,
    )
    .unwrap();

    // Не чаще раза в сутки для одной черты; другая черта — независимо.
    let next = with_strength(&trait_of(&profile, "curiosity"), 82);
    assert!(matches!(
        apply(
            &mut profile,
            AURORA,
            Change::ElementUpdated {
                element: next.clone()
            },
            DAY - 1
        ),
        Err(RuleViolation::TraitTooSoon { .. })
    ));
    let humor = trait_of(&profile, "humor");
    apply(
        &mut profile,
        AURORA,
        Change::ElementUpdated {
            element: with_strength(&humor, 45),
        },
        DAY - 1,
    )
    .unwrap();
    apply(
        &mut profile,
        AURORA,
        Change::ElementUpdated { element: next },
        DAY,
    )
    .unwrap();

    // Владелец меняет устойчивость и силу без ограничений; при высокой устойчивости шаг Авроры — 2.
    let mut stable = with_strength(&trait_of(&profile, "caution"), 90);
    if let Element::Trait { stability, .. } = &mut stable {
        *stability = Stability::High;
    }
    apply(
        &mut profile,
        OWNER,
        Change::ElementUpdated {
            element: stable.clone(),
        },
        DAY,
    )
    .unwrap();
    assert!(matches!(
        apply(
            &mut profile,
            AURORA,
            Change::ElementUpdated {
                element: with_strength(&stable, 87)
            },
            DAY
        ),
        Err(RuleViolation::TraitStep { max: 2, .. })
    ));
    apply(
        &mut profile,
        AURORA,
        Change::ElementUpdated {
            element: with_strength(&stable, 88),
        },
        DAY,
    )
    .unwrap();
    assert_eq!(trait_of(&profile, "caution"), with_strength(&stable, 88));
}

#[test]
fn aurora_manages_interests_preferences_habits_and_beliefs() {
    let mut profile = created();
    apply(
        &mut profile,
        AURORA,
        Change::ElementAdded {
            element: interest("music", 40),
        },
        1,
    )
    .unwrap();
    // Интерес может резко вырасти: ограничение постепенности — только для черт характера.
    apply(
        &mut profile,
        AURORA,
        Change::ElementUpdated {
            element: interest("music", 90),
        },
        2,
    )
    .unwrap();
    apply(
        &mut profile,
        AURORA,
        Change::ElementRetired {
            kind: Kind::Interest,
            key: key("music"),
        },
        3,
    )
    .unwrap();
    // Выведенный ключ можно использовать снова.
    apply(
        &mut profile,
        AURORA,
        Change::ElementAdded {
            element: interest("music", 30),
        },
        4,
    )
    .unwrap();

    let preference = Element::Preference {
        key: key("noise"),
        subject: "Шумные интерфейсы".into(),
        polarity: Polarity::Dislike,
        strength: Level::new(60).unwrap(),
        context: None,
    };
    apply(
        &mut profile,
        AURORA,
        Change::ElementAdded {
            element: preference,
        },
        5,
    )
    .unwrap();

    // Аврора формирует убеждения только с основаниями; владелец может без них.
    for basis in [None, Some(" ")] {
        assert!(matches!(
            apply(
                &mut profile,
                AURORA,
                Change::ElementAdded {
                    element: belief(basis)
                },
                6
            ),
            Err(RuleViolation::BeliefBasisRequired { .. } | RuleViolation::InvalidElement { .. })
        ));
    }
    apply(
        &mut profile,
        AURORA,
        Change::ElementAdded {
            element: belief(Some("опыт проектов")),
        },
        6,
    )
    .unwrap();
    assert!(matches!(
        apply(
            &mut profile,
            AURORA,
            Change::ElementUpdated {
                element: belief(None)
            },
            7
        ),
        Err(RuleViolation::BeliefBasisRequired { .. })
    ));
    apply(
        &mut profile,
        OWNER,
        Change::ElementUpdated {
            element: belief(None),
        },
        7,
    )
    .unwrap();
}

#[test]
fn changes_must_refer_to_the_current_profile() {
    let mut profile = created();
    let before = profile.clone();
    let curiosity = trait_of(&profile, "curiosity");
    let cases = [
        (
            Change::ElementAdded {
                element: curiosity.clone(),
            },
            "already",
        ),
        (Change::ElementUpdated { element: curiosity }, "nochange"),
        (
            Change::ElementUpdated {
                element: interest("music", 10),
            },
            "missing",
        ),
        (
            Change::ElementRetired {
                kind: Kind::Habit,
                key: key("notes"),
            },
            "missing",
        ),
    ];
    for (change, expected) in cases {
        let result = apply(&mut profile, OWNER, change, 1);
        let ok = match expected {
            "already" => matches!(result, Err(RuleViolation::AlreadyActive { .. })),
            "nochange" => result == Err(RuleViolation::NoChange),
            _ => matches!(result, Err(RuleViolation::NotActive { .. })),
        };
        assert!(ok, "{expected}: {result:?}");
        assert_eq!(profile, before);
    }
}
