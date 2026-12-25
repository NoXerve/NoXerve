//! How many calls a worker runs or waits on at once, at most, and the
//! calls it refused for that reason.
//!
//! Every call a hosted worker runs takes a [`Permit`], and so does every
//! call it makes and waits on, in place or on another worker. A call that
//! finds no permit left is refused at once, with
//! [`Failure::refused`](crate::wire::Failure::refused), and the refusal is
//! counted. So a function that gathers calls of itself, in place or across
//! the group, stops growing once the budget is spent, and the host's state
//! for those calls stays bounded with it.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

/// How many calls a worker runs or waits on at once, at most. A call that
/// runs in place counts twice, once for its caller, which waits on it, and
/// once for itself.
pub(crate) const BUDGET: usize = 1024;

/// A worker's budget of calls.
#[derive(Debug, Default)]
pub(crate) struct Budget(Arc<Counts>);

#[derive(Debug, Default)]
struct Counts {
    /// The permits taken now.
    used: AtomicUsize,
    /// The most permits taken at once since the worker started.
    peak: AtomicUsize,
    /// The calls refused since the worker started.
    refusals: AtomicU64,
}

/// One call's share of the budget. Dropping it gives the share back.
#[derive(Debug)]
pub(crate) struct Permit(Arc<Counts>);

impl Drop for Permit {
    fn drop(&mut self) {
        self.0.used.fetch_sub(1, Ordering::AcqRel);
    }
}

impl Budget {
    /// A permit for one call, or `None` if the worker runs or waits on
    /// [`BUDGET`] calls already.
    pub(crate) fn take(&self) -> Option<Permit> {
        let counts = &self.0;
        let mut used = counts.used.load(Ordering::Acquire);
        loop {
            if used >= BUDGET {
                return None;
            }
            match counts.used.compare_exchange_weak(
                used,
                used + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(now) => used = now,
            }
        }
        counts.peak.fetch_max(used + 1, Ordering::AcqRel);
        Some(Permit(counts.clone()))
    }

    /// Counts a call refused because no permit, slot or place in the queue
    /// was left.
    pub(crate) fn count_refusal(&self) {
        self.0.refusals.fetch_add(1, Ordering::Relaxed);
    }

    /// The permits taken now.
    #[cfg(test)]
    pub(crate) fn used(&self) -> usize {
        self.0.used.load(Ordering::Acquire)
    }

    /// The most permits taken at once since the worker started.
    #[cfg(test)]
    pub(crate) fn peak(&self) -> usize {
        self.0.peak.load(Ordering::Acquire)
    }

    /// The calls refused since the worker started.
    #[cfg(test)]
    pub(crate) fn refusals(&self) -> u64 {
        self.0.refusals.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_budget_gives_as_many_permits_as_it_has_and_takes_them_back() {
        let budget = Budget::default();
        let permits: Vec<Permit> = std::iter::from_fn(|| budget.take()).collect();
        assert_eq!(permits.len(), BUDGET);
        assert!(budget.take().is_none());
        drop(permits);
        assert_eq!(budget.used(), 0);
        assert_eq!(budget.peak(), BUDGET);
        assert!(budget.take().is_some());
    }
}
