//! Workers that a member refuses since it knows a later start of them: they
//! go on as a start after that one, in the middle of their join. Whoever
//! waits for them then goes by that start alone ([`World::agree`]).

use super::*;

impl World {
    /// Both ends of a link with nothing on its way go by the start that the
    /// worker asked is now, and by the same reports; that only if the frames
    /// are kept apart, as each end forgets some after each frame.
    pub(super) fn agree(&self, s: &Setting) -> Result<(), String> {
        for (&(i, j), link) in &self.links {
            let (Worker::Joining(asks), Worker::Joining(asked) | Worker::Admitted(asked)) =
                (&self.workers[i], &self.workers[j])
            else {
                continue;
            };
            if !matches!(link, Link::Open(frames) if frames.is_empty()) {
                continue;
            }
            let At::Waiting(start, has) = &asks.addresses[s.place(i, j)].at else {
                return Err(format!("{i} does not wait for {j}, which keeps its link"));
            };
            let same = !s.frames || Some(has) == asked.askers.get(&(i as u64));
            if *start != asked.config.me || !same {
                return Err(format!("{i} goes by {has:?} of {start:?}, {j} by others"));
            }
        }
        Ok(())
    }
}

/// A member refuses a joining worker as an earlier start, at any point, up
/// to twice: the workers still found at most one group, and no admission is
/// for the start before.
#[test]
fn a_worker_that_goes_on_as_a_later_start_breaks_no_law() {
    for founding in [
        [FOUND, WAIT, MEMBER],
        [FOUND, FAIL, MEMBER],
        [FOUND, FOUND, MEMBER],
        [FAIL, FAIL, MEMBER],
        [WAIT, MEMBER, MEMBER],
    ] {
        holds(&sweep(&founding, 2, true, (0, 2), Rule::Closed, false));
    }
    holds(&sweep(
        &[FOUND, WAIT, MEMBER],
        2,
        false,
        (1, 1),
        Rule::Closed,
        false,
    ));
}

/// The planted rule: a worker that goes on as a later start without asking
/// again as that start is admitted as the one it was, or joins while what
/// it asked as the one it was may still name a later start.
#[test]
fn a_worker_that_does_not_ask_again_as_the_later_start_is_found() {
    let founding = [FOUND, WAIT, WAIT, MEMBER];
    let swept = sweep(&founding, 3, false, (0, 1), Rule::Unasked, true);
    let (_, broken) = swept.broken.first().expect("a broken law");
    let found = ["admits the start", "may name a later start"];
    assert!(found.iter().any(|f| broken.contains(f)), "{broken}");
}

/// The planted rule: a worker that goes on as a later start and takes an
/// admission while a request made as the start before is still open, whose
/// answer may name a later start still.
#[test]
fn a_worker_that_does_not_wait_for_its_earlier_requests_is_found() {
    let founding = [FOUND, WAIT, WAIT, MEMBER];
    let swept = sweep(&founding, 3, false, (0, 1), Rule::Unwaited, true);
    let (_, broken) = swept.broken.first().expect("a broken law");
    assert!(broken.contains("may name a later start"), "{broken}");
}
