//! Voter-set rule 7 alone (docs/protocol.md, section 9.5): voters that drop
//! a first pin. A member counts against it if it is pinned to another
//! first set, pinned by moves that do not start from the first pin, or not
//! pinned and its universe, which only grows, no longer places the set.
//! First sets race, die and are dropped one after another, through
//! crashes, starts again, lost messages, moves and, if asked, losses of
//! state, after which a worker catches up (rule 5) and its voter recovers
//! the first set it belongs to before it votes. Without placement, any
//! voter not pinned may pin any set it is asked for; with it
//! ([`placement`]), only the set it places. The law: no first set that a
//! voter dropped is ever certified by grants on it as a first set, before
//! the drop, or after while that voter keeps its state.

use std::collections::{BTreeMap, BTreeSet};

use super::super::Rng;
use crate::machines::pins::Pins;

mod placement;

type Set = Vec<u8>;

/// A pin: the set, and the first set a move made it from, if one did.
type Pin = (Set, Option<Set>);

/// A bug planted in the rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Plant {
    None,
    /// A voter counts every member whose pin a move made as one pinned to
    /// another first set, also one whose moves start from its own.
    CountMoved,
    /// A voter pins a set it refused or dropped without a certificate of
    /// it.
    PinRefused,
    /// A voter not pinned answers that it does not place a set while its
    /// universe could still place it.
    CountPlaceable,
    /// A voter that lost its state votes on the set its catch-up took,
    /// without recovering which first set it belongs to.
    SkipRecovery,
    /// A candidate places again once the set it asks is dead while its own
    /// voter is pinned to that set, which the voter keeps.
    PlaceAgainPinned,
}

/// A voter's answer.
#[derive(Clone, Debug)]
enum Answer {
    Granted,
    Stale(u64),
    /// The first set it is pinned to; empty if it is not pinned.
    Voters(Set),
    /// The set a move pinned it to, the first set the move started from,
    /// and the epoch it promised.
    Moved(Set, Set, u64),
    /// Not pinned, it does not place the set: it never pins it.
    Unplaced,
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
    /// Whether it joined the group: always, without placement.
    joined: bool,
    /// The workers it knows of, with placement.
    universe: BTreeSet<u8>,
    /// The set a voter named to its candidate last, with placement.
    named: Option<Set>,
    /// The set its catch-up took, with placement.
    learned: Option<Set>,
    /// Whether its candidate places, whatever its voter is pinned to.
    places: bool,
    /// The pin, and the first set a move made it from, if one did.
    pin: Option<(Set, Option<Set>)>,
    /// The sets of the pool that its universe, which only grows, no longer
    /// places: it never pins one by rule 1.
    unplaced: BTreeSet<Set>,
    /// While it catches up after it lost its state: the pin each worker
    /// it heard named. It answers `recovering` until then.
    catching_up: Option<BTreeMap<u8, Option<Pin>>>,
    /// Caught up after it lost its state, it recovers before it votes: the
    /// first sets it may belong to.
    recovering: Option<BTreeSet<Set>>,
    promised: u64,
    last: (u64, u8),
    refused: BTreeSet<Set>,
    /// The first sets it dropped, since it last lost its state.
    dropped: BTreeSet<Set>,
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
    /// The first sets a voter dropped while they were certified, or that
    /// were certified while a voter that dropped them kept its state.
    broken: BTreeSet<Set>,
    /// How often a worker lost its state.
    losses_count: usize,
    /// The answers of members pinned by moves from another first set, and
    /// of members that do not place the set, that a candidate counted
    /// against its own first pin.
    moved_refusals: usize,
    unplaced_refusals: usize,
    /// Whether workers lose their state and catch up.
    losses: bool,
    /// With placement, the succession order; empty without.
    order: Vec<u8>,
}

/// The set that worker `w` takes as it catches up, of the pins `heard`
/// named, as `Pins::set_of` does: the widest that grew from another; else
/// the widest a majority of whose members named it; else the widest
/// possible one without `w`; else the widest possible one, where a member
/// may belong to it if it named it, was not heard, or is `w` that `lost`
/// its state. Of two as wide, the smaller.
fn choose(w: u8, heard: &BTreeMap<u8, Option<Pin>>, lost: bool) -> Option<Pin> {
    let named: BTreeSet<&Pin> = heard.values().flatten().collect();
    let widest = |sets: Vec<&Pin>| {
        let by = |p: &&Pin| (p.0.len(), std::cmp::Reverse(p.0.clone()));
        sets.into_iter().max_by_key(by).cloned()
    };
    if let Some(grown) = widest(named.iter().copied().filter(|p| p.1.is_some()).collect()) {
        return Some(grown);
    }
    let firsts: Vec<&Pin> = named.into_iter().filter(|p| p.1.is_none()).collect();
    let named_it = |m: u8, set: &Set| {
        heard
            .get(&m)
            .is_some_and(|p| p.as_ref().is_some_and(|p| p.0 == *set && p.1.is_none()))
    };
    let may = |m: u8, set: &Set| match m == w {
        true => lost,
        false => !heard.contains_key(&m) || named_it(m, set),
    };
    let count =
        |set: &Set, f: &dyn Fn(u8) -> bool| 2 * set.iter().filter(|&&m| f(m)).count() > set.len();
    let of = |keep: &dyn Fn(&Set) -> bool| {
        widest(firsts.iter().copied().filter(|p| keep(&p.0)).collect())
    };
    of(&|s| count(s, &|m| named_it(m, s)))
        .or_else(|| of(&|s| count(s, &|m| may(m, s)) && !s.contains(&w)))
        .or_else(|| of(&|s| count(s, &|m| may(m, s))))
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
                joined: true,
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
            broken: BTreeSet::new(),
            losses_count: 0,
            moved_refusals: 0,
            unplaced_refusals: 0,
            losses: false,
            order: Vec::new(),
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
            91 if self.losses => {
                let w = self.rng.below(n) as u8;
                self.lose(w);
            }
            92..=94 if self.losses => {
                let w = self.rng.below(n) as u8;
                self.catch_up(w);
            }
            95 | 96 if !self.order.is_empty() => self.join(),
            // A worker's universe grows: placement no longer gives a set.
            90 if self.order.is_empty() => {
                let w = self.rng.below(n) as usize;
                let set = self.pool[self.rng.below(self.pool.len() as u64) as usize].clone();
                self.workers[w].unplaced.insert(set);
            }
            _ => {
                let w = self.rng.below(n) as usize;
                let x = &mut self.workers[w];
                if !x.joined {
                } else if x.up {
                    x.up = false;
                } else {
                    // A new start: the candidate's state and the
                    // certificates shown are gone.
                    *x = Worker {
                        up: true,
                        joined: true,
                        universe: x.universe.clone(),
                        pin: x.pin.clone(),
                        promised: x.promised,
                        last: x.last,
                        refused: x.refused.clone(),
                        dropped: x.dropped.clone(),
                        unplaced: x.unplaced.clone(),
                        catching_up: x.catching_up.as_ref().map(|_| BTreeMap::new()),
                        recovering: x.recovering.clone(),
                        drops: x.drops,
                        ..Worker::default()
                    };
                }
            }
        }
    }

    /// Worker `w` loses its state, if every set pinned that holds it has
    /// enough other members that know theirs (the register model's
    /// budget): it then catches up (voter set, rule 5).
    fn lose(&mut self, w: u8) {
        let knows = |x: &Worker| x.catching_up.is_none() && x.recovering.is_none();
        let pinned = self
            .workers
            .iter()
            .filter_map(|x| x.pin.as_ref().map(|(p, _)| p));
        let spares = pinned.filter(|p| p.contains(&w)).all(|p| {
            let others = p
                .iter()
                .filter(|&&m| m != w && knows(&self.workers[usize::from(m)]));
            2 * others.count() >= p.len()
        });
        let x = &self.workers[usize::from(w)];
        if !x.up || !x.joined || !knows(x) || !spares {
            return;
        }
        let promised = self.workers.iter().map(|x| x.promised).max().unwrap_or(0);
        self.losses_count += 1;
        self.workers[usize::from(w)] = Worker {
            up: true,
            promised,
            catching_up: Some(BTreeMap::new()),
            joined: true,
            universe: self.joined(),
            drops: self.workers[usize::from(w)].drops,
            ..Worker::default()
        };
        // Answers of its earlier start no longer count.
        for x in &mut self.workers {
            if let Some(heard) = x.catching_up.as_mut() {
                heard.remove(&w);
            }
        }
    }

    /// Worker `w`, which catches up, hears one more worker that is up and
    /// knows its state; once it heard every other worker, or the others
    /// catch up too and have larger ids, it takes a set as rule 5 says.
    fn catch_up(&mut self, w: u8) {
        if self.workers[usize::from(w)].recovering.is_some() {
            return self.recover(w);
        }
        let n = self.workers.len() as u8;
        let Some(heard) = self.workers[usize::from(w)].catching_up.clone() else {
            return;
        };
        // One that recovers names its set as unsure: it counts as unheard.
        let knows = |x: &Worker| x.up && x.catching_up.is_none() && x.recovering.is_none();
        let left: Vec<u8> = (0..n)
            .filter(|&m| m != w && !heard.contains_key(&m) && knows(&self.workers[usize::from(m)]))
            .collect();
        if let Some(&m) = left.get(self.rng.below(left.len().max(1) as u64) as usize) {
            let pin = self.workers[usize::from(m)].pin.clone();
            let x = &mut self.workers[usize::from(w)];
            x.catching_up.as_mut().expect("catching up").insert(m, pin);
            return;
        }
        // It waits for every worker, also one that is down; of those that
        // catch up themselves, the one with the smallest id ends first.
        let waits = (0..n).any(|m| {
            let y = &self.workers[usize::from(m)];
            let lost = y.catching_up.is_some() || y.recovering.is_some();
            m != w && y.joined && !heard.contains_key(&m) && (!lost || m < w || !y.up)
        });
        if waits {
            return;
        }
        let pin = choose(w, &heard, true);
        let firsts = heard.values().flatten().filter(|(_, f)| f.is_none());
        let firsts = firsts.map(|(s, _)| s.clone());
        let recovering = (self.plant != Plant::SkipRecovery).then(|| firsts.collect());
        let universe = self.joined();
        let x = &mut self.workers[usize::from(w)];
        x.learned = pin.as_ref().map(|p| p.0.clone());
        x.pin = pin;
        x.catching_up = None;
        x.recovering = recovering;
        x.universe = universe;
    }

    /// Worker `w`'s voter, which caught up after it lost its state, reads
    /// the members of each first set it may belong to as they are now, as
    /// `noxerve_replication::sets::Search` does: one of which a majority of
    /// the others belong to is its set; if none is possible, counting
    /// itself and those that are down or recover, it is free; if one alone
    /// is, that one; else it waits. A set a move made it takes at once.
    fn recover(&mut self, w: u8) {
        let x = &self.workers[usize::from(w)];
        let Some(mut sets) = x.recovering.clone() else {
            return;
        };
        if x.pin.as_ref().is_some_and(|(_, from)| from.is_some()) {
            self.workers[usize::from(w)].recovering = None;
            return;
        }
        for y in &self.workers {
            if let Some((p, None)) = &y.pin {
                sets.insert(p.clone());
            }
        }
        let worker = |m: u8| &self.workers[usize::from(m)];
        let belongs = |m: u8, set: &Set| {
            let y = worker(m);
            y.up && y.recovering.is_none()
                && y.catching_up.is_none()
                && y.pin == Some((set.clone(), None))
        };
        let missing = |m: u8| {
            let y = worker(m);
            !y.up || y.recovering.is_some() || y.catching_up.is_some()
        };
        let mine = sets.iter().filter(|s| s.contains(&w));
        let in_use = mine.clone().find(|s| {
            let others = s.iter().filter(|&&m| m != w && belongs(m, s));
            2 * others.count() > s.len()
        });
        let possible: Vec<&Set> = mine
            .filter(|s| {
                let may = s.iter().filter(|&&m| m == w || belongs(m, s) || missing(m));
                2 * may.count() > s.len()
            })
            .collect();
        let all: Vec<u8> = sets.iter().flatten().copied().collect();
        let placed = self.placed(w, &all);
        let gives = |one: &Set| self.order.is_empty() || placed.as_ref() == Some(one);
        let pin = match (in_use, possible.as_slice()) {
            (Some(s), _) => Some(Some(s.clone())),
            (None, []) => Some(None),
            (None, [one]) if gives(one) => Some(Some((*one).clone())),
            _ => None,
        };
        let Some(pin) = pin else {
            return;
        };
        let x = &mut self.workers[usize::from(w)];
        x.pin = pin.map(|s| (s, None));
        x.recovering = None;
    }

    /// Worker `w`'s candidate asks for a new epoch: on its voter's pin, or
    /// on any set of the pool, as an advertisement, a voter's answer or
    /// placement may give it.
    fn attempt(&mut self, w: u8) {
        let x = &self.workers[usize::from(w)];
        if !x.up || x.catching_up.is_some() || x.recovering.is_some() {
            return;
        }
        let set = match &x.pin {
            Some((set, _)) if !x.places => set.clone(),
            None if self.order.is_empty() => {
                self.pool[self.rng.below(self.pool.len() as u64) as usize].clone()
            }
            // Rule 3: the set its catch-up took, one that others
            // advertise, one a voter named, or the one it places.
            _ if x.places => match self.placed(w, &[]) {
                Some(set) => set,
                None => return,
            },
            _ => {
                let learned = x.learned.clone().or_else(|| self.advertised());
                match learned
                    .or_else(|| x.named.clone())
                    .or_else(|| self.placed(w, &[]))
                {
                    Some(set) => set,
                    None => return,
                }
            }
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
        let lies = plant == Plant::CountPlaceable && self.rng.chance(200);
        let x = &mut self.workers[usize::from(to)];
        // One that catches up or recovers answers `recovering`.
        if !x.up || x.catching_up.is_some() || x.recovering.is_some() {
            return None;
        }
        // Not pinned, it stands on a set its worker held on, or was shown
        // a certificate of, as on a pin (rule 1).
        let shown = x.shown.iter().find(|s| *s == set).or(x.shown.first());
        let first = Pins::first_granted::<u8, _>(shown.cloned(), Set::new);
        if let Some(own) = first.used().filter(|own| x.pin.is_none() && own != set) {
            x.refused.insert(set.clone());
            return Some(Answer::Voters(own));
        }
        if x.pin.is_none() {
            let stands = x.shown.contains(set);
            let placed = || self.order.is_empty() || self.placed(to, set).as_ref() == Some(set);
            let placed = stands || placed();
            let x = &mut self.workers[usize::from(to)];
            if x.unplaced.contains(set) && !stands || lies || !placed {
                return Some(Answer::Unplaced);
            }
            let refuses = x.refused.contains(set) && !x.shown.contains(set);
            if !pins || (refuses && plant != Plant::PinRefused) {
                return Some(Answer::Voters(Set::new()));
            }
            let x = &mut self.workers[usize::from(to)];
            x.pin = Some((set.clone(), None));
        }
        let x = &mut self.workers[usize::from(to)];
        let (pin, moved) = x.pin.clone().expect("pinned");
        if pin != *set {
            if let Some(from) = moved {
                return Some(Answer::Moved(pin, from, x.promised));
            }
            x.refused.insert(set.clone());
            return Some(Answer::Voters(pin));
        }
        if epoch <= x.promised && x.last != (epoch, from) {
            return Some(Answer::Stale(x.promised));
        }
        x.promised = epoch;
        x.last = (epoch, from);
        if moved.is_none() {
            let grants = self.first_grants.entry((set.clone(), epoch));
            let grants = grants.or_default();
            grants.insert(to);
            let kept = |x: &Worker| x.dropped.contains(set);
            if 2 * grants.len() > set.len() && self.workers.iter().any(kept) {
                self.broken.insert(set.clone());
            }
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
        let own_first = x.pin == Some((set.clone(), None));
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
            Answer::Voters(pin) => {
                elsewhere = !pin.is_empty() && pin != set;
                if elsewhere && x.pin.is_none() {
                    x.named = Some(pin);
                }
            }
            Answer::Unplaced => {
                elsewhere = true;
                self.unplaced_refusals += usize::from(own_first);
            }
            Answer::Moved(grown, first, promised) => {
                x.highest = x.highest.max(promised);
                if plant == Plant::CountMoved {
                    elsewhere = true;
                } else if x.pin.as_ref().is_none_or(|(own, _)| inside(own, &grown)) {
                    x.pin = Some((grown, Some(first)));
                    x.promised = x.promised.max(promised);
                } else {
                    // Its moves start from another first set: the member
                    // never pins this one.
                    elsewhere = first != set;
                    self.moved_refusals += usize::from(elsewhere && own_first);
                }
            }
        }
        if elsewhere {
            if x.elsewhere.0 != set {
                x.elsewhere = (set.clone(), BTreeSet::new());
            }
            x.elsewhere.1.insert(from);
        }
        let dead = elsewhere && x.elsewhere.1.len() > set.len() / 2;
        // A set a voter named is dead, and its own voter is not pinned to
        // it: the candidate places again (rule 3).
        if dead && !own_first && x.named.as_ref() == Some(&set) {
            x.named = None;
            x.elsewhere = Default::default();
        }
        if dead && own_first && plant == Plant::PlaceAgainPinned {
            x.places = true;
        } else if dead && own_first {
            {
                x.pin = None;
                x.last = (0, 0);
                x.refused.insert(set.clone());
                x.drops += 1;
                x.elsewhere = Default::default();
                x.dropped.insert(set.clone());
                if self.certified(&set) {
                    self.broken.insert(set);
                }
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
        if !self.order.is_empty() {
            match self.placed(id, &set) {
                Some(placed) if inside(&set, &placed) => grown = placed,
                _ => return,
            }
        }
        let on = |x: &Worker| x.up && x.pin == Some((set.clone(), None));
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
                x.pin = Some((grown.clone(), Some(set.clone())));
                x.promised = x.promised.max(floor);
            }
        }
    }

    /// The sets that a majority granted an epoch on, as a first set.
    fn certified_sets(&self) -> BTreeSet<&Set> {
        let certified = self.first_grants.iter();
        let certified = certified.filter(|((set, _), grants)| grants.len() > set.len() / 2);
        certified.map(|((set, _), _)| set).collect()
    }

    fn certified(&self, set: &Set) -> bool {
        self.certified_sets().contains(set)
    }

    fn most_drops(&self) -> u32 {
        self.workers.iter().map(|x| x.drops).max().unwrap_or(0)
    }
}

/// What runs of one kind showed.
#[derive(Default)]
struct Swept {
    /// The seeds that break the law.
    broken: Vec<u64>,
    /// Of those, the ones in which two first sets were certified: the
    /// model lets voters pin any set, which placement does not.
    split: Vec<u64>,
    /// The seeds in which two first sets were certified that are not both
    /// sets of one.
    apart: Vec<u64>,
    /// The seeds in which two sets of one were certified: protocol item
    /// 26, a set of one known only to its member.
    of_one: Vec<u64>,
    /// How many runs had a voter drop two first pins or more.
    chains: usize,
    /// The answers of members pinned by moves, and of members that do not
    /// place the set, counted against a first pin.
    moved: usize,
    unplaced: usize,
    losses: usize,
}

/// Runs of `n` workers, with placement and losses of state if asked.
fn sweep(seeds: std::ops::Range<u64>, n: u8, plant: Plant, placed: bool, losses: bool) -> Swept {
    let mut out = Swept::default();
    for seed in seeds {
        let mut world = match placed {
            true => World::with_placement(seed, n, plant),
            false => World::new(seed, n, plant),
        };
        world.losses = losses;
        for _ in 0..4_000 {
            world.step();
        }
        let firsts = world.certified_sets();
        if !world.broken.is_empty() {
            out.broken.push(seed);
            if firsts.len() > 1 {
                out.split.push(seed);
            }
        }
        if firsts.len() > 1 {
            match firsts.iter().all(|s| s.len() == 1) {
                true => out.of_one.push(seed),
                false => out.apart.push(seed),
            }
        }
        out.chains += usize::from(world.most_drops() >= 2);
        out.moved += world.moved_refusals;
        out.unplaced += world.unplaced_refusals;
        out.losses += world.losses_count;
    }
    out
}

fn runs(seeds: std::ops::Range<u64>, n: u8, plant: Plant) -> Swept {
    sweep(seeds, n, plant, false, false)
}

/// Voters drop first pins, often two or more in a row, and no set
/// dropped was ever certified as a first set.
#[test]
fn no_first_set_a_voter_dropped_is_ever_certified() {
    for n in [3, 5, 7] {
        let s = runs(0..300, n, Plant::None);
        assert_eq!(s.broken, Vec::<u64>::new(), "{n} workers");
        // Three workers have one set of three to race for.
        let enough = n == 3 || (s.chains > 10 && s.moved > 0);
        assert!(
            enough,
            "{n} workers: {} runs with drops in a row, {} moved",
            s.chains, s.moved
        );
        assert!(
            s.unplaced > 0,
            "{n} workers: no member that does not place a set counted"
        );
    }
}

/// With placement, as workers join one by one, crash, start again and
/// lose their state, no set dropped is ever certified, and no two first
/// sets are, but for two sets of one (protocol item 26), only where a
/// worker lost its state, and in few runs.
#[test]
fn with_placement_no_first_set_a_voter_dropped_is_ever_certified() {
    for n in [3, 5, 7] {
        for losses in [false, true] {
            let s = sweep(0..300, n, Plant::None, true, losses);
            let what = format!("{n} workers, losses {losses}");
            assert_eq!(s.broken, Vec::<u64>::new(), "{what}");
            assert_eq!(s.apart, Vec::<u64>::new(), "{what}");
            // Two sets of one need a newcomer that lost its state (the test
            // below), and are rare: one to three runs in 300 of each size.
            // Only how many is bounded, not why each came: a bug that made
            // as few would pass.
            let rare = if losses { 6 } else { 0 };
            assert!(s.of_one.len() <= rare, "{what}: sets of one {:?}", s.of_one);
            assert!(!losses || s.losses > 300, "{what}: {} losses", s.losses);
            let counted = n == 3 || (s.moved > 0 && s.unplaced > 0);
            assert!(
                counted,
                "{what}: {} moved, {} unplaced",
                s.moved, s.unplaced
            );
        }
    }
}

/// Two sets of one certified: a newcomer pinned to the founder's set of
/// one loses its state, belongs to no set it recovers, and places its
/// own set of one (protocol item 26).
#[test]
fn a_newcomer_that_loses_its_state_beside_a_set_of_one_certifies_another() {
    let s = sweep(150..151, 3, Plant::None, true, true);
    assert_eq!((s.of_one, s.broken), (vec![150], vec![]));
}

/// Without placement, a voter that loses its state breaks the law only
/// where two first sets were certified, which placement never lets be.
#[test]
fn a_loss_of_state_drops_a_certified_set_only_beside_another_one() {
    for n in [3, 5, 7] {
        let s = sweep(0..300, n, Plant::None, false, true);
        assert_eq!(s.broken, s.split, "{n} workers");
    }
}

/// A voter that votes on the set its catch-up took, without recovering,
/// drops a certified set that is the only one certified.
#[test]
fn a_voter_that_does_not_recover_drops_a_certified_set() {
    let s = sweep(0..300, 5, Plant::SkipRecovery, false, true);
    assert!(s.broken.iter().any(|b| !s.split.contains(b)));
}

/// A voter that counts every member whose pin a move made, also one whose
/// moves start from its own first pin, drops a set that was used and grew.
#[test]
fn counting_pins_a_move_made_drops_a_certified_set() {
    assert!(!runs(0..300, 5, Plant::CountMoved).broken.is_empty());
}

/// A voter that pins a set it refused without a certificate of it lets a
/// dropped set be certified.
#[test]
fn pinning_a_refused_set_certifies_a_dropped_one() {
    assert!(!runs(0..300, 5, Plant::PinRefused).broken.is_empty());
}

/// A voter that counts a member not pinned that could still place the set
/// as one that never pins it drops a set that is then certified.
#[test]
fn counting_a_member_that_could_still_place_the_set_drops_a_certified_one() {
    assert!(!runs(0..300, 5, Plant::CountPlaceable).broken.is_empty());
}

/// What a candidate asks breaks nothing: one that places again while its
/// own voter is pinned to the dead set it asked, which the voter keeps,
/// certifies no dropped set and no second first set. Placing again once a
/// set is dead (rule 3) is for liveness alone. Only voters decide what is
/// granted (rules 1, 2 and 7), so no plant of a candidate's choice can be a
/// safety break; its liveness plant is `KeepDeadNamed` in the growth runs.
#[test]
fn a_candidate_that_places_again_breaks_nothing() {
    for n in [3, 5, 7] {
        let s = sweep(0..300, n, Plant::PlaceAgainPinned, true, true);
        assert_eq!((s.broken, s.apart), (vec![], vec![]), "{n} workers");
    }
}
