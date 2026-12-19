//! Finding a name's first set, or deciding it: one operation, from its
//! first request to its outcome.

use std::collections::BTreeSet;

use noxerve_placement::WorkerId;

use super::heard::Heard;
use super::{Answer, Ask, Ballot, Deciders, Name, Newest, Outgoing, Reply, Request, Vote, sorted};
use crate::Incarnation;
use crate::contention::{Next, Proposer, Ranking, Wait};
use crate::register::RequestId;

/// How a [`Decision`] ended.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Outcome {
    /// The name's first set is decided.
    First {
        /// The first set.
        first: Vec<WorkerId>,
        /// The newest set reported, unless it is the first: the one to try
        /// first. It may be out of date.
        newest: Option<Newest>,
    },
    /// No set was decided when the operation asked: the name was never
    /// used. Only [`Decision::find`] ends so, and it leaves nothing behind.
    Never,
    /// A majority of the deciders keeps the report.
    Reported,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Kind {
    Find,
    Propose(Vec<WorkerId>),
    Report(Vec<WorkerId>, Newest),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Phase {
    Look,
    Prepare,
    Accept,
    Report,
    /// Waits for the round of a proposer that goes first, looking.
    Wait,
    Done,
}

/// What an answer says of the rounds on the name.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
struct Seen {
    promised: Ballot,
    vote: Option<Vote>,
}

/// One operation on a name: a state machine that takes replies and returns
/// requests.
///
/// Deciders frozen by a move decide nothing. Where the rest are no majority,
/// or don't answer as one, the operation is [blocked](Self::is_blocked), and
/// goes on once somebody completes the move ([`Move::complete`](super::Move::complete)), as a mover may be gone.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Decision {
    me: (WorkerId, Incarnation),
    id: RequestId,
    deciders: Deciders,
    name: Name,
    kind: Kind,
    phase: Phase,
    heard: Heard<Seen>,
    /// Those that said the part is moving.
    moving: BTreeSet<WorkerId>,
    /// Whether a round of the caller's loop has passed in this phase while
    /// the part was moving.
    waited: bool,
    /// The deciders that one which missed its install is still one of, and
    /// whether a round of the caller's loop has passed since.
    older: Option<(Deciders, bool)>,
    /// The largest ballot seen.
    above: Ballot,
    ballot: Ballot,
    /// What the accept phase proposes.
    set: Vec<WorkerId>,
    ranking: Ranking,
    waiting: Option<Wait<Ballot>>,
    outcome: Option<Outcome>,
}

impl Decision {
    /// Finds the first set of `name` without deciding one: for a read.
    /// `op` must differ from the numbers of the worker's other operations
    /// in this incarnation.
    pub fn find(
        me: (WorkerId, Incarnation),
        op: u64,
        deciders: Deciders,
        name: Name,
    ) -> (Self, Outgoing) {
        Self::start(me, op, deciders, name, Kind::Find)
    }

    /// Finds the first set of `name`, and decides one if there is none:
    /// `set`, unless another operation came first. `set` must not be empty.
    pub fn propose(
        me: (WorkerId, Incarnation),
        op: u64,
        deciders: Deciders,
        name: Name,
        set: impl IntoIterator<Item = WorkerId>,
    ) -> (Self, Outgoing) {
        Self::start(me, op, deciders, name, Kind::Propose(sorted(set)))
    }

    /// Reports that the name's own set, which began as `first`, moved to
    /// `newest`. A member that the name's set dropped keeps its pointer to
    /// the newest set until this ended.
    pub fn report(
        me: (WorkerId, Incarnation),
        op: u64,
        deciders: Deciders,
        name: Name,
        first: impl IntoIterator<Item = WorkerId>,
        newest: Newest,
    ) -> (Self, Outgoing) {
        Self::start(me, op, deciders, name, Kind::Report(sorted(first), newest))
    }

    fn start(
        me: (WorkerId, Incarnation),
        op: u64,
        deciders: Deciders,
        name: Name,
        kind: Kind,
    ) -> (Self, Outgoing) {
        let mut this = Self {
            me,
            id: RequestId {
                incarnation: me.1,
                op,
                attempt: 0,
            },
            deciders,
            name,
            kind,
            phase: Phase::Look,
            heard: Heard::default(),
            moving: BTreeSet::new(),
            waited: false,
            older: None,
            above: Ballot::default(),
            ballot: Ballot::default(),
            set: Vec::new(),
            ranking: Ranking::default(),
            waiting: None,
            outcome: None,
        };
        let out = this.begin();
        (this, out)
    }

    /// Ranks the proposers, highest first: an operation refused for the
    /// round of a proposer ranked above it waits for that round. Those left
    /// out come last, by worker id.
    pub fn with_ranking(mut self, ranking: Vec<WorkerId>) -> Self {
        self.ranking = Ranking::new(ranking);
        self
    }

    /// The operation's number and current attempt.
    pub fn id(&self) -> RequestId {
        self.id
    }

    /// How the operation ended, once it has.
    pub fn outcome(&self) -> Option<&Outcome> {
        self.outcome.as_ref()
    }

    /// The deciders it asks.
    pub fn deciders(&self) -> &Deciders {
        &self.deciders
    }

    /// Whether so many deciders are frozen that the rest is no majority; or
    /// some are, and no majority of the rest answered for a round: one that
    /// is down may be missing on both sides.
    pub fn is_blocked(&self) -> bool {
        let rest = self.deciders.members.len() - self.moving.len();
        self.phase != Phase::Done && (self.waited || rest < self.deciders.majority())
    }

    /// The deciders from which the part did not finish its move to those
    /// that the operation asks, as far as it can tell: one of these missed
    /// the install, and no majority answered for a round. It goes on once
    /// somebody completes that move ([`Move::complete`](super::Move::complete)).
    pub fn unfinished(&self) -> Option<&Deciders> {
        match &self.older {
            Some((from, true)) if self.phase != Phase::Done => Some(from),
            _ => None,
        }
    }

    /// Goes on among `deciders`, if they came after the ones it asks: the
    /// part moved there. A vote among the old ones may or may not have been
    /// carried over, so the operation starts over. If they are the ones it
    /// asks, their install was completed, and it asks on. If they came
    /// before, the move from them is the next to complete.
    pub fn retarget(&mut self, deciders: &Deciders) -> Outgoing {
        if deciders.number == self.deciders.number {
            self.older = None;
            return self.resend();
        }
        if deciders.number < self.deciders.number {
            self.older = (self.phase != Phase::Done).then(|| (deciders.clone(), true));
            return Vec::new();
        }
        if self.phase == Phase::Done || deciders.number <= self.deciders.number {
            return Vec::new();
        }
        self.deciders = deciders.clone();
        self.moving.clear();
        self.id.attempt += 1;
        self.begin()
    }

    /// The requests of the current phase, for the deciders that have not
    /// answered it. Messages may be lost; call it to send them again.
    pub fn resend(&self) -> Outgoing {
        self.requests(false)
    }

    /// The requests of the current phase, for those that have not answered
    /// it; or for `all`: one that answered may have moved on since.
    fn requests(&self, all: bool) -> Outgoing {
        let name = self.name.clone();
        let ask = match (self.phase, &self.kind) {
            (Phase::Done, _) => return Vec::new(),
            (Phase::Look | Phase::Wait, _) => Ask::Lookup { name },
            (Phase::Prepare, _) => Ask::Prepare {
                name,
                ballot: self.ballot,
            },
            (Phase::Accept, _) => Ask::Accept {
                name,
                ballot: self.ballot,
                set: self.set.clone(),
            },
            (Phase::Report, Kind::Report(first, newest)) => Ask::Learn {
                name,
                first: first.clone(),
                newest: Some(newest.clone()),
            },
            (Phase::Report, _) => return Vec::new(),
        };
        self.ask(&ask, |w| all || !self.heard.has(w))
    }

    fn ask(&self, ask: &Ask, whom: impl Fn(WorkerId) -> bool) -> Outgoing {
        let request = Request {
            id: self.id,
            deciders: self.deciders.clone(),
            ask: ask.clone(),
        };
        (self.deciders.members.iter())
            .filter(|&&w| whom(w))
            .map(|&w| (w, request.clone()))
            .collect()
    }

    /// One round of the caller's loop has passed: the current phase goes
    /// again to all, as one that answered may have moved on since, and an operation that waits
    /// for another round looks again, or goes on.
    pub fn tick(&mut self) -> Outgoing {
        if let Some((_, waited)) = &mut self.older {
            *waited = true;
        }
        self.waited = !self.moving.is_empty();
        let next = match (self.phase, &mut self.waiting) {
            (Phase::Wait, Some(w)) => w.tick(),
            _ => Next::Wait,
        };
        match next {
            Next::Wait => self.requests(true),
            Next::Poll => {
                self.id.attempt += 1;
                self.enter(Phase::Wait)
            }
            Next::Bid => self.prepare(),
        }
    }

    fn begin(&mut self) -> Outgoing {
        self.waiting = None;
        match self.kind {
            Kind::Find => self.enter(Phase::Look),
            Kind::Propose(_) => self.prepare(),
            Kind::Report(..) => self.enter(Phase::Report),
        }
    }

    fn enter(&mut self, phase: Phase) -> Outgoing {
        self.phase = phase;
        self.older = None;
        self.waited = false;
        self.heard.clear();
        self.resend()
    }

    /// Starts a round with a ballot above everything seen.
    fn prepare(&mut self) -> Outgoing {
        self.ballot = Ballot {
            round: self.above.round + 1,
            worker: self.me.0,
            incarnation: self.me.1,
            op: self.id.op,
        };
        self.above = self.ballot;
        self.waiting = None;
        self.id.attempt += 1;
        self.enter(Phase::Prepare)
    }

    fn finish(&mut self, outcome: Outcome) -> Outgoing {
        self.phase = Phase::Done;
        self.outcome = Some(outcome);
        Vec::new()
    }

    fn proposer(ballot: &Ballot) -> Proposer {
        (ballot.worker, ballot.incarnation, ballot.op)
    }

    fn yields_to(&self, ballot: &Ballot) -> bool {
        let me = (self.me.0, self.me.1, self.id.op);
        self.ranking.yields(me, Self::proposer(ballot))
    }

    /// Handles a reply from decider `from`. Returns the requests to send
    /// next.
    pub fn handle(&mut self, from: WorkerId, reply: Reply) -> Outgoing {
        if reply.id != self.id || self.phase == Phase::Done || !self.deciders.holds(from) {
            return Vec::new();
        }
        if !self.heard.learn(from, &reply) {
            return Vec::new();
        }
        let seen = match (self.phase, reply.answer) {
            // One decider that knows the decision is enough.
            (
                Phase::Look | Phase::Prepare | Phase::Accept | Phase::Wait,
                Answer::First { first, newest },
            ) => {
                return self.finish(Outcome::First { first, newest });
            }
            (_, Answer::Moved(to)) => return self.retarget(&to),
            (_, Answer::Moving) => {
                self.moving.insert(from);
                return Vec::new();
            }
            (_, Answer::Behind { from: Some(from) }) => {
                let waited = self.older.as_ref().is_some_and(|o| o.1);
                self.older = Some((from, waited));
                return Vec::new();
            }
            (Phase::Look | Phase::Wait, Answer::Open { promised, vote }) => Seen { promised, vote },
            (Phase::Prepare, Answer::Promised(vote)) => Seen {
                promised: Ballot::default(),
                vote,
            },
            (Phase::Accept, Answer::Accepted) | (Phase::Report, Answer::Noted) => Seen::default(),
            (Phase::Prepare | Phase::Accept, Answer::Rejected { above }) => {
                self.above = self.above.max(above);
                if !self.yields_to(&above) {
                    return self.prepare();
                }
                self.waiting = Some(Wait::new(above));
                self.id.attempt += 1;
                return self.enter(Phase::Wait);
            }
            _ => return Vec::new(),
        };
        self.above = self.above.max(seen.promised);
        self.heard.keep(from, reply.incarnation, seen);
        if self.heard.count() < self.deciders.majority() {
            return Vec::new();
        }
        self.majority()
    }

    /// A majority answered the current phase.
    fn majority(&mut self) -> Outgoing {
        let last = self.heard.answers().filter_map(|s| s.vote.clone()).max();
        match self.phase {
            // A vote without a decision may be of a round that completed,
            // or may yet: a round of its own tells.
            Phase::Look if last.is_some() => self.prepare(),
            Phase::Look => self.finish(Outcome::Never),
            Phase::Prepare => {
                self.set = match (last, &self.kind) {
                    (Some(vote), _) => vote.set,
                    (None, Kind::Propose(set)) => set.clone(),
                    (None, _) => return self.finish(Outcome::Never),
                };
                self.enter(Phase::Accept)
            }
            Phase::Accept => {
                let first = self.set.clone();
                let learn = Ask::Learn {
                    name: self.name.clone(),
                    first: first.clone(),
                    newest: None,
                };
                let out = self.ask(&learn, |_| true);
                self.finish(Outcome::First {
                    first,
                    newest: None,
                });
                out
            }
            Phase::Report => self.finish(Outcome::Reported),
            Phase::Wait => self.polled(last.map(|v| v.ballot).unwrap_or_default()),
            Phase::Done => Vec::new(),
        }
    }

    /// A majority answered a look while the operation waits for another
    /// round, whose last vote was under `voted`.
    fn polled(&mut self, voted: Ballot) -> Outgoing {
        let promised = (self.heard.answers().map(|s| s.promised).max()).unwrap_or_default();
        let Some(mut wait) = self.waiting else {
            return self.prepare();
        };
        match wait.polled(voted, promised, |b| self.yields_to(b)) {
            Next::Bid => self.prepare(),
            _ => {
                self.waiting = Some(wait);
                Vec::new()
            }
        }
    }
}
