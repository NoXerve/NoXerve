//! Leases: the state kind `lease`, run by the runtime library between the
//! workers of a service.
//!
//! A program declares a lease with [`WorkerBuilder::lease`] or
//! [`WorkerBuilder::lease_with`] and opens it with [`Worker::lease`]. The
//! [`Lease`] handle contends for the lease, says whether this worker holds
//! it and under which fencing [`Token`], confirms it, and releases or hands
//! it over:
//!
//! ```no_run
//! use noxerve_runtime::{LeaseEvent, Worker};
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! let worker = Worker::builder("org.example.jobs")
//!     .admit_any() // for a closed network; see WorkerBuilder::admit
//!     .key_file("jobs.key")
//!     .data_dir("jobs-data")
//!     .lease("scheduler")
//!     .start()
//!     .await?;
//! let lease = worker.lease("scheduler")?;
//! let mut news = lease.watch();
//! let token = lease.acquire().await?;
//! println!("holding the scheduler lease under {token:?}");
//! while let Some(token) = lease.held() {
//!     // Act, and send `token` with every effect, for the sink's fence.
//!     # let _ = token;
//!     # break;
//! }
//! if let Ok(LeaseEvent::Lost(token, why)) = news.recv().await {
//!     println!("lost {token:?}: {why:?}");
//! }
//! # Ok(())
//! # }
//! ```
//!
//! The state machines are those of `noxerve-replication`'s
//! [`lease`](noxerve_replication::lease) module: a voter on every worker, a
//! candidate on every worker that contends, and a [`SinkFence`] wherever a
//! holder's effects land. This module carries their messages as
//! [`Frame::Lease`](crate::wire::Frame::Lease) frames, runs the candidate's
//! rounds at the pace [`LeaseOptions::pace`] sets, feeds the voter
//! membership's verdicts, and stores each voter's durable state.
//!
//! # Epochs, not time
//!
//! Every grant carries a new **epoch**, the fencing token. A holder keeps
//! the lease until it lets it go, or until membership declares its
//! lifetime over and a majority of the voters grants a newer epoch to
//! another worker. It then learns that it was superseded, from a confirm
//! round, from the new holder's announcement, or from a sink that refused
//! its effect, and stops ([`LeaseEvent::Lost`]). Until it learns, it still
//! holds the lease in its own eyes: only the sinks' fences keep its late
//! effects out. Nothing in the lease reads a clock; the pace decides only
//! how soon things happen.
//!
//! # Voters
//!
//! The voters are the first `k` workers of the lease's succession order,
//! placement's ranking of the view keyed by the lease's name, with `k` from
//! [`LeaseOptions::voters`] or, by default, `min(5, n)` made odd for a view
//! of `n` workers. The set is **pinned**: once chosen it no longer follows
//! the view, because voter sets taken from two different views could hold
//! two disjoint majorities.
//!
//! - The first worker that contends and knows no pinned set computes it
//!   from its view. It waits until its view holds the members its join
//!   answer listed, and at least [`LeaseOptions::voters`] workers when that
//!   is set.
//! - Every request carries the candidate's voter set. A voter takes the set
//!   of the first grant it accepts as its pin, stores it with its durable
//!   state, and answers requests that name another set with its own, which
//!   the candidate then uses.
//! - Every worker advertises the set it is pinned to in its membership
//!   metadata, so a worker that joins later learns it before it contends.
//!
//! A voter that leaves the group, or fails, still counts: the lease stays
//! available while a majority of the pinned voters is up.
//!
//! A voter learns which lifetime of a worker runs now from the incarnation
//! in the worker's handshake, and which have ended from membership: a
//! worker declared dead or gone. A suspicion alone ends nothing.
//!
//! # Durable state
//!
//! With a data directory ([`WorkerBuilder::data_dir`]), each voter stores
//! its [`VoterDurable`](noxerve_replication::lease::VoterDurable) and its
//! pinned set in `leases/<name in hex>` there, writing a temporary file,
//! syncing it, renaming it over the old one and syncing the directory,
//! before its answer leaves. Its decisions are taken
//! one at a time; the write runs on a blocking thread, outside every lock,
//! and a voter whose write fails keeps its old state and answers nothing. A
//! worker that starts with stored state votes at once.
//!
//! A worker without a data directory does not vote: it answers every
//! request with `recovering`. A voter that forgets the newest epoch it
//! granted could help grant an older one, and epochs must only grow.
//!
//! [`WorkerBuilder::lease`]: crate::WorkerBuilder::lease
//! [`WorkerBuilder::lease_with`]: crate::WorkerBuilder::lease_with
//! [`WorkerBuilder::data_dir`]: crate::WorkerBuilder::data_dir
//! [`Worker::lease`]: crate::Worker::lease

mod desk;

use std::collections::VecDeque;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use noxerve_membership::Event as MemberEvent;
use noxerve_membership::Status;
use noxerve_placement::WorkerId;
use noxerve_replication::Incarnation;
use noxerve_replication::lease::{
    LeaseCandidate, LeaseConfig, LeaseEvent as MachineEvent, LeaseReply, LeaseRequest, Output,
    PeerMessage, RoundId, StopReason, Verdict, succession,
};
pub use noxerve_replication::lease::{Refusal, SinkFence, SinkRefusal};
use tokio::sync::{Notify, broadcast};

use self::desk::{Decision, Desk, FileStore, Stored, VoterStore};
use crate::mesh::{Link, Mesh};
use crate::wire::{
    self, LeaseFrame, LeaseMessage, LeasePeer, LeaseRefusal, LeaseRound, LeaseToken,
};
use crate::worker::WorkerError;

/// A fencing token: a new epoch for every grant of a lease. Send it with
/// every effect of the holder, so that a [`SinkFence`] can refuse the
/// effects of a former holder.
pub type Token = noxerve_replication::Stamp;

/// How this worker runs a lease. All counts are of this worker's own
/// rounds, so the options may differ from worker to worker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LeaseOptions {
    pace: Duration,
    step: u32,
    confirm_every: u32,
    stop_after: u32,
    voters: Option<usize>,
}

impl Default for LeaseOptions {
    fn default() -> Self {
        Self {
            pace: Duration::from_millis(100),
            step: 2,
            confirm_every: 5,
            stop_after: 20,
            voters: None,
        }
    }
}

impl LeaseOptions {
    /// The defaults: a round every 100 ms; a wait of 2 rounds per place of
    /// the succession order before an attempt; a confirm round every 5
    /// rounds while holding, and a stop after 20 rounds without a
    /// successful one; voters `min(5, n)` made odd.
    pub fn new() -> Self {
        Self::default()
    }

    /// The time between two of this worker's rounds: the pace of its own
    /// loop. It decides how soon things happen, never whether they are
    /// safe.
    pub fn pace(mut self, pace: Duration) -> Self {
        self.pace = pace;
        self
    }

    /// Rounds a candidate waits per place of its rank in the succession
    /// order before an attempt.
    pub fn step(mut self, rounds: u32) -> Self {
        self.step = rounds;
        self
    }

    /// Rounds between the holder's confirm rounds; 0 for none but those
    /// [`Lease::confirm`] asks for.
    pub fn confirm_every(mut self, rounds: u32) -> Self {
        self.confirm_every = rounds;
        self
    }

    /// Rounds without a successful confirm after which the holder stops on
    /// its own, and without a question after which a local client loses
    /// the lease it holds through this worker; 0 for never. Must exceed
    /// [`confirm_every`](Self::confirm_every).
    pub fn stop_after(mut self, rounds: u32) -> Self {
        self.stop_after = rounds;
        self
    }

    /// The number of voters, odd. By default `min(5, n)`, made odd, for the
    /// `n` workers in the view of the worker that pins the voter set. When
    /// set, the voter set is chosen only once the view holds at least that
    /// many workers.
    pub fn voters(mut self, voters: usize) -> Self {
        self.voters = Some(voters);
        self
    }

    pub(crate) fn stop_rounds(&self) -> u64 {
        u64::from(self.stop_after)
    }

    fn config(&self, voters: Vec<WorkerId>) -> Result<LeaseConfig, String> {
        LeaseConfig::new(voters)
            .map(|c| c.with_step(u64::from(self.step)))
            .and_then(|c| c.with_confirm(u64::from(self.confirm_every), u64::from(self.stop_after)))
            .map_err(|e| e.to_string())
    }

    pub(crate) fn check(&self) -> Result<(), String> {
        self.config(vec![0])?;
        if self.pace.is_zero() {
            return Err("a lease needs a pace above zero".into());
        }
        match self.voters {
            Some(k) if k == 0 || k % 2 == 0 => {
                Err(format!("a lease needs an odd number of voters, not {k}"))
            }
            _ => Ok(()),
        }
    }
}

/// Why this worker no longer holds a lease it held.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LostReason {
    /// A newer epoch exists: another worker was granted the lease.
    Superseded,
    /// A voter knows newer state than this worker's.
    Behind,
    /// Membership suspected this worker; it asks again at once.
    Suspected,
    /// No confirm round succeeded in [`LeaseOptions::stop_after`] rounds.
    Unconfirmed,
    /// It released the lease.
    Released,
    /// It handed the lease over.
    HandedOver,
    /// The worker stopped.
    Stopped,
}

impl From<StopReason> for LostReason {
    fn from(r: StopReason) -> Self {
        match r {
            StopReason::Superseded => Self::Superseded,
            StopReason::Behind => Self::Behind,
            StopReason::Suspected => Self::Suspected,
            StopReason::Unconfirmed => Self::Unconfirmed,
            StopReason::Released => Self::Released,
            StopReason::HandingOver { .. } => Self::HandedOver,
        }
    }
}

/// What a [`Lease::watch`] stream reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LeaseEvent {
    /// This worker holds the lease under the token, and may act.
    Held(Token),
    /// A majority of the voters answered that the token is still theirs
    /// and this worker's.
    Confirmed(Token),
    /// This worker no longer holds the lease it held under the token.
    Lost(Token, LostReason),
    /// Another worker said it holds the lease under the token.
    Holder(WorkerId, Token),
}

/// Why a lease operation failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum LeaseError {
    /// The voters refused this worker's attempt; the most telling reason.
    #[error("the voters refused: {0:?}")]
    Refused(Refusal),
    /// No majority of the voters answered the round.
    #[error("no majority of the voters answered")]
    NoMajority,
    /// This worker does not hold the lease.
    #[error("this worker does not hold the lease")]
    NotHeld,
    /// The worker stopped.
    #[error("the worker stopped")]
    Stopped,
}

/// A declared lease, opened with [`Worker::lease`](crate::Worker::lease).
/// See the [module documentation](self).
#[derive(Clone)]
pub struct Lease {
    mesh: Arc<Mesh>,
    rt: Arc<LeaseRt>,
}

impl std::fmt::Debug for Lease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Lease")
            .field("name", &self.rt.name)
            .finish_non_exhaustive()
    }
}

impl Lease {
    pub(crate) fn new(mesh: Arc<Mesh>, rt: Arc<LeaseRt>) -> Self {
        Self { mesh, rt }
    }

    /// The lease's name.
    pub fn name(&self) -> &str {
        &self.rt.name
    }

    /// Contends for the lease until this worker holds it, and returns its
    /// token. The worker stays a contender until it releases or hands over
    /// the lease: if it loses the lease, it asks again. To give up waiting,
    /// drop the future: the worker stops contending unless something else
    /// keeps it a contender.
    pub async fn acquire(&self) -> Result<Token, LeaseError> {
        {
            let mut st = self.rt.lock();
            if st.stopped {
                return Err(LeaseError::Stopped);
            }
            st.contend = true;
            if let Some(t) = LeaseRt::holding(&st) {
                return Ok(t);
            }
            st.acquiring += 1;
        }
        let _busy = Busy {
            rt: &self.rt,
            trying: false,
        };
        self.rt.wake.notify_one();
        self.wait_until(|_| None).await
    }

    /// Makes one attempt at once, and returns the token if it succeeds; why
    /// the voters refused; or [`LeaseError::NoMajority`] if no majority
    /// answered within the attempt's rounds. The worker contends only for
    /// this attempt, unless it is already a contender.
    pub async fn try_acquire(&self) -> Result<Token, LeaseError> {
        let failures = {
            let mut st = self.rt.lock();
            if st.stopped {
                return Err(LeaseError::Stopped);
            }
            if let Some(t) = LeaseRt::holding(&st) {
                return Ok(t);
            }
            st.keep |= st.contend;
            st.contend = true;
            st.trying += 1;
            st.kick = true;
            self.rt.refresh(&self.mesh, &mut st);
            self.rt.kick(&self.mesh, &mut st);
            st.failures
        };
        let _busy = Busy {
            rt: &self.rt,
            trying: true,
        };
        self.rt.wake.notify_one();
        self.wait_until(move |st| {
            (st.failures > failures).then_some(match st.last_failure {
                Some(r) => LeaseError::Refused(r),
                None => LeaseError::NoMajority,
            })
        })
        .await
    }

    /// Waits until this worker holds the lease, or `fail` says why not.
    async fn wait_until(
        &self,
        fail: impl Fn(&RtState) -> Option<LeaseError>,
    ) -> Result<Token, LeaseError> {
        loop {
            let changed = self.rt.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            {
                let st = self.rt.lock();
                if st.stopped {
                    return Err(LeaseError::Stopped);
                }
                if let Some(t) = LeaseRt::holding(&st) {
                    return Ok(t);
                }
                if let Some(e) = fail(&st) {
                    return Err(e);
                }
            }
            changed.await;
        }
    }

    /// The token under which this worker holds the lease, as far as it
    /// knows now, or `None`. Check it before every action, and send the
    /// token with the action: a newer holder may exist that this worker
    /// has not heard of yet, and only a sink's fence refuses its effects.
    pub fn held(&self) -> Option<Token> {
        LeaseRt::holding(&self.rt.lock())
    }

    /// Asks a majority of the voters now whether this worker's token is
    /// still their newest and this worker's; returns the token once they
    /// answer yes. Narrows, before an effect on a sink that cannot check
    /// tokens, the time in which a newer holder may exist unknown to this
    /// worker; it cannot close it. [`LeaseError::NotHeld`] if this worker
    /// does not hold the lease, or stops holding it meanwhile.
    pub async fn confirm(&self) -> Result<Token, LeaseError> {
        let (token, confirmed) = {
            let mut st = self.rt.lock();
            let Some(token) = LeaseRt::holding(&st) else {
                return Err(LeaseError::NotHeld);
            };
            let out = st.candidate.as_mut().map(LeaseCandidate::confirm);
            let confirmed = st.confirmed;
            self.rt.run(&self.mesh, &mut st, out.unwrap_or_default());
            (token, confirmed)
        };
        loop {
            let changed = self.rt.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            {
                let st = self.rt.lock();
                if LeaseRt::holding(&st) != Some(token) {
                    return Err(LeaseError::NotHeld);
                }
                if st.confirmed > confirmed {
                    return Ok(token);
                }
            }
            changed.await;
        }
    }

    /// Takes in a token learned elsewhere, such as the newest token a sink
    /// names when it refuses an effect: if it is newer than this worker's,
    /// this worker stops holding the lease ([`LostReason::Superseded`]).
    pub fn observe(&self, token: Token) {
        let mut st = self.rt.lock();
        if let Some(c) = st.candidate.as_mut() {
            let out = c.observe(token);
            self.rt.run(&self.mesh, &mut st, out);
        }
    }

    /// The holder this worker knows of: itself, or the worker that last
    /// announced the newest epoch, until it announces that it stopped.
    pub fn holder(&self) -> Option<(WorkerId, Token)> {
        let st = self.rt.lock();
        if let Some(t) = LeaseRt::holding(&st) {
            return Some((self.rt.me, t));
        }
        st.holder
    }

    /// The pinned voter set this worker uses, once it knows one.
    pub fn voters(&self) -> Option<Vec<WorkerId>> {
        self.rt.lock().voters.clone()
    }

    /// A stream of [`LeaseEvent`]s from now on. A subscriber that falls
    /// more than 256 events behind loses the oldest.
    pub fn watch(&self) -> broadcast::Receiver<LeaseEvent> {
        self.rt.events.subscribe()
    }

    /// Stops contending, and if this worker holds the lease, stops acting
    /// under it and releases it, so that another contender can be granted
    /// it at once. Returns once a majority of the voters took the release;
    /// [`LeaseError::NoMajority`] if none did within the round, in which
    /// case this worker releases it again whenever a contender reports a
    /// voter that still names it; [`LeaseError::NotHeld`] if this worker
    /// did not hold it.
    pub async fn release(&self) -> Result<(), LeaseError> {
        self.give_up(None).await
    }

    /// Stops acting under the lease and hands it over to worker `to`: the
    /// voters reserve it for `to`, which then takes it at once under the
    /// next epoch. This worker stops contending; `to` contends from then
    /// on, as if it had called [`acquire`](Self::acquire). Fails with
    /// [`LeaseError::NoMajority`] if no majority of the voters reserved it
    /// within the round.
    pub async fn handover(&self, to: WorkerId) -> Result<(), LeaseError> {
        self.give_up(Some(to)).await
    }

    async fn give_up(&self, to: Option<WorkerId>) -> Result<(), LeaseError> {
        let let_go = {
            let mut st = self.rt.lock();
            st.contend = false;
            if LeaseRt::holding(&st).is_none() {
                // An attempt still under way is given up, so that it
                // cannot win a lease this worker no longer wants.
                if let Some(c) = st.candidate.as_mut() {
                    let out = c.abandon();
                    self.rt.run(&self.mesh, &mut st, out);
                }
                return Err(LeaseError::NotHeld);
            }
            let c = st.candidate.as_mut().expect("a holder has a candidate");
            let out = match to {
                Some(to) => c.hand_over(to),
                None => c.release(),
            };
            let let_go = st.let_go;
            self.rt.run(&self.mesh, &mut st, out);
            let_go
        };
        self.rt.wake.notify_one();
        loop {
            let changed = self.rt.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            {
                let st = self.rt.lock();
                if st.let_go > let_go {
                    return Ok(());
                }
                if st.stopped {
                    return Err(LeaseError::Stopped);
                }
                if st.candidate.as_ref().is_none_or(|c| !c.is_releasing()) {
                    return Err(LeaseError::NoMajority);
                }
            }
            changed.await;
        }
    }
}

// ---------------------------------------------------------------------------
// The runtime side
// ---------------------------------------------------------------------------

/// Rounds a worker that joined waits for its view to hold the members its
/// join answer listed, before it may pin a voter set anyway.
const SETTLE_ROUNDS: u64 = 150;

/// One declared lease on one worker: its voter, its candidate and its
/// rounds.
pub(crate) struct LeaseRt {
    /// This lease, to hand to the tasks it starts.
    this: Weak<LeaseRt>,
    name: String,
    options: LeaseOptions,
    me: WorkerId,
    /// This start's incarnation: names the candidate's rounds.
    incarnation: Incarnation,
    /// The voter.
    desk: Desk,
    /// The members the join answer listed: the voter set is not chosen
    /// before they are in the view.
    admitted: Vec<WorkerId>,
    state: Mutex<RtState>,
    /// The pinned set, advertised in membership metadata. Kept apart from
    /// `state`, so that reading the metadata never waits for the lease.
    advert: Mutex<Option<Vec<WorkerId>>>,
    /// Rounds this worker ran.
    rounds: AtomicU64,
    /// Notified after every round.
    ticked: Notify,
    changed: Notify,
    wake: Notify,
    events: broadcast::Sender<LeaseEvent>,
}

struct RtState {
    /// The voter set this worker's candidate uses.
    voters: Option<Vec<WorkerId>>,
    candidate: Option<LeaseCandidate>,
    /// The voter set the candidate was built with.
    cand_voters: Vec<WorkerId>,
    contend: bool,
    acquiring: usize,
    trying: usize,
    keep: bool,
    /// A `try_acquire` waits for its attempt to start.
    kick: bool,
    stopped: bool,
    /// The holder another worker announced, with the newest epoch.
    holder: Option<(WorkerId, Token)>,
    /// The refusals the current attempt got.
    refusals: Vec<Refusal>,
    attempting: bool,
    failures: u64,
    last_failure: Option<Refusal>,
    /// Releases and handovers a majority took.
    let_go: u64,
    /// Confirm rounds a majority answered.
    confirmed: u64,
    held: Option<Token>,
    conflict: bool,
}

impl RtState {
    fn busy(&self) -> usize {
        self.acquiring + self.trying
    }
}

/// Counts a waiting `acquire` or `try_acquire`. When the last one ends
/// without the lease, the worker stops contending, unless it was a
/// contender before.
struct Busy<'a> {
    rt: &'a LeaseRt,
    trying: bool,
}

impl Drop for Busy<'_> {
    fn drop(&mut self) {
        let mut st = self.rt.lock();
        if self.trying {
            st.trying -= 1;
        } else {
            st.acquiring -= 1;
        }
        if LeaseRt::holding(&st).is_none() && st.busy() == 0 && !st.keep {
            st.contend = false;
        }
        if st.trying == 0 {
            st.keep = false;
            st.kick = false;
        }
    }
}

/// What a voter answers.
enum Answer {
    Reply(LeaseReply),
    Voters(Vec<WorkerId>),
}

impl LeaseRt {
    /// The lease `name` on worker `me` at its incarnation, with the voter's
    /// state loaded from `data_dir` if there is one.
    pub(crate) fn new(
        name: &str,
        options: LeaseOptions,
        (me, incarnation): (WorkerId, Incarnation),
        data_dir: Option<&Path>,
        admitted: Vec<WorkerId>,
    ) -> Result<Arc<Self>, WorkerError> {
        let file = data_dir.map(|d| d.join("leases").join(hex(name.as_bytes())));
        let stored = match &file {
            None => None,
            Some(path) => match std::fs::read(path) {
                Ok(bytes) => {
                    let stored: Stored = wire::from_cbor(&bytes).map_err(|f| {
                        WorkerError::Invalid(format!("{}: {}", path.display(), f.message))
                    })?;
                    // Another worker's state: this worker never voted.
                    (stored.worker == me).then(|| (stored.durable(), stored.voters))
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => return Err(e.into()),
            },
        };
        let pinned = stored.as_ref().and_then(|(_, p)| p.clone());
        let store = file.map(|f| Arc::new(FileStore(f)) as Arc<dyn VoterStore>);
        let (events, _) = broadcast::channel(256);
        Ok(Arc::new_cyclic(|this| Self {
            this: this.clone(),
            name: name.to_string(),
            options,
            me,
            incarnation,
            desk: Desk::new(me, store, stored),
            admitted,
            state: Mutex::new(RtState {
                voters: pinned.clone(),
                candidate: None,
                cand_voters: Vec::new(),
                contend: false,
                acquiring: 0,
                trying: 0,
                keep: false,
                kick: false,
                stopped: false,
                holder: None,
                refusals: Vec::new(),
                attempting: false,
                failures: 0,
                last_failure: None,
                let_go: 0,
                confirmed: 0,
                held: None,
                conflict: false,
            }),
            advert: Mutex::new(pinned),
            rounds: AtomicU64::new(0),
            ticked: Notify::new(),
            changed: Notify::new(),
            wake: Notify::new(),
            events,
        }))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, RtState> {
        self.state.lock().expect("lease lock")
    }

    /// The lease's name.
    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    /// This worker's id.
    pub(crate) fn me(&self) -> WorkerId {
        self.me
    }

    /// The options this worker runs the lease with.
    pub(crate) fn options(&self) -> &LeaseOptions {
        &self.options
    }

    /// Rounds this worker ran so far.
    pub(crate) fn rounds(&self) -> u64 {
        self.rounds.load(Ordering::Relaxed)
    }

    /// Waits for this worker's next round.
    pub(crate) async fn next_round(&self) {
        self.ticked.notified().await;
    }

    /// A stream of the lease's events, as [`Lease::watch`] gives.
    pub(crate) fn subscribe(&self) -> broadcast::Receiver<LeaseEvent> {
        self.events.subscribe()
    }

    /// The membership metadata entry that advertises the pinned set.
    pub(crate) fn advert(&self) -> Option<(String, String)> {
        let pinned = self.advert.lock().expect("advert lock").clone()?;
        Some((
            format!("{}{}", wire::META_LEASE, self.name),
            ids_text(&pinned),
        ))
    }

    fn holding(st: &RtState) -> Option<Token> {
        if st.stopped {
            return None;
        }
        st.candidate.as_ref()?.holding()
    }

    /// Stops the lease on this worker: it no longer holds it, contends or
    /// votes. Nothing is sent.
    pub(crate) fn stop(&self) {
        let mut st = self.lock();
        st.stopped = true;
        if let Some(t) = st.held.take() {
            let _ = self.events.send(LeaseEvent::Lost(t, LostReason::Stopped));
        }
        st.candidate = None;
        drop(st);
        self.changed.notify_waiters();
        self.ticked.notify_waiters();
    }

    /// Takes in a membership event: the voter's verdicts on other workers'
    /// lifetimes, and a suspicion of this worker's own, which stops it
    /// holding the lease until it is granted again.
    pub(crate) fn member_event(&self, mesh: &Arc<Mesh>, event: &MemberEvent) {
        match *event {
            MemberEvent::Joined(id) | MemberEvent::Recovered(id) => {
                self.desk.verdict(id, Verdict::Alive);
            }
            MemberEvent::Suspected(id) => self.desk.verdict(id, Verdict::Suspect),
            MemberEvent::Died(id) | MemberEvent::Left(id) => {
                self.desk.verdict(id, Verdict::Dead);
            }
            MemberEvent::Refuted { .. } => {
                let mut st = self.lock();
                if let Some(c) = st.candidate.as_mut() {
                    let out = c.suspected();
                    self.run(mesh, &mut st, out);
                }
            }
            MemberEvent::Updated(_) => {}
        }
    }

    /// Takes in that worker `member` runs incarnation `incarnation` now, as
    /// its handshake said.
    pub(crate) fn lifetime(&self, member: WorkerId, incarnation: Incarnation) {
        self.desk.lifetime(member, incarnation);
    }

    /// Runs this worker's rounds until it stops.
    pub(crate) async fn drive(self: Arc<Self>, mesh: Weak<Mesh>) {
        let mut every = tokio::time::interval(self.options.pace);
        every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            let woken = self.wake.notified();
            tokio::select! {
                _ = every.tick() => {
                    let Some(m) = mesh.upgrade() else { break };
                    self.round(&m);
                }
                () = woken => {
                    let Some(m) = mesh.upgrade() else { break };
                    self.look(&m);
                }
            }
        }
    }

    /// One round: the candidate's, if it contends or has a round under
    /// way.
    fn round(&self, mesh: &Arc<Mesh>) {
        self.rounds.fetch_add(1, Ordering::Relaxed);
        let mut st = self.lock();
        if !st.stopped {
            self.refresh(mesh, &mut st);
            self.kick(mesh, &mut st);
            let active = st.contend || st.candidate.as_ref().is_some_and(|c| !c.is_idle());
            match st.candidate.as_mut() {
                Some(c) if active => {
                    let out = c.tick();
                    self.run(mesh, &mut st, out);
                }
                _ => self.after(&mut st),
            }
        }
        drop(st);
        self.ticked.notify_waiters();
    }

    /// Between rounds: takes in what changed, without taking a round.
    fn look(&self, mesh: &Arc<Mesh>) {
        let mut st = self.lock();
        if st.stopped {
            return;
        }
        self.refresh(mesh, &mut st);
        self.kick(mesh, &mut st);
        self.after(&mut st);
    }

    /// Starts the attempt a `try_acquire` waits for, once there is a
    /// candidate free to make it.
    fn kick(&self, mesh: &Arc<Mesh>, st: &mut RtState) {
        if !st.kick {
            return;
        }
        let out = match st.candidate.as_mut() {
            // Ask now, as a successor does, rather than after the rank's
            // wait.
            Some(c) if c.is_idle() => c.handle_peer(
                self.me,
                PeerMessage::TakeOver {
                    token: Token::default(),
                },
            ),
            _ => return,
        };
        st.kick = false;
        self.run(mesh, st, out);
    }

    /// Learns a pinned voter set, pins one if this worker contends and none
    /// is known, and keeps the candidate in line with the set and the view.
    fn refresh(&self, mesh: &Arc<Mesh>, st: &mut RtState) {
        if st.voters.is_none() {
            st.voters = self.advertised(mesh);
        }
        let view = mesh.view();
        if st.voters.is_none() && st.contend && self.settled(&view) {
            let order = succession(mesh.salt(), &view, self.name.as_bytes());
            let n = order.len();
            let k = match self.options.voters {
                Some(k) => k,
                None => {
                    let k = n.clamp(1, 5);
                    if k.is_multiple_of(2) { k - 1 } else { k }
                }
            };
            if n >= k {
                let mut set: Vec<WorkerId> = order.into_iter().take(k).collect();
                set.sort_unstable();
                st.voters = Some(set);
            }
        }
        let Some(voters) = st.voters.clone() else {
            return;
        };
        let rank = succession(mesh.salt(), &view, self.name.as_bytes())
            .iter()
            .position(|&w| w == self.me)
            .unwrap_or(view.members().len()) as u32;
        let stale = st
            .candidate
            .as_ref()
            .is_some_and(|c| c.is_idle() && (c.rank() != rank || st.cand_voters != voters));
        if st.candidate.is_none() || stale {
            let Ok(config) = self.options.config(voters.clone()) else {
                return;
            };
            let mut candidate = LeaseCandidate::new(self.me, self.incarnation, config, rank);
            if let Some(earlier) = &st.candidate {
                candidate.continue_from(earlier);
            }
            st.cand_voters = voters;
            st.candidate = Some(candidate);
        }
    }

    /// Whether the view has settled enough to choose a voter set from it,
    /// or to take a worker it does not hold for gone.
    fn settled(&self, view: &noxerve_placement::View) -> bool {
        let members = view.members();
        let listed = self.admitted.iter().all(|w| members.contains(w));
        let enough = members.len() >= self.options.voters.unwrap_or(1);
        enough && (listed || self.rounds() >= SETTLE_ROUNDS)
    }

    /// The voter set another member advertises, if any; the one most of
    /// them advertise if they disagree.
    fn advertised(&self, mesh: &Arc<Mesh>) -> Option<Vec<WorkerId>> {
        let key = format!("{}{}", wire::META_LEASE, self.name);
        let mut counts: Vec<(Vec<WorkerId>, usize)> = Vec::new();
        for text in mesh.peer_meta(&key) {
            let Some(set) = parse_ids(&text) else {
                continue;
            };
            match counts.iter_mut().find(|(s, _)| *s == set) {
                Some((_, n)) => *n += 1,
                None => counts.push((set, 1)),
            }
        }
        counts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        counts.into_iter().next().map(|(s, _)| s)
    }

    /// Carries out what the candidate asked for: sends requests and
    /// messages, hands this worker's own requests to its voter, and reports
    /// events.
    fn run(&self, mesh: &Arc<Mesh>, st: &mut RtState, out: Vec<Output>) {
        let mut queue: VecDeque<Output> = out.into();
        while let Some(o) = queue.pop_front() {
            match o {
                Output::Request(to, request) => {
                    let voters = st.voters.clone().unwrap_or_default();
                    if to == self.me {
                        self.ask_self(mesh, voters, request);
                    } else {
                        self.send(
                            mesh,
                            to,
                            LeaseMessage::Request {
                                voters,
                                request: request_to_wire(request),
                            },
                        );
                    }
                }
                // A worker that no longer contends does not claim the
                // lease from a holder that ranks later, though an attempt
                // of its own may still be under way.
                Output::Peer(_, PeerMessage::Back { .. }) if !st.contend => {}
                Output::Peer(to, message) => {
                    if to == self.me {
                        if let Some(c) = st.candidate.as_mut() {
                            queue.extend(c.handle_peer(self.me, message));
                        }
                    } else {
                        let voters = st.voters.clone().unwrap_or_default();
                        self.send(
                            mesh,
                            to,
                            LeaseMessage::Peer {
                                voters,
                                message: peer_to_wire(message),
                            },
                        );
                    }
                }
                Output::Event(event) => {
                    let unwanted = matches!(event, MachineEvent::Acquired { .. }) && !st.contend;
                    self.event(mesh, st, event);
                    // An attempt that began while the worker contended won
                    // after it stopped: it lets the lease go at once.
                    if unwanted && let Some(c) = st.candidate.as_mut() {
                        queue.extend(c.release());
                    }
                }
            }
        }
        self.after(st);
    }

    /// Hands a request of this worker's candidate to its own voter, in a
    /// task: the voter may have to store first.
    fn ask_self(&self, mesh: &Arc<Mesh>, voters: Vec<WorkerId>, request: LeaseRequest) {
        let Some(rt) = self.this.upgrade() else {
            return;
        };
        let mesh = mesh.clone();
        tokio::spawn(async move {
            let Some(answer) = rt.answer(&mesh, rt.me, &voters, &request).await else {
                return;
            };
            let mut st = rt.lock();
            if st.stopped {
                return;
            }
            match answer {
                Answer::Reply(reply) => rt.take_reply(&mesh, &mut st, rt.me, reply),
                Answer::Voters(set) => rt.adopt(&mesh, &mut st, set),
            }
        });
    }

    fn take_reply(&self, mesh: &Arc<Mesh>, st: &mut RtState, from: WorkerId, reply: LeaseReply) {
        if st.attempting {
            note_refusal(st, &reply);
        }
        match st.candidate.as_mut() {
            Some(c) => {
                let out = c.handle(from, reply);
                self.run(mesh, st, out);
            }
            None => self.after(st),
        }
    }

    /// Notes the end of attempts and wakes whoever waits.
    fn after(&self, st: &mut RtState) {
        let (attempting, holding) = match st.candidate.as_ref() {
            Some(c) => (c.is_attempting(), c.holding().is_some()),
            None => (false, false),
        };
        if attempting && !st.attempting {
            st.refusals.clear();
        }
        if st.attempting && !attempting && !holding {
            st.failures += 1;
            st.last_failure = most_telling(&st.refusals);
        }
        st.attempting = attempting;
        self.changed.notify_waiters();
    }

    fn event(&self, mesh: &Arc<Mesh>, st: &mut RtState, event: MachineEvent) {
        match event {
            MachineEvent::Acquired { token } => {
                st.held = Some(token);
                let _ = self.events.send(LeaseEvent::Held(token));
                self.announce(mesh, token, true);
            }
            MachineEvent::Confirmed { token } => {
                st.confirmed += 1;
                let _ = self.events.send(LeaseEvent::Confirmed(token));
                self.announce(mesh, token, true);
            }
            MachineEvent::Stopped { token, reason } => {
                if st.held.take().is_some() {
                    let _ = self.events.send(LeaseEvent::Lost(token, reason.into()));
                }
                self.announce(mesh, token, false);
            }
            MachineEvent::Released { .. } | MachineEvent::HandedOver { .. } => st.let_go += 1,
        }
    }

    /// Tells every other member that this worker holds, or stopped holding,
    /// the lease under `token`.
    fn announce(&self, mesh: &Arc<Mesh>, token: Token, holding: bool) {
        for w in mesh.view().members() {
            if *w != self.me {
                self.send(
                    mesh,
                    *w,
                    LeaseMessage::Holder {
                        token: token_to_wire(token),
                        holding,
                    },
                );
            }
        }
    }

    fn send(&self, mesh: &Arc<Mesh>, to: WorkerId, message: LeaseMessage) {
        mesh.send_lease(
            to,
            LeaseFrame {
                name: self.name.clone(),
                message,
            },
        );
    }

    /// The voter's answer to `request` from `from`, which names `voters`,
    /// once any change it makes is stored; `None` means no answer.
    async fn answer(
        &self,
        mesh: &Arc<Mesh>,
        from: WorkerId,
        voters: &[WorkerId],
        request: &LeaseRequest,
    ) -> Option<Answer> {
        if !voters.contains(&self.me) {
            return None;
        }
        self.seed(mesh);
        match self.desk.vote(from, voters, request).await {
            Decision::Reply { reply, pinned } => {
                if let Some(set) = pinned {
                    *self.advert.lock().expect("advert lock") = Some(set.clone());
                    mesh.publish_meta();
                    let mut st = self.lock();
                    if st.voters.as_ref() != Some(&set) {
                        st.voters = Some(set);
                    }
                }
                Some(Answer::Reply(reply))
            }
            Decision::Voters(set) => Some(Answer::Voters(set)),
            Decision::Failed(e) => {
                fault(
                    mesh,
                    format!("lease {}: cannot store the voter's state: {e}", self.name),
                );
                None
            }
        }
    }

    /// Tells the voter what membership knows of the workers its state
    /// names, the holder and the successor: whether their lifetimes are
    /// over. A worker that membership does not know, once the view has
    /// settled, counts as gone. A voter that restarted learns this way of
    /// deaths that happened before it.
    fn seed(&self, mesh: &Arc<Mesh>) {
        let d = self.desk.durable();
        let named = d.holder.map(|h| h.worker).into_iter().chain(d.reserved);
        let settled = self.settled(&mesh.view());
        for w in named {
            if w == self.me {
                continue;
            }
            let status = mesh.with_membership(|ms| ms.status(w)).flatten();
            let gone = match status {
                Some(Status::Dead | Status::Left) => true,
                None => settled,
                Some(Status::Alive | Status::Suspect) => false,
            };
            if gone {
                self.desk.verdict(w, Verdict::Dead);
            }
        }
    }

    /// Handles a lease frame from worker `link` of this service.
    pub(crate) fn receive(&self, mesh: &Arc<Mesh>, link: &Arc<Link>, message: LeaseMessage) {
        let from = link.worker;
        if self.lock().stopped {
            return;
        }
        match message {
            LeaseMessage::Request { voters, request } => {
                let request = request_from_wire(request);
                let (Some(rt), link, mesh) = (self.this.upgrade(), link.clone(), mesh.clone())
                else {
                    return;
                };
                tokio::spawn(async move {
                    let answer = match rt.answer(&mesh, from, &voters, &request).await {
                        Some(Answer::Reply(reply)) => LeaseMessage::Reply(reply_to_wire(reply)),
                        Some(Answer::Voters(pinned)) => LeaseMessage::Voters(pinned),
                        None => return,
                    };
                    // Posting only queues the frame.
                    let _ = link.post(&wire::Frame::Lease(LeaseFrame {
                        name: rt.name.clone(),
                        message: answer,
                    }));
                });
                return;
            }
            LeaseMessage::Reply(reply) => {
                let mut st = self.lock();
                self.take_reply(mesh, &mut st, from, reply_from_wire(reply));
            }
            LeaseMessage::Voters(set) => self.adopt(mesh, &mut self.lock(), set),
            LeaseMessage::Peer { voters, message } => {
                let mut st = self.lock();
                if st.voters.is_none() && !voters.is_empty() {
                    st.voters = Some(voters);
                }
                let message = peer_from_wire(message);
                if let PeerMessage::TakeOver { .. } = message {
                    // The lease was handed to this worker: it takes it.
                    st.contend = true;
                    self.refresh(mesh, &mut st);
                }
                if let Some(c) = st.candidate.as_mut() {
                    let out = c.handle_peer(from, message);
                    self.run(mesh, &mut st, out);
                }
            }
            LeaseMessage::Holder { token, holding } => {
                let token = token_from_wire(token);
                let mut st = self.lock();
                if holding {
                    let newest = st.holder.is_none_or(|(_, t)| token >= t);
                    if newest && st.holder != Some((from, token)) {
                        st.holder = Some((from, token));
                        let _ = self.events.send(LeaseEvent::Holder(from, token));
                    }
                    if let Some(c) = st.candidate.as_mut() {
                        let out = c.observe(token);
                        self.run(mesh, &mut st, out);
                    }
                } else if st.holder == Some((from, token)) {
                    st.holder = None;
                }
            }
        }
        self.wake.notify_one();
    }

    /// A voter said it is pinned to `set`: use it, unless this worker's own
    /// voter is pinned to another one.
    fn adopt(&self, mesh: &Arc<Mesh>, st: &mut RtState, set: Vec<WorkerId>) {
        if st.voters.as_ref() == Some(&set) {
            return;
        }
        if let Some(pinned) = self.desk.pinned()
            && pinned != set
        {
            if !st.conflict {
                st.conflict = true;
                fault(
                    mesh,
                    format!(
                        "lease {}: voters pinned to different sets: {} and {}",
                        self.name,
                        ids_text(&pinned),
                        ids_text(&set)
                    ),
                );
            }
            return;
        }
        st.voters = Some(set);
        // A candidate under way with the old set gives its round up; a new
        // one with the set the voter named goes on from it.
        if let Some(c) = st.candidate.as_ref()
            && (c.is_idle() || c.is_attempting())
        {
            let earlier = c.clone();
            st.candidate = None;
            st.attempting = false;
            self.refresh(mesh, st);
            if let Some(c) = st.candidate.as_mut() {
                c.continue_from(&earlier);
            }
        }
    }
}

/// Reports a fault to the program from a task, so that its event callback
/// never runs under the lease's lock.
fn fault(mesh: &Arc<Mesh>, message: String) {
    let mesh = mesh.clone();
    tokio::spawn(async move { mesh.fault(message) });
}

/// Records a refusal from a voter during an attempt.
fn note_refusal(st: &mut RtState, reply: &LeaseReply) {
    match *reply {
        LeaseReply::PreVote {
            refusal: Some(r), ..
        }
        | LeaseReply::Refused { refusal: r, .. } => st.refusals.push(r),
        _ => {}
    }
}

/// The refusal that says most about why an attempt failed.
fn most_telling(refusals: &[Refusal]) -> Option<Refusal> {
    let order = |r: &Refusal| match r {
        Refusal::Held { .. } => 0,
        Refusal::Reserved { .. } => 1,
        Refusal::Recovering => 2,
        Refusal::Behind { .. } => 3,
        Refusal::Stale => 4,
        Refusal::Superseded => 5,
    };
    refusals.iter().min_by_key(|r| order(r)).copied()
}

/// Writes `bytes` to `path` so that a crash leaves either the old or the
/// new contents.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let tmp = path.with_extension("tmp");
    {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)?;
    sync_dir(dir)
}

/// Makes a rename in `dir` durable.
#[cfg(unix)]
pub(crate) fn sync_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::File::open(dir)?.sync_all()
}

/// Windows cannot open a directory to sync it; its rename replaces the
/// file in one step.
#[cfg(not(unix))]
pub(crate) fn sync_dir(_dir: &Path) -> std::io::Result<()> {
    Ok(())
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn ids_text(ids: &[WorkerId]) -> String {
    ids.iter()
        .map(|w| w.to_string())
        .collect::<Vec<_>>()
        .join(" ")
}

fn parse_ids(text: &str) -> Option<Vec<WorkerId>> {
    let mut ids: Vec<WorkerId> = text
        .split_whitespace()
        .map(str::parse)
        .collect::<Result<_, _>>()
        .ok()?;
    ids.sort_unstable();
    ids.dedup();
    (!ids.is_empty()).then_some(ids)
}

// ----- wire conversions ------------------------------------------------------

pub(crate) fn token_to_wire(t: Token) -> LeaseToken {
    LeaseToken {
        epoch: t.epoch,
        sequence: t.sequence,
    }
}

pub(crate) fn token_from_wire(t: LeaseToken) -> Token {
    Token {
        epoch: t.epoch,
        sequence: t.sequence,
    }
}

fn round_to_wire(r: RoundId) -> LeaseRound {
    LeaseRound {
        incarnation: r.incarnation,
        seq: r.seq,
    }
}

fn round_from_wire(r: LeaseRound) -> RoundId {
    RoundId {
        incarnation: r.incarnation,
        seq: r.seq,
    }
}

pub(crate) fn refusal_to_wire(r: Refusal) -> LeaseRefusal {
    match r {
        Refusal::Recovering => LeaseRefusal::Recovering,
        Refusal::Behind { version } => LeaseRefusal::Behind { version },
        Refusal::Held { holder } => LeaseRefusal::Held { holder },
        Refusal::Reserved { successor } => LeaseRefusal::Reserved { successor },
        Refusal::Stale => LeaseRefusal::Stale,
        Refusal::Superseded => LeaseRefusal::Superseded,
    }
}

fn refusal_from_wire(r: LeaseRefusal) -> Refusal {
    match r {
        LeaseRefusal::Recovering => Refusal::Recovering,
        LeaseRefusal::Behind { version } => Refusal::Behind { version },
        LeaseRefusal::Held { holder } => Refusal::Held { holder },
        LeaseRefusal::Reserved { successor } => Refusal::Reserved { successor },
        LeaseRefusal::Stale => Refusal::Stale,
        LeaseRefusal::Superseded => Refusal::Superseded,
    }
}

pub(crate) fn request_to_wire(r: LeaseRequest) -> wire::LeaseRequest {
    match r {
        LeaseRequest::PreVote { round, version } => wire::LeaseRequest::PreVote {
            round: round_to_wire(round),
            version,
        },
        LeaseRequest::Grant {
            round,
            token,
            version,
        } => wire::LeaseRequest::Grant {
            round: round_to_wire(round),
            token: token_to_wire(token),
            version,
        },
        LeaseRequest::Confirm {
            round,
            token,
            version,
        } => wire::LeaseRequest::Confirm {
            round: round_to_wire(round),
            token: token_to_wire(token),
            version,
        },
        LeaseRequest::Release {
            round,
            token,
            successor,
        } => wire::LeaseRequest::Release {
            round: round_to_wire(round),
            token: token_to_wire(token),
            successor,
        },
    }
}

pub(crate) fn request_from_wire(r: wire::LeaseRequest) -> LeaseRequest {
    match r {
        wire::LeaseRequest::PreVote { round, version } => LeaseRequest::PreVote {
            round: round_from_wire(round),
            version,
        },
        wire::LeaseRequest::Grant {
            round,
            token,
            version,
        } => LeaseRequest::Grant {
            round: round_from_wire(round),
            token: token_from_wire(token),
            version,
        },
        wire::LeaseRequest::Confirm {
            round,
            token,
            version,
        } => LeaseRequest::Confirm {
            round: round_from_wire(round),
            token: token_from_wire(token),
            version,
        },
        wire::LeaseRequest::Release {
            round,
            token,
            successor,
        } => LeaseRequest::Release {
            round: round_from_wire(round),
            token: token_from_wire(token),
            successor,
        },
    }
}

pub(crate) fn reply_to_wire(r: LeaseReply) -> wire::LeaseReply {
    match r {
        LeaseReply::PreVote {
            round,
            refusal,
            highest,
        } => wire::LeaseReply::PreVote {
            round: round_to_wire(round),
            refusal: refusal.map(refusal_to_wire),
            highest: token_to_wire(highest),
        },
        LeaseReply::Granted { round, token } => wire::LeaseReply::Granted {
            round: round_to_wire(round),
            token: token_to_wire(token),
        },
        LeaseReply::Released { round } => wire::LeaseReply::Released {
            round: round_to_wire(round),
        },
        LeaseReply::Refused {
            round,
            refusal,
            highest,
        } => wire::LeaseReply::Refused {
            round: round_to_wire(round),
            refusal: refusal_to_wire(refusal),
            highest: token_to_wire(highest),
        },
    }
}

fn reply_from_wire(r: wire::LeaseReply) -> LeaseReply {
    match r {
        wire::LeaseReply::PreVote {
            round,
            refusal,
            highest,
        } => LeaseReply::PreVote {
            round: round_from_wire(round),
            refusal: refusal.map(refusal_from_wire),
            highest: token_from_wire(highest),
        },
        wire::LeaseReply::Granted { round, token } => LeaseReply::Granted {
            round: round_from_wire(round),
            token: token_from_wire(token),
        },
        wire::LeaseReply::Released { round } => LeaseReply::Released {
            round: round_from_wire(round),
        },
        wire::LeaseReply::Refused {
            round,
            refusal,
            highest,
        } => LeaseReply::Refused {
            round: round_from_wire(round),
            refusal: refusal_from_wire(refusal),
            highest: token_from_wire(highest),
        },
    }
}

fn peer_to_wire(m: PeerMessage) -> LeasePeer {
    match m {
        PeerMessage::Back { rank, version } => LeasePeer::Back { rank, version },
        PeerMessage::TakeOver { token } => LeasePeer::TakeOver {
            token: token_to_wire(token),
        },
    }
}

fn peer_from_wire(m: LeasePeer) -> PeerMessage {
    match m {
        LeasePeer::Back { rank, version } => PeerMessage::Back { rank, version },
        LeasePeer::TakeOver { token } => PeerMessage::TakeOver {
            token: token_from_wire(token),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_are_checked() {
        assert!(LeaseOptions::new().check().is_ok());
        assert!(LeaseOptions::new().voters(4).check().is_err());
        assert!(LeaseOptions::new().voters(0).check().is_err());
        assert!(LeaseOptions::new().pace(Duration::ZERO).check().is_err());
        assert!(LeaseOptions::new().confirm_every(20).check().is_err());
        assert!(LeaseOptions::new().confirm_every(0).check().is_err());
        assert!(
            LeaseOptions::new()
                .confirm_every(0)
                .stop_after(0)
                .check()
                .is_ok()
        );
    }

    #[test]
    fn stored_state_is_replaced_whole() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("leases").join("6c");
        write_atomic(&path, b"one").unwrap();
        write_atomic(&path, b"two").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"two");
        assert!(!path.with_extension("tmp").exists());
    }

    #[test]
    fn ids_round_trip_as_text() {
        assert_eq!(parse_ids(&ids_text(&[3, 1, 2])), Some(vec![1, 2, 3]));
        assert_eq!(parse_ids(""), None);
        assert_eq!(parse_ids("1 x"), None);
    }
}
