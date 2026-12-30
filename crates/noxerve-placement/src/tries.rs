//! The attempts of one call, as its caller keeps them, with the workers it
//! tried, the attempts that count, and what they say of its outcome.
//! Every caller keeps them so, NoXerve's routed calls, its calls through
//! relays and to other services, and the models of the protocol checks.
//!
//! An attempt that never went out, as no link to its worker opened, ran
//! nothing, and neither did one that its worker refused before it
//! started. So neither counts as an attempt that may have run, and the
//! call goes on after it whatever the callee's law. A worker tried is
//! never tried again, and a call chooses [`PICKS`] workers at most, those
//! that refused it or took nothing among them ([`Attempts::goes_on`]).
//!
//! An attempt that went out may run until it ends, and one that gave no
//! answer may have run. While either is so, the call's outcome is not
//! known. A later failure that says only that a worker ran nothing of the
//! call, a refusal, a function or worker not found, a call the caller may
//! not make, or one that does not fit its function or the link it came
//! on, says nothing of such an attempt. So the call fails as
//! not known instead ([`Tried::answer`]).

use crate::WorkerId;

/// The most workers one call chooses, with those that refused it and
/// those to which no link opened.
pub const PICKS: usize = 6;

/// What the end of one attempt says of the call's outcome.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Said {
    /// An answer of the function, its result or its failure, or a failure
    /// that would be the same anywhere.
    Answer,
    /// No answer came after the attempt went out, so it may or may not
    /// have run.
    Unknown,
    /// The worker refused it before it started. Nothing of it ran there,
    /// and another worker may take it.
    Refused,
    /// The worker ran nothing of it, and no other would either, as when
    /// the function is not found or the caller may not call it.
    Nothing,
    /// It never went out, as no link to its worker opened.
    Unsent,
}

impl Said {
    /// Whether the attempt surely ran nothing of the call.
    pub fn ran_nothing(self) -> bool {
        matches!(self, Said::Refused | Said::Nothing | Said::Unsent)
    }

    /// What a failure says that a run met and passed up as its own. A
    /// refusal there is no longer definite, as the run may have changed
    /// something before it, and its outcome is not known.
    pub fn of_run(self) -> Said {
        match self {
            Said::Refused => Said::Unknown,
            said => said,
        }
    }
}

/// Which workers one call tried, and how many of its attempts count. A
/// worker is named by `W`, its worker id or, for a caller that knows only
/// addresses, its address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attempts<W = WorkerId> {
    tried: Vec<W>,
    /// The attempts that may have run, all but those that did not go out
    /// or that were refused.
    counted: usize,
}

impl<W> Default for Attempts<W> {
    fn default() -> Self {
        Attempts {
            tried: Vec::new(),
            counted: 0,
        }
    }
}

impl<W: PartialEq> Attempts<W> {
    /// An attempt goes to `worker`.
    pub fn send(&mut self, worker: W) {
        self.tried.push(worker);
        self.counted += 1;
    }

    /// An attempt ended, as `said` says. One that did not go out, or that
    /// its worker refused, counts as none.
    pub fn ended(&mut self, said: Said) {
        if matches!(said, Said::Unsent | Said::Refused) {
            self.counted -= 1;
        }
    }

    /// The workers tried, in order, refused or not. None is tried again.
    pub fn tried(&self) -> &[W] {
        &self.tried
    }

    /// Whether `worker` was tried.
    pub fn has_tried(&self, worker: &W) -> bool {
        self.tried.contains(worker)
    }

    /// The attempts that count, those that went out and were not refused,
    /// with those still under way.
    pub fn counted(&self) -> usize {
        self.counted
    }

    /// Whether the call goes on to another worker once its last attempt
    /// ended as `said`, for a function that may run again if `may_repeat`,
    /// with `tries` attempts that count at most. One that ran nothing goes
    /// on whatever the law, and one whose outcome is not known only if the
    /// function may repeat. None goes on past [`PICKS`] workers.
    pub fn goes_on(&self, said: Said, may_repeat: bool, tries: usize) -> bool {
        let on = match said {
            Said::Refused | Said::Unsent => true,
            Said::Unknown => may_repeat,
            Said::Answer | Said::Nothing => false,
        };
        on && self.counted < tries && self.tried.len() < PICKS
    }
}

/// What the attempts of one call say of its outcome, beside the answer of
/// its last one, with its workers named by `W` as in [`Attempts`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tried<F, W = WorkerId> {
    /// The failure of the last attempt that went out and gave no answer.
    unknown: Option<F>,
    /// The attempts under way, by worker, each with the failure it gives
    /// the call if the call ends while it may still run.
    open: Vec<(W, F)>,
}

impl<F, W> Default for Tried<F, W> {
    fn default() -> Self {
        Tried {
            unknown: None,
            open: Vec::new(),
        }
    }
}

impl<F: Clone, W: PartialEq> Tried<F, W> {
    /// An attempt went out to `worker`. Until it ends, the call's outcome
    /// is not known, as `open` says.
    pub fn sent(&mut self, worker: W, open: F) {
        self.open.push((worker, open));
    }

    /// The attempt at `worker` ended, as `said` says, with `failure` if it
    /// failed.
    pub fn ended(&mut self, worker: W, said: Said, failure: Option<&F>) {
        if let Some(at) = self.open.iter().position(|(w, _)| *w == worker) {
            self.open.remove(at);
        }
        if said == Said::Unknown
            && let Some(f) = failure
        {
            self.unknown = Some(f.clone());
        }
    }

    /// Whether an attempt may have run, as it gave no answer or is still
    /// under way, so that the call's outcome is not known.
    pub fn is_unknown(&self) -> bool {
        self.unknown.is_some() || !self.open.is_empty()
    }

    /// The call's answer, when its last attempt gave `last`, as `said`
    /// says. A failure that says a worker ran nothing is the call's only
    /// if no other attempt may have run.
    pub fn answer<T>(&self, last: Result<T, F>, said: Said) -> Result<T, F> {
        let open = || self.open.first().map(|(_, f)| f);
        let unknown = self.unknown.as_ref().or_else(open);
        match (last, unknown) {
            (Err(_), Some(unknown)) if said.ran_nothing() => Err(unknown.clone()),
            (last, _) => last,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attempts_that_ran_nothing_count_as_none() {
        let mut a = Attempts::<WorkerId>::default();
        for w in [4, 2, 3] {
            a.send(w);
        }
        a.ended(Said::Refused);
        a.ended(Said::Unsent);
        a.ended(Said::Unknown);
        assert_eq!(a.tried(), [4, 2, 3]);
        assert!(a.has_tried(&2) && !a.has_tried(&1));
        assert_eq!(a.counted(), 1);
    }

    /// A refusal goes on whatever the law, an unknown outcome only if the
    /// function may repeat, and nothing goes on past the attempts that
    /// count or past [`PICKS`] workers, refused ones among them.
    #[test]
    fn a_call_goes_on_by_its_law_and_its_bounds() {
        let mut a = Attempts::default();
        a.send(1);
        a.ended(Said::Refused);
        assert!(a.goes_on(Said::Refused, false, 1));
        assert!(!a.goes_on(Said::Unknown, false, 1));
        assert!(a.goes_on(Said::Unknown, true, 3));
        assert!(!a.goes_on(Said::Nothing, true, 3) && !a.goes_on(Said::Answer, true, 3));
        for w in 2..=3 {
            a.send(w);
        }
        assert!(!a.goes_on(Said::Unknown, true, 2), "two count");
        for w in 4..=PICKS as WorkerId {
            a.send(w);
            a.ended(Said::Refused);
        }
        assert!(!a.goes_on(Said::Refused, true, 3), "{PICKS} chosen");
        assert_eq!(Said::Refused.of_run(), Said::Unknown);
        assert_eq!(Said::Nothing.of_run(), Said::Nothing);
    }

    #[test]
    fn after_an_unknown_attempt_no_failure_that_ran_nothing_is_the_calls() {
        let mut t = Tried::<&str>::default();
        t.sent(1, "open");
        t.ended(1, Said::Refused, Some(&"refused"));
        t.ended(2, Said::Unsent, Some(&"no link"));
        assert!(!t.is_unknown());
        assert_eq!(
            t.answer::<()>(Err("refused"), Said::Refused),
            Err("refused")
        );
        t.sent(3, "open");
        t.ended(3, Said::Unknown, Some(&"unavailable"));
        assert!(t.is_unknown());
        for said in [Said::Refused, Said::Nothing, Said::Unsent] {
            assert_eq!(t.answer::<()>(Err("definite"), said), Err("unavailable"));
        }
        assert_eq!(t.answer::<()>(Err("failed"), Said::Answer), Err("failed"));
        assert_eq!(
            t.answer::<()>(Err("timeout"), Said::Unknown),
            Err("timeout")
        );
        assert_eq!(t.answer(Ok(7), Said::Answer), Ok(7));
    }

    /// The call moved on from worker 1, in doubt, whose attempt is still
    /// under way, and worker 2 has no such function. Worker 1 may still
    /// run the call, so the call's outcome is not known.
    #[test]
    fn an_attempt_still_under_way_makes_the_outcome_unknown() {
        let mut t = Tried::<&str>::default();
        t.sent(1, "worker 1 may still run it");
        t.sent(2, "worker 2 may still run it");
        t.ended(2, Said::Nothing, Some(&"not found"));
        assert!(t.is_unknown());
        let answer = t.answer::<()>(Err("not found"), Said::Nothing);
        assert_eq!(answer, Err("worker 1 may still run it"));
        t.ended(1, Said::Answer, None);
        assert!(!t.is_unknown());
    }
}
