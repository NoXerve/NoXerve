//! Starts that hold stored membership of their group, and resume it
//! (protocol.md, section 2.5). A member that comes back with its data
//! directory holds it; one that comes back without, or whose line of starts
//! a later start passed, does not; a worker that enters the group holds it
//! from then on. The laws: such a start never fails, nor does one whose
//! addresses lead to it while it may still resume ([`World::fails`]); where
//! every worker's addresses lead to every other, no worker resumes or
//! founds a group while another is in one, so that two starts of one group
//! never each resume, nor one resume and another found apart
//! ([`World::starts_group`]); and where no event is left, the first start
//! that holds the group's state among those it reaches has resumed, if a
//! start it reaches reaches it too ([`World::resumes_where_it_can`]).

use super::*;

impl World {
    /// Whether worker `i` joins, and its data directory holds stored
    /// membership of the group.
    pub(super) fn holds_state(&self, i: usize) -> bool {
        self.stored[i] && matches!(self.workers[i], Worker::Joining(_))
    }

    /// Worker `i` resumes or founds a group, as `does` says: with no
    /// admission in hand and no request of a start before it open, while no
    /// member can still admit it, nor the start that admitted it is there;
    /// and, where every worker's addresses lead to every other, while no
    /// other worker is a member, or admitted by one.
    pub(super) fn starts_group(&self, s: &Setting, i: usize, does: &str) -> Result<(), String> {
        self.in_hand(i, does)?;
        self.unawaited(i, does)?;
        let others = self.admitters(s, i, false);
        if let Some(m) = self.in_a_group(&others) {
            return Err(format!("{i} {does}, and {m} can still admit it"));
        }
        self.abandons(s, i, does)?;
        // A worker admitted by a start that is no member is in no group.
        let in_group = |j: usize| match self.workers[j] {
            Worker::Member => true,
            Worker::Admitted(_, through) => self.workers[through] == Worker::Member,
            _ => false,
        };
        let apart = (0..self.workers.len()).find(|&j| j != i && in_group(j));
        match apart {
            Some(j) if s.one => Err(format!("{i} {does} apart from {j}, which is in a group")),
            _ => Ok(()),
        }
    }

    /// Worker `i` fails: it holds no stored membership of the group, and
    /// none of `others`, the workers its addresses lead to, joins holding
    /// it and has not given way to another such start.
    pub(super) fn fails(&self, i: usize, others: &BTreeSet<usize>) -> Result<(), String> {
        if self.stored[i] {
            return Err(format!("{i} fails, and holds its group's state"));
        }
        let claims = |j: usize| match &self.workers[j] {
            Worker::Joining(join) => self.stored[j] && join.yields.is_none(),
            _ => false,
        };
        match others.iter().copied().find(|&j| j != i && claims(j)) {
            Some(j) => Err(format!("{i} fails, and {j} holds its group's state")),
            None => Ok(()),
        }
    }

    /// Where no event is left: a joining worker that holds stored
    /// membership of the group, and is the first that does among the
    /// workers it reaches, waits only if no joining worker it reaches
    /// reaches it too. With such a worker its set is closed, and that
    /// worker depends on it, so it resumes. Not while a worker it reaches
    /// is in limbo, or keeps an address only an answer settles: then its
    /// set is not closed.
    pub(super) fn resumes_where_it_can(&self, s: &Setting) -> Result<(), String> {
        for j in (0..self.workers.len()).filter(|&j| self.holds_state(j)) {
            let reach = self.admitters(s, j, true);
            let first = reach.iter().all(|&k| k >= j || !self.holds_state(k));
            let open = reach.iter().any(|&k| match &self.workers[k] {
                Worker::Joining(join) => join.keeps(),
                _ => true,
            });
            if !first || open {
                continue;
            }
            let depends = |i: usize| i != j && self.admitters(s, i, true).contains(&j);
            if let Some(i) = reach.iter().copied().find(|&i| depends(i)) {
                return Err(format!(
                    "{j} holds its group's state, and waits for ever with {i}, which depends on it"
                ));
            }
        }
        Ok(())
    }
}

/// The case of protocol.md, section 2.5. Worker 1, which holds no state,
/// joins through member 0, which admits it and may crash before 1 is in
/// the group, and comes back through 1 alone, with its data directory or
/// without it, set to fail, to wait or to found. 1 is set to fail, to wait
/// or to found, and may crash `crashes` times, at any point, and start
/// again; so may 0, once it joins again.
fn the_admitter_comes_back(rule: Rule, crashes: u32) -> Vec<Setting> {
    let mut settings = Vec::new();
    for joins in [FAIL, WAIT, FOUND] {
        for rising in [FAIL, WAIT, FOUND] {
            for amnesia in [false, true] {
                settings.push(Setting {
                    addresses: vec![BTreeSet::from([1]), BTreeSet::from([0])],
                    cut: BTreeSet::new(),
                    founding: vec![MEMBER, joins],
                    rule,
                    attempts: 1,
                    crashes,
                    raises: 0,
                    falls: 1,
                    lates: 0,
                    limbo: true,
                    rising,
                    amnesia,
                    frames: false,
                    losses: 0,
                    downs: 0,
                    one: true,
                });
            }
        }
    }
    settings
}

/// Members 0 and 1, each with the other's address, both crash and come
/// back, with their data directories or both without, set to fail, to wait
/// or to found; with `joiner`, worker 2, set to fail, joins through both,
/// and they come back through it as well.
fn two_hold_the_state(rule: Rule, joiner: bool) -> Vec<Setting> {
    let mut settings = Vec::new();
    for rising in [FAIL, WAIT, FOUND] {
        for amnesia in [false, true] {
            let (mut addresses, mut founding) = (
                vec![BTreeSet::from([1]), BTreeSet::from([0])],
                vec![MEMBER, MEMBER],
            );
            if joiner {
                addresses = vec![
                    BTreeSet::from([1, 2]),
                    BTreeSet::from([0, 2]),
                    BTreeSet::from([0, 1]),
                ];
                founding.push(FAIL);
            }
            settings.push(Setting {
                addresses,
                cut: BTreeSet::new(),
                founding,
                rule,
                attempts: 1,
                crashes: 0,
                raises: 0,
                falls: 2,
                lates: 0,
                limbo: true,
                rising,
                amnesia,
                frames: false,
                losses: 0,
                downs: 0,
                one: true,
            });
        }
    }
    settings
}

/// Over every order of events: a start that holds its group's state, and
/// whose admitted worker waits for it in limbo, resumes the group, so that
/// without a crash the two end in one group under every setting; one that
/// lost its data directory does as its setting says, as before. A crash
/// and a restart of either, at any point, start no second group, and of
/// two members that come back with their state, at most one resumes, the
/// other joins it. With a joining worker between them, the sweeps of
/// protocol.yml.
#[test]
fn a_start_that_holds_its_groups_state_resumes_it_and_nobody_starts_a_second() {
    for crashes in [0, 1] {
        let label = format!("the admitter comes back, {crashes} crashes");
        holds(&run(
            &the_admitter_comes_back(Rule::Closed, crashes),
            &label,
        ));
    }
    holds(&run(
        &two_hold_the_state(Rule::Closed, false),
        "two hold the state",
    ));
    if full() {
        holds(&run(
            &two_hold_the_state(Rule::Closed, true),
            "two hold the state, and a worker joins through both",
        ));
    }
}

/// The planted rule: a start that holds its group's state and does as its
/// setting says, as one without, fails with it, or waits for ever with the
/// worker in limbo that waits for it; set to fail, that worker fails.
#[test]
fn a_start_that_holds_its_groups_state_and_does_not_resume_is_found() {
    let swept = run(&the_admitter_comes_back(Rule::Unresumed, 0), "Unresumed");
    let found = |e: &String| e.contains("holds its group's state");
    assert!(
        swept.broken.iter().any(|(_, e)| found(e)),
        "{:?}",
        swept.broken.first()
    );
}
