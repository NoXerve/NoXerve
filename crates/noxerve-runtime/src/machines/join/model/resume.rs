//! Starts that hold stored membership of their group, and resume it
//! (protocol.md, section 2.5). A member that comes back with its data
//! directory holds it; one that comes back without, or whose line of starts
//! a later start passed, does not; a worker that enters the group holds it
//! from then on. A record holds the members of the group, whose addresses
//! its start's census asks: by default those it is given, and in some
//! sweeps others, some missing members the others' hold.
//!
//! The laws: such a start never fails, nor does one whose addresses lead
//! to it while it may still resume ([`World::fails`]); where every
//! worker's addresses lead to every other, no worker resumes or founds a
//! group while another is in one, so that two starts of one group never
//! each resume, nor one resume and another found apart
//! ([`World::starts_group`]); and where no event is left, the first start
//! that holds the group's state among those it reaches, by rank, has
//! resumed, if a start it reaches reaches it too
//! ([`World::resumes_where_it_can`]).

use super::*;

impl World {
    /// Whether worker `i` joins, and its data directory holds stored
    /// membership of the group.
    pub(super) fn holds_state(&self, i: usize) -> bool {
        self.stored[i].is_some() && matches!(self.workers[i], Worker::Joining(_))
    }

    /// Worker `i` is in the group: every member writes its record of the
    /// group again, with the entries so far, so that the record of one that
    /// saw more of the group is the more recent.
    pub(super) fn entered(&mut self, i: usize) {
        self.entries += 1;
        for w in 0..self.workers.len() {
            if w == i || self.workers[w] == Worker::Member {
                self.stored[w] = Some(self.entries);
            }
        }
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
        if self.stored[i].is_some() {
            return Err(format!("{i} fails, and holds its group's state"));
        }
        // One that follows another waits for it, as one that gave way.
        let claims = |j: usize| match &self.workers[j] {
            Worker::Joining(join) => {
                self.stored[j].is_some() && join.yields.is_none() && !join.follows()
            }
            _ => false,
        };
        match others.iter().copied().find(|&j| j != i && claims(j)) {
            Some(j) => Err(format!("{i} fails, and {j} holds its group's state")),
            None => Ok(()),
        }
    }

    /// Where no event is left: a joining worker that holds stored
    /// membership of the group, and is the first that does among the
    /// workers it reaches, by rank ([`resume_rank`], then worker id), waits
    /// only if no joining worker it reaches reaches it too. With
    /// such a worker its set is closed, and that worker depends on it, so
    /// it resumes. Not while a worker it reaches is in limbo or in a group,
    /// or keeps an address only an answer settles: then its set is not
    /// closed.
    pub(super) fn resumes_where_it_can(&self, s: &Setting) -> Result<(), String> {
        let rank = |k: usize| (resume_rank(SEED, k as u64), k);
        for j in (0..self.workers.len()).filter(|&j| self.holds_state(j)) {
            let reach = self.admitters(s, j, true);
            let first = reach
                .iter()
                .all(|&k| !self.holds_state(k) || rank(k) >= rank(j));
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

/// A setting of `founding` over `addresses`, with members that crash
/// `falls` times and come back set to `rising`, with their state unless
/// `amnesia`, and every other field at its quiet value.
fn setting(
    addresses: Vec<BTreeSet<usize>>,
    founding: Vec<Option<Founding>>,
    (falls, rising, amnesia): (u32, Option<Founding>, bool),
    rule: Rule,
) -> Setting {
    Setting {
        addresses,
        cut: BTreeSet::new(),
        founding,
        rule,
        attempts: 1,
        crashes: 0,
        raises: 0,
        falls,
        lates: 0,
        limbo: true,
        rising,
        amnesia,
        frames: false,
        losses: 0,
        downs: 0,
        one: true,
        remembered: Vec::new(),
        lost: None,
        recorded: Vec::new(),
        whole: false,
    }
}

/// The case of protocol.md, section 2.5. Worker 1, which holds no state,
/// joins through member 0, which admits it and may crash before 1 is in
/// the group, and comes back through 1 alone, with its data directory or
/// without it, set to fail, to wait or to found. 1 is set to fail, to wait
/// or to found, and may crash `crashes` times, at any point, and start
/// again; so may 0, once it joins again. A member that 1 asks may know a
/// later start of it `raises` times: 1 then passes its line of starts.
fn the_admitter_comes_back(rule: Rule, crashes: u32, raises: u32) -> Vec<Setting> {
    let mut settings = Vec::new();
    for joins in [FAIL, WAIT, FOUND] {
        for rising in [FAIL, WAIT, FOUND] {
            for amnesia in [false, true] {
                settings.push(Setting {
                    crashes,
                    raises,
                    ..setting(
                        vec![BTreeSet::from([1]), BTreeSet::from([0])],
                        vec![MEMBER, joins],
                        (1, rising, amnesia),
                        rule,
                    )
                });
            }
        }
    }
    settings
}

/// The case of protocol.md, section 2.5, with member 2 alive: 0's own
/// addresses lead only to the worker in limbo, and its record holds 2's
/// address too, which it asks once that worker cannot admit it. Any one of
/// the members may crash and come back. Worker 1 knows only 0's address,
/// so it is not set to found: it would found apart from 2 by its setting.
fn a_member_lives_on(rule: Rule) -> Vec<Setting> {
    let mut settings = Vec::new();
    for joins in [FAIL, WAIT] {
        for rising in [FAIL, WAIT, FOUND] {
            for amnesia in [false, true] {
                settings.push(Setting {
                    remembered: vec![BTreeSet::from([2])],
                    ..setting(
                        vec![
                            BTreeSet::from([1, 2]),
                            BTreeSet::from([0]),
                            BTreeSet::from([0]),
                        ],
                        vec![MEMBER, joins, MEMBER],
                        (1, rising, amnesia),
                        rule,
                    )
                });
            }
        }
    }
    settings
}

/// Members 0 and 1, each with the other's address, both crash and come
/// back, with their data directories, both without, or 0 or 1 alone
/// without, set to fail, to wait or to found; each may crash `crashes`
/// times more as it joins, after the other gave way to it among others.
/// With `joiner`, worker 2, set to fail, joins through both, and they come
/// back through it as well.
fn two_hold_the_state(rule: Rule, joiner: bool, crashes: u32) -> Vec<Setting> {
    let mut settings = Vec::new();
    let ways = [
        (false, None),
        (true, None),
        (false, Some(0)),
        (false, Some(1)),
    ];
    for rising in [FAIL, WAIT, FOUND] {
        for (amnesia, lost) in ways {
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
                crashes,
                lost,
                ..setting(addresses, founding, (2, rising, amnesia), rule)
            });
        }
    }
    settings
}

/// Members 0 and 1 come back with their state, and joining worker 2 knows
/// both, but 1 knows only 2: 1 may resume before it hears of 0.
fn a_resumer_that_does_not_reach_the_first(rule: Rule) -> Vec<Setting> {
    vec![Setting {
        one: false,
        ..setting(
            vec![
                BTreeSet::from([1, 2]),
                BTreeSet::from([2]),
                BTreeSet::from([0, 1]),
            ],
            vec![MEMBER, MEMBER, WAIT],
            (2, WAIT, false),
            rule,
        )
    }]
}

/// The whole group restarts: members `0..n` all come back at once with
/// their data directories, set to wait, or one of them without (`lost`).
/// Worker 0 was given no address, the others only 0's; each one's record
/// holds every other, whose addresses the census alone asks.
fn a_group_restarts(n: usize, crashes: u32) -> Vec<Setting> {
    let others = |i: usize| (0..n).filter(|&j| j != i).collect::<BTreeSet<_>>();
    let given = |i: usize| match i {
        0 => BTreeSet::new(),
        _ => BTreeSet::from([0]),
    };
    (std::iter::once(None).chain((0..n).map(Some)))
        .map(|lost| Setting {
            whole: true,
            crashes,
            lost,
            remembered: (0..n).map(|i| &others(i) - &given(i)).collect(),
            recorded: (0..n).map(&given).collect(),
            ..setting(
                (0..n).map(&others).collect(),
                vec![MEMBER; n],
                (0, WAIT, false),
                Rule::Closed,
            )
        })
        .collect()
}

/// Members 0, 1 and 2 restart together, given no address, with records
/// that differ: each one's record holds one or both of the others, stale
/// or not, and its census asks them. A worker that holds the group's state
/// and asks one whose record does not hold it is counted by that one's
/// census.
fn records_that_differ(rule: Rule) -> Vec<Setting> {
    let others = |i: usize| (0..3).filter(|&j| j != i).collect::<Vec<_>>();
    let choices = |i: usize| {
        let o = others(i);
        vec![
            BTreeSet::from([o[0]]),
            BTreeSet::from([o[1]]),
            BTreeSet::from([o[0], o[1]]),
        ]
    };
    let mut settings = Vec::new();
    for r0 in choices(0) {
        for r1 in choices(1) {
            for r2 in choices(2) {
                let records = vec![r0.clone(), r1.clone(), r2.clone()];
                settings.push(Setting {
                    whole: true,
                    remembered: records.clone(),
                    recorded: vec![BTreeSet::new(); 3],
                    ..setting(
                        (0..3).map(|i| others(i).into_iter().collect()).collect(),
                        vec![MEMBER; 3],
                        (0, WAIT, false),
                        rule,
                    )
                });
            }
        }
    }
    settings
}

/// Members 0, 1 and 2 restart together, and no record holds another:
/// each knows only the next, 0 knows 1, 1 knows 2 and 2 knows 0. Of the
/// three, 1 ranks first, then 2, then 0: 0 gives way to 1, 2 resumes once
/// 0 did, and 1, which sees 2 claim, waits until 2 is in its group. One
/// that asks another while that one is still down takes its silence for
/// an answer, and may resume apart from it, as (c) of protocol.md,
/// section 2.5, allows: the laws here are those of any setting, and not
/// that the three end in one group.
fn one_way(rule: Rule) -> Vec<Setting> {
    vec![Setting {
        whole: true,
        one: false,
        recorded: vec![BTreeSet::new(); 3],
        ..setting(
            vec![
                BTreeSet::from([1]),
                BTreeSet::from([2]),
                BTreeSet::from([0]),
            ],
            vec![MEMBER; 3],
            (0, WAIT, false),
            rule,
        )
    }]
}

/// Whether two of the workers each have a record that does not hold the
/// other: the limit (c) of protocol.md, section 2.5, under which two
/// starts may each resume.
fn neither_holds_the_other(s: &Setting) -> bool {
    let n = s.founding.len();
    (0..n).any(|i| (i + 1..n).any(|j| !s.record(i).contains(&j) && !s.record(j).contains(&i)))
}

/// Over every order of events: a start that holds its group's state, and
/// whose admitted worker waits for it in limbo, resumes the group, so that
/// without a crash the two end in one group under every setting; one that
/// lost its data directory does as its setting says, as before. A crash
/// and a restart of either, at any point, a raise that passes the stored
/// state, and a member that the group convicted coming back with its
/// state start no second group. Where the record holds the address of a
/// member alive, the start that comes back enters through it. Of two
/// members that come back with their state, or one with and one without,
/// at most one resumes, the other joins it, also when one crashes after
/// the other gave way to it. The whole group restarts, also with one
/// member's data directory lost; so do three, each knowing only the
/// next. With records that differ, only two whose records hold neither
/// ever resume apart, and they do. With a joining worker between
/// two, three members that come back with their state, without and with
/// a crash after one gave way, four that restart together, and a resumer
/// that does not reach the first, the sweeps of protocol.yml.
#[test]
fn a_start_that_holds_its_groups_state_resumes_it_and_nobody_starts_a_second() {
    for (crashes, raises) in [(0, 0), (1, 0), (0, 1)] {
        let label = format!("the admitter comes back, {crashes} crashes, {raises} raises");
        holds(&run(
            &the_admitter_comes_back(Rule::Closed, crashes, raises),
            &label,
        ));
    }
    holds(&run(&a_member_lives_on(Rule::Closed), "a member lives on"));
    for crashes in [0, 1] {
        let label = format!("two hold the state, {crashes} crashes");
        holds(&run(
            &two_hold_the_state(Rule::Closed, false, crashes),
            &label,
        ));
    }
    let convicted: Vec<Setting> = (super::rejoin::admitter_dies(false, Rule::Closed).into_iter())
        .map(|s| Setting {
            amnesia: false,
            ..s
        })
        .collect();
    holds(&run(
        &convicted,
        "a convicted admitter comes back with its state",
    ));
    holds(&run(&a_group_restarts(3, 0), "a group of three restarts"));
    holds(&run(&one_way(Rule::Closed), "one way"));
    let differ = run(&records_that_differ(Rule::Closed), "records that differ");
    let beyond: Vec<_> = (differ.broken.iter())
        .filter(|(s, _)| !neither_holds_the_other(s))
        .collect();
    assert!(beyond.is_empty(), "beyond the limit: {:?}", beyond.first());
    assert!(
        !differ.broken.is_empty(),
        "two whose records hold neither never resume apart"
    );
    println!(
        "records that differ: {} of {} settings break, each with two records that hold neither",
        differ.broken.len(),
        differ.settings
    );
    if full() {
        holds(&run(
            &two_hold_the_state(Rule::Closed, true, 0),
            "two hold the state, and a worker joins through both",
        ));
        holds(&run(
            &a_resumer_that_does_not_reach_the_first(Rule::Closed),
            "a resumer that does not reach the first",
        ));
        let three = setting(
            vec![
                BTreeSet::from([1, 2]),
                BTreeSet::from([0, 2]),
                BTreeSet::from([0, 1]),
            ],
            vec![MEMBER, MEMBER, MEMBER],
            (3, WAIT, false),
            Rule::Closed,
        );
        holds(&run(std::slice::from_ref(&three), "three hold the state"));
        let crash = Setting {
            crashes: 1,
            ..three
        };
        holds(&run(&[crash], "three hold the state, 1 crash"));
        holds(&run(&a_group_restarts(4, 0), "a group of four restarts"));
    }
}

/// The planted rules: a start that holds its group's state and does as
/// its setting says, as one without, fails with it, or waits for ever with
/// the worker in limbo that waits for it; one that leaves out the
/// addresses of its record resumes apart from a member alive; one that
/// takes no census of its record waits for ever, given no address; one
/// that follows nobody resumes apart from one whose record holds it; and
/// one that resumes while another still says it does resumes next to it.
/// A give-way that never lapses is found by the unit tests of the machine: a stop for good of a worker that admitted
/// another leaves that one in limbo for ever in this composite, which has
/// no group left to convict it.
#[test]
fn a_start_that_holds_its_groups_state_and_does_not_resume_is_found() {
    let found = |settings: Vec<Setting>, label: &str, law: &str| {
        let swept = run(&settings, label);
        assert!(
            swept.broken.iter().any(|(_, e)| e.contains(law)),
            "{label}: {:?}",
            swept.broken.first()
        );
    };
    found(
        the_admitter_comes_back(Rule::Unresumed, 0, 0),
        "Unresumed",
        "holds its group's state",
    );
    found(
        a_member_lives_on(Rule::Unremembered),
        "Unremembered",
        "0 resumes",
    );
    found(
        records_that_differ(Rule::Uncounted),
        "Uncounted",
        "waits for ever",
    );
    let following = run(&records_that_differ(Rule::Following), "Following");
    assert!(
        (following.broken.iter()).any(|(s, _)| !neither_holds_the_other(s)),
        "Following: {:?}",
        following.broken.first()
    );
    found(one_way(Rule::Twice), "Twice", "resumes");
}
