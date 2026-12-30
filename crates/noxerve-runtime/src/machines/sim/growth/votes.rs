//! The votes on the one object of a group that grows, as a hold's voters
//! and candidates take them (docs/protocol.md, section 9.5, voter set):
//! epochs, moves to a larger set, and voters that drop a first pin that no
//! majority of its set can grant. The laws of a run: one holder per epoch,
//! and every set held on is one first set or grew from it by moves.

use std::collections::{BTreeMap, BTreeSet};

use noxerve_placement::WorkerId;
use noxerve_replication::sets::on_lineage;

use super::super::{Bus, Event};
use super::{HOLD, Plant, placed, ranked};
use crate::machines::{Input, pins};

/// The voters that refused a first set, and the last set one of them named
/// instead.
type Refusal = (BTreeSet<WorkerId>, Option<Vec<WorkerId>>);

mod end;
mod in_use;
#[cfg(test)]
mod scripted;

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
    /// Its last call was told that the set it asked is dead (rule 7), or
    /// that it knows two first sets in use (rule 3).
    told: bool,
    /// The first sets voters answered they stand on, each with them.
    named_by: BTreeMap<Vec<WorkerId>, BTreeSet<WorkerId>>,
    /// The first sets in use it knew of in this start, each with the
    /// number of answers its voter gave before; and that number.
    learned: BTreeMap<Vec<WorkerId>, u64>,
    answers: u64,
    /// Those it forgot as it started again before its voter answered
    /// once, and the sets it granted or held on since it forgot one.
    forgot: BTreeSet<Vec<WorkerId>>,
    since: BTreeSet<Vec<WorkerId>>,
    /// The sets voters answered it moves grew from, in this start.
    grew: BTreeSet<Vec<WorkerId>>,
    /// The sets that moves of another lineage than its own grew from, which
    /// voters answered a move of its with, in this start.
    lineages: BTreeSet<Vec<WorkerId>>,
    /// The sets it held on, each with the first sets it knew in use then.
    knowing: Vec<(Vec<WorkerId>, Vec<Vec<WorkerId>>)>,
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
    /// were up: the bus time, and the start that did.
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
            forgot: self.forgets(),
            knowing: self.knowing.clone(),
            since: self.since.clone(),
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
    /// The workers down or catching up then, or out of the voter's view.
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
    /// waits for a member that the group buried before it joined, of which
    /// its program is not told yet: one declared dead, or down. Only this
    /// shape. The view machine's test of a member buried before a join
    /// scripts it.
    Known(String),
    /// A worker never used it, and nothing tells why, in the one shape that
    /// a group started once, and an operation that ends at once when it
    /// can reach none it asks, close: the founder, started again while the
    /// others were up in a group it could not see, started a second group. Each untold worker is on one side of that
    /// split: one whose view lacks the founder, or the founder, whose
    /// attempt asks voters that are all outside its view and so waits with
    /// no deadline. The
    /// founder is up in the start that refounded, the untold workers are
    /// out of its view, and each began to wait after the refound.
    Refounded(String),
    /// A worker never used it, in limbo: admitted by a start that ended
    /// before the list of workers came, of a worker that never started
    /// again, so that nothing tells it that start is gone and it never
    /// joins again. Its program is told whom it waits for. The open limit
    /// of docs/protocol.md, section 9.7, counted apart.
    Limbo(String),
    /// A worker never used it, as nobody could admit it, nor any start it
    /// depended on, none of which could start a group: set to fail, its
    /// join failed, and its program is told. `back` if the founder came
    /// back in the run; `down` if no start its set reached ran in a group
    /// when it failed, as the runtime's `fail` says, which a short crash of
    /// every address it has brings about. Back and not down is wrong: a
    /// group it reached was there to admit it.
    Unadmitted { back: bool, down: bool, why: String },
    /// As [`End::Unadmitted`], of a worker set to wait: it goes on asking
    /// addresses that never admit it, as the runtime's `wait` says, and
    /// nothing tells its program. `back` if the founder came back; `down`
    /// if no start its set reaches runs in a group. Back and not down is
    /// wrong.
    Waiting { back: bool, down: bool, why: String },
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
        if !self.workers[&id].up {
            return;
        }
        self.learn_in_use(id);
        if self.two_in_use(id) {
            self.workers.get_mut(&id).expect("a worker").vote.told = true;
            return;
        }
        let w = &self.workers[&id];
        // A set it knows it asks, settled or not, as the runtime's
        // `refresh` takes one; it places one only once settled (rule 4).
        let settled = w.pins().is_settled();
        let place = || settled.then(|| placed(self.salt, &w.pins().base(&[])));
        let known = self.set_known(id);
        let Some(set) = known.clone().or_else(place) else {
            return;
        };
        // A set a move made, which it knows by an advertisement alone, it
        // asks only with the moves, which it installs on its own voter
        // pinned to nothing (rule 6), as its catch-up would.
        let w = &self.workers[&id];
        let view = w.pins().view().into_iter().map(|m| &self.workers[&m]);
        let mut grew = view.filter(|x| x.up && x.chosen.as_ref() == Some(&set));
        let grew = grew.find_map(|x| x.vote.from.clone());
        if let Some(grew) = grew.filter(|_| w.chosen.is_none() && set.contains(&id)) {
            self.learned(id, set.clone(), grew);
        }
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
        // A set it placed itself it knows of once a voter pins it: none
        // told it that set is in use.
        w.vote.heard.extend(known);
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
                let (set, life) = (set.clone(), self.life(id, to));
                let propose = Event::Propose {
                    from: id,
                    to,
                    set,
                    epoch,
                    life,
                };
                self.post(id, to, delay, propose);
            }
        }
    }

    /// The set worker `id` asks without placing one, in the order of the
    /// runtime's hold: its voter's pin; one a voter named; the one its
    /// catch-up named, unless its voter refused it since; the one others
    /// advertise (rule 3).
    pub(in crate::machines::sim) fn set_known(&self, id: WorkerId) -> Option<Vec<WorkerId>> {
        if self.two_in_use(id) {
            return None;
        }
        let w = &self.workers[&id];
        // A set in use comes before its own first pin that is not.
        let first = w.chosen.clone().filter(|_| w.vote.from.is_none());
        if let Some(one) = first.and_then(|_| self.one_in_use(id)) {
            return Some(one);
        }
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
    /// It answers over the link, of life `life`, that the request came by.
    pub(in crate::machines::sim) fn propose(
        &mut self,
        (from, to, life): (WorkerId, WorkerId, u64),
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
        // A worker out of the voter's view, as one started again and not
        // yet back in it, is as absent as one down (item 26, case 1).
        let view = self.workers[&to].pins().view();
        let unseen = self.workers.keys().filter(|m| !view.contains(m));
        let absent: BTreeSet<WorkerId> = self.absent().into_iter().chain(unseen.copied()).collect();
        let known = self.workers[&from].vote.knew.clone();
        self.learn_in_use(to);
        // Pinned, it stands on the set its worker knows in use alone; not
        // pinned, also on the one it held on or was shown (rules 1 and 3).
        let one = self.one_in_use(to);
        let w = &self.workers[&to];
        let shown = w.chosen.is_none() || self.plant == Plant::PinnedStandsOnShown;
        let in_use = one.or_else(|| w.vote.certified.clone().filter(|_| shown));
        let w = self.workers.get_mut(&to).expect("a worker");
        w.vote.answers += 1;
        // Rule 1: a voter not pinned decides by placement and its pin
        // alone, as the runtime's does, also if its worker used another set.
        let answer = {
            let placing = placed(salt, &w.pins().base(&set));
            let fits = placing == set;
            // A set it refused it pins only once a holder showed it a
            // certificate of it.
            let shown = w.vote.certified.as_ref() == Some(&set);
            let refused = !shown && w.vote.refused.contains(&set);
            let stands = in_use.as_ref() == Some(&set);
            let free = in_use.is_none() && fits && !refused;
            if w.chosen.is_none() && (stands || free) {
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
                // Not pinned, it stands on the set its worker knows in use,
                // held on or was shown; pinned to a first set not in use, on
                // the set in use, in memory alone (rules 1 and 3).
                (None, _) if in_use.is_some() => {
                    v.refused.insert(set.clone());
                    VoterAnswer::Voters {
                        set: in_use.expect("a set"),
                        pinned: true,
                        placed: Vec::new(),
                    }
                }
                (Some(own), None) if *own == set && in_use.as_ref().is_some_and(|u| *u != set) => {
                    VoterAnswer::Voters {
                        set: in_use.expect("a set"),
                        pinned: true,
                        placed: Vec::new(),
                    }
                }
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
                    if !v.forgot.is_empty() {
                        v.since.insert(set.clone());
                    }
                    VoterAnswer::Granted
                }
                _ => VoterAnswer::Stale(v.promised),
            }
        };
        for _ in 0..self.copies() {
            let delay = self.rng.below(30);
            let (set, answer) = (set.clone(), answer.clone());
            let proposed = Event::Proposed {
                from: to,
                to: from,
                set,
                epoch,
                answer,
                life,
            };
            self.post(to, from, delay, proposed);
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
        let moves = self.workers.values().flat_map(|x| &x.vote.moves);
        let first = !moves.into_iter().any(|(_, to)| *to == set);
        let w = self.workers.get_mut(&to).expect("a worker");
        if !w.up || w.asking.0 != set || w.used.is_some() {
            // An answer to an attempt on another set names nothing of the
            // set asked now. Planted, it names its voter pinned to that.
            let pins = matches!(answer, VoterAnswer::Granted | VoterAnswer::Stale(_));
            let now = w.asking.0.clone();
            let planted = plant == Plant::NamesByCurrent && w.up && w.used.is_none();
            if planted && pins && first && now.contains(&from) {
                w.vote.named_by.entry(now).or_default().insert(from);
            }
            return;
        }
        // A voter that grants a first set is pinned to it (rule 3).
        if matches!(answer, VoterAnswer::Granted) && epoch == w.vote.epoch && first {
            w.vote.named_by.entry(set.clone()).or_default().insert(from);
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
                w.vote.heard.insert(set.clone());
                let asked = w
                    .vote
                    .attempt
                    .as_ref()
                    .map_or(set.len(), |a| a.voters.len());
                if w.asking.1.len() <= asked / 2 {
                } else if self.two_in_use(to) {
                    self.workers.get_mut(&to).expect("a worker").vote.told = true;
                } else {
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
                // A voter refuses an epoch of a first set only once it is
                // pinned to it: the refusal names the set, as an answer
                // with the set does, and the voter counts as pinned to it
                // (rule 3). The candidate asks it again, at a later epoch,
                // and places it no more.
                if first && plant != Plant::IgnorePromised {
                    w.vote.named_by.entry(set.clone()).or_default().insert(from);
                    w.vote.heard.insert(set.clone());
                    if !w.vote.refuses(&set) && !w.vote.dead(&set) {
                        w.named = Some(set.clone());
                    }
                }
            }
            VoterAnswer::Voters {
                set: other, pinned, ..
            } => {
                if !other.is_empty() {
                    w.vote.heard.insert(other.clone());
                }
                if pinned {
                    w.vote
                        .named_by
                        .entry(other.clone())
                        .or_default()
                        .insert(from);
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
                w.vote.grew.insert(grew.clone());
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
        self.learn_in_use(to);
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
        let in_use = self.in_use(id);
        let w = self.workers.get_mut(&id).expect("a worker");
        w.used = Some(set.clone());
        w.vote.knowing.push((set.clone(), in_use));
        if !w.vote.forgot.is_empty() {
            w.vote.since.insert(set.clone());
        }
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
        // A voter pinned to a set of another lineage answers `look` with
        // its first set, which the mover counts as a pin of it, or with its
        // moves, which show the mover that lineage in use beside its own.
        let other = |m: &WorkerId| {
            let x = &self.workers[m];
            let own = x.chosen.as_ref().filter(|_| x.up)?;
            let passed = x.vote.from.iter().chain([own]).map(Vec::as_slice);
            let other = !on_lineage(own, passed, &set);
            let planted = self.plant == Plant::MovesIntoAHeldName;
            (other && !planted).then(|| (own.clone(), x.vote.from.clone()))
        };
        let named: Vec<_> = grown.iter().filter_map(|m| Some((other(m)?, *m))).collect();
        let w = self.workers.get_mut(&id).expect("a worker");
        for ((own, grew), m) in &named {
            match grew {
                None => w.vote.named_by.entry(own.clone()).or_default().insert(*m),
                Some(grew) => w.vote.lineages.insert(grew.clone()),
            };
        }
        let on = |m: &&WorkerId| {
            let x = &self.workers[*m];
            x.up && x.chosen.as_ref() == Some(&set)
        };
        let ready = |m: &&WorkerId| {
            let x = &self.workers[*m];
            x.up && !x.pins().is_catching_up()
        };
        let ready = |m: &&WorkerId| ready(m) && named.iter().all(|(_, n)| n != *m);
        let frozen = set.iter().filter(on).count() > set.len() / 2;
        if !frozen || grown.iter().filter(ready).count() <= grown.len() / 2 {
            return;
        }
        let floor = (set.iter().filter(on))
            .map(|m| self.workers[m].vote.promised)
            .fold(epoch, u64::max);
        for m in &grown {
            let x = self.workers.get_mut(m).expect("a worker");
            // As the runtime's install checks the moves from its own set
            // on: a voter pinned to a set of the mover's lineage, or to
            // none.
            let passed = x.vote.from.iter().chain(x.chosen.iter()).map(Vec::as_slice);
            let on = x
                .chosen
                .as_ref()
                .is_none_or(|own| on_lineage(own, passed, &set));
            if x.up && on {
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
