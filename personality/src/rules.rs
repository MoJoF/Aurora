//! Правила изменения личности (`PERSONALITY_V1.md` §6).
//!
//! Применяются при записи каждого изменения и повторно при каждой проверке истории: изменение, которое
//! нарушает правило, не записывается, а история с таким изменением не проходит проверку.

use aurora_identity::Reason;

use crate::event::{Change, Initiator};
use crate::model::{Element, ElementKey, Kind, MAX_ELEMENTS_PER_KIND, Profile, Stability};

/// Наименьший промежуток между изменениями силы одной черты по решению Авроры, мс (сутки).
pub const TRAIT_CHANGE_INTERVAL_MS: i64 = 24 * 60 * 60 * 1000;

/// Наибольший шаг силы черты за одно изменение по решению Авроры.
#[must_use]
pub fn max_trait_step(stability: Stability) -> u8 {
    match stability {
        Stability::High => 2,
        Stability::Medium => 5,
        Stability::Low => 10,
    }
}

/// Нарушение правила изменения.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RuleViolation {
    #[error("история должна начинаться с создания профиля")]
    NotCreated,
    #[error("профиль уже создан: повторное создание запрещено")]
    AlreadyCreated,
    #[error("начальный профиль создаёт только владелец")]
    CreationByAurora,
    #[error("основание изменения обязательно")]
    ReasonRequired,
    #[error("элемент {kind}/{key}: {reason}")]
    InvalidElement {
        kind: Kind,
        key: ElementKey,
        reason: String,
    },
    #[error("элемент {kind}/{key} уже действует")]
    AlreadyActive { kind: Kind, key: ElementKey },
    #[error("элемент {kind}/{key} не найден среди действующих")]
    NotActive { kind: Kind, key: ElementKey },
    #[error("вид {kind}: не больше {MAX_ELEMENTS_PER_KIND} действующих элементов")]
    TooMany { kind: Kind },
    #[error("Аврора не может {action} элементы вида {kind}: это решение владельца")]
    Forbidden { kind: Kind, action: &'static str },
    #[error("черта {key}: Аврора может менять только силу черты")]
    TraitFieldsLocked { key: ElementKey },
    #[error("черта {key}: шаг {step} больше допустимого {max} за одно изменение")]
    TraitStep { key: ElementKey, step: u8, max: u8 },
    #[error("черта {key}: Аврора меняет одну черту не чаще раза в сутки")]
    TraitTooSoon { key: ElementKey },
    #[error("убеждение {key}: Аврора указывает основания")]
    BeliefBasisRequired { key: ElementKey },
    #[error("изменение ничего не меняет")]
    NoChange,
}

fn validate(element: &Element) -> Result<(), RuleViolation> {
    element
        .validate()
        .map_err(|reason| RuleViolation::InvalidElement {
            kind: element.kind(),
            key: element.key().clone(),
            reason,
        })
}

/// Виды, которые Аврора не может добавлять и выводить сама.
fn aurora_cannot_add_or_retire(kind: Kind) -> bool {
    matches!(kind, Kind::Trait | Kind::Value | Kind::Relationship)
}

fn check_belief_basis(element: &Element, initiator: Initiator) -> Result<(), RuleViolation> {
    if let (Element::Belief { key, basis, .. }, Initiator::Aurora) = (element, initiator)
        && basis.as_deref().is_none_or(|b| b.trim().is_empty())
    {
        return Err(RuleViolation::BeliefBasisRequired { key: key.clone() });
    }
    Ok(())
}

/// Проверяет изменение силы черты по решению Авроры: остальные поля прежние, шаг ограничен устойчивостью,
/// не чаще раза в сутки.
fn check_aurora_trait_update(
    profile: &Profile,
    current: &Element,
    new: &Element,
    recorded_at_ms: i64,
) -> Result<(), RuleViolation> {
    let (
        Element::Trait {
            key,
            name,
            description,
            strength,
            stability,
        },
        Element::Trait {
            name: new_name,
            description: new_description,
            strength: new_strength,
            stability: new_stability,
            ..
        },
    ) = (current, new)
    else {
        return Ok(());
    };
    if name != new_name || description != new_description || stability != new_stability {
        return Err(RuleViolation::TraitFieldsLocked { key: key.clone() });
    }
    let step = strength.get().abs_diff(new_strength.get());
    let max = max_trait_step(*stability);
    if step > max {
        return Err(RuleViolation::TraitStep {
            key: key.clone(),
            step,
            max,
        });
    }
    if profile
        .last_aurora_trait_change(key)
        .is_some_and(|last| recorded_at_ms - last < TRAIT_CHANGE_INTERVAL_MS)
    {
        return Err(RuleViolation::TraitTooSoon { key: key.clone() });
    }
    Ok(())
}

/// Применяет изменение к профилю, если оно допустимо. При нарушении профиль не меняется.
/// `first` — изменение первое в истории.
///
/// # Errors
/// [`RuleViolation`] — первое нарушенное правило.
pub fn apply(
    profile: &mut Profile,
    first: bool,
    initiator: Initiator,
    reason: Option<&Reason>,
    change: &Change,
    recorded_at_ms: i64,
) -> Result<(), RuleViolation> {
    match (change, first) {
        (Change::ProfileCreated { elements }, true) => {
            if initiator != Initiator::OwnerConsole {
                return Err(RuleViolation::CreationByAurora);
            }
            let mut created = Profile::default();
            for element in elements {
                validate(element)?;
                let (kind, key) = (element.kind(), element.key());
                if created.get(kind, key).is_some() {
                    return Err(RuleViolation::AlreadyActive {
                        kind,
                        key: key.clone(),
                    });
                }
                if created.count(kind) >= MAX_ELEMENTS_PER_KIND {
                    return Err(RuleViolation::TooMany { kind });
                }
                created.insert(element.clone());
            }
            *profile = created;
            Ok(())
        }
        (Change::ProfileCreated { .. }, false) => Err(RuleViolation::AlreadyCreated),
        (_, true) => Err(RuleViolation::NotCreated),
        (change, false) => {
            if reason.is_none() {
                return Err(RuleViolation::ReasonRequired);
            }
            apply_element_change(profile, initiator, change, recorded_at_ms)
        }
    }
}

fn apply_element_change(
    profile: &mut Profile,
    initiator: Initiator,
    change: &Change,
    recorded_at_ms: i64,
) -> Result<(), RuleViolation> {
    let by_aurora = initiator == Initiator::Aurora;
    match change {
        Change::ProfileCreated { .. } => Err(RuleViolation::AlreadyCreated),
        Change::ElementAdded { element } => {
            validate(element)?;
            let (kind, key) = (element.kind(), element.key());
            if by_aurora && aurora_cannot_add_or_retire(kind) {
                return Err(RuleViolation::Forbidden {
                    kind,
                    action: "добавлять",
                });
            }
            check_belief_basis(element, initiator)?;
            if profile.get(kind, key).is_some() {
                return Err(RuleViolation::AlreadyActive {
                    kind,
                    key: key.clone(),
                });
            }
            if profile.count(kind) >= MAX_ELEMENTS_PER_KIND {
                return Err(RuleViolation::TooMany { kind });
            }
            profile.insert(element.clone());
            Ok(())
        }
        Change::ElementUpdated { element } => {
            validate(element)?;
            let (kind, key) = (element.kind(), element.key().clone());
            if by_aurora && matches!(kind, Kind::Value | Kind::Relationship) {
                return Err(RuleViolation::Forbidden {
                    kind,
                    action: "изменять",
                });
            }
            check_belief_basis(element, initiator)?;
            let current = profile
                .get(kind, &key)
                .ok_or_else(|| RuleViolation::NotActive {
                    kind,
                    key: key.clone(),
                })?;
            if current == element {
                return Err(RuleViolation::NoChange);
            }
            if by_aurora {
                check_aurora_trait_update(profile, current, element, recorded_at_ms)?;
                if kind == Kind::Trait {
                    profile.note_aurora_trait_change(&key, recorded_at_ms);
                }
            }
            profile.insert(element.clone());
            Ok(())
        }
        Change::ElementRetired { kind, key } => {
            if by_aurora && aurora_cannot_add_or_retire(*kind) {
                return Err(RuleViolation::Forbidden {
                    kind: *kind,
                    action: "выводить",
                });
            }
            if profile.get(*kind, key).is_none() {
                return Err(RuleViolation::NotActive {
                    kind: *kind,
                    key: key.clone(),
                });
            }
            profile.remove(*kind, key);
            Ok(())
        }
    }
}
