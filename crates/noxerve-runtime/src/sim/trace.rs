//! The trace of a run's steps, for comparing two runs. It holds every step
//! of a run up to a bound, [`BOUND`] unless the world says otherwise. A run
//! whose test has not ended when its trace reaches the bound fails there,
//! with the last [`SHOWN`] steps, so that a test that waits for what never
//! comes fails on this check rather than fill its runner's memory. It never
//! passes so, and a run that ends within the bound keeps its whole trace.

use std::fmt::Write;
use std::time::Duration;

use super::{Step, World};

/// The most steps a run takes while its test goes on, some 16.8 million,
/// about half a GiB of trace. The longest test, an idle hold among 30
/// workers for ten minutes, takes about 3.9 million.
pub(super) const BOUND: usize = 1 << 24;

/// How many of its last steps a run that reached the bound shows.
const SHOWN: usize = 64;

pub(super) struct Trace {
    steps: Vec<Step>,
    bound: usize,
}

impl Default for Trace {
    fn default() -> Self {
        Self {
            steps: Vec::new(),
            bound: BOUND,
        }
    }
}

impl Trace {
    pub(super) fn push(&mut self, step: Step) {
        self.steps.push(step);
    }

    pub(super) fn steps(&self) -> Vec<Step> {
        self.steps.clone()
    }

    /// What a run whose trace reached its bound at `now` fails with.
    pub(super) fn full(&self, now: Duration) -> Option<String> {
        let n = self.steps.len();
        if n < self.bound {
            return None;
        }
        let mut told = format!(
            "the test has not ended after {n} steps, at {now:?} of logical time, \
             and a run's trace holds {} steps at most; its last {SHOWN} steps follow\n",
            self.bound
        );
        for step in &self.steps[n.saturating_sub(SHOWN)..] {
            let _ = writeln!(told, "{step:?}");
        }
        Some(told)
    }
}

impl World {
    /// A run of this world fails once its trace holds `steps` steps, in
    /// place of [`BOUND`].
    pub(crate) fn trace_at_most(&self, steps: usize) {
        self.lock().steps.bound = steps;
    }
}

#[cfg(test)]
mod tests {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::task::Poll;

    use super::*;

    #[test]
    fn a_run_whose_test_goes_on_fails_at_the_bound_of_its_trace() {
        let world = World::new(1);
        world.trace_at_most(1_000);
        // Twice the bound of steps, and then the test would end.
        let mut left = 2_000;
        let test = std::future::poll_fn(move |cx| {
            left -= 1;
            if left == 0 {
                return Poll::Ready(());
            }
            cx.waker().wake_by_ref();
            Poll::Pending
        });
        let failed = catch_unwind(AssertUnwindSafe(|| world.run(test)));
        let failed = failed.expect_err("a run past the bound of its trace fails");
        let told = failed
            .downcast_ref::<String>()
            .expect("what it failed with");
        assert!(
            told.starts_with("the test has not ended after 1000 steps"),
            "{told}"
        );
        let shown = told
            .lines()
            .skip(1)
            .filter(|l| l.starts_with("Ran("))
            .count();
        assert_eq!(shown, SHOWN, "{told}");
    }
}
