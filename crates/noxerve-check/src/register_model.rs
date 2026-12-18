//! A Stateright model of the register, keyed state with `linearizable`
//! consistency, over the real [`RegisterReplica`], [`Operation`] and
//! [`Recovery`]: ABD reads and writes, and compare-and-set as a round of
//! single-value Paxos.
//!
//! # What is modelled
//!
//! - **Actors.** Three replicas and two or three clients. Each client runs
//!   a short script of operations ([`Script`]), one at a time. A write and
//!   a compare-and-set store a value of their own (unique to the client and
//!   the step), and a compare-and-set expects the last value its client
//!   saw. Queries an operation no longer waits for are dropped: they change
//!   no replica that is pinned.
//! - **Pins.** The replicas start pinned to the set of all three, as when
//!   the key was made on that set. One client can compute its replica set
//!   from a view shrunk to replica 1 alone ([`RegisterModel::shrunk`]);
//!   told the set the replicas are pinned to ([`Outcome::Pinned`]), it runs
//!   the operation again on that set. A replica not pinned yet pins the
//!   first set it is asked for; that the set is the key's, placed over the
//!   universe, is checked by the runtime library before it hands a request
//!   to the replica, so the model starts where that check has passed.
//! - **Joins.** With [`RegisterModel::joined`], replica 1 used the key
//!   alone, and replicas 2 and 3 joined since: 1 is pinned to the set of
//!   one, and 2 and 3, which caught up, hold that pin and nothing else.
//!   The first client still runs on the set of one; the others place the
//!   key over all three. A client told of a set smaller than three grows
//!   it ([`Operation::grow`]) to all three first, and then runs its
//!   operation on, as the same operation ([`Operation::retarget`]).
//!   With [`RegisterModel::pair`], replicas 1 and 2 used the key and only
//!   replica 3 joined: the set of two grows, whose seals can be split.
//! - **Network.** The requests in flight are a set: any of them can be
//!   handled next, so every order is explored. A replica's reply reaches
//!   its sender in the same step, which keeps the state space small: a
//!   reply that arrives late is modelled as a request handled late. A
//!   request can also be lost, have its reply lost, or be handled with a
//!   copy left in flight.
//! - **Ticks.** A client or a recovering replica whose requests are all
//!   gone takes one round of its loop: an operation's
//!   [`tick`](Operation::tick) sends its current phase again and drives the
//!   wait of a lower-ranked proposer; a recovery sends its queries again.
//!   Proposers rank by worker id, lowest first.
//! - **Failed stores.** A replica handles a request on a copy of its
//!   state, and storing the copy fails: the replica keeps its old state and
//!   sends no reply.
//! - **Restarts.** A replica can restart with its stored state, at a new
//!   incarnation, or lose its state and recover ([`Recovery`]).
//! - **Faults.** Every loss, duplicate, failed store and restart counts
//!   against one budget, [`RegisterModel::faults`]; losses of state count
//!   against [`RegisterModel::amnesia`] too.
//! - **Bound.** Competing rounds can reject each other: runs stop where a
//!   replica holds or promises a tag whose sequence number passes
//!   [`RegisterModel::max_number`].
//!
//! - **Copies.** With [`RegisterModel::copies`], the first client's write
//!   is a call with an effect key, and the call layer sends it again once
//!   its first run ended, as a retry after a lost reply does: the copy
//!   takes the step that the real [`effect`] records give, on one slot
//!   held as a linearizable cell. A cell is enough: the slot lives in a
//!   register, which is linearizable, and linearizability is local, so a
//!   history of the slot alone stands for the slot in the register. The
//!   copy replays the first run's outcome; the
//!   [`RegisterMutant::CopiedWrite`] copy skips the record and runs again.
//!
//! There is no time: nothing in the register reads a clock. Real-time order
//! between operations is the order of their calls and returns in the run.
//!
//! # Properties
//!
//! - always: the history is linearizable
//!   ([`check`](crate::linearizable::check)); an operation that ends in
//!   [`Outcome::Conflict`] may or may not have taken effect, and never
//!   returns;
//! - always: no replica's promise goes down, other than by losing its
//!   state;
//! - always: a replica that lost its state answers only `Recovering` until
//!   it recovered;
//! - always: once a growth is **decided** (a write quorum of the old set
//!   sealed under one ballot), a growth raises its ballot at most once
//!   more, on answers it had before;
//! - always: when a client is killed at any step of a growth it runs
//!   ([`RegisterModel::kills`]), the others end what they run, with nothing
//!   but the answers of the replicas and their own loops' ticks;
//! - sometimes: every operation completes, a compare-and-set swaps, one
//!   mismatches, and a recovery completes (the model is not vacuous).

use std::fmt::{self, Debug, Write as _};
use std::hash::{DefaultHasher, Hash, Hasher};

use noxerve_placement::WorkerId;
use noxerve_replication::register::{
    Answer, Config, Operation, Outcome, Outgoing, Recovery, RegisterClient, RegisterDurable,
    RegisterReplica, Request, Tag,
};
use stateright::{Model, Property};

use noxerve_replication::effect::{self, Claim, Known, Root, Slot, Step};

use crate::linearizable::{self, CasResult, Op, RegisterOp};

/// The register's values in the model.
pub type Value = u8;

/// A bug planted in the model's adapters, to show that the model finds it.
/// The protocol's code is never changed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum RegisterMutant {
    /// No planted bug.
    #[default]
    None,
    /// Replicas do not check pins: a client whose view shrank to a minority
    /// forms quorums of its own.
    MinorityQuorum,
    /// A replica that lost its state answers at once, from nothing.
    Amnesia,
    /// A replica whose store fails starts over from an empty state, in the
    /// same incarnation: it forgets its promise and its value.
    ForgottenPromise,
    /// Replicas that joined answer at once, without learning the key's pin
    /// first: they take the first set they are asked for
    /// ([`RegisterModel::joined`]).
    UnlearnedPin,
    /// A write of the first client, once its first run ends, is run a
    /// second time, later, by a new operation with a new tag, as when a call
    /// layer takes a write for idempotent and repeats it after its reply was
    /// lost, or as when a copy of a keyed write skips its effect record.
    /// The history holds one write, called when the first run starts and
    /// returned when the copy ends.
    CopiedWrite,
    /// A replica that sealed a growth rejects a freeze or a seal it does
    /// not take without showing its record, so growths outbid each other
    /// after the decision.
    HiddenSeal,
    /// A replica answers each look of a growth that waits as if its promise
    /// had just moved, so the wait for a growth whose owner died never ends.
    RestlessLook,
}

/// Feeds the `Debug` form of `value` to `state`: a hash for the protocol's
/// types that compare but do not hash. Equal values have equal forms.
fn hash_debug<T: Debug + ?Sized, H: Hasher>(value: &T, state: &mut H) {
    struct Feed<'a, H>(&'a mut H);
    impl<H: Hasher> fmt::Write for Feed<'_, H> {
        fn write_str(&mut self, s: &str) -> fmt::Result {
            self.0.write(s.as_bytes());
            Ok(())
        }
    }
    let _ = write!(Feed(state), "{value:?}");
}

/// A request in flight, with its sender, its receiver, and the replica set
/// it was sent for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Envelope {
    /// The sender.
    pub from: WorkerId,
    /// The receiver.
    pub to: WorkerId,
    /// The replica set the sender runs on, sorted.
    pub set: Vec<WorkerId>,
    /// The request.
    pub request: Request<Value>,
}

impl Hash for Envelope {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.from.hash(state);
        self.to.hash(state);
        self.set.hash(state);
        hash_debug(&self.request, state);
    }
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
    /// A write of a value of the client's own.
    Write,
    /// A compare-and-set from the last value the client saw to a value of
    /// its own.
    Cas,
}

/// An operation with its arguments.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Kind {
    Read,
    Write(Value),
    Cas(Option<Value>, Value),
}

impl Kind {
    fn start(self, client: &mut RegisterClient) -> (Operation<Value>, Outgoing<Value>) {
        match self {
            Kind::Read => client.read(),
            Kind::Write(v) => client.write(v),
            Kind::Cas(expected, new) => client.compare_and_set(expected, new),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ReplicaNode {
    incarnation: u64,
    replica: RegisterReplica<Value>,
    recovery: Option<Recovery<Value>>,
}

impl Hash for ReplicaNode {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.incarnation.hash(state);
        self.replica.durable().hash(state);
        self.replica.is_recovering().hash(state);
        hash_debug(&self.recovery, state);
    }
}

/// A client's operation in progress, and its place in the history.
#[derive(Clone, Debug)]
struct Running {
    call: usize,
    kind: Kind,
    op: Operation<Value>,
    /// A growth the operation waits for.
    grow: Option<Operation<Value>>,
    /// The largest ballot that growth has frozen with, and how often it
    /// raised it once the growth was decided.
    ballot: Tag,
    raised: u8,
    /// Whether it runs a write a second time ([`RegisterMutant::CopiedWrite`]).
    copy: bool,
}

#[derive(Clone, Debug)]
struct ClientNode {
    client: RegisterClient,
    next: usize,
    running: Option<Running>,
    seen: Option<Value>,
    /// A write whose first run ended and that still runs a second time
    /// ([`RegisterMutant::CopiedWrite`]): its place in the history and its
    /// value.
    copy: Option<(usize, Value)>,
}

impl PartialEq for ClientNode {
    fn eq(&self, other: &Self) -> bool {
        format!("{self:?}") == format!("{other:?}")
    }
}

impl Eq for ClientNode {}

impl Hash for ClientNode {
    fn hash<H: Hasher>(&self, state: &mut H) {
        hash_debug(self, state);
    }
}

/// One operation of the history, and the client that ran it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Call {
    /// The client.
    pub maker: WorkerId,
    /// The operation, its call and its return.
    pub op: Op,
}

/// A state of the model.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct World {
    replicas: Vec<ReplicaNode>,
    clients: Vec<ClientNode>,
    /// Requests in flight, sorted by a hash fixed across runs, no
    /// duplicates.
    net: Vec<(u64, Envelope)>,
    history: Vec<Call>,
    /// The effect records' slot of the first client's keyed write
    /// ([`RegisterModel::copies`]), encoded: one linearizable cell.
    effects: Vec<u8>,
    completions: u64,
    faults: u8,
    amnesia: u8,
    unlinearizable: bool,
    regressed: bool,
    answered_while_recovering: bool,
    recovered: bool,
    outbid: bool,
    /// A growth's owner was killed, and whether the others then never end.
    killed: bool,
    stuck: bool,
    /// The looks answered so far, counted only for
    /// [`RegisterMutant::RestlessLook`].
    looks: u64,
}

impl World {
    /// Whether a growth of `from` is decided: a write quorum of it sealed
    /// under one ballot.
    fn decided(&self, from: &[WorkerId]) -> bool {
        let ballots: Vec<Tag> = self
            .replicas
            .iter()
            .filter_map(|r| r.replica.durable().sealed.as_ref())
            .filter(|s| s.from == from)
            .map(|s| s.ballot)
            .collect();
        ballots
            .iter()
            .any(|b| 2 * ballots.iter().filter(|x| *x == b).count() > from.len())
    }

    /// Notes the ballots that client `c`'s growth freezes `set` with.
    fn freezes(&mut self, c: usize, set: &[WorkerId], out: &Outgoing<Value>) {
        let decided = self.decided(set);
        let Some(run) = &mut self.clients[c].running else {
            return;
        };
        for (_, request) in out {
            if let Request::Freeze { ballot, .. } = request
                && *ballot > run.ballot
            {
                if run.ballot > Tag::default() && decided {
                    run.raised += 1;
                }
                run.ballot = *ballot;
            }
        }
        if run.raised > 1 {
            self.outbid = true;
        }
    }

    fn insert(&mut self, e: Envelope) {
        let k = key(&e);
        if !self.net.iter().any(|(x, y)| *x == k && *y == e) {
            let at = self.net.partition_point(|(x, _)| *x < k);
            self.net.insert(at, (k, e));
        }
    }

    fn remove(&mut self, e: &Envelope) {
        self.net.retain(|(_, x)| x != e);
    }

    fn waits_on_nothing(&self, id: WorkerId) -> bool {
        !self.net.iter().any(|(_, e)| e.from == id)
    }

    /// The history, as the linearizability checker takes it.
    pub fn history(&self) -> Vec<Op> {
        self.history.iter().map(|c| c.op).collect()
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
    /// A replica handles a request on a copy of its state, and storing the
    /// copy fails: it keeps its old state and sends no reply.
    FailStore(Envelope),
    /// A client or a recovering replica takes one round of its loop.
    Tick(WorkerId),
    /// A copy of a client's last write arrives: it runs through the
    /// write's effect record ([`RegisterModel::copies`]), or runs again
    /// ([`RegisterMutant::CopiedWrite`]).
    Copy(WorkerId),
    /// A replica restarts with its stored state.
    Restart(WorkerId),
    /// A replica restarts without its state.
    Forget(WorkerId),
    /// A client that runs a growth is gone for good
    /// ([`RegisterModel::kills`]).
    Kill(WorkerId),
}

/// The rounds within which every client ends what it runs once messages
/// arrive: a few rounds of waiting for each of the others, and the phases
/// of a growth and of an operation after it.
const ROUNDS_TO_END: usize = 60;

/// The model's bounds.
#[derive(Clone, Debug)]
pub struct RegisterModel {
    /// Losses, duplicates, failed stores and restarts, of any kind, in a
    /// run.
    pub faults: u8,
    /// Of those, losses of state.
    pub amnesia: u8,
    /// The clients' scripts.
    pub scripts: Vec<Vec<Script>>,
    /// The client, by index into the scripts, whose view shrank to replica
    /// 1 alone: it starts on that set of one.
    pub shrunk: Option<usize>,
    /// The largest tag sequence number explored.
    pub max_number: u64,
    /// The planted bug.
    pub mutant: RegisterMutant,
    /// The first client's writes are calls with an effect key, each sent
    /// again after its first run ends; the copy goes through the effect
    /// records.
    pub copies: bool,
    /// Replica 1 used the key alone and replicas 2 and 3 joined since; the
    /// first client runs on replica 1 alone.
    pub joined: bool,
    /// Replicas 1 and 2 used the key and replica 3 joined since; the first
    /// client runs on replicas 1 and 2 alone.
    pub pair: bool,
    /// One client may be killed for good, at any step of a growth it runs;
    /// the others must then end what they run.
    pub kills: bool,
}

const REPLICAS: [WorkerId; 3] = [1, 2, 3];
const CLIENTS: [WorkerId; 3] = [10, 20, 30];

impl RegisterModel {
    /// Two or three clients running `scripts`, with `faults` faults of
    /// which up to `amnesia` lose a replica's state.
    pub fn new<const N: usize>(scripts: [Vec<Script>; N], faults: u8, amnesia: u8) -> Self {
        const { assert!(N >= 1 && N <= CLIENTS.len()) };
        Self {
            faults,
            amnesia,
            scripts: scripts.into(),
            shrunk: None,
            max_number: 3,
            mutant: RegisterMutant::None,
            copies: false,
            joined: false,
            pair: false,
            kills: false,
        }
    }

    /// The effect key, arguments, root and claims of client `c`'s write
    /// `v`, its step `step`: run 0 is the first run, run 1 the copy's.
    fn keyed(c: usize, step: usize, v: Value) -> (effect::KeyHash, effect::ArgsHash, Root) {
        let id = CLIENTS[c];
        let key = effect::key_hash("kv.put", &[c as u8, step as u8]);
        let args = effect::args_hash(&[v]);
        let root = Root {
            worker: id,
            incarnation: 1,
            number: step as u64,
        };
        (key, args, root)
    }

    fn claim(c: usize, run: u64) -> Claim {
        Claim {
            worker: CLIENTS[c],
            incarnation: 1,
            run,
        }
    }

    fn slot(w: &World) -> Slot {
        Slot::decode(&w.effects).expect("the model's slot decodes")
    }

    fn config() -> Config {
        Config::majority(REPLICAS).expect("three replicas")
    }

    fn replica(id: WorkerId) -> Option<usize> {
        REPLICAS.iter().position(|&r| r == id)
    }

    fn client(id: WorkerId) -> Option<usize> {
        CLIENTS.iter().position(|&c| c == id)
    }

    /// The value step `step` of client `c` stores: unique in the run.
    fn value(c: usize, step: usize) -> Value {
        Value::try_from(10 * (c + 1) + step + 1).expect("a small value")
    }

    fn send(w: &mut World, from: WorkerId, set: &[WorkerId], out: Outgoing<Value>) {
        for (to, request) in out {
            w.insert(Envelope {
                from,
                to,
                set: set.to_vec(),
                request,
            });
        }
    }

    /// Drops the queries of client `c` that its operation no longer waits
    /// for: their replies would be ignored, and a query changes no replica
    /// that is pinned (all run at one epoch).
    fn prune(w: &mut World, c: usize) {
        let id = CLIENTS[c];
        let current = w.clients[c]
            .running
            .as_ref()
            .map(|r| r.grow.as_ref().unwrap_or(&r.op).id());
        w.net.retain(|(_, e)| match e.request {
            Request::Query { id: q, .. } if e.from == id => Some(q) == current,
            // A growth's look: a freeze of the zero ballot.
            Request::Freeze { id: q, ballot, .. } if e.from == id && ballot == Tag::default() => {
                Some(q) == current
            }
            _ => true,
        });
    }

    fn forget(&self, w: &mut World, r: usize) {
        let node = &mut w.replicas[r];
        node.incarnation += 1;
        if self.mutant == RegisterMutant::Amnesia {
            node.replica = RegisterReplica::new(node.incarnation);
            node.recovery = None;
            return;
        }
        node.replica = RegisterReplica::recovering(node.incarnation);
        let (rec, out) = Recovery::start(REPLICAS[r], node.incarnation, Self::config(), 1);
        node.recovery = Some(rec);
        Self::send(w, REPLICAS[r], &REPLICAS, out);
    }

    /// The replica set a replica is told a request was sent for.
    fn set<'a>(&self, e: &'a Envelope) -> &'a [WorkerId] {
        if self.mutant == RegisterMutant::MinorityQuorum {
            &[]
        } else {
            &e.set
        }
    }

    /// Hands a request to its replica, and the reply back to the sender
    /// unless it is lost.
    fn deliver(&self, w: &mut World, e: Envelope, reply_lost: bool) {
        let Some(r) = Self::replica(e.to) else { return };
        let set = self.set(&e).to_vec();
        let node = &mut w.replicas[r];
        let before = node.replica.promised();
        let recovering = node.replica.is_recovering();
        let asked = match &e.request {
            Request::Freeze { ballot, .. } => Some(*ballot),
            _ => None,
        };
        let mut reply = node.replica.handle(e.from, &set, e.request);
        if self.mutant == RegisterMutant::RestlessLook
            && asked == Some(Tag::default())
            && let Answer::Query { promised, .. } = &mut reply.answer
        {
            w.looks += 1;
            promised.stamp.sequence += w.looks;
        }
        if self.mutant == RegisterMutant::HiddenSeal
            && let Answer::Sealed {
                ballot,
                promised,
                tag,
                ..
            } = reply.answer
            && Some(promised) != asked
        {
            let above = promised.max(ballot);
            reply.answer = if asked == Some(Tag::default()) {
                Answer::Query {
                    tag,
                    value: None,
                    lineage: Vec::new(),
                    adopted: false,
                    promised: above,
                    moving: Vec::new(),
                }
            } else {
                Answer::Rejected { above }
            };
        }
        if node.replica.promised() < before {
            w.regressed = true;
        }
        if recovering && reply.answer != Answer::Recovering {
            w.answered_while_recovering = true;
        }
        if reply_lost {
            return;
        }
        if let Some(c) = Self::client(e.from) {
            let Some(run) = &mut w.clients[c].running else {
                return;
            };
            let active = run.grow.as_mut().unwrap_or(&mut run.op);
            let out = active.handle(e.to, reply);
            match active.outcome().cloned() {
                None => {
                    let set = active.config().replicas().to_vec();
                    w.freezes(c, &set, &out);
                    Self::send(w, e.from, &set, out);
                }
                Some(Outcome::Pinned { set }) if !self.joined && !self.pair => {
                    Self::repin(w, c, set)
                }
                Some(
                    moved @ (Outcome::Pinned { .. }
                    | Outcome::Moving { .. }
                    | Outcome::Grown { .. }),
                ) => Self::moved(w, c, moved),
                Some(outcome) => {
                    let copies =
                        (self.mutant == RegisterMutant::CopiedWrite || self.copies) && c == 0;
                    self.complete(w, c, outcome, copies);
                }
            }
            Self::prune(w, c);
        } else if let Some(r) = Self::replica(e.from) {
            let node = &mut w.replicas[r];
            let Some(rec) = &mut node.recovery else {
                return;
            };
            rec.handle(e.to, reply);
            if let Some(found) = rec.done().cloned() {
                node.replica.recover(&found);
                node.recovery = None;
                w.recovered = true;
            }
        }
    }

    /// Client `c` was told that the key's replicas are pinned to `set`: it
    /// runs its operation again on that set.
    fn repin(w: &mut World, c: usize, set: Vec<WorkerId>) {
        let id = CLIENTS[c];
        let node = &mut w.clients[c];
        let config = Config::majority(set.iter().copied()).expect("a pinned set is not empty");
        node.client.repin(config);
        let Some(run) = &mut node.running else { return };
        let (op, out) = run.kind.start(&mut node.client);
        run.op = op;
        Self::send(w, id, &set, out);
    }

    /// Client `c`'s operation or growth ended in a move: it goes on on the
    /// set named, or, for a growth under way, on the same set; a set
    /// smaller than three grows first.
    fn moved(w: &mut World, c: usize, outcome: Outcome<Value>) {
        let id = CLIENTS[c];
        let node = &mut w.clients[c];
        let Some(run) = &mut node.running else { return };
        let current = run
            .grow
            .as_ref()
            .unwrap_or(&run.op)
            .config()
            .replicas()
            .to_vec();
        let set = match outcome {
            Outcome::Pinned { set } | Outcome::Grown { set } => set,
            _ => current,
        };
        let config = Config::majority(set.iter().copied()).expect("a set is not empty");
        node.client.repin(config.clone());
        let (set, out) = if set.len() < REPLICAS.len() {
            let (grow, out) = node.client.grow(REPLICAS.to_vec());
            run.grow = Some(grow);
            run.ballot = Tag::default();
            run.raised = 0;
            w.freezes(c, &set, &out);
            (set, out)
        } else {
            run.grow = None;
            let out = run.op.retarget(config, run.op.epoch());
            (set, out)
        };
        Self::send(w, id, &set, out);
    }

    /// Client `c`'s operation ended in `outcome`. With `copies`, the first
    /// run of a write does not return: the client runs it again later.
    fn complete(&self, w: &mut World, c: usize, outcome: Outcome<Value>, copies: bool) {
        let node = &mut w.clients[c];
        let Some(run) = node.running.take() else {
            return;
        };
        if let (true, false, Kind::Write(v)) = (copies, run.copy, run.kind) {
            node.copy = Some((run.call, v));
            if self.copies && self.mutant != RegisterMutant::CopiedWrite {
                // The run records its outcome under its claim.
                let (key, _, _) = Self::keyed(c, node.next - 1, v);
                let recorded = match outcome {
                    Outcome::Written { .. } => b"written".to_vec(),
                    _ => b"conflict".to_vec(),
                };
                let slot = Self::slot(w);
                if let Some(next) = effect::finish(&slot, &key, Self::claim(c, 0), recorded) {
                    w.effects = next.encode();
                }
            }
            return;
        }
        Self::returned(w, c, run.call, run.kind, outcome);
    }

    /// Client `c`'s operation `kind`, at `call` in the history, returned
    /// `outcome`.
    fn returned(w: &mut World, c: usize, call: usize, kind: Kind, outcome: Outcome<Value>) {
        let node = &mut w.clients[c];
        let wide = |v: Option<Value>| v.map(u64::from);
        let (op, seen) = match (kind, outcome) {
            // May or may not have taken effect: it never returns.
            (_, Outcome::Conflict) => return,
            (Kind::Read, Outcome::Read { value, .. }) => (RegisterOp::Read(wide(value)), value),
            (Kind::Write(v), Outcome::Written { .. }) => (RegisterOp::Write(v.into()), Some(v)),
            (Kind::Cas(x, v), Outcome::Swapped { .. }) => (
                RegisterOp::Cas {
                    expected: wide(x),
                    new: v.into(),
                    result: CasResult::Swapped,
                },
                Some(v),
            ),
            (Kind::Cas(x, v), Outcome::Mismatch { value, .. }) => (
                RegisterOp::Cas {
                    expected: wide(x),
                    new: v.into(),
                    result: CasResult::Found(wide(value)),
                },
                value,
            ),
            (kind, outcome) => unreachable!("{kind:?} ended in {outcome:?}"),
        };
        node.seen = seen;
        w.completions += 1;
        let call = &mut w.history[call].op;
        call.op = op;
        call.ret = Some(2 * w.completions);
        if !linearizable::check(&w.history()) {
            w.unlinearizable = true;
        }
    }
}

impl Model for RegisterModel {
    type State = World;
    type Action = Action;

    fn init_states(&self) -> Vec<World> {
        let pinned = |set: &[WorkerId]| RegisterDurable {
            set: set.to_vec(),
            ..RegisterDurable::default()
        };
        vec![World {
            replicas: REPLICAS
                .iter()
                .map(|&r| ReplicaNode {
                    incarnation: 1,
                    replica: match (self.joined, r, self.mutant) {
                        _ if self.pair => RegisterReplica::from_durable(pinned(&[1, 2]), 1),
                        (false, _, _) => RegisterReplica::from_durable(pinned(&REPLICAS), 1),
                        (true, 1, _) => RegisterReplica::from_durable(pinned(&[1]), 1),
                        (true, _, RegisterMutant::UnlearnedPin) => RegisterReplica::new(1),
                        (true, _, _) => RegisterReplica::from_durable(pinned(&[1]), 1),
                    },
                    recovery: None,
                })
                .collect(),
            clients: CLIENTS[..self.scripts.len()]
                .iter()
                .enumerate()
                .map(|(c, &id)| {
                    let config = if self.shrunk == Some(c) || (self.joined && c == 0) {
                        Config::majority([REPLICAS[0]]).expect("one replica")
                    } else if self.pair && c == 0 {
                        Config::majority([1, 2]).expect("two replicas")
                    } else {
                        Self::config()
                    };
                    ClientNode {
                        client: RegisterClient::new(id, 1, config, 1)
                            .with_ranking(CLIENTS.to_vec()),
                        next: 0,
                        running: None,
                        seen: None,
                        copy: None,
                    }
                })
                .collect(),
            net: Vec::new(),
            history: Vec::new(),
            effects: Slot::default().encode(),
            completions: 0,
            faults: self.faults,
            amnesia: self.amnesia,
            unlinearizable: false,
            regressed: false,
            answered_while_recovering: false,
            recovered: false,
            outbid: false,
            killed: false,
            stuck: false,
            looks: 0,
        }]
    }

    fn actions(&self, w: &World, actions: &mut Vec<Action>) {
        for (c, node) in w.clients.iter().enumerate() {
            let id = CLIENTS[c];
            if node.running.is_none() {
                if node.copy.is_some() {
                    actions.push(Action::Copy(id));
                } else if node.next < self.scripts[c].len() {
                    actions.push(Action::Start(id));
                }
            }
            if node.running.is_some() && w.waits_on_nothing(id) {
                actions.push(Action::Tick(id));
            }
            if self.kills && !w.killed && node.running.as_ref().is_some_and(|r| r.grow.is_some()) {
                actions.push(Action::Kill(id));
            }
        }
        for (r, node) in w.replicas.iter().enumerate() {
            let id = REPLICAS[r];
            if node.recovery.is_some() && w.waits_on_nothing(id) {
                actions.push(Action::Tick(id));
            }
            if w.faults > 0 {
                actions.push(Action::Restart(id));
                if w.amnesia > 0 {
                    actions.push(Action::Forget(id));
                }
            }
        }
        for (_, e) in &w.net {
            actions.push(Action::Deliver(e.clone()));
            if w.faults > 0 {
                actions.push(Action::Duplicate(e.clone()));
                actions.push(Action::Lose(e.clone()));
                actions.push(Action::LoseReply(e.clone()));
                actions.push(Action::FailStore(e.clone()));
            }
        }
    }

    fn next_state(&self, w: &World, action: Action) -> Option<World> {
        let mut w = w.clone();
        match action {
            Action::Start(id) => {
                let c = Self::client(id)?;
                let node = &mut w.clients[c];
                let step = node.next;
                node.next += 1;
                let value = Self::value(c, step);
                let kind = match self.scripts[c][step] {
                    Script::Read => Kind::Read,
                    Script::Write => Kind::Write(value),
                    Script::Cas => Kind::Cas(node.seen, value),
                };
                if let (true, 0, Kind::Write(v)) = (self.copies, c, kind)
                    && self.mutant != RegisterMutant::CopiedWrite
                {
                    // The first run claims the write's key.
                    let (key, args, root) = Self::keyed(c, step, v);
                    let slot = Self::slot(&w);
                    match effect::step(
                        &slot,
                        &key,
                        &args,
                        root,
                        Self::claim(c, 0),
                        &Known::default(),
                    ) {
                        Step::Claim(next) => w.effects = next.encode(),
                        other => unreachable!("a fresh key took {other:?}"),
                    }
                }
                let node = &mut w.clients[c];
                let (op, out) = kind.start(&mut node.client);
                let set = op.config().replicas().to_vec();
                // What it returned is filled in when it returns.
                let record = match kind {
                    Kind::Read => RegisterOp::Read(None),
                    Kind::Write(v) => RegisterOp::Write(v.into()),
                    Kind::Cas(x, v) => RegisterOp::Cas {
                        expected: x.map(u64::from),
                        new: v.into(),
                        result: CasResult::Swapped,
                    },
                };
                w.history.push(Call {
                    maker: id,
                    op: Op {
                        op: record,
                        call: 2 * w.completions + 1,
                        ret: None,
                    },
                });
                w.clients[c].running = Some(Running {
                    call: w.history.len() - 1,
                    kind,
                    op,
                    grow: None,
                    ballot: Tag::default(),
                    raised: 0,
                    copy: false,
                });
                Self::send(&mut w, id, &set, out);
            }
            Action::Copy(id) if self.copies && self.mutant != RegisterMutant::CopiedWrite => {
                // The copy takes the step its effect record gives.
                let c = Self::client(id)?;
                let (call, v) = w.clients[c].copy.take()?;
                let step = w.clients[c].next - 1;
                let (key, args, root) = Self::keyed(c, step, v);
                let slot = Self::slot(&w);
                match effect::step(
                    &slot,
                    &key,
                    &args,
                    root,
                    Self::claim(c, 1),
                    &Known::default(),
                ) {
                    Step::Replay(o) if o == b"written" => {
                        let tag = Default::default();
                        Self::returned(&mut w, c, call, Kind::Write(v), Outcome::Written { tag });
                    }
                    // May or may not have taken effect: never returns.
                    Step::Replay(_) => {}
                    other => panic!("a copy of a finished write took {other:?}"),
                }
            }
            Action::Copy(id) => {
                let c = Self::client(id)?;
                let node = &mut w.clients[c];
                let (call, v) = node.copy.take()?;
                let kind = Kind::Write(v);
                let (op, out) = kind.start(&mut node.client);
                let set = op.config().replicas().to_vec();
                node.running = Some(Running {
                    call,
                    kind,
                    op,
                    grow: None,
                    ballot: Tag::default(),
                    raised: 0,
                    copy: true,
                });
                Self::send(&mut w, id, &set, out);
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
            Action::FailStore(e) => {
                let r = Self::replica(e.to)?;
                let node = &mut w.replicas[r];
                let mut copy = node.replica.clone();
                copy.handle(e.from, self.set(&e), e.request.clone());
                if copy.durable() == node.replica.durable() {
                    // Nothing to store: no store to fail.
                    return None;
                }
                if self.mutant == RegisterMutant::ForgottenPromise {
                    let before = node.replica.promised();
                    node.replica = RegisterReplica::new(node.incarnation);
                    if node.replica.promised() < before {
                        w.regressed = true;
                    }
                }
                w.faults -= 1;
                w.remove(&e);
            }
            Action::Tick(id) => {
                if let Some(c) = Self::client(id) {
                    let run = w.clients[c].running.as_mut()?;
                    let active = run.grow.as_mut().unwrap_or(&mut run.op);
                    let out = active.tick();
                    let set = active.config().replicas().to_vec();
                    w.freezes(c, &set, &out);
                    Self::send(&mut w, id, &set, out);
                    Self::prune(&mut w, c);
                } else {
                    let out = w.replicas[Self::replica(id)?].recovery.as_ref()?.resend();
                    Self::send(&mut w, id, &REPLICAS, out);
                }
            }
            Action::Kill(id) => {
                let c = Self::client(id)?;
                w.clients[c].running = None;
                w.clients[c].next = self.scripts[c].len();
                w.killed = true;
                w.stuck = !self.ends(w.clone());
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
                    let before = node.replica.promised();
                    node.replica = RegisterReplica::from_durable(durable, node.incarnation);
                    if node.replica.promised() < before {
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

    /// Competing rounds can reject each other, each with larger tags: runs
    /// stop at a bound on the tags' sequence numbers.
    fn within_boundary(&self, w: &World) -> bool {
        w.replicas.iter().all(|r| {
            let d = r.replica.durable();
            d.tag.stamp.sequence <= self.max_number && d.promised.stamp.sequence <= self.max_number
        })
    }

    fn properties(&self) -> Vec<Property<Self>> {
        vec![
            Property::always("the history is linearizable", |_, w: &World| {
                !w.unlinearizable
            }),
            Property::always("no replica's promise goes down", |_, w: &World| {
                !w.regressed
            }),
            Property::always(
                "a replica without its state answers nothing",
                |_, w: &World| !w.answered_while_recovering,
            ),
            Property::always("a decided growth is not outbid", |_, w: &World| !w.outbid),
            Property::always("no growth waits for a dead one for ever", |_, w: &World| {
                !w.stuck
            }),
            Property::sometimes("every operation completes", |m: &Self, w: &World| {
                w.history.len() == m.scripts.iter().map(Vec::len).sum::<usize>()
                    && w.history.iter().all(|c| c.op.ret.is_some())
            }),
            Property::sometimes("a compare-and-set swaps", |_, w: &World| {
                w.history.iter().any(|c| {
                    c.op.ret.is_some()
                        && matches!(
                            c.op.op,
                            RegisterOp::Cas {
                                result: CasResult::Swapped,
                                ..
                            }
                        )
                })
            }),
            Property::sometimes("a compare-and-set mismatches", |_, w: &World| {
                w.history.iter().any(|c| {
                    c.op.ret.is_some()
                        && matches!(
                            c.op.op,
                            RegisterOp::Cas {
                                result: CasResult::Found(_),
                                ..
                            }
                        )
                })
            }),
            Property::sometimes("a recovery completes", |_, w: &World| w.recovered),
        ]
    }
}

impl RegisterModel {
    /// Whether every client still alive ends what it runs, and what it has
    /// left to run, if from now on every message arrives: round by round,
    /// the messages on their way, then a tick of each client that waits for
    /// no message.
    fn ends(&self, mut w: World) -> bool {
        for _ in 0..ROUNDS_TO_END {
            let mut actions = Vec::new();
            self.actions(&w, &mut actions);
            actions
                .retain(|a| matches!(a, Action::Start(_) | Action::Deliver(_) | Action::Tick(_)));
            if actions.is_empty() {
                return w.clients.iter().all(|c| c.running.is_none());
            }
            for action in actions {
                // A message an earlier one of this round made stale is gone.
                if let Action::Deliver(e) = &action
                    && !w.net.iter().any(|(_, x)| x == e)
                {
                    continue;
                }
                if let Some(next) = self.next_state(&w, action) {
                    w = next;
                }
            }
        }
        false
    }

    /// A one-line description of a state, for counterexamples: each
    /// replica's incarnation, then its tag (sequence, writer), value and
    /// promise; each operation, with what it returned.
    pub fn describe(&self, w: &World) -> String {
        let replicas: Vec<String> = w
            .replicas
            .iter()
            .zip(REPLICAS)
            .map(|(r, id)| {
                let d = r.replica.durable();
                let state = if r.replica.is_recovering() {
                    "recovering".to_string()
                } else {
                    format!(
                        "({},{})={:?} p({},{})",
                        d.tag.stamp.sequence,
                        d.tag.writer,
                        d.value,
                        d.promised.stamp.sequence,
                        d.promised.writer
                    )
                };
                format!("r{id}@{}={state}", r.incarnation)
            })
            .collect();
        let calls: Vec<String> = w
            .history
            .iter()
            .map(|c| match c.op.ret {
                Some(_) => format!("{}:{:?}", c.maker, c.op.op),
                None => format!("{}:open", c.maker),
            })
            .collect();
        format!("{} | {}", replicas.join(" "), calls.join(" "))
    }
}
