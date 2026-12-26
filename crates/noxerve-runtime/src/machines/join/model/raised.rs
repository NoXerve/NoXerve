//! Workers that a member refuses since it knows a later start of them: they
//! go on as a start after that one, in the middle of their join. Whoever
//! waits for them then goes by that start alone ([`World::agree`]). No
//! worker joins as a start that a member asked before a raise, whose answer
//! is on its way, knows to be passed ([`World::unpassed`]). None fails or
//! founds with an admission in hand ([`World::in_hand`]), nor while a
//! request it made before a raise is open ([`World::unawaited`]).

use super::*;

impl World {
    /// Member `j`, which knows the start `known` of worker `i`, at or past
    /// the one that asked it, refuses it. If that start passes the one `i`
    /// is now, `i` goes on as the next; otherwise the refusal is of a start
    /// that `i` passed already.
    pub(super) fn refuse(
        &mut self,
        s: &Setting,
        i: usize,
        j: usize,
        known: u64,
    ) -> Result<(), String> {
        let at = s.place(i, j);
        self.answered(i, at);
        if known < self.incarnations[i] {
            return self.input(s, i, Input::Refused { at, denied: false });
        }
        self.incarnations[i] = known + 1;
        // Its line of starts was passed: what it stored is set aside.
        self.stored[i] = None;
        self.held.retain(|&(w, _), _| w != i);
        let incarnation = known + 1;
        self.input(
            s,
            i,
            Input::Raised {
                at: Some(at),
                incarnation,
            },
        )
    }

    /// Worker `i` joins: no member that a start before this one asked,
    /// and whose answer is on its way, knows a start that passes the one it
    /// is, or the same. (A member asked by this start may come to know a
    /// later one at any time, also after the join.)
    pub(super) fn unpassed(&self, s: &Setting, i: usize) -> Result<(), String> {
        let now = self.incarnations[i];
        for (&(from, m), link) in &self.links {
            let known = self.known.get(&(m, i)).copied().unwrap_or_default();
            if from == i
                && self.askers[&(i, m)] < now
                && *link == Link::Asked
                && self.workers[m] == Worker::Member
                && s.can_reach(i, m)
                && known >= now
            {
                return Err(format!(
                    "{i} joins as {now}, and {m}, whose answer is on its way, knows {known}"
                ));
            }
        }
        Ok(())
    }

    /// Worker `i` fails or founds, as `does` says: it has no admission of
    /// the start it is in hand.
    pub(super) fn in_hand(&self, i: usize, does: &str) -> Result<(), String> {
        match self.held.range((i, 0)..(i + 1, 0)).next() {
            Some(((_, j), _)) => Err(format!("{i} {does} with an admission of {j} in hand")),
            None => Ok(()),
        }
    }

    /// Worker `i` fails or founds, as `does` says: no request that a start
    /// before the one it is made is still open. Its answer may admit it.
    pub(super) fn unawaited(&self, i: usize, does: &str) -> Result<(), String> {
        let now = self.incarnations[i];
        for (&(from, m), link) in &self.links {
            let asked = self.askers[&(from, m)];
            if from == i && *link == Link::Asked && asked < now {
                return Err(format!(
                    "{i} {does} as {now} while the request of its start {asked} to {m} is open"
                ));
            }
        }
        Ok(())
    }

    /// Both ends of a link with nothing on its way go by the start that the
    /// worker asked is now, and by the same reports; that only if the frames
    /// are kept apart, as each end forgets some after each frame.
    pub(super) fn agree(&self, s: &Setting) -> Result<(), String> {
        for (&(i, j), link) in &self.links {
            let (Worker::Joining(asks), Worker::Joining(asked) | Worker::Admitted(asked, ..)) =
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

/// A worker asks three members, each of which may crash and come back,
/// come to know a later start of it, one or two past the one that asked,
/// or answer late: the settings it joins in.
fn members_that_crash(founding: Option<Founding>, rule: Rule) -> Vec<Setting> {
    let setting = |attempts, lates| Setting {
        addresses: vec![
            BTreeSet::from([1, 2, 3]),
            BTreeSet::new(),
            BTreeSet::new(),
            BTreeSet::new(),
        ],
        cut: BTreeSet::new(),
        founding: vec![founding, MEMBER, MEMBER, MEMBER],
        rule,
        attempts,
        crashes: 0,
        raises: 1,
        falls: 3,
        lates,
        limbo: false,
        rising: None,
        amnesia: false,
        frames: false,
        losses: 0,
        downs: 0,
        one: false,
        remembered: Vec::new(),
        lost: None,
        recorded: Vec::new(),
        bound: None,
        whole: false,
    };
    let mut settings = vec![setting(1, 0)];
    if full() {
        settings.extend([setting(1, 1), setting(2, 0), setting(2, 1)]);
    }
    settings
}

/// Members that crash, know later starts, or are late: no worker joins as
/// a start that a member whose answer is on its way knows to be passed,
/// and none fails or founds with an admission in hand.
#[test]
fn a_worker_whose_members_crash_ends_with_what_it_holds() {
    for founding in [FAIL, FOUND] {
        let label = format!("{founding:?} and three members that crash");
        holds(&run(&members_that_crash(founding, Rule::Closed), &label));
    }
}

/// The planted rule: a worker that counts an address that the start before
/// asked as settled, while it waits for its answer, fails with that request
/// open, or with an admission in hand that waits for it.
#[test]
fn a_worker_that_counts_an_open_earlier_request_as_settled_is_found() {
    let swept = run(&members_that_crash(FAIL, Rule::Unawaited), "Unawaited");
    let (_, broken) = swept.broken.first().expect("a broken law");
    let found = ["while the request of its start", "fails with an admission"];
    assert!(found.iter().any(|f| broken.contains(f)), "{broken}");
}

/// The planted rule: a worker that goes on as a later start without asking
/// again as that start is admitted as the one it was, or joins or founds
/// while what it asked as the one it was may still name a later start.
#[test]
fn a_worker_that_does_not_ask_again_as_the_later_start_is_found() {
    let founding = [FOUND, WAIT, WAIT, MEMBER];
    let swept = sweep(&founding, 3, false, (0, 1), Rule::Unasked, true);
    let (_, broken) = swept.broken.first().expect("a broken law");
    let found = [
        "admits the start",
        "whose answer is on its way",
        "while the request",
    ];
    assert!(found.iter().any(|f| broken.contains(f)), "{broken}");
}

/// The planted rule: a worker that goes on as a later start and takes an
/// admission while a request made as the start before is still open, whose
/// answer names a later start still: one member knows the start after the
/// one that asked, another the start after that.
#[test]
fn a_worker_that_does_not_wait_for_its_earlier_requests_is_found() {
    let founding = [FOUND, MEMBER, MEMBER];
    let swept = sweep(&founding, 2, false, (0, 2), Rule::Unwaited, true);
    let (_, broken) = swept.broken.first().expect("a broken law");
    assert!(broken.contains("whose answer is on its way"), "{broken}");
}
