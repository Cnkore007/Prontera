//! Spatial visibility rules mirrored from upstream `Maps/World.cs`.
//!
//! The selector is deliberately pure: the world supplies candidate positions and the previous
//! visible set, while this module owns the 60 m view radius, 68 m leave radius and the player cap.

use std::collections::HashSet;

pub const VIEW_RADIUS: f32 = 60.0;
pub const LEAVE_RADIUS: f32 = 68.0;
pub const MAX_VIEW: usize = 149;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Entity {
    Role(i64),
    Monster(i64),
    Npc(i64),
}

#[derive(Debug, Clone, Copy)]
pub struct Candidate {
    pub entity: Entity,
    pub pos: [f32; 3],
}

#[derive(Debug, Default)]
pub struct Selection {
    pub visible: HashSet<Entity>,
    pub entered: Vec<Entity>,
    pub left: Vec<Entity>,
}

pub fn distance2_xz(a: [f32; 3], b: [f32; 3]) -> f32 {
    let dx = a[0] - b[0];
    let dz = a[2] - b[2];
    dx * dx + dz * dz
}

pub fn within_view(a: [f32; 3], b: [f32; 3]) -> bool {
    distance2_xz(a, b) <= VIEW_RADIUS * VIEW_RADIUS
}

pub fn within_leave(a: [f32; 3], b: [f32; 3]) -> bool {
    distance2_xz(a, b) <= LEAVE_RADIUS * LEAVE_RADIUS
}

pub fn select_from(
    previous: &HashSet<Entity>,
    candidates: &[Candidate],
    viewer: [f32; 3],
    reset: bool,
) -> Selection {
    select_from_with_limit(previous, candidates, viewer, reset, MAX_VIEW)
}

/// [`Self::select_from`] with the viewer's player cap. Monsters, NPCs and other units never
/// consume that cap (`World.RefreshUnitsAsync` vs `World.SetViewLimitAsync`).
pub fn select_from_with_limit(
    previous: &HashSet<Entity>,
    candidates: &[Candidate],
    viewer: [f32; 3],
    reset: bool,
    player_limit: usize,
) -> Selection {
    select_from_with_limit_and_forced(
        previous,
        candidates,
        viewer,
        reset,
        player_limit,
        &HashSet::new(),
    )
}

pub fn select_from_with_limit_and_forced(
    previous: &HashSet<Entity>,
    candidates: &[Candidate],
    viewer: [f32; 3],
    reset: bool,
    player_limit: usize,
    forced: &HashSet<Entity>,
) -> Selection {
    let previous = if reset { &HashSet::new() } else { previous };
    let mut keep: Vec<(f32, Entity)> = candidates
        .iter()
        .map(|candidate| (distance2_xz(viewer, candidate.pos), candidate.entity))
        .filter(|(_, entity)| previous.contains(entity))
        .filter(|(distance, entity)| {
            forced.contains(entity) || *distance <= LEAVE_RADIUS * LEAVE_RADIUS
        })
        .collect();
    keep.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    let mut visible = HashSet::new();
    let mut players = 0usize;
    for (_, entity) in keep {
        if matches!(entity, Entity::Role(_)) {
            if players >= player_limit {
                continue;
            }
            players += 1;
        }
        visible.insert(entity);
    }

    let mut enter: Vec<(f32, Entity)> = candidates
        .iter()
        .map(|candidate| (distance2_xz(viewer, candidate.pos), candidate.entity))
        .filter(|(_, entity)| !previous.contains(entity))
        .filter(|(distance, entity)| {
            forced.contains(entity) || *distance <= VIEW_RADIUS * VIEW_RADIUS
        })
        .collect();
    enter.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    for (distance, entity) in enter {
        if matches!(entity, Entity::Role(_)) {
            if players >= player_limit {
                // Upstream RebalanceLocked: a nearer newcomer replaces the farthest
                // visible player only when it wins by more than five metres.
                let farthest = visible
                    .iter()
                    .filter(|entity| matches!(entity, Entity::Role(_)))
                    .filter_map(|entity| {
                        candidates
                            .iter()
                            .find(|candidate| candidate.entity == *entity)
                            .map(|candidate| (distance2_xz(viewer, candidate.pos), *entity))
                    })
                    .max_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
                if let Some((old_distance, old)) = farthest {
                    if distance + 25.0 < old_distance {
                        visible.remove(&old);
                        players = players.saturating_sub(1);
                    } else {
                        continue;
                    }
                } else {
                    continue;
                }
            }
            players += 1;
        }
        visible.insert(entity);
    }

    let entered = if reset {
        let mut values: Vec<Entity> = visible.iter().copied().collect();
        values.sort();
        values
    } else {
        let mut values: Vec<Entity> = visible.difference(previous).copied().collect();
        values.sort();
        values
    };
    let left = if reset {
        Vec::new()
    } else {
        let mut values: Vec<Entity> = previous.difference(&visible).copied().collect();
        values.sort();
        values
    };
    Selection {
        visible,
        entered,
        left,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(entity: Entity, x: f32) -> Candidate {
        Candidate {
            entity,
            pos: [x, 0.0, 0.0],
        }
    }

    #[test]
    fn view_and_leave_radii_are_distinct() {
        assert!(within_view([0.0, 0.0, 0.0], [60.0, 0.0, 0.0]));
        assert!(!within_view([0.0, 0.0, 0.0], [60.1, 0.0, 0.0]));
        assert!(within_leave([0.0, 0.0, 0.0], [68.0, 0.0, 0.0]));
        assert!(!within_leave([0.0, 0.0, 0.0], [68.1, 0.0, 0.0]));
    }

    #[test]
    fn previous_visibility_survives_until_leave_radius() {
        let monster = Entity::Monster(1);
        let previous = HashSet::from([monster]);
        let selection = select_from(
            &previous,
            &[candidate(monster, 64.0)],
            [0.0, 0.0, 0.0],
            false,
        );
        assert!(selection.visible.contains(&monster));
        assert!(selection.entered.is_empty());
        assert!(selection.left.is_empty());

        let selection = select_from(
            &previous,
            &[candidate(monster, 69.0)],
            [0.0, 0.0, 0.0],
            false,
        );
        assert!(!selection.visible.contains(&monster));
        assert_eq!(selection.left, vec![monster]);
    }

    #[test]
    fn a_nearer_player_replaces_the_farthest_locked_player() {
        let far = Entity::Role(1);
        let near = Entity::Role(2);
        let selection = select_from_with_limit(
            &HashSet::from([far]),
            &[candidate(far, 55.0), candidate(near, 10.0)],
            [0.0, 0.0, 0.0],
            false,
            1,
        );
        assert_eq!(selection.visible, HashSet::from([near]));
        assert_eq!(selection.entered, vec![near]);
        assert_eq!(selection.left, vec![far]);
    }

    #[test]
    fn only_players_consume_the_view_cap() {
        let mut candidates: Vec<Candidate> = (0..200)
            .map(|id| candidate(Entity::Role(id as i64), id as f32 * 0.1 + 1.0))
            .collect();
        candidates.push(candidate(Entity::Monster(999), 0.5));
        candidates.push(candidate(Entity::Npc(1000), 0.6));
        let selection = select_from(&HashSet::new(), &candidates, [0.0, 0.0, 0.0], false);
        assert_eq!(
            selection
                .visible
                .iter()
                .filter(|entity| matches!(entity, Entity::Role(_)))
                .count(),
            MAX_VIEW
        );
        assert!(selection.visible.contains(&Entity::Monster(999)));
        assert!(selection.visible.contains(&Entity::Npc(1000)));
        assert!(selection.visible.contains(&Entity::Role(0)));
        assert!(!selection.visible.contains(&Entity::Role(199)));
    }

    #[test]
    fn lowering_the_player_cap_drops_the_farthest_player_but_keeps_units() {
        let players: Vec<Candidate> = (0..4)
            .map(|id| candidate(Entity::Role(id), id as f32 + 1.0))
            .collect();
        let monster = candidate(Entity::Monster(99), 30.0);
        let mut candidates = players.clone();
        candidates.push(monster);
        let previous = select_from(&HashSet::new(), &candidates, [0.0; 3], false).visible;
        assert_eq!(previous.len(), 5);
        let selection = select_from_with_limit(&previous, &candidates, [0.0; 3], false, 2);
        assert!(selection.visible.contains(&Entity::Role(0)));
        assert!(selection.visible.contains(&Entity::Role(1)));
        assert!(!selection.visible.contains(&Entity::Role(3)));
        assert!(selection.visible.contains(&Entity::Monster(99)));
        assert_eq!(selection.left, vec![Entity::Role(2), Entity::Role(3)]);
    }

    #[test]
    fn reset_reports_the_full_visible_baseline() {
        let role = Entity::Role(7);
        let previous = HashSet::from([Entity::Monster(99)]);
        let selection = select_from(&previous, &[candidate(role, 10.0)], [0.0, 0.0, 0.0], true);
        assert_eq!(selection.visible, HashSet::from([role]));
        assert_eq!(selection.entered, vec![role]);
        assert!(selection.left.is_empty());
    }

    #[test]
    fn forced_units_ignore_distance_but_still_require_a_candidate() {
        let monster = Entity::Monster(99);
        let forced = HashSet::from([monster]);
        let selection = select_from_with_limit_and_forced(
            &HashSet::new(),
            &[candidate(monster, 500.0)],
            [0.0; 3],
            false,
            MAX_VIEW,
            &forced,
        );
        assert_eq!(selection.visible, HashSet::from([monster]));
        assert_eq!(selection.entered, vec![monster]);

        let selection = select_from_with_limit_and_forced(
            &HashSet::from([monster]),
            &[],
            [0.0; 3],
            false,
            MAX_VIEW,
            &forced,
        );
        assert!(selection.visible.is_empty());
        assert_eq!(selection.left, vec![monster]);
    }
}
