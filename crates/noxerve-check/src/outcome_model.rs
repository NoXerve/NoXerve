//! A Stateright model of what stem changes do to the first set of one
//! object: its outcome at each epoch, carried by the changes and
//! resolved by questions (docs/protocol.md, section 9.5, "Stem set",
//! rules 6 to 13).
//!
//! The stem set is designed and not built yet, so this model states the
//! protocol's rules itself. It runs five sets of rules, the design as it
//! stands and the four before it that reviews found unsound:
//!
//! - [`Rules::Exempting`], the first design: a member that was in the
//!   object's first set at the epoch before counts as resolved, and a
//!   change completes only once every lifetime answered;
//! - [`Rules::Shortcut`], the second: an outcome per epoch, with a
//!   completion that counts out the lifetimes that are over, but a
//!   member's report promises nothing, a member that lost its state still
//!   answers, and a worker keeps only the latest stem;
//! - [`Rules::Third`], the third: a worker drops its own record once it
//!   left the object's first set, a lifetime that comes back after the
//!   completion counted it out ignores its records, and the completion
//!   leaves an epoch undecided only once a write quorum of its first set
//!   is in the out set;
//! - [`Rules::Fourth`], the fourth: a push to a lifetime that is over
//!   counts as taken, and its receiver derives outcomes as if it took it;
//!   and a lifetime the completion counted out answers no round after it
//!   where enough of the first set are outside the out set, so a round
//!   stalls once one of those dies;
//! - [`Rules::Current`], the design as it stands.
//!
//! Each scenario is an execution that a review found, or the ground of a
//! planted bug. Under the rules it was found in, the model finds it;
//! under the current rules it holds.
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
//!   accepting first uses at the epoch before, in that step. It pushes
//!   once it knows the change before complete, under the current rules,
//!   and at once under the others; it marks the epochs before whose
//!   outcome it does not know if it holds anything of the object. It
//!   reports done once every push was taken and the change before is
//!   complete, at a time of the search's choice ([`Action::Report`]), and
//!   the report promises the completion's ballot for the
//!   outcome at the epoch before. Under the current rules a push to a
//!   lifetime declared dead counts as taken only once a certified change
//!   dropped it, and the report names it as not reached. A change is
//!   complete once every lifetime of the set before reported, or is over
//!   (dead, without its state, or declared dead and dropped). Those over
//!   without having reported are the change's out set.
//! - **Outcomes.** Each member keeps, per epoch, its promise and what it
//!   accepted; a first use is `used` under ballot 0. Once a change is
//!   complete, a member knows the outcome at the epoch before from what
//!   was pushed (rule 8), unless a push did not reach it. Otherwise it
//!   resolves the outcome: a round of Paxos on the first set there, with
//!   at most [`OutcomeModel::resolvers`] rounds open at once, and the
//!   resolver tells the sets of both epochs. A round after the completion
//!   whose resolver took every push knows the completion's value, and
//!   asks the out set too.
//! - **Upkeep.** A worker that left the object's first set, once the
//!   change that removed it is complete and it pushed what it holds on,
//!   drops what was pushed to it, and under the third design its own
//!   record and promise too ([`Action::Prune`]).
//! - **Clients.** Each client uses the key first at its epoch, once that
//!   epoch is certified, and completes on a write quorum of the first set.
//!   A member that cannot answer yet holds the request.
//! - **Faults.** Workers in [`OutcomeModel::mortal`] may die for good, and
//!   then any message they sent may be lost. Workers in
//!   [`OutcomeModel::amnesiac`] may start again without their state.
//!   Workers in [`OutcomeModel::returning`] may be declared dead while
//!   they still run, which lets a change drop them, and may then come
//!   back as a later lifetime with their state. Up to
//!   [`OutcomeModel::faults`] round messages (`resolve`, `settle`) are
//!   handled with their answer lost, or handled twice, and a message of a
//!   round its resolver gave up is still handled. A request that is lost
//!   is one never handled, which every run already covers: the properties
//!   that always hold are checked in every state. Nothing else is lost or
//!   duplicated: a link that opens again sends again (rule 13), so the
//!   key need stay usable only in runs that lost no answer.
//!
//! # Properties
//!
//! - always: the key is used at one epoch at most, counting both first
//!   uses that complete and outcomes `used` that a write quorum accepted;
//! - always: at each epoch, one outcome at most is chosen (a write quorum
//!   accepted it under one ballot) or known by any member;
//! - always, if [`OutcomeModel::live`] and no first set of the key lost a
//!   write quorum: once nothing but a fault is left to do, the key can be
//!   used: under the first design, a write quorum of one of its first sets
//!   serves it; under the outcome rules, a write quorum of its latest
//!   first set knows it `used` on a set with a write quorum up, or knows
//!   it `void` before and takes a first use;
//! - sometimes: a first use completes;
//! - sometimes: two rounds are open, one on each side of the completion.
//!
//! # Reductions
//!
//! Each makes the search smaller without losing an execution that a
//! property can tell apart; the counterexamples that reviews found are
//! tests, and each must still be found.
//!
//! - **Pushes are batched per receiver**, as rule 6 says: one message per
//!   sender, receiver and change carries the record and the markers. A
//!   receiver that took one item of a batch and not another is not a
//!   state the protocol has.
//! - **A dead lifetime is dropped as it dies.** Rule 7 counts a lifetime
//!   out once a certified change dropped it, and a dead one is always
//!   dropped by a later change, which the fixed chain of stems may not
//!   hold. A dead lifetime takes nothing and answers nothing, so its drop
//!   changes only when pushes to it count as taken and when the completion
//!   may count it out. Both stay the search's choice after that, so every
//!   run with a later drop is a run here too.
//! - **A dead worker's messages are lost all at once** ([`Action::Drop`]).
//!   Any of them may be delivered first, one by one, so every subset of
//!   them is lost in some run. Losing them one at a time only adds orders
//!   of losses, which no worker can see, since none of them arrives.
//! - **A sender's record with the larger ballot stands.** Records carry
//!   their ballot, and a member's acceptances only rise, so an older
//!   record that arrives late says nothing the newer one does not.
//! - **One form per state.** Held first uses and completed first uses are
//!   kept sorted, and open rounds sorted by ballot: their order means
//!   nothing. A worker that died keeps only what is read of it: whether
//!   it lost its state, its epoch, its reports (for the completion's out
//!   set) and its acceptances (for the outcomes chosen). It answers
//!   nothing and takes nothing, and messages to it are dropped, so the
//!   rest of it is never read.
//! - **Reports come only where they matter** ([`Action::Report`]). A
//!   report changes the member's count of reports and its promise at the
//!   epoch it reports for. Only the completion, the member's handling of
//!   a round at that epoch or a later one, its upkeep and its own faults
//!   read them; its carrying of a later change gives the same state
//!   either side of the report, and no property reads them. So a member
//!   reports alone only where its handling of such a round or its upkeep
//!   may come next, or where nothing but faults is left; it reports just
//!   before each of its own faults, in one step with it; and where the
//!   reports that may come are all the completion waits for, they and the
//!   completion are one step. A run with a report earlier is the same run
//!   with the report moved later, to just before the next step that reads
//!   it, through steps that neither read nor change what it changes; each
//!   state on the way breaks a property exactly when the state it stands
//!   for does, and a report that may come stays one that may come.
//! - **A record is not dropped once its outcome is known**, though rule
//!   13 lets it go then: a member that knows the outcome answers with it
//!   and accepts no other, so its record is not read again.
//!
//! Not used: symmetry, since few workers of a scenario share a role (its
//! rank decides the sets that hold it, and whether it may die is its
//! own), so it would gain a factor of two at most; and partial orders,
//! since almost every step changes what some property or later step
//! reads, so few steps are independent.

use std::hash::{DefaultHasher, Hash, Hasher};

use stateright::{Model, Property};

/// A set of the workers 1 to 7, one bit each.
pub type Set = u8;

/// The most epochs a scenario has.
pub const EPOCHS: usize = 3;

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
    /// The third design.
    Third,
    /// The fourth design.
    Fourth,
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
    /// A worker keeps no earlier stems.
    ForgetRegions,
    /// A worker marks an epoch undecided only where it accepted something
    /// there.
    MarkOnlyAtEpoch,
    /// A worker pushes as soon as it learns of a change, before the change
    /// before is complete.
    PushAtOnce,
    /// A member that accepts a settle after its pushes and before its
    /// report does not push the record again.
    SkipRepush,
    /// A lifetime the completion counted out answers every round after
    /// it.
    OutSetAnswers,
    /// A lifetime the completion counted out answers no round after it,
    /// also where too few of the first set are outside the out set.
    NoResidualAnswers,
    /// A worker that left the first set drops its own record and promise.
    DropOwnRecord,
    /// A later lifetime of one the completion counted out ignores its own
    /// records.
    ReturnIgnoresRecords,
    /// A receiver that a push counted as taken did not reach derives
    /// outcomes by rule 8 as if it took it.
    UnnamedReceivers,
    /// A lifetime that a push did not reach reports the next change.
    UnreachedReports,
    /// A round that knows the completion's value settles what its
    /// promises accepted below the completion's ballot instead.
    DecreeValueIgnored,
    /// The completion leaves an epoch undecided only once the whole first
    /// set there is in the out set, so rule 8 may give `void` where the
    /// reports are no read quorum. It takes the place of a plant of the
    /// boundary before, which left an epoch undecided only once a write
    /// quorum was in the out set, one lifetime more for a set of even
    /// size. Under these rules that boundary breaks nothing: where it
    /// differs, the reports are still a read quorum, so `void` is safe, and
    /// a round that knows the completion's value hears the out set, so the
    /// key stays usable. Its search of `returning` ends without a
    /// counterexample.
    LooseBoundary,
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

/// The items of one push, at most one record and one marker per earlier
/// epoch.
pub type Batch = [Option<Item>; EPOCHS];

/// A message in flight.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Msg {
    /// From a client: a first use at an epoch.
    First(u8, u8),
    /// What a worker pushes, carrying the change to an epoch: one batch
    /// per receiver (rule 6).
    Push(u8, Batch),
    /// Phase 1 of a resolution of the outcome at an epoch, with a ballot,
    /// and whether the round knows the completion's value there.
    Resolve(u8, u8, bool),
    /// Phase 2, with the outcome, and as above.
    Settle(u8, u8, Outcome, bool),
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
    /// Membership declared its lifetime dead while it still runs.
    declared: bool,
    /// It is a later lifetime of the declared one, with its state.
    later: bool,
    /// The latest epoch it knows of.
    epoch: u8,
    /// The latest change it pushed for.
    carried: u8,
    /// The latest change to an epoch it reported done for.
    done: u8,
    /// Per change, the workers whose `taken` its pushes wait for.
    pushing: [Set; EPOCHS],
    /// Per change, the workers its pushes counted as taken without an
    /// answer, which its report names.
    skipped: [Set; EPOCHS],
    /// Per epoch: the largest ballot promised, and what it accepted.
    promised: [u8; EPOCHS],
    accepted: [Option<(u8, Outcome)>; EPOCHS],
    /// Per epoch, the outcome it knows.
    known: [Option<Outcome>; EPOCHS],
    /// Per epoch, the records pushed to it: sender, ballot, outcome.
    records: [Vec<(u8, u8, Outcome)>; EPOCHS],
    /// The epochs pushed to it as undecided.
    undecided: u8,
    /// The epochs whose pushed records it dropped (rule 13).
    pruned: u8,
    /// First design: the epoch of the first set it is pinned to.
    pin: Option<u8>,
    /// The clients whose first use it holds.
    held: Vec<u8>,
}

impl Member {
    /// Whether its lifetime is over or out of reach: dead, without its
    /// state, or declared dead and not come back.
    fn gone(&self) -> bool {
        !self.alive || self.lost.is_some() || (self.declared && !self.later)
    }

    /// Whether it holds anything of the object. A promise alone does not
    /// count: it would only add markers, and fewer markers let more
    /// workers infer `void`, so the search loses no run that breaks the
    /// key's one first set.
    fn holds(&self) -> bool {
        self.accepted.iter().any(Option::is_some)
            || self.records.iter().any(|r| !r.is_empty())
            || self.known.iter().any(Option::is_some)
            || self.undecided != 0
            || !self.held.is_empty()
    }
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
    /// The completion's value, if the resolver took every push of the
    /// change after the epoch it resolves.
    decreed: Option<Outcome>,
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
    /// Per change, the lifetimes its reports name as not reached by a push
    /// that counted as taken: its completion names them.
    unreached: [Set; EPOCHS],
    /// The rounds open.
    open: Vec<Round>,
    /// The rounds started, less those whose resolver died with them open,
    /// and whether one started before a completion.
    rounds: u8,
    early: bool,
    /// The ballots taken: one per round started.
    ballots: u8,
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
    /// Per outcome, the epochs at which it was chosen or known.
    told: [Set; 2],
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
    /// A worker reports the next change done.
    Report(u8),
    /// A worker reports the next change done, and then the action comes:
    /// one of its faults, the completion, or another such report.
    Reported(u8, Box<Action>),
    /// A worker dies for good.
    Die(u8),
    /// A worker starts again without its state.
    Forget(u8),
    /// Membership declares a worker dead while it still runs.
    Declare(u8),
    /// A worker declared dead starts again with its state, as a later
    /// lifetime, once a change dropped it.
    Return(u8),
    /// A worker drops what rule 13 lets it drop.
    Prune(u8),
    /// A client starts its first use.
    Start(u8),
    /// A worker takes the outcome that rule 8 gives it.
    Conclude(u8),
    /// A worker starts a resolution.
    Resolve(u8),
    /// A message is handled.
    Deliver(Envelope),
    /// The messages still in flight from a worker that died are lost.
    /// Those it was to deliver are delivered first, one by one, so every
    /// subset of them is lost in some run.
    Drop(u8),
    /// A round message is handled and its answer lost, from the fault
    /// budget.
    Mute(Envelope),
    /// A round message is handled and stays in flight, to be handled
    /// again, from the budget.
    Twice(Envelope),
}

impl Action {
    /// Whether the action is a fault: something that may happen, not
    /// something left to do.
    pub fn is_fault(&self) -> bool {
        if let Action::Reported(_, then) = self {
            return then.is_fault();
        }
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
    /// The workers that may be declared dead while they run, and come
    /// back with their state.
    pub returning: Set,
    /// The most resolution rounds open at once.
    pub resolvers: usize,
    /// The most resolution rounds started in a run, not counting those
    /// whose resolver died with them open.
    pub rounds: u8,
    /// Whether a member may resolve an outcome that rule 8 gives it: a
    /// round is safe whenever it runs, and this lets one run after the
    /// completion where nobody needs it.
    pub eager: bool,
    /// The budget of round messages answered into the void or handled
    /// twice.
    pub faults: u8,
    /// Which of those faults the budget may be spent on.
    pub kinds: Faults,
    /// Whether workers drop what rule 13 lets them drop. Off only to
    /// tell one execution of the third design from another.
    pub prunes: bool,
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

    /// The fourth design or the current one: pushes wait for the change
    /// before, the out set is decided by the lifetimes outside it, and
    /// workers keep their own records.
    fn since_fourth(&self) -> bool {
        matches!(self.rules, Rules::Fourth | Rules::Current)
    }

    /// The third design or the current one: reports promise, lost states
    /// are silent, rounds after the completion carry it.
    fn since_third(&self) -> bool {
        matches!(self.rules, Rules::Third | Rules::Current)
    }

    /// Whether a report promises the completion's ballot.
    fn done_promises(&self) -> bool {
        self.since_third() && self.mutant != OutcomeMutant::DonePromisesNothing
    }

    /// Whether workers keep the stems of undecided epochs.
    fn keeps_regions(&self) -> bool {
        self.since_third() && self.mutant != OutcomeMutant::ForgetRegions
    }

    /// Whether a lifetime that lost its state stays silent in rounds.
    fn lost_silent(&self) -> bool {
        self.since_third() && self.mutant != OutcomeMutant::LostStateAnswers
    }

    /// Whether a worker pushes for a change only once it knows the change
    /// before complete.
    fn defers(&self) -> bool {
        self.since_fourth() && self.mutant != OutcomeMutant::PushAtOnce
    }

    /// Whether a worker that left the first set drops its own record.
    fn drops_own(&self) -> bool {
        self.rules == Rules::Third
            || (self.since_fourth() && self.mutant == OutcomeMutant::DropOwnRecord)
    }

    /// Whether a lifetime that comes back after a completion counted it
    /// out ignores its own records.
    fn return_ignores(&self) -> bool {
        self.rules == Rules::Third
            || (self.since_fourth() && self.mutant == OutcomeMutant::ReturnIgnoresRecords)
    }

    /// Whether member `node` marks epoch `j` undecided when it does not
    /// know the outcome there. The third design said so whatever it held;
    /// the current rules, for each object it holds anything of.
    fn marks(&self, node: &Member, j: usize) -> bool {
        match self.rules {
            Rules::Third => true,
            Rules::Fourth | Rules::Current if self.mutant != OutcomeMutant::MarkOnlyAtEpoch => {
                node.holds()
            }
            _ => node.accepted[j].is_some(),
        }
    }

    /// Whether the outcome at `j` is left to the lifetimes the completion
    /// counted out: under the current rules, fewer than a write quorum of
    /// the first set there are outside the out set; before, a write quorum
    /// of it was in it.
    fn residual(&self, w: &World, j: usize) -> bool {
        let s = self.place(j);
        let out = w.outs[j + 1];
        if self.current() && self.mutant == OutcomeMutant::LooseBoundary {
            s & !out == 0
        } else if self.since_fourth() {
            (s & !out).count_ones() < write_quorum(s)
        } else {
            (s & out).count_ones() >= write_quorum(s)
        }
    }

    fn send(w: &mut World, from: u8, to: u8, msg: Msg) {
        let e = Envelope { from, to, msg };
        let k = key(&e);
        if !w.net.iter().any(|(x, y)| *x == k && *y == e) {
            let at = w.net.partition_point(|(x, _)| *x < k);
            w.net.insert(at, (k, e));
        }
    }

    /// Member `m` learns outcome `o` at `j`, unless it knows one already;
    /// either way the outcome counts as told.
    fn know(w: &mut World, m: u8, j: usize, o: Outcome) {
        let k = &mut w.members[m as usize].known[j];
        if k.is_none() {
            *k = Some(o);
        }
        w.told[o as usize] |= bit(j as u8);
    }

    /// Records each outcome as chosen at `j` if a write quorum accepted it
    /// under one ballot.
    fn note_chosen(&self, w: &mut World, j: usize) {
        let s = self.place(j);
        for o in [Outcome::Used, Outcome::Void] {
            let quorum = members(s).any(|m| {
                let Some((b, x)) = w.members[m as usize].accepted[j] else {
                    return false;
                };
                let same = members(s)
                    .filter(|&y| w.members[y as usize].accepted[j] == Some((b, o)))
                    .count();
                x == o && (same as u32) >= write_quorum(s)
            });
            if quorum {
                w.told[o as usize] |= bit(j as u8);
                if o == Outcome::Used {
                    w.chosen |= bit(j as u8);
                }
            }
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

    /// Brings `w` to the one form that every state with the same meaning
    /// shares, so that the search visits it once (see the module's
    /// reductions).
    fn canonical(w: &mut World) {
        for n in w.members.iter_mut() {
            if n.alive {
                n.held.sort_unstable();
                n.held.dedup();
            } else {
                *n = Member {
                    alive: false,
                    lost: n.lost,
                    epoch: n.epoch,
                    done: n.done,
                    accepted: n.accepted,
                    ..Member::default()
                };
            }
        }
        w.firsts.sort_unstable();
        w.open.sort_unstable_by_key(|r| r.ballot);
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
                self.carry_owed(w, m);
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
        // A worker that dropped what was pushed to it there derives
        // nothing from it.
        if (w.complete as usize) < e + 1 || node.pruned & bit(e as u8) != 0 {
            return None;
        }
        // Under the current rules, nor does one that a push of the change
        // to `c` did not reach, at `c - 1` or before.
        if self.current() && self.mutant != OutcomeMutant::UnnamedReceivers {
            let first = (0..=e).find(|&j| node.known[j].is_none()).unwrap_or(e);
            if (first + 1..=e + 1).any(|c| w.unreached[c] & bit(m) != 0) {
                return None;
            }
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
            // markers that set's members push, and, since the third
            // design, from the undecided epochs whose stems it keeps.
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
                // Under the current rules the completion's value is `void`
                // where no lifetime outside the out set pushed a record: a
                // record that one of the out set pushed late counts for
                // nothing (see `decree_value`).
                let out = if self.current() { w.outs[e + 1] } else { 0 };
                let empty = records.iter().all(|(from, _, _)| out & bit(*from) != 0)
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
            Msg::Push(c, items) => {
                for item in items.into_iter().flatten() {
                    let node = &mut w.members[to as usize];
                    match item {
                        Item::Record(j, b, o) => {
                            // A sender's record with the larger ballot stands.
                            let r = &mut node.records[j as usize];
                            if r.iter().any(|(x, y, _)| *x == from && *y >= b) {
                                continue;
                            }
                            r.retain(|(x, _, _)| *x != from);
                            r.push((from, b, o));
                            r.sort_unstable_by_key(|x| x.0);
                        }
                        Item::UsedAt(j) => Self::know(w, to, j as usize, Outcome::Used),
                        Item::Undecided(j) => node.undecided |= bit(j),
                        Item::Pin(j) => {
                            if node.pin.is_none() {
                                node.pin = Some(j);
                            }
                        }
                    }
                }
                // Taken once no batch of the change from the sender is
                // left in flight to it: a push again after a late settle
                // is a batch of its own.
                let more = w.net.iter().any(|(_, x)| {
                    x.from == from && x.to == to && matches!(x.msg, Msg::Push(d, _) if d == c)
                });
                if !more {
                    w.members[from as usize].pushing[c as usize] &= !bit(to);
                }
                self.settle_held(w, to);
            }
            Msg::Resolve(j, b, d) => self.resolve(w, to, j, b, d, heard),
            Msg::Settle(j, b, value, d) => self.settle(w, to, j, b, value, d, heard),
        }
    }
}

mod carrying;
mod properties;
mod rounds;
mod scenarios;
mod search;
