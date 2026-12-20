//! What it takes until all members hold the same list, counted over the real
//! state machines of their lists: news that some members missed, and a cut
//! that heals. Each round every member probes another one at random, and the
//! probe and its answer show the digests of both lists. Gossip is left out,
//! so the counts are what the comparisons do alone.
//!
//! Groups of 300 and 1,000 run only with `NOXERVE_LISTS=full`. `--nocapture`
//! prints the counts.

use std::collections::{BTreeMap, VecDeque};

use noxerve_machine::Machine;
use noxerve_membership::list::{Entry, Input, List, Output};
use noxerve_membership::{Meta, Rng, Status, Update};
use noxerve_replication::reconcile::{Body, Claim, Limits, Message};

/// Rounds in which a digest must differ before a member asks, as many as
/// `Config::repair_rounds` has.
const PATIENCE: u64 = 5;

fn record(id: u64, incarnation: u64, status: Status) -> Update {
    let meta = (0..4).map(|i| (format!("key-{i}"), "v".repeat(80)));
    Update {
        id,
        incarnation,
        status,
        addr: "/ip4/192.168.100.200/udp/45678/quic-v1".into(),
        meta: meta.collect::<Meta>(),
        accuser: None,
    }
}

#[derive(Default)]
struct Group {
    lists: Vec<List>,
    frames: u64,
    sent: Vec<u64>,
    /// The members that each member's lists said were dead.
    dead: BTreeMap<u64, u64>,
    /// Entries that messages carried, and those of them that the receiver
    /// held already, or more.
    entries: u64,
    in_vain: u64,
}

impl Group {
    /// `n` members that hold each other alive.
    fn of(n: u64) -> Self {
        let mut first = List::founded(Limits::default(), PATIENCE);
        for id in 0..n {
            let alive = record(id, 0, Status::Alive);
            first.step(Input::Learned(alive), &mut Vec::new());
        }
        Self {
            lists: vec![first; n as usize],
            sent: vec![0; n as usize],
            ..Self::default()
        }
    }

    /// Takes a step, and all that follows from it.
    fn step(&mut self, id: u64, input: Input) {
        let mut steps = VecDeque::from([(id, input)]);
        while let Some((id, input)) = steps.pop_front() {
            let mut out = Vec::new();
            self.lists[id as usize].step(input, &mut out);
            for o in out {
                match o {
                    Output::Send(to, message) => {
                        let list = &self.lists[to as usize];
                        for (name, entry) in carried(&message) {
                            self.entries += 1;
                            let held = list.content().get(name);
                            self.in_vain += u64::from(held.is_some_and(|h| h >= entry));
                        }
                        self.frames += 1;
                        self.sent[id as usize] += message.weight();
                        steps.push_back((to, Input::Received(id, message)));
                    }
                    Output::Heard(_, updates) => {
                        let dead = updates.iter().filter(|u| u.status == Status::Dead);
                        *self.dead.entry(id).or_default() += dead.count() as u64;
                    }
                    o => panic!("{o:?}"),
                }
            }
        }
    }

    /// Rounds until all lists are equal.
    fn run(&mut self, rng: &mut Rng) -> u64 {
        let n = self.lists.len() as u64;
        for round in 0..1000 {
            let first = self.lists[0].digest();
            if self.lists.iter().all(|l| l.digest() == first) {
                return round;
            }
            for a in 0..n {
                let b = (a + 1 + rng.below(n - 1)) % n;
                let (of_a, of_b) = (
                    self.lists[a as usize].digest(),
                    self.lists[b as usize].digest(),
                );
                // Each is in the other's view.
                self.step(b, Input::Entered(a));
                self.step(a, Input::Entered(b));
                self.step(b, Input::Showed(a, of_a));
                self.step(a, Input::Showed(b, of_b));
                self.step(a, Input::Round);
            }
        }
        panic!("the lists still differ after 1,000 rounds");
    }
}

/// The entries that `message` carries.
fn carried(message: &Message<u64, Entry>) -> Vec<&(u64, Entry)> {
    match message {
        Message::Compare(..) => Vec::new(),
        Message::Question(asks) => asks
            .iter()
            .flat_map(|a| match &a.claim {
                Claim::Items(items) => items.iter().collect(),
                _ => Vec::new(),
            })
            .collect(),
        Message::Answer(replies) => replies
            .iter()
            .flat_map(|r| match &r.body {
                Body::Items(items) | Body::Lacks(items) | Body::Ranked(items, ..) => {
                    items.iter().collect()
                }
                _ => Vec::new(),
            })
            .collect(),
        Message::Give(items, ..) => items.iter().collect(),
    }
}

fn report(what: &str, group: &Group, rounds: u64) -> (u64, u64) {
    let n = group.lists.len() as u64;
    let (all, most) = (
        group.sent.iter().sum::<u64>(),
        *group.sent.iter().max().unwrap(),
    );
    println!(
        "{what}, {n} members: {rounds} rounds, {} frames, {} bytes per member, {most} from the busiest, \
         {} of {} entries in vain",
        group.frames,
        all / n,
        group.in_vain,
        group.entries
    );
    (all / n, most)
}

fn sizes() -> Vec<u64> {
    let full = std::env::var("NOXERVE_LISTS").is_ok_and(|v| v == "full");
    if full {
        vec![3, 30, 300, 1000]
    } else {
        std::env::var("SIZES").map_or(vec![3, 30], |v| {
            v.split(',').map(|n| n.parse().unwrap()).collect()
        })
    }
}

/// A new member's record reached all but a third of the members.
#[test]
fn news_that_some_missed_reaches_them_for_little() {
    for n in sizes() {
        let mut rng = Rng::new(n);
        let mut group = Group::of(n);
        for id in 0..n {
            if id % 3 != 2 {
                group.step(id, Input::Learned(record(n, 0, Status::Alive)));
            }
        }
        let rounds = group.run(&mut rng);
        let (mean, _) = report("news a third missed", &group, rounds);
        assert!(rounds <= 40, "{rounds}");
        assert!(mean <= 20_000, "{mean}");
    }
}

/// A cut between two halves heals: each side holds the other one dead, and
/// every member that a list calls dead refutes it once it hears so.
#[test]
fn lists_agree_after_a_cut() {
    for n in sizes() {
        let mut rng = Rng::new(n);
        let mut group = Group::of(n);
        let half = n / 2;
        for id in 0..n {
            for other in 0..n {
                if (id < half) != (other < half) {
                    group.step(id, Input::Learned(record(other, 0, Status::Dead)));
                }
            }
        }
        // The refutations: each is known to the member itself at first.
        for id in 0..n {
            group.step(id, Input::Learned(record(id, 1, Status::Alive)));
        }
        let rounds = group.run(&mut rng);
        let (mean, _) = report("after a cut", &group, rounds);
        assert!(rounds <= 100, "{rounds}");
        let list = n * group.lists[0].content().get(&0).map_or(0, |e| {
            use noxerve_replication::reconcile::Item;
            e.weight(&0)
        });
        println!(
            "  that is {:.1} lists per member",
            mean as f64 / list as f64
        );
        let alive = record(0, 1, Status::Alive);
        assert!(
            group
                .lists
                .iter()
                .all(|l| { l.content().get(&0).map(|e| e.update(0)) == Some(alive.clone()) })
        );
    }
}
