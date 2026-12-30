//! Queueing frames on a link, and what comes of a frame that is too large.
//!
//! A frame holds at most [`MAX_FRAME`] bytes, and a message goes out in one
//! frame. None is dropped in silence:
//!
//! * What a program writes is measured first ([`entry_fits`]): an entry
//!   that a frame could not carry to another worker is refused, and
//!   changes nothing.
//! * A call, an invocation or an answer that is too large fails at its
//!   caller.
//! * Nobody waits for any other message: the runtime library sends it on
//!   its own, and again every few rounds. The program of the worker that
//!   cannot send it hears of it as a fault ([`Oversized`]), once until a
//!   message of the same cause fits.

use noxerve_membership::Message;

use super::*;
use crate::wire::{BlobFrame, BlobMessage, HoldFrame, HoldMessage, PinsMessage, StateMessage};

/// What a frame keeps free for what goes with one entry of a program:
/// names, tags, the digest of a map, the lineage of a register value.
const ROOM: usize = 4 << 10;

/// And for each worker of a register key's replica set: what a replica shows
/// to one that recovers names those that lost their state, with the
/// incarnation each recovered in, and up to four sets.
const ROOM_PER_REPLICA: usize = 88;

/// The most bytes a key of a `map` and its value take together, the value as
/// it is stored, with the name of their state object.
pub(crate) const MAP_MOST: usize = MAX_FRAME - ROOM;

/// The same for a `register`. It counts the most replicas a service may
/// declare, not those it declares: else an entry written under one version
/// of a package would not fit in the messages that grow or recover its key
/// under a later one that declares more.
pub(crate) const REGISTER_MOST: usize =
    MAP_MOST - noxerve_pkg::MAX_REPLICAS as usize * ROOM_PER_REPLICA;

/// What kept a message from going out.
pub(crate) fn too_large(what: &str, bytes: usize) -> String {
    format!("too large: {what}, {bytes} bytes; a frame holds {MAX_FRAME}")
}

/// Whether a frame can carry an entry of `bytes` bytes, key and value, of
/// the state object `name` to every worker that keeps it. `most` is
/// [`MAP_MOST`] or [`REGISTER_MOST`].
pub(crate) fn entry_fits(name: &str, bytes: usize, most: usize) -> Result<(), Failure> {
    if name.len() + bytes <= most {
        return Ok(());
    }
    Err(Failure::new(
        FailureKind::Invalid,
        too_large(
            &format!("[state.{name}]: the entry with its key"),
            name.len() + bytes + (MAX_FRAME - most),
        ),
    ))
}

/// What a message is about.
struct About {
    /// What a person calls it.
    what: String,
    /// Which one, of those called the same for one worker.
    which: Vec<u8>,
    /// What its failure, or its going out, means.
    tells: Tells,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tells {
    /// A caller waits for it, and gets the failure of its sending.
    Caller,
    /// The program hears that it does not fit. That it fits ends the
    /// cause.
    Program,
    /// As `Program`, but that it fits says nothing: it holds a part of
    /// what the cause is about, such as one write.
    Part,
}

fn about(frame: &Frame) -> About {
    use Tells::{Caller, Part, Program};
    let (what, which, tells) = match frame {
        Frame::Hello(_) => ("this worker's hello".into(), vec![], Program),
        Frame::Join(_)
        | Frame::Joining(_)
        | Frame::Admitted(_)
        | Frame::Refused(_)
        | Frame::WatchStart(_)
        | Frame::StartGone(_) => ("a message of a join".into(), vec![], Program),
        Frame::Membership(Message::Sync { .. }) => ("the list of members".into(), vec![], Program),
        Frame::Membership(m) => (
            format!("the membership message {}", m.kind()),
            vec![],
            Program,
        ),
        Frame::Call(c) => (format!("the call of {}", c.function), vec![], Caller),
        Frame::Invoke(_) => ("the call of a callable".into(), vec![], Caller),
        Frame::Reply(_) => ("the answer".into(), vec![], Caller),
        Frame::Release(_) => ("the release of a callable".into(), vec![], Program),
        Frame::State(StateFrame { name, message }) => {
            let entries = || format!("the entries of [state.{name}]");
            let watched = || format!("the entries for a watch of [state.{name}]");
            match message {
                StateMessage::MapDelta(_) => (entries(), vec![], Part),
                StateMessage::MapRepair { .. } => (entries(), vec![], Program),
                StateMessage::WatchBatch { id, synced, .. } => (
                    watched(),
                    id.to_be_bytes().to_vec(),
                    if *synced { Program } else { Part },
                ),
                StateMessage::MapGet { key, .. }
                | StateMessage::RegisterRequest { key, .. }
                | StateMessage::RegisterReply { key, .. }
                | StateMessage::EpochRequest { key, .. }
                | StateMessage::EpochReply { key, .. } => (
                    format!("a message about a key of [state.{name}]"),
                    key.clone(),
                    Program,
                ),
                StateMessage::MapGot { entry, .. } => (
                    format!("a message about a key of [state.{name}]"),
                    entry.as_ref().map(|e| e.key.clone()).unwrap_or_default(),
                    Program,
                ),
                StateMessage::WatchOpen { id, .. } | StateMessage::WatchClose { id } => (
                    format!("a message about a watch of [state.{name}]"),
                    id.to_be_bytes().to_vec(),
                    Program,
                ),
                StateMessage::RegisterRequests(_) | StateMessage::RegisterReplies(_) => (
                    format!("a batch of messages about keys of [state.{name}]"),
                    vec![],
                    Program,
                ),
                StateMessage::MapDigest(_)
                | StateMessage::MapHandOver { .. }
                | StateMessage::MapHeld { .. }
                | StateMessage::MapLeaving { .. } => {
                    (format!("a message about [state.{name}]"), vec![], Program)
                }
            }
        }
        Frame::Hold(HoldFrame { name, message, .. }) => {
            let what = match message {
                HoldMessage::Request { .. } => "a request for a vote",
                HoldMessage::Withdraw { .. } => "a candidate's withdrawal",
                HoldMessage::Reply { .. } | HoldMessage::Voters { .. } => "a voter's answer",
                HoldMessage::Peer { .. } => "a candidate's message",
                HoldMessage::Holder { .. } => "the holder's announcement",
                HoldMessage::Proof(_) => "the proof against a voter",
                HoldMessage::Move(_) | HoldMessage::Moved(_) => "a step of a move",
                HoldMessage::MoveReply { .. } => "a voter's answer to a move",
                HoldMessage::Recover { .. } => "the question of a voter that lost its state",
                HoldMessage::Recovery { .. } => "the state of a voter",
            };
            (format!("{what} about the hold {name}"), vec![], Program)
        }
        Frame::Pins(message) => match message {
            PinsMessage::Query { .. } | PinsMessage::ObjectsQuery { .. } => {
                ("the names of the state objects".into(), vec![], Program)
            }
            // One of several, each of one large pin or many small ones.
            PinsMessage::Answer { .. } => ("the sets of state keys".into(), vec![], Part),
            PinsMessage::WorkersQuery { .. } | PinsMessage::Workers { .. } => {
                ("the list of workers seen".into(), vec![], Program)
            }
        },
        Frame::Blob(BlobFrame { name, message }) => {
            let what = match message {
                BlobMessage::Pin { .. } | BlobMessage::Unpin { .. } => "a request to keep a blob",
                BlobMessage::Pinned { .. } | BlobMessage::Unpinned { .. } => "a replica's answer",
                BlobMessage::Get { .. } => "a request for a blob",
                BlobMessage::Item { .. } | BlobMessage::Missing { .. } => "a piece of a blob",
            };
            (format!("{what} of [state.{name}]"), vec![], Program)
        }
        Frame::LocalHold(_) | Frame::LocalHoldReply(_) | Frame::LocalHoldEvent(_) => {
            ("a message about a lent hold".into(), vec![], Program)
        }
        Frame::RelayOpen(_)
        | Frame::RelayOpened(_)
        | Frame::RelayRefused(_)
        | Frame::RelayData(_)
        | Frame::RelayCredit(_)
        | Frame::RelayClose(_)
        | Frame::RelayHeld(_) => ("a frame of a relayed stream".into(), vec![], Program),
        Frame::EffectWait(_) | Frame::EffectDone(_) => {
            ("a message about an effect".into(), vec![], Program)
        }
        Frame::Echo(_) | Frame::Echoed(_) => ("an echo".into(), vec![], Program),
        Frame::Drain(_) => ("a drain".into(), vec![], Program),
    };
    About { what, which, tells }
}

/// The messages that did not fit a frame and that no caller waits for, by
/// cause: what they are about.
pub(crate) struct Oversized {
    events: Events,
    /// Whether any cause stands, so that a frame that fits costs one look.
    stands: AtomicBool,
    /// By cause, the workers that did not get one, and which. `None` once
    /// the worker has left.
    causes: Mutex<Option<Causes>>,
}

type Causes = BTreeMap<String, BTreeSet<(WorkerId, Vec<u8>)>>;

impl Oversized {
    pub(super) fn new(events: Events) -> Arc<Self> {
        Arc::new(Self {
            events,
            stands: AtomicBool::new(false),
            causes: Mutex::new(Some(Causes::new())),
        })
    }

    fn change(&self, change: impl FnOnce(&mut Causes) -> bool) -> bool {
        let mut causes = self.causes.lock().expect("causes lock");
        let Some(causes) = causes.as_mut() else {
            return false;
        };
        let told = change(causes);
        self.stands.store(!causes.is_empty(), Ordering::Relaxed);
        told
    }

    /// A message that is `what` and takes `bytes` bytes cannot go to worker
    /// `to`: tells the program, with what follows from it, unless the cause
    /// stands already.
    pub(crate) fn refused(&self, what: &str, to: WorkerId, which: Vec<u8>, bytes: usize, so: &str) {
        let new = self.change(|causes| {
            let new = !causes.contains_key(what);
            causes
                .entry(what.to_string())
                .or_default()
                .insert((to, which));
            new
        });
        if new {
            let why = too_large(what, bytes);
            self.events.emit(Event::Fault(format!("{why}; {so}")));
        }
    }

    /// Worker `to` can get, or has, all that `what` is about.
    pub(crate) fn fits(&self, what: &str, to: WorkerId, which: &[u8]) {
        if !self.stands.load(Ordering::Relaxed) {
            return;
        }
        self.change(|causes| {
            if let Some(workers) = causes.get_mut(what) {
                // The list of members is the same for every worker.
                workers.retain(|(w, k)| what != LIST && (*w != to || k != which));
                if workers.is_empty() {
                    causes.remove(what);
                }
            }
            false
        });
    }

    /// Worker `to` has every entry of the map `name` that this worker has.
    pub(crate) fn holds_map(&self, name: &str, to: WorkerId) {
        if self.stands.load(Ordering::Relaxed) {
            self.fits(&format!("the entries of [state.{name}]"), to, &[]);
        }
    }

    /// Worker `id` left the view: nothing goes to it any more.
    pub(super) fn gone(&self, id: WorkerId) {
        self.change(|causes| {
            causes.retain(|_, workers| {
                workers.retain(|(w, _)| *w != id);
                !workers.is_empty()
            });
            false
        });
    }

    /// The worker has left: what it cannot send any more is no fault.
    pub(super) fn close(&self) {
        *self.causes.lock().expect("causes lock") = None;
        self.stands.store(false, Ordering::Relaxed);
    }
}

/// What the list of members is called.
const LIST: &str = "the list of members";

impl Mesh {
    /// Whether a frame can carry the list of members to the newcomer
    /// `to`, with a record for it. If not, says why, also to the program.
    pub(super) fn list_fits(&self, to: WorkerId) -> Result<(), String> {
        let Some((list, members)) = self.with_membership(|m| (m.list(), m.len() + 1)) else {
            return Ok(());
        };
        let Ok(bytes) = wire::encode(&Frame::Membership(list)) else {
            return Ok(());
        };
        let bytes = bytes.len() + bytes.len() / members;
        if bytes <= MAX_FRAME {
            return Ok(());
        }
        let so = format!("worker {to} cannot join");
        self.oversized.refused(LIST, to, Vec::new(), bytes, &so);
        Err(too_large(LIST, bytes))
    }
}

/// What to do about a frame that no link took.
pub(crate) type Failed = Box<dyn FnOnce() + Send>;

/// The frames to every worker that no link took
/// ([`Mesh::send_question`]). None goes in silence. Each is counted, and
/// why the last to each worker did not go is kept until one goes.
#[derive(Default)]
pub(crate) struct Unsent {
    count: AtomicU64,
    why: Mutex<BTreeMap<WorkerId, String>>,
}

impl Unsent {
    fn noted(&self, to: WorkerId, why: String) {
        self.count.fetch_add(1, Ordering::Relaxed);
        self.why.lock().expect("unsent lock").insert(to, why);
    }

    fn sent(&self, to: WorkerId) {
        self.why.lock().expect("unsent lock").remove(&to);
    }

    /// How many frames were not sent.
    pub(crate) fn count(&self) -> u64 {
        self.count.load(Ordering::Relaxed)
    }

    /// By worker, why the last frame to it was not sent, if none went
    /// since.
    pub(crate) fn why(&self) -> BTreeMap<WorkerId, String> {
        self.why.lock().expect("unsent lock").clone()
    }
}

/// Sending to a worker of this service by its id. A frame goes over the
/// pooled link, or over a new one, relayed if need be, if there is none or
/// the pooled one closes. One that is too large for a frame fits no link,
/// so no other is opened for it.
impl Mesh {
    /// Sends a state frame to worker `to`, if a link takes it.
    pub(crate) fn send_state(self: &Arc<Self>, to: WorkerId, frame: StateFrame) {
        self.send_frame(to, Frame::State(frame));
    }

    /// Sends `frame` to worker `to`, if a link takes it.
    pub(crate) fn send_frame(self: &Arc<Self>, to: WorkerId, frame: Frame) {
        let mesh = self.clone();
        self.driver.spawn(async move {
            let _ = mesh.deliver(to, &frame, None).await;
        });
    }

    /// Sends `frame`, which goes to every worker, to worker `to` over the
    /// link [`Mesh::question_link`] gives. If no link takes it, it is not
    /// sent. That is counted, with why ([`Unsent`]), and `failed` is
    /// called.
    pub(crate) fn send_question(self: &Arc<Self>, to: WorkerId, frame: Frame, failed: Failed) {
        let mesh = self.clone();
        self.driver.spawn(async move {
            let why = match mesh.question_link(to).await {
                Ok(link) => match link.post(&frame) {
                    Ok(()) => return mesh.unsent.sent(to),
                    Err(why) => why.message,
                },
                Err(why) => why.message,
            };
            mesh.unsent.noted(to, why);
            failed();
        });
    }

    /// Sends a state frame to worker `to`, and calls `failed` when no link
    /// takes it.
    pub(crate) fn send_state_or(self: &Arc<Self>, to: WorkerId, frame: StateFrame, failed: Failed) {
        let mesh = self.clone();
        self.driver.spawn(async move {
            if mesh.deliver(to, &Frame::State(frame), None).await.is_err() {
                failed();
            }
        });
    }

    /// Sends a hold frame to worker `to`, as [`send_to`](Self::send_to)
    /// does.
    pub(crate) fn send_hold(
        self: &Arc<Self>,
        to: WorkerId,
        frame: HoldFrame,
        failed: Option<Failed>,
    ) {
        self.send_to(to, Frame::Hold(frame), failed);
    }

    /// Sends a blob frame to worker `to`, as [`send_to`](Self::send_to)
    /// does.
    pub(crate) fn send_blob(
        self: &Arc<Self>,
        to: WorkerId,
        frame: BlobFrame,
        failed: Option<Failed>,
    ) {
        self.send_to(to, Frame::Blob(frame), failed);
    }

    /// Sends `frame` to worker `to`: at once over the pooled link, or from
    /// a task. A task calls `failed`, if given, when no link takes the
    /// frame: never the caller, which may hold a lock that it needs. Tests
    /// count each frame that no link took.
    fn send_to(self: &Arc<Self>, to: WorkerId, frame: Frame, failed: Option<Failed>) {
        let pooled = self.pool.lock().expect("pool lock").open(to);
        let refused = match pooled.map(|link| (link.post(&frame), link)) {
            Some((Ok(()), _link)) => {
                #[cfg(test)]
                self.sent_hold(&frame, &_link);
                return;
            }
            Some((Err(why), link)) => Some((why, link)),
            None => None,
        };
        let mesh = self.clone();
        self.driver.spawn(async move {
            let undelivered = mesh.deliver(to, &frame, refused).await.is_err();
            #[cfg(test)]
            if undelivered {
                (mesh.undelivered.lock().expect("undelivered lock")).push(frame);
            }
            if undelivered && let Some(failed) = failed {
                failed();
            }
        });
    }

    /// Posts `frame` on a link to worker `to`. `refused` is the link that
    /// did not take it already, and why.
    async fn deliver(
        self: &Arc<Self>,
        to: WorkerId,
        frame: &Frame,
        refused: Option<(Failure, Arc<Link>)>,
    ) -> Result<(), Failure> {
        let (why, link) = match refused {
            Some(refused) => refused,
            None => {
                let link = self.member_link(to).await?;
                match link.post(frame) {
                    Ok(()) => {
                        #[cfg(test)]
                        self.sent_hold(frame, &link);
                        return Ok(());
                    }
                    Err(why) => (why, link),
                }
            }
        };
        let _took = follow(frame, why, link, || self.member_link(to)).await?;
        #[cfg(test)]
        self.sent_hold(frame, &_took);
        Ok(())
    }

    /// Notes that a hold frame went on `link` (tests only).
    #[cfg(test)]
    fn sent_hold(&self, frame: &Frame, link: &Link) {
        if matches!(frame, Frame::Hold(_)) {
            let seen = crate::mesh::HoldLinkSeen::Sent {
                to: link.worker,
                link: link.id,
            };
            self.hold_links.lock().expect("hold links lock").push(seen);
        }
    }
}

/// A link that takes frames, and that closes.
trait Way {
    fn post(&self, frame: &Frame) -> Result<(), Failure>;
    fn gone(&self) -> impl Future<Output = ()> + Send;
}

impl Way for Arc<Link> {
    fn post(&self, frame: &Frame) -> Result<(), Failure> {
        Link::post(self, frame)
    }

    fn gone(&self) -> impl Future<Output = ()> + Send {
        Link::gone(self)
    }
}

/// `link` refused `frame` for `why`. If it refused as it closes, the frame
/// goes over the link that `next` gives once it is gone. That one may be
/// closing too, as another link to the same worker that broke with it:
/// each that refuses the frame as it closes is followed by the next, until
/// one takes it, or `next` fails, as when no link opens. Returns the link
/// that took it.
async fn follow<W: Way, N: Future<Output = Result<W, Failure>>>(
    frame: &Frame,
    mut why: Failure,
    mut link: W,
    mut next: impl FnMut() -> N,
) -> Result<W, Failure> {
    while why.kind == FailureKind::Unavailable {
        link.gone().await;
        let to = next().await?;
        match to.post(frame) {
            Ok(()) => return Ok(to),
            Err(refused) => (why, link) = (refused, to),
        }
    }
    Err(why)
}

impl Link {
    /// Queues a frame. Fails if it is too large or the link is closed. A
    /// frame too large that nobody waits for is a fault too.
    pub(crate) fn post(&self, frame: &Frame) -> Result<(), Failure> {
        self.post_then(frame, None)
    }

    /// Queues a frame, and calls `written` once the connection has taken
    /// it. `written` is dropped, uncalled, if the link closes first.
    pub(crate) fn post_then(&self, frame: &Frame, written: Option<Written>) -> Result<(), Failure> {
        let bytes = wire::encode(frame)?;
        let size = bytes.len();
        if size > MAX_FRAME {
            let about = about(frame);
            if about.tells != Tells::Caller {
                let so = format!("worker {} does not get it", self.worker);
                (self.oversized).refused(&about.what, self.worker, about.which, size, &so);
            }
            return Err(Failure::new(
                FailureKind::Failed,
                too_large(&about.what, size),
            ));
        }
        if self.oversized.stands.load(Ordering::Relaxed) {
            let about = about(frame);
            if about.tells == Tells::Program {
                (self.oversized).fits(&about.what, self.worker, &about.which);
            }
        }
        self.queues.main.fetch_add(size, Ordering::Relaxed);
        self.out.send(Outgoing { bytes, written }).map_err(|_| {
            self.queues.main.fetch_sub(size, Ordering::Relaxed);
            self.ended();
            Failure::new(FailureKind::Unavailable, "the link closed")
        })
    }

    /// Queues the frames of one large item on the bulk queue. They go out
    /// in order, one at a time, whenever no other frame waits, so that the
    /// item does not hold up calls on the link. Fails if a frame is too
    /// large, the bulk queue is full or the link is closed.
    pub(crate) fn post_bulk(&self, frames: &[Frame]) -> Result<(), Failure> {
        let mut pieces = VecDeque::with_capacity(frames.len());
        let mut bytes = 0;
        for frame in frames {
            let encoded = wire::encode(frame)?;
            if encoded.len() > MAX_FRAME {
                return Err(Failure::new(
                    FailureKind::Failed,
                    too_large(&about(frame).what, encoded.len()),
                ));
            }
            bytes += encoded.len();
            pieces.push_back(encoded);
        }
        let queued = self.queues.bulk.fetch_add(bytes, Ordering::Relaxed);
        if queued + bytes > MAX_BULK {
            self.queues.bulk.fetch_sub(bytes, Ordering::Relaxed);
            return Err(Failure::new(
                FailureKind::Unavailable,
                "the link's bulk queue is full",
            ));
        }
        self.bulk.send(Bulk { pieces }).map_err(|_| {
            self.queues.bulk.fetch_sub(bytes, Ordering::Relaxed);
            self.ended();
            Failure::new(FailureKind::Unavailable, "the link closed")
        })
    }

    /// Sends the request that `frame` makes of its id, and waits for its
    /// answer. A link that drains takes no new request (protocol.md,
    /// section 9.2).
    pub(super) async fn request(
        &self,
        frame: impl FnOnce(u64) -> Frame,
        presenting: Option<&Presenting>,
        deadline: Deadline,
    ) -> Answer {
        let id = self.next_request.fetch_add(1, Ordering::Relaxed) + 1;
        let (tx, rx) = oneshot::channel();
        self.pending.lock().expect("pending lock").insert(id, tx);
        let posted = self.drain.unless_closing(|| {
            if self.is_closed() {
                return Err(Failure::new(FailureKind::Unavailable, "the link closed"));
            }
            self.post_presenting(frame(id), presenting)
        });
        if let Err(f) = posted {
            self.settle(id);
            return Err(f);
        }
        let answer = self.driver.within(deadline, rx).await;
        self.settle(id);
        match answer {
            Ok(Ok(answer)) => answer,
            Ok(Err(_)) => Err(Failure::new(
                FailureKind::Unavailable,
                format!(
                    "the link to worker {} closed before it answered; whether the call ran is not known",
                    self.worker
                ),
            )),
            Err(_) => Err(Failure::new(
                FailureKind::Timeout,
                format!(
                    "the deadline passed before worker {} answered; whether the call ran is not known",
                    self.worker
                ),
            )),
        }
    }

    /// Takes request `id` out of those that wait for an answer, if it is
    /// there, and returns its waiter: the link's drain may end with it.
    pub(super) fn settle(&self, id: u64) -> Option<oneshot::Sender<Answer>> {
        let waiter = self.pending.lock().expect("pending lock").remove(&id);
        self.drain.step();
        waiter
    }

    /// Answers request `id`.
    pub(super) fn reply(self: &Arc<Self>, id: u64, answer: Answer) {
        let result = answer.map(|(value, handles)| Returned {
            value,
            callables: self.export_all(handles),
        });
        if let Err(f) = self.post(&Frame::Reply(Reply { id, result })) {
            let _ = self.post(&Frame::Reply(Reply { id, result: Err(f) }));
        }
        self.drain.answered();
    }
}

/// A request of the peer's that this worker owes an answer to. Dropped
/// unanswered, as when the task that runs it panics, it answers with a
/// failure: the peer is not left waiting, and the link's drain can end.
pub(super) struct Owed {
    link: Arc<Link>,
    id: u64,
    answered: bool,
}

impl Owed {
    pub(super) fn new(link: &Arc<Link>, id: u64) -> Self {
        Owed {
            link: link.clone(),
            id,
            answered: false,
        }
    }

    /// Answers the request.
    pub(super) fn answer(mut self, answer: Answer) {
        self.answered = true;
        #[cfg(test)]
        if let Some(lost) = lost_answer(&self.link) {
            let link = self.link.clone();
            drop(answer);
            self.link.driver.spawn(async move {
                lost.notified().await;
                link.conn.abort();
            });
            return;
        }
        self.link.reply(self.id, answer);
    }
}

/// The relayed links whose next answer is lost (tests only), by the
/// worker at their other end. The answer waits for its gate, and the link
/// then ends without it, as when a relay fails between the two.
#[cfg(test)]
static LOSES: Mutex<BTreeMap<WorkerId, Gates>> = Mutex::new(BTreeMap::new());

/// The gates of an answer to be lost, as [`lose_next_answer`] gives them.
#[cfg(test)]
type Gates = (Arc<Notify>, Arc<Notify>);

/// The next answer that this worker gives worker `to` over a relayed
/// link is lost (tests only). The first notify is woken once that answer
/// waits, and the second, notified, ends the link without it.
#[cfg(test)]
pub(crate) fn lose_next_answer(to: WorkerId) -> Gates {
    let gates = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    LOSES.lock().expect("loses lock").insert(to, gates.clone());
    gates
}

/// The gate of an answer on `link` that is to be lost, and tells that it
/// waits.
#[cfg(test)]
fn lost_answer(link: &Link) -> Option<Arc<Notify>> {
    if !link.relayed {
        return None;
    }
    let (waits, lost) = LOSES.lock().expect("loses lock").remove(&link.worker)?;
    waits.notify_one();
    Some(lost)
}

impl Drop for Owed {
    fn drop(&mut self) {
        if !self.answered {
            let why = "the call ended without an answer";
            (self.link).reply(self.id, Err(Failure::new(FailureKind::Failed, why)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A link that takes frames or refuses them as it closes, and is gone.
    struct Fake {
        takes: bool,
        took: Arc<AtomicUsize>,
    }

    impl Way for Fake {
        fn post(&self, _: &Frame) -> Result<(), Failure> {
            if !self.takes {
                return Err(Failure::new(FailureKind::Unavailable, "the link closed"));
            }
            self.took.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }

        async fn gone(&self) {}
    }

    /// Two links that broke at once both refuse a frame as they close: it
    /// goes over a third. When no link opens, the request ends with that
    /// failure.
    #[tokio::test]
    async fn a_frame_follows_the_links_that_close_until_one_takes_it() {
        let frame = Frame::Release(crate::wire::Release {
            export: 1,
            count: 1,
        });
        let closing = || Failure::new(FailureKind::Unavailable, "the link closed");
        let took = Arc::new(AtomicUsize::new(0));
        let fake = |takes| Fake {
            takes,
            took: took.clone(),
        };
        let mut links = VecDeque::from([fake(false), fake(true)]);
        let next = || std::future::ready(links.pop_front().ok_or_else(closing));
        let sent = follow(&frame, closing(), fake(false), next).await;
        assert_eq!(sent.map(|_| ()).map_err(|f| f.message), Ok(()));
        assert_eq!(took.load(Ordering::Relaxed), 1);

        let none = || Failure::new(FailureKind::Timeout, "no link opened");
        let mut links = VecDeque::from([fake(false)]);
        let next = || std::future::ready(links.pop_front().ok_or_else(none));
        let sent = follow(&frame, closing(), fake(false), next).await;
        assert_eq!(
            sent.map(|_| ()).map_err(|f| f.message),
            Err("no link opened".to_string())
        );
        assert_eq!(took.load(Ordering::Relaxed), 1);
    }
    use crate::wire::{
        MapEntry, Recovered, RegisterAnswer, RegisterId, RegisterRecord, RegisterReply,
        RegisterRequest, RegisterSeal, RegisterTag,
    };

    const TAG: RegisterTag = RegisterTag {
        epoch: u64::MAX,
        sequence: u64::MAX,
        writer: u64::MAX,
        incarnation: u64::MAX,
        op: u64::MAX,
    };

    /// The largest frames about the largest entry that is taken, with the
    /// longest lineage, for a key with `replicas` replicas that all lost
    /// their state once, as its set grows to that number.
    fn largest(replicas: usize) -> Vec<Frame> {
        let name = "a-name-of-some-length".to_string();
        let key = vec![0xff; 1_000];
        let value = |most| {
            assert!(entry_fits(&name, most - name.len(), most).is_ok());
            assert!(entry_fits(&name, most - name.len() + 1, most).is_err());
            Some(vec![0xff; most - name.len() - key.len()])
        };
        let of_map = value(MAP_MOST);
        let value = value(REGISTER_MOST);
        let lineage = vec![TAG; noxerve_replication::register::LINEAGE];
        let id = RegisterId {
            incarnation: u64::MAX,
            op: u64::MAX,
            attempt: u32::MAX,
        };
        let (set, smaller) = (vec![u64::MAX; replicas], vec![u64::MAX; replicas - 1]);
        let request = |set: &[WorkerId], request| StateMessage::RegisterRequest {
            key: key.clone(),
            set: set.to_vec(),
            request,
        };
        let reply = |answer| StateMessage::RegisterReply {
            key: key.clone(),
            reply: RegisterReply {
                id,
                incarnation: u64::MAX,
                recovered: vec![
                    Recovered {
                        worker: u64::MAX,
                        incarnation: u64::MAX,
                    };
                    replicas
                ],
                from: smaller.clone(),
                answer,
            },
        };
        let entry = MapEntry {
            key: key.clone(),
            counter: u64::MAX,
            writer: u64::MAX,
            incarnation: u64::MAX,
            value: of_map,
        };
        let messages = [
            request(
                &set,
                RegisterRequest::Store {
                    id,
                    epoch: u64::MAX,
                    tag: TAG,
                    value: value.clone(),
                    lineage: lineage.clone(),
                },
            ),
            request(
                &smaller,
                RegisterRequest::Seal {
                    id,
                    epoch: u64::MAX,
                    ballot: TAG,
                    to: set.clone(),
                    tag: TAG,
                    value: value.clone(),
                    lineage: lineage.clone(),
                },
            ),
            request(
                &set,
                RegisterRequest::Install {
                    id,
                    epoch: u64::MAX,
                    tag: TAG,
                    value: value.clone(),
                    lineage: lineage.clone(),
                    adopted: true,
                    from: smaller.clone(),
                },
            ),
            reply(RegisterAnswer::Sealed {
                ballot: TAG,
                promised: TAG,
                to: set.clone(),
                tag: TAG,
                value: value.clone(),
                lineage: lineage.clone(),
                adopted: true,
            }),
            reply(RegisterAnswer::Record {
                unresolved: true,
                record: Box::new(RegisterRecord {
                    epoch: u64::MAX,
                    promised: TAG,
                    set: smaller.clone(),
                    from: smaller.clone(),
                    awaiting: true,
                    moving: set.clone(),
                    sealed: Some(RegisterSeal {
                        ballot: TAG,
                        to: set.clone(),
                        tag: TAG,
                        value: value.clone(),
                        lineage: lineage.clone(),
                        adopted: true,
                    }),
                    ..RegisterRecord::default()
                }),
            }),
            reply(RegisterAnswer::Query {
                tag: TAG,
                value: value.clone(),
                lineage: lineage.clone(),
                adopted: true,
                promised: TAG,
                finished: TAG,
            }),
            reply(RegisterAnswer::Promise {
                tag: TAG,
                value,
                lineage,
                adopted: true,
            }),
            StateMessage::MapRepair {
                delta: vec![entry.clone()],
                digest: vec![0xff; 16 * noxerve_replication::map::BUCKETS],
            },
            StateMessage::WatchBatch {
                id: u64::MAX,
                entries: vec![entry],
                synced: true,
            },
        ];
        let frame = |message| {
            Frame::State(StateFrame {
                name: name.clone(),
                message,
            })
        };
        messages.into_iter().map(frame).collect()
    }

    /// An entry that is taken can go to every replica, and come back from
    /// it, however many a service declares, now or later.
    #[test]
    fn a_frame_carries_every_entry_that_is_taken() {
        for replicas in 1..=noxerve_pkg::MAX_REPLICAS as usize {
            for frame in largest(replicas) {
                let bytes = wire::encode(&frame).unwrap().len();
                assert!(
                    bytes <= MAX_FRAME,
                    "{replicas} replicas: {}, {bytes} bytes",
                    about(&frame).what
                );
            }
        }
    }

    /// A certificate carries every move since the first voter set, and each
    /// seal at most one open tenure for each voter of its set. A hold whose
    /// set grew through every odd size up to 15 still fits one frame.
    #[test]
    fn a_frame_carries_the_moves_of_a_hold() {
        use noxerve_replication::hold::{Ballot, Holder, MoveCertificate, SealedState, Tenure};
        let ids = |n: u64| (0..n).map(|i| u64::MAX - i).collect::<Vec<WorkerId>>();
        let tenure = Tenure {
            token: noxerve_replication::Stamp {
                epoch: u64::MAX,
                sequence: u64::MAX,
            },
            holder: Holder {
                worker: u64::MAX,
                incarnation: u64::MAX,
            },
        };
        let grown = |from: u64| MoveCertificate {
            ballot: Ballot {
                round: u64::MAX,
                mover: u64::MAX,
            },
            from: ids(from),
            to: ids(from + 2),
            seals: (0..from / 2 + 1)
                .map(|_| noxerve_replication::hold::MoveSeal {
                    key: [0xff; 32],
                    trust: u64::MAX,
                    state: SealedState {
                        highest: tenure.token,
                        holder: Some(tenure.holder),
                        released: true,
                        open: vec![tenure; from as usize],
                    },
                    signature: [0xff; 64],
                })
                .collect(),
        };
        let moves: Vec<MoveCertificate> = (1..15).step_by(2).map(grown).collect();
        let frame = Frame::Hold(HoldFrame {
            name: "a".repeat(64),
            key: None,
            message: HoldMessage::Moved(crate::hold::chain_to_wire(&moves)),
        });
        let bytes = wire::encode(&frame).unwrap().len();
        assert!(bytes <= MAX_FRAME / 8, "{bytes} bytes");
    }
}
