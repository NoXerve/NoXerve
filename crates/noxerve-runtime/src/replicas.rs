//! Declared state, replicated across the service's workers with
//! `noxerve-replication`.
//!
//! Each key of a `map` has a **replica set**: the `k` workers that
//! placement ranks first for it in the current view, with
//! `k = min([workers] replicas, workers in the view)`. A `register` key's
//! replica set is pinned instead (below).
//!
//! * `map`: every worker keeps a copy of each declared map. A write is
//!   applied locally at once and its delta goes to the key's replica set.
//!   A worker outside the replica set reads from the replica set, falling
//!   back to its own copy. Every [`ANTI_ENTROPY`], each worker exchanges
//!   digests with one random worker and both repair what differs, so every
//!   copy converges, also after lost deltas or a new worker.
//! * `register`: each key is an ABD register held by its replica set. Reads,
//!   writes and compare-and-sets are operations of the quorum client, sent
//!   to the replicas, ticked every [`RESEND_TICKS`] ticks of the worker's
//!   pacer, and failed with `timeout` at
//!   [`STATE_DEADLINE`].
//! * A register key's replica set is **pinned**, by the rule the `pins`
//!   state machine keeps for every set ([`crate::machines::pins`]): a key
//!   first used is placed on the `k` workers placement ranks first for it
//!   among the universe, every worker seen, which only grows,
//!   `k = min([workers] replicas, universe)`. Every request names the set,
//!   and a replica keeps the set it is pinned to. A replica with no pin
//!   accepts only a set that placement over its own universe and the set's
//!   members gives too, and answers any other with the set it holds or
//!   computes; the client learns it and goes on there with the same
//!   operation. So a worker whose view shrank, or that is cut off with a
//!   minority, never forms a quorum of a smaller set of its own.
//! * A set smaller than `min([workers] replicas, workers in view)` grows
//!   before an operation runs on it: an agreed step on the old set
//!   (freeze, seal, install; see `noxerve_replication::register`) moves the
//!   key and its value to the old set and the workers in view placement
//!   ranks first.
//! * A worker that starts without state, joining or after losing it,
//!   learns every key's pin, and every hold's voter set, from every worker
//!   of its universe before its register replicas answer
//!   ([`Replicas::catch_up`]): a key used before it joined is pinned to a
//!   set that placement with it in view may not give, and its replica
//!   names that set.
//! * One decision at a time per register key: a replica decides on a copy
//!   of its state, the copy is stored (with a data directory, on a blocking
//!   thread, holding no lock that other keys need), and only then does it
//!   replace the state and the reply leave. If it cannot be stored, the
//!   replica keeps its old state and does not reply.
//! * Each register key also has an epoch counter on the same replica set,
//!   which fences the key's operations: an operation carries the largest
//!   epoch number its worker knows for the key. A worker whose last
//!   completed operation on the key ran on a set that neither holds the
//!   new set nor lies in it increments the counter on the new set first,
//!   and every replica raises its register's epoch to its counter's. A
//!   worker that lost its state (no data directory, and the join answer
//!   lists it as a member already) recovers each register and counter
//!   replica of a set that holds it from the others before it answers for
//!   it.
//!
//! A worker also serves watches of its maps ([`crate::watch`]): after every
//! change to its copy, it passes the entries that strictly changed it on
//! to the watches whose prefix they fall under.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use noxerve_pkg::StateKind;
use noxerve_placement::WorkerId;
use noxerve_replication::epoch::{
    self, Epoch, EpochClient, EpochDurable, EpochOutcome, EpochReplica, Recovery,
};
use noxerve_replication::map::{BUCKETS, Delta, Digest, Entry, MapMessage, MapReplica, Tag};
use noxerve_replication::register::{
    self, Answer, Operation, Outcome, Outgoing, RegisterDurable, RegisterReplica, Reply, Request,
    RequestId,
};
use noxerve_replication::sets::precedes;
use noxerve_replication::watch::MapBatch;
use noxerve_replication::{Incarnation, Stamp};
use tokio::sync::{mpsc, oneshot};

use crate::driver::{Deadline, Driver};
use crate::hold::hex;
use crate::machines::pins::{self, Object, Pins};
use crate::mesh::{Link, Mesh};
use crate::storage::StoragePath;
use crate::watch::Watches;
use crate::wire::{
    self, EpochAnswer, EpochValue, Failure, FailureKind, Frame, MapEntry, Recovered,
    RegisterAnswer, RegisterId, RegisterReply, RegisterRequest, RegisterTag, Slot, StateFrame,
    StateMessage, Stored,
};

mod growth;
mod resolve;
mod undeclared;

/// How often each worker starts anti-entropy for its maps.
pub const ANTI_ENTROPY: Duration = Duration::from_secs(2);

/// The ticks of the pacer a quorum operation (of a register or an epoch
/// counter) waits for replies before it sends its current phase again
/// (300 ms at the pace).
pub const RESEND_TICKS: u64 = 30;

/// The file, among the registers' state, that keeps the universe.
const UNIVERSE: &str = "universe";

/// The file, among the registers' state, that records that this worker
/// lost its state once: replicas it makes recover first.
const LOST: &str = "lost";

/// The file, among the registers' state, that records that this worker
/// started without state and has not caught up yet.
const CATCHING_UP: &str = "catching-up";

/// The file, among the registers' state, of the workers not heard since
/// this one lost its state.
const UNHEARD: &str = "unheard";

/// The file, among the registers' state, of the workers known to have lost
/// their state, and the incarnation each started again in.
const LOSSES: &str = "losses";

/// How long a state operation may take.
pub const STATE_DEADLINE: Duration = Duration::from_secs(5);

/// How long a read from another replica may take before the local copy
/// answers.
const REMOTE_READ: Duration = Duration::from_secs(1);

type RegisterReplies = mpsc::UnboundedSender<(WorkerId, Reply<Vec<u8>>)>;

type EpochReplies = mpsc::UnboundedSender<(WorkerId, epoch::EpochReply)>;

/// How many times an operation moves to another set, or grows the key's
/// set, before it fails: each move goes to a larger set, or to a set a
/// growth came from to complete it.
const MOVES: usize = 8;

/// A register key's replicas on this worker: the register and its epoch
/// counter.
#[derive(Clone)]
struct KeyReplicas {
    register: RegisterReplica<Vec<u8>>,
    counter: EpochReplica,
}

/// The replica set a register key's last operation from this worker
/// completed on (empty before one did), and the largest epoch number it
/// knows for the key.
type Fence = (Vec<WorkerId>, u64);

/// A register key: the object's name and the key.
type RegisterKey = (String, Vec<u8>);

/// The register replicas this worker holds, by object name and key.
type Registers = BTreeMap<(String, Vec<u8>), KeyReplicas>;

/// The replicas of one worker. See the module documentation.
pub(crate) struct Replicas {
    me: WorkerId,
    /// This start's incarnation: with the operation's number, it keeps the
    /// tags of this worker's register writes apart from those of its
    /// earlier starts.
    incarnation: Incarnation,
    kinds: BTreeMap<String, StateKind>,
    maps: Mutex<BTreeMap<String, MapReplica>>,
    registers: Mutex<Registers>,
    operations: Mutex<BTreeMap<u64, RegisterReplies>>,
    /// Epoch counter operations and recoveries in flight, by number.
    epoch_ops: Mutex<BTreeMap<u64, EpochReplies>>,
    reads: Mutex<BTreeMap<u64, oneshot::Sender<Option<MapEntry>>>>,
    next: AtomicU64,
    /// Per register key: the replica set this worker's last operation on it
    /// completed on, and the largest epoch number it knows.
    fences: Mutex<BTreeMap<(String, Vec<u8>), Fence>>,
    /// One increment at a time: an epoch's maker must not run two.
    increments: tokio::sync::Mutex<()>,
    /// This worker lost the state of its counter replicas: each one
    /// recovers before it answers.
    amnesia: AtomicBool,
    /// Held for reading from the check of a key's first set until it is
    /// stored; a listing waits for those under way.
    firsts: tokio::sync::RwLock<()>,
    /// The keys whose register or counter replica does not know yet what it
    /// answered before this worker lost its state.
    unresolved: Mutex<BTreeSet<RegisterKey>>,
    /// Whether this worker knows again all that it knew before a loss.
    restored_now: tokio::sync::watch::Sender<bool>,
    /// Whether any key was ever among the unresolved ones.
    lost_before: AtomicBool,
    /// The workers known to have lost their state, this one among them,
    /// and the incarnation each started again in: what it answered before
    /// counts for nothing. A replica made for a key first used later knows
    /// them from the start, as one that was asked by a recovery does.
    losses: Mutex<BTreeMap<WorkerId, Incarnation>>,
    /// Held while they are written.
    recording: tokio::sync::Mutex<()>,
    /// Where register replicas keep their state, if anywhere.
    dir: OnceLock<StoragePath>,
    /// The `pins` state machine: the universe, the catch-up, and whether
    /// a first set may be chosen.
    restored: Mutex<Restored>,
    /// Held while the universe is written.
    storing: Mutex<()>,
    /// The sets replicas named for register keys, for this worker's
    /// operations.
    pins: Mutex<BTreeMap<RegisterKey, Vec<WorkerId>>>,
    /// Per register key, the turn of its one decision at a time.
    turns: Mutex<BTreeMap<RegisterKey, Arc<tokio::sync::Mutex<()>>>>,
    /// The growths this worker runs, one at a time for a key, and how far
    /// each is.
    growths: Mutex<BTreeMap<RegisterKey, growth::Growing>>,
    /// The growths this worker runs now, and the most it ran at a time.
    #[cfg(test)]
    growing: [AtomicU64; 2],
    /// The requests that replicas without their state could not answer yet,
    /// by key: the last of each worker that asked.
    waiting: Mutex<BTreeMap<RegisterKey, Asked>>,
    /// The keys that are being resolved now.
    restoring: Mutex<BTreeSet<(String, Vec<u8>)>>,
    /// The watches this worker serves and runs.
    pub(crate) watches: Watches,
}

/// The last request of each worker that asked, and the set it named.
type Asked = BTreeMap<WorkerId, (Vec<WorkerId>, Request<Vec<u8>>)>;

/// What a start found for the `pins` state machine, until it is handed
/// over ([`Replicas::take_restored`]).
#[derive(Default)]
pub(crate) struct Restored {
    pub(crate) universe: Vec<WorkerId>,
    pub(crate) catching_up: bool,
    /// The workers not heard since this one lost its state.
    pub(crate) unheard: Vec<WorkerId>,
}

/// A register operation, as the runtime library runs it.
#[derive(Clone)]
pub(crate) enum RegisterOp {
    Read,
    Write(Vec<u8>),
    Cas {
        expected: Option<Vec<u8>>,
        new: Vec<u8>,
    },
}

/// A register replica's state on disk.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
struct DurableRegister {
    epoch: u64,
    promised: RegisterTag,
    tag: RegisterTag,
    #[serde(default, with = "crate::wire::opt_bytes")]
    value: Option<Vec<u8>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    lineage: Vec<RegisterTag>,
    #[serde(default)]
    adopted: bool,
    /// The pinned replica set; empty before the first request.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    set: Vec<WorkerId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    recovered: Vec<Recovered>,
    /// The replica lost its state and has not recovered yet.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    recovering: bool,
    /// While it recovers: the other first sets named for the key.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    rivals: Vec<Vec<WorkerId>>,
    /// The key's epoch counter replica.
    #[serde(default)]
    counter: DurableCounter,
    /// The set a growth the replica promised moves the key to.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    moving: Vec<WorkerId>,
    /// The record of the growth of its set the replica sealed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sealed: Option<wire::RegisterSeal>,
    /// A growth added the replica to the key's set and it awaits the
    /// install.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    awaiting: bool,
    /// The set that the replica's grew from.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    from: Vec<WorkerId>,
}

/// An epoch counter replica's state on disk.
#[derive(Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
struct DurableCounter {
    epoch: EpochValue,
    accepted: EpochValue,
    #[serde(default)]
    adopted: bool,
    promised: EpochValue,
    #[serde(default)]
    recovered: Vec<Recovered>,
    /// The replica lost its state and has not recovered yet.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    recovering: bool,
}

/// What a worker says of the workers it knows, in an answer to a listing.
pub(crate) struct Listing {
    pub(crate) universe: Vec<WorkerId>,
    pub(crate) view: Vec<WorkerId>,
    pub(crate) complete: bool,
    /// The one that answers lost its state and has not caught up.
    pub(crate) lost: bool,
    /// The workers it knows to have lost their state.
    pub(crate) losses: Vec<Recovered>,
}

impl Replicas {
    pub(crate) fn new(
        me: WorkerId,
        incarnation: Incarnation,
        kinds: BTreeMap<String, StateKind>,
    ) -> Self {
        let maps = kinds
            .iter()
            .filter(|(_, k)| **k == StateKind::Map)
            .map(|(name, _)| (name.clone(), MapReplica::new(me, incarnation)))
            .collect();
        Replicas {
            me,
            incarnation,
            kinds,
            maps: Mutex::new(maps),
            registers: Mutex::new(BTreeMap::new()),
            operations: Mutex::new(BTreeMap::new()),
            epoch_ops: Mutex::new(BTreeMap::new()),
            reads: Mutex::new(BTreeMap::new()),
            next: AtomicU64::new(0),
            fences: Mutex::new(BTreeMap::new()),
            increments: tokio::sync::Mutex::new(()),
            amnesia: AtomicBool::new(false),
            firsts: tokio::sync::RwLock::new(()),
            unresolved: Mutex::new(BTreeSet::new()),
            restored_now: tokio::sync::watch::Sender::new(false),
            lost_before: AtomicBool::new(false),
            losses: Mutex::new(BTreeMap::new()),
            recording: tokio::sync::Mutex::new(()),
            dir: OnceLock::new(),
            restored: Mutex::new(Restored::default()),
            storing: Mutex::new(()),
            pins: Mutex::new(BTreeMap::new()),
            turns: Mutex::new(BTreeMap::new()),
            waiting: Mutex::default(),
            restoring: Mutex::new(BTreeSet::new()),
            growths: Mutex::new(BTreeMap::new()),
            #[cfg(test)]
            growing: Default::default(),
            watches: Watches::default(),
        }
    }

    /// Keeps register replicas' state under `dir` from now on, and loads
    /// what an earlier run of this worker stored there. Returns whether
    /// `dir` held no state of a run before. A worker that was a `member`
    /// before this start and finds it so has lost its state, and is marked
    /// as one; whoever starts without state catches up first.
    pub(crate) fn open_dir(&self, dir: &StoragePath, member: bool) -> std::io::Result<bool> {
        let root = dir.join("registers");
        let mut fresh = true;
        let lost = root.join(LOST).read()?.is_some();
        if lost {
            self.lost_state();
        }
        let catching_up = lost || root.join(CATCHING_UP).read()?.is_some();
        let mut known: Vec<WorkerId> = Vec::new();
        if let Some(bytes) = root.join(UNIVERSE).read()? {
            known = wire::from_cbor(&bytes)
                .map_err(|f| std::io::Error::new(std::io::ErrorKind::InvalidData, f.message))?;
            fresh = false;
        }
        let invalid = |f: Failure| std::io::Error::new(std::io::ErrorKind::InvalidData, f.message);
        if let Some(bytes) = root.join(LOSSES).read()? {
            let losses = wire::from_cbor::<Vec<Recovered>>(&bytes).map_err(invalid)?;
            let mut held = self.losses.lock().expect("losses lock");
            for r in losses {
                held.entry(r.worker).or_insert(r.incarnation);
            }
        }
        let mut restored = self.restored.lock().expect("restored lock");
        if let Some(bytes) = root.join(UNHEARD).read()? {
            restored.unheard = wire::from_cbor(&bytes).map_err(invalid)?;
        }
        restored.universe.clone_from(&known);
        restored.catching_up |= catching_up;
        drop(restored);
        let mut registers = self.registers.lock().expect("registers lock");
        for (name, kind) in &self.kinds {
            if *kind != StateKind::Register {
                continue;
            }
            let dir = root.join(hex(name.as_bytes()));
            for file in dir.list()? {
                let Some(key) = unhex(&file) else {
                    continue;
                };
                let Some(bytes) = dir.join(file).read()? else {
                    continue;
                };
                let d: DurableRegister = wire::from_cbor(&bytes)
                    .map_err(|f| std::io::Error::new(std::io::ErrorKind::InvalidData, f.message))?;
                let counter = EpochDurable {
                    epoch: epoch_from_wire(d.counter.epoch),
                    accepted: epoch_from_wire(d.counter.accepted),
                    adopted: d.counter.adopted,
                    promised: epoch_from_wire(d.counter.promised),
                    recovered: d
                        .counter
                        .recovered
                        .iter()
                        .map(|r| (r.worker, r.incarnation))
                        .collect(),
                };
                let register = RegisterDurable {
                    epoch: d.epoch,
                    promised: tag_from_wire(d.promised),
                    tag: tag_from_wire(d.tag),
                    value: d.value,
                    lineage: d.lineage.into_iter().map(tag_from_wire).collect(),
                    adopted: d.adopted,
                    set: d.set,
                    recovered: d
                        .recovered
                        .iter()
                        .map(|r| (r.worker, r.incarnation))
                        .collect(),
                    moving: d.moving,
                    sealed: d.sealed.map(wire::RegisterSeal::into),
                    awaiting: d.awaiting,
                    from: d.from,
                };
                let k = (name.clone(), key);
                let replicas = KeyReplicas {
                    register: if d.recovering {
                        let mut r = RegisterReplica::recovering_from(register, self.incarnation);
                        d.rivals.iter().for_each(|set| r.name(set));
                        r
                    } else {
                        RegisterReplica::from_durable(register, self.incarnation)
                    },
                    counter: if d.counter.recovering {
                        EpochReplica::recovering(self.incarnation)
                    } else {
                        EpochReplica::from_durable(counter, self.incarnation)
                    },
                };
                self.note_resolved(&k, &replicas);
                registers.insert(k, replicas);
                fresh = false;
            }
        }
        // The marks come first, the loss before the rest: a start that
        // stops halfway leaves a directory that says what is missing, or
        // one that is still empty.
        if fresh {
            if member {
                self.lost_state();
                root.join(LOST).write(&[])?;
            }
            self.restored.lock().expect("restored lock").catching_up = true;
            root.join(CATCHING_UP).write(&[])?;
        }
        // The universe file marks the directory as used from now on, so a
        // later start tells a directory that lost its state from this one.
        let mut known = self
            .restored
            .lock()
            .expect("restored lock")
            .universe
            .clone();
        known.push(self.me);
        known.sort_unstable();
        known.dedup();
        root.join(UNIVERSE).write(&wire::to_cbor(&known))?;
        let _ = self.dir.set(root);
        Ok(fresh)
    }

    /// The losses of state that this worker recorded, in all its replicas
    /// or in one: starts of other workers that it answered.
    pub(crate) fn recoveries(&self) -> Vec<(WorkerId, Incarnation)> {
        let registers = self.registers.lock().expect("registers lock");
        let recorded = registers.values().flat_map(|r| {
            let counter = &r.counter.durable().recovered;
            r.register.durable().recovered.iter().chain(counter)
        });
        let losses = self.losses.lock().expect("losses lock");
        let whole = losses.iter().map(|(&w, &i)| (w, i));
        whole.chain(recorded.copied()).collect()
    }

    /// Marks this worker as one that lost its state: it was a member
    /// before this start, and has no data directory. Its register and epoch
    /// counter replicas recover before they answer.
    pub(crate) fn lost_state(&self) {
        self.amnesia.store(true, Ordering::Relaxed);
        self.record_own_loss();
    }

    /// Takes this worker into those that lost their state. The mark of the
    /// loss is on disk already, and each start under it does this again.
    fn record_own_loss(&self) {
        let mut losses = self.losses.lock().expect("losses lock");
        losses.insert(self.me, self.incarnation);
    }

    /// The objects whose pins a worker learns from the others.
    pub(crate) fn objects(&self, mesh: &Mesh) -> Vec<Object> {
        self.kinds
            .iter()
            .filter(|(_, k)| **k == StateKind::Register)
            .map(|(n, _)| Object::Register(n.clone()))
            .chain(mesh.holds.keys().map(|n| Object::Hold(n.clone())))
            .collect()
    }

    /// The incarnation this worker started in after it last lost its
    /// state, if it ever did.
    fn lost_since(&self) -> Option<Incarnation> {
        let losses = self.losses.lock().expect("losses lock");
        losses.get(&self.me).copied()
    }

    /// Those of `workers` known to have lost their state.
    fn losses_of<'a>(
        &self,
        workers: impl Iterator<Item = &'a WorkerId>,
    ) -> Vec<(WorkerId, Incarnation)> {
        let losses = self.losses.lock().expect("losses lock");
        if losses.is_empty() {
            return Vec::new();
        }
        workers
            .filter_map(|w| Some((*w, *losses.get(w)?)))
            .collect()
    }

    /// The workers known to have lost their state.
    fn losses(&self) -> Vec<Recovered> {
        named_losses(&self.losses.lock().expect("losses lock"))
    }

    /// Records that these workers lost their state, as far as this one does
    /// not know yet. Returns whether that is stored.
    pub(crate) async fn record_losses(&self, mesh: &Mesh, of: &[Recovered]) -> bool {
        let _one = self.recording.lock().await;
        let next = {
            let losses = self.losses.lock().expect("losses lock");
            let mut next = losses.clone();
            for r in of {
                let known = next.entry(r.worker).or_default();
                *known = r.incarnation.max(*known);
            }
            if next == *losses {
                return true;
            }
            next
        };
        if let Some(root) = self.dir.get() {
            let file = root.join(LOSSES);
            let bytes = wire::to_cbor(&named_losses(&next));
            let stored = mesh.driver.block(move || file.write(&bytes)).await;
            if let Err(e) = stored.map_err(std::io::Error::other).flatten() {
                mesh.fault(format!("cannot store which workers lost their state: {e}"));
                return false;
            }
        }
        *self.losses.lock().expect("losses lock") = next;
        true
    }

    /// Stores the workers known to have lost their state, this one among
    /// them.
    fn store_losses(&self) -> std::io::Result<()> {
        let losses = self.losses();
        match self.dir.get() {
            Some(root) if !losses.is_empty() => root.join(LOSSES).write(&wire::to_cbor(&losses)),
            _ => Ok(()),
        }
    }

    /// Takes a listing's answer: `listed` is the machine's input, given once
    /// the `losses` that the answer names are recorded.
    fn take_answer(mesh: &Arc<Mesh>, losses: Vec<Recovered>, listed: pins::Input) {
        let known = {
            let held = mesh.state.losses.lock().expect("losses lock");
            let known = |r: &Recovered| held.get(&r.worker).is_some_and(|i| *i >= r.incarnation);
            losses.iter().all(known)
        };
        if known {
            mesh.step_pins(listed);
            return;
        }
        let mesh = mesh.clone();
        mesh.driver.clone().spawn(async move {
            if mesh.state.record_losses(&mesh, &losses).await {
                mesh.step_pins(listed);
            }
        });
    }

    /// Marks this worker as one that started without state: it learns
    /// every key's pin before its register replicas answer.
    pub(crate) fn started_empty(&self) -> std::io::Result<()> {
        self.restored.lock().expect("restored lock").catching_up = true;
        if let Some(root) = self.dir.get() {
            root.join(CATCHING_UP).write(&[])?;
        }
        Ok(())
    }

    /// What this start found in the data directory for the `pins` state
    /// machine: the universe a run before stored, whether this worker
    /// catches up, and whom it has not heard since a loss. Taken once, before the machine's first step.
    pub(crate) fn take_restored(&self) -> Restored {
        std::mem::take(&mut *self.restored.lock().expect("restored lock"))
    }

    /// Takes worker `from`'s answer to the listing `id` about the hold
    /// `name`: the voter set it uses, empty if none.
    pub(crate) fn hold_listed(
        mesh: &Arc<Mesh>,
        id: u64,
        from: WorkerId,
        name: &str,
        voters: pins::PinnedSet,
        whom: Listing,
    ) {
        let listed = pins::Input::Listed {
            id,
            from,
            object: Object::Hold(name.to_string()),
            pins: vec![(Vec::new(), voters)],
            universe: whom.universe,
            view: whom.view,
            complete: whom.complete,
            lost: whom.lost,
        };
        Self::take_answer(mesh, whom.losses, listed);
    }

    /// What an answer to a listing that `asker` asks for says of workers.
    pub(crate) fn listing(&self, mesh: &Mesh, asker: WorkerId) -> Listing {
        let lost = self.is_amnesic();
        mesh.pins(|p| Listing {
            universe: p.universe(),
            view: p.view(),
            complete: !lost && !p.awaits_newcomer(asker),
            lost,
            losses: self.losses(),
        })
    }

    /// Carries out one output of the `pins` state machine.
    pub(crate) fn pins_output(&self, mesh: &Arc<Mesh>, o: pins::Output) {
        match o {
            // Written under a lock of its own and read there, so that an
            // older universe is never written over a newer one.
            pins::Output::Store(_) => {
                let _one = self.storing.lock().expect("storing lock");
                let known = mesh.pins(Pins::universe);
                if let Some(root) = self.dir.get()
                    && let Err(e) = root.join(UNIVERSE).write(&wire::to_cbor(&known))
                {
                    mesh.fault(format!("cannot store the workers seen: {e}"));
                }
            }
            pins::Output::Ask { id, to, object } => match object {
                Object::Register(name) => mesh.send_state(
                    to,
                    StateFrame {
                        name,
                        message: StateMessage::RegisterKeys {
                            id,
                            lost: self.lost_since(),
                        },
                    },
                ),
                Object::Hold(name) => mesh.send_hold(
                    to,
                    wire::HoldFrame {
                        name,
                        key: None,
                        message: wire::HoldMessage::PinQuery {
                            id,
                            lost: self.lost_since(),
                        },
                    },
                ),
            },
            pins::Output::Learned(listed) => {
                let mesh = mesh.clone();
                mesh.driver.clone().spawn(async move {
                    if Replicas::take_listed(&mesh, listed).await {
                        mesh.step_pins(pins::Input::Stored);
                        mesh.state.resolve_all(&mesh);
                        mesh.state.answer_waiting(&mesh, None);
                        for hold in mesh.holds.values() {
                            hold.answer_waiting(&mesh);
                        }
                    }
                });
            }
            pins::Output::Told { from, object, pins } => {
                let mesh = mesh.clone();
                mesh.driver.clone().spawn(async move {
                    let stored = match &object {
                        Object::Register(name) => {
                            let others = mesh.pins(|p| p.unheard().iter().any(|w| *w != from));
                            let of = |(key, pin): (_, pins::PinnedSet)| {
                                let learned = pins::Learned {
                                    lost: others || pin.holds(mesh.state.me),
                                    rivals: Vec::new(),
                                    pin,
                                };
                                ((name.clone(), key), learned)
                            };
                            let pins = pins.into_iter().map(of).collect();
                            Replicas::store_pins(&mesh, &pins).await
                        }
                        Object::Hold(name) => match mesh.holds.get(name) {
                            Some(hold) if hold.lost_pin() => hold.learned(&mesh).await,
                            _ => true,
                        },
                    };
                    if stored {
                        mesh.step_pins(pins::Input::Took(from, object));
                        mesh.state.resolve_all(&mesh);
                    }
                });
            }
            pins::Output::Unheard(_) => {
                let _one = self.storing.lock().expect("storing lock");
                if let Err(e) = self.store_unheard(mesh) {
                    mesh.fault(format!("cannot store whom this worker has not heard: {e}"));
                }
                self.note_restored(mesh);
            }
            pins::Output::Settled | pins::Output::Grown => {
                if o == pins::Output::Settled {
                    self.resolve_all(mesh);
                    self.note_restored(mesh);
                }
                for hold in mesh.holds.values() {
                    hold.pins_changed();
                }
            }
        }
    }

    /// Stores whom this worker has not heard since it lost its state.
    fn store_unheard(&self, mesh: &Mesh) -> std::io::Result<()> {
        let unheard = mesh.pins(Pins::unheard);
        match self.dir.get() {
            Some(root) if unheard.is_empty() => root.join(UNHEARD).remove(),
            Some(root) => root.join(UNHEARD).write(&wire::to_cbor(&unheard)),
            None => Ok(()),
        }
    }

    /// Whether this worker lost its state and has not caught up yet.
    pub(crate) fn is_amnesic(&self) -> bool {
        self.amnesia.load(Ordering::Relaxed)
    }

    /// Catches up after a start without state: asks every other worker of
    /// the universe, for each register object, which keys it holds a pin
    /// for and to which set, until each has answered with a complete list,
    /// and for each hold, which voter set it uses, until each has answered.
    /// The holds take the sets named ([`Pins::named`]) and choose
    /// none of their own before the catch-up ends.
    /// For each key listed, [`Pins::set_of`] gives the set it is pinned to:
    ///
    /// * if this worker lost its state and may have held the key
    ///   ([`pins::Learned::lost`]), the replica recovers: it may have counted
    ///   in a quorum of this set, or of one that grew from it;
    /// * if the set holds this worker otherwise, and grew, the growth added
    ///   this worker while it caught up, and its install did not arrive: the
    ///   replica awaits it;
    /// * if it holds this worker otherwise, and is the key's first set, it
    ///   was placed with this worker in the universe while this worker
    ///   answered nothing: every quorum of it so far was formed without this
    ///   worker, and the replica is pinned to it and holds nothing, as a
    ///   replica that missed every request;
    /// * if not, the replica is pinned to that set and holds nothing: it
    ///   names the set to an operation that places the key elsewhere.
    ///
    /// Each replica is stored; then the worker answers. A key no complete
    /// list holds had no pin on any worker that answered: its first set is
    /// chosen with this worker in view. `members` are the workers the join
    /// answer listed: the universe takes them in first.
    pub(crate) fn catch_up(mesh: &Arc<Mesh>, members: &[WorkerId]) {
        let state = &mesh.state;
        state.learn(mesh, members);
        mesh.step_pins(pins::Input::CatchUp {
            objects: state.objects(mesh),
            members: members.to_vec(),
            lost: state.is_amnesic() || mesh.holds.values().any(|h| h.lost_pin()),
        });
    }

    /// Stores what a catch-up learned: each register key's replica, as
    /// [`Replicas::catch_up`] says, and each hold's voter set. Returns
    /// whether all of it is stored; if not, the worker stays one that has
    /// not caught up, and a later start catches up again.
    async fn take_listed(mesh: &Arc<Mesh>, listed: BTreeMap<RegisterKey, pins::Learned>) -> bool {
        let this = &mesh.state;
        if !Self::store_pins(mesh, &listed).await {
            return false;
        }
        // Each hold's voter takes the set the workers named before it
        // answers.
        for (name, hold) in &mesh.holds {
            if !hold.learned(mesh).await {
                mesh.fault(format!("hold {name}: cannot store the voter set"));
                return false;
            }
        }
        let stored = this.store_unheard(mesh).and_then(|()| this.store_losses());
        if let Err(e) = stored {
            mesh.fault(format!(
                "cannot store what this worker knows of a loss: {e}"
            ));
            return false;
        }
        this.amnesia.store(false, Ordering::Relaxed);
        if let Some(root) = this.dir.get() {
            let _ = root.join(LOST).remove();
            let _ = root.join(CATCHING_UP).remove();
        }
        true
    }

    /// Stores a replica for each key `listed` that has none yet, pinned to
    /// the set named, as [`Replicas::catch_up`] says. Returns whether all of
    /// it is stored.
    async fn store_pins(mesh: &Arc<Mesh>, listed: &BTreeMap<RegisterKey, pins::Learned>) -> bool {
        let this = &mesh.state;
        for (k, pins::Learned { pin, rivals, lost }) in listed {
            this.learn(mesh, &pin.set);
            let turn = this.turn(k);
            let _turn = turn.lock().await;
            let held = this
                .registers
                .lock()
                .expect("registers lock")
                .get(k)
                .cloned();
            if let Some(mut known) = held.clone().filter(|r| !r.register.set().is_empty()) {
                // One that still looks for its set reads this one too.
                let before = known.register.rivals().len();
                let first = pin.from.is_empty().then_some(&pin.set);
                for set in first.into_iter().chain(rivals) {
                    known.register.name(set);
                }
                if known.register.rivals().len() > before && !this.commit(mesh, k, known).await {
                    return false;
                }
                continue;
            }
            // The key's epoch counter replica may have answered while
            // this worker caught up: it keeps what it holds.
            let mut counter = held.map(|r| r.counter).unwrap_or_else(|| match lost {
                true => EpochReplica::recovering(this.incarnation),
                false => this.key_replicas(k).counter,
            });
            let mut register =
                RegisterReplica::learned(this.me, &pin.set, &pin.from, *lost, this.incarnation);
            for (w, i) in this.losses_of(pin.set.iter().chain(rivals.iter().flatten())) {
                register.record(w, i);
                counter.record(w, i);
            }
            for set in rivals {
                register.name(set);
            }
            let next = KeyReplicas { register, counter };
            if !this.commit(mesh, k, next).await {
                // Stays a worker that has not caught up; a later start
                // catches up again.
                return false;
            }
        }
        true
    }

    /// Ends this start's writes to the data directory, once those under way
    /// are done. Called on a blocking thread.
    pub(crate) fn close(&self) {
        if let Some(dir) = self.dir.get() {
            dir.close();
        }
    }

    pub(crate) fn kind(&self, name: &str) -> Option<StateKind> {
        self.kinds.get(name).copied()
    }

    /// Opens or refreshes the watch `id` of worker `from` over the keys of
    /// the map `name` under `prefix`; returns the batch that answers the
    /// watcher's `digest`. `None` if `name` is not a declared map.
    pub(crate) fn watch_open(
        &self,
        mesh: &Mesh,
        from: WorkerId,
        id: u64,
        name: &str,
        prefix: &[u8],
        digest: &Digest,
    ) -> Option<MapBatch> {
        let maps = self.maps.lock().expect("maps lock");
        let map = maps.get(name)?.map();
        Some(self.watches.open(mesh, from, id, name, prefix, map, digest))
    }

    /// Passes `changed`, what strictly changed this worker's copy of the
    /// map `name`, on to the watches it serves.
    fn notify(&self, mesh: &Arc<Mesh>, name: &str, changed: &Delta) {
        for (to, id, delta) in self.watches.changed(mesh, name, changed) {
            if to == self.me {
                self.watches.deliver(id, to, delta, false);
            } else {
                mesh.send_state(
                    to,
                    StateFrame {
                        name: name.to_string(),
                        message: StateMessage::WatchBatch {
                            id,
                            entries: to_entries(&delta),
                            synced: false,
                        },
                    },
                );
            }
        }
    }

    fn replica_set(&self, mesh: &Mesh, name: &str, key: &[u8]) -> Vec<WorkerId> {
        let domain = format!("{}/state/{name}", mesh.service());
        mesh.place_in(domain.as_bytes(), key, mesh.replica_count())
    }

    /// Adds `workers`, seen in a view or in a set a request names, to the
    /// universe ([`crate::machines::pins`]).
    pub(crate) fn learn(&self, mesh: &Arc<Mesh>, workers: &[WorkerId]) {
        mesh.step_pins(pins::Input::Seen(workers.to_vec()));
    }

    /// The workers a first set is placed among: the universe and `with`,
    /// the members of a set a request names. Registers and holds both
    /// place over it, by the rule [`crate::machines::pins`] states.
    pub(crate) fn pin_base(mesh: &Mesh, with: &[WorkerId]) -> BTreeSet<WorkerId> {
        mesh.pins(|p| p.base(with))
    }

    /// The replica set of register `key` of `name` for this worker's
    /// operations: the set a replica named for it, else the set this
    /// worker's own replica is pinned to, else placement over the universe.
    fn register_set(&self, mesh: &Mesh, name: &str, key: &[u8]) -> Vec<WorkerId> {
        let k = (name.to_string(), key.to_vec());
        if let Some(set) = self.pins.lock().expect("pins lock").get(&k) {
            return set.clone();
        }
        if let Some(r) = self.registers.lock().expect("registers lock").get(&k)
            && !r.register.set().is_empty()
        {
            return r.register.set().to_vec();
        }
        self.agreed_set(mesh, name, key, &[])
    }

    /// The `k` workers placement ranks first for register `key` of `name`
    /// among the universe and `with`, sorted, with
    /// `k = min([workers] replicas, those workers)`.
    fn agreed_set(&self, mesh: &Mesh, name: &str, key: &[u8], with: &[WorkerId]) -> Vec<WorkerId> {
        let members = Self::pin_base(mesh, with);
        let k = mesh.declared_replicas().min(members.len()).max(1);
        let domain = format!("{}/state/{name}", mesh.service());
        let mut set = mesh.place_among(members, domain.as_bytes(), key, k);
        set.sort_unstable();
        set
    }

    /// The members of `set` in the order placement ranks them for register
    /// `key` of `name`: the order in which contending proposers go.
    fn ranking(&self, mesh: &Mesh, name: &str, key: &[u8], set: &[WorkerId]) -> Vec<WorkerId> {
        let domain = format!("{}/state/{name}", mesh.service());
        mesh.place_among(set.iter().copied(), domain.as_bytes(), key, set.len())
    }

    /// The turn of register `k`'s decisions.
    fn turn(&self, k: &(String, Vec<u8>)) -> Arc<tokio::sync::Mutex<()>> {
        self.turns
            .lock()
            .expect("turns lock")
            .entry(k.clone())
            .or_default()
            .clone()
    }

    /// Reads `key` of `name`.
    pub(crate) async fn get(
        &self,
        mesh: &Arc<Mesh>,
        name: &str,
        key: &[u8],
    ) -> Result<Option<Stored>, Failure> {
        match self.kind(name) {
            Some(StateKind::Map) => {
                let replicas = self.replica_set(mesh, name, key);
                if !replicas.contains(&self.me) {
                    self.read_remote(mesh, name, key, &replicas).await;
                }
                let maps = self.maps.lock().expect("maps lock");
                maps.get(name)
                    .and_then(|m| m.get(key))
                    .map(wire::from_cbor::<Stored>)
                    .transpose()
            }
            Some(StateKind::Register) => {
                let value = match self.run(mesh, name, key, RegisterOp::Read).await? {
                    Outcome::Read { value, .. } => value,
                    _ => None,
                };
                slot(value)
            }
            _ => Err(undeclared(name)),
        }
    }

    /// The set this worker's replica of register `key` is pinned to, and
    /// the set its own operations use for it.
    #[cfg(test)]
    pub(crate) fn sets_of(&self, name: &str, key: &[u8]) -> String {
        let k = (name.to_string(), key.to_vec());
        let registers = self.registers.lock().expect("registers lock");
        let replica = registers.get(&k).map(|r| r.register.set().to_vec());
        let used = self.pins.lock().expect("pins lock").get(&k).cloned();
        format!("replica pinned to {replica:?}, operations use {used:?}")
    }

    /// The sets this worker's replicas of a register are pinned to, by key.
    #[cfg(test)]
    pub(crate) fn pinned_keys(&self, name: &str) -> Vec<(Vec<u8>, Vec<WorkerId>)> {
        let registers = self.registers.lock().expect("registers lock");
        (registers.iter())
            .filter(|((n, _), _)| n == name)
            .map(|((_, k), r)| (k.clone(), r.register.set().to_vec()))
            .collect()
    }

    /// A copy of this worker's replica of a register key.
    #[cfg(test)]
    pub(crate) fn replica_of(&self, name: &str, key: &[u8]) -> Option<RegisterReplica<Vec<u8>>> {
        let k = (name.to_string(), key.to_vec());
        let registers = self.registers.lock().expect("registers lock");
        registers.get(&k).map(|r| r.register.clone())
    }

    /// What a register's replica stores, as its reader gets it.
    #[cfg(test)]
    pub(crate) fn value_of(stored: Option<Vec<u8>>) -> Option<noxerve_datatype::Value> {
        let stored = slot(stored).expect("a stored value")?;
        Some(crate::worker::reply_of(stored).expect("a value").value)
    }

    /// Whether this worker's own copy of the map `name` has an entry for
    /// `key`.
    #[cfg(test)]
    pub(crate) fn holds_entry(&self, name: &str, key: &[u8]) -> bool {
        let maps = self.maps.lock().expect("maps lock");
        maps.get(name).is_some_and(|m| m.get(key).is_some())
    }

    /// Writes `value` (or, with `None`, removes) `key` of `name`.
    pub(crate) async fn put(
        &self,
        mesh: &Arc<Mesh>,
        name: &str,
        key: Vec<u8>,
        value: Option<Stored>,
    ) -> Result<(), Failure> {
        match self.kind(name) {
            Some(StateKind::Map) => {
                let message = {
                    let mut maps = self.maps.lock().expect("maps lock");
                    let replica = maps.get_mut(name).ok_or_else(|| undeclared(name))?;
                    match &value {
                        Some(v) => replica.put(key.clone(), wire::to_cbor(v)),
                        None => replica.remove(key.clone()),
                    }
                };
                let MapMessage::Delta(delta) = message else {
                    return Ok(());
                };
                self.notify(mesh, name, &delta);
                let entries = to_entries(&delta);
                for to in self.replica_set(mesh, name, &key) {
                    if to != self.me {
                        mesh.send_state(
                            to,
                            StateFrame {
                                name: name.to_string(),
                                message: StateMessage::MapDelta(entries.clone()),
                            },
                        );
                    }
                }
                Ok(())
            }
            Some(StateKind::Register) => {
                let slot: Slot = value;
                self.run(mesh, name, &key, RegisterOp::Write(wire::to_cbor(&slot)))
                    .await
                    .map(|_| ())
            }
            _ => Err(undeclared(name)),
        }
    }

    /// Writes `new` (or, with `None`, removes) `key` of the register `name`
    /// if it holds `expected` (`None`: nothing, never written or removed).
    /// Returns `Ok(())` if it did, or the value found.
    pub(crate) async fn compare_and_set(
        &self,
        mesh: &Arc<Mesh>,
        name: &str,
        key: &[u8],
        expected: Option<Stored>,
        new: Option<Stored>,
    ) -> Result<Result<(), Option<Stored>>, Failure> {
        if self.kind(name) != Some(StateKind::Register) {
            return Err(match self.kind(name) {
                Some(_) => Failure::new(
                    FailureKind::Invalid,
                    format!("[state.{name}] is not a register; only a register compares and sets"),
                ),
                None => undeclared(name),
            });
        }
        let new = wire::to_cbor::<Slot>(&new);
        // A register never written holds nothing at all; a removed one
        // holds an empty slot. Both are "nothing".
        let mut expect = expected.map(|s| wire::to_cbor::<Slot>(&Some(s)));
        for _ in 0..2 {
            let op = RegisterOp::Cas {
                expected: expect.clone(),
                new: new.clone(),
            };
            match self.run(mesh, name, key, op).await? {
                Outcome::Swapped { .. } => return Ok(Ok(())),
                Outcome::Mismatch { value, .. } => {
                    let found = slot(value.clone())?;
                    if found.is_none() && expect.is_none() && value.is_some() {
                        expect = value;
                        continue;
                    }
                    return Ok(Err(found));
                }
                _ => break,
            }
        }
        Err(Failure::new(
            FailureKind::Failed,
            format!("[state.{name}]: the compare-and-set did not settle"),
        ))
    }

    /// Up to `limit` keys of the map `name` that start with `prefix`, after
    /// `after`, from this worker's copy; and whether more follow.
    pub(crate) fn keys(
        &self,
        name: &str,
        prefix: &[u8],
        after: Option<&[u8]>,
        limit: usize,
    ) -> Result<(Vec<Vec<u8>>, bool), Failure> {
        match self.kind(name) {
            Some(StateKind::Map) => {
                let maps = self.maps.lock().expect("maps lock");
                let map = maps.get(name).ok_or_else(|| undeclared(name))?;
                Ok(map.map().keys(prefix, after, limit))
            }
            Some(_) => Err(Failure::new(
                FailureKind::Invalid,
                format!("[state.{name}] is not a map; only a map lists its keys"),
            )),
            None => Err(undeclared(name)),
        }
    }

    /// Asks the replica set for `key` and merges the first answer.
    async fn read_remote(&self, mesh: &Arc<Mesh>, name: &str, key: &[u8], replicas: &[WorkerId]) {
        for &to in replicas {
            let id = self.next.fetch_add(1, Ordering::Relaxed) + 1;
            let (tx, rx) = oneshot::channel();
            self.reads.lock().expect("reads lock").insert(id, tx);
            mesh.send_state(
                to,
                StateFrame {
                    name: name.to_string(),
                    message: StateMessage::MapGet {
                        id,
                        key: key.to_vec(),
                    },
                },
            );
            let answer = mesh
                .driver
                .within(mesh.driver.deadline(REMOTE_READ), rx)
                .await;
            self.reads.lock().expect("reads lock").remove(&id);
            if let Ok(Ok(entry)) = answer {
                if let Some(entry) = entry {
                    self.merge(mesh, name, &[entry]);
                }
                return;
            }
        }
    }

    /// Merges entries into this worker's copy of the map `name`, and
    /// passes what changed it on to the watches it serves.
    fn merge(&self, mesh: &Arc<Mesh>, name: &str, entries: &[MapEntry]) {
        let changed = {
            let mut maps = self.maps.lock().expect("maps lock");
            let Some(replica) = maps.get_mut(name) else {
                return;
            };
            replica.merge(&from_entries(entries))
        };
        self.notify(mesh, name, &changed);
    }

    /// Runs one register operation on the key's replica set. A set smaller
    /// than the declared replica count, among the workers in view, first
    /// grows ([`growth`]), unless the growth is held up. An operation that replicas send to another set goes on there,
    /// as the same operation: what it stored stays its own.
    async fn run(
        &self,
        mesh: &Arc<Mesh>,
        name: &str,
        key: &[u8],
        operation: RegisterOp,
    ) -> Result<Outcome<Vec<u8>>, Failure> {
        let deadline = mesh.driver.deadline(STATE_DEADLINE);
        let k = (name.to_string(), key.to_vec());
        let client = (self.me, self.incarnation);
        let mut set = self.register_set(mesh, name, key);
        let mut op: Option<Operation<Vec<u8>>> = None;
        // Where a growth under way moves the key, as a replica said.
        let mut moving: Option<Vec<WorkerId>> = None;
        for _ in 0..=MOVES {
            let sent = moving.is_some();
            let to = moving.take().or_else(|| self.growth(mesh, name, key, &set));
            if let Some(to) = to
                && self.grow(mesh, &k, to, sent, deadline).await?
            {
                set = self.register_set(mesh, name, key);
                continue;
            }
            let config = Self::config_of(name, &set)?;
            let epoch = self.fence(mesh, name, key, &config, deadline).await?;
            let ranking = self.ranking(mesh, name, key, &set);
            let (running, out) = if let Some(op) = op.as_mut() {
                let out = op.retarget(config, epoch);
                (op, out)
            } else {
                let op_no = self.next.fetch_add(1, Ordering::Relaxed) + 1;
                let (mut started, out) = match &operation {
                    RegisterOp::Write(v) => {
                        Operation::write(client, config, epoch, op_no, v.clone())
                    }
                    RegisterOp::Read => Operation::read(client, config, epoch, op_no),
                    RegisterOp::Cas { expected, new } => Operation::compare_and_set(
                        client,
                        config,
                        epoch,
                        op_no,
                        expected.clone(),
                        new.clone(),
                    ),
                };
                started.set_ranking(ranking);
                (op.insert(started), out)
            };
            running.set_ranking(self.ranking(mesh, name, key, &set));
            match self.drive(mesh, name, key, running, out, deadline).await? {
                outcome @ (Outcome::Pinned { .. } | Outcome::Moving { .. }) => {
                    if let Outcome::Moving { to } = &outcome {
                        moving = Some(to.clone());
                    }
                    set = self.moved(mesh, &k, outcome, &set);
                }
                Outcome::Conflict => {
                    return Err(Failure::new(
                        FailureKind::Failed,
                        format!(
                            "[state.{name}]: a write, or more than {} compare-and-sets, replaced \
                             the value after this operation first stored its own; it may or may \
                             not have taken effect",
                            register::LINEAGE - 1
                        ),
                    ));
                }
                outcome => {
                    self.completed(&k, &set, running.epoch());
                    return Ok(outcome);
                }
            }
        }
        Err(Failure::new(
            FailureKind::Unavailable,
            format!("the replicas of [state.{name}] name different replica sets for the key"),
        ))
    }

    /// The quorum configuration of `set`.
    fn config_of(name: &str, set: &[WorkerId]) -> Result<register::Config, Failure> {
        register::Config::majority(set.iter().copied()).map_err(|e| {
            Failure::new(
                FailureKind::Unavailable,
                format!("no replicas of [state.{name}]: {e}"),
            )
        })
    }

    /// The set a growth of `set`, the key's set, moves to: `set` and, up to
    /// `min([workers] replicas, workers in view and in set)` workers, those
    /// in view that placement ranks first for the key. `None` if `set` is
    /// that large already.
    fn growth(
        &self,
        mesh: &Mesh,
        name: &str,
        key: &[u8],
        set: &[WorkerId],
    ) -> Option<Vec<WorkerId>> {
        let outside = mesh.pins(|p| p.outside(set));
        let k = mesh.declared_replicas().min(set.len() + outside.len());
        if set.len() >= k {
            return None;
        }
        let domain = format!("{}/state/{name}", mesh.service());
        let mut to = set.to_vec();
        to.extend(mesh.place_among(outside, domain.as_bytes(), key, k - set.len()));
        to.sort_unstable();
        Some(to)
    }

    /// Where an operation or growth that ended in a move goes on: the set
    /// replicas named, or the set grown to, which this worker uses for the
    /// key's operations from now on; or, for a growth under way, the same
    /// set again, where a growth finds it.
    fn moved(
        &self,
        mesh: &Arc<Mesh>,
        k: &RegisterKey,
        outcome: Outcome<Vec<u8>>,
        current: &[WorkerId],
    ) -> Vec<WorkerId> {
        let set = match outcome {
            Outcome::Pinned { set } | Outcome::Grown { set } => set,
            Outcome::Moving { to } => {
                self.learn(mesh, &to);
                current.to_vec()
            }
            _ => current.to_vec(),
        };
        self.learn(mesh, &set);
        self.pins
            .lock()
            .expect("pins lock")
            .insert(k.clone(), set.clone());
        set
    }

    /// Drives `op`, which sent `out`, on its set until it ends, and
    /// raises the largest epoch known for the key to the operation's.
    async fn drive(
        &self,
        mesh: &Arc<Mesh>,
        name: &str,
        key: &[u8],
        op: &mut Operation<Vec<u8>>,
        out: Outgoing<Vec<u8>>,
        deadline: Deadline,
    ) -> Result<Outcome<Vec<u8>>, Failure> {
        let op_no = op.id().op;
        let (tx, mut replies) = mpsc::unbounded_channel();
        self.operations
            .lock()
            .expect("operations lock")
            .insert(op_no, tx.clone());
        let k = (name.to_string(), key.to_vec());
        let send = |set: &[WorkerId], out: Outgoing<Vec<u8>>| {
            self.send_requests(mesh, &k, set, out, &tx);
        };
        send(op.config().replicas(), out);
        let result = loop {
            if let Some(outcome) = op.outcome() {
                break Ok(outcome.clone());
            }
            tokio::select! {
                biased;
                reply = replies.recv() => match reply {
                    Some((from, reply)) => {
                        let out = op.handle(from, reply);
                        send(op.config().replicas(), out);
                    }
                    None => break Err(Failure::new(FailureKind::Unavailable, "stopped")),
                },
                on = mesh.ticks(RESEND_TICKS) => if on {
                    let out = op.tick();
                    send(op.config().replicas(), out);
                } else {
                    break Err(Failure::new(FailureKind::Unavailable, "stopped"));
                },
                () = mesh.driver.until(deadline) => {
                    break Err(Failure::new(
                        FailureKind::Timeout,
                        format!("no majority of the replicas of [state.{name}] answered"),
                    ));
                }
            }
        };
        {
            let mut fences = self.fences.lock().expect("fences lock");
            let known = fences.entry(k).or_default();
            known.1 = known.1.max(op.epoch());
        }
        self.operations
            .lock()
            .expect("operations lock")
            .remove(&op_no);
        result
    }

    /// Sends the requests `out` of an operation on key `k`, each naming the
    /// operation's set as it is when it leaves: a growth installs on the new
    /// set. This worker's own replica answers through `replies`.
    fn send_requests(
        &self,
        mesh: &Arc<Mesh>,
        k: &RegisterKey,
        set: &[WorkerId],
        out: Outgoing<Vec<u8>>,
        replies: &RegisterReplies,
    ) {
        for (to, request) in out {
            if to == self.me {
                let (mesh, replies, k, set) =
                    (mesh.clone(), replies.clone(), k.clone(), set.to_vec());
                mesh.driver.clone().spawn(async move {
                    let this = &mesh.state;
                    if let Some(reply) = this.serve(&mesh, &k.0, &k.1, this.me, &set, request).await
                    {
                        let _ = replies.send((this.me, reply));
                    }
                });
            } else {
                mesh.send_state(
                    to,
                    StateFrame {
                        name: k.0.clone(),
                        message: StateMessage::RegisterRequest {
                            key: k.1.clone(),
                            set: set.to_vec(),
                            request: request_to_wire(request),
                        },
                    },
                );
            }
        }
    }

    /// Serves a request, as [`serve`](Self::serve) does, and gives the frame
    /// to answer with. One that a replica without its state cannot answer
    /// yet, and that only asks, is kept, and answered again as soon as it
    /// can be ([`answer_waiting`](Self::answer_waiting)): whoever asked does
    /// not have to find that out by asking.
    async fn answer(
        &self,
        mesh: &Arc<Mesh>,
        k: &RegisterKey,
        from: WorkerId,
        set: &[WorkerId],
        request: Request<Vec<u8>>,
    ) -> Option<StateFrame> {
        let asks = match &request {
            Request::Recover { .. } => true,
            Request::Freeze { ballot, .. } => *ballot == register::Tag::default(),
            _ => false,
        };
        // Kept before the state is read, so that a recovery that ends in
        // between answers it.
        if asks {
            let mut waiting = self.waiting.lock().expect("waiting lock");
            let of = waiting.entry(k.clone()).or_default();
            of.insert(from, (set.to_vec(), request.clone()));
        }
        let reply = self.serve(mesh, &k.0, &k.1, from, set, request).await?;
        let unknown = matches!(
            reply.answer,
            Answer::Recovering
                | Answer::Record {
                    resolved: false,
                    ..
                }
        );
        if asks && !unknown {
            let mut waiting = self.waiting.lock().expect("waiting lock");
            if let Some(of) = waiting.get_mut(k) {
                of.remove(&from);
                if of.is_empty() {
                    waiting.remove(k);
                }
            }
        }
        Some(StateFrame {
            name: k.0.clone(),
            message: StateMessage::RegisterReply {
                key: k.1.clone(),
                reply: reply_to_wire(reply),
            },
        })
    }

    /// Answers those that asked the replica of `k`, or of every key, for
    /// what it did not know then. Called when that may have changed; a
    /// message that is lost is made up for by the one who asked.
    pub(crate) fn answer_waiting(&self, mesh: &Arc<Mesh>, k: Option<&RegisterKey>) {
        let waiting: Vec<_> = {
            let mut waiting = self.waiting.lock().expect("waiting lock");
            match k {
                Some(k) => waiting.remove_entry(k).into_iter().collect(),
                None => std::mem::take(&mut *waiting).into_iter().collect(),
            }
        };
        for (k, asked) in waiting {
            for (from, (set, request)) in asked {
                let (mesh, k) = (mesh.clone(), k.clone());
                mesh.driver.clone().spawn(async move {
                    let this = &mesh.state;
                    if let Some(reply) = this.answer(&mesh, &k, from, &set, request).await {
                        mesh.send_state(from, reply);
                    }
                });
            }
        }
    }

    /// Serves a request from `from`, which names the replica set `set`, to
    /// this worker's replica of `key` of `name`. The replica decides on a
    /// copy of its state, which [`Replicas::commit`] stores before it puts
    /// it in place; if it cannot be stored, there is no reply, as from a
    /// replica that is down. A replica that lost its state starts to find
    /// out what it held, if it does not already.
    async fn serve(
        &self,
        mesh: &Arc<Mesh>,
        name: &str,
        key: &[u8],
        from: WorkerId,
        set: &[WorkerId],
        request: Request<Vec<u8>>,
    ) -> Option<Reply<Vec<u8>>> {
        self.learn(mesh, set);
        let k = (name.to_string(), key.to_vec());
        // A worker that joined without state answers nothing until it has
        // learned every key's pin; nor does one that lost its state answer
        // for a key that those it has not heard since may know.
        let (catching_up, withheld) = mesh.pins(|p| (p.is_catching_up(), p.withholds(set)));
        if catching_up || (withheld && self.is_unpinned(&k)) {
            return Some(self.stateless(&request, Answer::Recovering));
        }
        // Refused before anything is kept for the key: a request may name
        // any.
        if let Some(refused) = self.refused(mesh, &k, set, &request) {
            self.confirm(mesh, &k, set);
            return Some(refused);
        }
        // A worker outside the key's sets that recovers is recorded with the
        // worker, not with each key.
        if let Request::Recover { id } = &request {
            let of = Recovered {
                worker: from,
                incarnation: id.incarnation,
            };
            let known = self.losses_of([from].iter());
            let known = known.first().is_some_and(|(_, i)| *i >= id.incarnation);
            if !known && !self.record_losses(mesh, &[of]).await {
                return None;
            }
        }
        let turn = self.turn(&k);
        let _turn = turn.lock().await;
        // Only a key's first requests take it, and what they found may have
        // changed meanwhile.
        let _first = match self.is_unpinned(&k) {
            true => {
                let first = self.firsts.read().await;
                if let Some(refused) = self.refused(mesh, &k, set, &request) {
                    return Some(refused);
                }
                Some(first)
            }
            false => None,
        };
        match self.decide(&mesh.driver, &k, from, set, request).await {
            Ok(reply) => {
                if matches!(
                    reply.answer,
                    Answer::Recovering
                        | Answer::Record {
                            resolved: false,
                            ..
                        }
                ) {
                    self.resolve(mesh, &k);
                }
                Some(reply)
            }
            Err(e) => {
                mesh.fault(format!("cannot store register [state.{name}]: {e}"));
                None
            }
        }
    }

    /// A reply that no replica's state stands behind.
    fn stateless(&self, request: &Request<Vec<u8>>, answer: Answer<Vec<u8>>) -> Reply<Vec<u8>> {
        Reply {
            id: request.id(),
            incarnation: self.incarnation,
            recovered: Vec::new(),
            from: Vec::new(),
            answer,
        }
    }

    /// Whether this worker's replica of `k` knows no set of the key.
    fn is_unpinned(&self, k: &RegisterKey) -> bool {
        let registers = self.registers.lock().expect("registers lock");
        registers.get(k).is_none_or(|r| r.register.set().is_empty())
    }

    /// The refusal of a request to a replica of `k` that is not pinned yet:
    /// it accepts only the set that placement gives over its universe and
    /// the set's members, and names that set otherwise. A growth's requests
    /// name sets that the old set chose, and are not refused; nor is a
    /// recovery, which asks what the replica holds, whatever its set.
    fn refused(
        &self,
        mesh: &Mesh,
        k: &RegisterKey,
        set: &[WorkerId],
        request: &Request<Vec<u8>>,
    ) -> Option<Reply<Vec<u8>>> {
        let first_use = matches!(
            request,
            Request::Query { .. } | Request::Prepare { .. } | Request::Store { .. }
        );
        if !first_use || set.is_empty() || !self.is_unpinned(k) {
            return None;
        }
        let agreed = self.agreed_set(mesh, &k.0, &k.1, set);
        if agreed == set {
            return None;
        }
        let mut reply = self.stateless(request, Answer::Pinned { set: agreed });
        let registers = self.registers.lock().expect("registers lock");
        if let Some(r) = registers.get(k) {
            reply.recovered.clone_from(&r.register.durable().recovered);
        }
        Some(reply)
    }

    /// Hands a request to the register replica of key `k` and returns its
    /// reply: the replica decides on a copy of its state, which is stored
    /// before it replaces the state. If it cannot be stored, the replica
    /// keeps its old state and the error is returned instead of the reply.
    /// The caller holds the key's turn.
    async fn decide(
        &self,
        driver: &Driver,
        k: &RegisterKey,
        from: WorkerId,
        set: &[WorkerId],
        request: Request<Vec<u8>>,
    ) -> std::io::Result<Reply<Vec<u8>>> {
        let before = self.key_replicas(k);
        let mut next = before.clone();
        // A replica keeps the recoveries of the workers of its sets, and
        // learns those of a set that is new to it from what its worker
        // knows. Requests that bring none skip this.
        let to: Option<&[WorkerId]> = match &request {
            Request::Freeze { to, .. } | Request::Seal { to, .. } => Some(to),
            Request::Install { .. } | Request::Recover { .. } => Some(&[]),
            _ => next.register.set().is_empty().then_some(&[]),
        };
        if let Some(to) = to {
            let mut of: BTreeSet<WorkerId> = next.register.workers().collect();
            of.extend(set.iter().chain(to));
            for (w, i) in self.losses_of(of.iter()) {
                next.register.record(w, i);
                next.counter.record(w, i);
            }
            next.register.limit_recoveries(|w| of.contains(&w));
            next.counter.limit_recoveries(|w| of.contains(&w));
        }
        let reads = matches!(request, Request::Recover { .. });
        let reply = next.register.handle(from, set, request);
        if reads {
            let of: BTreeSet<WorkerId> = next.register.workers().collect();
            next.register.limit_recoveries(|w| of.contains(&w));
        }
        if next.register != before.register {
            self.put_key(driver, k, next).await?;
        }
        Ok(reply)
    }

    /// The replicas of `k` on this worker, empty ones before the key's first
    /// use. The caller holds the key's turn, if it changes them.
    fn key_replicas(&self, k: &RegisterKey) -> KeyReplicas {
        let registers = self.registers.lock().expect("registers lock");
        registers.get(k).cloned().unwrap_or_else(|| KeyReplicas {
            register: RegisterReplica::new(self.incarnation),
            counter: EpochReplica::new(self.incarnation),
        })
    }

    /// Stores `next` as the replicas of key `k` (with a data directory), then
    /// puts it in place. Returns whether it is in place: if it cannot be
    /// stored, the replicas keep their old state. The caller holds the
    /// key's turn.
    async fn commit(&self, mesh: &Mesh, k: &RegisterKey, next: KeyReplicas) -> bool {
        match self.put_key(&mesh.driver, k, next).await {
            Ok(()) => true,
            Err(e) => {
                mesh.fault(format!("cannot store register [state.{}]: {e}", k.0));
                false
            }
        }
    }

    /// [`Replicas::commit`], without the fault.
    async fn put_key(
        &self,
        driver: &Driver,
        k: &RegisterKey,
        next: KeyReplicas,
    ) -> std::io::Result<()> {
        if let Some(root) = self.dir.get() {
            let file = root.join(hex(k.0.as_bytes())).join(hex(&k.1));
            let bytes = wire::to_cbor(&durable_of(&next));
            driver.block(move || file.write(&bytes)).await??;
        }
        self.note_resolved(k, &next);
        self.registers
            .lock()
            .expect("registers lock")
            .insert(k.clone(), next);
        Ok(())
    }

    /// Serves a request from `from` to this worker's epoch counter replica
    /// of `key` of `name`, and raises the key's register epoch to the
    /// counter's, as [`Replicas::serve`] does. A replica that lost its
    /// state answers nothing until it recovered on the key's set.
    async fn serve_epoch(
        &self,
        mesh: &Arc<Mesh>,
        name: &str,
        key: &[u8],
        from: WorkerId,
        request: epoch::EpochRequest,
    ) -> Option<epoch::EpochReply> {
        let k = (name.to_string(), key.to_vec());
        let unheard = || !mesh.pins(Pins::unheard).is_empty() && self.is_unpinned(&k);
        if self.is_amnesic() || unheard() {
            return Some(EpochReplica::recovering(self.incarnation).handle(from, request));
        }
        let turn = self.turn(&k);
        let _turn = turn.lock().await;
        let before = self.key_replicas(&k);
        let mut next = before.clone();
        let mut reply = next.counter.handle(from, request);
        if next.register.set().is_empty() {
            // It does not know the key's set, which the request does not
            // name: it names every loss its worker knows of.
            reply.recovered = (self.losses().iter())
                .map(|r| (r.worker, r.incarnation))
                .collect();
        }
        if next.counter.is_recovering() {
            self.resolve(mesh, &k);
            return Some(reply);
        }
        if next.counter.durable() == before.counter.durable() {
            return Some(reply);
        }
        raise(&mut next);
        self.commit(mesh, &k, next).await.then_some(reply)
    }

    /// Sends an epoch counter request to replica `to`, or hands it to this
    /// worker's own replica.
    fn send_epoch(
        &self,
        mesh: &Arc<Mesh>,
        name: &str,
        key: &[u8],
        to: WorkerId,
        request: epoch::EpochRequest,
    ) {
        if to == self.me {
            let (mesh, name, key) = (mesh.clone(), name.to_string(), key.to_vec());
            mesh.driver.clone().spawn(async move {
                let this = &mesh.state;
                if let Some(reply) = this.serve_epoch(&mesh, &name, &key, this.me, request).await {
                    this.route_epoch_reply(this.me, reply);
                }
            });
            return;
        }
        mesh.send_state(
            to,
            StateFrame {
                name: name.to_string(),
                message: StateMessage::EpochRequest {
                    key: key.to_vec(),
                    request: epoch_request_to_wire(request),
                },
            },
        );
    }

    fn route_epoch_reply(&self, from: WorkerId, reply: epoch::EpochReply) {
        // A reply to an earlier start of this worker answers nothing that
        // runs now.
        if reply.id.incarnation != self.incarnation {
            return;
        }
        if let Some(tx) = self
            .epoch_ops
            .lock()
            .expect("epoch ops lock")
            .get(&reply.id.op)
        {
            let _ = tx.send((from, reply));
        }
    }

    /// The epoch number an operation on `key` of `name` carries: the
    /// largest this worker knows for the key, after an increment of the
    /// key's counter on `config`'s set if this worker's last operation on
    /// the key completed on a set that neither holds that set nor lies in
    /// it. A growth makes no such change: the grown set holds the old one,
    /// and the value with it.
    async fn fence(
        &self,
        mesh: &Arc<Mesh>,
        name: &str,
        key: &[u8],
        config: &register::Config,
        deadline: Deadline,
    ) -> Result<u64, Failure> {
        let k = (name.to_string(), key.to_vec());
        let set = config.replicas();
        let (last, epoch) = self
            .fences
            .lock()
            .expect("fences lock")
            .get(&k)
            .cloned()
            .unwrap_or_default();
        let nested = last.iter().all(|w| set.contains(w)) || set.iter().all(|w| last.contains(w));
        if nested {
            return Ok(epoch);
        }
        let made = self.increment(mesh, name, key, config, deadline).await?;
        let mut fences = self.fences.lock().expect("fences lock");
        let entry = fences.entry(k).or_default();
        entry.1 = entry.1.max(epoch).max(made.number);
        Ok(entry.1)
    }

    /// Records that an operation on `key` of `name` completed on `set` in
    /// `epoch`.
    fn completed(&self, k: &RegisterKey, set: &[WorkerId], epoch: u64) {
        let mut fences = self.fences.lock().expect("fences lock");
        let entry = fences.entry(k.clone()).or_default();
        entry.0 = set.to_vec();
        entry.1 = entry.1.max(epoch);
    }

    /// Increments the epoch counter of `key` of `name` on `config`'s
    /// replicas.
    async fn increment(
        &self,
        mesh: &Arc<Mesh>,
        name: &str,
        key: &[u8],
        config: &register::Config,
        deadline: Deadline,
    ) -> Result<Epoch, Failure> {
        let _one = self.increments.lock().await;
        let op_no = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        // Rounds contend as the register's do: by placement's ranking.
        let ranking = self.ranking(mesh, name, key, config.replicas());
        let (mut op, out) = EpochClient::new(self.me, self.incarnation, config.clone())
            .with_ranking(ranking)
            .numbered_from(op_no)
            .increment();
        let (tx, mut replies) = mpsc::unbounded_channel();
        self.epoch_ops
            .lock()
            .expect("epoch ops lock")
            .insert(op_no, tx);
        let send = |out: Vec<(WorkerId, epoch::EpochRequest)>| {
            for (to, request) in out {
                self.send_epoch(mesh, name, key, to, request);
            }
        };
        send(out);
        let result = loop {
            if let Some(EpochOutcome::Incremented(e)) = op.outcome() {
                break Ok(e);
            }
            tokio::select! {
                biased;
                reply = replies.recv() => match reply {
                    Some((from, reply)) => send(op.handle(from, reply)),
                    None => break Err(Failure::new(FailureKind::Unavailable, "stopped")),
                },
                on = mesh.ticks(RESEND_TICKS) => if on {
                    send(op.tick());
                } else {
                    break Err(Failure::new(FailureKind::Unavailable, "stopped"));
                },
                () = mesh.driver.until(deadline) => {
                    break Err(Failure::new(
                        FailureKind::Timeout,
                        format!("no majority of the replicas of [state.{name}] answered"),
                    ));
                }
            }
        };
        self.epoch_ops
            .lock()
            .expect("epoch ops lock")
            .remove(&op_no);
        result
    }

    /// Handles a state frame from worker `link` of this service.
    pub(crate) fn receive(
        &self,
        mesh: &Arc<Mesh>,
        link: &Arc<Link>,
        name: String,
        message: StateMessage,
    ) {
        if let StateMessage::RegisterKeys { id, lost } = &message
            && self.kind(&name) != Some(StateKind::Register)
        {
            let object = Object::Register(name);
            return Self::list_undeclared(mesh, link, object, *id, *lost);
        }
        if self.kind(&name).is_none() {
            return;
        }
        let answer = |message: StateMessage| {
            let _ = link.post(&Frame::State(StateFrame {
                name: name.clone(),
                message,
            }));
        };
        match message {
            StateMessage::MapDelta(entries) => {
                self.merge(mesh, &name, &entries);
            }
            StateMessage::MapDigest(digest) => {
                let reply = {
                    let mut maps = self.maps.lock().expect("maps lock");
                    maps.get_mut(&name)
                        .and_then(|m| m.handle(MapMessage::Digest(digest_from_bytes(&digest))))
                };
                if let Some(MapMessage::Repair { delta, digest }) = reply {
                    answer(StateMessage::MapRepair {
                        delta: to_entries(&delta),
                        digest: digest_to_bytes(&digest),
                    });
                }
            }
            StateMessage::MapRepair { delta, digest } => {
                let (reply, changed) = {
                    let mut maps = self.maps.lock().expect("maps lock");
                    match maps.get_mut(&name) {
                        Some(m) => m.receive(MapMessage::Repair {
                            delta: from_entries(&delta),
                            digest: digest_from_bytes(&digest),
                        }),
                        None => return,
                    }
                };
                self.notify(mesh, &name, &changed);
                if let Some(MapMessage::Delta(delta)) = reply {
                    answer(StateMessage::MapDelta(to_entries(&delta)));
                }
            }
            StateMessage::WatchOpen { id, prefix, digest } => {
                if let Some(batch) = self.watch_open(
                    mesh,
                    link.worker,
                    id,
                    &name,
                    &prefix,
                    &digest_from_bytes(&digest),
                ) {
                    answer(StateMessage::WatchBatch {
                        id,
                        entries: to_entries(&batch.delta),
                        synced: true,
                    });
                }
            }
            StateMessage::WatchBatch {
                id,
                entries,
                synced,
            } => {
                self.watches
                    .deliver(id, link.worker, from_entries(&entries), synced);
            }
            StateMessage::WatchClose { id } => {
                self.watches.close(link.worker, id);
            }
            StateMessage::MapGet { id, key } => {
                let entry = {
                    let maps = self.maps.lock().expect("maps lock");
                    maps.get(&name)
                        .and_then(|m| m.map().entry(&key).cloned())
                        .map(|e| entry_to_wire(&key, &e))
                };
                answer(StateMessage::MapGot { id, entry });
            }
            StateMessage::MapGot { id, entry } => {
                if let Some(waiter) = self.reads.lock().expect("reads lock").remove(&id) {
                    let _ = waiter.send(entry);
                }
            }
            StateMessage::RegisterRequest { key, set, request } => {
                let request = request_from_wire(request);
                let to = match &request {
                    Request::Freeze { to, .. } | Request::Seal { to, .. } => to,
                    _ => &set,
                };
                if set.is_empty() || !ascending(&set) || !ascending(to) {
                    return;
                }
                let (mesh, link) = (mesh.clone(), link.clone());
                mesh.driver.clone().spawn(async move {
                    let this = &mesh.state;
                    let (k, from) = ((name, key), link.worker);
                    if let Some(reply) = this.answer(&mesh, &k, from, &set, request).await {
                        let _ = link.post(&Frame::State(reply));
                    }
                });
            }
            StateMessage::EpochRequest { key, request } => {
                let (mesh, link) = (mesh.clone(), link.clone());
                mesh.driver.clone().spawn(async move {
                    let this = &mesh.state;
                    let request = epoch_request_from_wire(request);
                    let from = link.worker;
                    if let Some(reply) = this.serve_epoch(&mesh, &name, &key, from, request).await {
                        let _ = link.post(&Frame::State(StateFrame {
                            name,
                            message: StateMessage::EpochReply {
                                key,
                                reply: epoch_reply_to_wire(reply),
                            },
                        }));
                    }
                });
            }
            StateMessage::EpochReply { reply, .. } => {
                self.route_epoch_reply(link.worker, epoch_reply_from_wire(reply));
            }
            StateMessage::RegisterKeys { id, lost } => {
                // From now on, the first set this worker accepts for a key
                // is placed with the asker in view: a key first used later
                // is one the asker learns of as any other worker does.
                mesh.step_pins(pins::Input::Asked(link.worker));
                let (mesh, link) = (mesh.clone(), link.clone());
                mesh.driver.clone().spawn(async move {
                    let this = &mesh.state;
                    // A replica made from now on knows that the asker lost
                    // its state; one made before is listed.
                    let of = lost.map(|incarnation| Recovered {
                        worker: link.worker,
                        incarnation,
                    });
                    if !this.record_losses(&mesh, of.as_slice()).await {
                        return;
                    }
                    // A first set checked without the asker in view is
                    // listed: its store ends before the pins are read.
                    drop(this.firsts.write().await);
                    let pins = this
                        .registers
                        .lock()
                        .expect("registers lock")
                        .iter()
                        .filter(|((n, _), r)| *n == name && !r.register.set().is_empty())
                        .map(|((_, key), r)| wire::KeyPin {
                            key: key.clone(),
                            set: r.register.set().to_vec(),
                            from: r.register.durable().from.clone(),
                            sealed: (r.register.durable().sealed.as_ref())
                                .map_or_else(Vec::new, |s| s.to.clone()),
                        })
                        .collect();
                    // A worker that lost its state may have held pins it
                    // cannot list. One that joined without state held none.
                    let Listing {
                        universe,
                        view,
                        complete,
                        lost,
                        losses,
                    } = this.listing(&mesh, link.worker);
                    let _ = link.post(&Frame::State(StateFrame {
                        name,
                        message: StateMessage::RegisterKeysAnswer {
                            id,
                            pins,
                            universe,
                            view,
                            complete,
                            lost,
                            losses,
                        },
                    }));
                });
            }
            StateMessage::RegisterKeysAnswer {
                id,
                pins,
                universe,
                view,
                complete,
                lost,
                losses,
            } => {
                let placed = |p: &wire::KeyPin| {
                    !p.set.is_empty()
                        && ascending(&p.set)
                        && ascending(&p.sealed)
                        && ascending(&p.from)
                        && (p.from.is_empty() || precedes(&p.from, &p.set))
                };
                if !pins.iter().all(placed) {
                    return;
                }
                let listed = pins::Input::Listed {
                    id,
                    from: link.worker,
                    object: Object::Register(name),
                    pins: pins
                        .into_iter()
                        .map(|p| {
                            (
                                p.key,
                                pins::PinnedSet {
                                    from: p.from,
                                    sealed: p.sealed,
                                    ..pins::PinnedSet::first(p.set)
                                },
                            )
                        })
                        .collect(),
                    universe,
                    view,
                    complete,
                    lost,
                };
                Self::take_answer(mesh, losses, listed);
            }
            StateMessage::RegisterReply { reply, .. } => {
                if let wire::RegisterAnswer::Record { record, .. } = &reply.answer
                    && !record.is_well_formed()
                {
                    return;
                }
                let reply = reply_from_wire(reply);
                let named = match &reply.answer {
                    Answer::Pinned { set }
                    | Answer::Moving { to: set }
                    | Answer::Sealed { to: set, .. } => set.as_slice(),
                    _ => &[],
                };
                if !ascending(named) || !ascending(&reply.from) {
                    return;
                }
                let id = reply.id;
                // A reply to an earlier start of this worker answers
                // nothing that runs now.
                if id.incarnation != self.incarnation {
                    return;
                }
                if let Some(tx) = self.operations.lock().expect("operations lock").get(&id.op) {
                    let _ = tx.send((link.worker, reply));
                }
            }
        }
    }

    /// The frames that start anti-entropy: one digest per map.
    pub(crate) fn digests(&self) -> Vec<StateFrame> {
        let maps = self.maps.lock().expect("maps lock");
        maps.iter()
            .map(|(name, m)| StateFrame {
                name: name.clone(),
                message: StateMessage::MapDigest(digest_to_bytes(&m.map().digest())),
            })
            .collect()
    }
}

/// `losses`, as the frames and the file name them.
fn named_losses(losses: &BTreeMap<WorkerId, Incarnation>) -> Vec<Recovered> {
    let of = |(&worker, &incarnation)| Recovered {
        worker,
        incarnation,
    };
    losses.iter().map(of).collect()
}

/// The slot that a register value holds: `None` for a register never
/// written.
fn slot(value: Option<Vec<u8>>) -> Result<Slot, Failure> {
    match value {
        Some(bytes) => wire::from_cbor::<Slot>(&bytes),
        None => Ok(None),
    }
}

/// The bytes that `text` names in hex, as [`hex`] writes them.
fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(text.get(i..i + 2)?, 16).ok())
        .collect()
}

fn undeclared(name: &str) -> Failure {
    Failure::new(
        FailureKind::NotFound,
        format!("no map or register [state.{name}] in the manifest"),
    )
}

fn entry_to_wire(key: &[u8], e: &Entry) -> MapEntry {
    MapEntry {
        key: key.to_vec(),
        counter: e.tag.counter,
        writer: e.tag.writer,
        incarnation: e.tag.incarnation,
        value: e.value.clone(),
    }
}

pub(crate) fn to_entries(delta: &Delta) -> Vec<MapEntry> {
    delta.entries().map(|(k, e)| entry_to_wire(k, e)).collect()
}

pub(crate) fn from_entries(entries: &[MapEntry]) -> Delta {
    let mut delta = Delta::default();
    for e in entries {
        delta.insert(
            e.key.clone(),
            Entry {
                tag: Tag {
                    counter: e.counter,
                    writer: e.writer,
                    incarnation: e.incarnation,
                },
                value: e.value.clone(),
            },
        );
    }
    delta
}

pub(crate) fn digest_to_bytes(d: &Digest) -> Vec<u8> {
    d.buckets().iter().flat_map(|b| b.to_be_bytes()).collect()
}

fn digest_from_bytes(bytes: &[u8]) -> Digest {
    if bytes.len() != BUCKETS * 16 {
        return Digest::from_buckets(Vec::new());
    }
    Digest::from_buckets(
        bytes
            .as_chunks::<16>()
            .0
            .iter()
            .map(|c| u128::from_be_bytes(*c))
            .collect(),
    )
}

fn id_to_wire(id: RequestId) -> RegisterId {
    RegisterId {
        incarnation: id.incarnation,
        op: id.op,
        attempt: id.attempt,
    }
}

fn id_from_wire(id: RegisterId) -> RequestId {
    RequestId {
        incarnation: id.incarnation,
        op: id.op,
        attempt: id.attempt,
    }
}

/// Whether a set is as every frame carries one: each worker once, in order.
fn ascending(set: &[WorkerId]) -> bool {
    set.is_sorted_by(|a, b| a < b)
}

fn tag_to_wire(t: register::Tag) -> RegisterTag {
    RegisterTag {
        epoch: t.stamp.epoch,
        sequence: t.stamp.sequence,
        writer: t.writer,
        incarnation: t.incarnation,
        op: t.op,
    }
}

fn tag_from_wire(t: RegisterTag) -> register::Tag {
    register::Tag {
        stamp: Stamp {
            epoch: t.epoch,
            sequence: t.sequence,
        },
        writer: t.writer,
        incarnation: t.incarnation,
        op: t.op,
    }
}

fn request_to_wire(r: Request<Vec<u8>>) -> RegisterRequest {
    let lineage = |l: Vec<register::Tag>| l.into_iter().map(tag_to_wire).collect();
    match r {
        Request::Query { id, epoch } => RegisterRequest::Query {
            id: id_to_wire(id),
            epoch,
        },
        Request::Recover { id } => RegisterRequest::Recover { id: id_to_wire(id) },
        Request::Prepare { id, epoch, ballot } => RegisterRequest::Prepare {
            id: id_to_wire(id),
            epoch,
            ballot: tag_to_wire(ballot),
        },
        Request::Store {
            id,
            epoch,
            tag,
            value,
            lineage: l,
        } => RegisterRequest::Store {
            id: id_to_wire(id),
            epoch,
            tag: tag_to_wire(tag),
            value,
            lineage: lineage(l),
        },
        Request::Freeze {
            id,
            epoch,
            ballot,
            to,
        } => RegisterRequest::Freeze {
            id: id_to_wire(id),
            epoch,
            ballot: tag_to_wire(ballot),
            to,
        },
        Request::Seal {
            id,
            epoch,
            ballot,
            to,
            tag,
            value,
            lineage: l,
        } => RegisterRequest::Seal {
            id: id_to_wire(id),
            epoch,
            ballot: tag_to_wire(ballot),
            to,
            tag: tag_to_wire(tag),
            value,
            lineage: lineage(l),
        },
        Request::Install {
            id,
            epoch,
            tag,
            value,
            lineage: l,
            adopted,
            from,
        } => RegisterRequest::Install {
            id: id_to_wire(id),
            epoch,
            tag: tag_to_wire(tag),
            value,
            lineage: lineage(l),
            adopted,
            from,
        },
    }
}

fn request_from_wire(r: RegisterRequest) -> Request<Vec<u8>> {
    let lineage = |l: Vec<RegisterTag>| l.into_iter().map(tag_from_wire).collect();
    match r {
        RegisterRequest::Query { id, epoch } => Request::Query {
            id: id_from_wire(id),
            epoch,
        },
        RegisterRequest::Recover { id } => Request::Recover {
            id: id_from_wire(id),
        },
        RegisterRequest::Prepare { id, epoch, ballot } => Request::Prepare {
            id: id_from_wire(id),
            epoch,
            ballot: tag_from_wire(ballot),
        },
        RegisterRequest::Store {
            id,
            epoch,
            tag,
            value,
            lineage: l,
        } => Request::Store {
            id: id_from_wire(id),
            epoch,
            tag: tag_from_wire(tag),
            value,
            lineage: lineage(l),
        },
        RegisterRequest::Freeze {
            id,
            epoch,
            ballot,
            to,
        } => Request::Freeze {
            id: id_from_wire(id),
            epoch,
            ballot: tag_from_wire(ballot),
            to,
        },
        RegisterRequest::Seal {
            id,
            epoch,
            ballot,
            to,
            tag,
            value,
            lineage: l,
        } => Request::Seal {
            id: id_from_wire(id),
            epoch,
            ballot: tag_from_wire(ballot),
            to,
            tag: tag_from_wire(tag),
            value,
            lineage: lineage(l),
        },
        RegisterRequest::Install {
            id,
            epoch,
            tag,
            value,
            lineage: l,
            adopted,
            from,
        } => Request::Install {
            id: id_from_wire(id),
            epoch,
            tag: tag_from_wire(tag),
            value,
            lineage: lineage(l),
            adopted,
            from,
        },
    }
}

fn recovered_to_wire(recovered: &[(WorkerId, Incarnation)]) -> Vec<Recovered> {
    recovered
        .iter()
        .map(|&(worker, incarnation)| Recovered {
            worker,
            incarnation,
        })
        .collect()
}

fn reply_to_wire(r: Reply<Vec<u8>>) -> RegisterReply {
    let lineage = |l: Vec<register::Tag>| l.into_iter().map(tag_to_wire).collect();
    RegisterReply {
        id: id_to_wire(r.id),
        incarnation: r.incarnation,
        recovered: recovered_to_wire(&r.recovered),
        from: r.from,
        answer: match r.answer {
            Answer::Query {
                tag,
                value,
                lineage: l,
                adopted,
                promised,
            } => RegisterAnswer::Query {
                tag: tag_to_wire(tag),
                value,
                lineage: lineage(l),
                adopted,
                promised: tag_to_wire(promised),
            },
            Answer::Record { resolved, state } => RegisterAnswer::Record {
                unresolved: !resolved,
                record: Box::new((*state).into()),
            },
            Answer::Promise {
                tag,
                value,
                lineage: l,
                adopted,
            } => RegisterAnswer::Promise {
                tag: tag_to_wire(tag),
                value,
                lineage: lineage(l),
                adopted,
            },
            Answer::Rejected { above } => RegisterAnswer::Rejected {
                above: tag_to_wire(above),
            },
            Answer::Stored => RegisterAnswer::Stored {},
            Answer::Fenced { epoch } => RegisterAnswer::Fenced { epoch },
            Answer::Pinned { set } => RegisterAnswer::Pinned { set },
            Answer::Recovering => RegisterAnswer::Recovering {},
            Answer::Moving { to } => RegisterAnswer::Moving { to },
            Answer::Sealed {
                ballot,
                promised,
                to,
                tag,
                value,
                lineage: l,
                adopted,
            } => RegisterAnswer::Sealed {
                ballot: tag_to_wire(ballot),
                promised: tag_to_wire(promised),
                to,
                tag: tag_to_wire(tag),
                value,
                lineage: lineage(l),
                adopted,
            },
            Answer::Awaiting => RegisterAnswer::Awaiting {},
        },
    }
}

fn reply_from_wire(r: RegisterReply) -> Reply<Vec<u8>> {
    let lineage = |l: Vec<RegisterTag>| l.into_iter().map(tag_from_wire).collect();
    Reply {
        id: id_from_wire(r.id),
        incarnation: r.incarnation,
        recovered: r
            .recovered
            .iter()
            .map(|r| (r.worker, r.incarnation))
            .collect(),
        from: r.from,
        answer: match r.answer {
            RegisterAnswer::Query {
                tag,
                value,
                lineage: l,
                adopted,
                promised,
            } => Answer::Query {
                tag: tag_from_wire(tag),
                value,
                lineage: lineage(l),
                adopted,
                promised: tag_from_wire(promised),
            },
            RegisterAnswer::Record { unresolved, record } => Answer::Record {
                resolved: !unresolved,
                state: Box::new((*record).into()),
            },
            RegisterAnswer::Promise {
                tag,
                value,
                lineage: l,
                adopted,
            } => Answer::Promise {
                tag: tag_from_wire(tag),
                value,
                lineage: lineage(l),
                adopted,
            },
            RegisterAnswer::Rejected { above } => Answer::Rejected {
                above: tag_from_wire(above),
            },
            RegisterAnswer::Stored {} => Answer::Stored,
            RegisterAnswer::Fenced { epoch } => Answer::Fenced { epoch },
            RegisterAnswer::Pinned { set } => Answer::Pinned { set },
            RegisterAnswer::Recovering {} => Answer::Recovering,
            RegisterAnswer::Moving { to } => Answer::Moving { to },
            RegisterAnswer::Sealed {
                ballot,
                promised,
                to,
                tag,
                value,
                lineage: l,
                adopted,
            } => Answer::Sealed {
                ballot: tag_from_wire(ballot),
                promised: tag_from_wire(promised),
                to,
                tag: tag_from_wire(tag),
                value,
                lineage: lineage(l),
                adopted,
            },
            RegisterAnswer::Awaiting {} => Answer::Awaiting,
        },
    }
}

/// A key's replicas as stored.
fn durable_of(r: &KeyReplicas) -> DurableRegister {
    let (d, counter) = (r.register.durable(), r.counter.durable());
    DurableRegister {
        epoch: d.epoch,
        promised: tag_to_wire(d.promised),
        tag: tag_to_wire(d.tag),
        value: d.value.clone(),
        lineage: d.lineage.iter().copied().map(tag_to_wire).collect(),
        adopted: d.adopted,
        set: d.set.clone(),
        recovered: recovered_to_wire(&d.recovered),
        recovering: r.register.is_recovering(),
        rivals: r.register.rivals().to_vec(),
        moving: d.moving.clone(),
        sealed: d.sealed.clone().map(register::Seal::into),
        awaiting: d.awaiting,
        from: d.from.clone(),
        counter: DurableCounter {
            epoch: epoch_to_wire(counter.epoch),
            accepted: epoch_to_wire(counter.accepted),
            adopted: counter.adopted,
            promised: epoch_to_wire(counter.promised),
            recovered: recovered_to_wire(&counter.recovered),
            recovering: r.counter.is_recovering(),
        },
    }
}

/// Raises a key's register epoch to the number of the largest ballot its
/// counter replica accepted: an operation fenced below the counter is
/// refused.
fn raise(replicas: &mut KeyReplicas) {
    let number = replicas.counter.accepted().number;
    replicas.register.raise_epoch(number);
}

fn epoch_to_wire(e: Epoch) -> EpochValue {
    EpochValue {
        number: e.number,
        maker: e.maker,
        incarnation: e.incarnation,
    }
}

fn epoch_from_wire(e: EpochValue) -> Epoch {
    Epoch {
        number: e.number,
        maker: e.maker,
        incarnation: e.incarnation,
    }
}

pub(crate) fn epoch_request_to_wire(r: epoch::EpochRequest) -> wire::EpochRequest {
    use epoch::EpochRequest as R;
    match r {
        R::Query { id } => wire::EpochRequest::Query { id: id_to_wire(id) },
        R::Recover { id } => wire::EpochRequest::Recover { id: id_to_wire(id) },
        R::Prepare { id, ballot } => wire::EpochRequest::Prepare {
            id: id_to_wire(id),
            ballot: epoch_to_wire(ballot),
        },
        R::Store { id, epoch, ballot } => wire::EpochRequest::Store {
            id: id_to_wire(id),
            epoch: epoch_to_wire(epoch),
            ballot: epoch_to_wire(ballot),
        },
    }
}

pub(crate) fn epoch_request_from_wire(r: wire::EpochRequest) -> epoch::EpochRequest {
    use epoch::EpochRequest as R;
    match r {
        wire::EpochRequest::Query { id } => R::Query {
            id: id_from_wire(id),
        },
        wire::EpochRequest::Recover { id } => R::Recover {
            id: id_from_wire(id),
        },
        wire::EpochRequest::Prepare { id, ballot } => R::Prepare {
            id: id_from_wire(id),
            ballot: epoch_from_wire(ballot),
        },
        wire::EpochRequest::Store { id, epoch, ballot } => R::Store {
            id: id_from_wire(id),
            epoch: epoch_from_wire(epoch),
            ballot: epoch_from_wire(ballot),
        },
    }
}

pub(crate) fn epoch_reply_to_wire(r: epoch::EpochReply) -> wire::EpochReply {
    use epoch::EpochAnswer as A;
    wire::EpochReply {
        id: id_to_wire(r.id),
        incarnation: r.incarnation,
        recovered: r
            .recovered
            .iter()
            .map(|&(worker, incarnation)| Recovered {
                worker,
                incarnation,
            })
            .collect(),
        answer: match r.answer {
            A::Query {
                epoch,
                accepted,
                adopted,
                promised,
            } => EpochAnswer::Query {
                epoch: epoch_to_wire(epoch),
                accepted: epoch_to_wire(accepted),
                adopted,
                promised: epoch_to_wire(promised),
            },
            A::Promise {
                epoch,
                accepted,
                adopted,
            } => EpochAnswer::Promise {
                epoch: epoch_to_wire(epoch),
                accepted: epoch_to_wire(accepted),
                adopted,
            },
            A::Rejected { above } => EpochAnswer::Rejected {
                above: epoch_to_wire(above),
            },
            A::Stored => EpochAnswer::Stored {},
            A::Recovering => EpochAnswer::Recovering {},
        },
    }
}

pub(crate) fn epoch_reply_from_wire(r: wire::EpochReply) -> epoch::EpochReply {
    use epoch::EpochAnswer as A;
    epoch::EpochReply {
        id: id_from_wire(r.id),
        incarnation: r.incarnation,
        recovered: r
            .recovered
            .iter()
            .map(|r| (r.worker, r.incarnation))
            .collect(),
        answer: match r.answer {
            EpochAnswer::Query {
                epoch,
                accepted,
                adopted,
                promised,
            } => A::Query {
                epoch: epoch_from_wire(epoch),
                accepted: epoch_from_wire(accepted),
                adopted,
                promised: epoch_from_wire(promised),
            },
            EpochAnswer::Promise {
                epoch,
                accepted,
                adopted,
            } => A::Promise {
                epoch: epoch_from_wire(epoch),
                accepted: epoch_from_wire(accepted),
                adopted,
            },
            EpochAnswer::Rejected { above } => A::Rejected {
                above: epoch_from_wire(above),
            },
            EpochAnswer::Stored {} => A::Stored,
            EpochAnswer::Recovering {} => A::Recovering,
        },
    }
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_failed_store_keeps_the_promise_and_sends_no_reply() {
        use std::path::Path;
        use std::sync::atomic::AtomicBool;

        use crate::storage::{Files, Lock, Storage};

        /// A storage whose writes can be made to fail.
        struct Failing(AtomicBool);

        impl Storage for Failing {
            fn read(&self, path: &Path) -> std::io::Result<Option<Vec<u8>>> {
                Files.read(path)
            }
            fn write(&self, path: &Path, bytes: &[u8]) -> std::io::Result<()> {
                if self.0.load(Ordering::Relaxed) {
                    return Err(std::io::Error::other("disk full"));
                }
                Files.write(path, bytes)
            }
            fn remove(&self, path: &Path) -> std::io::Result<()> {
                Files.remove(path)
            }
            fn rename(&self, from: &Path, to: &Path) -> std::io::Result<()> {
                Files.rename(from, to)
            }
            fn list(&self, path: &Path) -> std::io::Result<Vec<String>> {
                Files.list(path)
            }
            fn lock(&self, path: &Path) -> std::io::Result<Option<Lock>> {
                Files.lock(path)
            }
        }

        let temp = tempfile::tempdir().unwrap();
        let kinds = BTreeMap::from([("r".to_string(), StateKind::Register)]);
        let replicas = Replicas::new(1, 1, kinds);
        let failing = Arc::new(Failing(AtomicBool::new(false)));
        let dir = StoragePath::new(failing.clone(), temp.path());
        replicas.open_dir(&dir, false).unwrap();
        let k = ("r".to_string(), b"key".to_vec());
        let ballot = |sequence| register::Tag {
            stamp: Stamp { epoch: 1, sequence },
            writer: 2,
            ..register::Tag::default()
        };
        let id = RequestId::default();
        let prepare = |sequence| Request::Prepare {
            id,
            epoch: 1,
            ballot: ballot(sequence),
        };
        let driver = Driver::os(Arc::new(noxerve_net::PeerKey::generate().unwrap()));
        let set = [1, 2, 3];
        let promised = replicas
            .decide(&driver, &k, 2, &set, prepare(5))
            .await
            .unwrap();
        assert!(matches!(promised.answer, Answer::Promise { .. }));
        // The next promise cannot be stored: no reply, and the replica
        // keeps the promise it made.
        failing.0.store(true, Ordering::Relaxed);
        assert!(
            replicas
                .decide(&driver, &k, 2, &set, prepare(9))
                .await
                .is_err()
        );
        failing.0.store(false, Ordering::Relaxed);
        let promise = |r: &Replicas| r.registers.lock().unwrap()[&k].register.promised();
        assert_eq!(promise(&replicas), ballot(5));
        // A store below that promise is still refused.
        let store = Request::Store {
            id,
            epoch: 1,
            tag: ballot(3),
            value: Some(vec![7]),
            lineage: vec![ballot(3)],
        };
        let refused = replicas.decide(&driver, &k, 2, &set, store).await.unwrap();
        assert_eq!(refused.answer, Answer::Rejected { above: ballot(5) });
        // And a restart finds the promise on disk.
        let again = Replicas::new(
            1,
            2,
            BTreeMap::from([("r".to_string(), StateKind::Register)]),
        );
        again.open_dir(&dir, false).unwrap();
        assert_eq!(promise(&again), ballot(5));
    }

    /// Once the worker has left, its replicas write nothing: a later start
    /// loads what it wrote last.
    #[tokio::test]
    async fn a_replica_of_a_worker_that_has_left_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let open = |incarnation| {
            let r = Replicas::new(
                1,
                incarnation,
                BTreeMap::from([("r".to_string(), StateKind::Register)]),
            );
            let files = crate::storage::OfStart::new(Arc::new(crate::storage::Files));
            r.open_dir(&StoragePath::new(Arc::new(files), dir.path()), false)
                .unwrap();
            r
        };
        let k = ("r".to_string(), b"key".to_vec());
        let ballot = |sequence| register::Tag {
            stamp: Stamp { epoch: 1, sequence },
            writer: 2,
            ..register::Tag::default()
        };
        let prepare = |sequence| Request::Prepare {
            id: RequestId::default(),
            epoch: 1,
            ballot: ballot(sequence),
        };
        let driver = Driver::os(Arc::new(noxerve_net::PeerKey::generate().unwrap()));
        let replicas = open(1);
        replicas
            .decide(&driver, &k, 2, &[1, 2, 3], prepare(5))
            .await
            .unwrap();
        replicas.close();
        assert!(
            replicas
                .decide(&driver, &k, 2, &[1, 2, 3], prepare(9))
                .await
                .is_err()
        );
        let promised = open(2).registers.lock().unwrap()[&k].register.promised();
        assert_eq!(promised, ballot(5));
    }

    /// A worker that was a member and finds its directory empty lost its
    /// state. A crash after any of the writes of that start leaves a
    /// directory that still says so, or one that is still empty.
    #[test]
    fn a_crash_while_starting_never_hides_a_loss() {
        use std::path::Path;

        use crate::storage::{Files, Lock, Storage};

        /// A storage whose worker crashes after so many writes.
        struct Crashing(AtomicU64);

        impl Storage for Crashing {
            fn read(&self, path: &Path) -> std::io::Result<Option<Vec<u8>>> {
                Files.read(path)
            }
            fn write(&self, path: &Path, bytes: &[u8]) -> std::io::Result<()> {
                let left = self.0.load(Ordering::Relaxed);
                if left == 0 {
                    return Err(std::io::Error::other("crashed"));
                }
                self.0.store(left - 1, Ordering::Relaxed);
                Files.write(path, bytes)
            }
            fn remove(&self, path: &Path) -> std::io::Result<()> {
                Files.remove(path)
            }
            fn rename(&self, from: &Path, to: &Path) -> std::io::Result<()> {
                Files.rename(from, to)
            }
            fn list(&self, path: &Path) -> std::io::Result<Vec<String>> {
                Files.list(path)
            }
            fn lock(&self, path: &Path) -> std::io::Result<Option<Lock>> {
                Files.lock(path)
            }
        }

        for writes in 0..6 {
            let temp = tempfile::tempdir().unwrap();
            let left = Crashing(AtomicU64::new(writes));
            let dir = StoragePath::new(Arc::new(left), temp.path());
            let stopped = Replicas::new(1, 1, BTreeMap::new()).open_dir(&dir, true);
            assert_eq!(stopped.is_err(), writes < 3);
            let again = Replicas::new(1, 2, BTreeMap::new());
            let dir = StoragePath::files(temp.path());
            let fresh = again.open_dir(&dir, false).unwrap();
            assert!(fresh || again.is_amnesic(), "after {writes} writes");
            assert!(again.take_restored().catching_up, "after {writes} writes");
        }
    }

    /// What docs/runbook.md says of an object with two sets: an operation
    /// on such a key fails and says so, and the workers name different
    /// voters of such a hold. Once every worker dropped the files of the
    /// key and the hold, with the whole group stopped, both start again on
    /// one set: the key empty, the hold from epoch 1. Other keys keep their
    /// values.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_object_with_two_sets_starts_again_once_every_worker_dropped_it() {
        use noxerve_datatype::Value;

        const N: usize = 4;
        let dir = tempfile::tempdir().unwrap();
        let mut keys: Vec<noxerve_net::PeerKey> = (0..N)
            .map(|_| noxerve_net::PeerKey::generate().unwrap())
            .collect();
        keys.sort_by_key(|k| crate::serve::worker_id(&k.peer_id()));
        let ids: Vec<WorkerId> = keys
            .iter()
            .map(|k| crate::serve::worker_id(&k.peer_id()))
            .collect();
        let home = |i: usize| dir.path().join(i.to_string());
        let without_next = |i: usize| -> Vec<WorkerId> {
            (0..N)
                .filter(|j| *j != (i + 1) % N)
                .map(|j| ids[j])
                .collect()
        };
        let pem = |i: usize| dir.path().join(format!("{i}.pem"));
        for (i, key) in keys.iter().enumerate() {
            key.save(pem(i)).unwrap();
        }
        let split = ("r".to_string(), b"split".to_vec());
        let whole = ("r".to_string(), b"whole".to_vec());
        for (i, &me) in ids.iter().enumerate() {
            let open = || {
                let kinds = BTreeMap::from([("r".to_string(), StateKind::Register)]);
                let r = Replicas::new(me, 1, kinds);
                r.open_dir(&StoragePath::files(home(i)), false).unwrap();
                r
            };
            // A start after the one that caught up.
            drop(open());
            std::fs::remove_file(home(i).join("registers").join(CATCHING_UP)).unwrap();
            let r = open();
            // Each worker is pinned to the set without the next one, so no
            // set has a majority.
            let set = without_next(i);
            crate::hold::store_voter(&StoragePath::files(home(i)), "h", me, &set, 7);
            let query = Request::Query {
                id: RequestId::default(),
                epoch: 1,
            };
            let driver = Driver::os(Arc::new(noxerve_net::PeerKey::generate().unwrap()));
            r.decide(&driver, &split, me, &set, query).await.unwrap();
        }
        let start = async || {
            let mut workers: Vec<crate::Worker> = Vec::new();
            for i in 0..N {
                let mut b = crate::Worker::builder("org.example.split")
                    .admit_any()
                    .key(noxerve_net::PeerKey::load(pem(i)).unwrap())
                    .data_dir(home(i))
                    .register("r")
                    .hold("h");
                if let Some(first) = workers.first() {
                    b = b.join(first.addrs()[0].clone());
                }
                workers.push(b.start().await.unwrap());
            }
            for w in &workers {
                while w.peers().len() < N {
                    tokio::task::yield_now().await;
                }
            }
            workers
        };
        let workers = start().await;
        let one = Value::Int(1);
        for (i, w) in workers.iter().enumerate() {
            assert_eq!(w.hold("h").unwrap().voters(), Some(without_next(i)));
            let r = w.register("r").unwrap();
            let failure = r
                .compare_and_set(&split.1, None, Some(&one), vec![])
                .await
                .unwrap_err();
            assert_eq!(failure.kind, FailureKind::Unavailable, "{failure:?}");
            assert!(failure.message.contains("name different replica sets"));
        }
        let r = workers[0].register("r").unwrap();
        r.compare_and_set(&whole.1, None, Some(&one), vec![])
            .await
            .unwrap();
        for w in workers {
            w.shutdown().await;
        }
        for i in 0..N {
            let root = home(i).join("registers");
            std::fs::remove_file(root.join(hex(b"r")).join(hex(&split.1))).unwrap();
            let voter = StoragePath::files(home(i)).join("holds").join(hex(b"h"));
            crate::hold::voted_marker(&voter).remove().unwrap();
            voter.remove().unwrap();
        }
        let workers = start().await;
        let token = workers[0].hold("h").unwrap().acquire().await.unwrap();
        assert_eq!(token.epoch, 1);
        for (i, w) in workers.iter().enumerate() {
            let r = w.register("r").unwrap();
            let swap = r
                .compare_and_set(&split.1, None, Some(&one), vec![])
                .await
                .unwrap();
            assert_eq!(matches!(swap, crate::Swap::Done), i == 0, "{swap:?}");
            let swap = r
                .compare_and_set(&whole.1, None, Some(&one), vec![])
                .await
                .unwrap();
            assert!(matches!(swap, crate::Swap::Found(Some(_))), "{swap:?}");
        }
        for w in workers {
            w.shutdown().await;
        }
    }

    /// Operations of one worker that all need a key's set to grow run one
    /// growth at a time: the others wait for the set it gives.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_worker_runs_one_growth_of_a_key_at_a_time() {
        let build = || {
            crate::Worker::builder("org.example.growth")
                .admit_any()
                .register("r")
        };
        let first = build().start().await.unwrap();
        let one = noxerve_datatype::Value::Int(1);
        first
            .register("r")
            .unwrap()
            .compare_and_set(b"k", None, Some(&one), vec![])
            .await
            .unwrap();
        let mut joined = Vec::new();
        for _ in 0..2 {
            let w = build()
                .join(first.addrs()[0].clone())
                .start()
                .await
                .unwrap();
            w.view_complete().await;
            while w.is_catching_up() {
                tokio::task::yield_now().await;
            }
            joined.push(w);
        }
        let second = &joined[0];
        while second.peers().len() < 3 {
            tokio::task::yield_now().await;
        }
        let register = Arc::new(second.register("r").unwrap());
        let writes = (0..8).map(|i| {
            let register = register.clone();
            tokio::spawn(async move {
                let value = noxerve_datatype::Value::Int(i);
                let swap = register.compare_and_set(b"k", None, Some(&value), vec![]);
                swap.await.unwrap();
            })
        });
        for write in writes.collect::<Vec<_>>() {
            write.await.unwrap();
        }
        let k = ("r".to_string(), b"k".to_vec());
        let mesh = first.mesh();
        let held = mesh.state.registers.lock().unwrap()[&k]
            .register
            .durable()
            .clone();
        assert!(
            !held.from.is_empty() && held.set.len() == 3,
            "{:?}",
            held.set
        );
        let most = &second.mesh().state.growing[1];
        assert_eq!(most.load(Ordering::Relaxed), 1);
        for w in joined {
            w.shutdown().await;
        }
        first.shutdown().await;
    }

    #[test]
    fn digests_round_trip() {
        let mut m = MapReplica::new(1, 1);
        m.put(b"a".to_vec(), b"1".to_vec());
        let d = m.map().digest();
        assert_eq!(digest_from_bytes(&digest_to_bytes(&d)), d);
        assert_eq!(digest_from_bytes(&[1, 2]).buckets().len(), 0);
    }

    #[test]
    fn entries_round_trip() {
        let mut m = MapReplica::new(1, 7);
        let MapMessage::Delta(delta) = m.put(b"a".to_vec(), b"1".to_vec()) else {
            panic!("a delta");
        };
        assert_eq!(from_entries(&to_entries(&delta)), delta);
    }
}
