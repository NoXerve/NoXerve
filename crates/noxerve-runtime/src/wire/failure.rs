//! What a failure says of whether its call ran.

use super::{Failure, FailureKind};
use noxerve_placement::tries::Said;

impl Failure {
    /// A worker's refusal to start a call, for the reason `why`. The call
    /// never ran there, and nothing changed. Another worker may run it,
    /// whatever the callee's law.
    pub(crate) fn refused(why: impl std::fmt::Display) -> Self {
        Failure {
            kind: FailureKind::Refused,
            message: why.to_string(),
            settled: false,
            local: None,
        }
    }

    /// Whether the call may or may not have run, as when no answer came,
    /// or it came too late. A refusal, as every other failure, is definite.
    pub fn is_unknown(&self) -> bool {
        matches!(self.kind, FailureKind::Unavailable | FailureKind::Timeout)
    }

    /// What the failure says of its call's outcome, as an attempt's end
    /// ([`Said`]).
    pub(crate) fn said(&self) -> Said {
        match self.kind {
            FailureKind::Unavailable | FailureKind::Timeout => Said::Unknown,
            FailureKind::Refused => Said::Refused,
            FailureKind::NotFound | FailureKind::Denied | FailureKind::Invalid => Said::Nothing,
            FailureKind::Failed => Said::Answer,
        }
    }

    /// The failure as the caller of a run gets it, when the run gave it.
    /// A run that met a refusal and passed it up has run, and may have
    /// changed something before, so the refusal becomes `unavailable`, an
    /// outcome not known. Only a worker's own refusal, before the run
    /// starts, is `refused`. Every other failure passes as it is.
    pub(crate) fn of_run(self) -> Self {
        self.past_start("the run passed up a refusal")
    }

    /// The failure of a call once something of it may have run, here or
    /// on another worker, as `why` says. What it says then is what a run
    /// that passed it up says ([`Said::of_run`]). A refusal there is no
    /// longer definite, so it becomes `unavailable`, an outcome not known.
    /// Every other failure passes as it is.
    pub(crate) fn past_start(self, why: &str) -> Self {
        match self.said().of_run() {
            Said::Unknown if !self.is_unknown() => Failure::new(
                FailureKind::Unavailable,
                format!("{why} ({})", self.message),
            ),
            _ => self,
        }
    }
}
