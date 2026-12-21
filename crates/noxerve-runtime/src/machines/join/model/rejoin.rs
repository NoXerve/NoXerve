//! Members that crash and come back as starts that join, through workers
//! that were admitted and are not in the group yet. Such a worker enters
//! the group once the worker that admitted it answers its gossip, so the
//! two could wait for each other. The law: once the members named in the
//! answers are up, every start ends joined or failed, and no worker waits
//! to enter the group where no event is left ([`World::waits`]).

use super::*;

impl World {
    /// Whether worker `i` was admitted, and is not in the group yet.
    pub(super) fn is_admitted(&self, i: usize) -> bool {
        matches!(self.workers[i], Worker::Admitted(..))
    }

    /// What worker `i` waits for, followed until a worker comes again or
    /// waits for nobody.
    pub(super) fn waits(&self, i: usize) -> String {
        let (mut seen, mut at, mut said) = (BTreeSet::new(), i, Vec::new());
        while seen.insert(at) {
            let next = match &self.workers[at] {
                Worker::Admitted(_, through, _) => {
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
                Worker::Failed | Worker::Down | Worker::Fallen => {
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
/// without it, set to wait or to fail.
fn admitter_comes_back(rule: Rule) -> Vec<Setting> {
    let mut settings = Vec::new();
    for rising in [WAIT, FAIL] {
        for amnesia in [false, true] {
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
                });
            }
        }
    }
    settings
}

/// Two members and a joining worker, each with any of the others'
/// addresses; both members may crash and come back as starts that join.
fn members_that_come_back(rule: Rule) -> Vec<Setting> {
    let n = 3;
    let subsets = |i: usize| -> Vec<BTreeSet<usize>> {
        (0..1usize << n)
            .map(|bits| (0..n).filter(|j| bits >> j & 1 == 1).collect())
            .filter(|set: &BTreeSet<usize>| !set.contains(&i))
            .collect()
    };
    let mut settings = Vec::new();
    for a in subsets(0) {
        for b in subsets(1) {
            for c in subsets(2).into_iter().filter(|c| !c.is_empty()) {
                for (rising, amnesia) in [(WAIT, false), (FAIL, true)] {
                    settings.push(Setting {
                        addresses: vec![a.clone(), b.clone(), c.clone()],
                        cut: BTreeSet::new(),
                        founding: vec![MEMBER, MEMBER, WAIT],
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
                    });
                }
            }
        }
    }
    settings
}

/// A worker that its member admitted, and that is not in the group yet,
/// admits the later start of that member: neither waits for the other.
#[test]
fn a_worker_admitted_by_a_member_that_crashed_admits_its_later_start() {
    holds(&run(
        &admitter_comes_back(Rule::Closed),
        "the admitter comes back",
    ));
}

/// Members that crash and come back through any worker, admitted or not:
/// no cycle of joining waits forms, in any order of events.
#[test]
fn members_that_come_back_as_starts_that_join_wait_in_no_cycle() {
    holds(&run(
        &members_that_come_back(Rule::Closed),
        "members come back",
    ));
}

/// The planted rule: a worker that answers a later start of the member
/// that admitted it that it is joining waits for that start, and that
/// start for it.
#[test]
fn a_worker_that_admits_no_member_before_it_enters_is_found() {
    let swept = run(&admitter_comes_back(Rule::Unnamed), "Unnamed");
    let (_, broken) = swept.broken.first().expect("a broken law");
    assert!(broken.contains("a cycle of joining waits"), "{broken}");
}
