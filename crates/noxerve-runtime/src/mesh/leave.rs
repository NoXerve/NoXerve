//! A worker that leaves: from the moment it starts to leave it takes no
//! more writes, and it closes its links once one worker that stays holds
//! the maps it holds, or once there is none. [`machines::leave`] decides;
//! this carries it out over the worker's links.
//!
//! From then on the start is over: it takes no link and no frame, and
//! writes nothing to its data directory, so that a later start of the
//! worker is the only one that acts.

use noxerve_replication::map::{Delta, Digest};

use super::*;
use crate::machines::leave::{Input, Output};
use crate::replicas::{to_entries, wire_size};
use crate::wire::{MapEntry, StateFrame, StateMessage};

/// The most bytes of entries one frame carries to the worker that takes
/// them over. An entry larger than that has a frame of its own.
const PIECE: usize = 256 * 1024;

/// What became of the `map` entries of a worker that left.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handover {
    /// A worker that stays holds everything this worker held, or this
    /// worker held nothing.
    Complete,
    /// No worker that stays was found to hold everything this worker held:
    /// it was alone, the others left too, or none could be reached. What
    /// only this worker held is gone.
    Incomplete,
}

/// One worker asked about one map.
struct Asked {
    /// The link it was asked on.
    link: Arc<Link>,
    /// What its last answer showed it to lack.
    lacks: Delta,
}

/// The worker's leave, as far as it has come.
#[derive(Default)]
pub(crate) struct Leaving {
    begun: AtomicBool,
    asked: Mutex<BTreeMap<(WorkerId, String), Asked>>,
    /// Told whether a worker holds the maps.
    over: Mutex<Option<oneshot::Sender<bool>>>,
    /// Once the worker says goodbye: the announcements under way. Each
    /// ends once its link has taken it, or will not.
    farewells: Mutex<Option<Vec<oneshot::Receiver<()>>>>,
}

impl Leaving {
    /// From now on the worker takes no more writes.
    pub(crate) fn begin(&self) {
        self.begun.store(true, Ordering::SeqCst);
    }

    /// Whether the worker leaves, or has left.
    pub(crate) fn begun(&self) -> bool {
        self.begun.load(Ordering::SeqCst)
    }

    /// From now on [`farewell`](Self::farewell) keeps track.
    pub(crate) fn say_goodbye(&self) {
        *self.farewells.lock().expect("farewells lock") = Some(Vec::new());
    }

    /// What to call once an announcement is on its link, if the worker
    /// says goodbye.
    pub(crate) fn farewell(&self) -> Option<Box<dyn FnOnce() + Send>> {
        let mut farewells = self.farewells.lock().expect("farewells lock");
        let (done, waits) = oneshot::channel();
        farewells.as_mut()?.push(waits);
        Some(Box::new(move || {
            let _ = done.send(());
        }))
    }

    /// Waits until every announcement is on its link, or will not be.
    pub(crate) async fn farewells(&self) {
        let waits = self.farewells.lock().expect("farewells lock").take();
        for wait in waits.into_iter().flatten() {
            let _ = wait.await;
        }
    }
}

/// Why a worker that leaves takes no write and no call.
pub(crate) fn refusal() -> Failure {
    Failure::new(
        FailureKind::Unavailable,
        "the worker stopped: it leaves its group or has left it, and takes no more writes and calls",
    )
}

impl Mesh {
    /// Leaves the group: hands over holds and maps, tells a few members,
    /// stops listening and closes every link. From the handover of the
    /// maps on, the worker takes no more writes.
    pub async fn leave(self: &Arc<Self>) -> Handover {
        // Assigned holds move to their next candidate, and other holds this
        // worker has are released, while the holds' rounds still run.
        for hold in self.holds.values() {
            hold.hand_off(self).await;
        }
        let handover = hand_over(self).await;
        if handover == Handover::Incomplete {
            self.fault(
                "the worker leaves, and no worker that stays is known to hold the entries of its maps"
                    .into(),
            );
        }
        self.driver.stop();
        for task in self.tasks.lock().expect("tasks lock").drain(..) {
            task.abort();
        }
        for hold in self.holds.values() {
            hold.stop();
        }
        self.leaving.say_goodbye();
        self.step_view_then(view::Input::Leave, || self.in_group.notify_waiters());
        // Every frame queued goes out before its link closes. No state
        // depends on it any more: a link that takes none is given up.
        let closed = self.driver.deadline(Duration::from_secs(3));
        let _ = self.driver.within(closed, self.leaving.farewells()).await;
        // From here on this start takes no link: each is among these, or
        // refused.
        let links: Vec<_> = {
            let links = self.links.lock().expect("links lock");
            self.over.store(true, Ordering::Relaxed);
            links.values().cloned().collect()
        };
        let closing: Vec<_> = (links.iter().cloned())
            .map(|link| {
                self.driver.run(async move {
                    link.written().await;
                    link.conn.close().await;
                })
            })
            .collect();
        let all = async {
            for link in closing {
                link.join().await;
            }
        };
        let _ = self.driver.within(closed, all).await;
        for link in links {
            link.shut();
        }
        // Nor does it write to its data directory, once the writes under
        // way are done: a later start loads what this one wrote last.
        let mesh = self.clone();
        let _ = self.driver.block(move || mesh.state.close()).await;
        handover
    }

    /// Whether this worker has left, and takes no link or frame.
    pub(crate) fn is_over(&self) -> bool {
        self.over.load(Ordering::Relaxed)
    }

    /// Why a worker that has left opens no link.
    pub(super) fn may_dial(&self) -> Result<(), Failure> {
        if self.is_over() {
            return Err(refusal());
        }
        Ok(())
    }

    /// Whether this worker still takes writes and calls: until it leaves.
    pub(crate) fn takes_writes(&self) -> Result<(), Failure> {
        if self.leaving.begun() {
            return Err(refusal());
        }
        Ok(())
    }

    /// Feeds `input` to the `leave` state machine and carries out what it
    /// gives.
    pub(crate) fn step_leave(self: &Arc<Self>, input: machines::leave::Input) {
        self.step_core_then(machines::Input::Leave(input), || {});
    }
}

impl Link {
    /// Waits until the connection has taken every frame queued so far, or
    /// will take none.
    async fn written(&self) {
        let (done, taken) = oneshot::channel();
        let mark = Outgoing {
            bytes: Bytes::new(),
            written: Some(Box::new(move || {
                let _ = done.send(());
            })),
        };
        if self.out.send(mark).is_ok() {
            let _ = taken.await;
        }
    }
}

/// Stops taking writes, and returns once a worker that stays holds this
/// worker's maps, or once there is none.
pub(crate) async fn hand_over(mesh: &Arc<Mesh>) -> Handover {
    let maps: BTreeSet<String> = mesh.state.freeze(mesh);
    if maps.is_empty() {
        return Handover::Complete;
    }
    let (done, over) = oneshot::channel();
    *mesh.leaving.over.lock().expect("leave lock") = Some(done);
    let others = mesh.view().members().to_vec();
    let others = others.into_iter().filter(|&w| w != mesh.me());
    // Each worker that leaves asks the others in an order of its own.
    let workers = mesh.place_among(others, b"leave", &mesh.me().to_be_bytes(), usize::MAX);
    mesh.step_leave(Input::Start {
        maps,
        workers,
        width: mesh.declared_replicas(),
    });
    match over.await {
        Ok(true) => Handover::Complete,
        _ => Handover::Incomplete,
    }
}

/// Carries out what the `leave` machine gave.
pub(crate) fn carry(mesh: &Arc<Mesh>, out: Vec<Output>) {
    for o in out {
        match o {
            Output::Ask(to, map) => {
                let m = mesh.clone();
                mesh.driver.spawn(async move {
                    let Ok(link) = m.member_link(to).await else {
                        m.step_leave(Input::Lost(to));
                        return;
                    };
                    let asked = Asked {
                        link: link.clone(),
                        lacks: Delta::default(),
                    };
                    let key = (to, map.clone());
                    m.leaving
                        .asked
                        .lock()
                        .expect("leave lock")
                        .insert(key, asked);
                    if ask(&link, map).is_err() || link.is_closed() {
                        lost(&m, link.id);
                    }
                });
            }
            Output::Tell(to, map) => {
                let told = {
                    let mut asked = mesh.leaving.asked.lock().expect("leave lock");
                    let asked = asked.get_mut(&(to, map.clone()));
                    asked.map(|a| (a.link.clone(), std::mem::take(&mut a.lacks)))
                };
                if let Some((link, lacks)) = told
                    && tell(&link, &map, &lacks).is_err()
                {
                    lost(mesh, link.id);
                }
            }
            Output::Over(holder) => {
                mesh.leaving.asked.lock().expect("leave lock").clear();
                if let Some(over) = mesh.leaving.over.lock().expect("leave lock").take() {
                    let _ = over.send(holder.is_some());
                }
            }
        }
    }
}

fn post(link: &Link, name: &str, message: StateMessage) -> Result<(), Failure> {
    link.post(&Frame::State(StateFrame {
        name: name.to_string(),
        message,
    }))
}

fn ask(link: &Link, map: String) -> Result<(), Failure> {
    post(link, &map, StateMessage::MapHandOver)
}

/// Sends the entries of `lacks`, in pieces, and asks again after them.
fn tell(link: &Link, map: &str, lacks: &Delta) -> Result<(), Failure> {
    let mut piece: Vec<MapEntry> = Vec::new();
    let mut size = 0;
    for entry in to_entries(lacks) {
        let more = wire_size(&entry);
        if size + more > PIECE && !piece.is_empty() {
            post(
                link,
                map,
                StateMessage::MapDelta(std::mem::take(&mut piece)),
            )?;
            size = 0;
        }
        size += more;
        piece.push(entry);
    }
    post(link, map, StateMessage::MapDelta(piece))?;
    ask(link, map.to_string())
}

/// The worker at the other end of `link` stays, and holds a copy of `map`
/// with this digest.
pub(crate) fn held(mesh: &Arc<Mesh>, link: &Link, map: String, digest: &Digest) {
    let from = link.worker;
    let equal = {
        let mut asked = mesh.leaving.asked.lock().expect("leave lock");
        let Some(asked) = asked.get_mut(&(from, map.clone())) else {
            return;
        };
        if asked.link.id != link.id {
            return;
        }
        asked.lacks = mesh.state.lacks(&map, digest);
        asked.lacks.is_empty()
    };
    mesh.step_leave(Input::Answer { from, map, equal });
}

/// The worker at the other end of `link` leaves too.
pub(crate) fn leaves(mesh: &Arc<Mesh>, link: &Link) {
    mesh.step_leave(Input::Leaves(link.worker));
}

/// The link with this id closed, or takes no more frames: what was asked
/// on it has no answer.
pub(crate) fn lost(mesh: &Arc<Mesh>, link: u64) {
    let lost: BTreeSet<WorkerId> = {
        let mut asked = mesh.leaving.asked.lock().expect("leave lock");
        let lost = asked.iter().filter(|(_, a)| a.link.id == link);
        let lost = lost.map(|((w, _), _)| *w).collect();
        asked.retain(|(w, _), _| !BTreeSet::contains(&lost, w));
        lost
    };
    for worker in lost {
        mesh.step_leave(Input::Lost(worker));
    }
}
