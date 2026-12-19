//! A Stateright model of the epoch counter over the real [`EpochReplica`],
//! [`EpochOp`] and [`Recovery`].
//!
//! # What is modelled
//!
//! - **Actors.** Three replicas and two or three clients. Each client runs
//!   a short script of operations ([`Script`]), one at a time; a
//!   compare-and-set expects the last epoch its client saw. With
//!   [`EpochModel::restarts`], a client restarts between its operations.
//!   With [`EpochModel::one_worker`], the clients are one worker, which runs
//!   several operations at once.
//!   Queries an operation no longer waits for are dropped: they change no
//!   replica.
//! - **Network.** The requests in flight are a set: any of them can be
//!   handled next, so every order is explored. A replica's reply reaches
//!   its sender in the same step, which keeps the state space small: a
//!   reply that arrives late is modelled as a request handled late, so a
//!   run where a replica changes, other steps happen, and only then its
//!   reply arrives is not explored. A request can also be lost, have its
//!   reply lost, or be handled with a copy left in flight. A client or a recovering replica
//!   whose requests are all gone sends its current phase again.
//! - **Restarts.** A replica can restart with its stored state, at a new
//!   incarnation, or lose its state and recover ([`Recovery`]).
//! - **Faults.** Every loss, duplicate and restart counts against one
//!   budget, [`EpochModel::faults`]; losses of state count against
//!   [`EpochModel::amnesia`] too.
//! - **Bound.** A client whose requests are lost or late can start round
//!   after round: without fairness, runs stop where an operation starts more
//!   than [`EpochModel::max_rounds`].
//! - **Fairness.** With [`EpochModel::delay`], the network may delay a
//!   message, but not for ever: while it is in flight, the clients take at
//!   most that many steps of their own (they start an operation, or send
//!   again). Nothing bounds the rounds of such a run, so a search that
//!   ends shows that every run ends.
//!
//! There is no time: nothing in the counter reads a clock. Real-time order
//! between operations is the order of their calls and returns in the run.
//!
//! # Properties
//!
//! - always: the history keeps the counter's laws
//!   ([`check_epochs`](crate::linearizable::check_epochs));
//! - always: no replica's epoch goes down;
//! - always: no ballot is accepted with two epochs;
//! - always: a replica that lost its state answers only `recovering` until
//!   it recovered;
//! - always: a recovered replica holds every epoch completed before its
//!   recovery started;
//! - always, with fairness: a run ends only when every operation completed,
//!   and none starts more than [`EpochModel::max_rounds`] rounds;
//! - sometimes: every operation completes, a compare-and-set swaps, one
//!   mismatches, and a recovery completes (the model is not vacuous).

use std::hash::{DefaultHasher, Hash, Hasher};

use noxerve_placement::WorkerId;
use noxerve_replication::epoch::{
    Claim, Epoch, EpochAnswer, EpochClient, EpochOp, EpochOutcome, EpochReplica, EpochReply,
    EpochRequest, Recovery,
};
use noxerve_replication::register::Config;
use stateright::{Model, Property};

use crate::linearizable::{EpochCall, check_epochs};

/// A bug planted in the model's adapters, to show that the model finds it.
/// The protocol's code is never changed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum EpochMutant {
    /// No planted bug.
    #[default]
    None,
    /// Replies reach the clients without the recoveries they name: an
    /// answer lost in a recovery still counts.
    NoVoid,
    /// A replica that lost its state answers at once, from nothing.
    NoRecovery,
    /// Replies reach the clients without saying that an epoch was adopted
    /// in a recovery: an adopted epoch counts as held.
    CountAdopted,
    /// Replies reach the clients without the claims they name: no operation
    /// waits for one that was passed.
    NoClaims,
    /// Replies reach the clients with claims that count two rounds, however
    /// many there were: no operation waits longer for one that is slow.
    SamePatience,
    /// A client that restarts keeps its incarnation: its operations share
    /// their numbers, and may share a ballot.
    OneIncarnation,
    /// The operations that one worker runs at once share their numbers.
    OneNumber,
}

/// A message in flight.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Msg {
    /// To a replica.
    Request(EpochRequest),
    /// To a client, or to a recovering replica.
    Reply(EpochReply),
}

/// A message with its sender and receiver.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Envelope {
    /// The sender.
    pub from: WorkerId,
    /// The receiver.
    pub to: WorkerId,
    /// The message.
    pub msg: Msg,
}

fn key(e: &Envelope) -> u64 {
    let mut h = DefaultHasher::new();
    e.hash(&mut h);
    h.finish()
}

/// One step of a script.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Script {
    /// A read.
    Read,
    /// An increment.
    Increment,
    /// A compare-and-set from the last epoch the client saw.
    AdvanceIf,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ReplicaNode {
    incarnation: u64,
    replica: EpochReplica,
    recovery: Option<Recovery>,
    /// The largest epoch completed when its last recovery started.
    floor: Epoch,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ClientNode {
    client: EpochClient,
    next: usize,
    running: Option<(usize, EpochOp)>,
    seen: Epoch,
}

/// A state of the model.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct World {
    replicas: Vec<ReplicaNode>,
    clients: Vec<ClientNode>,
    /// Messages in flight, sorted by a hash fixed across runs, no
    /// duplicates, and the clients' steps since each was sent (0 without
    /// fairness).
    net: Vec<(u64, Envelope, u8)>,
    history: Vec<EpochCall>,
    completions: u64,
    faults: u8,
    amnesia: u8,
    regressed: bool,
    /// A ballot was accepted with two epochs.
    split: bool,
    answered_while_recovering: bool,
    recovered_short: bool,
}

impl World {
    fn insert(&mut self, e: Envelope) {
        let k = key(&e);
        if !self.net.iter().any(|(x, y, _)| *x == k && *y == e) {
            let at = self.net.partition_point(|(x, ..)| *x < k);
            self.net.insert(at, (k, e, 0));
        }
    }

    fn remove(&mut self, e: &Envelope) {
        self.net.retain(|(_, x, _)| x != e);
    }

    fn completed_max(&self) -> Epoch {
        self.history
            .iter()
            .filter_map(|c| match c.ret {
                Some((_, EpochOutcome::Incremented(e) | EpochOutcome::Swapped(e))) => Some(e),
                _ => None,
            })
            .max()
            .unwrap_or(Epoch::ZERO)
    }

    fn waits_on_nothing(&self, id: WorkerId) -> bool {
        !self.net.iter().any(|(_, e, _)| e.from == id || e.to == id)
    }

    /// The most rounds an operation that runs has started.
    fn rounds(&self) -> u64 {
        let ops = self.clients.iter().filter_map(|c| c.running.as_ref());
        ops.map(|(_, op)| op.bids()).max().unwrap_or(0)
    }
}

/// An action of the model.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Action {
    /// A client starts its next operation.
    Start(WorkerId),
    /// A request is handled, and its reply delivered.
    Deliver(Envelope),
    /// The same, and a copy of the request stays in flight.
    Duplicate(Envelope),
    /// A request is lost.
    Lose(Envelope),
    /// A request is handled, and its reply lost.
    LoseReply(Envelope),
    /// A client or a recovering replica sends its current phase again.
    Resend(WorkerId),
    /// A replica restarts with its stored state.
    Restart(WorkerId),
    /// A replica restarts without its state.
    Forget(WorkerId),
}

/// The model's bounds.
#[derive(Clone, Debug)]
pub struct EpochModel {
    /// Losses, duplicates and restarts, of any kind, in a run.
    pub faults: u8,
    /// Of those, losses of state.
    pub amnesia: u8,
    /// The clients' scripts.
    pub scripts: Vec<Vec<Script>>,
    /// The most rounds an operation starts: runs stop there, or, with
    /// fairness, none may start more.
    pub max_rounds: u64,
    /// The replicas that are up; the others, a minority, never answer.
    pub up: usize,
    /// The most steps of their own that clients take while a message is in
    /// flight; `None` for any number.
    pub delay: Option<u8>,
    /// Each client restarts before each operation, in an incarnation of its
    /// own, and numbers its operations from the first again. What it sent
    /// before may still arrive.
    pub restarts: bool,
    /// The clients are one worker, which runs the operations of all scripts
    /// side by side.
    pub one_worker: bool,
    /// The planted bug.
    pub mutant: EpochMutant,
}

const REPLICAS: [WorkerId; 3] = [1, 2, 3];
const CLIENTS: [WorkerId; 3] = [10, 20, 30];

impl EpochModel {
    /// Two or three clients running `scripts`, with `faults` faults of
    /// which up to `amnesia` lose a replica's state.
    pub fn new<const N: usize>(scripts: [Vec<Script>; N], faults: u8, amnesia: u8) -> Self {
        const { assert!(N >= 1 && N <= CLIENTS.len()) };
        Self {
            faults,
            amnesia,
            scripts: scripts.into(),
            max_rounds: 2,
            up: REPLICAS.len(),
            delay: None,
            restarts: false,
            one_worker: false,
            mutant: EpochMutant::None,
        }
    }

    fn config() -> Config {
        Config::majority(REPLICAS).expect("three replicas")
    }

    /// Client `c` at `incarnation`. Those of one worker share its id and
    /// divide the operation numbers.
    fn new_client(&self, c: usize, incarnation: u64) -> EpochClient {
        if !self.one_worker {
            return EpochClient::new(CLIENTS[c], incarnation, Self::config());
        }
        let first = match self.mutant {
            EpochMutant::OneNumber => 1,
            _ => 1 + 100 * c as u64,
        };
        EpochClient::new(CLIENTS[0], incarnation, Self::config()).numbered_from(first)
    }

    fn replica(id: WorkerId) -> Option<usize> {
        REPLICAS.iter().position(|&r| r == id)
    }

    fn client(id: WorkerId) -> Option<usize> {
        CLIENTS.iter().position(|&c| c == id)
    }

    fn send(&self, w: &mut World, from: WorkerId, out: Vec<(WorkerId, EpochRequest)>) {
        let up = &REPLICAS[..self.up];
        for (to, req) in out.into_iter().filter(|(to, _)| up.contains(to)) {
            w.insert(Envelope {
                from,
                to,
                msg: Msg::Request(req),
            });
        }
    }

    /// Drops the queries of client `c` that its operation no longer waits
    /// for: a query changes no replica, and its reply would be ignored.
    fn prune(w: &mut World, c: usize) {
        let id = CLIENTS[c];
        let current = match &w.clients[c].running {
            Some((_, op)) if op.is_querying() => Some(op.id()),
            _ => None,
        };
        w.net.retain(|(_, e, _)| match e.msg {
            Msg::Request(EpochRequest::Query { id: q }) if e.from == id => Some(q) == current,
            _ => true,
        });
    }

    fn forget(&self, w: &mut World, r: usize) {
        let node = &mut w.replicas[r];
        node.incarnation += 1;
        if self.mutant == EpochMutant::NoRecovery {
            node.replica = EpochReplica::new(node.incarnation);
            node.recovery = None;
            return;
        }
        node.replica = EpochReplica::recovering(node.incarnation);
        let (rec, out) = Recovery::start(REPLICAS[r], node.incarnation, Self::config(), 1);
        node.recovery = Some(rec);
        let floor = w.completed_max();
        w.replicas[r].floor = floor;
        self.send(w, REPLICAS[r], out);
    }

    /// Hands a request to its replica, and the reply back to the sender
    /// unless it is lost.
    fn deliver(&self, w: &mut World, e: Envelope, reply_lost: bool) {
        match e.msg {
            Msg::Request(req) => {
                let Some(r) = Self::replica(e.to) else { return };
                let node = &mut w.replicas[r];
                let (held, before) = (node.replica.epoch(), node.replica.accepted());
                let recovering = node.replica.is_recovering();
                let mut reply = node.replica.handle(e.from, req);
                if node.replica.accepted() < before {
                    w.regressed = true;
                }
                let (epoch, accepted) = (node.replica.epoch(), node.replica.accepted());
                let same = before == accepted && held != epoch;
                if recovering && reply.answer != EpochAnswer::Recovering {
                    w.answered_while_recovering = true;
                }
                if self.mutant == EpochMutant::NoVoid && Self::client(e.from).is_some() {
                    reply.recovered.clear();
                }
                if let EpochAnswer::Query { claim, .. } | EpochAnswer::Rejected { claim, .. } =
                    &mut reply.answer
                {
                    match self.mutant {
                        EpochMutant::NoClaims => *claim = None,
                        EpochMutant::SamePatience => *claim = claim.map(|c| Claim { bids: 2, ..c }),
                        _ => {}
                    }
                }
                if self.mutant == EpochMutant::CountAdopted {
                    match &mut reply.answer {
                        EpochAnswer::Query { adopted, .. }
                        | EpochAnswer::Promise { adopted, .. } => {
                            *adopted = false;
                        }
                        _ => {}
                    }
                }
                let mut replicas = w.replicas.iter().map(|n| &n.replica);
                w.split |= same || replicas.any(|r| r.accepted() == accepted && r.epoch() != epoch);
                if !reply_lost {
                    self.deliver(
                        w,
                        Envelope {
                            from: e.to,
                            to: e.from,
                            msg: Msg::Reply(reply),
                        },
                        false,
                    );
                }
            }
            Msg::Reply(reply) => {
                if let Some(c) = Self::client(e.to) {
                    let Some((call, op)) = &mut w.clients[c].running else {
                        return;
                    };
                    let call = *call;
                    let out = op.handle(e.from, reply);
                    if let Some(outcome) = op.outcome() {
                        w.completions += 1;
                        w.history[call].ret = Some((2 * w.completions, outcome));
                        let node = &mut w.clients[c];
                        node.running = None;
                        if let EpochOutcome::Read(x)
                        | EpochOutcome::Incremented(x)
                        | EpochOutcome::Swapped(x)
                        | EpochOutcome::Mismatch(x) = outcome
                        {
                            node.seen = node.seen.max(x);
                        }
                    }
                    // An operation that is done may still send a store.
                    self.send(w, e.to, out);
                    Self::prune(w, c);
                } else if let Some(r) = Self::replica(e.to) {
                    let node = &mut w.replicas[r];
                    let Some(rec) = &mut node.recovery else {
                        return;
                    };
                    rec.handle(e.from, reply);
                    if let Some(found) = rec.done().cloned() {
                        if found.epoch < node.floor {
                            w.recovered_short = true;
                        }
                        node.replica.recover(&found);
                        node.recovery = None;
                    }
                }
            }
        }
    }
}

impl Model for EpochModel {
    type State = World;
    type Action = Action;

    fn init_states(&self) -> Vec<World> {
        vec![World {
            replicas: REPLICAS
                .iter()
                .map(|_| ReplicaNode {
                    incarnation: 1,
                    replica: EpochReplica::new(1),
                    recovery: None,
                    floor: Epoch::ZERO,
                })
                .collect(),
            clients: (0..self.scripts.len())
                .map(|c| ClientNode {
                    client: self.new_client(c, 1),
                    next: 0,
                    running: None,
                    seen: Epoch::ZERO,
                })
                .collect(),
            net: Vec::new(),
            history: Vec::new(),
            completions: 0,
            faults: self.faults,
            amnesia: self.amnesia,
            regressed: false,
            split: false,
            answered_while_recovering: false,
            recovered_short: false,
        }]
    }

    fn actions(&self, w: &World, actions: &mut Vec<Action>) {
        // Fairness: a message that is late enough arrives first.
        let late = |age: u8| self.delay.is_some_and(|d| age >= d);
        let step = !w.net.iter().any(|&(.., age)| late(age));
        for (c, node) in w.clients.iter().enumerate() {
            let id = CLIENTS[c];
            if !step {
                break;
            }
            if node.running.is_none() && node.next < self.scripts[c].len() {
                actions.push(Action::Start(id));
            }
            if node.running.is_some() && w.waits_on_nothing(id) {
                actions.push(Action::Resend(id));
            }
        }
        for (r, node) in w.replicas.iter().enumerate() {
            let id = REPLICAS[r];
            if node.recovery.is_some() && w.waits_on_nothing(id) {
                actions.push(Action::Resend(id));
            }
            if w.faults > 0 {
                actions.push(Action::Restart(id));
                if w.amnesia > 0 {
                    actions.push(Action::Forget(id));
                }
            }
        }
        for (_, e, _) in &w.net {
            actions.push(Action::Deliver(e.clone()));
            if w.faults > 0 {
                actions.push(Action::Duplicate(e.clone()));
                actions.push(Action::Lose(e.clone()));
                actions.push(Action::LoseReply(e.clone()));
            }
        }
    }

    fn next_state(&self, w: &World, action: Action) -> Option<World> {
        let mut w = w.clone();
        if let (Some(_), Action::Start(id) | Action::Resend(id)) = (self.delay, &action)
            && Self::client(*id).is_some()
        {
            for (.., age) in &mut w.net {
                *age += 1;
            }
        }
        match action {
            Action::Start(id) => {
                let c = Self::client(id)?;
                let node = &mut w.clients[c];
                let step = self.scripts[c][node.next];
                node.next += 1;
                if self.restarts {
                    let start = match self.mutant {
                        EpochMutant::OneIncarnation => 1,
                        _ => node.next as u64,
                    };
                    node.client = self.new_client(c, start);
                }
                let (op, out, expected) = match step {
                    Script::Read => {
                        let (op, out) = node.client.read();
                        (op, out, None)
                    }
                    Script::Increment => {
                        let (op, out) = node.client.increment();
                        (op, out, None)
                    }
                    Script::AdvanceIf => {
                        let (op, out) = node.client.advance_if(node.seen);
                        (op, out, Some(node.seen))
                    }
                };
                w.history.push(EpochCall {
                    maker: if self.one_worker { CLIENTS[0] } else { id },
                    expected,
                    call: 2 * w.completions + 1,
                    ret: None,
                });
                w.clients[c].running = Some((w.history.len() - 1, op));
                self.send(&mut w, id, out);
            }
            Action::Deliver(e) => {
                w.remove(&e);
                self.deliver(&mut w, e, false);
            }
            Action::Duplicate(e) => {
                w.faults -= 1;
                self.deliver(&mut w, e, false);
            }
            Action::LoseReply(e) => {
                w.faults -= 1;
                w.remove(&e);
                self.deliver(&mut w, e, true);
            }
            Action::Lose(e) => {
                w.faults -= 1;
                w.remove(&e);
            }
            Action::Resend(id) => {
                let out = if let Some(c) = Self::client(id) {
                    w.clients[c].running.as_mut()?.1.tick()
                } else {
                    w.replicas[Self::replica(id)?].recovery.as_ref()?.resend()
                };
                self.send(&mut w, id, out);
            }
            Action::Restart(id) => {
                w.faults -= 1;
                let r = Self::replica(id)?;
                if w.replicas[r].replica.is_recovering() {
                    // Recovery is volatile: it starts again.
                    self.forget(&mut w, r);
                } else {
                    let node = &mut w.replicas[r];
                    node.incarnation += 1;
                    let durable = node.replica.durable().clone();
                    let before = node.replica.accepted();
                    node.replica = EpochReplica::from_durable(durable, node.incarnation);
                    if node.replica.accepted() < before {
                        w.regressed = true;
                    }
                }
            }
            Action::Forget(id) => {
                w.faults -= 1;
                w.amnesia -= 1;
                self.forget(&mut w, Self::replica(id)?);
            }
        }
        Some(w)
    }

    /// Messages that are late for ever can have an operation start round
    /// after round: without fairness, runs stop at a bound on the rounds.
    fn within_boundary(&self, w: &World) -> bool {
        self.delay.is_some() || w.rounds() <= self.max_rounds
    }

    fn properties(&self) -> Vec<Property<Self>> {
        vec![
            Property::always("the history keeps the counter's laws", |_, w: &World| {
                check_epochs(&w.history).is_ok()
            }),
            Property::always("no replica's epoch goes down", |_, w: &World| !w.regressed),
            Property::always("no ballot is accepted with two epochs", |_, w: &World| {
                !w.split
            }),
            Property::always(
                "a replica without its state answers nothing",
                |_, w: &World| !w.answered_while_recovering,
            ),
            Property::always(
                "a recovered replica holds every completed epoch",
                |_, w: &World| !w.recovered_short,
            ),
            Property::always(
                "a run ends only when every operation completed",
                |m: &Self, w: &World| {
                    let mut actions = Vec::new();
                    m.actions(w, &mut actions);
                    !actions.is_empty() || m.completed(w)
                },
            ),
            Property::always(
                "no operation starts too many rounds",
                |m: &Self, w: &World| w.rounds() <= m.max_rounds,
            ),
            Property::sometimes("every operation completes", |m: &Self, w: &World| {
                m.completed(w)
            }),
            Property::sometimes("a compare-and-set swaps", |_, w: &World| {
                w.history
                    .iter()
                    .any(|c| matches!(c.ret, Some((_, EpochOutcome::Swapped(_)))))
            }),
            Property::sometimes("a compare-and-set mismatches", |_, w: &World| {
                w.history
                    .iter()
                    .any(|c| matches!(c.ret, Some((_, EpochOutcome::Mismatch(_)))))
            }),
            Property::sometimes("a recovery completes", |_, w: &World| {
                w.replicas
                    .iter()
                    .any(|r| r.incarnation > 1 && r.recovery.is_none())
                    && w.amnesia == 0
            }),
        ]
    }
}

impl EpochModel {
    /// Whether every operation of every script completed.
    fn completed(&self, w: &World) -> bool {
        w.history.len() == self.scripts.iter().map(Vec::len).sum::<usize>()
            && w.history.iter().all(|c| c.ret.is_some())
    }

    /// A one-line description of a state, for counterexamples.
    pub fn describe(&self, w: &World) -> String {
        let replicas: Vec<String> = w
            .replicas
            .iter()
            .zip(REPLICAS)
            .map(|(r, id)| {
                let e = r.replica.epoch();
                let state = if r.replica.is_recovering() {
                    "recovering".to_string()
                } else {
                    format!("({},{})", e.number, e.maker)
                };
                format!("r{id}@{}={state}", r.incarnation)
            })
            .collect();
        let calls: Vec<String> = w
            .history
            .iter()
            .map(|c| format!("{}:{:?}", c.maker, c.ret.map(|(_, o)| o)))
            .collect();
        format!("{} | {}", replicas.join(" "), calls.join(" "))
    }
}
