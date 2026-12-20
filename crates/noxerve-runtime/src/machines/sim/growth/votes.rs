//! The votes on the one object of a group that grows, as a hold's voters
//! and candidates take them (docs/protocol.md, section 9.5, voter set):
//! epochs, moves to a larger set, and voters that drop a first pin that no
//! majority of its set can grant. The laws of a run: one holder per epoch,
//! and every set held on is one first set or grew from it by moves.

use std::collections::{BTreeMap, BTreeSet};

use noxerve_placement::WorkerId;

use super::super::{Bus, Event};
use super::{HOLD, Plant, placed, ranked};
use crate::machines::{Input, pins};
use noxerve_membership::Status;

/// The voters that refused a first set, and the last set one of them named
/// instead.
type Refusal = (BTreeSet<WorkerId>, Option<Vec<WorkerId>>);

/// What a voter keeps across restarts, what its worker's candidate knows in
/// one start, and what the run saw of it.
#[derive(Clone, Debug, Default)]
pub(in crate::machines::sim) struct Vote {
    /// The set its pin grew from, if a move made its pin.
    pub(in crate::machines::sim) from: Option<Vec<WorkerId>>,
    /// The highest epoch it granted, or that a move brought it.
    promised: u64,
    /// The epoch it granted last, and to whom: it grants it again to that
    /// worker.
    last: (u64, WorkerId),
    /// The first sets it refused while pinned to another first set, and
    /// those it dropped: it never pins one of them.
    refused: BTreeSet<Vec<WorkerId>>,
    /// The first pins it dropped.
    pub(in crate::machines::sim) drops: u32,
    /// The candidate's epoch, and the highest it heard of.
    epoch: u64,
    highest: u64,
    /// The members of its voter's first pin that refused it, each pinned
    /// to another first set.
    elsewhere: BTreeSet<WorkerId>,
    /// Per first set its candidate asks in this call, the members of it
    /// that refused it, and the last set one of them named instead.
    refusing: BTreeMap<Vec<WorkerId>, Refusal>,
    /// Its last call was told that the set it asked is dead (rule 7).
    told: bool,
    /// The set it held on, or that a holder showed it a certificate of.
    certified: Option<Vec<WorkerId>>,
    /// The epochs it held, each with its set and the sets it knew of then.
    held: Vec<(u64, Vec<WorkerId>, BTreeSet<Vec<WorkerId>>)>,
    /// The moves it made, each from a set to a larger one.
    moves: Vec<(Vec<WorkerId>, Vec<WorkerId>)>,
    /// If it came back while it had not caught up: the workers its earlier
    /// starts stored or asked. One it knew nothing of was no part of its
    /// catch-up.
    back: Option<BTreeSet<WorkerId>>,
    /// The sets it held since, each with the workers down then and the
    /// sets it knew of.
    late: Vec<Late>,
    /// Each first set its voter pinned on a request.
    pinned: Vec<Pinned>,
    /// The sets it knew of: those its voter was pinned to, its candidate
    /// asked, or a voter or a catch-up named to it.
    heard: BTreeSet<Vec<WorkerId>>,
    /// The workers that asked it as they caught up: each is in its universe
    /// before the answer is read.
    askers: BTreeSet<WorkerId>,
    /// The workers its candidate knew of as it last asked for a set: its
    /// universe, and those that asked it.
    knew: BTreeSet<WorkerId>,
    /// The candidate's attempt under way, in one start.
    attempt: Option<Attempt>,
    /// The founder started a second group, started again while others
    /// were up (#171): the bus time, and the start that did.
    refounded: Option<(u64, u64)>,
    /// The bus time this start began, and the time its candidate first
    /// asked for a set in it: since then it waits.
    began: Option<u64>,
    asked_at: Option<u64>,
    /// Its program was told it cannot use the object while its own voter
    /// was still pinned to the set: the voter drops it on the same
    /// answers, and no person need force anything (rule 7).
    pub(in crate::machines::sim) mistold: Option<String>,
}

impl Vote {
    /// The founder starts a second group in its start `start`, at bus
    /// time `at`: see [`End::Refounded`].
    pub(in crate::machines::sim) fn refound(&mut self, at: u64, start: u64) {
        self.refounded = Some((at, start));
    }

    /// A start of its worker begins at bus time `at`, or, waiting to be
    /// admitted, goes on.
    pub(in crate::machines::sim) fn begin(&mut self, at: u64) {
        self.began.get_or_insert(at);
    }

    /// The bus time since which its worker waits in this start: since its
    /// candidate first asked for a set, or else since the start began.
    fn waits_since(&self) -> u64 {
        self.asked_at.or(self.began).unwrap_or(0)
    }

    /// Whether so many voters of the first set `set` refused it for good in
    /// this call that the rest are no majority: it is dead (rule 7).
    fn dead(&self, set: &Vec<WorkerId>) -> bool {
        let refusers = self.refusing.get(set).map_or(0, |(r, _)| r.len());
        refusers > 0 && set.len() - refusers <= set.len() / 2
    }

    /// Whether the voter refuses to pin `set`.
    pub(in crate::machines::sim) fn refuses(&self, set: &Vec<WorkerId>) -> bool {
        self.refused.contains(set) && self.certified.as_ref() != Some(set)
    }

    /// The vote after a restart: the voter's state and what the run saw.
    /// `back` gives the workers the earlier starts stored or asked, if it
    /// had not caught up.
    pub(in crate::machines::sim) fn restarted(&self, back: Option<BTreeSet<WorkerId>>) -> Self {
        let back = match (&self.back, back) {
            (Some(was), Some(now)) => Some(was | &now),
            (was, now) => now.or_else(|| was.clone()),
        };
        Self {
            from: self.from.clone(),
            promised: self.promised,
            last: self.last,
            refused: self.refused.clone(),
            drops: self.drops,
            held: self.held.clone(),
            moves: self.moves.clone(),
            back,
            late: self.late.clone(),
            pinned: self.pinned.clone(),
            heard: self.heard.clone(),
            askers: self.askers.clone(),
            refounded: self.refounded,
            mistold: self.mistold.clone(),
            ..Self::default()
        }
    }
}

/// A set held by a worker that came back while it had not caught up.
type Late = (Vec<WorkerId>, BTreeSet<WorkerId>, BTreeSet<Vec<WorkerId>>);

/// A first set a voter pinned on a request, and what it and the
/// candidate that asked knew then.
#[derive(Clone, Debug)]
struct Pinned {
    set: Vec<WorkerId>,
    /// The workers down or catching up then.
    absent: BTreeSet<WorkerId>,
    /// The sets the voter knew of then.
    heard: BTreeSet<Vec<WorkerId>>,
    /// The workers the candidate knew of as it asked.
    known: BTreeSet<WorkerId>,
}

/// A candidate's attempt, as the runtime's: it asks the voters of the set
/// it began with, round after round, until it fails or the worker's
/// candidate is replaced, which `refresh` does once the worker uses
/// another set.
#[derive(Clone, Debug, Default)]
struct Attempt {
    voters: Vec<WorkerId>,
    /// The voters that answered its last round with a later epoch.
    stale: BTreeSet<WorkerId>,
}

impl Attempt {
    /// Whether most of its voters refused its last round: the candidate is
    /// idle until the next.
    fn failed(&self) -> bool {
        self.stale.len() > self.voters.len() / 2
    }
}

/// A voter's answer to a request for a set and an epoch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::machines::sim) enum VoterAnswer {
    Granted,
    /// Pinned to the set, it promised this later epoch.
    Stale(u64),
    /// Pinned to another first set, which it names; or not pinned, and it
    /// names the set its worker used, or none (`pinned` false).
    Voters {
        set: Vec<WorkerId>,
        pinned: bool,
        placed: Vec<WorkerId>,
    },
    /// A move made its pin: the set, the one it grew from and the epoch
    /// the voter promised.
    Moved {
        set: Vec<WorkerId>,
        from: Vec<WorkerId>,
        promised: u64,
    },
}

/// How a run ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::machines::sim) enum End {
    /// Every worker used the object, by the laws.
    Whole,
    /// Two holders of one epoch, or sets of two first sets held on.
    Split(String),
    /// Two first sets held on, in the two shapes of protocol.md, section
    /// 13, item 26, case 1, which the agreed stem set closes: one held only
    /// by workers that were down when a worker held the other, which had
    /// come back while it had not caught up, and had known nothing of them;
    /// or a set of one, {m}, held by m, beside a set every voter of which
    /// pinned it while m was down or catching up. In both, each voter that
    /// pinned the other set on a request knew nothing of the first; and m
    /// pinned its set of one knowing nothing of the other, placed over
    /// every worker it knew of, those that had asked it too. Others may
    /// hold the set of one as well, such as a joiner that learned it from
    /// m, if none of them knew of the other set.
    Item26(String),
    /// A worker never used it, for a reason its program is told.
    Told(String),
    /// A worker never used it, and nothing tells why: its first view
    /// waits for a member that the group buried before it joined, which
    /// #172 closes: one declared dead, or down. Only this shape.
    Known(String),
    /// A worker never used it, and nothing tells why, in the one shape that
    /// #171 and #167 close: the founder, started again while the others were
    /// up in a group it could not see, started a second group (#171, which
    /// starts a group once). Each untold worker is on one side of that
    /// split: one whose view lacks the founder, or the founder, whose
    /// attempt asks voters that are all outside its view and so waits with
    /// no deadline (#167, which ends such an operation at once). The
    /// founder is up in the start that refounded, the untold workers are
    /// out of its view, and each began to wait after the refound.
    Refounded(String),
    /// A worker never used it, and nothing tells why.
    Untold(String),
    /// A program was told it cannot use the object until a person forces
    /// it, while its own voter was still pinned to the set it asked.
    Mistold(String),
}

impl Bus {
    /// Worker `id` asks the members of a set to grant it the object for a
    /// new epoch: a set it knows, or, once it settled, the one it places
    /// (voter set, rule 3).
    pub(in crate::machines::sim) fn try_use(&mut self, id: WorkerId) {
        let w = &self.workers[&id];
        if w.used.is_some() {
            return;
        }
        self.at(60, Event::Use(id));
        let w = &self.workers[&id];
        if !w.up {
            return;
        }
        // A set it knows it asks, settled or not, as the runtime's
        // `refresh` takes one; it places one only once settled (rule 4).
        let settled = w.pins().is_settled();
        let place = || settled.then(|| placed(self.salt, &w.pins().base(&[])));
        let Some(set) = self.set_known(id).or_else(place) else {
            return;
        };
        // Each attempt is a call of the program, which counts the refusals
        // afresh, as the runtime's `recount` does; what the last one was
        // told stays told.
        let told = self.first_sets(id);
        let w = self.workers.get_mut(&id).expect("a worker");
        w.vote.told = told;
        w.vote.refusing.clear();
        let w = &self.workers[&id];
        let askers = &w.vote.askers;
        let knew = w
            .pins()
            .universe()
            .into_iter()
            .chain(askers.iter().copied());
        let knew = knew.collect();
        let w = self.workers.get_mut(&id).expect("a worker");
        if w.asking.0 != set {
            w.vote.elsewhere.clear();
        }
        w.vote.knew = knew;
        w.vote.heard.insert(set.clone());
        w.vote.asked_at.get_or_insert(self.now);
        // An attempt under way with a set no longer used gives its round
        // up, and a new one asks the voters of the set used now, as the
        // runtime's `refresh` replaces an idle or attempting candidate. The
        // planted bug replaces only an idle one: an attempt under way goes
        // on asking the voters it began with, under the new set's name.
        let replace =
            w.vote.attempt.as_ref().is_none_or(|a| {
                a.voters != set && (self.plant != Plant::StaleAttempt || a.failed())
            });
        if replace {
            w.vote.attempt = Some(Attempt {
                voters: set.clone(),
                stale: BTreeSet::new(),
            });
        }
        let attempt = w.vote.attempt.as_mut().expect("an attempt");
        attempt.stale.clear();
        let voters = attempt.voters.clone();
        w.vote.epoch = w.vote.highest + 1;
        w.vote.highest = w.vote.epoch;
        w.asking = (set.clone(), BTreeSet::new());
        let epoch = w.vote.epoch;
        for &to in &voters {
            for _ in 0..self.copies() {
                let delay = self.rng.below(30);
                let set = set.clone();
                self.at(
                    delay,
                    Event::Propose {
                        from: id,
                        to,
                        set,
                        epoch,
                    },
                );
            }
        }
    }

    /// The set worker `id` asks without placing one, in the order of the
    /// runtime's hold: its voter's pin; one a voter named; the one its
    /// catch-up named, unless its voter refused it since; the one others
    /// advertise (rule 3).
    pub(in crate::machines::sim) fn set_known(&self, id: WorkerId) -> Option<Vec<WorkerId>> {
        let w = &self.workers[&id];
        let listed = || w.pins().hold_set(HOLD, |_| true).map(|p| p.set);
        let live = |set: &Vec<WorkerId>| !w.vote.dead(set);
        (w.chosen.clone())
            .or_else(|| w.named.clone())
            .or_else(|| listed().filter(|set| !w.vote.refuses(set) && live(set)))
            .or_else(|| self.advertised(id).filter(live))
    }

    /// The set that other workers in `id`'s view advertise, the one most of
    /// them name if they differ, and of those the least. A worker
    /// advertises its voter's pin once it is certified: it held on it, a
    /// holder showed it a certificate of it, or a move made it (rule 4).
    pub(in crate::machines::sim) fn advertised(&self, id: WorkerId) -> Option<Vec<WorkerId>> {
        let mut named: BTreeMap<Vec<WorkerId>, usize> = BTreeMap::new();
        for m in self.workers[&id].pins().view() {
            let x = &self.workers[&m];
            let certified = x.vote.from.is_some() || x.vote.certified == x.chosen;
            let shown = certified || self.plant == Plant::AdvertiseUncertified;
            if let Some(set) = x.chosen.clone().filter(|_| m != id && x.up && shown) {
                *named.entry(set).or_default() += 1;
            }
        }
        let most = named.values().copied().max()?;
        named
            .into_iter()
            .find(|(_, n)| *n == most)
            .map(|(set, _)| set)
    }

    /// Worker `to` is asked by `from`, which catches up: the asker is in its
    /// universe before the answer is read, unless the bug is planted.
    pub(in crate::machines::sim) fn asked(&mut self, to: WorkerId, from: WorkerId) {
        let w = self.workers.get_mut(&to).expect("a worker");
        w.vote.askers.insert(from);
        if self.plant != Plant::ForgetAsker {
            self.input(to, Input::Pins(pins::Input::Asked(from)));
        }
    }

    /// Voter `to` answers worker `from`'s request for `set` and `epoch`,
    /// once its worker caught up (rules 1 and 2).
    pub(in crate::machines::sim) fn propose(
        &mut self,
        from: WorkerId,
        to: WorkerId,
        set: Vec<WorkerId>,
        epoch: u64,
    ) {
        let salt = self.salt;
        if !self.workers[&to].up || self.workers[&to].pins().is_catching_up() {
            return;
        }
        // A request names the set: a worker not in it is no voter of it.
        if !set.contains(&to) {
            return;
        }
        let absent = self.absent();
        let known = self.workers[&from].vote.knew.clone();
        let w = self.workers.get_mut(&to).expect("a worker");
        // Rule 1: a voter not pinned decides by placement and its pin
        // alone, as the runtime's does, also if its worker used another set.
        let answer = {
            let placing = placed(salt, &w.pins().base(&set));
            let fits = placing == set;
            // A set it refused it pins only once a holder showed it a
            // certificate of it.
            let shown = w.vote.certified.as_ref() == Some(&set);
            let refused = !shown && w.vote.refused.contains(&set);
            if w.chosen.is_none() && fits && !refused {
                w.chosen = Some(set.clone());
                w.vote.from = None;
                w.vote.pinned.push(Pinned {
                    set: set.clone(),
                    absent,
                    heard: w.vote.heard.clone(),
                    known,
                });
                w.vote.heard.insert(set.clone());
            }
            let v = &mut w.vote;
            match (&w.chosen, &v.from) {
                (None, _) => VoterAnswer::Voters {
                    set: Vec::new(),
                    pinned: false,
                    placed: placing,
                },
                (Some(own), Some(grew)) if *own != set => VoterAnswer::Moved {
                    set: own.clone(),
                    from: grew.clone(),
                    promised: v.promised,
                },
                // Pinned to another first set, it never pins this one
                // (rule 7).
                (Some(own), None) if *own != set => {
                    v.refused.insert(set.clone());
                    VoterAnswer::Voters {
                        set: own.clone(),
                        pinned: true,
                        placed: Vec::new(),
                    }
                }
                _ if epoch > v.promised || v.last == (epoch, from) => {
                    v.promised = epoch;
                    v.last = (epoch, from);
                    VoterAnswer::Granted
                }
                _ => VoterAnswer::Stale(v.promised),
            }
        };
        for _ in 0..self.copies() {
            let delay = self.rng.below(30);
            let (set, answer) = (set.clone(), answer.clone());
            self.at(
                delay,
                Event::Proposed {
                    from: to,
                    to: from,
                    set,
                    epoch,
                    answer,
                },
            );
        }
    }

    /// Worker `to`'s candidate takes voter `from`'s answer to its request
    /// for `set` and `epoch`.
    pub(in crate::machines::sim) fn proposed(
        &mut self,
        from: WorkerId,
        to: WorkerId,
        set: Vec<WorkerId>,
        epoch: u64,
        answer: VoterAnswer,
    ) {
        // What the voter placed over, the worker places over too, as the
        // runtime's hold learns it from the answer.
        if let VoterAnswer::Voters { placed, .. } = &answer
            && !placed.is_empty()
            && self.workers[&to].up
        {
            self.input(to, Input::Pins(pins::Input::Seen(placed.clone())));
        }
        let plant = self.plant;
        let w = self.workers.get_mut(&to).expect("a worker");
        if !w.up || w.asking.0 != set || w.used.is_some() {
            return;
        }
        // Its voter's own first pin is the set it asks.
        let own_first = w.chosen.as_ref() == Some(&set) && w.vote.from.is_none();
        let mut elsewhere = false;
        // A voter still pinned to the set the asked one grew from missed
        // the move: the candidate installs it there (rule 6).
        let mut install = None;
        match answer {
            // The candidate counts a majority of the voters its attempt
            // asks.
            VoterAnswer::Granted if epoch == w.vote.epoch => {
                w.asking.1.insert(from);
                let asked = w
                    .vote
                    .attempt
                    .as_ref()
                    .map_or(set.len(), |a| a.voters.len());
                if w.asking.1.len() > asked / 2 {
                    self.hold(to, set, epoch);
                }
                return;
            }
            VoterAnswer::Granted => return,
            VoterAnswer::Stale(promised) => {
                w.vote.highest = w.vote.highest.max(promised);
                let current = epoch == w.vote.epoch;
                if let Some(a) = w.vote.attempt.as_mut().filter(|_| current) {
                    a.stale.insert(from);
                }
            }
            VoterAnswer::Voters { set: other, .. } => {
                if !other.is_empty() {
                    w.vote.heard.insert(other.clone());
                }
                // A set its own voter refused for good, or that this call
                // found dead, it does not take.
                if !other.is_empty() && !w.vote.refuses(&other) && !w.vote.dead(&other) {
                    w.named = Some(other.clone());
                }
                if w.chosen.as_ref() == Some(&set) && w.vote.from.as_ref() == Some(&other) {
                    install = Some((other, w.vote.promised));
                } else if other != set && (plant != Plant::IgnoreUnplaced || !other.is_empty()) {
                    let (refusers, instead) = w.vote.refusing.entry(set.clone()).or_default();
                    refusers.insert(from);
                    if !other.is_empty() {
                        *instead = Some(other.clone());
                    }
                    // A voter pinned to another set, one that used another,
                    // and one not pinned whose placement over a universe
                    // that only grows does not give this set: each never
                    // pins it.
                    elsewhere = true;
                }
            }
            VoterAnswer::Moved {
                set: grown,
                from: grew,
                promised,
            } => {
                w.vote.highest = w.vote.highest.max(promised);
                w.named = Some(grown.clone());
                w.vote.heard.extend([grown.clone(), grew.clone()]);
                // It installs the moves on its own voter (rule 6): one
                // pinned to nothing, or to a set inside the grown one.
                let inside =
                    |own: &Vec<WorkerId>| *own != grown && own.iter().all(|m| grown.contains(m));
                if w.chosen.as_ref().is_none_or(inside) {
                    w.chosen = Some(grown);
                    w.vote.from = Some(grew);
                    w.vote.promised = w.vote.promised.max(promised);
                } else if own_first && plant != Plant::IgnoreMoved {
                    // Pinned by moves that do not start from its own first
                    // pin, the voter never pins that set: it refuses it as
                    // one pinned to another first set does (rule 7).
                    let (refusers, instead) = w.vote.refusing.entry(set.clone()).or_default();
                    refusers.insert(from);
                    *instead = Some(grown);
                    elsewhere = true;
                }
            }
        }
        // The program is told as the refusal is counted, before its voter
        // drops the set on the same answers, as the runtime does.
        if self.first_sets(to) && self.workers[&to].chosen.as_ref() == Some(&set) {
            let w = self.workers.get_mut(&to).expect("a worker");
            w.vote
                .mistold
                .get_or_insert(format!("worker {to} told while pinned to {set:?}"));
        }
        let w = self.workers.get_mut(&to).expect("a worker");
        // A majority of its voter's first set is pinned to other first
        // sets, none of which ever pins this one: no majority of it ever
        // granted, nor ever will. The voter drops it (rule 7).
        if elsewhere && own_first {
            w.vote.elsewhere.insert(from);
            if w.vote.elsewhere.len() > set.len() / 2 && plant != Plant::KeepDeadPin {
                w.chosen = None;
                w.vote.refused.insert(set.clone());
                w.vote.drops += 1;
                w.vote.elsewhere.clear();
            }
        }
        // A set a voter named is dead, and its own voter is free: it
        // places again if that gives another set (rule 3).
        let salt = self.salt;
        let w = self.workers.get_mut(&to).expect("a worker");
        let stuck = w.vote.dead(&set);
        let own = w.chosen.as_ref() == Some(&set) || w.vote.refused.contains(&set);
        if stuck
            && !own
            && w.named.as_ref() == Some(&set)
            && placed(salt, &w.pins().base(&[])) != set
            && plant != Plant::KeepDeadNamed
        {
            w.named = None;
        }
        if let Some((grew, promised)) = install {
            let v = self.workers.get_mut(&from).expect("a worker");
            if v.up && v.chosen.as_ref() == Some(&grew) {
                v.vote.heard.insert(set.clone());
                v.chosen = Some(set);
                v.vote.from = Some(grew);
                v.vote.promised = v.vote.promised.max(promised);
            }
        }
    }

    /// Worker `id` holds the object for `epoch` on `set`: it used it. The
    /// members pinned to the set learn it is certified, and the holder
    /// moves it to a larger set if placement gives one.
    fn hold(&mut self, id: WorkerId, set: Vec<WorkerId>, epoch: u64) {
        let down = (self.workers.iter()).filter(|(_, x)| !x.up);
        let down: BTreeSet<WorkerId> = down.map(|(&x, _)| x).collect();
        let w = self.workers.get_mut(&id).expect("a worker");
        w.used = Some(set.clone());
        let heard = w.vote.heard.clone();
        w.vote.held.push((epoch, set.clone(), heard));
        if w.vote.back.is_some() {
            let heard = w.vote.heard.clone();
            w.vote.late.push((set.clone(), down, heard));
        }
        w.vote.certified = Some(set.clone());
        for x in self.workers.values_mut() {
            if x.up && (x.chosen.as_ref() == Some(&set) || x.asking.0 == set) {
                x.vote.certified = Some(set.clone());
            }
        }
        self.grow(id, set, epoch);
    }

    /// The holder `id` of `set` moves it to a larger one, as placement
    /// over its universe gives: the set with the best ranked others, once a
    /// majority of the set is pinned to it and up, and a majority of the
    /// larger one is up and caught up. Those up take the larger set with
    /// the epochs granted; those down keep the smaller one until they ask.
    fn grow(&mut self, id: WorkerId, set: Vec<WorkerId>, epoch: u64) {
        let base = self.workers[&id].pins().base(&set);
        let k = base.len().clamp(1, 5);
        let k = if k.is_multiple_of(2) { k - 1 } else { k };
        if set.len() >= k {
            return;
        }
        let mut grown = set.clone();
        for w in ranked(self.salt, &base) {
            if grown.len() == k {
                break;
            }
            if !grown.contains(&w) {
                grown.push(w);
            }
        }
        grown.sort_unstable();
        let on = |m: &&WorkerId| {
            let x = &self.workers[*m];
            x.up && x.chosen.as_ref() == Some(&set)
        };
        let ready = |m: &&WorkerId| {
            let x = &self.workers[*m];
            x.up && !x.pins().is_catching_up()
        };
        let frozen = set.iter().filter(on).count() > set.len() / 2;
        if !frozen || grown.iter().filter(ready).count() <= grown.len() / 2 {
            return;
        }
        let floor = (set.iter().filter(on))
            .map(|m| self.workers[m].vote.promised)
            .fold(epoch, u64::max);
        for m in &grown {
            let x = self.workers.get_mut(m).expect("a worker");
            let inside =
                |own: &Vec<WorkerId>| *own != grown && own.iter().all(|o| grown.contains(o));
            if x.up && x.chosen.as_ref().is_none_or(inside) {
                x.vote.heard.extend([set.clone(), grown.clone()]);
                x.chosen = Some(grown.clone());
                x.vote.from = Some(set.clone());
                x.vote.promised = x.vote.promised.max(floor);
            }
        }
        let w = self.workers.get_mut(&id).expect("a worker");
        w.vote.moves.push((set, grown));
    }

    /// The voter of worker `id` learned `set` as it caught up: a set that a
    /// move made comes with the moves, as it installs them (rule 6).
    pub(in crate::machines::sim) fn learned(
        &mut self,
        id: WorkerId,
        set: Vec<WorkerId>,
        grew: Vec<WorkerId>,
    ) {
        let floor = (self.workers.values())
            .filter(|x| x.chosen.as_ref() == Some(&set))
            .map(|x| x.vote.promised)
            .max()
            .unwrap_or(0);
        let w = self.workers.get_mut(&id).expect("a worker");
        w.vote.heard.insert(set.clone());
        w.vote
            .heard
            .extend(Some(grew.clone()).filter(|g| !g.is_empty()));
        w.chosen = Some(set);
        if !grew.is_empty() {
            w.vote.from = Some(grew);
            w.vote.promised = w.vote.promised.max(floor);
        }
    }

    /// As if worker `m` had been up and caught up whenever a voter pinned a
    /// set on a request.
    #[cfg(test)]
    pub(in crate::machines::sim) fn place_at_pins(&mut self, m: WorkerId) {
        for w in self.workers.values_mut() {
            for pin in &mut w.vote.pinned {
                pin.absent.remove(&m);
            }
        }
    }

    /// The workers down or catching up.
    fn absent(&self) -> BTreeSet<WorkerId> {
        let absent = |x: &&super::Worker| !x.up || x.pins().is_catching_up();
        (self.workers.iter())
            .filter(|(_, x)| absent(x))
            .map(|(&x, _)| x)
            .collect()
    }

    /// How the run ended: by the laws, and else whether every worker used
    /// the object, or one waits, and for what.
    pub(in crate::machines::sim) fn end(&self) -> End {
        if let Some(why) = self.workers.values().find_map(|w| w.vote.mistold.clone()) {
            return End::Mistold(why);
        }
        let mut holders: BTreeMap<u64, BTreeSet<(WorkerId, &Vec<WorkerId>)>> = BTreeMap::new();
        let mut grew: BTreeMap<&Vec<WorkerId>, &Vec<WorkerId>> = BTreeMap::new();
        for (&id, w) in &self.workers {
            for (epoch, set, _) in &w.vote.held {
                holders.entry(*epoch).or_default().insert((id, set));
            }
            for (from, to) in &w.vote.moves {
                grew.insert(to, from);
            }
        }
        let first = |set: &Vec<WorkerId>| {
            let mut set = set.clone();
            while let Some(from) = grew.get(&set) {
                set = (*from).clone();
            }
            set
        };
        let firsts: BTreeSet<Vec<WorkerId>> = (holders.values().flatten())
            .map(|(_, set)| first(set))
            .collect();
        let twice: Vec<_> = holders.iter().filter(|(_, h)| h.len() > 1).collect();
        if firsts.len() > 1 || !twice.is_empty() {
            let why = format!("first sets {firsts:?}, epochs {twice:?}");
            // The holders of each first set.
            let of = |f: &Vec<WorkerId>| -> BTreeSet<WorkerId> {
                let held = |(_, s): &&(WorkerId, &Vec<WorkerId>)| first(s) == *f;
                (holders.values().flatten())
                    .filter(held)
                    .map(|(w, _)| *w)
                    .collect()
            };
            // Each epoch held twice is held on the two first sets.
            let apart = twice.iter().all(|(_, h)| {
                let sets: BTreeSet<_> = h.iter().map(|(_, s)| first(s)).collect();
                sets.len() == h.len()
            });
            // Whether sets a worker knew of name `f`, or one grown from it.
            let knows = |heard: &BTreeSet<Vec<WorkerId>>, f: &Vec<WorkerId>| {
                heard.iter().any(|s| first(s) == *f)
            };
            // The first sets voters pinned on a request, by first set.
            let pins = |f: &Vec<WorkerId>| -> Vec<&Pinned> {
                (self.workers.values())
                    .flat_map(|w| &w.vote.pinned)
                    .filter(|p| first(&p.set) == *f)
                    .collect()
            };
            // The cause of case 1, not only its shape: every voter that
            // pinned `f` on a request knew nothing of `x` then. A voter that
            // knew of it and pinned another all the same is no case of
            // item 26.
            let blind =
                |f: &Vec<WorkerId>, x: &Vec<WorkerId>| pins(f).iter().all(|p| !knows(&p.heard, x));
            let item_26 = firsts.len() == 2
                && apart
                && firsts.iter().any(|x| {
                    let only = of(x);
                    let other = firsts.iter().find(|y| *y != x).expect("two sets");
                    only.is_disjoint(&of(other))
                        && blind(other, x)
                        && (self.workers.values()).any(|w| {
                            let knew = w.vote.back.as_ref();
                            let late = w.vote.late.iter();
                            knew.is_some_and(|k| k.is_disjoint(&only))
                                && late.into_iter().any(|(s, down, heard)| {
                                    first(s) == *other && only.is_subset(down) && !knows(heard, x)
                                })
                        })
                });
            // Or a set of one, {m}, beside a set that every voter pinned
            // on a request while m was down or catching up, knowing nothing
            // of {m}: m could name its set to none of them (case 1, the set
            // of one). And m pinned {m} knowing nothing of the other set,
            // on a request of its own that placed a set of one over every
            // worker it knew of, those that asked it as they caught up too:
            // one that asked it is in its universe before it is answered.
            let set_of_one = firsts.len() == 2
                && apart
                && firsts.iter().any(|one| {
                    let [m] = one[..] else {
                        return false;
                    };
                    let other = firsts.iter().find(|y| *y != one).expect("two sets");
                    let alone = |p: &&Pinned| {
                        let known = p.known.iter().copied().chain([m]).collect();
                        !knows(&p.heard, other) && placed(self.salt, &known) == *one
                    };
                    let (others, ones) = (pins(other), pins(one));
                    // Others may hold it too, on m's grant, as a joiner
                    // that learned it from m: none knowing of the other.
                    // The agreed stem set closes this shape too (#107).
                    let held = (self.workers.iter()).flat_map(|(&w, x)| {
                        (x.vote.held.iter())
                            .filter(|h| h.1 == *one)
                            .map(move |h| (w, &h.2))
                    });
                    let held: Vec<_> = held.collect();
                    other.contains(&m)
                        && held.iter().any(|(w, _)| *w == m)
                        && held.iter().all(|(_, heard)| !knows(heard, other))
                        && !others.is_empty()
                        && others.iter().all(|p| p.absent.contains(&m))
                        && blind(other, one)
                        && ones.iter().all(alone)
                });
            return if item_26 || set_of_one {
                End::Item26(why)
            } else {
                End::Split(why)
            };
        }
        let waiting: Vec<WorkerId> = (self.workers.iter())
            .filter(|(_, w)| w.used.is_none())
            .map(|(&w, _)| w)
            .collect();
        if waiting.is_empty() {
            return End::Whole;
        }
        let used: BTreeMap<_, _> = (self.workers.iter()).map(|(w, x)| (w, &x.used)).collect();
        let what = format!("{used:?}, gone {:?}, waiting {waiting:?}", self.gone);
        // It waits for a worker that never comes back, or on a first set
        // that only a stem set reconciles with the one others hold on.
        let gone = |w: WorkerId| self.gone.is_some_and(|g| w == g || self.waits_for(w, g));
        let dead = |w: WorkerId| self.first_sets(w) || self.workers[&w].vote.told;
        // Its catch-up is told of only while it knows no set to ask, as the
        // runtime's `HoldError::CatchingUp` is.
        let catch_up = |w: WorkerId| self.catch_up_blocked(w) && self.set_known(w).is_none();
        let told = |w: &WorkerId| gone(*w) || catch_up(*w) || dead(*w);
        let by = |why: &dyn Fn(WorkerId) -> bool| -> Vec<WorkerId> {
            waiting
                .iter()
                .copied()
                .filter(|&w| !gone(w) && why(w))
                .collect()
        };
        let what = format!(
            "{what}, catching up {:?}, dead set {:?}",
            by(&catch_up),
            by(&dead)
        );
        let untold: Vec<_> = waiting.into_iter().filter(|w| !told(w)).collect();
        // A member the group declared dead or left, as some worker's
        // membership records it, or one that is down.
        let dead = |m: &WorkerId| {
            let status = |x: &super::Worker| {
                let view = x.core.machine.view.as_ref();
                view.and_then(|v| v.membership().status(*m))
            };
            let buried = |x| matches!(status(x), Some(Status::Dead | Status::Left));
            !self.workers[m].up || self.workers.values().any(buried)
        };
        // A first view held back by a member buried before the join, of
        // which the program is not told (#172): each listed member the
        // membership has no record of was declared dead, or is down.
        let buried = |w: &WorkerId| {
            let x = &self.workers[w];
            let view = x.core.machine.view.as_ref();
            let unrecorded = view.map(|v| v.unrecorded()).unwrap_or_default();
            let held = x.up && !x.pins().is_catching_up() && !x.pins().is_settled();
            held && !unrecorded.is_empty() && unrecorded.iter().all(dead)
        };
        // The founder's second group (#171), and its attempt that asks
        // voters all outside its view (#167). The founder is still in the
        // start that refounded, up: the second group stands at the end. Each
        // untold worker began to wait after the refound.
        let founder = &self.workers[&1];
        let refound = (founder.vote.refounded)
            .filter(|&(_, start)| founder.up && founder.incarnation == start);
        // The refound came before the wait it excuses.
        let after =
            |w: &WorkerId| refound.is_some_and(|(at, _)| at <= self.workers[w].vote.waits_since());
        let apart = |w: &WorkerId| {
            let x = &self.workers[w];
            let view = x.pins().view();
            if *w != 1 {
                // Apart from the founder's group: neither sees the other.
                return !view.contains(&1) && !founder.pins().view().contains(w);
            }
            let set = (x.chosen.as_ref()).filter(|_| x.asking.0.is_empty());
            let set = set.unwrap_or(&x.asking.0);
            !set.is_empty() && set.iter().all(|m| *m == 1 || !view.contains(m))
        };
        if untold.is_empty() {
            End::Told(what)
        } else if untold.iter().all(|w| after(w) && apart(w)) {
            End::Refounded(format!("{what}, a second group of the founder {untold:?}"))
        } else if untold.iter().all(buried) {
            End::Known(format!("{what}, held back by a buried member {untold:?}"))
        } else {
            End::Untold(format!("{what}, untold {untold:?}"))
        }
    }

    /// Whether worker `id` asks a first set that so many of its voters
    /// refuse for good that the rest are no majority, while its own voter
    /// refused it, or while it is no voter of it and places it again: its
    /// program is told (rule 7). Its own voter pinned to it drops it on the
    /// same answers.
    fn first_sets(&self, id: WorkerId) -> bool {
        let w = &self.workers[&id];
        let set = &w.asking.0;
        let moved = w.chosen.as_ref() == Some(set) && w.vote.from.is_some();
        if set.is_empty() || moved {
            return false;
        }
        let stuck = w.vote.dead(set);
        // Its own voter pinned to the set drops it on the same answers;
        // the planted bug tells all the same.
        let pinned = w.chosen.as_ref() == Some(set);
        // A worker outside the set, whose voter never refuses it, is told
        // once it places it again: the same refusals prove it dead.
        let outside = !set.contains(&id)
            && placed(self.salt, &w.pins().base(&[])) == *set
            && self.plant != Plant::SilentNonVoter;
        let told = match self.plant {
            Plant::TellWhilePinned => pinned || w.vote.refused.contains(set),
            _ => !pinned && (w.vote.refuses(set) || outside),
        };
        stuck && told
    }

    /// The most first pins one voter dropped.
    pub(in crate::machines::sim) fn drops(&self) -> u32 {
        self.workers
            .values()
            .map(|w| w.vote.drops)
            .max()
            .unwrap_or(0)
    }
}
