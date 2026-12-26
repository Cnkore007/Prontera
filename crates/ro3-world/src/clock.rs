//! Virtual clock abstraction for deterministic time control in the world loop.

use parking_lot::Mutex;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Shared clock handle injected into world loop state and tests.
pub type SharedClock = Arc<dyn Clock>;

/// Time source for wall-clock timestamps and monotonic instants.
pub trait Clock: Send + Sync {
    /// Current wall-clock time in milliseconds since the Unix epoch.
    fn now_ms(&self) -> u64;

    /// Current wall-clock time in whole seconds since the Unix epoch.
    fn unix_secs(&self) -> i64;

    /// Current monotonic instant for elapsed-time measurements and deadlines.
    fn now_instant(&self) -> Instant;

    /// Non-negative wall-clock seconds since the Unix epoch, matching `now_secs()`.
    fn now_secs(&self) -> u64 {
        u64::try_from(self.unix_secs()).unwrap_or(0)
    }
}

/// Zero-overhead default clock backed by `SystemTime` and `Instant`.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl SystemClock {
    /// Construct a shared handle to the system clock.
    pub fn shared() -> SharedClock {
        Arc::new(Self)
    }
}

impl Clock for SystemClock {
    fn now_ms(&self) -> u64 {
        match SystemTime::now().duration_since(UNIX_EPOCH) {
            Ok(duration) => u64::try_from(duration.as_millis()).unwrap_or(u64::MAX),
            Err(_) => 0,
        }
    }

    fn unix_secs(&self) -> i64 {
        match SystemTime::now().duration_since(UNIX_EPOCH) {
            Ok(duration) => i64::try_from(duration.as_secs()).unwrap_or(i64::MAX),
            Err(error) => {
                let secs = error.duration().as_secs();
                i64::try_from(secs).map_or(i64::MIN, |s| -s)
            }
        }
    }

    fn now_instant(&self) -> Instant {
        Instant::now()
    }
}

#[derive(Debug)]
struct ManualClockState {
    wall_ms: i128,
    instant: Instant,
}

/// Deterministic controllable clock for unit tests and simulations.
#[derive(Debug)]
pub struct ManualClock {
    state: Mutex<ManualClockState>,
}

impl ManualClock {
    /// Create a manual clock frozen at `initial_ms` milliseconds since the Unix epoch.
    pub fn new(initial_ms: u64) -> Self {
        Self {
            state: Mutex::new(ManualClockState {
                wall_ms: i128::from(initial_ms),
                instant: Instant::now(),
            }),
        }
    }

    /// Create a manual clock frozen at the current system wall-clock time.
    pub fn from_system() -> Self {
        Self::new(SystemClock.now_ms())
    }

    /// Advance both the wall clock and the monotonic instant by `delta` milliseconds.
    pub fn advance_ms(&self, delta: u64) {
        let mut state = self.state.lock();
        state.wall_ms = state.wall_ms.saturating_add(i128::from(delta));
        if let Some(next) = state.instant.checked_add(Duration::from_millis(delta)) {
            state.instant = next;
        }
    }

    /// Advance both the wall clock and the monotonic instant by `delta`.
    pub fn advance(&self, delta: Duration) {
        let mut state = self.state.lock();
        let delta_ms = i128::try_from(delta.as_millis()).unwrap_or(i128::MAX);
        state.wall_ms = state.wall_ms.saturating_add(delta_ms);
        if let Some(next) = state.instant.checked_add(delta) {
            state.instant = next;
        }
    }

    /// Set the wall-clock timestamp in milliseconds since the Unix epoch.
    pub fn set_ms(&self, ms: u64) {
        self.state.lock().wall_ms = i128::from(ms);
    }

    /// Set the wall-clock timestamp in whole seconds since the Unix epoch.
    pub fn set_unix_secs(&self, secs: i64) {
        self.state.lock().wall_ms = i128::from(secs).saturating_mul(1_000);
    }
}

impl Clock for ManualClock {
    fn now_ms(&self) -> u64 {
        let wall_ms = self.state.lock().wall_ms;
        if wall_ms <= 0 {
            0
        } else {
            u64::try_from(wall_ms).unwrap_or(u64::MAX)
        }
    }

    fn unix_secs(&self) -> i64 {
        let secs = self.state.lock().wall_ms.div_euclid(1_000);
        i64::try_from(secs).unwrap_or(if secs < 0 { i64::MIN } else { i64::MAX })
    }

    fn now_instant(&self) -> Instant {
        self.state.lock().instant
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_clock_returns_monotonic_and_positive_time() {
        let clock: SharedClock = SystemClock::shared();
        let t0 = clock.now_instant();
        let ms = clock.now_ms();
        let secs = clock.unix_secs();
        let t1 = clock.now_instant();

        assert!(ms > 0);
        assert!(secs > 0);
        assert!(clock.now_secs() >= u64::try_from(secs).unwrap_or(0));
        assert!(t1 >= t0);
    }

    #[test]
    fn manual_clock_advances_and_sets_deterministically() {
        let clock = Arc::new(ManualClock::new(1_700_000_000_250));
        let shared: SharedClock = clock.clone();

        let start_instant = shared.now_instant();
        assert_eq!(shared.now_ms(), 1_700_000_000_250);
        assert_eq!(shared.unix_secs(), 1_700_000_000);
        assert_eq!(shared.now_secs(), 1_700_000_000);

        clock.advance_ms(750);
        assert_eq!(shared.now_ms(), 1_700_000_001_000);
        assert_eq!(shared.unix_secs(), 1_700_000_001);
        let elapsed = shared.now_instant().duration_since(start_instant);
        assert_eq!(elapsed, Duration::from_millis(750));

        clock.advance(Duration::from_secs(2));
        assert_eq!(shared.now_ms(), 1_700_000_003_000);
        assert_eq!(shared.unix_secs(), 1_700_000_003);
        let elapsed = shared.now_instant().duration_since(start_instant);
        assert_eq!(elapsed, Duration::from_millis(2_750));

        clock.set_ms(1_800_000_005_999);
        assert_eq!(shared.now_ms(), 1_800_000_005_999);
        assert_eq!(shared.unix_secs(), 1_800_000_005);
        let elapsed = shared.now_instant().duration_since(start_instant);
        assert_eq!(elapsed, Duration::from_millis(2_750));

        clock.set_unix_secs(1_900_000_000);
        assert_eq!(shared.now_ms(), 1_900_000_000_000);
        assert_eq!(shared.unix_secs(), 1_900_000_000);
        assert_eq!(shared.now_secs(), 1_900_000_000);
    }

    #[test]
    fn manual_clock_handles_negative_unix_secs_and_from_system() {
        let clock = ManualClock::from_system();
        assert!(clock.now_ms() > 0);

        clock.set_unix_secs(-42);
        assert_eq!(clock.unix_secs(), -42);
        assert_eq!(clock.now_ms(), 0);
        assert_eq!(clock.now_secs(), 0);
    }
}
