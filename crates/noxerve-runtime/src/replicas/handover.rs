//! What a worker that leaves hands over of its register replicas
//! (docs/protocol.md, section 9.5, leaving with registers).
//!
//! A key's quorums are majorities of its set, and the set keeps the worker
//! that left: its replica answers nothing any more. So before its goodbye,
//! the worker makes each key whose set holds it whole without it. If the
//! set without it holds fewer workers than the growth rule asks, the set
//! grows first, by the growth rule and placement, with this worker counted
//! out. Then the worker reads the key on its set without asking its own
//! replica: the read takes a majority of the others, stores the value it
//! found back on a majority of the others, and installs it on those that
//! still name a smaller set. A write done before the leave reached a
//! majority of the set, which shares a worker with every majority of the
//! others, so the read finds it. A key whose set has no majority without
//! this worker in its view cannot be handed over, and the leave ends
//! incomplete.
//!
//! The keys go in parallel, up to [`AT_ONCE`] at a time, and the requests
//! to each peer go in batches: a frame carries the requests of many keys,
//! up to [`BATCH`] bytes, and the next frame to that peer takes everything
//! queued meanwhile once the link has written the one before. Every wait
//! ends on an event: a reply, a change of the view or of this worker's
//! reach, in which a member it hears nothing of ends, or this worker's
//! stop.

use super::*;
use crate::wire::{RegisterAnswered, RegisterBatched};

/// The most keys whose handover runs at once.
const AT_ONCE: usize = 1024;

/// The most bytes of requests or replies one batch frame carries; a request
/// or reply larger than that has a frame of its own.
const BATCH: usize = 256 * 1024;

/// The register requests of a worker that leaves, queued by peer.
#[derive(Default)]
pub(super) struct Batches {
    queued: Mutex<BTreeMap<WorkerId, Queue>>,
}

/// The requests queued for one peer, by register, and whether a task sends
/// them.
#[derive(Default)]
struct Queue {
    items: Vec<(String, RegisterBatched)>,
    sends: bool,
}

impl Replicas {
    /// Hands over every register key whose set holds this worker, and gives
    /// those it could not, counted by register. The worker takes no more
    /// operations of its own.
    pub(crate) async fn hand_over_registers(&self, mesh: &Arc<Mesh>) -> BTreeMap<String, usize> {
        let keys: Vec<RegisterKey> = {
            let registers = self.registers.lock().expect("registers lock");
            (registers.iter())
                .filter(|(_, r)| !r.register.set().is_empty() && !r.register.is_recovering())
                .map(|(k, _)| k.clone())
                .collect()
        };
        let keys: Vec<RegisterKey> = (keys.into_iter())
            .filter(|(name, key)| self.register_set(mesh, name, key).contains(&self.me))
            .collect();
        let places = Arc::new(tokio::sync::Semaphore::new(AT_ONCE));
        let (done, mut ended) = mpsc::unbounded_channel();
        for k in keys {
            let Ok(place) = places.clone().acquire_owned().await else {
                break;
            };
            let (mesh, done) = (mesh.clone(), done.clone());
            mesh.driver.clone().spawn(async move {
                let handed = mesh.state.hand_over_key(&mesh, &k).await;
                let _ = done.send((k, handed));
                drop(place);
            });
        }
        drop(done);
        let mut missed: BTreeMap<String, usize> = BTreeMap::new();
        while let Some(((name, _), handed)) = ended.recv().await {
            if !handed {
                *missed.entry(name).or_default() += 1;
            }
        }
        missed
    }

    /// Hands over key `k`: grows its set if the set without this worker is
    /// too small, then reads it without this worker's replica. Gives
    /// whether it did.
    async fn hand_over_key(&self, mesh: &Arc<Mesh>, k: &RegisterKey) -> bool {
        let (name, key) = (&k.0, &k.1);
        let client = (self.me, self.incarnation);
        let mut set = self.register_set(mesh, name, key);
        let mut op: Option<Operation<Vec<u8>>> = None;
        // Where a growth under way moves the key, as a replica said.
        let mut moving: Option<Vec<WorkerId>> = None;
        for _ in 0..=MOVES {
            let to = (moving.take()).or_else(|| self.growth_of(mesh, name, key, &set, true));
            if let Some(to) = to {
                // The worker waits for the growth until it ended, as the set
                // must be whole without it, or until the old set has no
                // majority in its view and its reach.
                let grown = tokio::select! {
                    grown = self.grow(mesh, k, to, true) => grown.is_ok(),
                    _ = self.out_of_reach_by(mesh, name, &set, false, true) => false,
                };
                if !grown {
                    return false;
                }
                set = self.register_set(mesh, name, key);
                continue;
            }
            let Ok(config) = Self::config_of(name, &set) else {
                return false;
            };
            // The increment of the key's counter, if one is needed, ends
            // the same way.
            let epoch = tokio::select! {
                epoch = self.fence(mesh, name, key, &config, None) => epoch.ok(),
                _ = self.out_of_reach_by(mesh, name, &set, false, true) => None,
            };
            let Some(epoch) = epoch else {
                return false;
            };
            let ranking = self.ranking(mesh, name, key, &set);
            let (running, out) = match op.as_mut() {
                Some(op) => {
                    let out = op.retarget(config, epoch);
                    (op, out)
                }
                None => {
                    let op_no = self.next.fetch_add(1, Ordering::Relaxed) + 1;
                    let (started, out) = Operation::read(client, config, epoch, op_no);
                    (op.insert(started), out)
                }
            };
            running.set_ranking(ranking);
            match self.drive(mesh, name, key, running, out, None).await {
                Ok(outcome @ (Outcome::Pinned { .. } | Outcome::Moving { .. })) => {
                    if let Outcome::Moving { to } = &outcome {
                        moving = Some(to.clone());
                    }
                    set = self.moved(mesh, k, outcome, &set);
                }
                Ok(Outcome::Read { .. }) => {
                    self.completed(k, &set, running.epoch());
                    self.used_on(mesh, k, &set, running.grown_from()).await;
                    return true;
                }
                _ => return false,
            }
        }
        false
    }

    /// Queues `request` for worker `to`, and starts the task that sends the
    /// queue if none runs.
    pub(super) fn batch(
        &self,
        mesh: &Arc<Mesh>,
        to: WorkerId,
        k: &RegisterKey,
        set: &[WorkerId],
        request: RegisterRequest,
    ) {
        let item = RegisterBatched {
            key: k.1.clone(),
            set: set.to_vec(),
            request,
        };
        let start = {
            let mut queued = self.batches.queued.lock().expect("batches lock");
            let queue = queued.entry(to).or_default();
            queue.items.push((k.0.clone(), item));
            !std::mem::replace(&mut queue.sends, true)
        };
        if start {
            let mesh = mesh.clone();
            mesh.driver.clone().spawn(async move {
                mesh.state.send_batches(&mesh, to).await;
            });
        }
    }

    /// Sends what is queued for worker `to`, in frames of many keys, each
    /// batch once the link has written the one before, until the queue is
    /// empty. Requests that no link takes are dropped: their operations
    /// send them again, or end with the view.
    async fn send_batches(&self, mesh: &Arc<Mesh>, to: WorkerId) {
        loop {
            let items = {
                let mut queued = self.batches.queued.lock().expect("batches lock");
                let queue = queued.entry(to).or_default();
                if queue.items.is_empty() {
                    queue.sends = false;
                    return;
                }
                std::mem::take(&mut queue.items)
            };
            let Ok(link) = mesh.member_link(to).await else {
                continue;
            };
            let mut by_name: BTreeMap<String, Vec<RegisterBatched>> = BTreeMap::new();
            for (name, item) in items {
                by_name.entry(name).or_default().push(item);
            }
            let frames = (by_name.into_iter()).flat_map(|(name, items)| {
                let pieces = pieces(items);
                (pieces.into_iter()).map(move |piece| StateFrame {
                    name: name.clone(),
                    message: StateMessage::RegisterRequests(piece),
                })
            });
            for frame in frames {
                if link.post(&Frame::State(frame)).is_err() {
                    break;
                }
            }
            link.written().await;
        }
    }

    /// Answers the requests of a batch from the worker at the other end of
    /// `link`, each as its own request would be, and sends the replies back
    /// in batches.
    pub(super) fn answer_batch(
        &self,
        mesh: &Arc<Mesh>,
        link: &Arc<Link>,
        name: String,
        batch: Vec<RegisterBatched>,
    ) {
        let well_formed = |item: &RegisterBatched| {
            let to = match &item.request {
                RegisterRequest::Freeze { to, .. } | RegisterRequest::Seal { to, .. } => to,
                _ => &item.set,
            };
            !item.set.is_empty() && ascending(&item.set) && ascending(to)
        };
        let batch: Vec<RegisterBatched> = batch.into_iter().filter(well_formed).collect();
        let (mesh, link) = (mesh.clone(), link.clone());
        mesh.driver.clone().spawn(async move {
            let (done, mut answered) = mpsc::unbounded_channel();
            for (i, item) in batch.into_iter().enumerate() {
                let (mesh, done, name, from) =
                    (mesh.clone(), done.clone(), name.clone(), link.worker);
                mesh.driver.clone().spawn(async move {
                    let this = &mesh.state;
                    let k = (name, item.key);
                    let request = request_from_wire(item.request);
                    let reply = this.answer(&mesh, &k, from, &item.set, request).await;
                    let _ = done.send((i, k.1, reply));
                });
            }
            drop(done);
            let mut replies = Vec::new();
            while let Some((i, key, reply)) = answered.recv().await {
                if let Some(reply) = reply {
                    replies.push((i, key, reply));
                }
            }
            replies.sort_by_key(|(i, ..)| *i);
            let replies: Vec<RegisterAnswered> = (replies.into_iter())
                .map(|(_, key, reply)| RegisterAnswered {
                    key,
                    reply: reply_to_wire(reply),
                })
                .collect();
            for piece in pieces(replies) {
                let message = StateMessage::RegisterReplies(piece);
                let frame = StateFrame {
                    name: name.clone(),
                    message,
                };
                if link.post(&Frame::State(frame)).is_err() {
                    return;
                }
            }
        });
    }
}

/// `items` in pieces of at most [`BATCH`] bytes each, or of one item each
/// that is larger.
fn pieces<T: serde::Serialize>(items: Vec<T>) -> Vec<Vec<T>> {
    let mut pieces = Vec::new();
    let (mut piece, mut size) = (Vec::new(), 0);
    for item in items {
        let more = wire::to_cbor(&item).len();
        if size + more > BATCH && !piece.is_empty() {
            pieces.push(std::mem::take(&mut piece));
            size = 0;
        }
        size += more;
        piece.push(item);
    }
    if !piece.is_empty() {
        pieces.push(piece);
    }
    pieces
}
