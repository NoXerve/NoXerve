//! Hybrid logical clock (Kulkarni et al., 2014).
//!
//! A [`Timestamp`] pairs the largest physical time a worker has seen with a
//! logical counter. It never goes backwards, it stays close to physical time,
//! and every timestamp a clock issues after it has [observed](Clock::observe)
//! another one is larger than that one.
//!
//! The clock is sans-IO: it reads no system clock. The caller passes the
//! current physical time (for example milliseconds since the Unix epoch) to
//! every call. Correctness never depends on that time being accurate; it only
//! decides which of two concurrent writes looks newer.

/// A hybrid logical timestamp. Ordered by `physical`, then `logical`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Timestamp {
    /// The largest physical time seen, in the caller's unit.
    pub physical: u64,
    /// Counts events that share the same `physical` value.
    pub logical: u64,
}

/// A hybrid logical clock: the last timestamp issued or observed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Clock {
    last: Timestamp,
}

impl Clock {
    /// A clock that has seen nothing yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// The last timestamp issued or observed.
    pub fn last(&self) -> Timestamp {
        self.last
    }

    /// Issues a timestamp for a local event at physical time `now`. It is
    /// larger than every timestamp issued or observed before.
    pub fn tick(&mut self, now: u64) -> Timestamp {
        self.last = if now > self.last.physical {
            Timestamp {
                physical: now,
                logical: 0,
            }
        } else {
            Timestamp {
                physical: self.last.physical,
                logical: self.last.logical + 1,
            }
        };
        self.last
    }

    /// Takes in a timestamp from another worker, so that the next
    /// [`tick`](Self::tick) is larger than it.
    pub fn observe(&mut self, remote: Timestamp) {
        self.last = self.last.max(remote);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_physical_time_and_never_goes_back() {
        let mut c = Clock::new();
        let a = c.tick(100);
        assert_eq!(
            a,
            Timestamp {
                physical: 100,
                logical: 0
            }
        );
        // The physical clock stepped back: the logical part moves on.
        let b = c.tick(90);
        assert!(b > a);
        assert_eq!(b.physical, 100);
        let d = c.tick(120);
        assert_eq!(
            d,
            Timestamp {
                physical: 120,
                logical: 0
            }
        );
    }

    #[test]
    fn ticks_after_observing_are_larger() {
        let mut c = Clock::new();
        c.tick(10);
        let remote = Timestamp {
            physical: 500,
            logical: 7,
        };
        c.observe(remote);
        assert!(c.tick(20) > remote);
    }
}
