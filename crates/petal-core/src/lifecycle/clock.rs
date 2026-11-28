//! Injectable monotonic clock abstraction for deterministic lifecycle timing.
//!
//! Production control-plane loops use [`MonotonicClock`] backed by [`std::time::Instant`].
//! Tests inject [`TestClock`] to exercise every lifecycle timer threshold (`15–30 s`, `60 s`,
//! `2–3 min`, `5–10 min`) in milliseconds with zero `thread::sleep` calls.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Monotonic timestamp expressed as microseconds elapsed since a [`Clock`]'s epoch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct LifecycleInstant(u64);

impl LifecycleInstant {
    /// Epoch timestamp (`0 µs`).
    pub const ZERO: Self = Self(0);

    /// Creates a [`LifecycleInstant`] from whole milliseconds since clock epoch.
    pub const fn from_millis(millis: u64) -> Self {
        Self(millis.saturating_mul(1_000))
    }

    /// Creates a [`LifecycleInstant`] from whole seconds since clock epoch.
    pub const fn from_secs(secs: u64) -> Self {
        Self(secs.saturating_mul(1_000_000))
    }

    /// Creates a [`LifecycleInstant`] from a [`Duration`], saturating at `u64::MAX` microseconds.
    pub fn from_duration(duration: Duration) -> Self {
        let micros = u64::try_from(duration.as_micros()).unwrap_or(u64::MAX);
        Self(micros)
    }

    /// Returns the raw microsecond offset since clock epoch.
    pub const fn as_micros(self) -> u64 {
        self.0
    }

    /// Returns the whole-millisecond offset since clock epoch.
    pub const fn as_millis(self) -> u64 {
        self.0 / 1_000
    }

    /// Returns the whole-second offset since clock epoch.
    pub const fn as_secs(self) -> u64 {
        self.0 / 1_000_000
    }

    /// Converts this timestamp into a [`Duration`] since clock epoch.
    pub const fn as_duration(self) -> Duration {
        Duration::from_micros(self.0)
    }

    /// Adds `delta` to this timestamp, returning `None` on microsecond overflow.
    pub fn checked_add(self, delta: Duration) -> Option<Self> {
        let delta_micros = u64::try_from(delta.as_micros()).ok()?;
        self.0.checked_add(delta_micros).map(Self)
    }

    /// Adds `delta` to this timestamp, saturating at `u64::MAX` microseconds.
    #[must_use]
    pub fn saturating_add(self, delta: Duration) -> Self {
        let delta_micros = u64::try_from(delta.as_micros()).unwrap_or(u64::MAX);
        Self(self.0.saturating_add(delta_micros))
    }

    /// Returns the elapsed [`Duration`] since `earlier`, or `None` if `earlier > self`.
    pub const fn checked_duration_since(self, earlier: Self) -> Option<Duration> {
        match self.0.checked_sub(earlier.0) {
            Some(diff) => Some(Duration::from_micros(diff)),
            None => None,
        }
    }

    /// Returns the elapsed [`Duration`] since `earlier`, saturating to [`Duration::ZERO`].
    pub const fn saturating_duration_since(self, earlier: Self) -> Duration {
        Duration::from_micros(self.0.saturating_sub(earlier.0))
    }
}

impl fmt::Display for LifecycleInstant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}ms", self.as_millis())
    }
}

/// Injectable monotonic time source used by [`crate::lifecycle::TabLifecycleManager`].
pub trait Clock {
    /// Returns the current monotonic [`LifecycleInstant`].
    fn now(&self) -> LifecycleInstant;
}

/// Production monotonic clock backed by [`std::time::Instant`].
#[derive(Debug, Clone, Copy)]
pub struct MonotonicClock {
    origin: Instant,
}

impl MonotonicClock {
    /// Creates a new [`MonotonicClock`] anchored at `Instant::now()`.
    pub fn new() -> Self {
        Self {
            origin: Instant::now(),
        }
    }
}

impl Default for MonotonicClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for MonotonicClock {
    fn now(&self) -> LifecycleInstant {
        LifecycleInstant::from_duration(self.origin.elapsed())
    }
}

/// Deterministic, zero-sleep injectable clock for unit and integration tests.
///
/// Cloning a [`TestClock`] shares the same underlying atomic microsecond counter so callers
/// can advance time through a retained handle while [`crate::lifecycle::TabLifecycleManager`]
/// holds its own clone.
#[derive(Debug, Clone)]
pub struct TestClock {
    now_micros: Arc<AtomicU64>,
}

impl TestClock {
    /// Creates a [`TestClock`] starting at [`LifecycleInstant::ZERO`].
    pub fn new() -> Self {
        Self {
            now_micros: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Creates a [`TestClock`] initialized to `initial`.
    pub fn at(initial: Duration) -> Self {
        let micros = u64::try_from(initial.as_micros()).unwrap_or(u64::MAX);
        Self {
            now_micros: Arc::new(AtomicU64::new(micros)),
        }
    }

    /// Advances the clock forward by `delta` and returns the updated [`LifecycleInstant`].
    pub fn advance(&self, delta: Duration) -> LifecycleInstant {
        let delta_micros = u64::try_from(delta.as_micros()).unwrap_or(u64::MAX);
        let mut current = self.now_micros.load(Ordering::SeqCst);
        loop {
            let next = current.saturating_add(delta_micros);
            match self.now_micros.compare_exchange_weak(
                current,
                next,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => return LifecycleInstant(next),
                Err(observed) => current = observed,
            }
        }
    }

    /// Advances the clock forward by `secs` seconds and returns the updated [`LifecycleInstant`].
    pub fn advance_secs(&self, secs: u64) -> LifecycleInstant {
        self.advance(Duration::from_secs(secs))
    }

    /// Advances the clock forward by `millis` milliseconds and returns the updated [`LifecycleInstant`].
    pub fn advance_millis(&self, millis: u64) -> LifecycleInstant {
        self.advance(Duration::from_millis(millis))
    }

    /// Sets the clock to an exact offset from epoch (for deterministic test setup).
    pub fn set(&self, offset: Duration) {
        let micros = u64::try_from(offset.as_micros()).unwrap_or(u64::MAX);
        self.now_micros.store(micros, Ordering::SeqCst);
    }
}

impl Default for TestClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for TestClock {
    fn now(&self) -> LifecycleInstant {
        LifecycleInstant(self.now_micros.load(Ordering::SeqCst))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_clock_advances_deterministically_across_clones() {
        let clock = TestClock::new();
        let handle = clock.clone();

        assert_eq!(clock.now(), LifecycleInstant::ZERO);
        handle.advance_millis(14_999);
        assert_eq!(clock.now().as_millis(), 14_999);
        handle.advance_millis(1);
        assert_eq!(clock.now().as_secs(), 15);
        assert_eq!(
            clock
                .now()
                .saturating_duration_since(LifecycleInstant::ZERO),
            Duration::from_secs(15)
        );
    }

    #[test]
    fn monotonic_clock_is_non_decreasing() {
        let clock = MonotonicClock::new();
        let t0 = clock.now();
        let t1 = clock.now();
        assert!(t1 >= t0);
    }
}
