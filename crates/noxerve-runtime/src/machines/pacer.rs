//! The pacer: the driver's one source of ticks, and the counts by which
//! each state machine paces itself.
//!
//! The driver ticks every [`PACE`]; a tick carries no value. A state
//! machine that runs a round every so many ticks keeps an [`Every`], and a
//! wait is a count of ticks: no state machine has a timer of its own.

use std::time::Duration;

/// The time between two ticks of the pacer: the only interval a worker's
/// driver keeps.
pub(crate) const PACE: Duration = Duration::from_millis(10);

/// The most ticks the driver gives at one wake: the ticks that fell due
/// while the process was late by less than this are all given, so a timer
/// that fires late (a coarse system timer, a busy executor) does not slow
/// the rounds; ticks missed in a longer pause are not made up.
pub(crate) const CATCH_UP: u64 = 10;

/// At a wake `behind` the tick that was due: the ticks to give now, and
/// the ticks that fell due, by which the schedule moves on. Only the
/// driver calls it; the state machines see the ticks alone.
pub(crate) fn due(behind: Duration) -> (u64, u64) {
    let fell = (behind.as_nanos() / PACE.as_nanos()).min(u128::from(u32::MAX)) as u64 + 1;
    (fell.min(CATCH_UP), fell)
}

/// The ticks in `pace`, at least one: how a pace given as a duration, such
/// as a hold's, becomes a count of ticks.
pub(crate) fn ticks(pace: Duration) -> u64 {
    pace.as_nanos()
        .div_ceil(PACE.as_nanos())
        .clamp(1, u128::from(u64::MAX)) as u64
}

/// A round every `period` ticks: the first comes on the first tick, as the
/// first tick of a `tokio::time::interval` comes at once.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Every {
    period: u64,
    left: u64,
}

impl Every {
    /// A round every `period` ticks (at least one).
    pub(crate) fn new(period: u64) -> Self {
        Self {
            period: period.max(1),
            left: 0,
        }
    }

    /// A round every `pace`, in whole ticks.
    pub(crate) fn pace(pace: Duration) -> Self {
        Self::new(ticks(pace))
    }

    /// Counts one tick; true when a round falls on it.
    pub(crate) fn tick(&mut self) -> bool {
        if self.left == 0 {
            self.left = self.period - 1;
            true
        } else {
            self.left -= 1;
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_round_comes_on_the_first_tick_and_every_period_after() {
        let mut every = Every::new(3);
        let rounds: Vec<bool> = (0..7).map(|_| every.tick()).collect();
        assert_eq!(rounds, [true, false, false, true, false, false, true]);
    }

    #[test]
    fn a_late_wake_gives_the_ticks_that_fell_due_up_to_a_bound() {
        assert_eq!(due(Duration::ZERO), (1, 1));
        assert_eq!(due(Duration::from_micros(15_600)), (2, 2));
        assert_eq!(due(Duration::from_secs(5)), (CATCH_UP, 501));
    }

    #[test]
    fn paces_round_up_to_whole_ticks() {
        assert_eq!(ticks(Duration::from_secs(1)), 100);
        assert_eq!(ticks(Duration::from_millis(15)), 2);
        assert_eq!(ticks(Duration::ZERO), 1);
    }
}
