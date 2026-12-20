//! Voter-set rule 7 alone (docs/protocol.md, section 9.5): voters that drop
//! a first pin, with pins that no placement agrees on. Any voter not
//! pinned may pin any set it is asked for, so first sets race, die and
//! are dropped one after another, through crashes, lost messages and
//! moves. The law: no first set that a voter dropped is ever certified by
//! grants on it as a first set, before the drop or after.

use std::collections::{BTreeMap, BTreeSet};

use super::super::Rng;

type Set = Vec<u8>;

/// A bug planted in the rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Plant {
    None,
    /// A voter counts a member whose pin a move made as one pinned to
    /// another first set.
    CountMoved,
    /// A voter pins a set it refused or dropped without a certificate of
    /// it.
    PinRefused,
}

/// A voter's answer.
#[derive(Clone, Debug)]
enum Answer {
    Granted,
    Stale(u64),
    /// The first set it is pinned to; empty if it is not pinned.
    Voters(Set),
    /// The set a move pinned it to, and the epoch it promised.
    Moved(Set, u64),
}

#[derive(Clone, Debug)]
enum Message {
    Request {
        from: u8,
        to: u8,
        set: Set,
        epoch: u64,
    },
    Answer {
        from: u8,
        to: u8,
        set: Set,
        epoch: u64,
        answer: Answer,
    },
}

/// A worker: its voter, kept across crashes, and its candidate, which is
/// not.
#[derive(Clone, Debug, Default)]
struct Worker {
    up: bool,
    /// The pin, and whether a move made it.
    pin: Option<(Set, bool)>,
    promised: u64,
    last: (u64, u8),
    refused: BTreeSet<Set>,
    drops: u32,
    /// The sets a holder showed this worker a certificate of, in this
    /// start.
    shown: BTreeSet<Set>,
    /// The candidate's set, epoch, the voters that granted it, and the
    /// members of its voter's first pin that refused it pinned elsewhere.
    asking: Option<(Set, u64, BTreeSet<u8>)>,
    elsewhere: (Set, BTreeSet<u8>),
    highest: u64,
}

struct World {
    rng: Rng,
    plant: Plant,
    workers: Vec<Worker>,
    /// The first sets that pins may race for.
    pool: Vec<Set>,
    messages: Vec<Message>,
    /// The voters that granted each epoch of each set as a first pin.
    first_grants: BTreeMap<(Set, u64), BTreeSet<u8>>,
    /// The first sets dropped.
    dropped: BTreeSet<Set>,
}

/// Whether `inner` is strictly inside `outer`.
fn inside(inner: &Set, outer: &Set) -> bool {
    inner != outer && inner.iter().all(|w| outer.contains(w))
}

impl World {
    fn new(seed: u64, n: u8, plant: Plant) -> Self {
        let mut rng = Rng(seed);
        let mut pool = Vec::new();
        // A few sets of three, and of five where there are five, that
        // overlap.
        for _ in 0..4 {
            let k = if n >= 5 && rng.chance(300) {
                5
            } else {
                3.min(n)
            };
            let mut set: Set = (0..n).collect();
            while set.len() > usize::from(k) {
                let i = rng.below(set.len() as u64) as usize;
                set.remove(i);
            }
            if !pool.contains(&set) {
                pool.push(set);
            }
        }
        let workers = (0..n)
            .map(|_| Worker {
                up: true,
                ..Worker::default()
            })
            .collect();
        Self {
            rng,
            plant,
            workers,
            pool,
            messages: Vec::new(),
            first_grants: BTreeMap::new(),
            dropped: BTreeSet::new(),
        }
    }

    fn send(&mut self, message: Message) {
        // Some are lost, some come twice.
        if self.rng.chance(100) {
            return;
        }
        if self.rng.chance(50) {
            self.messages.push(message.clone());
        }
        self.messages.push(message);
    }

    fn step(&mut self) {
        let n = self.workers.len() as u64;
        match self.rng.below(100) {
            0..=59 if !self.messages.is_empty() => {
                let i = self.rng.below(self.messages.len() as u64) as usize;
                let message = self.messages.swap_remove(i);
                self.deliver(message);
            }
            0..=89 => {
                let w = self.rng.below(n) as u8;
                self.attempt(w);
            }
            _ => {
                let w = self.rng.below(n) as usize;
                let x = &mut self.workers[w];
                if x.up {
                    x.up = false;
                } else {
                    // A new start: the candidate's state and the
                    // certificates shown are gone.
                    *x = Worker {
                        up: true,
                        pin: x.pin.clone(),
                        promised: x.promised,
                        last: x.last,
                        refused: x.refused.clone(),
                        drops: x.drops,
                        ..Worker::default()
                    };
                }
            }
        }
    }

    /// Worker `w`'s candidate asks for a new epoch: on its voter's pin, or
    /// on any set of the pool, as an advertisement, a voter's answer or
    /// placement may give it.
    fn attempt(&mut self, w: u8) {
        let x = &self.workers[usize::from(w)];
        if !x.up {
            return;
        }
        let set = match &x.pin {
            Some((set, _)) => set.clone(),
            None => self.pool[self.rng.below(self.pool.len() as u64) as usize].clone(),
        };
        let x = &mut self.workers[usize::from(w)];
        let epoch = x.highest + 1;
        x.highest = epoch;
        x.asking = Some((set.clone(), epoch, BTreeSet::new()));
        for &to in &set {
            let set = set.clone();
            self.send(Message::Request {
                from: w,
                to,
                set,
                epoch,
            });
        }
    }

    fn deliver(&mut self, message: Message) {
        match message {
            Message::Request {
                from,
                to,
                set,
                epoch,
            } => {
                if let Some(answer) = self.vote(from, to, &set, epoch) {
                    self.send(Message::Answer {
                        from: to,
                        to: from,
                        set,
                        epoch,
                        answer,
                    });
                }
            }
            Message::Answer {
                from,
                to,
                set,
                epoch,
                answer,
            } => self.answered(from, to, set, epoch, answer),
        }
    }

    /// Voter `to` answers: rules 1, 2 and 7, with any set pinned that it
    /// is asked for and may pin.
    fn vote(&mut self, from: u8, to: u8, set: &Set, epoch: u64) -> Option<Answer> {
        let pins = self.rng.chance(500);
        let plant = self.plant;
        let x = &mut self.workers[usize::from(to)];
        if !x.up {
            return None;
        }
        if x.pin.is_none() {
            let refuses = x.refused.contains(set) && !x.shown.contains(set);
            if !pins || (refuses && plant != Plant::PinRefused) {
                return Some(Answer::Voters(Set::new()));
            }
            x.pin = Some((set.clone(), false));
        }
        let (pin, moved) = x.pin.clone().expect("pinned");
        if pin != *set {
            if moved {
                return Some(Answer::Moved(pin, x.promised));
            }
            x.refused.insert(set.clone());
            return Some(Answer::Voters(pin));
        }
        if epoch <= x.promised && x.last != (epoch, from) {
            return Some(Answer::Stale(x.promised));
        }
        x.promised = epoch;
        x.last = (epoch, from);
        if !moved {
            let grants = self.first_grants.entry((set.clone(), epoch));
            grants.or_default().insert(to);
        }
        Some(Answer::Granted)
    }

    /// Worker `to`'s candidate takes voter `from`'s answer.
    fn answered(&mut self, from: u8, to: u8, set: Set, epoch: u64, answer: Answer) {
        let plant = self.plant;
        let x = &mut self.workers[usize::from(to)];
        if !x.up || x.asking.as_ref().is_none_or(|a| a.0 != set) {
            return;
        }
        let own_first = x.pin == Some((set.clone(), false));
        let mut elsewhere = false;
        match answer {
            Answer::Granted => {
                let Some((_, asked, granted)) = x.asking.as_mut() else {
                    return;
                };
                if *asked != epoch {
                    return;
                }
                granted.insert(from);
                if granted.len() > set.len() / 2 {
                    x.asking = None;
                    self.hold(to, set, epoch);
                }
                return;
            }
            Answer::Stale(promised) => x.highest = x.highest.max(promised),
            Answer::Voters(pin) => elsewhere = !pin.is_empty() && pin != set,
            Answer::Moved(grown, promised) => {
                x.highest = x.highest.max(promised);
                if plant == Plant::CountMoved {
                    elsewhere = true;
                } else if x.pin.as_ref().is_none_or(|(own, _)| inside(own, &grown)) {
                    x.pin = Some((grown, true));
                    x.promised = x.promised.max(promised);
                }
            }
        }
        if elsewhere && own_first {
            if x.elsewhere.0 != set {
                x.elsewhere = (set.clone(), BTreeSet::new());
            }
            x.elsewhere.1.insert(from);
            if x.elsewhere.1.len() > set.len() / 2 {
                x.pin = None;
                x.last = (0, 0);
                x.refused.insert(set.clone());
                x.drops += 1;
                x.elsewhere = Default::default();
                self.dropped.insert(set);
            }
        }
    }

    /// Worker `id` holds `set` for `epoch`: its members are shown the
    /// certificate, and it may move the set to a larger one.
    fn hold(&mut self, id: u8, set: Set, epoch: u64) {
        for &m in set.iter().chain([&id]) {
            let x = &mut self.workers[usize::from(m)];
            if x.up {
                x.shown.insert(set.clone());
            }
        }
        let n = self.workers.len() as u8;
        let others: Vec<u8> = (0..n).filter(|w| !set.contains(w)).collect();
        if others.is_empty() || !self.rng.chance(300) {
            return;
        }
        let mut grown = set.clone();
        grown.push(others[self.rng.below(others.len() as u64) as usize]);
        grown.sort_unstable();
        let on = |x: &Worker| x.up && x.pin == Some((set.clone(), false));
        let on_set = set.iter().filter(|&&m| on(&self.workers[usize::from(m)]));
        let up = grown.iter().filter(|&&m| self.workers[usize::from(m)].up);
        if on_set.count() <= set.len() / 2 || up.count() <= grown.len() / 2 {
            return;
        }
        let floor = (set.iter().map(|&m| &self.workers[usize::from(m)]))
            .filter(|x| on(x))
            .map(|x| x.promised)
            .fold(epoch, u64::max);
        for &m in &grown {
            let x = &mut self.workers[usize::from(m)];
            let takes = x.pin.as_ref().is_none_or(|(own, _)| inside(own, &grown));
            if x.up && takes {
                x.pin = Some((grown.clone(), true));
                x.promised = x.promised.max(floor);
            }
        }
    }

    /// The first sets dropped that a majority granted an epoch on, as a
    /// first set.
    fn broken(&self) -> Vec<Set> {
        let certified = (self.first_grants.iter())
            .filter(|((set, _), grants)| grants.len() > set.len() / 2)
            .map(|((set, _), _)| set);
        let certified: BTreeSet<&Set> = certified.collect();
        (self.dropped.iter())
            .filter(|s| certified.contains(s))
            .cloned()
            .collect()
    }

    fn most_drops(&self) -> u32 {
        self.workers.iter().map(|x| x.drops).max().unwrap_or(0)
    }
}

/// Runs of `n` workers: the seeds that break the law, and how many of the
/// runs had a voter drop two first pins or more.
fn runs(seeds: std::ops::Range<u64>, n: u8, plant: Plant) -> (Vec<u64>, usize) {
    let (mut broken, mut chains) = (Vec::new(), 0);
    for seed in seeds {
        let mut world = World::new(seed, n, plant);
        for _ in 0..4_000 {
            world.step();
        }
        if !world.broken().is_empty() {
            broken.push(seed);
        }
        chains += usize::from(world.most_drops() >= 2);
    }
    (broken, chains)
}

/// Voters drop first pins, often two or more in a row, and no set
/// dropped was ever certified as a first set.
#[test]
fn no_first_set_a_voter_dropped_is_ever_certified() {
    for n in [3, 5, 7] {
        let (broken, chains) = runs(0..300, n, Plant::None);
        assert_eq!(broken, Vec::<u64>::new(), "{n} workers");
        // Three workers have one set of three to race for.
        let enough = n == 3 || chains > 10;
        assert!(enough, "{n} workers: {chains} runs with drops in a row");
    }
}

/// A voter that counts a member whose pin a move made drops a set that
/// was used and grew.
#[test]
fn counting_pins_a_move_made_drops_a_certified_set() {
    let (broken, _) = runs(0..300, 5, Plant::CountMoved);
    assert!(!broken.is_empty());
}

/// A voter that pins a set it refused without a certificate of it lets a
/// dropped set be certified.
#[test]
fn pinning_a_refused_set_certifies_a_dropped_one() {
    let (broken, _) = runs(0..300, 5, Plant::PinRefused);
    assert!(!broken.is_empty());
}
