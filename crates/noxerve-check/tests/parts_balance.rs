//! How the seats of the deciders spread over a group, by the real rules
//! ([`Seats`]), from 1 to 3,000 workers.
//!
//! Workers join, leave in good order and are lost, many at a time, and the
//! number of those that keep state, the candidates, rises and falls. In each
//! round every worker plans from a part map that is up to [`OLD`] rounds
//! old, all at once, so many ask for the same seats, and of two moves of a
//! part one wins. Some movers are gone after a worker agreed to a seat, and
//! some come late, also after that worker left.
//!
//! It has to come to rest, with no seat left to fill, no worker above its
//! bound, and so none above twice the mean; also while workers differ about
//! who is a candidate, though then without the bound. No seat is ever given
//! to a worker that went.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::num::NonZeroU32;

use noxerve_check::parts_model::SplitMix;
use noxerve_placement::WorkerId;
use noxerve_replication::parts::seats::{Around, DECIDERS, Plan, Seats, bound};
use noxerve_replication::parts::{Deciders, Part};

const PARTS: NonZeroU32 = NonZeroU32::new(1024).unwrap();

/// How many rounds old a worker's map may be.
const OLD: usize = 4;

/// The part map as it was in one round: each part's deciders, and from
/// them each worker's seats.
struct Map {
    deciders: Vec<Deciders>,
    load: HashMap<WorkerId, usize>,
}

/// A worker's view: the candidates, by rank for each part.
type Ranked = Vec<Vec<WorkerId>>;

/// A move that a worker asks for: from which number of the part's deciders.
#[derive(Clone)]
struct Asked {
    by: WorkerId,
    part: Part,
    number: u64,
    plan: Plan,
}

struct Group {
    rng: SplitMix,
    /// In the order of their numbers: the first ones are candidates.
    live: Vec<WorkerId>,
    /// How many candidates there are: in the eyes of one half of the
    /// workers, and of the other.
    keepers: [usize; 2],
    gone: BTreeSet<WorkerId>,
    leaving: BTreeSet<WorkerId>,
    seats: HashMap<WorkerId, Seats>,
    deciders: Vec<Deciders>,
    views: [Ranked; 2],
    /// Who had no room, by the one that asked, until the map changes.
    refused: HashMap<(WorkerId, Part), BTreeSet<WorkerId>>,
    /// Who refused a seat that it had to take, until the view changes.
    unwilling: HashMap<WorkerId, BTreeSet<WorkerId>>,
    maps: VecDeque<Map>,
    late: Vec<Asked>,
    next: WorkerId,
    moves: usize,
    closed: usize,
}

impl Group {
    fn new(seed: u64) -> Self {
        let deciders = vec![Deciders::founding(1); PARTS.get() as usize];
        let mut seats = Seats::new(1, PARTS);
        for (p, d) in (0..).zip(&deciders) {
            seats.settled(p, d);
        }
        let mut group = Self {
            rng: SplitMix(seed),
            live: vec![1],
            keepers: [usize::MAX; 2],
            gone: BTreeSet::new(),
            leaving: BTreeSet::new(),
            seats: HashMap::from([(1, seats)]),
            deciders,
            views: Default::default(),
            refused: HashMap::new(),
            unwilling: HashMap::new(),
            maps: VecDeque::new(),
            late: Vec::new(),
            next: 2,
            moves: 0,
            closed: 0,
        };
        group.viewed();
        group
    }

    fn keep(&mut self, keepers: [usize; 2]) {
        self.keepers = keepers;
        self.viewed();
    }

    fn join(&mut self, n: usize) {
        for _ in 0..n {
            let w = self.next;
            self.next += 1;
            self.live.push(w);
            self.seats.insert(w, Seats::new(w, PARTS));
        }
        self.viewed();
    }

    /// `n` workers are lost: never half or more of a part's deciders, which
    /// is the assumption under which the part lives.
    fn lose(&mut self, n: usize) {
        for _ in 0..n {
            let i = self.rng.below(self.live.len());
            let w = self.live[i];
            let too_many = |d: &Deciders| {
                let dead = |m: &&WorkerId| **m == w || self.gone.contains(m);
                let dead = d.members.iter().filter(dead).count();
                d.holds(w) && d.members.len() - dead < d.majority()
            };
            if !self.deciders.iter().any(too_many) {
                self.live.remove(i);
                self.gone.insert(w);
                self.seats.remove(&w);
            }
        }
        self.viewed();
    }

    fn leave(&mut self, n: usize) {
        for _ in 0..n {
            let w = self.live.remove(self.rng.below(self.live.len()));
            self.leaving.insert(w);
            self.seats.get_mut(&w).expect("a worker").leave();
        }
        self.viewed();
    }

    /// The view changed: ranks anew, and forgets who refused.
    fn viewed(&mut self) {
        let of = |keepers: usize| {
            let candidates = &self.live[..keepers.min(self.live.len())];
            let rank = |p: Part| {
                let seed = |w: WorkerId| (w << 20) ^ u64::from(p);
                let mut all = candidates.to_vec();
                all.sort_by_cached_key(|&w| SplitMix(seed(w)).next());
                all
            };
            (0..PARTS.get()).map(rank).collect()
        };
        self.views = self.keepers.map(of);
        self.unwilling.clear();
        self.snapshot();
    }

    fn view(&self, w: WorkerId) -> &Ranked {
        &self.views[(w % 2) as usize]
    }

    fn snapshot(&mut self) {
        let mut load = HashMap::new();
        for d in &self.deciders {
            for &w in &d.members {
                *load.entry(w).or_default() += 1;
            }
        }
        self.maps.push_front(Map {
            deciders: self.deciders.clone(),
            load,
        });
        self.maps.truncate(OLD);
        if self.maps.get(1).is_none_or(|m| m.deciders != self.deciders) {
            self.refused.clear();
        }
    }

    /// What `w` asks for now, by its view and its map.
    fn plans(&self, w: WorkerId, map: &Map) -> Vec<Asked> {
        let none = BTreeSet::new();
        // Its own parts it knows itself, unless it missed an install.
        let deciders = |p: Part| {
            let seen = &map.deciders[p as usize];
            let now = &self.deciders[p as usize];
            if seen.holds(w) { seen } else { now }
        };
        // Whoever refused a seat that it had to take is no candidate.
        let unwilling = self.unwilling.get(&w);
        let willing = |all: &Vec<WorkerId>| {
            let out = |c: &WorkerId| unwilling.is_some_and(|u| u.contains(c));
            all.iter().copied().filter(|c| !out(c)).collect()
        };
        let own: Option<Ranked> = unwilling.map(|_| self.view(w).iter().map(willing).collect());
        let ranked = own.as_ref().unwrap_or(self.view(w));
        let around = |p: Part| Around {
            candidates: &ranked[p as usize],
            gone: &self.gone,
            refused: self.refused.get(&(w, p)).unwrap_or(&none),
        };
        let load = |w| map.load.get(&w).copied().unwrap_or(0);
        let seats = &self.seats[&w];
        let mut plans = seats.gives(|p| (deciders(p), around(p)), load);
        let held = (0..PARTS.get()).filter(|&p| self.deciders[p as usize].holds(w));
        for p in held {
            plans.extend(
                seats
                    .plan(p, deciders(p), around(p), load)
                    .map(|plan| (p, plan)),
            );
        }
        let asked = |(part, plan)| Asked {
            by: w,
            part,
            number: deciders(part).number,
            plan,
        };
        plans.into_iter().map(asked).collect()
    }

    /// All workers plan at once, and then their moves go through in a
    /// random order. Returns whether anything was asked for or late.
    fn round(&mut self) -> bool {
        let mut asked = std::mem::take(&mut self.late);
        let workers: Vec<WorkerId> = self.live.iter().chain(&self.leaving).copied().collect();
        for &w in &workers {
            let map = self.rng.below(self.maps.len());
            asked.extend(self.plans(w, &self.maps[map]));
        }
        let busy = !asked.is_empty();
        while !asked.is_empty() {
            let one = asked.swap_remove(self.rng.below(asked.len()));
            self.take(one);
        }
        for w in workers {
            if self.leaving.contains(&w) || !self.view(w)[0].contains(&w) {
                self.close(w);
            }
        }
        self.snapshot();
        busy
    }

    /// `w` closes the seats that it agreed to.
    fn close(&mut self, w: WorkerId) {
        let open: Vec<Part> = self.seats[&w].agreed().collect();
        for p in open {
            let now = &self.deciders[p as usize];
            let next = Deciders::new(now.number + 1, now.members.iter().copied());
            self.closed += 1;
            self.install(p, next);
        }
    }

    fn take(&mut self, asked: Asked) {
        let Asked {
            by,
            part,
            number,
            ref plan,
        } = asked;
        let before = &self.deciders[part as usize];
        if before.number != number {
            return;
        }
        let joins = plan.to.iter().copied().find(|&j| !before.holds(j));
        if let Some(joins) = joins {
            let candidates = &self.views[(joins % 2) as usize][part as usize];
            let Some(seats) = self.seats.get_mut(&joins) else {
                return;
            };
            if !seats.takes(part, number, plan.must, candidates) {
                let full = seats.agreed().next().is_some();
                match plan.must {
                    true => self.unwilling.entry(by).or_default().insert(joins),
                    false => self.refused.entry((by, part)).or_default().insert(joins),
                };
                if full {
                    self.close(joins);
                }
                return;
            }
        }
        match self.rng.below(16) {
            // The mover is gone, and the seat stays agreed to.
            0 => {}
            1 => self.late.push(asked),
            _ => {
                let next = Deciders::new(number + 1, asked.plan.to);
                self.moves += 1;
                self.install(part, next);
            }
        }
    }

    fn install(&mut self, part: Part, next: Deciders) {
        for w in &next.members {
            let known = self.seats.contains_key(w) || self.gone.contains(w);
            assert!(known, "worker {w} went, and gets a seat");
        }
        for seats in self.seats.values_mut() {
            seats.settled(part, &next);
        }
        self.deciders[part as usize] = next;
    }

    /// Runs until nobody asks for a move, also from an up-to-date map.
    fn rest(&mut self, what: &str) {
        (self.moves, self.closed) = (0, 0);
        let (mut rounds, mut quiet) = (0, 0);
        while quiet <= OLD {
            quiet = if self.round() { 0 } else { quiet + 1 };
            rounds += 1;
            assert!(
                rounds < 1_000,
                "{what}: it does not come to rest, after {} moves and {} closed",
                self.moves,
                self.closed
            );
            let stopped = |w: &WorkerId| self.seats[w].is_vacated();
            let went: Vec<_> = self.leaving.iter().copied().filter(stopped).collect();
            for w in went {
                self.leaving.remove(&w);
                self.seats.remove(&w);
            }
        }
        assert!(self.leaving.is_empty(), "{what}: one can't leave");
        let seats: usize = self.deciders.iter().map(|d| d.members.len()).sum();
        let count = |w: &WorkerId| self.seats[w].count();
        let busiest = self.live.iter().map(count).max().unwrap_or_default();
        let n = self.live.len();
        for d in &self.deciders {
            assert!(d.members.iter().all(|w| self.live.contains(w)));
            assert_eq!(d.members.len(), n.min(DECIDERS), "{what}: a seat is empty");
        }
        let [keepers, other] = self.keepers.map(|k| k.min(n));
        eprintln!(
            "{what}: {n} workers, {keepers} of them candidates, {} moves and {} closed in \
             {rounds} rounds, busiest {busiest}, mean {:.2}",
            self.moves,
            self.closed,
            seats as f64 / keepers.max(1) as f64
        );
        if keepers != other || keepers == 0 {
            return;
        }
        assert!(
            busiest <= bound(PARTS, keepers).min(PARTS.get() as usize),
            "{what}"
        );
        assert!(
            busiest * keepers <= 2 * seats,
            "{what}: above twice the mean"
        );
        let (_, others) = self.live.split_at(keepers);
        assert!(others.iter().all(|w| self.seats[w].is_vacated()), "{what}");
    }
}

#[test]
fn seats_come_to_rest_from_one_worker_to_three_thousand() {
    let mut group = Group::new(1);
    group.rest("the founder");
    for n in [2, 3, 4, 5, 7, 10, 30, 100, 300, 1_000, 3_000] {
        group.join(n - group.live.len());
        group.rest("joined");
    }
    for n in [300, 1_700, 900, 90] {
        group.leave(n);
        group.rest("left in good order");
    }
}

#[test]
fn seats_come_to_rest_one_worker_at_a_time() {
    let mut group = Group::new(2);
    for _ in 1..16 {
        group.join(1);
        group.rest("one joined");
    }
    while group.live.len() > 1 {
        group.leave(1);
        group.rest("one left");
    }
}

#[test]
fn seats_come_to_rest_after_losses() {
    let mut group = Group::new(3);
    for n in [6, 24, 70] {
        group.join(n);
        group.rest("joined");
        group.join(n / 3);
        group.lose(n / 6);
        group.leave(n / 6);
        group.rest("some joined, left and were lost at once");
    }
}

/// A thousand workers with nothing to do shrink to the three that keep the
/// state, and the others stop.
#[test]
fn a_group_shrinks_to_the_workers_that_keep_its_state() {
    let mut group = Group::new(4);
    group.join(999);
    for keepers in [1_000, 100, 3, 5, 7, 30, 3] {
        group.keep([keepers; 2]);
        group.rest("the candidates changed");
    }
    let idle = group.live.split_off(3);
    for w in &idle {
        assert!(group.seats.remove(w).expect("a worker").is_vacated());
    }
    group.viewed();
    group.rest("the others stopped");
}

/// Two halves of the group differ about who is a candidate: it comes to
/// rest, no part gets fewer deciders, also if nobody takes itself for a
/// candidate, and once they agree the bound holds again.
#[test]
fn workers_may_differ_about_who_keeps_the_state() {
    let mut group = Group::new(5);
    group.join(59);
    for keepers in [[3, 30], [30, 3], [3, 4], [0, 60], [0, 0], [60, 5]] {
        group.keep(keepers);
        group.rest("two views");
        group.keep([keepers[1].max(3); 2]);
        group.rest("one view");
    }
}
