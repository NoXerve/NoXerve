//! A Stateright model of the decree of one object across stem changes:
//! the Vertical Paxos mapping of docs/protocol.md, section 9.5, "Stem
//! set", rules 6 to 13.
//!
//! The stem set is designed and not built yet, so this model states the
//! protocol's rules itself. The executions that reviews found against
//! the earlier designs run in [`outcome_model`](crate::outcome_model),
//! which finds each under the design it broke. Here they run as
//! scenarios that hold, and bugs planted in these rules
//! ([`DecreeMutant`]) are found.
//!
//! # What is modelled
//!
//! - **The stem.** A fixed chain of stem sets, at most [`EPOCHS`]. A change
//!   is certified (its keepers' agreement is
//!   [`stem_model`](crate::stem_model)'s) once the lifetimes it drops are
//!   over. Each worker learns of a change, and that a change is complete,
//!   for itself ([`Action::Learn`], [`Action::Hear`]), one change at a
//!   time, and from a request that names a later epoch.
//! - **The object.** One key with [`DecreeModel::replicas`] replicas,
//!   ranked by [`DecreeModel::rank`]: its first set at an epoch is that
//!   many of the stem set's workers, first in that order. A value of the
//!   decree is a first set, a set of workers.
//! - **Acceptors.** Each worker is one lifetime: a later lifetime with its
//!   state is the same acceptor, and one that lost its state takes part in
//!   nothing again. Each keeps its promise, its vote at each epoch (the
//!   largest ballot of that epoch it voted in, with the value), and the
//!   decision once it knows it, when it drops its votes.
//! - **The first ballot.** A worker that learns of a change votes for no
//!   first use at the epoch before from then on. Once it knows the change
//!   before complete, it promises the new first ballot and pushes its
//!   reply to the new first set: the decision, or its votes at every
//!   epoch from the latest settled first ballot up. Lifetimes of earlier
//!   first sets of that region that are not in the stem set report too.
//!   It reports done once every push was taken ([`Action::Report`]). A
//!   push to a lifetime that is over counts as taken once a certified
//!   change dropped it, or it lost its state, and the report names it. A
//!   change is complete once every lifetime of the stem set before
//!   reported or is over. It waits for a lifetime of the region outside
//!   it only while that lifetime is up and a first set of the region that
//!   holds it has fewer than a read quorum of reports. The completion
//!   decrees who reported and who was not reached. A change that drops
//!   and adds nobody, a null change, is certified only where no change is
//!   open, the region is not empty, and a lifetime of it came back since
//!   the latest decree and is not in it.
//! - **The transfer.** A member of the new first set that the completion
//!   does not name computes VFindSafe on the replies it holds of those who
//!   reported, as it learns the completion, and votes the value it finds.
//!   It computes, in the same step, whether that first ballot is settled.
//! - **Rounds.** A member that needs the decision and has none runs a
//!   round: phase 1 reads a read quorum of its first set, then of each
//!   earlier one, down to the first vote or decision found or a settled
//!   first ballot, and phase 2 settles the value on a write quorum. Each
//!   request carries the decree of the epoch it reads, which the receiver
//!   takes first. At most [`DecreeModel::resolvers`] rounds are open at
//!   once, and [`DecreeModel::rounds`] start in a run.
//! - **Decisions.** The resolver stores its decision and tells the first
//!   set; a client whose first use completed tells it its `used` notice.
//! - **Upkeep.** A lifetime drops its vote at an epoch once a first ballot
//!   above that epoch is settled, in the step in which it computes that.
//!   A member that answered a first use with a vote holds it still, and
//!   answers it again once it learns the decision (rule 9).
//! - **Clients.** Each client uses the key first at its epoch, as that
//!   epoch is certified. A member whose epoch is later answers with it,
//!   and the client asks again there. A client ends once a write quorum
//!   of the first set it asks voted one value under one ballot, or one
//!   member answers with the decision. A member that cannot answer yet
//!   holds the request. A member handles a request the same way whether
//!   its client still asks at that epoch or went on: the client takes only
//!   the answers at the epoch it asks.
//! - **Faults.** Workers in [`DecreeModel::mortal`] may die for good, and
//!   then any message they sent may be lost. Workers in
//!   [`DecreeModel::amnesiac`] may start again without their state.
//!   Workers in [`DecreeModel::returning`] may be declared dead while
//!   they still run, which lets a change drop them, and may then come
//!   back as a later lifetime with their state. Up to
//!   [`DecreeModel::faults`] round messages (`resolve`, `settle`) are
//!   handled with their answer lost, or handled twice. Nothing else is
//!   lost or duplicated: a link that opens again sends again (rule 13).
//!
//! # What is not modelled
//!
//! - **The first sets chosen until the stem set is built.** Here a key's
//!   first set at an epoch is a function of the stem set there. The code
//!   that runs now chooses first sets on another layer: a candidate takes
//!   one from answers, its catch-up and advertisements, counts the sets in
//!   use, and places its own (docs/protocol.md, section 9.5, voter set,
//!   rule 3). No world of this model reaches a bug of that layer; the
//!   runtime's growth runs and its first-set search check it
//!   (docs/foundations.md, "What the decree model does not check").
//!
//! # Properties
//!
//! - always: every vote is for a value safe at its ballot, as Vertical
//!   Paxos defines it: no other value is choosable at any ballot below,
//!   with exact quorums, every vote cast so far, and each acceptor's
//!   promise at the time of the vote, or a value already chosen;
//! - always: no two values are voted in one ballot;
//! - always: every value a member computes for a first ballot is
//!   VFindSafe on the replies that the decree's read sets pushed, as they
//!   pushed them;
//! - always: the first ballots each worker computed as settled are those
//!   the definition, recursive over the decrees, gives;
//! - always: the key has at most one first set, counting values chosen,
//!   values clients learned and decisions stored;
//! - always: once nothing but a fault is left to do, every certified
//!   change is complete, whatever is up;
//! - always: every null change is certified on a comeback, since the
//!   decree before, of a lifetime of the region that decree lacks, also
//!   where a worker flaps ([`DecreeModel::flaps`]). That bounds null
//!   changes by the comebacks, as each decree uses up the comebacks
//!   before it; at most one null change fits in three epochs, so the
//!   bound itself is argued, not searched;
//! - always, if [`DecreeModel::live`] and every first set has a write
//!   quorum up with its state: once nothing but a fault is left to do,
//!   every client that started has ended, unless the search's budget of
//!   rounds is what keeps a member that needs one from starting it;
//! - sometimes: a first use completes; two rounds are open at once.
//!
//! # Reductions
//!
//! Each makes the search smaller. Each argument says why every run of the
//! rules, on the scenario's chain of stems, is a run of the model, or
//! stands for one that breaks a property exactly when it does.
//!
//! - **A dead lifetime counts as dropped from its death on.** Under the
//!   rules a push to a dead lifetime counts as taken, and the completion
//!   counts it out, once a certified change dropped it, which rule 3
//!   proposes since it is dead. The model lets both happen from its death
//!   on. That only enables steps earlier: the pusher's report and the
//!   completion, which the search may still take as late as the drop
//!   would come, and the pusher names the same lifetime either way. No
//!   property reads the pushes waiting.
//! - **A dead worker's messages are lost all at once** ([`Action::Drop`]).
//!   Any of them may be delivered first, one by one, so every subset of
//!   them is lost in some run. Losing them one at a time only adds orders
//!   of losses, which no worker can see.
//! - **A round's answer is handled in the step its request is.** The
//!   resolver's handling of an answer reads and writes the round alone,
//!   and sends the round's next requests. No other worker's step reads the
//!   round, and none of the resolver's own steps changes what the round
//!   reads: what it knows settled below its epoch it knew when it began.
//!   A resolver that dies before the answer comes is a run in which it
//!   took the answer and its next requests were lost ([`Action::Drop`]);
//!   one that learns the decision first ends with that decision either
//!   way, since a round only settles a value safe at its ballot. An
//!   answer lost is [`Action::Mute`]. The same holds for a client's
//!   answers, which only the client reads.
//! - **A client starts as its epoch is certified.** Until its requests
//!   arrive, no step reads whether it started, and the search delivers
//!   them as late as it likes: a run in which it starts later is one in
//!   which they arrive later.
//! - **A worker that learns of a change hears, in that step, of every
//!   completion it has not heard of.** Rules let it hear of the completion
//!   of the change to `c` after it learned of the change to `c + 1`. In
//!   between, it differs only in its epoch, as it can push nothing for
//!   `c + 1` before it heard of `c`. Each step that could reach it in
//!   between reads it the same way once it heard: a first use, `resolve`
//!   and `settle` make it hear first; a push answers each first use it
//!   holds with the later epoch either way; a decision, a death, a
//!   declaration or a comeback reads nothing of it that the learning
//!   changed, so it may come before the learning instead. A worker that
//!   lost its state keeps an epoch and completions heard that no step
//!   reads. The other order, hearing of `c` before learning of `c + 1`,
//!   is kept: in between it answers rounds at `c`.
//! - **Votes below a settled first ballot are dropped at once.** Rule 13
//!   lets a lifetime drop them at any time after. A reader that keeps to
//!   the rules never reads one: a transfer reads no epoch below the
//!   latest settled first ballot, and a round stops at a settled first
//!   ballot. So keeping a vote longer changes no step of the rules, and
//!   dropping it at once is the case in which a reader that breaks them
//!   misses it.
//! - **A message whose delivery would change nothing is dropped.** A
//!   decision its receiver stores already, and anything but a push to a
//!   worker that lost its state: each is handled as nothing, so a state
//!   with it in flight and one without it have the same runs. A first
//!   use whose client went on to a later epoch is not dropped: its
//!   member cannot know that, and votes for it as for any other. A held
//!   one is dropped once its member can vote for it no more: it knows the
//!   decision, a later epoch, or voted at that epoch.
//! - **One form per state.** Held first uses, open rounds, votes cast and
//!   replies are kept sorted: their order means nothing. A worker that
//!   died keeps only what is read of it: its reports, and the lifetimes
//!   each names as not reached.
//!
//! Not used: symmetry, since few workers of a scenario share a role, and
//! partial orders, since almost every step changes what some property or
//! later step reads.

use std::hash::{DefaultHasher, Hash, Hasher};

/// A set of the workers 1 to 7, one bit each; also a value of the
/// decree, the first set it names.
pub type Set = u8;

/// The most epochs a scenario has.
pub const EPOCHS: usize = 3;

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

/// The highest epoch of `bits` below `c`.
fn below(bits: Set, c: u8) -> u8 {
    (0..c).rev().find(|&j| bits & bit(j) != 0).unwrap_or(0)
}

/// A ballot of the decree, ordered by its fields in turn: the first
/// ballot of an epoch (`kind` 0) comes before its rounds (`kind` 1).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Ballot {
    /// The epoch, whose first set is the ballot's configuration.
    pub epoch: u8,
    /// 0 for the first ballot, 1 for a round.
    pub kind: u8,
    /// A round's bid.
    pub n: u8,
    /// A round's resolver.
    pub rank: u8,
}

impl Ballot {
    /// The first ballot of `epoch`.
    pub const fn first(epoch: u8) -> Self {
        Self {
            epoch,
            kind: 0,
            n: 0,
            rank: 0,
        }
    }

    /// A round of `epoch`.
    pub const fn round(epoch: u8, n: u8, rank: u8) -> Self {
        Self {
            epoch,
            kind: 1,
            n,
            rank,
        }
    }

    /// Above every ballot of `epoch`, below every later one: a promise
    /// is at most this exactly where it is of `epoch` or before.
    const fn top(epoch: u8) -> Self {
        Self {
            epoch,
            kind: 2,
            n: 0,
            rank: 0,
        }
    }
}

/// A vote: its ballot and value.
pub type Vote = (Ballot, Set);

/// What a lifetime answers a phase 1 with: the decision, or its votes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Reply {
    /// The decision, if it knows it.
    pub decision: Option<Set>,
    /// Its vote at each epoch read.
    pub votes: [Option<Vote>; EPOCHS],
}

impl Reply {
    fn is_empty(&self) -> bool {
        self.decision.is_none() && self.votes.iter().all(Option::is_none)
    }
}

/// The value of a first ballot as VFindSafe gives it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Transfer {
    /// A first set.
    Value(Set),
    /// Every value is safe.
    Free,
    /// Nothing: some read set is no read quorum.
    Unknown,
}

/// A bug planted in the rules, to show that the model finds it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum DecreeMutant {
    /// No planted bug.
    #[default]
    None,
    /// A member pushes nothing when it reports.
    SkipPush,
    /// A report promises nothing.
    NoPromise,
    /// A receiver that the decree names as not reached computes the value.
    UnreachedComputes,
    /// A receiver counts every reply it holds, from outside the decree's
    /// read sets too.
    OtherReadSet,
    /// A report holds the votes of the epoch before only, not of the
    /// whole region.
    RegionNotRead,
    /// A round stops at an epoch whose read quorum shows no vote, whether
    /// its first ballot is settled or not.
    StopsAtUnsettled,
    /// A member answers a round before it takes the decree the round
    /// carries.
    AnswersBeforeDecree,
    /// A member that lost its state answers rounds from nothing.
    LostStateAnswers,
    /// A member that knows the decision answers a phase 1 with nothing.
    DecisionUnsaid,
    /// Settling needs no write quorum of receivers reached, in the rules
    /// and in the definition alike.
    SettledIgnoresUnreached,
    /// Settling reads only the epoch before, in the rules and in the
    /// definition alike.
    SettledIgnoresRegion,
    /// A worker computes settling as the epoch before alone, while the
    /// definition reads the region.
    CachedSettlingSkipsRegion,
    /// A keeper proposes a null change without a comeback since the
    /// decree before.
    NullWithoutComeback,
    /// The completion waits for every lifetime of the region with its
    /// state, dead or not.
    WaitsForTheDead,
}

/// A message in flight.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Msg {
    /// From a client: a first use at an epoch.
    First(u8, u8),
    /// A reply pushed for the change to an epoch.
    Push(u8, Reply),
    /// Phase 1 of a round: the epoch whose first set it reads, and the
    /// round's ballot.
    Resolve(u8, Ballot),
    /// Phase 2: the ballot and the value.
    Settle(Ballot, Set),
    /// A decision: what a resolver tells, or a client's `used` notice.
    Know(Set),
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
    Voted(Ballot, Set),
    Decided(Set),
    Newer(u8),
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
struct Member {
    alive: bool,
    /// It started again without its state: no longer the acceptor.
    lost: bool,
    /// Membership declared its lifetime dead while it still runs.
    declared: bool,
    /// It is a later lifetime of the declared one, with its state.
    later: bool,
    /// The latest epoch it knows of.
    epoch: u8,
    /// The latest change it knows complete.
    heard: u8,
    /// The latest change it promised the first ballot of.
    carried: u8,
    /// The changes it reports for.
    owes: Set,
    /// The latest change it reported done for.
    done: u8,
    /// Per change, the workers whose `taken` its pushes wait for.
    pushing: [Set; EPOCHS],
    /// Per change, the workers its pushes counted as taken without an
    /// answer, which its report names.
    skipped: [Set; EPOCHS],
    promise: Option<Ballot>,
    votes: [Option<Vote>; EPOCHS],
    decision: Option<Set>,
    /// Per change, the replies it holds, its own included: sender, reply.
    replies: [Vec<(u8, Reply)>; EPOCHS],
    /// Per epoch, the value it computed for that first ballot.
    transfer: [Option<Transfer>; EPOCHS],
    /// The epochs whose first ballot it computed as settled.
    settled: Set,
    /// The clients whose first use it holds.
    held: Vec<(u8, u8)>,
}

impl Member {
    /// Whether it is up as the acceptor it was: alive, with its state,
    /// and not declared dead without having come back.
    fn up(&self) -> bool {
        self.alive && !self.lost && (!self.declared || self.later)
    }

    /// Whether it can vote at all: alive and with its state.
    fn acts(&self) -> bool {
        self.alive && !self.lost
    }

    fn promised_at_most(&self, b: Ballot) -> bool {
        self.promise.is_none_or(|p| p <= b)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Client {
    Waiting,
    Running(u8, Vec<(u8, Ballot, Set)>),
    Ended,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Round {
    by: u8,
    ballot: Ballot,
    /// The epoch whose first set phase 1 reads.
    reading: u8,
    answered: Set,
    best: Option<Vote>,
    /// The value of phase 2, once phase 1 found it.
    value: Option<Set>,
    settled: Set,
}

/// A law a step broke.
const UNSAFE: u8 = 1;
const UNLIKE: u8 = 2;
const GROUNDLESS: u8 = 4;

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
    /// The latest change completed.
    complete: u8,
    /// Per change, the lifetimes its decree names as having reported.
    reported: [Set; EPOCHS],
    /// Per change, the lifetimes its decree names as not reached.
    unreached: [Set; EPOCHS],
    /// Per change, each reporter's reply as it pushed it.
    snaps: [Vec<(u8, Reply)>; EPOCHS],
    open: Vec<Round>,
    /// The rounds started, less those whose resolver died with them open.
    rounds: u8,
    /// The bids taken.
    bids: u8,
    /// Round messages that may still be answered into the void or handled
    /// twice.
    faults: u8,
    /// Whether an answer was lost: the link's resend is not modelled.
    deaf: bool,
    /// Every vote cast: ballot, acceptor, value.
    cast: Vec<(Ballot, u8, Set)>,
    /// The values that clients learned as the key's first set.
    learned: Vec<Set>,
    /// Whether a first use completed.
    used: bool,
    /// The lifetimes that came back since the latest decree.
    back: Set,
    /// The declarations left of lifetimes that came back: a worker that
    /// flaps.
    flaps: u8,
    /// The laws a step broke.
    broken: u8,
}

/// The faults of round messages a run may have.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Faults {
    /// Answers lost and messages handled twice.
    Both,
    /// Answers lost only.
    Lost,
    /// Messages handled twice only.
    Twice,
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
    /// A worker learns that the next change is complete.
    Hear(u8),
    /// A worker reports the change it pushed for done.
    Report(u8),
    /// A worker dies for good.
    Die(u8),
    /// A worker starts again without its state.
    Forget(u8),
    /// Membership declares a worker dead while it still runs.
    Declare(u8),
    /// A worker declared dead comes back with its state, as a later
    /// lifetime, once a change dropped it.
    Return(u8),
    /// A worker starts a round.
    Resolve(u8),
    /// A message is handled.
    Deliver(Envelope),
    /// The messages still in flight from a worker that died are lost.
    Drop(u8),
    /// A round message is handled and its answer lost.
    Mute(Envelope),
    /// A round message is handled and stays in flight, to be handled
    /// again.
    Twice(Envelope),
}

impl Action {
    /// Whether the action is a fault: something that may happen, not
    /// something left to do.
    pub fn is_fault(&self) -> bool {
        matches!(
            self,
            Action::Die(_)
                | Action::Forget(_)
                | Action::Declare(_)
                | Action::Return(_)
                | Action::Drop(_)
                | Action::Mute(_)
                | Action::Twice(_)
        )
    }
}

/// A scenario.
#[derive(Clone, Debug)]
pub struct DecreeModel {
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
    /// The workers that may be declared dead while they run, and come
    /// back with their state.
    pub returning: Set,
    /// The most rounds open at once.
    pub resolvers: usize,
    /// The most rounds started in a run, not counting those whose
    /// resolver died with them open.
    pub rounds: u8,
    /// Whether a member of the latest first set may run a round where it
    /// needs none: a round is safe whenever it runs.
    pub eager: bool,
    /// The budget of round messages answered into the void or handled
    /// twice.
    pub faults: u8,
    /// Which of those faults the budget may be spent on.
    pub kinds: Faults,
    /// The epoch of each client's first use.
    pub clients: Vec<u8>,
    /// Whether every client must end once nothing is left to do.
    pub live: bool,
    /// How many times in a run a lifetime that came back may be declared
    /// dead again, and come back again.
    pub flaps: u8,
    /// The planted bug.
    pub mutant: DecreeMutant,
}

impl DecreeModel {
    /// The same model with a planted bug.
    pub fn with(self, mutant: DecreeMutant) -> Self {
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

    fn all(&self) -> Set {
        self.stems.iter().fold(0, |a, &s| a | s)
    }

    fn send(w: &mut World, from: u8, to: u8, msg: Msg) {
        let e = Envelope { from, to, msg };
        let k = key(&e);
        if !w.net.iter().any(|(x, y)| *x == k && *y == e) {
            let at = w.net.partition_point(|(x, _)| *x < k);
            w.net.insert(at, (k, e));
        }
    }

    /// Whether a certified change dropped `m`.
    fn dropped(&self, w: &World, m: u8) -> bool {
        (1..=w.certified as usize).any(|c| self.stems[c - 1] & !self.stems[c] & bit(m) != 0)
    }

    /// Whether a push to `m` counts as taken without an answer: it is
    /// dead (see the reductions), lost its state, or was dropped and has
    /// not come back.
    fn unreachable(&self, w: &World, m: u8) -> bool {
        let n = &w.members[m as usize];
        !n.alive || n.lost || (n.declared && !n.later && self.dropped(w, m))
    }

    /// Whether settling the change to `c` holds, from the epoch `j0`
    /// settled below it, the decree's sets and placement.
    fn settles(&self, c: u8, j0: u8, reported: Set, unreached: Set, cached: bool) -> bool {
        let mutant = self.mutant;
        let region = mutant == DecreeMutant::SettledIgnoresRegion
            || (cached && mutant == DecreeMutant::CachedSettlingSkipsRegion);
        let from = if region { c - 1 } else { j0 };
        let read = (from..c).all(|j| {
            let s = self.place(j as usize);
            (s & reported).count_ones() >= read_quorum(s)
        });
        let s = self.place(c as usize);
        let reached = mutant == DecreeMutant::SettledIgnoresUnreached
            || (s & !unreached).count_ones() >= write_quorum(s);
        read && reached
    }

    /// The first ballots settled by definition, up to the change to
    /// `upto`: the recursion of rule 7 over the decrees.
    pub(crate) fn settled_by_definition(&self, w: &World, upto: u8) -> Set {
        let mut bits = bit(0);
        for c in 1..=upto {
            let j0 = below(bits, c);
            if self.settles(
                c,
                j0,
                w.reported[c as usize],
                w.unreached[c as usize],
                false,
            ) {
                bits |= bit(c);
            }
        }
        bits
    }

    /// VFindSafe for the first ballot of `c`, on `replies` of the
    /// lifetimes in `reported`, from `c - 1` down to the latest epoch
    /// that `settled` holds.
    fn vfind(&self, c: u8, reported: Set, replies: &[(u8, Reply)], settled: Set) -> Transfer {
        let counted = || replies.iter().filter(|(f, _)| reported & bit(*f) != 0);
        if let Some(d) = counted().find_map(|(_, r)| r.decision) {
            return Transfer::Value(d);
        }
        let j0 = below(settled, c);
        for j in (j0..c).rev() {
            let s = self.place(j as usize);
            if (s & reported).count_ones() < read_quorum(s) {
                return Transfer::Unknown;
            }
            let best = counted()
                .filter(|(f, _)| s & bit(*f) != 0)
                .filter_map(|(_, r)| r.votes[j as usize])
                .max();
            if let Some((_, v)) = best {
                return Transfer::Value(v);
            }
        }
        Transfer::Free
    }

    /// Member `m` votes `v` at `b`, checking the fundamental invariant
    /// first.
    fn cast(&self, w: &mut World, m: u8, b: Ballot, v: Set) {
        if !self.safe(w, b, v) {
            w.broken |= UNSAFE;
        }
        let entry = (b, m, v);
        if let Err(at) = w.cast.binary_search(&entry) {
            w.cast.insert(at, entry);
        }
        let n = &mut w.members[m as usize];
        n.votes[b.epoch as usize] = Some((b, v));
        if n.promise.is_none_or(|p| p < b) {
            n.promise = Some(b);
        }
    }

    /// Member `m` stores the decision `v`, and drops its votes (rule 9).
    fn know(w: &mut World, m: u8, v: Set) {
        let n = &mut w.members[m as usize];
        if n.decision.is_none() {
            n.decision = Some(v);
            n.votes = [None; EPOCHS];
        }
    }

    /// Brings `w` to the one form that every state with the same meaning
    /// shares (see the module's reductions).
    fn canonical(&self, w: &mut World) {
        let lost_answers = self.mutant == DecreeMutant::LostStateAnswers;
        let members = &w.members;
        w.net.retain(|(_, e)| {
            let n = &members[e.to as usize];
            match e.msg {
                Msg::First(..) => !n.lost,
                Msg::Know(v) => !n.lost && n.decision != Some(v),
                Msg::Resolve(..) | Msg::Settle(..) => !n.lost || lost_answers,
                Msg::Push(..) => true,
            }
        });
        for n in w.members.iter_mut() {
            if n.alive {
                let (votes, decision, epoch) = (n.votes, n.decision, n.epoch);
                n.held.retain(|&(i, e)| {
                    matches!(w.clients[i as usize], Client::Running(x, _) if x == e)
                        || (decision.is_none() && epoch <= e && votes[e as usize].is_none())
                });
                n.held.sort_unstable();
                n.held.dedup();
                if !n.lost {
                    let settled = n.settled;
                    for (j, vote) in n.votes.iter_mut().enumerate() {
                        if settled >> (j + 1) != 0 {
                            *vote = None;
                        }
                    }
                }
            } else {
                *n = Member {
                    alive: false,
                    done: n.done,
                    skipped: n.skipped,
                    ..Member::default()
                };
            }
        }
        w.open.sort_unstable_by_key(|r| r.ballot);
    }
}

mod acceptors;
mod properties;
mod rounds;
mod scenarios;
mod search;

pub use search::ALWAYS;
