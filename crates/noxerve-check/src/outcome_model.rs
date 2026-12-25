//! A Stateright model of what stem changes do to the first set of one
//! object: its outcome at each epoch, carried by the changes and
//! resolved by questions (docs/protocol.md, section 9.5, "Stem set",
//! rules 6 to 9).
//!
//! The stem set is designed and not built yet, so this model states the
//! protocol's rules itself. It runs three sets of rules, the design as it
//! stands and the two before it that reviews found unsound:
//!
//! - [`Rules::Exempting`], the first design: a member that was in the
//!   object's first set at the epoch before counts as resolved, and a
//!   change completes only once every lifetime answered;
//! - [`Rules::Shortcut`], the second: an outcome per epoch, with a
//!   completion that counts out the lifetimes that are over, but a
//!   member's report promises nothing, a member that lost its state still
//!   answers, and a worker keeps only the latest stem;
//! - [`Rules::Current`], the design as it stands.
//!
//! Each scenario is an execution that a review found. Under the rules it
//! was found in, the model finds it; under the current rules it holds.
//!
//! # What is modelled
//!
//! - **The stem.** A fixed chain of stem sets, at most [`EPOCHS`]. A change
//!   is certified (its keepers' agreement is
//!   [`stem_model`](crate::stem_model)'s) once the lifetimes it drops are
//!   over. A worker of a later set learns of it, or learns of it from a
//!   request.
//! - **The object.** One key with [`OutcomeModel::replicas`] replicas,
//!   ranked by [`OutcomeModel::rank`]: its first set at an epoch is that
//!   many of the stem set's workers, first in that order.
//! - **Carrying.** A worker of the stem set that learns of a change stops
//!   accepting first uses at the epoch before, in that step, and pushes.
//!   It reports done once every push was taken and the change before is
//!   complete. Under the current rules, the report promises the
//!   completion's ballot for the outcome at the epoch before. A change is
//!   complete once every lifetime of the set before reported, or is over.
//!   Those over without having reported are the change's out set.
//! - **Outcomes.** Each member keeps, per epoch, its promise and what it
//!   accepted; a first use is `used` under ballot 0. Once a change is
//!   complete, a member knows the outcome at the epoch before from what
//!   was pushed (rule 8). Otherwise it resolves the outcome: a round of
//!   Paxos on the first set there, with at most
//!   [`OutcomeModel::resolvers`] rounds open at once, and the resolver
//!   tells the sets of both epochs.
//! - **Clients.** Each client uses the key first at its epoch, once that
//!   epoch is certified, and completes on a write quorum of the first set.
//!   A member that cannot answer yet holds the request.
//! - **Faults.** Workers in [`OutcomeModel::mortal`] may die for good, and
//!   then any message they sent may be lost. Workers in
//!   [`OutcomeModel::amnesiac`] may start again without their state.
//!   Up to [`OutcomeModel::faults`] round messages (`resolve`, `settle`)
//!   are handled with their answer lost, or handled twice, and a message
//!   of a round its resolver gave up is still handled. A request that is
//!   lost is one never handled, which every run already covers: the
//!   properties that always hold are checked in every state. Nothing
//!   else is lost or duplicated: a link that opens again sends again
//!   (rule 13), so the key need stay usable only in runs that lost no
//!   answer.
//!
//! # Properties
//!
//! - always: the key has at most one first set, counting both first uses
//!   that complete and outcomes `used` that a write quorum accepted;
//! - always, if [`OutcomeModel::live`]: once nothing is left to do, the
//!   key can be used: under the first design, a write quorum of one of
//!   its first sets serves it; under the outcome rules, a write quorum of
//!   its latest first set knows it `used` on a set with a write quorum
//!   up, or knows it `void` before and takes a first use;
//! - sometimes: a first use completes;
//! - sometimes: two rounds are open, one on each side of the completion.

use std::hash::{DefaultHasher, Hash, Hasher};

use stateright::{Model, Property};

/// A set of the workers 1 to 7, one bit each.
pub type Set = u8;

/// The most epochs a scenario has.
pub const EPOCHS: usize = 3;

/// The most resolution rounds in a run.
const ROUNDS: u8 = 3;

/// The completion's ballot: above every round before the completion, and
/// below every round after it.
const COMPLETION: u8 = 100;

const fn bit(w: u8) -> Set {
    1 << w
}

fn members(s: Set) -> impl Iterator<Item = u8> {
    (1u8..=7).filter(move |&w| s & bit(w) != 0)
}

fn write_quorum(s: Set) -> u32 {
    s.count_ones() / 2 + 1
}

fn read_quorum(s: Set) -> u32 {
    s.count_ones() + 1 - write_quorum(s)
}

/// Which design's rules the model runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Rules {
    /// The first design.
    Exempting,
    /// The second design.
    Shortcut,
    /// The design as it stands.
    Current,
}

/// A bug planted in the current rules, to show that the model finds it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum OutcomeMutant {
    /// No planted bug.
    #[default]
    None,
    /// A member takes a first use at an epoch after it learned of the
    /// next one.
    FirstUseAfterFreeze,
    /// A member pushes nothing when it carries a change.
    SkipPush,
    /// A member that was in the first set at the epoch before takes a
    /// first use without knowing the outcome there.
    ExemptOldMembers,
    /// A member takes `void` from a completion though records were
    /// pushed to it.
    VoidDespitePush,
    /// A resolution settles `void` whatever the promises show.
    ResolveIgnoresAccepts,
    /// A member's report promises nothing.
    DonePromisesNothing,
    /// A member that lost its state answers resolutions from nothing.
    LostStateAnswers,
    /// A worker keeps no earlier stems, and pushes an undecided marker
    /// only for what it holds.
    PruneRegions,
}

/// An object's outcome at an epoch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Outcome {
    /// Used there, on the first set there.
    Used,
    /// No first use took effect there.
    Void,
}

/// What one worker pushes to another.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Item {
    /// Its record at an epoch: the ballot and the outcome accepted.
    Record(u8, u8, Outcome),
    /// The object was used at this earlier epoch.
    UsedAt(u8),
    /// It does not know the outcome at this earlier epoch.
    Undecided(u8),
    /// First design: its pin, to the first set at this epoch.
    Pin(u8),
}

/// A message in flight.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Msg {
    /// From a client: a first use at an epoch.
    First(u8, u8),
    /// What a worker pushes, carrying the change to an epoch.
    Push(u8, Item),
    /// Phase 1 of a resolution of the outcome at an epoch, with a ballot.
    Resolve(u8, u8),
    /// Phase 2, with the outcome.
    Settle(u8, u8, Outcome),
}

/// A message with its sender and receiver.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Envelope {
    /// The sender: a worker, or 10 and up for a client.
    pub from: u8,
    /// The receiver.
    pub to: u8,
    /// The message.
    pub msg: Msg,
}

fn key(e: &Envelope) -> u64 {
    let mut h = DefaultHasher::new();
    e.hash(&mut h);
    h.finish()
}

/// A member's answer to a first use.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Answer {
    Accepted,
    Refused,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
struct Member {
    alive: bool,
    /// The epoch it was at when it lost its state, if it did.
    lost: Option<u8>,
    /// The latest epoch it knows of.
    epoch: u8,
    /// The latest change to an epoch it reported done for.
    done: u8,
    /// Per change, the workers whose `taken` its pushes wait for.
    pushing: [Set; EPOCHS],
    /// Per epoch: the largest ballot promised, and what it accepted.
    promised: [u8; EPOCHS],
    accepted: [Option<(u8, Outcome)>; EPOCHS],
    /// Per epoch, the outcome it knows.
    known: [Option<Outcome>; EPOCHS],
    /// Per epoch, the records pushed to it: sender, ballot, outcome.
    records: [Vec<(u8, u8, Outcome)>; EPOCHS],
    /// The epochs pushed to it as undecided.
    undecided: u8,
    /// First design: the epoch of the first set it is pinned to.
    pin: Option<u8>,
    /// The clients whose first use it holds.
    held: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Client {
    Waiting,
    Running(Set),
    Ended,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Round {
    by: u8,
    ballot: u8,
    promised: Set,
    known: Option<Outcome>,
    best: Option<(u8, Outcome)>,
    value: Option<Outcome>,
    settled: Set,
}

/// A state of the model.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct World {
    members: [Member; 8],
    clients: Vec<Client>,
    /// Messages in flight, sorted by a hash fixed across runs, no
    /// duplicates.
    net: Vec<(u64, Envelope)>,
    /// The latest epoch certified.
    certified: u8,
    /// The latest change completed: the change to that epoch.
    complete: u8,
    /// Per change, the lifetimes its completion counted out.
    outs: [Set; EPOCHS],
    /// The rounds open.
    open: Vec<Round>,
    /// The rounds started, and whether one started before a completion.
    rounds: u8,
    early: bool,
    /// Round messages that may still be answered into the void or handled
    /// twice.
    faults: u8,
    /// Whether an answer was lost: the link's resend (rule 13) is not
    /// modelled, so the key need not stay usable.
    deaf: bool,
    /// The epochs of the first uses that completed.
    firsts: Vec<u8>,
    /// The epochs at which a write quorum accepted `used` under one
    /// ballot.
    chosen: Set,
}

/// An action of the model.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Action {
    /// The next change is certified.
    Certify,
    /// The latest change certified completes.
    Complete,
    /// A worker learns of the next change.
    Learn(u8),
    /// A worker dies for good.
    Die(u8),
    /// A worker starts again without its state.
    Forget(u8),
    /// A client starts its first use.
    Start(u8),
    /// A worker takes the outcome that rule 8 gives it.
    Conclude(u8),
    /// A worker starts a resolution.
    Resolve(u8),
    /// A message is handled.
    Deliver(Envelope),
    /// A message from a worker that died is lost.
    Drop(Envelope),
    /// A round message is handled and its answer lost, from the fault
    /// budget.
    Mute(Envelope),
    /// A round message is handled and stays in flight, to be handled
    /// again, from the budget.
    Twice(Envelope),
}

/// A scenario, with its rules.
#[derive(Clone, Debug)]
pub struct OutcomeModel {
    /// The stem sets, one per epoch, at most [`EPOCHS`].
    pub stems: Vec<Set>,
    /// The key's ranking of the workers, first to last.
    pub rank: Vec<u8>,
    /// The key's declared replicas.
    pub replicas: usize,
    /// The workers that may die.
    pub mortal: Set,
    /// The workers that may start again without their state.
    pub amnesiac: Set,
    /// The most resolution rounds open at once.
    pub resolvers: usize,
    /// The budget of round messages answered into the void or handled
    /// twice.
    pub faults: u8,
    /// The epoch of each client's first use.
    pub clients: Vec<u8>,
    /// Whether the key must stay usable once nothing is left to do.
    pub live: bool,
    /// The rules.
    pub rules: Rules,
    /// The planted bug.
    pub mutant: OutcomeMutant,
}

impl OutcomeModel {
    fn scenario(stems: Vec<Set>, rank: Vec<u8>, replicas: usize, rules: Rules) -> Self {
        Self {
            stems,
            rank,
            replicas,
            mortal: 0,
            amnesiac: 0,
            resolvers: 1,
            faults: 0,
            clients: vec![0, 1],
            live: true,
            rules,
            mutant: OutcomeMutant::None,
        }
    }

    /// A first set that shrinks. Five workers with five replicas: a first
    /// use at 0 completes on workers 3, 4 and 5, which then die, and the
    /// stem keeps 1, 2 and 3. Under the first design, 1 and 2 were in the
    /// first set at 0, count as resolved, and take a second first use.
    pub fn shrinking(rules: Rules) -> Self {
        Self {
            mortal: bit(4) | bit(5),
            ..Self::scenario(vec![0b11_1110, 0b1110], vec![3, 4, 5, 1, 2], 5, rules)
        }
    }

    /// A member that entered a first set without resolving it. Workers 1
    /// and 2 complete a first use at 0 and die; the stem drops them, then
    /// takes in 6. Worker 4 entered the first set at 1 and is in it at 2
    /// as well: under the first design it counts as resolved, and with 3
    /// takes a second first use. Under the current rules the key waits:
    /// its first set at 0 lost a write quorum before carrying it.
    pub fn lazy_entry(rules: Rules) -> Self {
        Self {
            mortal: bit(1) | bit(2),
            clients: vec![0, 2],
            live: false,
            ..Self::scenario(
                vec![0b11_1110, 0b11_1000, 0b111_1000],
                vec![1, 2, 3, 4, 6, 5],
                3,
                rules,
            )
        }
    }

    /// A stray first use met by a freeze. Worker 1 stores a first use at 0
    /// that 2 and 3 refuse, frozen; worker 4 enters the first set at 1.
    /// Under the first design 1 and 4 answer with the pin to the set at 0,
    /// whose other members refuse it: the key is stuck.
    pub fn stray(rules: Rules) -> Self {
        Self::scenario(vec![0b1110, 0b1_1110], vec![1, 2, 4, 3], 3, rules)
    }

    /// Two newcomers win places in the first set, which could make a
    /// write quorum on their own, and worker 3 of the set at 0 may die.
    pub fn growth(rules: Rules) -> Self {
        Self {
            mortal: bit(3),
            ..Self::scenario(vec![0b1110, 0b11_1110], vec![4, 5, 1, 2, 3], 3, rules)
        }
    }

    /// A resolution that straddles the completion. The first set at 0 is
    /// {1, 2, 3}, at 1 it is {2, 4, 5}. A stray first use reaches only 1;
    /// 4 resolves the outcome at 0, sees 1's record and settles `used`;
    /// 1 dies before its push arrives, and 2 and 3 report with nothing.
    /// Under the second design 2 and 5 take `void` from the completion and
    /// take a first use at 1, and then 4's settle reaches 2 and 3, which
    /// accept it: `used` at both epochs.
    pub fn straddle(rules: Rules) -> Self {
        Self {
            mortal: bit(1),
            ..Self::scenario(vec![0b1110, 0b11_1110], vec![4, 5, 2, 3, 1], 3, rules)
        }
    }

    /// Two resolvers at once, one on each side of the completion, as in
    /// [`Self::straddle`]: 4 resolves before the completion for the first
    /// use it holds, and another member of the set at 1, finding one
    /// record and no quorum, resolves after it. Round messages may be
    /// answered into the void or handled twice, up to `faults`, and a
    /// message of a round given up is still handled.
    pub fn rivals(rules: Rules, faults: u8) -> Self {
        Self {
            resolvers: 2,
            faults,
            ..Self::straddle(rules)
        }
    }

    /// Stems pruned past an epoch that the completion left undecided.
    /// Workers 1 and 2 complete a first use at 0 and die before they
    /// carry it; the stem drops them, then takes in 6 and 7, which win
    /// two places in the first set at 2. Under the second design nobody
    /// marks the key, the stem of epoch 0 is gone, and 6 and 7 take
    /// `void` and a second first use.
    pub fn pruned(rules: Rules) -> Self {
        Self {
            mortal: bit(1) | bit(2),
            clients: vec![0, 2],
            live: false,
            ..Self::scenario(
                vec![0b11_1110, 0b11_1000, 0b1111_1000],
                vec![1, 2, 3, 6, 7, 4, 5],
                3,
                rules,
            )
        }
    }

    /// A member that lost its state answers a resolution. A first use at 0
    /// completes on 1 and 2, and 1 starts again without its state; 4
    /// resolves the outcome at 0 and is answered by 1 and 3. Under the
    /// second design they show nothing, the round settles `void`, and 4
    /// and 5 take a second first use while 2 still holds the first.
    pub fn amnesia(rules: Rules) -> Self {
        Self {
            amnesiac: bit(1),
            ..Self::scenario(vec![0b1110, 0b11_1110], vec![4, 5, 1, 2, 3], 3, rules)
        }
    }

    /// The same model with a planted bug.
    pub fn with(self, mutant: OutcomeMutant) -> Self {
        Self { mutant, ..self }
    }

    /// The key's first set at epoch `e`.
    pub fn place(&self, e: usize) -> Set {
        let t = self.stems[e];
        self.rank
            .iter()
            .filter(|&&w| t & bit(w) != 0)
            .take(self.replicas)
            .fold(0, |s, &w| s | bit(w))
    }

    fn outcomes(&self) -> bool {
        self.rules != Rules::Exempting
    }

    fn current(&self) -> bool {
        self.rules == Rules::Current
    }

    /// Whether a report promises the completion's ballot.
    fn done_promises(&self) -> bool {
        self.current() && self.mutant != OutcomeMutant::DonePromisesNothing
    }

    /// Whether workers keep the stems of undecided epochs, and mark every
    /// object whose outcome they do not know.
    fn keeps_regions(&self) -> bool {
        self.current() && self.mutant != OutcomeMutant::PruneRegions
    }

    /// Whether a lifetime that lost its state stays silent in rounds.
    fn lost_silent(&self) -> bool {
        self.current() && self.mutant != OutcomeMutant::LostStateAnswers
    }

    /// Whether the outcome at `j` is beyond the completion: a write quorum
    /// of the first set there was counted out.
    fn residual(&self, w: &World, j: usize) -> bool {
        let s = self.place(j);
        (s & w.outs[j + 1]).count_ones() >= write_quorum(s)
    }

    fn send(w: &mut World, from: u8, to: u8, msg: Msg) {
        let e = Envelope { from, to, msg };
        let k = key(&e);
        if !w.net.iter().any(|(x, y)| *x == k && *y == e) {
            let at = w.net.partition_point(|(x, _)| *x < k);
            w.net.insert(at, (k, e));
        }
    }

    /// Worker `m` learns of the epochs up to `to`, carrying each change.
    fn learn(&self, w: &mut World, m: u8, to: u8) {
        while w.members[m as usize].epoch < to {
            let c = w.members[m as usize].epoch + 1;
            w.members[m as usize].epoch = c;
            if w.members[m as usize].lost.is_none() {
                self.carry(w, m, c);
            }
        }
        self.try_done(w, m);
    }

    /// Worker `m` pushes `item` for the change to `c` to `to`, and waits
    /// for it to be taken.
    fn push(&self, w: &mut World, m: u8, c: u8, to: u8, item: Item) {
        let gone = !w.members[to as usize].alive || w.members[to as usize].lost.is_some();
        // A push to a lifetime that is over counts as taken; the first
        // design waited for it.
        if gone && self.outcomes() {
            return;
        }
        w.members[m as usize].pushing[c as usize] |= bit(to);
        if w.members[to as usize].alive {
            Self::send(w, m, to, Msg::Push(c, item));
        }
    }

    /// Worker `m` pushes what rule 6 says for the change to `c`.
    fn carry(&self, w: &mut World, m: u8, c: u8) {
        let before = (c - 1) as usize;
        let s0 = self.place(before);
        if self.stems[before] & bit(m) == 0 || s0 & bit(m) == 0 {
            return;
        }
        if self.mutant == OutcomeMutant::SkipPush {
            return;
        }
        let s1 = self.place(c as usize);
        let node = &w.members[m as usize];
        let mut sends = Vec::new();
        if self.outcomes() {
            if let Some((b, o)) = node.accepted[before] {
                for to in members(s1 & !bit(m)) {
                    sends.push((to, Item::Record(before as u8, b, o)));
                }
            }
            let used = node.known[..before].contains(&Some(Outcome::Used));
            for (j, k) in node.known.iter().enumerate().take(before) {
                let marked = self.keeps_regions() || node.accepted[j].is_some();
                let item = match k {
                    Some(Outcome::Used) => Item::UsedAt(j as u8),
                    None if !used && marked => Item::Undecided(j as u8),
                    _ => continue,
                };
                for to in members(s1 & !s0) {
                    sends.push((to, item));
                }
            }
        } else if let Some(j) = node.pin {
            for to in members(s1 & !s0) {
                sends.push((to, Item::Pin(j)));
            }
        }
        for (to, item) in sends {
            self.push(w, m, c, to, item);
        }
    }

    /// Worker `m` reports each change it carried and may report.
    fn try_done(&self, w: &mut World, m: u8) {
        loop {
            let node = &w.members[m as usize];
            let c = node.done + 1;
            if c > node.epoch || node.lost.is_some() {
                return;
            }
            let before = (c - 1) as usize;
            let carries = self.stems[before] & bit(m) != 0;
            if carries && (node.pushing[c as usize] != 0 || (c >= 2 && w.complete < c - 1)) {
                return;
            }
            let node = &mut w.members[m as usize];
            node.done = c;
            if carries && self.done_promises() && self.place(before) & bit(m) != 0 {
                node.promised[before] = node.promised[before].max(COMPLETION);
            }
        }
    }

    /// Records `used` as chosen at `j` if a write quorum accepted it under
    /// one ballot.
    fn note_chosen(&self, w: &mut World, j: usize) {
        let s = self.place(j);
        let quorum = members(s).any(|m| {
            let Some((b, Outcome::Used)) = w.members[m as usize].accepted[j] else {
                return false;
            };
            let same = members(s)
                .filter(|&x| w.members[x as usize].accepted[j] == Some((b, Outcome::Used)))
                .count();
            (same as u32) >= write_quorum(s)
        });
        if quorum {
            w.chosen |= bit(j as u8);
        }
    }

    /// Whether every outcome before epoch `e` is known to be `void`.
    fn void_before(node: &Member, e: usize) -> bool {
        (0..e).all(|j| node.known[j] == Some(Outcome::Void))
    }

    /// Member `m`'s answer to a first use at `e`, or `None` while it holds
    /// it.
    fn decide(&self, w: &mut World, m: u8, e: u8) -> Option<Answer> {
        let e = e as usize;
        let old = e > 0 && self.place(e - 1) & bit(m) != 0;
        let complete = w.complete;
        let node = &mut w.members[m as usize];
        let frozen = (node.epoch as usize) > e && self.mutant != OutcomeMutant::FirstUseAfterFreeze;
        if !self.outcomes() {
            if let Some(j) = node.pin {
                return Some(if j as usize == e {
                    Answer::Accepted
                } else {
                    Answer::Refused
                });
            }
            if frozen {
                return Some(Answer::Refused);
            }
            if e == 0 || old || complete as usize >= e {
                node.pin = Some(e as u8);
                return Some(Answer::Accepted);
            }
            return None;
        }
        if let Some(j) = node.known.iter().position(|k| *k == Some(Outcome::Used)) {
            return Some(if j == e {
                Answer::Accepted
            } else {
                Answer::Refused
            });
        }
        if node.accepted[e] == Some((0, Outcome::Used)) {
            return Some(Answer::Accepted);
        }
        if frozen || node.accepted[e].is_some() {
            return Some(Answer::Refused);
        }
        let exempt = old && self.mutant == OutcomeMutant::ExemptOldMembers;
        if node.lost.is_none() && (Self::void_before(node, e) || exempt) {
            node.accepted[e] = Some((0, Outcome::Used));
            self.note_chosen(w, e);
            return Some(Answer::Accepted);
        }
        None
    }

    fn answer(&self, w: &mut World, client: u8, m: u8, answer: Answer) {
        let i = client as usize;
        let e = self.clients[i];
        let set = self.place(e as usize);
        let Client::Running(accepted) = &mut w.clients[i] else {
            return;
        };
        if answer == Answer::Accepted {
            *accepted |= bit(m);
            if accepted.count_ones() >= write_quorum(set) {
                w.clients[i] = Client::Ended;
                w.firsts.push(e);
            }
        }
    }

    /// Member `m` answers the first uses it holds that it can answer now.
    fn settle_held(&self, w: &mut World, m: u8) {
        let held = std::mem::take(&mut w.members[m as usize].held);
        for c in held {
            match self.decide(w, m, self.clients[c as usize]) {
                Some(a) => self.answer(w, c, m, a),
                None => w.members[m as usize].held.push(c),
            }
        }
    }

    fn settle_all(&self, w: &mut World) {
        for m in 1..=7 {
            if w.members[m as usize].alive {
                self.try_done(w, m);
                self.settle_held(w, m);
            }
        }
    }

    /// The outcomes that rule 8 gives member `m` now, if any.
    fn conclusion(&self, w: &World, m: u8) -> Option<Vec<(usize, Outcome)>> {
        let node = &w.members[m as usize];
        if !self.outcomes()
            || !node.alive
            || node.lost.is_some()
            || node.known.contains(&Some(Outcome::Used))
        {
            return None;
        }
        let epoch = node.epoch as usize;
        let e = (0..epoch).find(|&e| node.known[e].is_none() && self.place(e + 1) & bit(m) != 0)?;
        if (w.complete as usize) < e + 1 {
            return None;
        }
        let s = self.place(e);
        let few_out = !self.residual(w, e);
        let mut found = Vec::new();
        for (j, k) in node.known.iter().enumerate().take(e) {
            if k.is_some() {
                continue;
            }
            // A member of the set at `e` learned the epochs before when it
            // was in that set; a newcomer to it learns them from the
            // markers that set's members push, and, under the current
            // rules, from the undecided epochs whose stems it keeps.
            let region = self.keeps_regions() && self.residual(w, j);
            if s & bit(m) != 0 || node.undecided & bit(j as u8) != 0 || region || !few_out {
                return None;
            }
            found.push((j, Outcome::Void));
        }
        let mut records: Vec<(u8, u8, Outcome)> = node.records[e]
            .iter()
            .filter(|(from, _, _)| s & bit(*from) != 0)
            .copied()
            .collect();
        let own = node.accepted[e];
        if let Some((b, o)) = own
            && s & bit(m) != 0
        {
            records.retain(|(from, _, _)| *from != m);
            records.push((m, b, o));
        }
        let chosen = records.iter().find(|(_, b, o)| {
            let same = records.iter().filter(|(_, x, y)| x == b && y == o).count();
            (same as u32) >= write_quorum(s)
        });
        let outcome = match chosen {
            Some(&(_, _, o)) => o,
            None => {
                let empty = records.is_empty()
                    || (self.mutant == OutcomeMutant::VoidDespitePush && own.is_none());
                if !(empty && few_out) {
                    return None;
                }
                Outcome::Void
            }
        };
        found.push((e, outcome));
        Some(found)
    }

    /// The epoch that member `m` would resolve, if it may start a round.
    fn to_resolve(&self, w: &World, m: u8) -> Option<u8> {
        let node = &w.members[m as usize];
        if !self.outcomes()
            || !node.alive
            || node.lost.is_some()
            || w.open.len() >= self.resolvers
            || w.open.iter().any(|r| r.by == m)
            || w.rounds >= ROUNDS
            || self.place(node.epoch as usize) & bit(m) == 0
            || node.known.contains(&Some(Outcome::Used))
            || self.conclusion(w, m).is_some()
        {
            return None;
        }
        let j = (0..node.epoch as usize).find(|&j| node.known[j].is_none())?;
        // Before the completion, only for a first use it holds, and once:
        // a refused resolver waits for the completion's ballot.
        let early = (w.complete as usize) <= j;
        if early && (node.held.is_empty() || w.early) {
            return None;
        }
        Some(j as u8)
    }

    /// Whether member `to` stays out of a round at `j` under `ballot`.
    fn silent(&self, w: &World, to: u8, j: u8, ballot: u8) -> bool {
        let node = &w.members[to as usize];
        let at = j as usize;
        if node.lost.is_some_and(|l| j <= l) && self.lost_silent() {
            return true;
        }
        // A round after the completion leaves out those it counted out.
        self.current()
            && ballot >= COMPLETION
            && w.outs[at + 1] & bit(to) != 0
            && !self.residual(w, at)
    }

    /// Handles `e`; the sender of a round message hears the answer if
    /// `heard`.
    fn deliver(&self, w: &mut World, e: Envelope, heard: bool) {
        let (from, to) = (e.from, e.to);
        if !w.members[to as usize].alive {
            return;
        }
        match e.msg {
            Msg::First(client, epoch) => {
                if w.members[to as usize].epoch < epoch {
                    self.learn(w, to, epoch);
                }
                match self.decide(w, to, epoch) {
                    Some(a) => self.answer(w, client, to, a),
                    None => {
                        let held = &mut w.members[to as usize].held;
                        if !held.contains(&client) {
                            held.push(client);
                        }
                    }
                }
            }
            Msg::Push(c, item) => {
                let node = &mut w.members[to as usize];
                match item {
                    Item::Record(j, b, o) => {
                        let r = &mut node.records[j as usize];
                        r.retain(|(x, _, _)| *x != from);
                        r.push((from, b, o));
                        r.sort_unstable_by_key(|x| x.0);
                    }
                    Item::UsedAt(j) => node.known[j as usize] = Some(Outcome::Used),
                    Item::Undecided(j) => node.undecided |= bit(j),
                    Item::Pin(j) => {
                        if node.pin.is_none() {
                            node.pin = Some(j);
                        }
                    }
                }
                w.members[from as usize].pushing[c as usize] &= !bit(to);
                self.try_done(w, from);
                self.settle_held(w, to);
            }
            Msg::Resolve(j, b) => self.resolve(w, to, j, b, heard),
            Msg::Settle(j, b, value) => self.settle(w, to, j, b, value, heard),
        }
    }

    /// Member `to` handles phase 1 of the round under `b` at `j`. The
    /// resolver hears the answer if `heard`, and if it still runs the
    /// round: a message of a round given up is still handled.
    fn resolve(&self, w: &mut World, to: u8, j: u8, b: u8, heard: bool) {
        if self.silent(w, to, j, b) {
            return;
        }
        if w.members[to as usize].epoch <= j {
            self.learn(w, to, j + 1);
        }
        let at = j as usize;
        let node = &mut w.members[to as usize];
        // An equal ballot is the same round's: a copy is promised again.
        if b < node.promised[at] {
            if heard {
                w.open.retain(|r| r.ballot != b);
            }
            return;
        }
        node.promised[at] = b;
        let (known, accepted) = (node.known[at], node.accepted[at]);
        let s = self.place(at);
        let Some(r) = w.open.iter_mut().find(|r| r.ballot == b && heard) else {
            return;
        };
        r.promised |= bit(to);
        r.known = r.known.or(known);
        if let Some(a) = accepted
            && r.best.is_none_or(|x| a.0 > x.0)
        {
            r.best = Some(a);
        }
        if r.value.is_some() || r.promised.count_ones() < read_quorum(s) {
            return;
        }
        let value = match self.mutant {
            OutcomeMutant::ResolveIgnoresAccepts => r.known.unwrap_or(Outcome::Void),
            _ => r.known.or(r.best.map(|(_, o)| o)).unwrap_or(Outcome::Void),
        };
        r.value = Some(value);
        let by = r.by;
        for m in members(s) {
            Self::send(w, by, m, Msg::Settle(j, b, value));
        }
    }

    /// Member `to` handles phase 2 of the round under `b` at `j`, as
    /// [`Self::resolve`] does phase 1.
    fn settle(&self, w: &mut World, to: u8, j: u8, b: u8, value: Outcome, heard: bool) {
        if self.silent(w, to, j, b) {
            return;
        }
        if w.members[to as usize].epoch <= j {
            self.learn(w, to, j + 1);
        }
        let at = j as usize;
        let node = &mut w.members[to as usize];
        let other = node.known[at].is_some_and(|k| k != value) && self.current();
        if b < node.promised[at] || other {
            if heard {
                w.open.retain(|r| r.ballot != b);
            }
            return;
        }
        node.promised[at] = b;
        node.accepted[at] = Some((b, value));
        let (done, carried) = (node.done, node.epoch > j);
        self.note_chosen(w, at);
        let next = j + 1;
        let others = self.place(at + 1) & !bit(to);
        if self.current() && carried && done <= j {
            // Accepted after it carried and before it reported: it pushes
            // the record again, and reports once it was taken.
            for r in members(others) {
                self.push(w, to, next, r, Item::Record(j, b, value));
            }
        } else if self.rules == Rules::Shortcut && done > j {
            // Accepted after its report: pushed before it answers.
            for r in members(others) {
                let records = &mut w.members[r as usize].records[at];
                records.retain(|(x, _, _)| *x != to);
                records.push((to, b, value));
                records.sort_unstable_by_key(|x| x.0);
            }
        }
        let s = self.place(at);
        let Some(r) = w.open.iter_mut().find(|r| r.ballot == b && heard) else {
            return;
        };
        r.settled |= bit(to);
        if r.settled.count_ones() < write_quorum(s) {
            return;
        }
        let by = r.by;
        w.open.retain(|r| r.ballot != b);
        // The resolver tells the set at `j`, where strays drop their pins,
        // and its own.
        let reach = s | self.place(w.members[by as usize].epoch as usize) | bit(by);
        for m in members(reach) {
            let n = &mut w.members[m as usize];
            if n.alive && n.lost.is_none() {
                n.known[at] = Some(value);
            }
        }
        self.settle_all(w);
    }

    /// First design: whether member `m` serves the key on its first set at
    /// epoch `e`.
    fn serves(&self, w: &World, m: u8, e: usize) -> bool {
        let node = &w.members[m as usize];
        if let Some(j) = node.pin {
            return j as usize == e;
        }
        node.epoch as usize == e
            && (e == 0 || self.place(e - 1) & bit(m) != 0 || w.complete as usize >= e)
    }

    /// Whether the key can be used. Under the first design: a write quorum
    /// of one of its first sets serves it. Under the outcome rules: a write
    /// quorum of the latest first set knows the key is `used` on a set of
    /// which a write quorum is up with its state, or knows it is `void` at
    /// every epoch before and takes a first use.
    fn usable(&self, w: &World) -> bool {
        let up = |m: &u8| w.members[*m as usize].alive && w.members[*m as usize].lost.is_none();
        if !self.outcomes() {
            return (0..=w.certified as usize).any(|e| {
                let s = self.place(e);
                let serving = members(s)
                    .filter(|m| up(m) && self.serves(w, *m, e))
                    .count();
                (serving as u32) >= write_quorum(s)
            });
        }
        let c = w.certified as usize;
        let s = self.place(c);
        let quorum = |n: usize, set: Set| (n as u32) >= write_quorum(set);
        let used = (0..=c).any(|j| {
            let knowing = members(s)
                .filter(|m| {
                    let n = &w.members[*m as usize];
                    up(m)
                        && (n.known[j] == Some(Outcome::Used)
                            || (n.accepted[j].is_some_and(|(_, o)| o == Outcome::Used)
                                && n.known[j] != Some(Outcome::Void)))
                })
                .count();
            let set = self.place(j);
            quorum(knowing, s) && quorum(members(set).filter(up).count(), set)
        });
        let void = members(s)
            .filter(|m| {
                let n = &w.members[*m as usize];
                up(m) && n.epoch as usize == c && Self::void_before(n, c)
            })
            .count();
        used || quorum(void, s)
    }

    /// A one-line description of a state, for counterexamples.
    pub fn describe(&self, w: &World) -> String {
        let all = self.stems.iter().fold(0, |a, &s| a | s);
        let workers: Vec<String> = members(all)
            .map(|m| {
                let n = &w.members[m as usize];
                format!(
                    "w{m}{}{}@{} done {} promised {:?} acc {:?} known {:?} pin {:?}",
                    if n.alive { "" } else { " dead" },
                    if n.lost.is_some() { " lost" } else { "" },
                    n.epoch,
                    n.done,
                    n.promised,
                    n.accepted,
                    n.known,
                    n.pin
                )
            })
            .collect();
        format!(
            "{} | certified {} complete {} outs {:?} | firsts {:?} chosen {:#b}",
            workers.join("; "),
            w.certified,
            w.complete,
            w.outs,
            w.firsts,
            w.chosen
        )
    }
}

impl Model for OutcomeModel {
    type State = World;
    type Action = Action;

    fn init_states(&self) -> Vec<World> {
        let mut members: [Member; 8] = Default::default();
        let all = self.stems.iter().fold(0, |a, &s| a | s);
        for (m, n) in members.iter_mut().enumerate() {
            n.alive = all & (1 << m) != 0;
        }
        vec![World {
            members,
            clients: vec![Client::Waiting; self.clients.len()],
            net: Vec::new(),
            certified: 0,
            complete: 0,
            outs: [0; EPOCHS],
            open: Vec::new(),
            rounds: 0,
            early: false,
            faults: self.faults,
            deaf: false,
            firsts: Vec::new(),
            chosen: 0,
        }]
    }

    fn actions(&self, w: &World, actions: &mut Vec<Action>) {
        let over = |m: u8| !w.members[m as usize].alive || w.members[m as usize].lost.is_some();
        let next = w.certified as usize + 1;
        if next < self.stems.len() {
            let dropped = self.stems[next - 1] & !self.stems[next];
            // The second design proposed a change only once the one before
            // was complete; the current one runs them one after another.
            let waits = self.rules == Rules::Shortcut && w.certified > 0;
            if members(dropped).all(over) && (!waits || w.complete == w.certified) {
                actions.push(Action::Certify);
            }
        }
        if w.complete < w.certified {
            let c = w.complete + 1;
            let ready = members(self.stems[(c - 1) as usize])
                .all(|m| w.members[m as usize].done >= c || (self.outcomes() && over(m)));
            if ready {
                actions.push(Action::Complete);
            }
        }
        let all = self.stems.iter().fold(0, |a, &s| a | s);
        for m in members(all) {
            let n = &w.members[m as usize];
            if !n.alive {
                continue;
            }
            let e = n.epoch as usize;
            let later = self.stems[e..=w.certified as usize]
                .iter()
                .fold(0, |a, &s| a | s);
            if n.epoch < w.certified && later & bit(m) != 0 {
                actions.push(Action::Learn(m));
            }
            if self.mortal & bit(m) != 0 {
                actions.push(Action::Die(m));
            }
            if self.amnesiac & bit(m) != 0 && n.lost.is_none() {
                actions.push(Action::Forget(m));
            }
            if self.conclusion(w, m).is_some() {
                actions.push(Action::Conclude(m));
            }
            if self.to_resolve(w, m).is_some() {
                actions.push(Action::Resolve(m));
            }
        }
        for (i, &e) in self.clients.iter().enumerate() {
            if w.clients[i] == Client::Waiting && e <= w.certified {
                actions.push(Action::Start(i as u8));
            }
        }
        for (_, e) in &w.net {
            actions.push(Action::Deliver(*e));
            if e.from < 10 && !w.members[e.from as usize].alive {
                actions.push(Action::Drop(*e));
            }
            if w.faults > 0 && matches!(e.msg, Msg::Resolve(..) | Msg::Settle(..)) {
                actions.extend([Action::Mute(*e), Action::Twice(*e)]);
            }
        }
    }

    fn next_state(&self, w: &World, action: Action) -> Option<World> {
        let mut w = w.clone();
        match action {
            Action::Certify => w.certified += 1,
            Action::Complete => {
                let c = w.complete + 1;
                let out = members(self.stems[(c - 1) as usize])
                    .filter(|&m| {
                        let n = &w.members[m as usize];
                        (!n.alive || n.lost.is_some()) && n.done < c
                    })
                    .fold(0, |a, m| a | bit(m));
                w.complete = c;
                w.outs[c as usize] = out;
                self.settle_all(&mut w);
            }
            Action::Learn(m) => {
                let to = w.members[m as usize].epoch + 1;
                self.learn(&mut w, m, to);
                self.settle_held(&mut w, m);
            }
            Action::Die(m) | Action::Forget(m) => {
                let lost = matches!(action, Action::Forget(_));
                let node = &mut w.members[m as usize];
                if lost {
                    let epoch = node.epoch;
                    *node = Member {
                        alive: true,
                        lost: Some(epoch),
                        epoch,
                        done: node.done,
                        ..Member::default()
                    };
                } else {
                    node.alive = false;
                    node.held.clear();
                    w.net.retain(|(_, e)| e.to != m);
                }
                w.open.retain(|r| r.by != m);
                if self.outcomes() {
                    for n in w.members.iter_mut() {
                        for p in n.pushing.iter_mut() {
                            *p &= !bit(m);
                        }
                    }
                }
                self.settle_all(&mut w);
            }
            Action::Start(i) => {
                let e = self.clients[i as usize];
                w.clients[i as usize] = Client::Running(0);
                for m in members(self.place(e as usize)) {
                    Self::send(&mut w, 10 + i, m, Msg::First(i, e));
                }
            }
            Action::Conclude(m) => {
                for (j, o) in self.conclusion(&w, m)? {
                    w.members[m as usize].known[j] = Some(o);
                }
                self.settle_held(&mut w, m);
            }
            Action::Resolve(m) => {
                let j = self.to_resolve(&w, m)?;
                w.rounds += 1;
                w.early |= w.complete <= j;
                let after = self.current() && w.complete > j;
                let ballot = if after {
                    COMPLETION + w.rounds
                } else {
                    w.rounds
                };
                w.open.push(Round {
                    by: m,
                    ballot,
                    promised: 0,
                    known: None,
                    best: None,
                    value: None,
                    settled: 0,
                });
                for to in members(self.place(j as usize)) {
                    Self::send(&mut w, m, to, Msg::Resolve(j, ballot));
                }
            }
            Action::Deliver(e) => {
                w.net.retain(|(_, x)| *x != e);
                self.deliver(&mut w, e, true);
            }
            Action::Drop(e) => w.net.retain(|(_, x)| *x != e),
            Action::Mute(e) => {
                w.faults -= 1;
                w.deaf = true;
                w.net.retain(|(_, x)| *x != e);
                self.deliver(&mut w, e, false);
            }
            Action::Twice(e) => {
                w.faults -= 1;
                self.deliver(&mut w, e, true);
            }
        }
        Some(w)
    }

    fn properties(&self) -> Vec<Property<Self>> {
        vec![
            Property::always(
                "a key has at most one first set",
                |m: &OutcomeModel, w: &World| {
                    let mut sets = w.firsts.iter().map(|&e| m.place(e as usize)).chain(
                        (0..EPOCHS)
                            .filter(|&j| w.chosen & bit(j as u8) != 0)
                            .map(|j| m.place(j)),
                    );
                    match sets.next() {
                        Some(first) => sets.all(|s| s == first),
                        None => true,
                    }
                },
            ),
            Property::always("the key stays usable", |m: &OutcomeModel, w: &World| {
                if !m.live || w.deaf {
                    return true;
                }
                let mut next = Vec::new();
                m.actions(w, &mut next);
                !next.is_empty() || m.usable(w)
            }),
            Property::sometimes("a first use completes", |_, w: &World| !w.firsts.is_empty()),
            Property::sometimes("two rounds straddle the completion", |_, w: &World| {
                w.open.iter().any(|r| r.ballot < COMPLETION)
                    && w.open.iter().any(|r| r.ballot > COMPLETION)
            }),
        ]
    }
}
