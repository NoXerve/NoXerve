//! Members that crash and come back as starts that join, through workers
//! that were admitted and are not in the group yet. Such a worker is in
//! limbo: it admits nobody, and enters the group only once the start that
//! admitted it answers its gossip with the group's list, which no worker in
//! limbo gives. Once that start is gone, which it knows when it hears of a
//! later start of that worker on a link (one that asks it, or answers it,
//! or its gossip once that start runs), it joins again, as the same
//! start, through its own addresses, and answers those that ask it with
//! that join's reports. It also watches that start through its addresses,
//! that start's own among them, asking again on a later round a watch
//! that ended without a word ([`World::watch_events`]): once a member says
//! that the start is gone, it joins again too, and keeps the address of
//! that start, which no silence settles then; once a later start at that
//! address says so, it joins again as it does on hearing of that start.
//! The laws: no worker takes a list from one in limbo for the group's (no
//! island, [`World::enters`]); no worker that was in limbo founds or fails
//! while the start that admitted it is in the group or away for a while
//! ([`World::abandons`]); and where no event is left, no worker waits in
//! limbo that an address leads to a member from ([`World::waits`]).

use super::*;

impl World {
    /// Whether worker `i` was admitted, is not in the group yet, and waits
    /// for a worker that is neither down for good nor waiting for ever as
    /// its setting says.
    pub(super) fn waits_to_enter(&self, s: &Setting, i: usize) -> bool {
        let Worker::Admitted(_, through) = self.workers[i] else {
            return false;
        };
        match self.workers[through] {
            Worker::Failed => self.leads_to_member(s, i),
            Worker::Joining(_) => {
                let others = self.admitters(s, through, true);
                self.in_a_group(&others)
                    .or_else(|| self.founder(s, &others))
                    .is_some()
            }
            _ => true,
        }
    }

    /// Whether an address of worker `i` leads to a member: is one, or is a
    /// joining worker that can reach one.
    fn leads_to_member(&self, s: &Setting, i: usize) -> bool {
        let member = |j: usize| {
            let reach = self.admitters(s, j, true);
            reach.iter().any(|&k| self.workers[k] == Worker::Member)
        };
        (s.addresses[i].iter().copied()).any(|j| s.can_reach(i, j) && self.is_up(j) && member(j))
    }

    /// Worker `j` told worker `i`, in limbo, that the start that admitted
    /// it is gone: `i` joins again. Told so by a member, it keeps the
    /// address of that start; by a later start of that worker, at that
    /// address, it does not.
    pub(super) fn verdict(&mut self, s: &Setting, i: usize, j: usize) -> Result<(), String> {
        let &(through, ..) = self.admitted_by.get(&i).expect("an admitter");
        let kept = (j != through).then(|| s.place(i, through));
        self.orphaned(s, i, kept)
    }

    /// Worker `i`, in limbo, takes the list of the worker that admitted it:
    /// only one in the group has the group's.
    pub(super) fn enters(&mut self, i: usize) -> Result<(), String> {
        let Worker::Admitted(_, through) = self.workers[i] else {
            unreachable!("only a worker in limbo enters");
        };
        if self.workers[through] != Worker::Member {
            return Err(format!(
                "an island: {i} takes the list of {through}, which is not in the group"
            ));
        }
        self.workers[i] = Worker::Member;
        self.entered(i);
        self.watches.retain(|&(w, _), _| w != i);
        Ok(())
    }

    /// Whether worker `i`, in limbo, may know that the start that admitted
    /// it is gone: it heard of a later start of that worker on a link of a
    /// join, or its gossip reaches one that runs. Planted `Hasty`: as soon
    /// as that start does not answer.
    pub(super) fn orphaned_now(&self, s: &Setting, i: usize) -> bool {
        let Some(&(through, start, _)) = self.admitted_by.get(&i) else {
            return false;
        };
        match s.rule {
            Rule::Limbo => false,
            Rule::Hasty => !self.lists(s, through),
            _ => {
                let heard = self.learned.get(&(i, through)).is_some_and(|&l| l > start);
                let runs = matches!(self.workers[through], Worker::Member | Worker::Admitted(..));
                heard || (s.can_reach(i, through) && runs && self.starts[through] > start)
            }
        }
    }

    /// Worker `i`, which was in limbo, founds or fails, as `what` says: not
    /// while the start that admitted it is in the group, or away for a
    /// while and to come back.
    pub(super) fn abandons(&self, s: &Setting, i: usize, what: &str) -> Result<(), String> {
        let Some(&(through, start, _)) = self.admitted_by.get(&i) else {
            return Ok(());
        };
        let there = match self.workers[through] {
            Worker::Member => true,
            Worker::Fallen => s.rising.is_none(),
            _ => false,
        };
        if there && self.starts[through] == start {
            return Err(format!(
                "{i} {what}, and the start of {through} that admitted it is in the group, \
                 or away for a while"
            ));
        }
        Ok(())
    }

    /// The start that admitted worker `i`, in limbo, is gone: `i` joins
    /// again as the same start, and goes on answering those that ask it;
    /// it keeps the address at `kept`, if any.
    pub(super) fn orphaned(
        &mut self,
        s: &Setting,
        i: usize,
        kept: Option<usize>,
    ) -> Result<(), String> {
        let Worker::Admitted(join, _) = &self.workers[i] else {
            unreachable!("only a worker in limbo is orphaned");
        };
        self.workers[i] = Worker::Joining(join.clone());
        self.watches.retain(|&(w, _), _| w != i);
        self.input(s, i, Input::Again(kept))
    }

    /// What worker `i` waits for, followed until a worker comes again or
    /// waits for nobody.
    pub(super) fn waits(&self, i: usize) -> String {
        let (mut seen, mut at, mut said) = (BTreeSet::new(), i, Vec::new());
        while seen.insert(at) {
            let next = match &self.workers[at] {
                Worker::Admitted(_, through) => {
                    said.push(format!("{at} enters the group through {through}"));
                    Some(*through)
                }
                Worker::Joining(_) => {
                    let open = |(&(from, _), link): (&(usize, usize), &Link)| {
                        from == at && matches!(link, Link::Open(_))
                    };
                    let to = self.links.iter().find(|&l| open(l)).map(|(&(_, to), _)| to);
                    said.push(match to {
                        Some(to) => format!("{at} joins, and waits for {to}"),
                        None => format!("{at} joins"),
                    });
                    to
                }
                Worker::Member => {
                    said.push(format!("{at} is a member"));
                    None
                }
                Worker::Failed | Worker::Down | Worker::Fallen | Worker::Dead => {
                    said.push(format!("{at} is down"));
                    None
                }
            };
            match next {
                Some(next) => at = next,
                None => break,
            }
        }
        said.join("; ")
    }
}

/// Worker 1 is admitted by member 0, which may crash before 1 is in the
/// group, and comes back as a start that asks 1 alone, with its state or
/// without it, set to wait, to fail or to found.
fn admitter_comes_back(rule: Rule) -> Vec<Setting> {
    let mut settings = Vec::new();
    for (rising, amnesia) in [(WAIT, false), (FAIL, true), (FOUND, false), (FOUND, true)] {
        for frames in [false, true] {
            settings.push(Setting {
                addresses: vec![BTreeSet::from([1]), BTreeSet::from([0])],
                cut: BTreeSet::new(),
                founding: vec![MEMBER, WAIT],
                rule,
                attempts: 1,
                crashes: 0,
                raises: 0,
                falls: 1,
                lates: 0,
                limbo: true,
                rising,
                amnesia,
                frames,
                losses: 0,
                downs: 0,
                one: false,
                remembered: Vec::new(),
                lost: None,
                recorded: Vec::new(),
                bound: None,
                whole: false,
            });
        }
    }
    settings
}

/// Members and joining workers, `founding`, each with any of the others'
/// addresses, none included, or with `one` address each; `falls` members
/// may crash and come back as starts that join, set to wait, to found, or
/// to fail and without their state. With one fall, a member survives that
/// may never hear of the worker its fallen peer admitted.
fn members_that_come_back(
    founding: &[Option<Founding>],
    one: bool,
    falls: u32,
    rule: Rule,
) -> Vec<Setting> {
    let n = founding.len();
    let sets = |i: usize| -> Vec<BTreeSet<usize>> {
        (0..1usize << n)
            .map(|bits| (0..n).filter(|j| bits >> j & 1 == 1).collect())
            .filter(|set: &BTreeSet<usize>| !set.contains(&i) && (!one || set.len() == 1))
            .collect()
    };
    let mut graphs = vec![Vec::new()];
    for i in 0..n {
        graphs = (graphs.into_iter())
            .flat_map(|g: Vec<BTreeSet<usize>>| {
                sets(i)
                    .into_iter()
                    .map(move |set| [g.clone(), vec![set]].concat())
            })
            .collect();
    }
    let mut settings = Vec::new();
    for addresses in graphs {
        for (rising, amnesia) in [(WAIT, false), (FOUND, false), (FAIL, true)] {
            settings.push(Setting {
                addresses: addresses.clone(),
                cut: BTreeSet::new(),
                founding: founding.to_vec(),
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
                one: false,
                remembered: Vec::new(),
                lost: None,
                recorded: Vec::new(),
                bound: None,
                whole: false,
            });
        }
    }
    settings
}

/// Member 1 crashes and comes back through member 0, which admits it; the
/// joining worker 2 asks 1 meanwhile, and 0 crashes and comes back through
/// 2 alone.
fn three_in_a_ring(rule: Rule) -> Vec<Setting> {
    let all = members_that_come_back(&[MEMBER, MEMBER, WAIT], true, 2, rule);
    let ring = [
        BTreeSet::from([2]),
        BTreeSet::from([0]),
        BTreeSet::from([1]),
    ];
    (all.into_iter()).filter(|s| s.addresses == ring).collect()
}

/// A worker in limbo whose admitter crashed joins again, so that it and
/// the later start of its admitter end in one group, which that start
/// resumes with its state, or founds without it, set to found; without
/// its state and set to wait or fail, they wait or fail as their settings
/// say. [`super::resume`] has every setting.
#[test]
fn a_worker_whose_admitter_crashed_before_it_entered_joins_again() {
    holds(&run(
        &admitter_comes_back(Rule::Closed),
        "the admitter comes back",
    ));
}

#[test]
fn three_workers_that_would_wait_in_a_ring_end() {
    holds(&run(&three_in_a_ring(Rule::Closed), "three in a ring"));
}

/// Two members and a joining worker, any addresses, one member or both
/// coming back; and chains and rings of four, each with one address. In
/// limbo nobody admits, nobody takes a list for the group's from one in
/// limbo, and nobody stays in limbo where no event is left. Two members
/// that both come back set to found are left out here. The sweeps of
/// protocol.yml.
#[test]
fn members_that_come_back_leave_no_island_and_nobody_in_limbo() {
    if !full() {
        return;
    }
    let (three, four) = ([MEMBER, MEMBER, WAIT], [MEMBER, MEMBER, WAIT, WAIT]);
    for (founding, one, falls) in [
        (&three[..], false, 1),
        (&three[..], false, 2),
        (&four[..], true, 2),
    ] {
        let label = format!("{founding:?}, one address {one}, {falls} falls");
        let settings = members_that_come_back(founding, one, falls, Rule::Closed);
        let settings: Vec<Setting> = (settings.into_iter())
            .filter(|s| s.falls < 2 || s.rising != FOUND)
            .collect();
        holds(&run(&settings, &label));
    }
    holds(&run(
        &admitter_away(true, Rule::Closed),
        "the admitter is away, three",
    ));
}

/// Workers admitted by member 0, set to found or to fail, and 0 away for a
/// while: it comes back as the same start. With `three`, two such workers,
/// with any addresses.
fn admitter_away(three: bool, rule: Rule) -> Vec<Setting> {
    let foundings: Vec<Vec<Option<Founding>>> = if three {
        vec![
            vec![MEMBER, FOUND, FOUND],
            vec![MEMBER, FAIL, FAIL],
            vec![MEMBER, FOUND, FAIL],
        ]
    } else {
        vec![vec![MEMBER, FOUND], vec![MEMBER, FAIL]]
    };
    let away = |s: Setting| Setting {
        rising: None,
        amnesia: false,
        ..s
    };
    (foundings.iter())
        .flat_map(|f| members_that_come_back(f, false, 1, rule))
        .filter(|s| s.rising == WAIT && s.addresses[0].is_empty())
        .map(away)
        .collect()
}

/// A worker in limbo whose admitter is away for a while waits for it, and
/// enters the group once it is back: it neither founds a group of its own
/// nor fails.
#[test]
fn a_worker_in_limbo_whose_admitter_is_away_for_a_while_waits_for_it() {
    holds(&run(
        &admitter_away(false, Rule::Closed),
        "the admitter is away",
    ));
}

/// Worker 2 is admitted by member 0 or member 1, and 0 may crash before 2
/// is in the group and come back without its state, set to fail, through
/// 2, through 1 and 2, or through 2 that it cannot reach, when it fails:
/// it may never be in the group again. A watch of 2 may end once without
/// a word. With `waiter`, worker 3 joins through 2 alone.
pub(super) fn admitter_dies(waiter: bool, rule: Rule) -> Vec<Setting> {
    let mut settings = Vec::new();
    for founding in [WAIT, FOUND, FAIL] {
        let ways = [
            (BTreeSet::from([2]), BTreeSet::new()),
            (BTreeSet::from([1, 2]), BTreeSet::new()),
            (BTreeSet::from([2]), BTreeSet::from([(0, 2)])),
        ];
        for (through, cut) in ways {
            let mut addresses = vec![through, BTreeSet::new(), BTreeSet::from([0, 1])];
            let mut foundings = vec![MEMBER, MEMBER, founding];
            if waiter {
                addresses.push(BTreeSet::from([2]));
                foundings.push(WAIT);
            }
            settings.push(Setting {
                addresses,
                cut,
                founding: foundings,
                rule,
                attempts: 1,
                crashes: 0,
                raises: 0,
                falls: 1,
                lates: 0,
                limbo: true,
                rising: FAIL,
                amnesia: true,
                frames: false,
                losses: 1,
                downs: 0,
                one: false,
                remembered: Vec::new(),
                lost: None,
                recorded: Vec::new(),
                bound: None,
                whole: false,
            });
        }
    }
    settings
}

/// A worker in limbo whose admitter is gone for good, and that has a
/// member among its addresses, enters the group through that member once
/// it tells it so, as do the workers that wait for it; it neither founds a
/// group of its own nor fails for the start that is gone.
#[test]
fn a_worker_in_limbo_whose_admitter_is_gone_for_good_enters_through_a_member() {
    for waiter in [false, true] {
        holds(&run(
            &admitter_dies(waiter, Rule::Closed),
            "the admitter dies",
        ));
    }
}

/// The planted rules: a worker in limbo that waits for its admitter's
/// start when that is gone, and the later start of that admitter, set to
/// found, wait for each other for ever; one that admits whoever asks, and
/// whose list they take for the group's, makes an island; one that takes
/// its admitter for gone while it is away founds a group of its own or
/// fails; one that takes no word of a member that its admitter is gone,
/// or asks no member again whose watch ended without a word, waits for
/// ever, with those that wait for it; and so does one whose admitter's
/// later start does not answer its watch, or, joining with the count of
/// the start before, does not take a later one when the watch names it.
#[test]
fn a_worker_in_limbo_that_waits_for_ever_or_admits_is_found() {
    let broken = |settings: Vec<Setting>, label: &str, law: &str| {
        let swept = run(&settings, label);
        let (_, broken) = swept.broken.first().expect("a broken law");
        assert!(broken.contains(law), "{broken}");
    };
    broken(
        admitter_comes_back(Rule::Limbo),
        "Limbo",
        "a cycle of joining waits",
    );
    broken(
        three_in_a_ring(Rule::Limbo),
        "Limbo",
        "a cycle of joining waits",
    );
    broken(admitter_comes_back(Rule::Island), "Island", "an island");
    broken(
        admitter_away(false, Rule::Hasty),
        "Hasty",
        "that admitted it is in the group, or away for a while",
    );
    for waiter in [false, true] {
        broken(
            admitter_dies(waiter, Rule::Deaf),
            "Deaf",
            "a cycle of joining waits",
        );
        broken(
            admitter_dies(waiter, Rule::NoRewatch),
            "NoRewatch",
            "a cycle of joining waits",
        );
    }
    for rule in [Rule::NoSuccessor, Rule::Untaught] {
        let label = format!("{rule:?}");
        broken(three_in_a_ring(rule), &label, "a cycle of joining waits");
    }
}
