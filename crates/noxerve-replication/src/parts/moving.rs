//! Giving a part its next deciders: one move, from its first request to its
//! end.

use std::collections::BTreeSet;

use noxerve_placement::WorkerId;

use super::heard::Heard;
use super::seats::Plan;
use super::{Answer, Ask, Ballot, Deciders, Outgoing, Reply, Request, Seal, Table, sorted};
use crate::Incarnation;
use crate::contention::{Next, Ranking, Wait};
use crate::register::RequestId;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Phase {
    /// Asks the workers that join whether they will decide.
    Join,
    /// Stops a majority of the deciders, and reads what they hold.
    Freeze,
    /// Has a majority vote for the next deciders and their table.
    Seal,
    /// Gives a majority of the next deciders the table.
    Install,
    /// The next decider is alone: gives it the table, closed.
    Close,
    /// Has a majority of the deciders store that it has the part.
    HandOver,
    /// Lets it decide.
    Open,
    /// Another mover installed some of the next deciders: waits for a
    /// majority of them. Those that missed the install take it from any
    /// that is installed; if there is none left, the move has to be
    /// completed again.
    Settle,
    /// Waits for the round of a mover that goes first.
    Wait,
    Done,
    Refused,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
struct Seen {
    table: Table,
    sealed: Option<Seal>,
    /// The ballots promised and sealed, while it waits.
    peeked: (Ballot, Ballot),
}

/// A move of a part to its next deciders: a state machine that takes
/// replies and returns requests.
///
/// The next deciders may be any workers: more, others, or fewer. Until the
/// workers that join said they will decide, nothing changes; from the
/// freeze on, the part decides nothing until the move is complete, which
/// any worker can do ([`complete`](Self::complete)).
///
/// A single next decider is installed closed, and opens after a majority of
/// the deciders stored that it has the part: see [`parts`](super).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Move {
    me: (WorkerId, Incarnation),
    id: RequestId,
    from: Deciders,
    /// Whom it would move the part to, unless it meets a move under way.
    wanted: Vec<WorkerId>,
    /// The workers that join have to, room or not.
    must: bool,
    to: Deciders,
    table: Table,
    phase: Phase,
    heard: Heard<Seen>,
    above: Ballot,
    ballot: Ballot,
    ranking: Ranking,
    waiting: Option<Wait<Ballot>>,
    /// The next deciders that answered that they are not installed.
    behind: BTreeSet<WorkerId>,
    /// The deciders that one of `from` which missed its install is still
    /// one of, and whether a round of the caller's loop has passed since.
    older: Option<(Deciders, bool)>,
    /// The incarnation in which the only next decider was installed.
    since: Incarnation,
    /// Who stored that, and in which incarnation.
    told: Vec<(WorkerId, Incarnation)>,
}

impl Move {
    /// Moves the part from the deciders `from` to the workers of `plan`, at
    /// least one. `op` must differ from the numbers of the worker's other
    /// operations in this incarnation.
    pub fn start(
        me: (WorkerId, Incarnation),
        op: u64,
        from: Deciders,
        plan: Plan,
    ) -> (Self, Outgoing) {
        let mut this = Self::new(me, op, from, plan);
        let joins = this.wanted.iter().any(|&w| !this.from.holds(w));
        let out = if joins { this.resend() } else { this.freeze() };
        (this, out)
    }

    /// Completes the move that froze `from`, whose mover may be gone. If it
    /// finds no seal, the part keeps its deciders, under the next number.
    pub fn complete(me: (WorkerId, Incarnation), op: u64, from: Deciders) -> (Self, Outgoing) {
        let plan = Plan {
            to: from.members.clone(),
            must: false,
        };
        Self::start(me, op, from, plan)
    }

    fn new(me: (WorkerId, Incarnation), op: u64, from: Deciders, plan: Plan) -> Self {
        Self {
            me,
            id: RequestId {
                incarnation: me.1,
                op,
                attempt: 0,
            },
            from,
            wanted: sorted(plan.to),
            must: plan.must,
            to: Deciders::default(),
            table: Table::default(),
            phase: Phase::Join,
            heard: Heard::default(),
            above: Ballot::default(),
            ballot: Ballot::default(),
            ranking: Ranking::default(),
            waiting: None,
            behind: BTreeSet::new(),
            older: None,
            since: Incarnation::default(),
            told: Vec::new(),
        }
    }

    /// Ranks the movers, highest first, as
    /// [`Decision::with_ranking`](super::Decision::with_ranking).
    pub fn with_ranking(mut self, ranking: Vec<WorkerId>) -> Self {
        self.ranking = Ranking::new(ranking);
        self
    }

    /// The move's number and current attempt.
    pub fn id(&self) -> RequestId {
        self.id
    }

    /// The deciders it moves the part from.
    pub fn from(&self) -> &Deciders {
        &self.from
    }

    /// The part's next deciders, once a majority of them is installed; or a
    /// later set that one decider holds, once the move it began is complete
    /// as a later one began: for the part map, a hint like any view.
    pub fn done(&self) -> Option<&Deciders> {
        (self.phase == Phase::Done).then_some(&self.to)
    }

    /// Whether a worker that would join refused: choose others. Nothing
    /// changed.
    pub fn is_refused(&self) -> bool {
        self.phase == Phase::Refused
    }

    /// The deciders from which the part did not finish its move to those
    /// that this move starts from, as
    /// [`Decision::unfinished`](super::Decision::unfinished). That move is
    /// completed first; then this one [goes on](Self::goes_on).
    pub fn unfinished(&self) -> Option<&Deciders> {
        match &self.older {
            Some((from, true)) if self.done().is_none() => Some(from),
            _ => None,
        }
    }

    /// A move before this one was completed, to `done`. If that is not yet
    /// the deciders this one starts from, the move from `done` is the next
    /// to complete.
    pub fn goes_on(&mut self, done: &Deciders) -> Outgoing {
        self.older = None;
        if done.number < self.from.number && self.done().is_none() {
            self.older = Some((done.clone(), true));
            return Vec::new();
        }
        self.resend()
    }

    /// Whether the move has not frozen anybody yet, so that it can be given
    /// up and leave nothing behind.
    pub fn is_open(&self) -> bool {
        matches!(self.phase, Phase::Join | Phase::Refused)
    }

    fn installing(&self) -> bool {
        use Phase::{Close, Install, Open, Settle};
        matches!(self.phase, Install | Settle | Close | Open)
    }

    fn seal(&self) -> Seal {
        Seal {
            ballot: self.ballot,
            to: self.to.members.clone(),
            table: self.table.clone(),
        }
    }

    /// How many of the deciders, besides the only next one, have to store
    /// that it has the part: with it, if it is one of them, a majority.
    fn others_to_tell(&self) -> usize {
        let one_of_them = self.from.holds(self.to.members[0]);
        self.from.majority() - usize::from(one_of_them)
    }

    /// The requests of the current phase, for those that have not answered
    /// it.
    pub fn resend(&self) -> Outgoing {
        self.requests(false)
    }

    /// The requests of the current phase, for those that have not answered
    /// it; or for `all`: one that answered may have moved on since.
    fn requests(&self, all: bool) -> Outgoing {
        let ask = match self.phase {
            Phase::Done | Phase::Refused => return Vec::new(),
            Phase::Join => Ask::Join { must: self.must },
            Phase::Freeze => Ask::Freeze {
                ballot: self.ballot,
            },
            Phase::Seal => Ask::Seal(self.seal()),
            Phase::Close => Ask::Close(self.seal()),
            Phase::HandOver => Ask::HandOver {
                seal: self.seal(),
                since: self.since,
            },
            Phase::Open => Ask::Open {
                since: self.since,
                by: self.told.clone(),
            },
            Phase::Install => Ask::Install {
                to: self.to.clone(),
                table: self.table.clone(),
            },
            Phase::Settle | Phase::Wait => Ask::Peek,
        };
        let whom = match self.phase {
            Phase::Join => &self.wanted,
            _ if self.installing() => &self.to.members,
            _ => &self.from.members,
        };
        let joins = |w: WorkerId| match self.phase {
            Phase::Join => !self.from.holds(w),
            Phase::HandOver => !self.to.holds(w),
            _ => true,
        };
        let whom = (whom.iter().copied()).filter(|&w| joins(w) && (all || !self.heard.has(w)));
        self.ask(&ask, whom)
    }

    fn ask(&self, ask: &Ask, whom: impl Iterator<Item = WorkerId>) -> Outgoing {
        let deciders = match self.phase {
            Phase::Settle | Phase::Done => &self.to,
            _ => &self.from,
        };
        let request = Request {
            id: self.id,
            deciders: deciders.clone(),
            ask: ask.clone(),
        };
        whom.map(|w| (w, request.clone())).collect()
    }

    /// One round of the caller's loop has passed, as
    /// [`Decision::tick`](super::Decision::tick).
    pub fn tick(&mut self) -> Outgoing {
        if let Some((_, waited)) = &mut self.older {
            *waited = true;
        }
        let next = match (self.phase, &mut self.waiting) {
            (Phase::Wait, Some(w)) => w.tick(),
            // The installed one may have lost its state since.
            // So many missed it that no majority can be installed: the one
            // installed lost its state. Fewer catch up from the others.
            (Phase::Settle, _) if self.behind.len() >= self.to.majority() => Next::Bid,
            _ => Next::Wait,
        };
        match next {
            Next::Wait => self.requests(true),
            Next::Poll => self.enter(Phase::Wait),
            Next::Bid => self.freeze(),
        }
    }

    fn enter(&mut self, phase: Phase) -> Outgoing {
        self.id.attempt += 1;
        self.phase = phase;
        self.behind.clear();
        self.older = None;
        self.heard.clear();
        self.resend()
    }

    fn freeze(&mut self) -> Outgoing {
        self.ballot = Ballot {
            round: self.above.round + 1,
            worker: self.me.0,
            incarnation: self.me.1,
            op: self.id.op,
        };
        self.above = self.ballot;
        self.waiting = None;
        self.enter(Phase::Freeze)
    }

    fn yields_to(&self, ballot: &Ballot) -> bool {
        let me = (self.me.0, self.me.1, self.id.op);
        let other = (ballot.worker, ballot.incarnation, ballot.op);
        self.ranking.yields(me, other)
    }

    /// A majority of the next deciders is installed: the move is complete,
    /// and the old deciders that are none of them may forget the part.
    fn finish(&mut self) -> Outgoing {
        self.phase = Phase::Done;
        let retire = Ask::Retire {
            to: self.to.clone(),
        };
        let left = (self.from.members.iter().copied()).filter(|&w| !self.to.holds(w));
        self.ask(&retire, left)
    }

    /// Handles a reply from worker `from`. Returns the requests to send
    /// next.
    pub fn handle(&mut self, from: WorkerId, reply: Reply) -> Outgoing {
        let asked = match self.phase {
            Phase::Done | Phase::Refused => return Vec::new(),
            Phase::Join => self.wanted.contains(&from),
            _ if self.installing() => self.to.holds(from),
            Phase::HandOver => self.from.holds(from) && !self.to.holds(from),
            _ => self.from.holds(from),
        };
        if reply.id != self.id || !asked || !self.heard.learn(from, &reply) {
            return Vec::new();
        }
        let seen = match (self.phase, reply.answer) {
            (_, Answer::Moved(to)) => return self.moved(to),
            (Phase::Join, Answer::Ready(true)) => Seen::default(),
            (Phase::Join, Answer::Ready(false)) => {
                self.phase = Phase::Refused;
                return Vec::new();
            }
            (Phase::Freeze, Answer::Frozen { table, sealed }) => Seen {
                table,
                sealed,
                peeked: Default::default(),
            },
            (Phase::Close | Phase::Open, Answer::Closed { since }) => {
                self.since = since;
                return self.enter(Phase::HandOver);
            }
            // The next decider lost its state, and is installed again.
            (Phase::HandOver | Phase::Open, Answer::Behind { .. }) => {
                return self.enter(Phase::Close);
            }
            (Phase::Seal, Answer::Sealed)
            | (Phase::HandOver, Answer::HandedOver)
            | (Phase::Install | Phase::Close | Phase::Open, Answer::Installed)
            | (Phase::Settle, Answer::Peeked { .. }) => Seen::default(),
            (Phase::Wait, Answer::Peeked { promised, sealed }) => {
                self.above = self.above.max(promised);
                Seen {
                    peeked: (promised, sealed),
                    ..Seen::default()
                }
            }
            (Phase::Freeze | Phase::Seal, Answer::Rejected { above }) => {
                self.above = self.above.max(above);
                if !self.yields_to(&above) {
                    return self.freeze();
                }
                self.waiting = Some(Wait::new(above));
                return self.enter(Phase::Wait);
            }
            (Phase::Settle, Answer::Behind { .. }) => {
                self.behind.insert(from);
                return Vec::new();
            }
            (_, Answer::Behind { from: Some(from) }) if from.number < self.from.number => {
                let waited = self.older.as_ref().is_some_and(|o| o.1);
                self.older = Some((from, waited));
                return Vec::new();
            }
            _ => return Vec::new(),
        };
        self.heard.keep(from, reply.incarnation, seen);
        let enough = match self.phase {
            // Each that joins: one that does not answer would leave the
            // next deciders one short from the start.
            Phase::Join => (self.wanted.iter())
                .filter(|&&w| !self.from.holds(w))
                .count(),
            _ if self.installing() => self.to.majority(),
            Phase::HandOver => self.others_to_tell(),
            _ => self.from.majority(),
        };
        if self.heard.count() < enough {
            return Vec::new();
        }
        match self.phase {
            Phase::Join => self.freeze(),
            Phase::Freeze => {
                self.adopt();
                self.enter(Phase::Seal)
            }
            Phase::Seal if self.to.members.len() == 1 && self.others_to_tell() > 0 => {
                self.enter(Phase::Close)
            }
            Phase::Seal => self.enter(Phase::Install),
            Phase::HandOver => {
                self.told = self.heard.by();
                self.enter(Phase::Open)
            }
            Phase::Install | Phase::Settle | Phase::Close | Phase::Open => self.finish(),
            Phase::Wait => self.polled(),
            Phase::Done | Phase::Refused => Vec::new(),
        }
    }

    /// Chooses what to seal, from what a frozen majority holds: the seal
    /// with the largest ballot, as it may have been decided; else the
    /// deciders wanted, with every vote that one of the majority holds.
    fn adopt(&mut self) {
        let sealed = self.heard.answers().filter_map(|s| s.sealed.as_ref());
        let (to, table) = match sealed.max_by_key(|s| s.ballot) {
            Some(seal) => (seal.to.clone(), seal.table.clone()),
            None => {
                let mut table = Table::default();
                for seen in self.heard.answers() {
                    table.join(&seen.table);
                }
                (self.wanted.clone(), table.handed_over())
            }
        };
        self.to = Deciders {
            number: self.from.number + 1,
            members: to,
        };
        self.table = table;
    }

    /// Another mover completed the move, at least to one decider. Waits for
    /// a majority of the next deciders, before it tells the old ones to
    /// forget the part. If the part moved on since, they were a majority;
    /// but one decider of the later set says nothing of a majority there,
    /// and an old one may be in the sets between: none is told to forget.
    fn moved(&mut self, to: Deciders) -> Outgoing {
        let next = self.from.number + 1;
        if to.number < next {
            return Vec::new();
        }
        self.to = to;
        if self.to.number > next {
            self.phase = Phase::Done;
            return Vec::new();
        }
        match self.phase {
            Phase::Settle => Vec::new(),
            _ => self.enter(Phase::Settle),
        }
    }

    /// A majority answered while the move waits for another mover's round.
    fn polled(&mut self) -> Outgoing {
        let peeked = || self.heard.answers().map(|s| s.peeked);
        let promised = peeked().map(|p| p.0).max().unwrap_or_default();
        let sealed = peeked().map(|p| p.1).max().unwrap_or_default();
        let Some(mut wait) = self.waiting else {
            return self.freeze();
        };
        match wait.polled(sealed, promised, |b| self.yields_to(b)) {
            Next::Bid => self.freeze(),
            _ => {
                self.waiting = Some(wait);
                Vec::new()
            }
        }
    }
}
