//! Dependency Manager: проверка зависимостей и порядок запуска (`CORE_ARCHITECTURE.md` §13).
//!
//! Зависимость означает: компонент запускается только после того, как запущены все
//! его зависимости, и останавливается раньше них. Отсутствующая зависимость или
//! цикл — ошибка состава системы, которая обнаруживается до запуска любого
//! компонента (§6.3: нельзя запускать компонент с отсутствующими зависимостями).
//!
//! Пока поддерживаются только обязательные зависимости между компонентами ядра.
//! Необязательные зависимости, частичная работоспособность (§6.4) и проверка
//! совместимости версий — TBD (решение не принято).

use crate::component::ComponentId;

/// Ошибка состава зависимостей.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DependencyError {
    /// Компонент зависит от незарегистрированного компонента.
    #[error("компонент `{component}` зависит от отсутствующего компонента `{dependency}`")]
    Missing {
        component: ComponentId,
        dependency: ComponentId,
    },

    /// Циклическая зависимость. Путь замкнут: первый элемент повторён в конце.
    #[error("циклическая зависимость: {}", format_cycle(.0))]
    Cycle(Vec<ComponentId>),
}

/// Узел графа: компонент и его прямые зависимости.
pub type Node<'a> = (&'a ComponentId, &'a [ComponentId]);

/// Вычисляет порядок запуска: индексы узлов так, что каждый узел идёт после всех
/// своих зависимостей.
///
/// Порядок детерминирован: из готовых к запуску узлов выбирается тот, что раньше
/// зарегистрирован. Без зависимостей порядок совпадает с порядком регистрации.
/// Идентификаторы узлов должны быть уникальны (это гарантирует реестр).
pub fn start_order(nodes: &[Node<'_>]) -> Result<Vec<usize>, DependencyError> {
    let index_of = |id: &ComponentId| nodes.iter().position(|(node_id, _)| *node_id == id);

    // Индексы зависимостей каждого узла; заодно проверка отсутствующих.
    let mut edges: Vec<Vec<usize>> = Vec::with_capacity(nodes.len());
    for (id, deps) in nodes {
        let mut resolved = Vec::with_capacity(deps.len());
        for dep in *deps {
            let index = index_of(dep).ok_or_else(|| DependencyError::Missing {
                component: (*id).clone(),
                dependency: dep.clone(),
            })?;
            resolved.push(index);
        }
        edges.push(resolved);
    }

    // Число компонентов невелико (десятки), поэтому квадратичный алгоритм
    // предпочтён ради простоты и детерминированности.
    let mut placed = vec![false; nodes.len()];
    let mut order = Vec::with_capacity(nodes.len());
    while order.len() < nodes.len() {
        let next =
            (0..nodes.len()).find(|&i| !placed[i] && edges[i].iter().all(|&dep| placed[dep]));
        match next {
            Some(i) => {
                placed[i] = true;
                order.push(i);
            }
            None => return Err(DependencyError::Cycle(find_cycle(nodes, &edges, &placed))),
        }
    }
    Ok(order)
}

/// Находит один цикл среди неразмещённых узлов.
///
/// У каждого неразмещённого узла есть неразмещённая зависимость (иначе он был бы
/// размещён), поэтому проход по таким зависимостям обязательно замыкается.
fn find_cycle(nodes: &[Node<'_>], edges: &[Vec<usize>], placed: &[bool]) -> Vec<ComponentId> {
    let Some(start) = placed.iter().position(|p| !p) else {
        return Vec::new();
    };
    let mut path = vec![start];
    let mut current = start;
    // Выход из цикла по отсутствию зависимости недостижим при корректном вызове;
    // тогда возвращается пройденный путь.
    while let Some(&next) = edges[current].iter().find(|&&dep| !placed[dep]) {
        if let Some(pos) = path.iter().position(|&i| i == next) {
            let mut cycle: Vec<ComponentId> =
                path[pos..].iter().map(|&i| nodes[i].0.clone()).collect();
            cycle.push(nodes[next].0.clone());
            return cycle;
        }
        path.push(next);
        current = next;
    }
    path.iter().map(|&i| nodes[i].0.clone()).collect()
}

fn format_cycle(cycle: &[ComponentId]) -> String {
    cycle
        .iter()
        .map(ComponentId::as_str)
        .collect::<Vec<_>>()
        .join(" -> ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(s: &str) -> ComponentId {
        ComponentId::new(s).unwrap()
    }

    /// Строит граф из описания `[(id, [deps])]` и возвращает порядок в виде имён.
    fn order(spec: &[(&str, &[&str])]) -> Result<Vec<String>, DependencyError> {
        let ids: Vec<ComponentId> = spec.iter().map(|(n, _)| id(n)).collect();
        let deps: Vec<Vec<ComponentId>> = spec
            .iter()
            .map(|(_, d)| d.iter().map(|s| id(s)).collect())
            .collect();
        let nodes: Vec<Node<'_>> = ids
            .iter()
            .zip(&deps)
            .map(|(i, d)| (i, d.as_slice()))
            .collect();
        start_order(&nodes).map(|o| o.into_iter().map(|i| ids[i].to_string()).collect())
    }

    #[test]
    fn without_dependencies_keeps_registration_order() {
        assert_eq!(
            order(&[("a", &[]), ("b", &[]), ("c", &[])]).unwrap(),
            ["a", "b", "c"]
        );
    }

    #[test]
    fn dependencies_start_first() {
        let result = order(&[
            ("api", &["memory", "events"]),
            ("memory", &["events"]),
            ("events", &[]),
        ]);
        assert_eq!(result.unwrap(), ["events", "memory", "api"]);
    }

    #[test]
    fn diamond_is_resolved_deterministically() {
        let result = order(&[
            ("top", &["left", "right"]),
            ("left", &["base"]),
            ("right", &["base"]),
            ("base", &[]),
        ]);
        assert_eq!(result.unwrap(), ["base", "left", "right", "top"]);
    }

    #[test]
    fn duplicate_dependency_is_harmless() {
        assert_eq!(
            order(&[("a", &["b", "b"]), ("b", &[])]).unwrap(),
            ["b", "a"]
        );
    }

    #[test]
    fn missing_dependency_is_reported() {
        let err = order(&[("memory", &["storage"])]).unwrap_err();
        assert_eq!(
            err,
            DependencyError::Missing {
                component: id("memory"),
                dependency: id("storage"),
            }
        );
    }

    #[test]
    fn self_dependency_is_a_cycle() {
        let err = order(&[("a", &["a"])]).unwrap_err();
        assert_eq!(err, DependencyError::Cycle(vec![id("a"), id("a")]));
    }

    #[test]
    fn cycle_is_reported_with_path() {
        let err = order(&[("ok", &[]), ("a", &["b"]), ("b", &["c"]), ("c", &["a"])]).unwrap_err();
        assert_eq!(
            err,
            DependencyError::Cycle(vec![id("a"), id("b"), id("c"), id("a")])
        );
        assert_eq!(err.to_string(), "циклическая зависимость: a -> b -> c -> a");
    }

    #[test]
    fn cycle_behind_a_dependent_is_found() {
        // `x` сам не в цикле, но зависит от цикла `a <-> b`.
        let err = order(&[("x", &["a"]), ("a", &["b"]), ("b", &["a"])]).unwrap_err();
        assert_eq!(err, DependencyError::Cycle(vec![id("a"), id("b"), id("a")]));
    }

    #[test]
    fn empty_graph() {
        assert_eq!(order(&[]).unwrap(), Vec::<String>::new());
    }
}
