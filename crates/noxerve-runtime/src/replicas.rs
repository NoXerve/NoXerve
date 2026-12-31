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
//!   worker that lost its state (no data directory, and the group knows an
//!   earlier start of it) recovers each register and counter replica from
//!   the others before it answers for it ([`resolve`]).
//!
//! A worker also serves watches of its maps ([`crate::watch`]): after every
//! change to its copy, it passes the entries that strictly changed it on
//! to the watches whose prefix they fall under.

mod answers;
#[cfg(test)]
mod asking_tests;
mod convert;
#[cfg(test)]
mod epoch_set_tests;
#[cfg(test)]
mod fence_tests;
mod grows;
mod growth;
mod handover;
mod listing;
mod nearby;
pub(crate) mod resolve;
#[cfg(test)]
mod two_sets_tests;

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
use crate::mesh::post::{MAP_MOST, REGISTER_MOST, entry_fits};
use crate::mesh::{Link, Mesh, leave};
use crate::storage::StoragePath;
use crate::watch::Watches;
use crate::wire::{
    self, EpochAnswer, EpochValue, Failure, FailureKind, Frame, MapEntry, PinsMessage, Recovered,
    RegisterAnswer, RegisterId, RegisterReply, RegisterRequest, RegisterTag, Slot, StateFrame,
    StateMessage, Stored,
};

use answers::reply_frame;
use convert::*;
pub(crate) use convert::{digest_to_bytes, from_entries, to_entries, wire_size};

/// How often each worker starts anti-entropy for its maps.
pub const ANTI_ENTROPY: Duration = Duration::from_secs(2);

/// The ticks of the pacer a quorum operation (of a register or an epoch
/// counter) waits for replies before it sends its current phase again
/// (300 ms at the pace).
pub const RESEND_TICKS: u64 = 30;

/// The file, among the registers' state, that keeps the universe.
const UNIVERSE: &str = "universe";
/// The store of the workers known, and of those not heard since a loss,
/// as [`Mesh::stores`] names it.
pub(crate) const KNOWN: &str = "the workers known";
/// The store of the workers a catch-up asks.
const ASKED: &str = "the workers a catch-up asks";

/// The file, among the registers' state, that records that this worker
/// lost its state once: replicas it makes recover first.
const LOST: &str = "lost";

/// The file, among the registers' state, that records that this worker
/// started without state and has not caught up yet, with the workers its
/// catch-up asks: those its admissions listed and those it asked, of this
/// start and the earlier ones that did not catch up either.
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
/// completed on (empty before one did), the largest epoch number it knows
/// for the key, and the set its last increment of the key's counter was
/// made on.
type Fence = (Vec<WorkerId>, u64, Vec<WorkerId>);

/// A register key: the object's name and the key.
type RegisterKey = (String, Vec<u8>);

/// What is stored of the lists of other workers that this one keeps.
#[derive(Default)]
struct Kept {
    /// How many workers the universe had.
    seen: usize,
    /// The universe, as stored.
    universe: grows::Grows,
    /// The workers this worker's catch-up asks, as stored.
    asking_stored: grows::Grows,
    /// Those not heard since a loss of state changed since they were stored.
    unheard: bool,
    /// The workers this worker's catch-up asks, as stored.
    asking: BTreeSet<WorkerId>,
    /// How many times the catch-up had begun to wait for a worker when
    /// those it asks were last stored ([`Pins::awaited_since`]).
    awaited: usize,
    /// The last try failed.
    failed: bool,
}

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
    /// Per register key whose replica set changed, the turn of the increment
    /// that fences it: the operations that wait for one share it.
    fencing: Mutex<BTreeMap<RegisterKey, Arc<tokio::sync::Mutex<()>>>>,
    /// This worker lost the state of its counter replicas: each one
    /// recovers before it answers.
    amnesia: AtomicBool,
    /// The questions answered not complete, to answer again.
    pub(crate) kept: listing::Kept,
    /// How this start's catch-up ended: `None` while it runs, `Some(true)`
    /// once it caught up (or if it had none), `Some(false)` if the start
    /// ended first.
    caught_up: tokio::sync::watch::Sender<Option<bool>>,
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
    /// The same, as a digest tree, changed under the lock of `losses`.
    loss_tree: Mutex<noxerve_replication::tree::Tree<pins::Loss>>,
    /// Held while they are written.
    recording: tokio::sync::Mutex<()>,
    /// Where register replicas keep their state, if anywhere.
    dir: OnceLock<StoragePath>,
    /// The `pins` state machine: the universe, the catch-up, and whether
    /// a first set may be chosen.
    restored: Mutex<Restored>,
    /// What of this worker's lists of others is stored. Held while they are
    /// written.
    storing: Mutex<Kept>,
    /// The workers seen on this worker's node ([`nearby`]).
    nearby: Mutex<nearby::Nearby>,
    /// The sets replicas named for register keys, for this worker's
    /// operations.
    pins: Mutex<BTreeMap<RegisterKey, Vec<WorkerId>>>,
    /// Per register key, the turn of its one decision at a time.
    turns: Mutex<BTreeMap<RegisterKey, Arc<tokio::sync::Mutex<()>>>>,
    /// The growths this worker runs, one at a time for a key, and how far
    /// each is.
    growths: Mutex<BTreeMap<RegisterKey, growth::Growing>>,
    /// The register requests a worker that leaves has queued, by peer.
    batches: handover::Batches,
    /// Told each time the view changes, to the waits that end on it.
    pub(crate) viewed: tokio::sync::Notify,
    /// The growths this worker runs now, and the most it ran at a time.
    #[cfg(test)]
    growing: [AtomicU64; 2],
    /// How often an operation of a register sent its phase again.
    #[cfg(test)]
    pub(crate) resent: AtomicU64,
    /// While true, this worker's answers to catch-ups wait, as if its
    /// reads of the pins were slow (tests only).
    #[cfg(test)]
    pub(crate) slow_answers: tokio::sync::watch::Sender<bool>,
    /// The requests that replicas without their state could not answer yet,
    /// by key: the last of each kind of each worker that asked
    /// ([`answers`]).
    waiting: Mutex<BTreeMap<RegisterKey, Asked>>,
    /// The keys that are being resolved now.
    restoring: Mutex<BTreeSet<(String, Vec<u8>)>>,
    /// The register keys that a replica looks for a set of that a request
    /// named ([`Self::confirm`]), each with the set that the last request
    /// named since it began to.
    confirming: Mutex<BTreeMap<RegisterKey, Option<Vec<WorkerId>>>>,
    /// The watches this worker serves and runs.
    pub(crate) watches: Watches,
}

/// The last request of each worker that asked, of each kind, and the set
/// it named.
type Asked = BTreeMap<(WorkerId, answers::Kept), (Vec<WorkerId>, Request<Vec<u8>>)>;

/// What a start found for the `pins` state machine, until it is handed
/// over ([`Replicas::take_restored`]).
#[derive(Default)]
pub(crate) struct Restored {
    pub(crate) universe: Vec<WorkerId>,
    pub(crate) catching_up: bool,
    /// The workers not heard since this one lost its state.
    pub(crate) unheard: Vec<WorkerId>,
    /// The workers that earlier starts, which did not catch up, were
    /// listed or asked.
    pub(crate) asking: Vec<WorkerId>,
    /// The losses of state recorded, each worker's last.
    pub(crate) losses: Vec<pins::Loss>,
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
            fencing: Mutex::new(BTreeMap::new()),
            amnesia: AtomicBool::new(false),
            kept: listing::Kept::default(),
            caught_up: tokio::sync::watch::channel(Some(true)).0,
            firsts: tokio::sync::RwLock::new(()),
            unresolved: Mutex::new(BTreeSet::new()),
            restored_now: tokio::sync::watch::Sender::new(false),
            lost_before: AtomicBool::new(false),
            losses: Mutex::new(BTreeMap::new()),
            loss_tree: Mutex::new(pins::loss_tree_of([])),
            recording: tokio::sync::Mutex::new(()),
            dir: OnceLock::new(),
            restored: Mutex::new(Restored::default()),
            storing: Mutex::default(),
            nearby: Mutex::default(),
            pins: Mutex::new(BTreeMap::new()),
            turns: Mutex::new(BTreeMap::new()),
            waiting: Mutex::default(),
            restoring: Mutex::new(BTreeSet::new()),
            confirming: Mutex::new(BTreeMap::new()),
            growths: Mutex::new(BTreeMap::new()),
            batches: handover::Batches::default(),
            viewed: tokio::sync::Notify::new(),
            #[cfg(test)]
            growing: Default::default(),
            #[cfg(test)]
            resent: AtomicU64::new(0),
            #[cfg(test)]
            slow_answers: tokio::sync::watch::Sender::new(false),
            watches: Watches::default(),
        }
    }

    /// Leaves under `dir` the registers' state of worker `me` after a
    /// start that caught up: an earlier start's, without its mark of
    /// catching up.
    #[cfg(test)]
    pub(crate) fn store_caught_up(dir: &StoragePath, me: WorkerId, kinds: &[&str]) {
        let kinds: BTreeMap<String, StateKind> = (kinds.iter())
            .map(|k| (k.to_string(), StateKind::Register))
            .collect();
        Self::new(me, 1, kinds).open_dir(dir, false).unwrap();
        dir.join("registers").join(CATCHING_UP).remove().unwrap();
    }

    /// Keeps register replicas' state under `dir` from now on, and loads
    /// what an earlier run of this worker stored there. Returns whether
    /// `dir` held no state of a run before. A worker that was a `member`
    /// before this start and finds it so has lost its state, and is marked
    /// as one; whoever starts without state catches up first.
    pub(crate) fn open_dir(&self, dir: &StoragePath, member: bool) -> std::io::Result<bool> {
        let root = dir.join("registers");
        let names = root.open()?;
        let mut fresh = true;
        let mut kept = self.storing.lock().expect("storing lock");
        let (stored, universe) = grows::Grows::open(&root, UNIVERSE, &names)?;
        kept.universe = stored;
        let (stored, asking) = grows::Grows::open(&root, CATCHING_UP, &names)?;
        kept.asking_stored = stored;
        kept.asking = asking.clone().unwrap_or_default();
        drop(kept);
        let lost = root.join(LOST).read()?.is_some();
        if lost {
            self.lost_state();
        }
        let invalid = |f: Failure| std::io::Error::new(std::io::ErrorKind::InvalidData, f.message);
        let catching_up = lost || asking.is_some();
        self.restored.lock().expect("restored lock").asking =
            asking.into_iter().flatten().collect();
        let mut known: Vec<WorkerId> = Vec::new();
        let universe_kept = universe.is_some();
        if let Some(universe) = universe {
            known = universe.into_iter().collect();
            fresh = false;
        }
        if let Some(bytes) = root.join(LOSSES).read()? {
            let losses = wire::from_cbor::<Vec<Recovered>>(&bytes).map_err(invalid)?;
            let mut held = self.losses.lock().expect("losses lock");
            let mut tree = self.loss_tree.lock().expect("loss tree lock");
            for r in losses {
                if let std::collections::btree_map::Entry::Vacant(e) = held.entry(r.worker) {
                    e.insert(r.incarnation);
                    tree.insert((r.worker, r.incarnation));
                }
            }
        }
        let mut restored = self.restored.lock().expect("restored lock");
        if let Some(bytes) = root.join(UNHEARD).read()? {
            restored.unheard = wire::from_cbor(&bytes).map_err(invalid)?;
        }
        restored.universe.clone_from(&known);
        if catching_up {
            restored.catching_up = true;
            self.caught_up.send_replace(None);
        }
        drop(restored);
        self.open_nearby(&root)?;
        let mut registers = self.registers.lock().expect("registers lock");
        for (name, kind) in &self.kinds {
            if *kind != StateKind::Register {
                continue;
            }
            let dir = root.join(hex(name.as_bytes()));
            for file in dir.open()? {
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
                        for set in &d.rivals {
                            r.name(set, &[]);
                        }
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
            self.begin_catch_up();
            let mut kept = self.storing.lock().expect("storing lock");
            kept.asking_stored.write(&root, CATCHING_UP, Vec::new())?;
        }
        // The universe file marks the directory as used from now on, so a
        // later start tells a directory that lost its state from this one.
        let known = self
            .restored
            .lock()
            .expect("restored lock")
            .universe
            .clone();
        let mut kept = self.storing.lock().expect("storing lock");
        if !universe_kept {
            let mut all = known.clone();
            all.push(self.me);
            all.sort_unstable();
            all.dedup();
            kept.universe.write(&root, UNIVERSE, all)?;
        } else if !known.contains(&self.me) {
            kept.universe.add(&root, UNIVERSE, &[self.me])?;
        }
        // The `pins` machine starts from these: what it sees after them is
        // stored as it grows.
        kept.seen = known.len() + usize::from(!known.contains(&self.me));
        drop(kept);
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

    /// This start learned after it opened its data directory that the
    /// group knew this worker from before: it lost its state, and the mark
    /// of the loss tells a later start so.
    pub(crate) fn mark_lost(&self) -> std::io::Result<()> {
        self.lost_state();
        if let Some(root) = self.dir.get() {
            root.join(LOST).write(&[])?;
        }
        Ok(())
    }

    /// Takes this worker into those that lost their state. The mark of the
    /// loss is on disk already, and each start under it does this again.
    fn record_own_loss(&self) {
        let mut losses = self.losses.lock().expect("losses lock");
        let mut tree = self.loss_tree.lock().expect("loss tree lock");
        if let Some(before) = losses.insert(self.me, self.incarnation) {
            tree.remove(&(self.me, before));
        }
        tree.insert((self.me, self.incarnation));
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
    pub(crate) async fn record_losses(&self, mesh: &Arc<Mesh>, of: &[Recovered]) -> bool {
        let _one = self.recording.lock().await;
        let mut next = self.losses.lock().expect("losses lock").clone();
        let mut new = Vec::new();
        let mut gone = Vec::new();
        for r in of {
            let before = next.get(&r.worker).copied();
            if r.incarnation > before.unwrap_or_default() {
                gone.extend(before.map(|b| (r.worker, b)));
                next.insert(r.worker, r.incarnation);
                new.push(pins::Input::Lost(r.worker, r.incarnation));
            }
        }
        if new.is_empty() {
            return true;
        }
        if let Some(root) = self.dir.get() {
            let file = root.join(LOSSES);
            let bytes = wire::to_cbor(&named_losses(&next));
            let stored = mesh.driver.block(move || file.write(&bytes)).await;
            if let Err(e) = stored.map_err(std::io::Error::other).flatten() {
                mesh.fault(format!("cannot store which workers lost their state: {e}"));
                return false;
            }
        }
        let mut losses = self.losses.lock().expect("losses lock");
        let mut tree = self.loss_tree.lock().expect("loss tree lock");
        for loss in &gone {
            tree.remove(loss);
        }
        for lost in &new {
            if let pins::Input::Lost(worker, start) = lost {
                tree.insert((*worker, *start));
            }
        }
        *losses = next;
        drop((losses, tree));
        // What such a worker told this one before its loss is void.
        for lost in new {
            mesh.step_pins(lost);
        }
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

    /// Marks this worker as one that started without state: it learns
    /// every key's pin before its register replicas answer.
    pub(crate) fn started_empty(&self) -> std::io::Result<()> {
        self.begin_catch_up();
        // A list an earlier start stored stays.
        if let Some(root) = self.dir.get()
            && root.join(CATCHING_UP).read()?.is_none()
        {
            let mut kept = self.storing.lock().expect("storing lock");
            kept.asking_stored.write(root, CATCHING_UP, Vec::new())?;
        }
        Ok(())
    }

    /// What this start found in the data directory for the `pins` state
    /// machine: the universe a run before stored, whether this worker
    /// catches up, and whom it has not heard since a loss. Taken once, before the machine's first step.
    pub(crate) fn take_restored(&self) -> Restored {
        let mut restored = std::mem::take(&mut *self.restored.lock().expect("restored lock"));
        let losses = self.losses.lock().expect("losses lock");
        restored.losses = losses.iter().map(|(&w, &i)| (w, i)).collect();
        restored
    }

    /// The digest of the losses this worker recorded.
    pub(crate) fn losses_digest(&self) -> pins::Digest {
        self.loss_tree.lock().expect("loss tree lock").digest()
    }

    /// What this worker's losses hold in the ranges `asked` asks about.
    pub(crate) fn loss_ranges(&self, asked: &pins::Asked) -> pins::Ranges<pins::Loss> {
        pins::ranges_of(&self.loss_tree.lock().expect("loss tree lock"), asked)
    }

    /// Carries out one output of the `pins` state machine.
    pub(crate) fn pins_output(&self, mesh: &Arc<Mesh>, o: pins::Output) {
        match o {
            pins::Output::Store(_) => {
                self.keeps_lists(mesh);
            }
            pins::Output::Ask { id, to, after, all } => self.ask(mesh, (id, to, after, all), false),
            pins::Output::AskWorkers {
                id,
                to,
                universe,
                view,
                losses,
            } => {
                let query = listing::workers_query(id, universe, view, losses);
                mesh.send_question(to, Frame::Pins(query), unsent(mesh, to));
            }
            pins::Output::Learned(listed) => {
                let mesh = mesh.clone();
                mesh.driver.clone().spawn(async move {
                    // One that could not store it catches up in a later
                    // start.
                    if !Replicas::take_listed(&mesh, listed).await {
                        mesh.state.finish(false);
                        return;
                    }
                    mesh.step_pins(pins::Input::Stored);
                    if !mesh.state.finish(true) {
                        // This start ended meanwhile.
                        return;
                    }
                    mesh.state.resolve_all(&mesh);
                    mesh.state.answer_waiting(&mesh, None);
                    for hold in mesh.holds.values() {
                        hold.answer_waiting(&mesh);
                    }
                });
            }
            pins::Output::Told { from, pins } => {
                let mesh = mesh.clone();
                mesh.driver.clone().spawn(async move {
                    if Self::take_told(&mesh, from, pins).await {
                        mesh.step_pins(pins::Input::Took(from));
                        mesh.state.resolve_all(&mesh);
                    }
                });
            }
            pins::Output::Unheard(_) => {
                self.storing.lock().expect("storing lock").unheard = true;
                self.keeps_lists(mesh);
                self.note_restored(mesh);
                // A worker heard since may end what a replica or a voter
                // withheld, and name a hold's set in use.
                self.answer_waiting(mesh, None);
                for hold in mesh.holds.values() {
                    hold.answer_waiting(mesh);
                    hold.heard_again();
                }
            }
            pins::Output::Push(asker) => Self::push(mesh, asker),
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

    /// Whether the universe, and whom this worker has not heard since it lost
    /// its state, are stored as they are, which is tried if they are not.
    /// Until then this worker accepts no first set and tells nobody what it
    /// knows: a later start would go on with fewer workers, and accept a
    /// first set of a key that is on another one.
    ///
    /// They are written under a lock of their own and read there, so that
    /// older ones are never written over newer ones.
    pub(crate) fn keeps_lists(&self, mesh: &Mesh) -> bool {
        let Some(root) = self.dir.get() else {
            return true;
        };
        let mut kept = self.storing.lock().expect("storing lock");
        let grown = kept.seen != mesh.pins(Pins::seen);
        if !grown && !kept.unheard {
            return true;
        }
        let mut store = || {
            if grown {
                let since = kept.seen;
                let (seen, new) = mesh.pins(|p| (p.seen(), p.seen_since(since).to_vec()));
                kept.universe.add(root, UNIVERSE, &new)?;
                kept.seen = seen;
            }
            if kept.unheard {
                self.store_unheard(mesh)?;
                kept.unheard = false;
            }
            Ok::<_, std::io::Error>(())
        };
        let stored = store();
        // A disk that fails is reported once, not with each request.
        let told = std::mem::replace(&mut kept.failed, stored.is_err());
        drop(kept);
        match stored {
            Err(e) => {
                if !told {
                    mesh.fault(format!("cannot store the workers known: {e}"));
                }
                // Tried again on each round of membership until it is.
                mesh.stores.failed(KNOWN, |mesh| {
                    mesh.state.keeps_lists(mesh);
                });
                false
            }
            Ok(()) => {
                mesh.stores.stored(KNOWN);
                true
            }
        }
    }

    /// Stores what worker `from`, not heard since the loss until now, named.
    /// Returns whether all of it is stored.
    async fn take_told(
        mesh: &Arc<Mesh>,
        from: WorkerId,
        pins: BTreeMap<pins::Place, pins::PinnedSet>,
    ) -> bool {
        // Another worker not heard again for the object may know a pin
        // that this worker lost.
        let others = |of: &Object| mesh.pins(|p| p.unheard_for(of).any(|w| w != from));
        let learned = |((object, key), pin): (pins::Place, pins::PinnedSet)| {
            let others = others(&object);
            let Object::Register(name) = object else {
                return None;
            };
            let learned = pins::Learned {
                lost: others || pin.holds(mesh.state.me),
                rivals: pin.rivals.clone(),
                pin,
            };
            Some(((name, key), learned))
        };
        let registers = pins.into_iter().filter_map(learned).collect();
        if !Self::store_pins(mesh, &registers).await {
            return false;
        }
        for hold in mesh.holds.values().filter(|h| h.lost_pin()) {
            if !hold.learned(mesh).await {
                return false;
            }
        }
        true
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

    /// This start catches up, before the `pins` machine's first step.
    fn begin_catch_up(&self) {
        self.restored.lock().expect("restored lock").catching_up = true;
        self.caught_up.send_replace(None);
    }

    /// Whether this start's catch-up has ended without catching up: the
    /// start ended first, or could not store what it learned.
    pub(crate) fn catch_up_ended(&self) -> bool {
        *self.caught_up.borrow() == Some(false)
    }

    /// This start ends: a catch-up that runs is over without catching up.
    pub(crate) fn end_catch_up(&self) {
        self.finish(false);
    }

    /// Ends the catch-up that runs: caught up or not. Only a catch-up that
    /// runs ends, so one that ended stays as it ended. Returns whether it
    /// ended here.
    fn finish(&self, caught: bool) -> bool {
        self.caught_up.send_if_modified(|c| {
            let running = c.is_none();
            if running {
                *c = Some(caught);
            }
            running
        })
    }

    /// Waits until this start's catch-up is over: whether the worker caught
    /// up, or had nothing to catch up on.
    pub(crate) async fn caught_up(&self) -> bool {
        let mut over = self.caught_up.subscribe();
        let caught = over.wait_for(Option::is_some).await;
        caught.is_ok_and(|c| *c == Some(true))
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
            declares: state.declares_pinned(mesh),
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
        let mut kept = this.storing.lock().expect("storing lock");
        if let Some(root) = this.dir.get() {
            let _ = root.join(LOST).remove();
            let _ = kept.asking_stored.remove(root, CATCHING_UP);
        }
        kept.asking.clear();
        drop(kept);
        true
    }

    /// Stores, before the catch-up asks `to`, the workers it began to wait
    /// for since the last such store, `to` among them.
    /// Asks `to` for its pins, once whom a catch-up asks is stored, with
    /// all it asks in the same step. A store that fails holds the question
    /// back, as an answer is held back until the workers known are stored,
    /// and it is asked once the store succeeds, tried again on each round
    /// of membership. `told` says whether the failure was reported.
    fn ask(&self, mesh: &Arc<Mesh>, asked: (u64, WorkerId, Option<pins::Place>, bool), told: bool) {
        let (id, to, after, all) = asked.clone();
        if let Err(e) = self.store_asked(mesh, to) {
            if !told {
                mesh.fault(format!("cannot store the workers this catch-up asks: {e}"));
            }
            mesh.stores.failed(ASKED, |mesh| mesh.stores.stored(ASKED));
            let weak = Arc::downgrade(mesh);
            let again = Box::new(move || {
                if let Some(mesh) = weak.upgrade() {
                    mesh.state.ask(&mesh, asked, true);
                }
            });
            if let Some(again) = mesh.stores.hold_back(ASKED, again) {
                again();
            }
            return;
        }
        // A catch-up asks every worker it hears of (`Mesh::question_link`).
        let query = self.pins_query(mesh, id, after, all);
        #[cfg(test)]
        {
            (mesh.pins_asked.lock().expect("asked lock")).push((crate::sim::order(), to));
            mesh.pins_asks.notify_waiters();
        }
        mesh.send_question(to, Frame::Pins(query), unsent(mesh, to));
    }

    fn store_asked(&self, mesh: &Mesh, to: WorkerId) -> std::io::Result<()> {
        let mut kept = self.storing.lock().expect("storing lock");
        let since = kept.awaited;
        let Some((all, new)) = mesh.pins(|p| {
            let (all, new) = p.awaited_since(since);
            p.is_catching_up().then(|| (all, new.to_vec()))
        }) else {
            return Ok(());
        };
        let new: BTreeSet<WorkerId> = (new.into_iter().chain([to]))
            .filter(|w| !kept.asking.contains(w))
            .collect();
        if !new.is_empty() {
            if let Some(root) = self.dir.get() {
                let new: Vec<WorkerId> = new.iter().copied().collect();
                kept.asking_stored.add(root, CATCHING_UP, &new)?;
            }
            kept.asking.extend(new);
        }
        kept.awaited = all;
        Ok(())
    }

    /// Stores, before the catch-up asks them, `workers` among those it asks:
    /// a later start that has not caught up either asks them too, and waits
    /// for them, also if its own admission lists them no more. Without a
    /// data directory there is no later start that remembers.
    pub(crate) fn store_asking(&self, workers: &[WorkerId]) -> std::io::Result<()> {
        let mut kept = self.storing.lock().expect("storing lock");
        if workers.iter().all(|w| kept.asking.contains(w)) {
            return Ok(());
        }
        let new: Vec<WorkerId> = (workers.iter().copied())
            .filter(|w| !kept.asking.contains(w))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if let Some(root) = self.dir.get() {
            kept.asking_stored.add(root, CATCHING_UP, &new)?;
        }
        kept.asking.extend(new);
        Ok(())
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
                let mut new = known.register.name(&pin.set, &pin.from);
                for set in rivals {
                    new |= known.register.name(set, &[]);
                }
                if new && !this.commit(mesh, k, known).await {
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
                register.name(set, &[]);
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
        // A first set that a replica without its state was told of may have
        // no quorum.
        if let Some(r) = self.registers.lock().expect("registers lock").get(&k)
            && !r.register.set().is_empty()
            && !(r.register.is_recovering() && r.register.durable().from.is_empty())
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
                entry_fits(name, key.len(), MAP_MOST)?;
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

    /// Takes no more writes to maps, its own or others', and gives the maps
    /// that hold entries.
    pub(crate) fn freeze(&self, mesh: &Mesh) -> BTreeSet<String> {
        let maps = self.maps.lock().expect("maps lock");
        mesh.leaving.begin();
        let held = maps.iter().filter(|(_, m)| !m.map().is_empty());
        held.map(|(name, _)| name.clone()).collect()
    }

    /// The entries of the map `name` in every bucket that differs from
    /// `digest`.
    pub(crate) fn lacks(&self, name: &str, digest: &Digest) -> Delta {
        let maps = self.maps.lock().expect("maps lock");
        maps.get(name)
            .map(|m| m.map().delta_since(digest))
            .unwrap_or_default()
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
                let value = value.map(|v| wire::to_cbor(&v));
                entry_fits(
                    name,
                    key.len() + value.as_ref().map_or(0, Vec::len),
                    MAP_MOST,
                )?;
                let message = {
                    let mut maps = self.maps.lock().expect("maps lock");
                    mesh.takes_writes()?;
                    let replica = maps.get_mut(name).ok_or_else(|| undeclared(name))?;
                    match value {
                        Some(v) => replica.put(key.clone(), v),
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
                mesh.takes_writes()?;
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
            // What a worker hands over as it leaves grows no more.
            if mesh.leaving.begun() {
                return;
            }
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
        let value = match &operation {
            RegisterOp::Write(v) | RegisterOp::Cas { new: v, .. } => v.len(),
            RegisterOp::Read => 0,
        };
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
                && self.grow(mesh, &k, to, sent).await?
            {
                set = self.register_set(mesh, name, key);
                continue;
            }
            entry_fits(name, key.len() + value, REGISTER_MOST)?;
            let config = Self::config_of(name, &set)?;
            let epoch = self.fence(mesh, name, key, &config, Some(deadline)).await?;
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
            match self
                .drive(mesh, name, key, running, out, Some(deadline))
                .await?
            {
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
                    self.used_on(mesh, &k, &set, running.grown_from()).await;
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
    /// `min([workers] replicas, workers in view or in set)` workers, those
    /// in view that placement ranks first for the key. `None` if `set` is
    /// that large already.
    fn growth(
        &self,
        mesh: &Mesh,
        name: &str,
        key: &[u8],
        set: &[WorkerId],
    ) -> Option<Vec<WorkerId>> {
        self.growth_of(mesh, name, key, set, false)
    }

    /// As [`growth`](Self::growth), with this worker counted out of `set`
    /// if `leaves`: the growth of a worker that leaves restores the count
    /// without it.
    fn growth_of(
        &self,
        mesh: &Mesh,
        name: &str,
        key: &[u8],
        set: &[WorkerId],
        leaves: bool,
    ) -> Option<Vec<WorkerId>> {
        let outside = mesh.pins(|p| p.outside(set));
        let live = set.len() - usize::from(leaves && set.contains(&self.me));
        let k = mesh.declared_replicas().min(live + outside.len());
        if live >= k {
            return None;
        }
        let domain = format!("{}/state/{name}", mesh.service());
        let mut to = set.to_vec();
        to.extend(mesh.place_among(outside, domain.as_bytes(), key, k - live));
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
    /// raises the largest epoch known for the key to the operation's. With
    /// no `deadline`, it is the handover of a worker that leaves: it asks
    /// every replica but this worker's own, and fails once the view shows
    /// that the others cannot form a majority of the set.
    async fn drive(
        &self,
        mesh: &Arc<Mesh>,
        name: &str,
        key: &[u8],
        op: &mut Operation<Vec<u8>>,
        out: Outgoing<Vec<u8>>,
        deadline: Option<Deadline>,
    ) -> Result<Outcome<Vec<u8>>, Failure> {
        let op_no = op.id().op;
        let (tx, mut replies) = mpsc::unbounded_channel();
        self.operations
            .lock()
            .expect("operations lock")
            .insert(op_no, tx.clone());
        let k = (name.to_string(), key.to_vec());
        let leaves = deadline.is_none();
        let send = |set: &[WorkerId], mut out: Outgoing<Vec<u8>>| {
            if leaves {
                out.retain(|(to, _)| *to != self.me);
            }
            self.send_requests(mesh, &k, set, out, &tx);
        };
        send(op.config().replicas(), out);
        let result = loop {
            if let Some(outcome) = op.outcome() {
                break Ok(outcome.clone());
            }
            let set = op.config().replicas().to_vec();
            let reach = async {
                match deadline {
                    Some(deadline) => mesh.driver.until(deadline).await,
                    None => std::future::pending().await,
                }
            };
            let without_me = async {
                match deadline {
                    Some(_) => std::future::pending().await,
                    None => self.out_of_reach_of(mesh, name, &set, true).await,
                }
            };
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
                    #[cfg(test)]
                    self.resent.fetch_add(1, Ordering::Relaxed);
                    let out = op.tick();
                    send(op.config().replicas(), out);
                } else {
                    break Err(Failure::new(FailureKind::Unavailable, "stopped"));
                },
                () = reach => {
                    break Err(self.unanswered(mesh, name, op));
                }
                failure = without_me => break Err(failure),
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
                    if let Some(reply) = this.answer(&mesh, &k, this.me, &set, request).await {
                        let _ = replies.send((this.me, reply));
                    }
                });
            } else if mesh.leaving.begun() {
                // A worker that leaves hands its keys over in batches.
                self.batch(mesh, to, k, set, request_to_wire(request));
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

    /// Serves a request from `from`, which names the replica set `set`, to
    /// this worker's replica of `key` of `name`, which can answer it
    /// ([`answer`](Self::answer) says when it cannot). The replica decides
    /// on a copy of its state, which [`Replicas::commit`] stores before it
    /// puts it in place; if it cannot be stored, there is no reply, as from
    /// a replica that is down. A replica that lost its state starts to find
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
        let k = (name.to_string(), key.to_vec());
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
                // Its set may be one that too few replicas took.
                if matches!(reply.answer, Answer::Pinned { .. }) {
                    self.confirm(mesh, &k, set);
                }
                // Not for a recovery that reads it: two that cannot tell
                // their set would make each other look for ever.
                if matches!(reply.answer, Answer::Recovering) {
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
    /// the set's members, and names that set otherwise, or says that it
    /// recovers while it cannot store its universe. A member of the set that
    /// grows checks that set in the same way: its promise and its seal count
    /// for a quorum that says the key is on it. A growth's other requests
    /// name a set that the old one chose, and are not refused; nor is a
    /// recovery, which asks what the replica holds, whatever its set.
    fn refused(
        &self,
        mesh: &Mesh,
        k: &RegisterKey,
        set: &[WorkerId],
        request: &Request<Vec<u8>>,
    ) -> Option<Reply<Vec<u8>>> {
        let votes = match request {
            Request::Query { .. } | Request::Prepare { .. } | Request::Store { .. } => true,
            Request::Freeze { .. } | Request::Seal { .. } => set.contains(&self.me),
            _ => false,
        };
        if !votes || set.is_empty() || !self.is_unpinned(k) {
            return None;
        }
        if !self.keeps_lists(mesh) {
            return Some(self.stateless(request, Answer::Recovering));
        }
        let used = (self.fences.lock().expect("fences lock").get(k)).map(|f| f.0.clone());
        let agreed = crate::machines::pins::Pins::first_granted(used, || {
            self.agreed_set(mesh, &k.0, &k.1, set)
        });
        let agreed = agreed.set();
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
        let reply = reply.expect("a notice is not served here");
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
    /// state answers nothing until it recovered on the key's set. `set`
    /// is the set the request names, which only chooses the losses that a
    /// replica that does not know the key's set names.
    pub(crate) async fn serve_epoch(
        &self,
        mesh: &Arc<Mesh>,
        name: &str,
        key: &[u8],
        set: &[WorkerId],
        from: WorkerId,
        request: epoch::EpochRequest,
    ) -> Option<epoch::EpochReply> {
        let k = (name.to_string(), key.to_vec());
        let object = Object::Register(k.0.clone());
        let unheard = || mesh.pins(|p| p.unheard_for(&object).next().is_some());
        let unheard = || unheard() && self.is_unpinned(&k);
        if self.is_amnesic() || unheard() {
            return Some(EpochReplica::recovering(self.incarnation).handle(from, request));
        }
        let turn = self.turn(&k);
        let _turn = turn.lock().await;
        let before = self.key_replicas(&k);
        let mut next = before.clone();
        let mut reply = next.counter.handle(from, request);
        if next.register.set().is_empty() {
            // It does not know the key's set: it names the losses of the
            // members of the set the operation asks, as a quorum of that
            // set counts their answers alone. It takes the set for
            // nothing else.
            reply.recovered = self.losses_of(set.iter());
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
        set: &[WorkerId],
        to: WorkerId,
        request: epoch::EpochRequest,
    ) {
        if to == self.me {
            let (mesh, name, key, set) =
                (mesh.clone(), name.to_string(), key.to_vec(), set.to_vec());
            mesh.driver.clone().spawn(async move {
                let this = &mesh.state;
                let me = this.me;
                if let Some(reply) = this
                    .serve_epoch(&mesh, &name, &key, &set, me, request)
                    .await
                {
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
                    set: set.to_vec(),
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
    /// and the value with it. The increment ends at the `deadline` of a
    /// program's operation, or else once the view shows that the set
    /// cannot answer ([`Self::out_of_reach`]).
    async fn fence(
        &self,
        mesh: &Arc<Mesh>,
        name: &str,
        key: &[u8],
        config: &register::Config,
        deadline: Option<Deadline>,
    ) -> Result<u64, Failure> {
        let k = (name.to_string(), key.to_vec());
        let increment = self.increment(mesh, name, key, config, deadline);
        self.fence_by(k, config.replicas().to_vec(), increment)
            .await
    }

    /// As [`fence`](Self::fence), with the increment to run if one is
    /// needed. The operations that wait for an increment of one key take
    /// turns, and one that finds it made when its turn comes makes none.
    async fn fence_by(
        &self,
        k: RegisterKey,
        set: Vec<WorkerId>,
        increment: impl Future<Output = Result<Epoch, Failure>>,
    ) -> Result<u64, Failure> {
        if let Some(epoch) = self.fenced(&k, &set) {
            return Ok(epoch);
        }
        let turn = {
            let mut fencing = self.fencing.lock().expect("fencing lock");
            fencing.entry(k.clone()).or_default().clone()
        };
        let _turn = turn.lock().await;
        // Another operation may have made the increment meanwhile.
        if let Some(epoch) = self.fenced(&k, &set) {
            return Ok(epoch);
        }
        let result = increment.await.map(|made| {
            let mut fences = self.fences.lock().expect("fences lock");
            let entry = fences.entry(k.clone()).or_default();
            entry.1 = entry.1.max(made.number);
            entry.2 = set;
            entry.1
        });
        self.fencing.lock().expect("fencing lock").remove(&k);
        result
    }

    /// The epoch number for operations on `k`, if `set` holds the set of
    /// this worker's last completed operation on it or lies in it, or the
    /// last increment of its counter was made on `set`.
    fn fenced(&self, k: &RegisterKey, set: &[WorkerId]) -> Option<u64> {
        let fences = self.fences.lock().expect("fences lock");
        let Some((last, epoch, raised)) = fences.get(k) else {
            return Some(0);
        };
        let nested = last.iter().all(|w| set.contains(w)) || set.iter().all(|w| last.contains(w));
        (nested || raised == set).then_some(*epoch)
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
    /// replicas, until the `deadline`, if one is given, or else until the
    /// view shows that too few of them are up to answer.
    async fn increment(
        &self,
        mesh: &Arc<Mesh>,
        name: &str,
        key: &[u8],
        config: &register::Config,
        deadline: Option<Deadline>,
    ) -> Result<Epoch, Failure> {
        let op_no = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let (mut op, out) = EpochClient::new(self.me, self.incarnation, config.clone())
            .numbered_from(op_no)
            .increment();
        let (tx, mut replies) = mpsc::unbounded_channel();
        self.epoch_ops
            .lock()
            .expect("epoch ops lock")
            .insert(op_no, tx);
        let send = |out: Vec<(WorkerId, epoch::EpochRequest)>| {
            for (to, request) in out {
                self.send_epoch(mesh, name, key, config.replicas(), to, request);
            }
        };
        send(out);
        // The replicas that answered, for what the program is told if too
        // few do.
        let mut answered = BTreeSet::new();
        let result = loop {
            if let Some(EpochOutcome::Incremented(e)) = op.outcome() {
                break Ok(e);
            }
            tokio::select! {
                biased;
                reply = replies.recv() => match reply {
                    Some((from, reply)) => {
                        answered.insert(from);
                        send(op.handle(from, reply))
                    }
                    None => break Err(Failure::new(FailureKind::Unavailable, "stopped")),
                },
                on = mesh.ticks(RESEND_TICKS) => if on {
                    send(op.tick());
                } else {
                    break Err(Failure::new(FailureKind::Unavailable, "stopped"));
                },
                failure = async {
                    match deadline {
                        Some(deadline) => {
                            mesh.driver.until(deadline).await;
                            self.no_majority(mesh, name, config.replicas(), &answered)
                        }
                        None => self.out_of_reach(mesh, name, config.replicas()).await,
                    }
                } => break Err(failure),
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
        // A worker that leaves waits for an answer also from one that does
        // not declare the map.
        let hands_over = matches!(message, StateMessage::MapHandOver { .. });
        if self.kind(&name).is_none() && !hands_over {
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
                match reply {
                    Some(MapMessage::Repair { delta, digest }) => answer(StateMessage::MapRepair {
                        delta: to_entries(&delta),
                        digest: digest_to_bytes(&digest),
                    }),
                    _ => mesh.oversized.holds_map(&name, link.worker),
                }
            }
            StateMessage::MapRepair { delta, digest } => {
                let (reply, changed) = {
                    let mut maps = self.maps.lock().expect("maps lock");
                    if mesh.leaving.begun() {
                        return;
                    }
                    match maps.get_mut(&name) {
                        Some(m) => m.receive(MapMessage::Repair {
                            delta: from_entries(&delta),
                            digest: digest_from_bytes(&digest),
                        }),
                        None => return,
                    }
                };
                self.notify(mesh, &name, &changed);
                match reply {
                    Some(MapMessage::Delta(delta)) => {
                        answer(StateMessage::MapDelta(to_entries(&delta)));
                    }
                    _ => mesh.oversized.holds_map(&name, link.worker),
                }
            }
            StateMessage::MapHandOver { id } => {
                let digest = {
                    let maps = self.maps.lock().expect("maps lock");
                    let digest = maps.get(&name).map(|m| m.map().digest());
                    digest.filter(|_| !mesh.leaving.begun())
                };
                // Passed by a later start, it is gone, and its worker has
                // not left: its links close, unanswered.
                if digest.is_none() && mesh.is_passed() {
                    return;
                }
                answer(match digest {
                    Some(digest) => StateMessage::MapHeld {
                        id,
                        digest: digest_to_bytes(&digest),
                    },
                    None => StateMessage::MapLeaving { id },
                });
            }
            StateMessage::MapHeld { id, digest } => {
                leave::held(mesh, link, &name, id, &digest_from_bytes(&digest));
            }
            StateMessage::MapLeaving { id } => leave::leaves(mesh, link, id),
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
                        let _ = link.post(&Frame::State(reply_frame(&k, reply)));
                    }
                });
            }
            StateMessage::EpochRequest { key, request, set } => {
                let (mesh, link) = (mesh.clone(), link.clone());
                mesh.driver.clone().spawn(async move {
                    let this = &mesh.state;
                    let request = epoch_request_from_wire(request);
                    let from = link.worker;
                    let served = this.serve_epoch(&mesh, &name, &key, &set, from, request);
                    if let Some(reply) = served.await {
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
            StateMessage::RegisterRequests(batch) => {
                self.answer_batch(mesh, link, name, batch);
            }
            StateMessage::RegisterReplies(replies) => {
                for answered in replies {
                    self.take_reply(link, answered.reply);
                }
            }
            StateMessage::RegisterReply { reply, .. } => self.take_reply(link, reply),
        }
    }

    /// Hands a replica's reply to the operation that it answers.
    fn take_reply(&self, link: &Link, reply: wire::RegisterReply) {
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
        // A reply to an earlier start of this worker answers nothing that
        // runs now.
        if id.incarnation != self.incarnation {
            return;
        }
        if let Some(tx) = self.operations.lock().expect("operations lock").get(&id.op) {
            let _ = tx.send((link.worker, reply));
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

/// Tells the catch-up that its question to `to` was not sent: it asks
/// again once a link to `to` opens or the view changes. A link that
/// opened while the question looked for a way is that event, come before.
pub(crate) fn unsent(mesh: &Arc<Mesh>, to: WorkerId) -> crate::mesh::post::Failed {
    let mesh = mesh.clone();
    Box::new(move || {
        mesh.step_pins(pins::Input::Unsent(to));
        if mesh.serving_link(to).is_some() {
            mesh.step_pins(pins::Input::Linked(to));
        }
    })
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;

    /// A catch-up that the end of its start ended stays ended, also if it
    /// would have caught up afterwards.
    #[tokio::test]
    async fn a_catch_up_that_ended_stays_ended() {
        let replicas = Replicas::new(1, 1, BTreeMap::new());
        assert!(replicas.caught_up().await);
        replicas.lost_state();
        replicas.started_empty().unwrap();
        assert!(!replicas.catch_up_ended());
        replicas.end_catch_up();
        assert!(!replicas.finish(true));
        assert!(replicas.catch_up_ended());
        assert!(!replicas.caught_up().await);
        assert!(replicas.is_amnesic());
    }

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
