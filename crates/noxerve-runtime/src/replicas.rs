//! Declared state, replicated across the service's workers with
//! `noxerve-replication`.
//!
//! Each key of a state object has a **replica set**: the `k` workers that
//! placement ranks first for it in the current view, with
//! `k = min([workers] replicas, workers in the view)`.
//!
//! * `map`: every worker keeps a copy of each declared map. A write is
//!   applied locally at once and its delta goes to the key's replica set.
//!   A worker outside the replica set reads from the replica set, falling
//!   back to its own copy. Every [`ANTI_ENTROPY`], each worker exchanges
//!   digests with one random worker and both repair what differs, so every
//!   copy converges, also after lost deltas or a new worker.
//! * `register`: each key is an ABD register held by its replica set. Reads,
//!   writes and compare-and-sets are operations of the quorum client, sent
//!   to the replicas, repeated with `resend` every [`RESEND`], and failed
//!   with `timeout` at [`STATE_DEADLINE`]. A worker with a data directory
//!   keeps each register replica's state there, written before every reply
//!   that follows from a change.
//!
//! A worker also serves watches of its maps ([`crate::watch`]): after every
//! change to its copy, it passes the entries that strictly changed it on
//! to the watches whose prefix they fall under.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use noxerve_pkg::StateKind;
use noxerve_placement::WorkerId;
use noxerve_replication::Stamp;
use noxerve_replication::hlc::Timestamp;
use noxerve_replication::map::{BUCKETS, Delta, Digest, Entry, MapMessage, MapReplica, Tag};
use noxerve_replication::register::{
    self, Operation, Outcome, RegisterReplica, Reply, Request, RequestId,
};
use noxerve_replication::watch::MapBatch;
use tokio::sync::{mpsc, oneshot};

use crate::lease::hex;
use crate::mesh::{Link, Mesh};
use crate::watch::Watches;
use crate::wire::{
    self, Failure, FailureKind, Frame, MapEntry, RegisterId, RegisterReply, RegisterRequest,
    RegisterTag, Slot, StateFrame, StateMessage, Stored,
};

/// How often each worker starts anti-entropy for its maps.
pub const ANTI_ENTROPY: Duration = Duration::from_secs(2);

/// How long a register operation waits for replies before it sends its
/// current phase again.
pub const RESEND: Duration = Duration::from_millis(300);

/// How long a state operation may take.
pub const STATE_DEADLINE: Duration = Duration::from_secs(5);

/// How long a read from another replica may take before the local copy
/// answers.
const REMOTE_READ: Duration = Duration::from_secs(1);

type RegisterReplies = mpsc::UnboundedSender<(WorkerId, Reply<Vec<u8>>)>;

/// The register replicas this worker holds, by object name and key.
type Registers = HashMap<(String, Vec<u8>), RegisterReplica<Vec<u8>>>;

/// The replicas of one worker. See the module documentation.
pub(crate) struct Replicas {
    me: WorkerId,
    /// This start's boot, drawn at random: with the operation's number, it
    /// keeps the tags of this worker's register writes apart from those of
    /// its earlier starts.
    boot: u64,
    kinds: BTreeMap<String, StateKind>,
    maps: Mutex<BTreeMap<String, MapReplica>>,
    registers: Mutex<Registers>,
    operations: Mutex<HashMap<u64, RegisterReplies>>,
    reads: Mutex<HashMap<u64, oneshot::Sender<Option<MapEntry>>>>,
    next: AtomicU64,
    epoch: AtomicU64,
    /// Where register replicas keep their state, if anywhere.
    dir: OnceLock<PathBuf>,
    /// The watches this worker serves and runs.
    pub(crate) watches: Watches,
}

/// A register operation, as the runtime library runs it.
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
}

impl Replicas {
    pub(crate) fn new(me: WorkerId, kinds: BTreeMap<String, StateKind>) -> Self {
        let maps = kinds
            .iter()
            .filter(|(_, k)| **k == StateKind::Map)
            .map(|(name, _)| (name.clone(), MapReplica::new(me)))
            .collect();
        Replicas {
            me,
            boot: crate::mesh::random_u64(),
            kinds,
            maps: Mutex::new(maps),
            registers: Mutex::new(HashMap::new()),
            operations: Mutex::new(HashMap::new()),
            reads: Mutex::new(HashMap::new()),
            next: AtomicU64::new(0),
            epoch: AtomicU64::new(0),
            dir: OnceLock::new(),
            watches: Watches::default(),
        }
    }

    /// Keeps register replicas' state under `dir` from now on, and loads
    /// what an earlier run of this worker stored there.
    pub(crate) fn open_dir(&self, dir: &Path) -> std::io::Result<()> {
        let root = dir.join("registers");
        let mut registers = self.registers.lock().expect("registers lock");
        for (name, kind) in &self.kinds {
            if *kind != StateKind::Register {
                continue;
            }
            let Ok(entries) = std::fs::read_dir(root.join(hex(name.as_bytes()))) else {
                continue;
            };
            for entry in entries {
                let entry = entry?;
                let file = entry.file_name();
                let Some(key) = file.to_str().and_then(unhex) else {
                    continue;
                };
                let bytes = std::fs::read(entry.path())?;
                let d: DurableRegister = wire::from_cbor(&bytes)
                    .map_err(|f| std::io::Error::new(std::io::ErrorKind::InvalidData, f.message))?;
                registers.insert(
                    (name.clone(), key),
                    RegisterReplica::from_parts(
                        d.epoch,
                        tag_from_wire(d.promised),
                        tag_from_wire(d.tag),
                        d.value,
                    ),
                );
            }
        }
        let _ = self.dir.set(root);
        Ok(())
    }

    /// The kind of the object declared as `name`.
    pub(crate) fn kind(&self, name: &str) -> Option<StateKind> {
        self.kinds.get(name).copied()
    }

    /// Opens or refreshes the watch `id` of worker `from` over the keys of
    /// the map `name` under `prefix`; returns the batch that answers the
    /// watcher's `digest`. `None` if `name` is not a declared map.
    pub(crate) fn watch_open(
        &self,
        from: WorkerId,
        id: u64,
        name: &str,
        prefix: &[u8],
        digest: &Digest,
    ) -> Option<MapBatch> {
        let maps = self.maps.lock().expect("maps lock");
        let map = maps.get(name)?.map();
        Some(self.watches.open(from, id, name, prefix, map, digest))
    }

    /// Passes `changed`, what strictly changed this worker's copy of the
    /// map `name`, on to the watches it serves.
    fn notify(&self, mesh: &Arc<Mesh>, name: &str, changed: &Delta) {
        for (to, id, delta) in self.watches.changed(name, changed) {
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
                        Some(v) => replica.put(key.clone(), wire::to_cbor(v), now_ms()),
                        None => replica.remove(key.clone(), now_ms()),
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
            let answer = tokio::time::timeout(REMOTE_READ, rx).await;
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

    /// Runs one register operation.
    async fn run(
        &self,
        mesh: &Arc<Mesh>,
        name: &str,
        key: &[u8],
        operation: RegisterOp,
    ) -> Result<Outcome<Vec<u8>>, Failure> {
        let config =
            register::Config::majority(self.replica_set(mesh, name, key)).map_err(|e| {
                Failure::new(
                    FailureKind::Unavailable,
                    format!("no replicas of [state.{name}]: {e}"),
                )
            })?;
        let epoch = mesh.epoch().max(self.epoch.load(Ordering::Relaxed));
        let op_no = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let client = (self.me, self.boot);
        let (mut op, out) = match operation {
            RegisterOp::Write(v) => Operation::write(client, config, epoch, op_no, v),
            RegisterOp::Read => Operation::read(client, config, epoch, op_no),
            RegisterOp::Cas { expected, new } => {
                Operation::compare_and_set(client, config, epoch, op_no, expected, new)
            }
        };
        let (tx, mut replies) = mpsc::unbounded_channel();
        self.operations
            .lock()
            .expect("operations lock")
            .insert(op_no, tx.clone());
        let send = |out: Vec<(WorkerId, Request<Vec<u8>>)>| {
            for (to, request) in out {
                if to == self.me {
                    if let Some(reply) = self.handle_request(mesh, name, key, request) {
                        let _ = tx.send((self.me, reply));
                    }
                } else {
                    mesh.send_state(
                        to,
                        StateFrame {
                            name: name.to_string(),
                            message: StateMessage::RegisterRequest {
                                key: key.to_vec(),
                                request: request_to_wire(request),
                            },
                        },
                    );
                }
            }
        };
        send(out);
        let deadline = Instant::now() + STATE_DEADLINE;
        let result = loop {
            match op.outcome() {
                Some(Outcome::Conflict) => {
                    break Err(Failure::new(
                        FailureKind::Failed,
                        format!(
                            "[state.{name}]: another write or compare-and-set came first; \
                             this one may or may not have taken effect"
                        ),
                    ));
                }
                Some(outcome) => break Ok(outcome.clone()),
                None => {}
            }
            tokio::select! {
                reply = replies.recv() => match reply {
                    Some((from, reply)) => send(op.handle(from, reply)),
                    None => break Err(Failure::new(FailureKind::Unavailable, "stopped")),
                },
                () = tokio::time::sleep(RESEND) => send(op.resend()),
                () = tokio::time::sleep_until(deadline.into()) => {
                    break Err(Failure::new(
                        FailureKind::Timeout,
                        format!("no majority of the replicas of [state.{name}] answered"),
                    ));
                }
            }
        };
        self.epoch.fetch_max(op.epoch(), Ordering::Relaxed);
        self.operations
            .lock()
            .expect("operations lock")
            .remove(&op_no);
        result
    }

    /// Handles a request to this worker's replica of `key` of `name`. With a
    /// data directory, a change is stored before the reply is returned; if
    /// it cannot be, there is no reply, as from a replica that is down.
    fn handle_request(
        &self,
        mesh: &Mesh,
        name: &str,
        key: &[u8],
        request: Request<Vec<u8>>,
    ) -> Option<Reply<Vec<u8>>> {
        let mut registers = self.registers.lock().expect("registers lock");
        let replica = registers
            .entry((name.to_string(), key.to_vec()))
            .or_default();
        let before = (replica.epoch(), replica.promised(), replica.tag());
        let reply = replica.handle(request);
        let Some(root) = self.dir.get() else {
            return Some(reply);
        };
        if before == (replica.epoch(), replica.promised(), replica.tag()) {
            return Some(reply);
        }
        let durable = DurableRegister {
            epoch: replica.epoch(),
            promised: tag_to_wire(replica.promised()),
            tag: tag_to_wire(replica.tag()),
            value: replica.value().cloned(),
        };
        let path = root.join(hex(name.as_bytes())).join(hex(key));
        match crate::lease::write_atomic(&path, &wire::to_cbor(&durable)) {
            Ok(()) => Some(reply),
            Err(e) => {
                // Forget the change, so that memory never runs ahead of
                // the disk.
                registers.remove(&(name.to_string(), key.to_vec()));
                drop(registers);
                mesh.fault(format!("cannot store register [state.{name}]: {e}"));
                None
            }
        }
    }

    /// Handles a state frame from worker `link` of this service.
    pub(crate) fn receive(
        &self,
        mesh: &Arc<Mesh>,
        link: &Arc<Link>,
        name: String,
        message: StateMessage,
    ) {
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
                if let Some(batch) =
                    self.watch_open(link.worker, id, &name, &prefix, &digest_from_bytes(&digest))
                {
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
            StateMessage::RegisterRequest { key, request } => {
                if let Some(reply) =
                    self.handle_request(mesh, &name, &key, request_from_wire(request))
                {
                    answer(StateMessage::RegisterReply {
                        key,
                        reply: reply_to_wire(reply),
                    });
                }
            }
            StateMessage::RegisterReply { reply, .. } => {
                let reply = reply_from_wire(reply);
                let id = match &reply {
                    Reply::Query { id, .. }
                    | Reply::Promise { id, .. }
                    | Reply::Rejected { id, .. }
                    | Reply::Stored { id }
                    | Reply::Fenced { id, .. } => *id,
                };
                // A reply to an earlier start of this worker answers
                // nothing that runs now.
                if id.boot != self.boot {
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

/// Milliseconds since the Unix epoch: the physical part of map tags.
fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn entry_to_wire(key: &[u8], e: &Entry) -> MapEntry {
    MapEntry {
        key: key.to_vec(),
        physical: e.tag.time.physical,
        logical: e.tag.time.logical,
        writer: e.tag.writer,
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
                    time: Timestamp {
                        physical: e.physical,
                        logical: e.logical,
                    },
                    writer: e.writer,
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
        boot: id.boot,
        op: id.op,
        attempt: id.attempt,
    }
}

fn id_from_wire(id: RegisterId) -> RequestId {
    RequestId {
        boot: id.boot,
        op: id.op,
        attempt: id.attempt,
    }
}

fn tag_to_wire(t: register::Tag) -> RegisterTag {
    RegisterTag {
        epoch: t.stamp.epoch,
        sequence: t.stamp.sequence,
        writer: t.writer,
        boot: t.boot,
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
        boot: t.boot,
        op: t.op,
    }
}

fn request_to_wire(r: Request<Vec<u8>>) -> RegisterRequest {
    match r {
        Request::Query { id, epoch } => RegisterRequest::Query {
            id: id_to_wire(id),
            epoch,
        },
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
        } => RegisterRequest::Store {
            id: id_to_wire(id),
            epoch,
            tag: tag_to_wire(tag),
            value,
        },
    }
}

fn request_from_wire(r: RegisterRequest) -> Request<Vec<u8>> {
    match r {
        RegisterRequest::Query { id, epoch } => Request::Query {
            id: id_from_wire(id),
            epoch,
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
        } => Request::Store {
            id: id_from_wire(id),
            epoch,
            tag: tag_from_wire(tag),
            value,
        },
    }
}

fn reply_to_wire(r: Reply<Vec<u8>>) -> RegisterReply {
    match r {
        Reply::Query {
            id,
            tag,
            value,
            promised,
        } => RegisterReply::Query {
            id: id_to_wire(id),
            tag: tag_to_wire(tag),
            value,
            promised: tag_to_wire(promised),
        },
        Reply::Promise { id, tag, value } => RegisterReply::Promise {
            id: id_to_wire(id),
            tag: tag_to_wire(tag),
            value,
        },
        Reply::Rejected { id, above } => RegisterReply::Rejected {
            id: id_to_wire(id),
            above: tag_to_wire(above),
        },
        Reply::Stored { id } => RegisterReply::Stored { id: id_to_wire(id) },
        Reply::Fenced { id, epoch } => RegisterReply::Fenced {
            id: id_to_wire(id),
            epoch,
        },
    }
}

fn reply_from_wire(r: RegisterReply) -> Reply<Vec<u8>> {
    match r {
        RegisterReply::Query {
            id,
            tag,
            value,
            promised,
        } => Reply::Query {
            id: id_from_wire(id),
            tag: tag_from_wire(tag),
            value,
            promised: tag_from_wire(promised),
        },
        RegisterReply::Promise { id, tag, value } => Reply::Promise {
            id: id_from_wire(id),
            tag: tag_from_wire(tag),
            value,
        },
        RegisterReply::Rejected { id, above } => Reply::Rejected {
            id: id_from_wire(id),
            above: tag_from_wire(above),
        },
        RegisterReply::Stored { id } => Reply::Stored {
            id: id_from_wire(id),
        },
        RegisterReply::Fenced { id, epoch } => Reply::Fenced {
            id: id_from_wire(id),
            epoch,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digests_round_trip() {
        let mut m = MapReplica::new(1);
        m.put(b"a".to_vec(), b"1".to_vec(), 5);
        let d = m.map().digest();
        assert_eq!(digest_from_bytes(&digest_to_bytes(&d)), d);
        assert_eq!(digest_from_bytes(&[1, 2]).buckets().len(), 0);
    }

    #[test]
    fn entries_round_trip() {
        let mut m = MapReplica::new(1);
        let MapMessage::Delta(delta) = m.put(b"a".to_vec(), b"1".to_vec(), 5) else {
            panic!("a delta");
        };
        assert_eq!(from_entries(&to_entries(&delta)), delta);
    }
}
