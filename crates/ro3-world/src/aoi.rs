//! Spatial visibility rules mirrored from upstream `Maps/World.cs`.
//!
//! The selector is deliberately pure: the world supplies candidate positions and the previous
//! visible set, while this module owns the 60 m view radius, 68 m leave radius and the player cap.

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap, HashSet};

pub const VIEW_RADIUS: f32 = 60.0;
pub const LEAVE_RADIUS: f32 = 68.0;
pub const MAX_VIEW: usize = 149;
pub const GRID_CELL_SIZE: f32 = LEAVE_RADIUS;

const MIN_CELL_COORD: i32 = -1_000_000_000;
const MAX_CELL_COORD: i32 = 1_000_000_000;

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

#[derive(Debug, Clone, Copy)]
struct VisiblePlayer {
    distance2: f32,
    entity: Entity,
}

impl PartialEq for VisiblePlayer {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}

impl Eq for VisiblePlayer {}

impl Ord for VisiblePlayer {
    fn cmp(&self, other: &Self) -> Ordering {
        self.distance2
            .total_cmp(&other.distance2)
            .then_with(|| self.entity.cmp(&other.entity))
    }
}

impl PartialOrd for VisiblePlayer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn cell_axis(coord: f32, cell_size: f32) -> Option<i32> {
    if !coord.is_finite() {
        return None;
    }
    let raw = (coord / cell_size).floor();
    if !raw.is_finite() {
        return None;
    }
    let clamped = raw.clamp(MIN_CELL_COORD as f32, MAX_CELL_COORD as f32);
    Some(clamped as i32)
}

#[derive(Debug, Clone)]
pub struct SpatialGrid {
    cell_size: f32,
    cells: HashMap<(i32, i32), Vec<Candidate>>,
    positions: HashMap<Entity, [f32; 3]>,
}

impl SpatialGrid {
    pub fn new(cell_size: f32) -> Self {
        let cell_size = if cell_size.is_finite() && cell_size > 0.0 {
            cell_size
        } else {
            GRID_CELL_SIZE
        };
        Self {
            cell_size,
            cells: HashMap::new(),
            positions: HashMap::new(),
        }
    }

    pub fn for_leave_radius() -> Self {
        Self::new(GRID_CELL_SIZE)
    }

    pub fn clear(&mut self) {
        self.cells.clear();
        self.positions.clear();
    }

    pub fn len(&self) -> usize {
        self.positions.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn position(&self, entity: Entity) -> Option<[f32; 3]> {
        self.positions.get(&entity).copied()
    }

    fn cell_of(&self, pos: [f32; 3]) -> Option<(i32, i32)> {
        if !pos[1].is_finite() {
            return None;
        }
        let cx = cell_axis(pos[0], self.cell_size)?;
        let cz = cell_axis(pos[2], self.cell_size)?;
        Some((cx, cz))
    }

    pub fn insert(&mut self, candidate: Candidate) {
        let Some(cell) = self.cell_of(candidate.pos) else {
            return;
        };
        if let Some(previous_cell) = self
            .positions
            .insert(candidate.entity, candidate.pos)
            .and_then(|previous_pos| self.cell_of(previous_pos))
        {
            if let Some(bucket) = self.cells.get_mut(&previous_cell) {
                if let Some(index) = bucket
                    .iter()
                    .position(|existing| existing.entity == candidate.entity)
                {
                    bucket.swap_remove(index);
                }
                if bucket.is_empty() {
                    self.cells.remove(&previous_cell);
                }
            }
        }
        self.cells.entry(cell).or_default().push(candidate);
    }

    pub fn extend<I: IntoIterator<Item = Candidate>>(&mut self, candidates: I) {
        for candidate in candidates {
            self.insert(candidate);
        }
    }

    fn query_bounds(&self, center: [f32; 3], radius: f32) -> Option<(i32, i32, i32, i32)> {
        let eps_x = f32::EPSILON * center[0].abs().max(radius).max(1.0) * 2.0;
        let eps_z = f32::EPSILON * center[2].abs().max(radius).max(1.0) * 2.0;
        let min_x = cell_axis(center[0] - radius - eps_x, self.cell_size)?;
        let max_x = cell_axis(center[0] + radius + eps_x, self.cell_size)?;
        let min_z = cell_axis(center[2] - radius - eps_z, self.cell_size)?;
        let max_z = cell_axis(center[2] + radius + eps_z, self.cell_size)?;
        if min_x > max_x || min_z > max_z {
            return None;
        }
        let span_x = (i64::from(max_x) - i64::from(min_x) + 1) as u64;
        let span_z = (i64::from(max_z) - i64::from(min_z) + 1) as u64;
        let cell_count = span_x.saturating_mul(span_z);
        (cell_count <= self.cells.len() as u64).then_some((min_x, max_x, min_z, max_z))
    }

    pub fn query_radius(&self, center: [f32; 3], radius: f32, out: &mut Vec<Candidate>) {
        out.clear();
        if self.is_empty()
            || !center.iter().all(|value| value.is_finite())
            || !radius.is_finite()
            || radius < 0.0
        {
            return;
        }
        let radius2 = radius * radius;
        if let Some((min_x, max_x, min_z, max_z)) = self.query_bounds(center, radius) {
            for cx in min_x..=max_x {
                for cz in min_z..=max_z {
                    if let Some(bucket) = self.cells.get(&(cx, cz)) {
                        for candidate in bucket {
                            if distance2_xz(center, candidate.pos) <= radius2 {
                                out.push(*candidate);
                            }
                        }
                    }
                }
            }
        } else {
            for bucket in self.cells.values() {
                for candidate in bucket {
                    if distance2_xz(center, candidate.pos) <= radius2 {
                        out.push(*candidate);
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn select_for_viewer(
        &self,
        previous: &HashSet<Entity>,
        viewer: [f32; 3],
        reset: bool,
        player_limit: usize,
        forced: &HashSet<Entity>,
        extra: &[Candidate],
        exclude_role: Option<i64>,
    ) -> Selection {
        let excluded = exclude_role.map(Entity::Role);
        let mut candidates = Vec::new();
        self.query_radius(viewer, LEAVE_RADIUS, &mut candidates);
        if let Some(excluded_entity) = excluded {
            candidates.retain(|candidate| candidate.entity != excluded_entity);
        }

        if !forced.is_empty() || !extra.is_empty() {
            let mut seen: HashSet<Entity> = candidates.iter().map(|c| c.entity).collect();
            for &entity in forced {
                if Some(entity) == excluded || seen.contains(&entity) {
                    continue;
                }
                if let Some(pos) = self.position(entity) {
                    seen.insert(entity);
                    candidates.push(Candidate { entity, pos });
                }
            }
            for &candidate in extra {
                if Some(candidate.entity) == excluded || !seen.insert(candidate.entity) {
                    continue;
                }
                candidates.push(candidate);
            }
        }

        select_from_with_limit_and_forced(
            previous,
            &candidates,
            viewer,
            reset,
            player_limit,
            forced,
        )
    }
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
    let empty = HashSet::new();
    let previous = if reset { &empty } else { previous };
    let leave_radius2 = LEAVE_RADIUS * LEAVE_RADIUS;
    let view_radius2 = VIEW_RADIUS * VIEW_RADIUS;

    let mut keep: Vec<(f32, Entity)> = Vec::new();
    let mut enter: Vec<(f32, Entity)> = Vec::new();
    for candidate in candidates {
        let distance = distance2_xz(viewer, candidate.pos);
        let is_forced = forced.contains(&candidate.entity);
        if previous.contains(&candidate.entity) {
            if is_forced || distance <= leave_radius2 {
                keep.push((distance, candidate.entity));
            }
        } else if is_forced || distance <= view_radius2 {
            enter.push((distance, candidate.entity));
        }
    }
    keep.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    let role_cap = player_limit.min(keep.len() + enter.len());
    let mut visible = HashSet::with_capacity(keep.len() + role_cap);
    let mut visible_players = BinaryHeap::with_capacity(role_cap);
    for (distance, entity) in keep {
        if matches!(entity, Entity::Role(_)) {
            if visible_players.len() >= player_limit {
                continue;
            }
            if visible.insert(entity) {
                visible_players.push(VisiblePlayer {
                    distance2: distance,
                    entity,
                });
            }
        } else {
            visible.insert(entity);
        }
    }

    enter.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    for (distance, entity) in enter {
        if matches!(entity, Entity::Role(_)) {
            if visible.contains(&entity) {
                continue;
            }
            if visible_players.len() >= player_limit {
                // Upstream RebalanceLocked: a nearer newcomer replaces the farthest
                // visible player only when it wins by more than five metres.
                let Some(&farthest) = visible_players.peek() else {
                    continue;
                };
                if distance + 25.0 < farthest.distance2 {
                    visible_players.pop();
                    visible.remove(&farthest.entity);
                } else {
                    continue;
                }
            }
            if visible.insert(entity) {
                visible_players.push(VisiblePlayer {
                    distance2: distance,
                    entity,
                });
            }
        } else {
            visible.insert(entity);
        }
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

    fn candidate_xz(entity: Entity, x: f32, z: f32) -> Candidate {
        Candidate {
            entity,
            pos: [x, 0.0, z],
        }
    }

    fn reference_bruteforce_select(
        previous: &HashSet<Entity>,
        candidates: &[Candidate],
        viewer: [f32; 3],
        reset: bool,
        player_limit: usize,
        forced: &HashSet<Entity>,
    ) -> Selection {
        let empty = HashSet::new();
        let previous = if reset { &empty } else { previous };
        let mut keep: Vec<(f32, Entity)> = candidates
            .iter()
            .map(|c| (distance2_xz(viewer, c.pos), c.entity))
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
            .map(|c| (distance2_xz(viewer, c.pos), c.entity))
            .filter(|(_, entity)| !previous.contains(entity))
            .filter(|(distance, entity)| {
                forced.contains(entity) || *distance <= VIEW_RADIUS * VIEW_RADIUS
            })
            .collect();
        enter.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        for (distance, entity) in enter {
            if matches!(entity, Entity::Role(_)) {
                if players >= player_limit {
                    let farthest = visible
                        .iter()
                        .filter(|entity| matches!(entity, Entity::Role(_)))
                        .filter_map(|entity| {
                            candidates
                                .iter()
                                .find(|c| c.entity == *entity)
                                .map(|c| (distance2_xz(viewer, c.pos), *entity))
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

    #[test]
    fn spatial_grid_matches_bruteforce_across_boundaries_and_caps() {
        let viewer_role = 999_i64;
        let mut shared = Vec::new();
        for i in 1_i64..=200 {
            let angle = (i as f32) * 0.37;
            let dist = if i <= 20 {
                59.0 + (i as f32) * 0.1
            } else if i <= 40 {
                63.5 + ((i - 20) as f32) * 0.25
            } else if i <= 140 {
                ((i - 40) as f32) * 0.55
            } else {
                70.0 + ((i - 140) as f32) * 4.5
            };
            let x = dist * angle.cos();
            let z = dist * angle.sin();
            shared.push(candidate_xz(Entity::Role(i), x, z));
        }
        shared.push(candidate_xz(Entity::Role(viewer_role), 0.0, 0.0));
        for i in 1_i64..=30 {
            let x = (i as f32) * 6.0 - 75.0;
            let z = ((i % 7) as f32) * 11.0 - 30.0;
            shared.push(candidate_xz(Entity::Monster(i), x, z));
            shared.push(candidate_xz(Entity::Npc(i), -x, z + 5.0));
        }
        let far_forced = Entity::Monster(9001);
        let near_forced = Entity::Monster(9002);
        let missing_forced = Entity::Monster(9003);
        shared.push(candidate_xz(far_forced, 520.0, -410.0));
        shared.push(candidate_xz(near_forced, 15.0, -12.0));
        let boundary_monster = Entity::Monster(9004);
        shared.push(candidate_xz(boundary_monster, -1e-6, 0.0));

        let extra_near = candidate_xz(Entity::Npc(8001), 18.0, 4.0);
        let extra_far = candidate_xz(Entity::Npc(8002), 240.0, 0.0);
        let extra_self = candidate_xz(Entity::Role(viewer_role), 0.0, 0.0);
        let extra = vec![extra_near, extra_far, extra_self];

        let forced = HashSet::from([far_forced, near_forced, missing_forced]);
        let mut grid = SpatialGrid::for_leave_radius();
        grid.extend(shared.iter().copied());
        assert_eq!(grid.len(), shared.len());
        assert_eq!(grid.position(far_forced), Some([520.0, 0.0, -410.0]));

        let mut all_for_bruteforce: Vec<Candidate> = shared
            .iter()
            .copied()
            .filter(|c| c.entity != Entity::Role(viewer_role))
            .collect();
        all_for_bruteforce.push(extra_near);
        all_for_bruteforce.push(extra_far);

        let steps = [
            ([0.0, 0.0, 0.0], false, 50usize),
            ([12.0, 0.0, -8.0], false, 50usize),
            ([25.0, 0.0, 14.0], false, 30usize),
            ([68.0, 0.0, 0.0], false, 50usize),
            ([68.0, 0.0, 0.0], true, 50usize),
            ([0.0, 0.0, 0.0], false, 0usize),
        ];

        let mut previous = HashSet::from([boundary_monster]);
        for &(viewer, reset, limit) in &steps {
            let expected = reference_bruteforce_select(
                &previous,
                &all_for_bruteforce,
                viewer,
                reset,
                limit,
                &forced,
            );
            let fast = select_from_with_limit_and_forced(
                &previous,
                &all_for_bruteforce,
                viewer,
                reset,
                limit,
                &forced,
            );
            let gridded = grid.select_for_viewer(
                &previous,
                viewer,
                reset,
                limit,
                &forced,
                &extra,
                Some(viewer_role),
            );
            assert_eq!(fast.visible, expected.visible);
            assert_eq!(fast.entered, expected.entered);
            assert_eq!(fast.left, expected.left);
            assert_eq!(gridded.visible, expected.visible);
            assert_eq!(gridded.entered, expected.entered);
            assert_eq!(gridded.left, expected.left);
            assert!(gridded.visible.contains(&far_forced));
            assert!(gridded.visible.contains(&near_forced));
            assert!(!gridded.visible.contains(&missing_forced));
            assert!(!gridded.visible.contains(&Entity::Role(viewer_role)));
            previous = gridded.visible;
        }
    }

    #[test]
    fn spatial_grid_handles_negative_and_non_finite_coords() {
        let mut fallback = SpatialGrid::new(0.0);
        fallback.insert(candidate_xz(Entity::Npc(1), -10.0, -10.0));
        assert_eq!(fallback.len(), 1);

        let mut nan_grid = SpatialGrid::new(f32::NAN);
        nan_grid.insert(candidate_xz(Entity::Npc(2), 10.0, 10.0));
        assert_eq!(nan_grid.len(), 1);

        let mut grid = SpatialGrid::for_leave_radius();
        let neg_a = candidate_xz(Entity::Role(1), -68.0, -68.0);
        let neg_b = candidate_xz(Entity::Role(2), -68.5, -67.5);
        let cross_zero = candidate_xz(Entity::Monster(3), 1.0, -1.0);
        let extreme = candidate_xz(Entity::Npc(4), 1.0e20, -1.0e20);
        grid.insert(neg_a);
        grid.insert(neg_b);
        grid.insert(cross_zero);
        grid.insert(extreme);
        grid.insert(Candidate {
            entity: Entity::Monster(10),
            pos: [f32::NAN, 0.0, 0.0],
        });
        grid.insert(Candidate {
            entity: Entity::Monster(11),
            pos: [0.0, 0.0, f32::INFINITY],
        });
        grid.insert(Candidate {
            entity: Entity::Monster(12),
            pos: [f32::NEG_INFINITY, 0.0, 0.0],
        });
        grid.insert(Candidate {
            entity: Entity::Monster(13),
            pos: [0.0, f32::NAN, 0.0],
        });
        assert_eq!(grid.len(), 4);
        assert!(grid.position(Entity::Monster(10)).is_none());
        assert!(grid.position(Entity::Monster(11)).is_none());
        assert!(grid.position(Entity::Monster(12)).is_none());
        assert!(grid.position(Entity::Monster(13)).is_none());

        let mut out = Vec::new();
        grid.query_radius([-68.25, 0.0, -67.75], 5.0, &mut out);
        let found: HashSet<Entity> = out.iter().map(|c| c.entity).collect();
        assert_eq!(found, HashSet::from([Entity::Role(1), Entity::Role(2)]));

        grid.query_radius([0.0, 0.0, 0.0], 5.0, &mut out);
        let found: HashSet<Entity> = out.iter().map(|c| c.entity).collect();
        assert_eq!(found, HashSet::from([Entity::Monster(3)]));

        grid.query_radius([f32::NAN, 0.0, 0.0], LEAVE_RADIUS, &mut out);
        assert!(out.is_empty());
        grid.query_radius([0.0, 0.0, f32::INFINITY], LEAVE_RADIUS, &mut out);
        assert!(out.is_empty());
        grid.query_radius([0.0, 0.0, 0.0], f32::NAN, &mut out);
        assert!(out.is_empty());
        grid.query_radius([0.0, 0.0, 0.0], f32::INFINITY, &mut out);
        assert!(out.is_empty());
        grid.query_radius([0.0, 0.0, 0.0], -10.0, &mut out);
        assert!(out.is_empty());

        // Huge finite radius must fall back without iterating billions of empty buckets.
        grid.query_radius([0.0, 0.0, 0.0], 1.0e12, &mut out);
        let found: HashSet<Entity> = out.iter().map(|c| c.entity).collect();
        assert!(found.contains(&Entity::Role(1)));
        assert!(found.contains(&Entity::Role(2)));
        assert!(found.contains(&Entity::Monster(3)));

        let forced = HashSet::from([Entity::Npc(4)]);
        let sel = grid.select_for_viewer(
            &HashSet::new(),
            [f32::NAN, 0.0, 0.0],
            false,
            MAX_VIEW,
            &forced,
            &[],
            None,
        );
        assert_eq!(sel.visible, HashSet::from([Entity::Npc(4)]));

        grid.clear();
        assert!(grid.is_empty());
        assert_eq!(grid.len(), 0);
    }

    #[test]
    fn spatial_grid_scales_for_crowded_battlefield() {
        let mut grid = SpatialGrid::for_leave_radius();
        let mut all = Vec::new();
        // 100 Survivor players + 80 Mock Battle actors spread across 18 distant arena sectors.
        for sector in 0_i64..18 {
            let sx = ((sector % 6) as f32) * 260.0 - 650.0;
            let sz = ((sector / 6) as f32) * 260.0 - 260.0;
            for slot in 0_i64..10 {
                let id = sector * 10 + slot + 1;
                let ox = ((slot % 5) as f32) * 6.0;
                let oz = ((slot / 5) as f32) * 6.0;
                let entity = if id <= 100 {
                    Entity::Role(id)
                } else {
                    Entity::Monster(id)
                };
                let c = candidate_xz(entity, sx + ox, sz + oz);
                grid.insert(c);
                all.push(c);
            }
        }
        assert_eq!(grid.len(), 180);

        let center = [-650.0, 0.0, -260.0];
        let mut nearby = Vec::new();
        grid.query_radius(center, LEAVE_RADIUS, &mut nearby);
        assert_eq!(nearby.len(), 10);
        assert!(nearby.len() < grid.len() / 10);
        for c in &nearby {
            assert!(within_leave(center, c.pos));
        }

        let empty = HashSet::new();
        let forced = HashSet::new();
        let bruteforce = select_from_with_limit_and_forced(
            &empty,
            &all[1..],
            center,
            false,
            MAX_VIEW,
            &forced,
        );
        let grid_selection = grid.select_for_viewer(
            &empty,
            center,
            false,
            MAX_VIEW,
            &forced,
            &[],
            Some(1),
        );
        assert_eq!(grid_selection.visible, bruteforce.visible);
        assert_eq!(grid_selection.entered, bruteforce.entered);
        assert_eq!(grid_selection.left, bruteforce.left);
        assert_eq!(grid_selection.visible.len(), 9);
    }
}
