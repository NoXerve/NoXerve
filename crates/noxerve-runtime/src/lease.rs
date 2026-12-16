//! Leases: the state kind `lease`, run by the runtime library between the
//! workers of a service.
//!
//! A program declares a lease with [`WorkerBuilder::lease`] or
//! [`WorkerBuilder::lease_with`] and opens it with [`Worker::lease`]. The
//! [`Lease`] handle contends for the lease, says whether this worker holds
//! it and under which fencing [`Token`], and releases or hands it over:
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
//! if let Ok(LeaseEvent::Lost(token)) = news.recv().await {
//!     println!("lost {token:?}");
//! }
//! # Ok(())
//! # }
//! ```
//!
//! The state machines are those of `noxerve-replication`'s
//! [`lease`](noxerve_replication::lease) module: a voter on every worker, a
//! candidate on every worker that contends, and a [`SinkFence`] wherever a
//! holder's effects land. This module carries their messages as
//! [`Frame::Lease`](crate::wire::Frame::Lease) frames, drives their timers
//! from a monotonic clock, and stores each voter's durable state.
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
//! # Durable state
//!
//! With a data directory ([`WorkerBuilder::data_dir`]), each voter stores
//! its [`VoterDurable`] and its pinned set in `leases/<name in hex>` there,
//! writing a temporary file, syncing it, renaming it over the old one and
//! syncing the directory, before its reply leaves. A worker that starts
//! with stored state refuses grants for one lease period, since it no
//! longer knows what it promised; every start has a new incarnation.
//!
//! A worker without a data directory does not vote: it answers every
//! request as a voter that is restarting. Its promises would be safe after
//! a quiet period, but a voter that forgets the newest token it granted can
//! help grant an older one, and fencing tokens must only grow.
//!
//! [`WorkerBuilder::lease`]: crate::WorkerBuilder::lease
//! [`WorkerBuilder::lease_with`]: crate::WorkerBuilder::lease_with
//! [`WorkerBuilder::data_dir`]: crate::WorkerBuilder::data_dir
//! [`Worker::lease`]: crate::Worker::lease

use std::collections::VecDeque;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant as StdInstant};

use noxerve_placement::WorkerId;
use noxerve_replication::Incarnation;
use noxerve_replication::lease::{
    BootId, Instant, LeaseCandidate, LeaseConfig, LeaseEvent as MachineEvent, LeaseReply,
    LeaseRequest, LeaseVoter, Output, PeerMessage, RoundId, VoterDurable, succession,
};
pub use noxerve_replication::lease::{Refusal, SinkFence, SinkRefusal};
use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, broadcast};

use crate::mesh::{Link, Mesh};
use crate::wire::{
    self, LeaseFrame, LeaseMessage, LeasePeer, LeaseRefusal, LeaseRound, LeaseToken,
};
use crate::worker::WorkerError;

/// A fencing token: strictly larger for every new grant of a lease. Send it
/// with every effect of the holder, so that a [`SinkFence`] can refuse the
/// effects of a former holder.
pub type Token = noxerve_replication::Stamp;

/// How a lease is run. Every worker of a service must declare a lease with
/// the same options.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LeaseOptions {
    length: Duration,
    margin: Duration,
    step: Option<Duration>,
    voters: Option<usize>,
    wait: Duration,
}

impl Default for LeaseOptions {
    fn default() -> Self {
        Self {
            length: Duration::from_secs(2),
            margin: Duration::from_millis(200),
            step: None,
            voters: None,
            wait: Duration::from_secs(30),
        }
    }
}

impl LeaseOptions {
    /// The defaults: a lease of 2 s, a margin of 200 ms, a step of a tenth
    /// of the lease, voters `min(5, n)` made odd, and `acquire` waiting
    /// 30 s.
    pub fn new() -> Self {
        Self::default()
    }

    /// How long a voter's promise lasts, counted from when a request
    /// reaches it.
    pub fn length(mut self, length: Duration) -> Self {
        self.length = length;
        self
    }

    /// How much sooner than `length` the holder stops: its deadline is
    /// `length − margin` after the start of the round that granted or last
    /// renewed the lease. See [`max_drift_ppm`](Self::max_drift_ppm).
    pub fn margin(mut self, margin: Duration) -> Self {
        self.margin = margin;
        self
    }

    /// How long a candidate waits per rank of the succession order before
    /// each attempt. By default, a tenth of the lease.
    pub fn step(mut self, step: Duration) -> Self {
        self.step = Some(step);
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

    /// How long [`Lease::acquire`] waits.
    pub fn wait(mut self, wait: Duration) -> Self {
        self.wait = wait;
        self
    }

    /// The largest relative error between clock rates, in parts per
    /// million, under which the holder always stops before another worker
    /// can be granted the lease: `margin / (2 × length − margin)`.
    pub fn max_drift_ppm(&self) -> u64 {
        self.config(vec![0]).map_or(0, |c| c.max_drift_ppm())
    }

    fn config(&self, voters: Vec<WorkerId>) -> Result<LeaseConfig, String> {
        let mut config = LeaseConfig::new(voters, micros(self.length), micros(self.margin))
            .map_err(|e| e.to_string())?;
        if let Some(step) = self.step {
            config = config.with_step(micros(step));
        }
        Ok(config)
    }

    pub(crate) fn check(&self) -> Result<(), String> {
        self.config(vec![0])?;
        match self.voters {
            Some(k) if k == 0 || k % 2 == 0 => {
                Err(format!("a lease needs an odd number of voters, not {k}"))
            }
            _ => Ok(()),
        }
    }
}

/// What a [`Lease::watch`] stream reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LeaseEvent {
    /// This worker holds the lease under the token, and may act.
    Held(Token),
    /// This worker no longer holds the lease it held under the token: its
    /// deadline passed, a voter refused a renewal, or it released or handed
    /// over the lease.
    Lost(Token),
    /// Another worker said it holds the lease under the token.
    Holder(WorkerId, Token),
}

/// Why a lease operation failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum LeaseError {
    /// The voters refused this worker's attempt; the most telling reason.
    #[error("the voters refused: {0:?}")]
    Refused(Refusal),
    /// No answer, or no majority, in time.
    #[error("no majority of the voters answered in time")]
    Timeout,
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
    /// token; fails with [`LeaseError::Timeout`] after
    /// [`LeaseOptions::wait`]. The worker stays a contender until it
    /// releases or hands over the lease, or the wait ends without the
    /// lease: if it loses the lease, it asks again.
    pub async fn acquire(&self) -> Result<Token, LeaseError> {
        self.acquire_within(self.rt.options.wait).await
    }

    /// As [`acquire`](Self::acquire), waiting `wait` instead of
    /// [`LeaseOptions::wait`].
    pub async fn acquire_within(&self, wait: Duration) -> Result<Token, LeaseError> {
        {
            let mut st = self.rt.lock();
            if st.stopped {
                return Err(LeaseError::Stopped);
            }
            st.contend = true;
            if let Some(t) = self.rt.holding(&st) {
                return Ok(t);
            }
            st.acquiring += 1;
        }
        let _busy = Busy {
            rt: &self.rt,
            trying: false,
        };
        self.rt.wake.notify_one();
        let deadline = tokio::time::Instant::now() + wait;
        self.wait_until(deadline, |_| None).await
    }

    /// Makes one attempt at once, and returns the token if it succeeds,
    /// or why the voters refused. The worker contends only for this
    /// attempt, unless it is already a contender.
    pub async fn try_acquire(&self) -> Result<Token, LeaseError> {
        let failures = {
            let mut st = self.rt.lock();
            if st.stopped {
                return Err(LeaseError::Stopped);
            }
            if let Some(t) = self.rt.holding(&st) {
                return Ok(t);
            }
            st.keep |= st.contend;
            st.contend = true;
            st.trying += 1;
            self.rt.refresh(&self.mesh, &mut st);
            let now = self.rt.now();
            let me = self.rt.me;
            let out = match st.candidate.as_mut() {
                // Ask now, as a successor does, rather than after the
                // rank's wait.
                Some(c) if c.is_idle() => c.handle_peer(
                    me,
                    PeerMessage::TakeOver {
                        token: Token::default(),
                    },
                    now,
                ),
                _ => Vec::new(),
            };
            self.rt.run(&self.mesh, &mut st, out);
            st.failures
        };
        let _busy = Busy {
            rt: &self.rt,
            trying: true,
        };
        self.rt.wake.notify_one();
        let deadline = tokio::time::Instant::now() + 2 * self.rt.options.length;
        self.wait_until(deadline, move |st| {
            (st.failures > failures).then_some(match st.last_failure {
                Some(r) => LeaseError::Refused(r),
                None => LeaseError::Timeout,
            })
        })
        .await
    }

    /// Waits until this worker holds the lease, `fail` says why not, or
    /// `deadline` passes.
    async fn wait_until(
        &self,
        deadline: tokio::time::Instant,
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
                if let Some(t) = self.rt.holding(&st) {
                    return Ok(t);
                }
                if let Some(e) = fail(&st) {
                    return Err(e);
                }
            }
            tokio::select! {
                () = changed => {}
                () = tokio::time::sleep_until(deadline) => return Err(LeaseError::Timeout),
            }
        }
    }

    /// The token under which this worker holds the lease now, or `None`.
    /// It turns `None` when the holder's own deadline passes, even before
    /// [`LeaseEvent::Lost`] is reported. Check it before every action.
    pub fn held(&self) -> Option<Token> {
        let st = self.rt.lock();
        self.rt.holding(&st)
    }

    /// The token under which this worker holds the lease now, and the time
    /// left before its own deadline, read now; or `None`.
    pub fn held_for(&self) -> Option<(Token, Duration)> {
        let st = self.rt.lock();
        let token = self.rt.holding(&st)?;
        let now = self.rt.now();
        let deadline = st.candidate.as_ref()?.deadline()?;
        Some((
            token,
            Duration::from_micros(deadline.at.saturating_sub(now.at)),
        ))
    }

    /// The holder this worker knows of: itself, or the last worker that
    /// said it holds the lease, for one lease period after it said so.
    pub fn holder(&self) -> Option<(WorkerId, Token)> {
        let st = self.rt.lock();
        if let Some(t) = self.rt.holding(&st) {
            return Some((self.rt.me, t));
        }
        st.holder
            .filter(|&(_, _, until)| StdInstant::now() < until)
            .map(|(w, t, _)| (w, t))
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
    /// under it and releases it, so that another contender need not wait
    /// for it to expire. Returns once a majority of the voters dropped it,
    /// or one lease period later; [`LeaseError::NotHeld`] if this worker
    /// did not hold it.
    pub async fn release(&self) -> Result<(), LeaseError> {
        self.give_up(None).await
    }

    /// Stops acting under the lease and hands it over to worker `to`: the
    /// voters reserve it for `to`, which then takes it at once, with
    /// neither a gap nor an overlap. This worker stops contending; `to`
    /// contends from then on, as if it had called
    /// [`acquire`](Self::acquire). Fails with [`LeaseError::Timeout`] if no
    /// majority of the voters reserved it within one lease period.
    pub async fn handover(&self, to: WorkerId) -> Result<(), LeaseError> {
        self.give_up(Some(to)).await
    }

    async fn give_up(&self, to: Option<WorkerId>) -> Result<(), LeaseError> {
        let handed = {
            let mut st = self.rt.lock();
            st.contend = false;
            if self.rt.holding(&st).is_none() {
                return Err(LeaseError::NotHeld);
            }
            let now = self.rt.now();
            let c = st.candidate.as_mut().expect("a holder has a candidate");
            let out = match to {
                Some(to) => c.hand_over(to, now),
                None => c.release(now),
            };
            self.rt.run(&self.mesh, &mut st, out);
            st.handed
        };
        self.rt.wake.notify_one();
        let deadline = tokio::time::Instant::now() + self.rt.options.length;
        loop {
            let changed = self.rt.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            {
                let st = self.rt.lock();
                if st.handed > handed {
                    return Ok(());
                }
                if st.candidate.as_ref().is_none_or(|c| c.is_idle()) {
                    return match to {
                        Some(_) => Err(LeaseError::Timeout),
                        None => Ok(()),
                    };
                }
            }
            tokio::select! {
                () = changed => {}
                () = tokio::time::sleep_until(deadline) => {
                    return match to {
                        Some(_) => Err(LeaseError::Timeout),
                        None => Ok(()),
                    };
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// The runtime side
// ---------------------------------------------------------------------------

/// How often the driver looks at the view, at most.
const LOOK: Duration = Duration::from_millis(200);

/// How long a worker that joined waits for its view to hold the members
/// its join answer listed, before it may pin a voter set anyway.
const SETTLE: Duration = Duration::from_secs(15);

/// One declared lease on one worker: its voter, its candidate and their
/// timers.
pub(crate) struct LeaseRt {
    name: String,
    options: LeaseOptions,
    me: WorkerId,
    /// This start's incarnation: the boot id of the voter's and the
    /// candidate's clocks, and of the candidate's rounds.
    boot: BootId,
    /// The origin of every clock reading.
    clock: StdInstant,
    /// Where the voter's durable state lives; `None` without a data
    /// directory.
    file: Option<PathBuf>,
    /// The members the join answer listed: the voter set is not chosen
    /// before they are in the view.
    admitted: Vec<WorkerId>,
    state: Mutex<RtState>,
    /// The pinned set, advertised in membership metadata. Kept apart from
    /// `state`, so that reading the metadata never waits for the lease.
    advert: Mutex<Option<Vec<WorkerId>>>,
    changed: Notify,
    wake: Notify,
    events: broadcast::Sender<LeaseEvent>,
}

struct RtState {
    voter: Option<LeaseVoter>,
    /// The voter set this worker's voter is pinned to.
    pinned: Option<Vec<WorkerId>>,
    /// The voter set this worker's candidate uses.
    voters: Option<Vec<WorkerId>>,
    candidate: Option<LeaseCandidate>,
    /// The voter set the candidate was built with.
    cand_voters: Vec<WorkerId>,
    /// The rounds that the candidates of this start numbered: a new
    /// candidate numbers its rounds after them.
    rounds: u64,
    contend: bool,
    acquiring: usize,
    trying: usize,
    keep: bool,
    stopped: bool,
    /// The holder another worker announced, and until when to believe it.
    holder: Option<(WorkerId, Token, StdInstant)>,
    /// The current attempt's first round, and the refusals it got.
    round: Option<RoundId>,
    refusals: Vec<Refusal>,
    attempting: bool,
    failures: u64,
    last_failure: Option<Refusal>,
    handed: u64,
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
        if self.rt.holding(&st).is_none() && st.busy() == 0 && !st.keep {
            st.contend = false;
        }
        if st.trying == 0 {
            st.keep = false;
        }
    }
}

/// What a voter answers.
enum Vote {
    Reply(LeaseReply),
    Voters(Vec<WorkerId>),
}

/// The voter's durable state as stored.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
struct Stored {
    worker: WorkerId,
    voters: Option<Vec<WorkerId>>,
    highest: (u64, u64),
    holder: Option<WorkerId>,
    version: u64,
}

impl LeaseRt {
    /// The lease `name` on worker `me` at its incarnation, with the voter's
    /// state loaded from `data_dir` if there is one.
    pub(crate) fn new(
        name: &str,
        options: LeaseOptions,
        (me, boot): (WorkerId, Incarnation),
        data_dir: Option<&Path>,
        admitted: Vec<WorkerId>,
    ) -> Result<Self, WorkerError> {
        let clock = StdInstant::now();
        let file = data_dir.map(|d| d.join("leases").join(hex(name.as_bytes())));
        let length = micros(options.length);
        let now = Instant::new(boot, 0);
        let (voter, pinned) = match &file {
            None => (None, None),
            Some(path) => match std::fs::read(path) {
                Ok(bytes) => {
                    let stored: Stored = wire::from_cbor(&bytes).map_err(|f| {
                        WorkerError::Invalid(format!("{}: {}", path.display(), f.message))
                    })?;
                    if stored.worker == me {
                        let durable = VoterDurable {
                            highest: Token {
                                epoch: stored.highest.0,
                                sequence: stored.highest.1,
                            },
                            holder: stored.holder,
                            version: stored.version,
                        };
                        (
                            Some(LeaseVoter::recover(length, durable, now)),
                            stored.voters,
                        )
                    } else {
                        // Another worker's state: this worker never voted.
                        (Some(LeaseVoter::new(length, now)), None)
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    (Some(LeaseVoter::new(length, now)), None)
                }
                Err(e) => return Err(e.into()),
            },
        };
        let (events, _) = broadcast::channel(256);
        Ok(Self {
            name: name.to_string(),
            options,
            me,
            boot,
            clock,
            file,
            admitted,
            state: Mutex::new(RtState {
                voter,
                voters: pinned.clone(),
                pinned: pinned.clone(),
                candidate: None,
                cand_voters: Vec::new(),
                rounds: 0,
                contend: false,
                acquiring: 0,
                trying: 0,
                keep: false,
                stopped: false,
                holder: None,
                round: None,
                refusals: Vec::new(),
                attempting: false,
                failures: 0,
                last_failure: None,
                handed: 0,
                held: None,
                conflict: false,
            }),
            advert: Mutex::new(pinned),
            changed: Notify::new(),
            wake: Notify::new(),
            events,
        })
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

    fn reading(&self) -> Instant {
        Instant::new(self.boot, micros(self.clock.elapsed()))
    }

    /// A reading of the clock, for the voter and the candidate alike.
    fn now(&self) -> Instant {
        self.reading()
    }

    /// Drops the candidate, keeping the count of the rounds it numbered.
    fn drop_candidate(st: &mut RtState) {
        if let Some(c) = st.candidate.take() {
            st.rounds = st.rounds.max(c.rounds());
        }
    }

    fn holding(&self, st: &RtState) -> Option<Token> {
        if st.stopped {
            return None;
        }
        st.candidate.as_ref()?.holding(self.now())
    }

    /// Stops the lease on this worker: it no longer holds it, contends or
    /// votes. Nothing is sent.
    pub(crate) fn stop(&self) {
        let mut st = self.lock();
        st.stopped = true;
        if let Some(t) = st.held.take() {
            let _ = self.events.send(LeaseEvent::Lost(t));
        }
        Self::drop_candidate(&mut st);
        drop(st);
        self.changed.notify_waiters();
    }

    /// Runs the timers until the worker stops.
    pub(crate) async fn drive(self: Arc<Self>, mesh: Weak<Mesh>) {
        loop {
            let wait = {
                let Some(m) = mesh.upgrade() else { break };
                self.tick(&m)
            };
            let woken = self.wake.notified();
            tokio::select! {
                () = tokio::time::sleep(wait) => {}
                () = woken => {}
            }
        }
    }

    /// Does what is due; returns how long to sleep.
    fn tick(&self, mesh: &Arc<Mesh>) -> Duration {
        let mut st = self.lock();
        if st.stopped {
            return LOOK;
        }
        self.refresh(mesh, &mut st);
        let active = st.contend || st.candidate.as_ref().is_some_and(|c| !c.is_idle());
        if !active {
            self.after(&mut st);
            return LOOK;
        }
        let now = self.now();
        let Some(c) = st.candidate.as_mut() else {
            return LOOK;
        };
        if now.at >= c.next_wake().at {
            let out = c.tick(now);
            self.run(mesh, &mut st, out);
        } else {
            self.after(&mut st);
        }
        let next = st.candidate.as_ref().map_or(u64::MAX, |c| c.next_wake().at);
        let now = self.now().at;
        Duration::from_micros(next.saturating_sub(now))
            .min(LOOK)
            .max(Duration::from_millis(1))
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
        if stale || (!st.contend && st.candidate.as_ref().is_some_and(|c| c.is_idle())) {
            Self::drop_candidate(st);
        }
        if st.candidate.is_none() && st.contend {
            let Ok(config) = self.options.config(voters.clone()) else {
                return;
            };
            st.cand_voters = voters;
            let now = self.now();
            let mut candidate = LeaseCandidate::new(self.me, config, rank, mesh.epoch(), now);
            candidate.resume_rounds(st.rounds);
            st.candidate = Some(candidate);
        }
    }

    /// Whether the view has settled enough to choose a voter set from it.
    fn settled(&self, view: &noxerve_placement::View) -> bool {
        let members = view.members();
        let listed = self.admitted.iter().all(|w| members.contains(w));
        let enough = members.len() >= self.options.voters.unwrap_or(1);
        enough && (listed || self.clock.elapsed() >= SETTLE)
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

    /// Carries out what the state machines asked for: sends requests and
    /// messages, answers this worker's own requests, and reports events.
    fn run(&self, mesh: &Arc<Mesh>, st: &mut RtState, out: Vec<Output>) {
        let mut queue: VecDeque<Output> = out.into();
        while let Some(o) = queue.pop_front() {
            match o {
                Output::Request(to, request) => {
                    if let LeaseRequest::PreVote { round, .. } = request
                        && st.round != Some(round)
                        && !st.attempting
                    {
                        st.round = Some(round);
                        st.refusals.clear();
                    }
                    let voters = st.voters.clone().unwrap_or_default();
                    if to == self.me {
                        match self.vote(mesh, st, self.me, &voters, request) {
                            Some(Vote::Reply(reply)) => {
                                note_refusal(st, &reply);
                                let now = self.now();
                                if let Some(c) = st.candidate.as_mut() {
                                    queue.extend(c.handle(self.me, reply, now));
                                }
                            }
                            Some(Vote::Voters(pinned)) => self.adopt(mesh, st, pinned),
                            None => {}
                        }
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
                Output::Peer(to, message) => {
                    if to == self.me {
                        let now = self.now();
                        if let Some(c) = st.candidate.as_mut() {
                            queue.extend(c.handle_peer(self.me, message, now));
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
                Output::Event(event) => self.event(mesh, st, event),
            }
        }
        self.after(st);
    }

    /// Notes the end of attempts and wakes whoever waits.
    fn after(&self, st: &mut RtState) {
        let now = self.now();
        let (attempting, holding) = match st.candidate.as_ref() {
            Some(c) => (c.is_attempting(), c.holding(now).is_some()),
            None => (false, false),
        };
        if st.attempting && !attempting && !holding {
            st.failures += 1;
            st.last_failure = most_telling(&st.refusals);
        }
        st.attempting = attempting;
        // The deadline may pass between two events.
        if !holding && let Some(t) = st.held.take() {
            let _ = self.events.send(LeaseEvent::Lost(t));
        }
        self.changed.notify_waiters();
    }

    fn event(&self, mesh: &Arc<Mesh>, st: &mut RtState, event: MachineEvent) {
        match event {
            MachineEvent::Acquired { token, .. } => {
                st.held = Some(token);
                let _ = self.events.send(LeaseEvent::Held(token));
                self.announce(mesh, token, true);
            }
            MachineEvent::Renewed { token, .. } => self.announce(mesh, token, true),
            MachineEvent::Stopped { token, .. } => {
                if st.held.take().is_some() {
                    let _ = self.events.send(LeaseEvent::Lost(token));
                }
                self.announce(mesh, token, false);
            }
            MachineEvent::HandedOver { .. } => st.handed += 1,
        }
    }

    /// Tells every other member that this worker holds, or stopped holding,
    /// the lease.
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

    /// The voter's answer to `request` from `from`, which names `voters`.
    /// Durable changes are stored before the answer is returned; `None`
    /// means no answer.
    fn vote(
        &self,
        mesh: &Arc<Mesh>,
        st: &mut RtState,
        from: WorkerId,
        voters: &[WorkerId],
        request: LeaseRequest,
    ) -> Option<Vote> {
        if !voters.contains(&self.me) {
            return None;
        }
        let Some(voter) = st.voter.as_mut() else {
            return Some(Vote::Reply(restarting(&request)));
        };
        if let Some(pinned) = &st.pinned
            && pinned.as_slice() != voters
        {
            return Some(Vote::Voters(pinned.clone()));
        }
        let before = voter.durable();
        let reply = voter.handle(from, request, self.now());
        let durable = voter.durable();
        if durable != before {
            let pin = st.pinned.is_none();
            if pin {
                st.pinned = Some(voters.to_vec());
            }
            if let Err(e) = self.store(durable, st.pinned.as_deref()) {
                fault(
                    mesh,
                    format!("lease {}: cannot store the voter's state: {e}", self.name),
                );
                return None;
            }
            if pin {
                *self.advert.lock().expect("advert lock") = st.pinned.clone();
                mesh.publish_meta();
                if st.voters.as_deref() != st.pinned.as_deref() {
                    st.voters = st.pinned.clone();
                }
            }
        }
        Some(Vote::Reply(reply))
    }

    /// Writes the voter's durable state: a temporary file, synced, renamed
    /// over the old one, then the directory synced.
    fn store(&self, durable: VoterDurable, voters: Option<&[WorkerId]>) -> std::io::Result<()> {
        let Some(path) = &self.file else {
            return Ok(());
        };
        let stored = Stored {
            worker: self.me,
            voters: voters.map(<[WorkerId]>::to_vec),
            highest: (durable.highest.epoch, durable.highest.sequence),
            holder: durable.holder,
            version: durable.version,
        };
        write_atomic(path, &wire::to_cbor(&stored))
    }

    /// Handles a lease frame from worker `link` of this service.
    pub(crate) fn receive(&self, mesh: &Arc<Mesh>, link: &Arc<Link>, message: LeaseMessage) {
        let from = link.worker;
        let mut st = self.lock();
        if st.stopped {
            return;
        }
        match message {
            LeaseMessage::Request { voters, request } => {
                let request = request_from_wire(request);
                let answer = match self.vote(mesh, &mut st, from, &voters, request) {
                    Some(Vote::Reply(reply)) => LeaseMessage::Reply(reply_to_wire(reply)),
                    Some(Vote::Voters(pinned)) => LeaseMessage::Voters(pinned),
                    None => return,
                };
                // Posting only queues the frame.
                let _ = link.post(&wire::Frame::Lease(LeaseFrame {
                    name: self.name.clone(),
                    message: answer,
                }));
            }
            LeaseMessage::Reply(reply) => {
                let reply = reply_from_wire(reply);
                note_refusal(&mut st, &reply);
                let now = self.now();
                if let Some(c) = st.candidate.as_mut() {
                    let out = c.handle(from, reply, now);
                    self.run(mesh, &mut st, out);
                }
            }
            LeaseMessage::Voters(set) => self.adopt(mesh, &mut st, set),
            LeaseMessage::Peer { voters, message } => {
                if st.voters.is_none() && !voters.is_empty() {
                    st.voters = Some(voters);
                }
                let message = peer_from_wire(message);
                if let PeerMessage::TakeOver { .. } = message {
                    // The lease was handed to this worker: it takes it.
                    st.contend = true;
                    self.refresh(mesh, &mut st);
                }
                let now = self.now();
                if let Some(c) = st.candidate.as_mut() {
                    let out = c.handle_peer(from, message, now);
                    self.run(mesh, &mut st, out);
                }
            }
            LeaseMessage::Holder { token, holding } => {
                let token = token_from_wire(token);
                if holding {
                    let known = st.holder.map(|(w, t, _)| (w, t));
                    st.holder = Some((from, token, StdInstant::now() + self.options.length));
                    if known != Some((from, token)) {
                        let _ = self.events.send(LeaseEvent::Holder(from, token));
                    }
                } else if st.holder.is_some_and(|(w, t, _)| w == from && t == token) {
                    st.holder = None;
                }
            }
        }
        drop(st);
        self.wake.notify_one();
    }

    /// A voter said it is pinned to `set`: use it, unless this worker's own
    /// voter is pinned to another one.
    fn adopt(&self, mesh: &Arc<Mesh>, st: &mut RtState, set: Vec<WorkerId>) {
        if st.voters.as_ref() == Some(&set) {
            return;
        }
        if st.pinned.as_ref().is_some_and(|p| *p != set) {
            if !st.conflict {
                st.conflict = true;
                fault(
                    mesh,
                    format!(
                        "lease {}: voters pinned to different sets: {} and {}",
                        self.name,
                        ids_text(st.pinned.as_deref().unwrap_or_default()),
                        ids_text(&set)
                    ),
                );
            }
            return;
        }
        st.voters = Some(set);
        if st
            .candidate
            .as_ref()
            .is_some_and(|c| c.is_idle() || c.is_attempting())
        {
            Self::drop_candidate(st);
            st.attempting = false;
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
        Refusal::Restarting => 2,
        Refusal::Behind { .. } => 3,
        Refusal::Stale => 4,
        Refusal::Superseded => 5,
    };
    refusals.iter().min_by_key(|r| order(r)).copied()
}

/// The answer of a voter that keeps no durable state.
fn restarting(request: &LeaseRequest) -> LeaseReply {
    match *request {
        LeaseRequest::PreVote { round, .. } => LeaseReply::PreVote {
            round,
            refusal: Some(Refusal::Restarting),
            highest: Token::default(),
        },
        _ => LeaseReply::Refused {
            round: request.round(),
            refusal: Refusal::Restarting,
            highest: Token::default(),
        },
    }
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

fn micros(d: Duration) -> u64 {
    d.as_micros().try_into().unwrap_or(u64::MAX)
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

fn token_from_wire(t: LeaseToken) -> Token {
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
        Refusal::Restarting => LeaseRefusal::Restarting,
        Refusal::Behind { version } => LeaseRefusal::Behind { version },
        Refusal::Held { holder } => LeaseRefusal::Held { holder },
        Refusal::Reserved { successor } => LeaseRefusal::Reserved { successor },
        Refusal::Stale => LeaseRefusal::Stale,
        Refusal::Superseded => LeaseRefusal::Superseded,
    }
}

fn refusal_from_wire(r: LeaseRefusal) -> Refusal {
    match r {
        LeaseRefusal::Restarting => Refusal::Restarting,
        LeaseRefusal::Behind { version } => Refusal::Behind { version },
        LeaseRefusal::Held { holder } => Refusal::Held { holder },
        LeaseRefusal::Reserved { successor } => Refusal::Reserved { successor },
        LeaseRefusal::Stale => Refusal::Stale,
        LeaseRefusal::Superseded => Refusal::Superseded,
    }
}

fn request_to_wire(r: LeaseRequest) -> wire::LeaseRequest {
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
        LeaseRequest::Renew {
            round,
            token,
            version,
        } => wire::LeaseRequest::Renew {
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

fn request_from_wire(r: wire::LeaseRequest) -> LeaseRequest {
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
        wire::LeaseRequest::Renew {
            round,
            token,
            version,
        } => LeaseRequest::Renew {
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

fn reply_to_wire(r: LeaseReply) -> wire::LeaseReply {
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
        assert!(
            LeaseOptions::new()
                .margin(Duration::from_secs(3))
                .check()
                .is_err()
        );
        // 200 / 3800 = 5.26%
        assert_eq!(LeaseOptions::new().max_drift_ppm(), 52_631);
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
