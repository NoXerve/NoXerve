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
//! * `register`: each key is an ABD register held by its replica set. Reads
//!   and writes are operations of the quorum client, sent to the replicas,
//!   repeated with `resend` every [`RESEND`], and failed with `timeout` at
//!   [`STATE_DEADLINE`].

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use noxerve_pkg::StateKind;
use noxerve_placement::WorkerId;
use noxerve_replication::Stamp;
use noxerve_replication::hlc::Timestamp;
use noxerve_replication::map::{BUCKETS, Delta, Digest, Entry, MapMessage, MapReplica, Tag};
use noxerve_replication::register::{
    self, Operation, Outcome, RegisterReplica, Reply, Request, RequestId,
};
use tokio::sync::{mpsc, oneshot};

use crate::mesh::{Link, Mesh};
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
    kinds: BTreeMap<String, StateKind>,
    maps: Mutex<BTreeMap<String, MapReplica>>,
    registers: Mutex<Registers>,
    operations: Mutex<HashMap<u64, RegisterReplies>>,
    reads: Mutex<HashMap<u64, oneshot::Sender<Option<MapEntry>>>>,
    next: AtomicU64,
    epoch: AtomicU64,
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
            kinds,
            maps: Mutex::new(maps),
            registers: Mutex::new(HashMap::new()),
            operations: Mutex::new(HashMap::new()),
            reads: Mutex::new(HashMap::new()),
            next: AtomicU64::new(0),
            epoch: AtomicU64::new(0),
        }
    }

    /// The kind of the object declared as `name`.
    pub(crate) fn kind(&self, name: &str) -> Option<StateKind> {
        self.kinds.get(name).copied()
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
                let value = self.run(mesh, name, key, None).await?;
                Ok(match value {
                    Some(bytes) => wire::from_cbor::<Slot>(&bytes)?,
                    None => None,
                })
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
                self.run(mesh, name, &key, Some(wire::to_cbor(&slot)))
                    .await
                    .map(|_| ())
            }
            _ => Err(undeclared(name)),
        }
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
                    self.merge(name, &[entry]);
                }
                return;
            }
        }
    }

    fn merge(&self, name: &str, entries: &[MapEntry]) -> Option<MapMessage> {
        let mut maps = self.maps.lock().expect("maps lock");
        let replica = maps.get_mut(name)?;
        replica.handle(MapMessage::Delta(from_entries(entries)))
    }

    /// Runs one register operation: a read, or with `write` a write.
    async fn run(
        &self,
        mesh: &Arc<Mesh>,
        name: &str,
        key: &[u8],
        write: Option<Vec<u8>>,
    ) -> Result<Option<Vec<u8>>, Failure> {
        let config =
            register::Config::majority(self.replica_set(mesh, name, key)).map_err(|e| {
                Failure::new(
                    FailureKind::Unavailable,
                    format!("no replicas of [state.{name}]: {e}"),
                )
            })?;
        let epoch = mesh.epoch().max(self.epoch.load(Ordering::Relaxed));
        let op_no = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let (mut op, out) = match write {
            Some(v) => Operation::write(self.me, config, epoch, op_no, v),
            None => Operation::read(self.me, config, epoch, op_no),
        };
        let (tx, mut replies) = mpsc::unbounded_channel();
        self.operations
            .lock()
            .expect("operations lock")
            .insert(op_no, tx.clone());
        let send = |out: Vec<(WorkerId, Request<Vec<u8>>)>| {
            for (to, request) in out {
                if to == self.me {
                    let reply = self.handle_request(name, key, request);
                    let _ = tx.send((self.me, reply));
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
            if let Some(outcome) = op.outcome() {
                break Ok(match outcome {
                    Outcome::Read { value, .. } => value.clone(),
                    Outcome::Written { .. } => None,
                });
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

    fn handle_request(&self, name: &str, key: &[u8], request: Request<Vec<u8>>) -> Reply<Vec<u8>> {
        self.registers
            .lock()
            .expect("registers lock")
            .entry((name.to_string(), key.to_vec()))
            .or_default()
            .handle(request)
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
        let _ = mesh;
        match message {
            StateMessage::MapDelta(entries) => {
                self.merge(&name, &entries);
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
                let reply = {
                    let mut maps = self.maps.lock().expect("maps lock");
                    maps.get_mut(&name).and_then(|m| {
                        m.handle(MapMessage::Repair {
                            delta: from_entries(&delta),
                            digest: digest_from_bytes(&digest),
                        })
                    })
                };
                if let Some(MapMessage::Delta(delta)) = reply {
                    answer(StateMessage::MapDelta(to_entries(&delta)));
                }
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
                let reply = self.handle_request(&name, &key, request_from_wire(request));
                answer(StateMessage::RegisterReply {
                    key,
                    reply: reply_to_wire(reply),
                });
            }
            StateMessage::RegisterReply { reply, .. } => {
                let reply = reply_from_wire(reply);
                let op = match &reply {
                    Reply::Query { id, .. } | Reply::Stored { id } | Reply::Fenced { id, .. } => {
                        id.op
                    }
                };
                if let Some(tx) = self.operations.lock().expect("operations lock").get(&op) {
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

fn to_entries(delta: &Delta) -> Vec<MapEntry> {
    delta.entries().map(|(k, e)| entry_to_wire(k, e)).collect()
}

fn from_entries(entries: &[MapEntry]) -> Delta {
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

fn digest_to_bytes(d: &Digest) -> Vec<u8> {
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
        op: id.op,
        attempt: id.attempt,
    }
}

fn id_from_wire(id: RegisterId) -> RequestId {
    RequestId {
        op: id.op,
        attempt: id.attempt,
    }
}

fn tag_to_wire(t: register::Tag) -> RegisterTag {
    RegisterTag {
        epoch: t.stamp.epoch,
        sequence: t.stamp.sequence,
        writer: t.writer,
    }
}

fn tag_from_wire(t: RegisterTag) -> register::Tag {
    register::Tag {
        stamp: Stamp {
            epoch: t.epoch,
            sequence: t.sequence,
        },
        writer: t.writer,
    }
}

fn request_to_wire(r: Request<Vec<u8>>) -> RegisterRequest {
    match r {
        Request::Query { id, epoch } => RegisterRequest::Query {
            id: id_to_wire(id),
            epoch,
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
        Reply::Query { id, tag, value } => RegisterReply::Query {
            id: id_to_wire(id),
            tag: tag_to_wire(tag),
            value,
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
        RegisterReply::Query { id, tag, value } => Reply::Query {
            id: id_from_wire(id),
            tag: tag_from_wire(tag),
            value,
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
