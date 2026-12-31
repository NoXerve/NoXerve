//! Watches of a declared `map`: a stream of the changes to the keys under
//! a prefix, opened with [`Store::watch`](crate::Store::watch).
//!
//! A watch is a read-only replica of that part of the map, kept on the
//! watcher's worker. The runtime library picks the replica that serves it
//! (the watcher's own worker if it is in the replica set of the prefix,
//! else the first live worker of that set) and moves it to the next one
//! when membership suspects that replica, it leaves the view, its link
//! closes, or it leaves resyncs unanswered ([`Follow`]). Every
//! [`RESYNC`], the watcher sends the digest of its copy to the serving
//! replica, which answers with the entries of the buckets that differ;
//! between those, the replica passes on every entry that strictly changes
//! its own copy. So batches may be lost, repeated or reordered: the
//! watcher merges them into its copy and reports only what changed it.
//!
//! The cursor is the watcher's copy itself ([`Cursor`]): any replica can
//! serve it, so a watch resumes from another replica, or after a restart
//! of the program that kept the cursor, without loss.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use noxerve_membership::Status;
use noxerve_placement::WorkerId;
use noxerve_replication::map::{Delta, Digest, Map};
use noxerve_replication::watch::{
    self as replication, Follow, FollowConfig, MapBatch, MapChange, MapWatch, Peer,
};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use crate::mesh::{Mesh, post};
use crate::replicas::{digest_to_bytes, from_entries, to_entries};
use crate::wire::{self, Failure, FailureKind, MapEntry, StateFrame, StateMessage, Stored};
use crate::worker::{Reply, reply_of};

/// The pace of a watcher's loop: it sends its digest to the replica that
/// serves it once per tick. It paces only: a watcher leaves a replica
/// after resyncs without an answer, counted, and avoids it until the
/// replica's own heartbeat advanced ([`FollowConfig`]).
pub const RESYNC: Duration = Duration::from_secs(1);

/// A replica drops a watch whose watcher has not refreshed it for this
/// many of the replica's own membership rounds, or at once when the
/// watcher leaves the view or is suspected.
const SERVED_ROUNDS: u64 = 10;

/// A change a watch reports.
#[derive(Clone, Debug)]
pub enum Change {
    /// The key holds this value now: it was absent, removed, or held an
    /// older value. Callables in it come back by name.
    Put {
        /// The key.
        key: Vec<u8>,
        /// Its value.
        value: Reply,
    },
    /// The key held a value, and was removed.
    Removed {
        /// The key.
        key: Vec<u8>,
    },
}

/// What [`Watch::next`] returns: the changes since the previous batch.
#[derive(Clone, Debug)]
pub struct Batch {
    /// The changes, in key order. Each key appears at most once, with its
    /// latest value: intermediate values may have been coalesced away.
    pub changes: Vec<Change>,
    /// Whether the watch is synced: it now holds everything the replica
    /// that serves it held of the watched keys when it answered. Only
    /// marked when it was not already, so a synced batch may hold no
    /// change.
    pub synced: bool,
}

/// Where a watch resumes: the watched map and prefix, and the watcher's
/// copy of the entries under it, removals included. Any replica of the map
/// can serve it. Opaque to the program, which may store it
/// ([`to_bytes`](Self::to_bytes)) and resume a watch with it, on this
/// worker or another.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cursor {
    name: String,
    prefix: Vec<u8>,
    view: Map,
}

/// The encoding of a [`Cursor`].
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
struct CursorBytes {
    name: String,
    #[serde(with = "crate::wire::plain_bytes")]
    prefix: Vec<u8>,
    entries: Vec<MapEntry>,
}

impl Cursor {
    /// The name of the map watched.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The prefix of the keys watched.
    pub fn prefix(&self) -> &[u8] {
        &self.prefix
    }

    /// The cursor's bytes: CBOR, a map of `name`, `prefix` and `entries`,
    /// in the form of the protocol's map entries.
    pub fn to_bytes(&self) -> Vec<u8> {
        wire::to_cbor(&CursorBytes {
            name: self.name.clone(),
            prefix: self.prefix.clone(),
            entries: to_entries(&self.view.to_delta()),
        })
    }

    /// A cursor from its bytes.
    pub fn from_bytes(bytes: &[u8]) -> Result<Cursor, Failure> {
        let c: CursorBytes = wire::from_cbor(bytes)?;
        let mut view = Map::new();
        view.merge(&from_entries(&c.entries));
        Ok(Cursor {
            view: view.project(&c.prefix),
            name: c.name,
            prefix: c.prefix,
        })
    }
}

/// A batch from a replica to a watch run by this worker.
struct Incoming {
    from: WorkerId,
    delta: Delta,
    synced: bool,
}

/// A batch on its way from a watch's task to [`Watch::next`].
struct Raw {
    delta: Delta,
    /// Whether it came from the serving replica, as an answer.
    synced: bool,
}

/// A watch this worker serves.
struct Served {
    name: String,
    prefix: Vec<u8>,
    /// This worker's membership round at the last refresh.
    refreshed: u64,
}

/// The watches a worker serves and those it runs.
#[derive(Default)]
pub(crate) struct Watches {
    served: Mutex<BTreeMap<(WorkerId, u64), Served>>,
    inboxes: Mutex<BTreeMap<u64, mpsc::UnboundedSender<Incoming>>>,
    next: AtomicU64,
}

impl Watches {
    /// Opens or refreshes the watch `id` of worker `from`, over the keys
    /// of `map` (named `name`) under `prefix`. Returns the batch that
    /// answers the watcher's `digest`. Watches whose watcher is gone, or
    /// that were not refreshed for [`SERVED_ROUNDS`], are dropped.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn open(
        &self,
        mesh: &Mesh,
        from: WorkerId,
        id: u64,
        name: &str,
        prefix: &[u8],
        map: &Map,
        digest: &Digest,
    ) -> MapBatch {
        let round = self.expire(mesh);
        self.served.lock().expect("served lock").insert(
            (from, id),
            Served {
                name: name.to_string(),
                prefix: prefix.to_vec(),
                refreshed: round,
            },
        );
        replication::serve_map(map, prefix, digest)
    }

    /// Drops the watches served whose watcher left the view or is
    /// suspected, or that were not refreshed for [`SERVED_ROUNDS`] of this
    /// worker's rounds. Returns the round.
    fn expire(&self, mesh: &Mesh) -> u64 {
        let me = mesh.me();
        let view = mesh.view();
        let (round, suspects) = mesh
            .with_membership(|m| {
                let suspects: Vec<WorkerId> = m
                    .members()
                    .filter(|x| x.status == Status::Suspect)
                    .map(|x| x.id)
                    .collect();
                (m.round(), suspects)
            })
            .unwrap_or_default();
        self.served
            .lock()
            .expect("served lock")
            .retain(|&(to, _), s| {
                to == me
                    || (view.contains(to)
                        && !suspects.contains(&to)
                        && round.saturating_sub(s.refreshed) < SERVED_ROUNDS)
            });
        round
    }

    /// Stops serving the watch `id` of worker `from`.
    pub(crate) fn close(&self, from: WorkerId, id: u64) {
        self.served.lock().expect("served lock").remove(&(from, id));
    }

    /// The batches that `changed`, what strictly changed this worker's
    /// copy of the map `name`, makes for the watches served: one for each
    /// watch whose prefix it touches.
    pub(crate) fn changed(
        &self,
        mesh: &Mesh,
        name: &str,
        changed: &Delta,
    ) -> Vec<(WorkerId, u64, Delta)> {
        if changed.is_empty() {
            return Vec::new();
        }
        self.expire(mesh);
        let served = self.served.lock().expect("served lock");
        served
            .iter()
            .filter(|(_, s)| s.name == name)
            .map(|(&(to, id), s)| (to, id, replication::map_live(changed, &s.prefix).delta))
            .filter(|(_, _, d)| !d.is_empty())
            .collect()
    }

    /// Hands a batch from replica `from` to the watch `id` this worker
    /// runs, if it still runs.
    pub(crate) fn deliver(&self, id: u64, from: WorkerId, delta: Delta, synced: bool) {
        if let Some(inbox) = self.inboxes.lock().expect("inboxes lock").get(&id) {
            let _ = inbox.send(Incoming {
                from,
                delta,
                synced,
            });
        }
    }
}

/// A watch of the keys of a `map` under a prefix: the stream of their
/// changes. See [`Store::watch`](crate::Store::watch).
///
/// Dropping it stops the watch.
pub struct Watch {
    batches: mpsc::UnboundedReceiver<Raw>,
    view: Arc<Mutex<MapWatch>>,
    serving: Arc<Mutex<Option<WorkerId>>>,
    name: String,
    synced: bool,
}

impl std::fmt::Debug for Watch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Watch")
            .field("name", &self.name)
            .field("serving", &self.serving())
            .finish_non_exhaustive()
    }
}

impl Watch {
    /// Starts a watch of the map `name` from `view`, on `mesh`'s worker.
    pub(crate) fn start(mesh: &Arc<Mesh>, name: &str, view: MapWatch) -> Watch {
        let watches = &mesh.state.watches;
        let id = watches.next.fetch_add(1, Ordering::Relaxed) + 1;
        let (tx, inbox) = mpsc::unbounded_channel();
        watches.inboxes.lock().expect("inboxes lock").insert(id, tx);
        let view = Arc::new(Mutex::new(view));
        let serving = Arc::new(Mutex::new(None));
        let (out, batches) = mpsc::unbounded_channel();
        let enrolled = Enrolled {
            mesh: Arc::downgrade(mesh),
            id,
        };
        let task = Task {
            id,
            name: name.to_string(),
            view: view.clone(),
            serving: serving.clone(),
        };
        let weak = Arc::downgrade(mesh);
        mesh.driver.spawn(async move {
            // Its inbox goes however the task ends, also if it is dropped
            // before it runs, as by an executor that stops.
            let _enrolled = enrolled;
            run(weak, task, inbox, out).await;
        });
        Watch {
            batches,
            view,
            serving,
            name: name.to_string(),
            synced: false,
        }
    }

    /// The next batch of changes. Waits until there is one: a change, or
    /// the watch becoming synced. Several batches that arrived meanwhile
    /// come as one, with only the latest value of each key. `None` once the
    /// worker has stopped.
    ///
    /// The first batch of a watch started without a cursor holds every key
    /// present, each as a [`Change::Put`].
    pub async fn next(&mut self) -> Option<Batch> {
        loop {
            let first = self.batches.recv().await?;
            let mut delta = first.delta;
            let mut synced = first.synced;
            while let Ok(more) = self.batches.try_recv() {
                for (k, e) in more.delta.entries() {
                    delta.insert(k.to_vec(), e.clone());
                }
                synced |= more.synced;
            }
            let changes = self
                .view
                .lock()
                .expect("view lock")
                .apply(&MapBatch { delta, synced });
            let changes: Vec<Change> = changes.into_iter().filter_map(change).collect();
            if changes.is_empty() && (!synced || self.synced) {
                continue;
            }
            self.synced = synced;
            return Some(Batch { changes, synced });
        }
    }

    /// Where the watch stands: everything that the batches returned so far
    /// add up to. A watch started from it goes on after them.
    pub fn cursor(&self) -> Cursor {
        let view = self.view.lock().expect("view lock");
        Cursor {
            name: self.name.clone(),
            prefix: view.prefix().to_vec(),
            view: view.view().clone(),
        }
    }

    /// The worker that serves the watch now, if any.
    pub fn serving(&self) -> Option<WorkerId> {
        *self.serving.lock().expect("serving lock")
    }
}

/// A watch from a cursor, or from the start: checks that the cursor is one
/// of this map and prefix.
pub(crate) fn view_of(
    name: &str,
    prefix: &[u8],
    from: Option<Cursor>,
) -> Result<MapWatch, Failure> {
    post::entry_fits(name, prefix.len(), post::MAP_MOST)?;
    match from {
        None => Ok(MapWatch::new(prefix.to_vec())),
        Some(c) if c.name == name && c.prefix == prefix => Ok(MapWatch::resume(c.prefix, &c.view)),
        Some(c) => Err(Failure::new(
            FailureKind::Invalid,
            format!(
                "the cursor is of [state.{}] under {:?}, not of [state.{name}] under {:?}",
                c.name,
                String::from_utf8_lossy(&c.prefix),
                String::from_utf8_lossy(prefix)
            ),
        )),
    }
}

/// A change as the program sees it: values decoded. A value that does not
/// decode is left out.
fn change(c: MapChange) -> Option<Change> {
    match c {
        MapChange::Put { key, value } => {
            let stored: Stored = wire::from_cbor(&value).ok()?;
            Some(Change::Put {
                key,
                value: reply_of(stored).ok()?,
            })
        }
        MapChange::Removed { key } => Some(Change::Removed { key }),
    }
}

/// What a watch's task shares with its [`Watch`].
struct Task {
    id: u64,
    name: String,
    view: Arc<Mutex<MapWatch>>,
    serving: Arc<Mutex<Option<WorkerId>>>,
}

/// The candidates to serve a watch of `prefix`: this worker if it is in
/// the prefix's replica set, and every member, the replica set first.
fn candidates(mesh: &Mesh, name: &str, prefix: &[u8]) -> (Option<WorkerId>, Vec<WorkerId>) {
    let view = mesh.view();
    let domain = format!("{}/state/{name}", mesh.service());
    let ranked = mesh.place_in(domain.as_bytes(), prefix, view.members().len());
    let k = mesh.replica_count();
    let local = ranked
        .iter()
        .take(k)
        .any(|&w| w == mesh.me())
        .then(|| mesh.me());
    (local, ranked)
}

/// What this worker knows of member `w`.
fn peer(mesh: &Mesh, w: WorkerId) -> Peer {
    if !mesh.view().contains(w) {
        return Peer::Gone;
    }
    mesh.with_membership(|m| match m.status(w) {
        Some(Status::Suspect) => Peer::Suspect,
        _ => Peer::Alive(m.heartbeat_of(w)),
    })
    .unwrap_or(Peer::Alive(None))
}

/// A watch's inbox among the worker's, until its task ends however it
/// ends.
struct Enrolled {
    mesh: Weak<Mesh>,
    id: u64,
}

impl Drop for Enrolled {
    fn drop(&mut self) {
        if let Some(m) = self.mesh.upgrade() {
            let gone = (m.state.watches.inboxes.lock())
                .expect("inboxes lock")
                .remove(&self.id);
            drop(gone);
        }
    }
}

/// Runs a watch: opens it on a replica, sends the digest again every
/// [`RESYNC`], moves to another replica when the serving one is gone
/// ([`Follow`]), and passes batches on to the [`Watch`], until the
/// [`Watch`] is dropped or the worker stops.
async fn run(
    mesh: Weak<Mesh>,
    task: Task,
    mut inbox: mpsc::UnboundedReceiver<Incoming>,
    out: mpsc::UnboundedSender<Raw>,
) {
    // A resync every `RESYNC`, counted in ticks of the worker's pacer;
    // the first comes at once.
    let period = crate::machines::pacer::ticks(RESYNC);
    let Some(mut pacer) = mesh.upgrade().map(|m| m.pacer()) else {
        return;
    };
    let mut due = *pacer.borrow_and_update();
    let mut follow = Follow::new(FollowConfig::default());
    let mut members: Vec<WorkerId> = Vec::new();
    // Replicas the digest could not be sent to, for the next resync.
    let unreachable: Arc<Mutex<Vec<WorkerId>>> = Arc::default();
    loop {
        // A resync is due once a period, entries may come at any rate: the
        // resync goes first.
        let got = tokio::select! {
            biased;
            () = out.closed() => break,
            ticked = async {
                while *pacer.borrow_and_update() < due {
                    pacer.changed().await?;
                }
                Ok::<_, tokio::sync::watch::error::RecvError>(())
            } => {
                if ticked.is_err() {
                    break;
                }
                due = *pacer.borrow() + period;
                let Some(m) = mesh.upgrade() else { break };
                for w in std::mem::take(&mut *unreachable.lock().expect("unreachable lock")) {
                    follow.unreachable(w);
                }
                let now = m.view().members().to_vec();
                if now != members {
                    members = now;
                    follow.view_changed();
                }
                let (prefix, digest) = {
                    let view = task.view.lock().expect("view lock");
                    (view.prefix().to_vec(), view.digest())
                };
                let (local, ranked) = candidates(&m, &task.name, &prefix);
                let serving = follow.resync(local, &ranked, |w| peer(&m, w));
                let moved = {
                    let mut current = task.serving.lock().expect("serving lock");
                    std::mem::replace(&mut *current, serving)
                };
                if let Some(old) = moved
                    && Some(old) != serving
                    && peer(&m, old) != Peer::Gone
                {
                    close(&m, &task, old);
                }
                match serving {
                    Some(s) if s == m.me() => match m.state.watch_open(&m, s, task.id, &task.name, &prefix, &digest) {
                        Some(batch) => Incoming { from: s, delta: batch.delta, synced: true },
                        None => continue,
                    },
                    Some(s) => {
                        let unreachable = unreachable.clone();
                        m.send_state_or(s, StateFrame {
                            name: task.name.clone(),
                            message: StateMessage::WatchOpen {
                                id: task.id,
                                prefix,
                                digest: digest_to_bytes(&digest),
                            },
                        }, Box::new(move || unreachable.lock().expect("unreachable lock").push(s)));
                        continue;
                    }
                    None => continue,
                }
            }
            got = inbox.recv() => match got {
                Some(got) => got,
                None => break,
            },
        };
        // Any replica's entries are part of the map; only the serving
        // replica's answers count as synced.
        let from_serving = follow.answered(got.from);
        let _ = out.send(Raw {
            delta: got.delta,
            synced: got.synced && from_serving,
        });
    }
    if let Some(m) = mesh.upgrade() {
        m.state
            .watches
            .inboxes
            .lock()
            .expect("inboxes lock")
            .remove(&task.id);
        // Closed with the lock released: closing sends, which may start a
        // task.
        let serving = *task.serving.lock().expect("serving lock");
        if let Some(s) = serving {
            close(&m, &task, s);
        }
    }
}

/// Stops the watch on replica `s`.
fn close(m: &Arc<Mesh>, task: &Task, s: WorkerId) {
    if s == m.me() {
        m.state.watches.close(s, task.id);
    } else {
        m.send_state(
            s,
            StateFrame {
                name: task.name.clone(),
                message: StateMessage::WatchClose { id: task.id },
            },
        );
    }
}
