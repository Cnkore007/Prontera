//! Client walk admission (`SceneService.AcceptWalkAsync`): the nav grid's verdict and the
//! distance budget the movement speed allows (`Game/Core/WalkAllowance.cs`).
//!
//! A client sends a walk when its direction changes (legs of about 0.9 s), so each leg is a
//! straight line the grid can check. The allowance grows by the speed attribute times
//! [`TOLERANCE`] every second, up to [`CAP_SECONDS`] of that, and each accepted walk spends
//! its distance; a burst after a lag spike spends what the lag saved up, while a client that
//! reports more distance than its speed covers runs dry however it splits the messages.
//! (inferred) The tolerance and the cap are the 1.5 and 5 s the original's walk check used.

use std::time::Instant;

use ro3_data::nav::{NavGrid, WALK_HEIGHT_TOLERANCE};
use ro3_data::stats::{attr, DEFAULT_SPEED};

/// Speed factor allowed for latency jitter, and seconds of it the allowance can save up.
pub const TOLERANCE: f64 = 1.5;
pub const CAP_SECONDS: f64 = 5.0;
/// What a held allowance keeps: the step a client takes before a stun or a cast reaches it.
pub const FLOOR_METRES: f64 = 1.5;
/// A walk this short is a stop or a turn: no distance budget, but it cannot change floors.
pub const STAND_STILL: f32 = 0.05;
/// Cells A* may expand looking for a way around a corner the straight leg grazes.
pub const DETOUR_NODES: usize = 4000;

/// `ServerOptions.WalkCheck`: `Enforce` snaps a refused walk back to the last good position,
/// `Log` lets it through while spending the allowance, `Off` accepts everything.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WalkCheck {
    #[default]
    Enforce,
    Log,
    Off,
}

impl WalkCheck {
    /// Upstream treats every value but "off" and "enforce" as log-only.
    pub fn from_option(value: &str) -> Self {
        match value.trim() {
            "off" => Self::Off,
            "enforce" => Self::Enforce,
            _ => Self::Log,
        }
    }
}

/// Why a client walk cannot be real (`SceneService.WalkProblem`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WalkRefusal {
    NotANumber,
    UnwalkableCell,
    Blocked,
    DetourTooLong,
    TooFast,
}

impl WalkRefusal {
    /// The problem text upstream reports to its cheat monitor.
    pub fn message(self) -> &'static str {
        match self {
            Self::NotANumber => "position is not a number",
            Self::UnwalkableCell => "unwalkable cell",
            Self::Blocked => "path crosses unwalkable cells",
            Self::DetourTooLong => {
                "path crosses unwalkable cells (no way round within the allowance)"
            }
            Self::TooFast => "too fast",
        }
    }
}

/// The last 31112 that carried this player (`GameSession.Carry`). The server is
/// at the end immediately; late walks from the start are dropped while the
/// client plays the curve and for one round-trip grace window afterwards.
#[derive(Debug, Clone, Copy)]
pub struct SkillCarry {
    pub start: [f32; 3],
    pub end: [f32; 3],
    pub end_ms: u64,
}

impl SkillCarry {
    pub fn new(start: [f32; 3], end: [f32; 3], now_ms: u64, move_ms: i32) -> Self {
        Self {
            start,
            end,
            end_ms: now_ms.saturating_add(move_ms.max(1) as u64),
        }
    }

    pub fn predates(self, pos: [f32; 3], now_ms: u64) -> bool {
        let distance2 = |a: [f32; 3], b: [f32; 3]| {
            let dx = a[0] - b[0];
            let dy = a[1] - b[1];
            let dz = a[2] - b[2];
            dx * dx + dy * dy + dz * dz
        };
        now_ms < self.end_ms
            || now_ms < self.end_ms.saturating_add(1_000)
                && distance2(pos, self.start) < distance2(pos, self.end)
    }

    pub fn expired(self, now_ms: u64) -> bool {
        now_ms >= self.end_ms.saturating_add(1_000)
    }
}

/// How far a client may still report its player walking (`WalkAllowance`). Starting empty,
/// the first query fills it to the cap.
#[derive(Debug, Clone, Copy)]
pub struct WalkAllowance {
    metres: f64,
    since: Instant,
    held_until: Option<Instant>,
    pub carry: Option<SkillCarry>,
}

impl Default for WalkAllowance {
    fn default() -> Self {
        Self {
            metres: -1.0,
            since: Instant::now(),
            held_until: None,
            carry: None,
        }
    }
}

impl WalkAllowance {
    /// The distance available at `now` for `metres_per_second`.
    pub fn available(&mut self, now: Instant, metres_per_second: f64) -> f64 {
        self.refill(now, metres_per_second);
        self.metres
    }

    /// Spends `metres`; a walk let through in report-only mode spends whatever is there.
    pub fn drain(&mut self, now: Instant, metres_per_second: f64, metres: f64) {
        self.refill(now, metres_per_second);
        self.metres = (self.metres - metres).max(0.0);
    }

    /// Settle accumulated time at the old speed before a speed-changing property update.
    /// Calling this before lowering `speed_cm` preserves the budget already earned.
    pub fn bank(&mut self, now: Instant, metres_per_second: f64) {
        self.refill(now, metres_per_second);
    }

    /// Drop distance budget that a temporary speed boost could no longer earn.
    /// Used when a scripted slide ends and normal walk validation resumes.
    pub fn limit_to_speed(&mut self, now: Instant, metres_per_second: f64) {
        self.refill(now, metres_per_second);
        let cap = metres_per_second * TOLERANCE * CAP_SECONDS + FLOOR_METRES;
        self.metres = self.metres.min(cap);
    }

    /// The player cannot walk until `until` (a root, a stun, a cast holding it in place):
    /// nothing is saved up meanwhile, and what is left is cut to the walk in progress plus
    /// [`FLOOR_METRES`] (`WalkAllowance.Hold`). Not used until combat and casts are ported.
    pub fn hold(
        &mut self,
        now: Instant,
        until: Instant,
        metres_per_second: f64,
        walking_seconds: f64,
    ) {
        self.refill(now, metres_per_second);
        self.metres = self
            .metres
            .min(metres_per_second * TOLERANCE * walking_seconds.max(0.0) + FLOOR_METRES);
        if self.held_until.is_none_or(|held| until > held) {
            self.held_until = Some(until);
        }
    }

    /// The hold ends early (the cast was cancelled).
    pub fn release(&mut self, now: Instant) {
        if self.held_until.is_some_and(|held| held > now) {
            self.held_until = Some(now);
        }
    }

    fn refill(&mut self, now: Instant, metres_per_second: f64) {
        let cap = metres_per_second * TOLERANCE * CAP_SECONDS + FLOOR_METRES;
        if self.metres < 0.0 {
            self.metres = cap;
            self.since = now;
            return;
        }
        let from = match self.held_until {
            Some(held) => self.since.max(held),
            None => self.since,
        };
        if now > from {
            self.metres = (self.metres
                + now.duration_since(from).as_secs_f64() * metres_per_second * TOLERANCE)
                .min(cap);
        }
        if now > self.since {
            self.since = now;
        }
    }
}

/// Metres a second the walk budget grows by: the speed attribute, at least 1 m/s
/// (`SceneService.WalkSpeed`); `speed_cm` is attribute 113 in cm/s.
pub fn walk_speed(speed_cm: i64) -> f64 {
    (speed_cm as f64 / 100.0).max(1.0)
}

/// The player's speed attribute from an entity property list, in cm/s.
pub fn property_speed(properties: &[ro3_proto::romsg::AoIProperty]) -> i64 {
    properties
        .iter()
        .find(|property| property.idx == i64::from(attr::SPEED))
        .map_or(DEFAULT_SPEED as i64, |property| property.data)
}

/// Checks one walk (31082) against the nav grid and the allowance. On success the distance it
/// costs is spent and returned; on refusal `(problem, spend)` is returned with nothing spent,
/// so report-only mode can drain it.
pub fn check_walk(
    nav: Option<&NavGrid>,
    speed_cm: i64,
    allowance: &mut WalkAllowance,
    from: [f32; 3],
    to: [f32; 3],
    now: Instant,
) -> Result<f32, (WalkRefusal, f32)> {
    if !from.iter().chain(&to).all(|value| value.is_finite()) {
        return Err((WalkRefusal::NotANumber, 0.0));
    }
    let dx = to[0] - from[0];
    let dz = to[2] - from[2];
    let distance = (dx * dx + dz * dz).sqrt();
    if distance <= STAND_STILL {
        if let Some(nav) = nav {
            if let Some(start) = nav.walkable_near(from[0], from[1], from[2]) {
                let Some(end) = nav.walkable_near(to[0], to[1], to[2]) else {
                    return Err((WalkRefusal::UnwalkableCell, 0.0));
                };
                if (end[1] - start[1]).abs() > WALK_HEIGHT_TOLERANCE {
                    return Err((WalkRefusal::UnwalkableCell, 0.0));
                }
            }
        }
        return Ok(0.0);
    }
    let mut spend = distance;
    let speed = walk_speed(speed_cm);
    let available = allowance.available(now, speed);
    if let Some(nav) = nav {
        if let Some(problem) = nav_problem(nav, from, to, available, &mut spend) {
            return Err((problem, spend));
        }
    }
    if f64::from(spend) > available + 1e-3 {
        return Err((WalkRefusal::TooFast, spend));
    }
    allowance.drain(now, speed, f64::from(spend));
    Ok(spend)
}

/// The grid's verdict: the destination must be on or next to a walkable cell, and the leg
/// must cross only walkable cells, or A* must find a way round within the allowance. A player
/// who stands off the grid (an arrival in scenery) is not held to it until back on it.
fn nav_problem(
    nav: &NavGrid,
    from: [f32; 3],
    to: [f32; 3],
    available: f64,
    spend: &mut f32,
) -> Option<WalkRefusal> {
    let start = nav
        .walkable_near(from[0], from[1], from[2])
        .or_else(|| nav.nearest_walkable(from[0], from[2], from[1], 1))?;
    if nav.nearest_walkable(to[0], to[2], to[1], 1).is_none() {
        return Some(WalkRefusal::UnwalkableCell);
    }
    let Some(end) = nav.walkable_near(to[0], to[1], to[2]) else {
        return Some(WalkRefusal::UnwalkableCell);
    };
    let direct = |ax: f32, ay: f32, az: f32, bx: f32, bz: f32| {
        nav.can_walk_with_end_y(ax, ay, az, bx, bz)
            .is_some_and(|y| (y - end[1]).abs() <= WALK_HEIGHT_TOLERANCE)
    };
    if direct(from[0], start[1], from[2], to[0], to[2])
        || direct(start[0], start[1], start[2], end[0], end[2])
    {
        return None;
    }
    let Some(route) = nav.find_path(
        start[0],
        start[1],
        start[2],
        end[0],
        end[2],
        f32::MAX,
        DETOUR_NODES,
    ) else {
        return Some(WalkRefusal::Blocked);
    };
    if route
        .last()
        .is_none_or(|point| (point[1] - end[1]).abs() > WALK_HEIGHT_TOLERANCE)
    {
        return Some(WalkRefusal::Blocked);
    }
    *spend = spend.max(NavGrid::route_length(start[0], start[2], &route));
    if f64::from(*spend) > available + 1e-3 {
        Some(WalkRefusal::DetourTooLong)
    } else {
        None
    }
}

/// A 6 x 6 walkable grid with the listed cells blocked (world tests use it too).
#[cfg(test)]
pub(crate) fn test_nav(blocked: &[(i32, i32)]) -> NavGrid {
    const BLOCK: i32 = 30;
    const TABLE_END: usize = 48 + 16;
    let normal = TABLE_END as i32;
    let mut data = vec![0u8; TABLE_END + (BLOCK * BLOCK) as usize * 4];
    data[20..24].copy_from_slice(&6i32.to_le_bytes());
    data[24..28].copy_from_slice(&6i32.to_le_bytes());
    data[28..32].copy_from_slice(&BLOCK.to_le_bytes());
    data[48..52].copy_from_slice(&normal.to_le_bytes());
    for z in 0..BLOCK {
        for x in 0..BLOCK {
            let at = TABLE_END + ((z * BLOCK + x) * 4) as usize;
            let walkable = x < 6 && z < 6 && !blocked.contains(&(x, z));
            data[at] = if walkable { 0x80 } else { 0 };
        }
    }
    NavGrid::from_bytes(&data).expect("a valid test grid")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn an_empty_allowance_fills_to_the_speed_cap() {
        let now = Instant::now();
        let mut allowance = WalkAllowance::default();
        // 7 m/s * 1.5 * 5 s + 1.5 m.
        assert_eq!(allowance.available(now, 7.0), 54.0);
        allowance.drain(now, 7.0, 54.0);
        assert_eq!(allowance.available(now, 7.0), 0.0);
        // A second later (with a second of walking) 10.5 m are back.
        let later = now + Duration::from_secs(1);
        assert!((allowance.available(later, 7.0) - 10.5).abs() < 1e-6);
    }

    #[test]
    fn ending_a_temporary_speed_boost_drops_unearned_distance() {
        let now = Instant::now();
        let mut allowance = WalkAllowance::default();
        assert_eq!(allowance.available(now, 12.0), 91.5);
        allowance.limit_to_speed(now, 3.0);
        assert_eq!(allowance.available(now, 3.0), 24.0);
    }

    #[test]
    fn standstills_are_free_and_far_walks_run_dry() {
        let now = Instant::now();
        let mut allowance = WalkAllowance::default();
        assert_eq!(
            check_walk(
                None,
                700,
                &mut allowance,
                [0.0, 0.0, 0.0],
                [0.03, 0.0, 0.0],
                now
            ),
            Ok(0.0)
        );
        assert!(check_walk(
            None,
            700,
            &mut allowance,
            [0.0, 0.0, 0.0],
            [50.0, 0.0, 0.0],
            now
        )
        .is_ok());
        let refusal = check_walk(
            None,
            700,
            &mut allowance,
            [50.0, 0.0, 0.0],
            [60.0, 0.0, 0.0],
            now,
        )
        .expect_err("50 m spent the budget to 4 m");
        assert_eq!(refusal.0, WalkRefusal::TooFast);
        assert_eq!(refusal.1, 10.0);
        assert!(check_walk(
            None,
            700,
            &mut allowance,
            [50.0, 0.0, 0.0],
            [53.0, 0.0, 0.0],
            now
        )
        .is_ok());
        // The budget refills over time.
        let start = now.checked_sub(Duration::from_secs(2)).unwrap();
        let mut allowance = WalkAllowance::default();
        allowance.available(start, 7.0);
        allowance.drain(start, 7.0, 54.0);
        assert!(check_walk(
            None,
            700,
            &mut allowance,
            [0.0, 0.0, 0.0],
            [21.0, 0.0, 0.0],
            now
        )
        .is_ok());
    }

    #[test]
    fn standstill_cannot_jump_to_a_disconnected_upper_floor() {
        let nav = NavGrid::from_bytes(&ro3_data::nav::synthetic_grid(
            4,
            4,
            &[],
            &[],
            0,
            &[(1, 1, true, 500)],
        ))
        .unwrap();
        let now = Instant::now();
        let mut allowance = WalkAllowance::default();
        assert_eq!(
            check_walk(
                Some(&nav),
                700,
                &mut allowance,
                [1.5, 0.0, 1.5],
                [1.5, 0.1, 1.5],
                now,
            ),
            Ok(0.0)
        );
        let refusal = check_walk(
            Some(&nav),
            700,
            &mut allowance,
            [1.5, 0.0, 1.5],
            [1.5, 5.0, 1.5],
            now,
        )
        .expect_err("zero horizontal movement cannot change floors");
        assert_eq!(refusal.0, WalkRefusal::UnwalkableCell);
    }

    #[test]
    fn an_off_ground_moving_walk_is_refused_within_the_speed_budget() {
        let nav = test_nav(&[]);
        let now = Instant::now();
        let mut allowance = WalkAllowance::default();
        let refusal = check_walk(
            Some(&nav),
            700,
            &mut allowance,
            [1.5, 0.0, 1.5],
            [2.5, 5.0, 1.5],
            now,
        )
        .expect_err("the destination is five metres above the only layer");
        assert_eq!(refusal.0, WalkRefusal::UnwalkableCell);
    }

    #[test]
    fn banking_before_a_speed_drop_preserves_earned_distance() {
        let start = Instant::now();
        let mut allowance = WalkAllowance::default();
        allowance.drain(start, 7.0, 54.0);
        let later = start + Duration::from_secs(1);
        allowance.bank(later, 7.0);
        assert!((allowance.available(later, 1.0) - 10.5).abs() < 1e-6);
        // The next refill applies the new speed's cap, but the banked distance survives the
        // property update itself instead of being reset to zero.
        assert!((allowance.available(later + Duration::from_secs(1), 1.0) - 9.0).abs() < 1e-6);
    }

    #[test]
    fn the_grid_refuses_cells_off_the_map_and_accepts_a_detour() {
        let wall: Vec<(i32, i32)> = (0..5).map(|z| (3, z)).collect();
        let nav = test_nav(&wall);
        let now = Instant::now();
        let mut allowance = WalkAllowance::default();
        let refusal = check_walk(
            Some(&nav),
            700,
            &mut allowance,
            [0.5, 0.0, 0.5],
            [10.5, 0.0, 0.5],
            now,
        )
        .expect_err("a target outside the grid");
        assert_eq!(refusal.0, WalkRefusal::UnwalkableCell);
        let spend = check_walk(
            Some(&nav),
            700,
            &mut allowance,
            [1.5, 0.0, 2.5],
            [4.5, 0.0, 2.5],
            now,
        )
        .expect("a way round the wall within the allowance");
        assert!(
            spend > 4.0,
            "the detour is longer than the straight line: {spend}"
        );
    }

    #[test]
    fn a_detour_is_refused_when_the_allowance_cannot_cover_it() {
        let wall: Vec<(i32, i32)> = (0..5).map(|z| (3, z)).collect();
        let nav = test_nav(&wall);
        let now = Instant::now();
        let mut allowance = WalkAllowance::default();
        allowance.available(now, 7.0);
        allowance.drain(now, 7.0, 54.0);
        let refusal = check_walk(
            Some(&nav),
            700,
            &mut allowance,
            [1.5, 0.0, 2.5],
            [4.5, 0.0, 2.5],
            now,
        )
        .expect_err("no allowance for the detour");
        assert_eq!(refusal.0, WalkRefusal::DetourTooLong);
    }
}
