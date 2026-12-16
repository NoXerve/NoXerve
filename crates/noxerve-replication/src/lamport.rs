//! A Lamport clock (Lamport, 1978): a counter that orders a worker's events
//! with no reference to physical time.
//!
//! Every local event raises the counter by one and takes the new value. A
//! value received from another worker raises the counter to it if it is
//! larger. So the counter never goes back, every value a clock issues is
//! larger than every value it issued or observed before, and an event that
//! happened after another one, on any worker, has a larger value.
//!
//! Values alone do not name one event: two workers can issue the same value.
//! Users pair a value with the worker that issued it, and with that
//! worker's incarnation where a restart can start the counter over.

/// A Lamport clock: the largest value issued or observed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Clock {
    last: u64,
}

impl Clock {
    /// A clock that has seen nothing yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// The largest value issued or observed.
    pub fn last(&self) -> u64 {
        self.last
    }

    /// Issues the value of a local event: one more than every value issued
    /// or observed before. Saturates at `u64::MAX`, which no clock reaches
    /// by counting.
    pub fn tick(&mut self) -> u64 {
        self.last = self.last.saturating_add(1);
        self.last
    }

    /// Takes in a value from another worker, so that the next
    /// [`tick`](Self::tick) is larger than it.
    pub fn observe(&mut self, remote: u64) {
        self.last = self.last.max(remote);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ticks_count_up_and_never_go_back() {
        let mut c = Clock::new();
        assert_eq!((c.tick(), c.tick()), (1, 2));
        c.observe(1);
        assert_eq!(c.tick(), 3);
    }

    #[test]
    fn ticks_after_observing_are_larger() {
        let mut c = Clock::new();
        c.tick();
        c.observe(500);
        assert_eq!(c.last(), 500);
        assert_eq!(c.tick(), 501);
    }
}
