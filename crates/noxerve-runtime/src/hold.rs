//! Holds: the state kind `hold`, run by the runtime library between the
//! workers of a service.
//!
//! A program declares a hold with [`WorkerBuilder::hold`] or
//! [`WorkerBuilder::hold_with`] and opens it with [`Worker::hold`]. The
//! [`Hold`] handle contends for the hold, says whether this worker holds
//! it and under which fencing [`Token`], confirms it, and releases or hands
//! it over:
//!
//! ```no_run
//! use noxerve_runtime::{HoldEvent, Worker};
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! let worker = Worker::builder("org.example.jobs")
//!     .admit_any() // for a closed network; see WorkerBuilder::admit
//!     .key_file("jobs.key")
//!     .data_dir("jobs-data")
//!     .hold("scheduler")
//!     .start()
//!     .await?;
//! let hold = worker.hold("scheduler")?;
//! let mut news = hold.watch();
//! let token = hold.acquire().await?;
//! println!("holding the scheduler hold under {token:?}");
//! while let Some(token) = hold.held() {
//!     // Act, and send `token` with every effect, for the sink's fence.
//!     # let _ = token;
//!     # break;
//! }
//! if let Ok(HoldEvent::Lost(token, why)) = news.recv().await {
//!     println!("lost {token:?}: {why:?}");
//! }
//! # Ok(())
//! # }
//! ```
//!
//! The state machines are those of `noxerve-replication`'s
//! [`hold`](noxerve_replication::hold) module: a voter on every worker, a
//! candidate on every worker that contends, and a [`Fence`] (or a
//! [`SinkFence`]) wherever a holder's effects land. This module carries their messages as
//! [`Frame::Hold`](crate::wire::Frame::Hold) frames, runs a contender's
//! rounds at the pace [`HoldOptions::pace`] sets, feeds the voter
//! membership's verdicts, and stores each voter's durable state. A holder
//! runs no rounds: it asks the voters when its program asks, when its
//! lifetime was suspected, when a voter or a link to one is back, and when
//! membership tells it of a change of reach, so an idle hold sends nothing.
//!
//! A hold excludes other workers, not other tasks of the same worker: the
//! worker has it, so every task that waits in `acquire` gets the same
//! token, and one that releases it ends it for all. A program that needs
//! one task at a time keeps a lock of its own beside the hold.
//!
//! # Epochs, not time
//!
//! Every grant names a new **epoch**. A holder keeps
//! the hold until it lets it go, or until membership declares its
//! lifetime over and a majority of the voters grants a newer epoch to
//! another worker. It then learns that it was superseded, from a confirm
//! round, from the new holder's announcement, or from a sink that refused
//! its effect, and stops ([`HoldEvent::Lost`]). Until it learns, it still
//! has the hold in its own eyes: only the sinks' fences keep its late
//! effects out. Nothing in the hold reads a clock; the pace decides only
//! how soon things happen.
//!
//! # Voters
//!
//! The voters are the first `k` workers of the hold's succession order,
//! placement's ranking of the view keyed by the hold's name, with `k` from
//! [`HoldOptions::voters`] or, by default, `min(5, n)` made odd for a view
//! of `n` workers. The set is **pinned**: once chosen it no longer follows
//! the view, because voter sets taken from two different views could hold
//! two disjoint majorities.
//!
//! - The first worker that contends and knows no pinned set computes it
//!   from its view. It waits until its view holds the members its join
//!   answer listed, and at least [`HoldOptions::voters`] workers when that
//!   is set.
//! - Every request carries the candidate's voter set. A voter takes the set
//!   of the first grant it accepts as its pin, stores it with its durable
//!   state, and answers requests that name another set with its own, which
//!   the candidate then uses.
//! - Every worker advertises the set it is pinned to in its membership
//!   metadata, so a worker that joins later learns it before it contends.
//!
//! A voter that leaves the group, or fails, still counts: the hold stays
//! available while a majority of the pinned voters is up.
//!
//! A voter learns which lifetime of a worker runs now from the incarnation
//! in the worker's handshake, and which have ended from membership: a
//! worker declared dead or gone. A suspicion alone ends nothing.
//!
//! # Signed answers and certificates
//!
//! Every voter signs its answers with its peer key (protocol.md, section
//! 7.5). A candidate counts an answer only if it verifies under the key of
//! the link it came on. The votes of a quorum for one grant form the
//! grant's [`Certificate`]: [`Hold::certificate`] gives it, and the holder
//! announces it to the other members, which take an announcement only with
//! a valid one. A sink outside the group checks it with a [`Fence`],
//! against the voters' keys [`Hold::voter_set`] gives, so that no process
//! can fence out the holder with an epoch nobody granted. A sink that
//! cannot check certificates uses a [`SinkFence`], which takes any token it
//! is shown.
//!
//! # Evidence
//!
//! A voter that keeps its rules never votes for two holders in one epoch.
//! Two certificates for one epoch with different holders therefore prove
//! that the voters in both lied. A worker that finds such a pair, among
//! the certificates it is announced or handed, keeps the [`Proof`] in
//! `evidence/` of its data directory, sends it to the hold's members, and
//! stops counting the liar's answers ([`HoldEvent::Evicted`]). A worker
//! that starts with stored evidence counts none of the liars' answers.
//!
//! # Scope
//!
//! A hold at [`Scope::Group`] has one instance for the whole group. At
//! [`Scope::Machine`] it has one instance per node: its voters and
//! candidates are the group's workers on the worker's node (`node` in the
//! membership metadata, from [`WorkerBuilder::node`]), and a worker whose
//! node is not named is a machine of its own. Only a machine hold can be
//! lent to local clients ([`crate::lend`]).
//!
//! # Contended and assigned holds
//!
//! A [contended](Assign::Contend) hold is held by the workers that ask for
//! it. The runtime library keeps an [assigned](Assign::Runtime) hold on the
//! first live candidate of the succession order: every worker contends
//! from its start, a holder hands the hold to an earlier candidate that is
//! back, and a holder that leaves hands it to the next candidate, with no
//! gap and no overlap.
//!
//! # Durable state
//!
//! With a data directory ([`WorkerBuilder::data_dir`]), each voter stores
//! its [`VoterDurable`](noxerve_replication::hold::VoterDurable) and its
//! pinned set in `holds/<name in hex>` there, writing a temporary file,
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
//! [`WorkerBuilder::hold`]: crate::WorkerBuilder::hold
//! [`WorkerBuilder::hold_with`]: crate::WorkerBuilder::hold_with
//! [`WorkerBuilder::data_dir`]: crate::WorkerBuilder::data_dir
//! [`WorkerBuilder::node`]: crate::WorkerBuilder::node
//! [`Worker::hold`]: crate::Worker::hold

mod calls;
mod desk;
mod events;
mod order;
mod peer;
mod send;
mod told;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use noxerve_membership::Event as MemberEvent;
use noxerve_membership::Status;
use noxerve_net::{PeerId, PeerKey};
use noxerve_placement::{View, WorkerId};
use noxerve_replication::Incarnation;
pub use noxerve_replication::hold::{
    Certificate, CertificateError, Fence, FenceRefusal, Proof, Refusal, SinkFence, SinkRefusal,
    VoterSet,
};
use noxerve_replication::hold::{
    HoldCandidate, HoldConfig, HoldEvent as MachineEvent, HoldReply, HoldRequest, Holder, Instance,
    Output, PeerMessage, RoundId, Scheme, Signature, SignedReply, SignedVote, Signer, StopReason,
    Verdict, VoteSeal, VoterKey, Wish, recovering, succession, worker_of_key,
};
use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, broadcast};

use self::calls::{Calls, Waiting};
use self::desk::{Decision, Desk, FileStore, Stored, VoterStore};
use crate::mesh::{Link, Mesh};
use crate::storage::StoragePath;
use crate::wire::{
    self, HoldCertificate, HoldFrame, HoldHolder, HoldMessage, HoldPeer, HoldProof, HoldRefusal,
    HoldRound, HoldSeal, HoldToken, HoldVote,
};
use crate::worker::WorkerError;

/// The epoch of a grant of a hold, as a stamp `(epoch, 0)`: a new one for
/// every grant. Send it with every effect of the holder, with the grant's
/// [`Certificate`] ([`Hold::certificate`]), so that a [`Fence`] can refuse
/// the effects of a former holder and every epoch nobody granted.
pub type Token = noxerve_replication::Stamp;

/// Which workers a hold's instance spans, around this worker.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum Scope {
    /// The whole group: one instance.
    #[default]
    Group,
    /// The group's workers on this worker's node: one instance per node.
    Machine,
}

/// Who decides which worker has a hold.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Assign {
    /// The workers that ask for it, with [`Hold::acquire`].
    #[default]
    Contend,
    /// The runtime library: it keeps the hold on the first live candidate
    /// of the succession order.
    Runtime,
}

/// How this worker runs a hold. All counts are of this worker's own
/// rounds, so the options may differ from worker to worker; the scope and
/// the assignment must be the same on every worker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HoldOptions {
    pace: Duration,
    voters: Option<usize>,
    scope: Scope,
    assign: Assign,
}

impl Default for HoldOptions {
    fn default() -> Self {
        Self {
            pace: Duration::from_millis(100),
            voters: None,
            scope: Scope::Group,
            assign: Assign::Contend,
        }
    }
}

impl HoldOptions {
    /// The defaults: a round every 100 ms; voters `min(5, n)` made odd.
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

    /// The number of voters, odd. By default `min(5, n)`, made odd, for the
    /// `n` workers in the view of the worker that pins the voter set. When
    /// set, the voter set is chosen only once the view holds at least that
    /// many workers.
    pub fn voters(mut self, voters: usize) -> Self {
        self.voters = Some(voters);
        self
    }

    /// Which workers the hold spans: the whole group, by default, or the
    /// workers on this worker's node.
    pub fn scope(mut self, scope: Scope) -> Self {
        self.scope = scope;
        self
    }

    /// Who decides which worker has the hold: the workers that contend,
    /// by default, or the runtime library.
    pub fn assign(mut self, assign: Assign) -> Self {
        self.assign = assign;
        self
    }

    /// The hold's scope.
    pub fn scope_of(&self) -> Scope {
        self.scope
    }

    /// Who decides which worker has the hold.
    pub fn assign_of(&self) -> Assign {
        self.assign
    }

    fn config(&self, voters: Vec<WorkerId>, instance: Instance) -> Result<HoldConfig, String> {
        HoldConfig::new(voters)
            .map(|c| c.with_instance(instance))
            .map_err(|e| e.to_string())
    }

    pub(crate) fn check(&self) -> Result<(), String> {
        self.config(vec![0], Instance::default())?;
        if self.pace.is_zero() {
            return Err("a hold needs a pace above zero".into());
        }
        match self.voters {
            Some(k) if k == 0 || k % 2 == 0 => {
                Err(format!("a hold needs an odd number of voters, not {k}"))
            }
            _ => Ok(()),
        }
    }
}

/// Why this worker no longer has a hold it held.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LostReason {
    /// A newer epoch exists: another worker was granted the hold.
    Superseded,
    /// A voter knows newer state than this worker's.
    Behind,
    /// Fewer voters than a majority answer or are in reach of this worker:
    /// it is cut off from the others, or too few are left.
    OutOfReach,
    /// It released the hold.
    Released,
    /// It handed the hold over.
    HandedOver,
    /// The worker stopped.
    Stopped,
}

impl From<StopReason> for LostReason {
    fn from(r: StopReason) -> Self {
        match r {
            StopReason::Superseded => Self::Superseded,
            StopReason::Behind => Self::Behind,
            StopReason::OutOfReach => Self::OutOfReach,
            StopReason::Released => Self::Released,
            StopReason::HandingOver { .. } => Self::HandedOver,
        }
    }
}

/// What a [`Hold::watch`] stream reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HoldEvent {
    /// This worker has the hold under the token, and may act.
    Held(Token),
    /// A majority of the voters answered that the token is still theirs
    /// and this worker's.
    Confirmed(Token),
    /// This worker still has the hold under the token, as far as it knows,
    /// but too few voters can be asked now to confirm it: another worker may
    /// have a newer epoch. It is said once, until
    /// [`Confirmed`](Self::Confirmed) follows. A sink with a fence needs
    /// nothing of it; it is for pausing work that no fence protects.
    Unconfirmed(Token),
    /// This worker no longer has the hold it held under the token.
    Lost(Token, LostReason),
    /// Another worker said it has the hold under the token, with a valid
    /// certificate.
    Holder(WorkerId, Token),
    /// A voter signed grants of one epoch to two holders: its answers no
    /// longer count, and the proof is kept.
    Evicted(WorkerId),
}

/// Why a hold operation failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum HoldError {
    /// The voters refused this worker's attempt; the most telling reason.
    #[error("the voters refused: {0:?}")]
    Refused(Refusal),
    /// No majority of the voters answered the round.
    #[error("no majority of the voters answered")]
    NoMajority,
    /// This worker does not have the hold.
    #[error("this worker does not have the hold")]
    NotHeld,
    /// The worker got the hold under this token, and the epoch ended
    /// before the call that waited for it heard of it.
    #[error("epoch {epoch} ended before the call heard of it: {1:?}", epoch = .0.epoch)]
    Ended(Token, LostReason),
    /// The successor's lifetime is not known: no link to it has opened.
    #[error("the successor is not known")]
    UnknownSuccessor,
    /// The runtime library assigns the hold: it is not released or handed
    /// over by hand.
    #[error("the runtime library assigns this hold")]
    Assigned,
    /// The worker stopped.
    #[error("the worker stopped")]
    Stopped,
}

/// A declared hold, opened with [`Worker::hold`](crate::Worker::hold).
/// See the [module documentation](self).
#[derive(Clone)]
pub struct Hold {
    mesh: Arc<Mesh>,
    rt: Arc<HoldRt>,
}

impl std::fmt::Debug for Hold {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hold")
            .field("name", &self.rt.name)
            .finish_non_exhaustive()
    }
}

impl Hold {
    pub(crate) fn new(mesh: Arc<Mesh>, rt: Arc<HoldRt>) -> Self {
        Self { mesh, rt }
    }

    /// The hold's name.
    pub fn name(&self) -> &str {
        &self.rt.name
    }

    /// Contends for the hold until this worker holds it, and returns the
    /// token under which it holds it now. The worker stays a contender
    /// until it releases or hands over the hold: if it loses the hold, it
    /// asks again. A holder that ranks after this worker gives way to it.
    /// To give up waiting, drop the future: the worker stops contending
    /// unless something else keeps it a contender, and lets go of a hold
    /// that it gets all the same.
    ///
    /// Fails with [`HoldError::Ended`] if the worker got the hold, and
    /// another part of the program let it go before this call heard of it.
    /// It does not ask again by itself, as that would claim the hold back
    /// from the next holder.
    pub async fn acquire(&self) -> Result<Token, HoldError> {
        let waiting = {
            let mut st = self.rt.lock();
            if st.stopped || self.mesh.leaving.begun() {
                return Err(HoldError::Stopped);
            }
            if let Some(t) = HoldRt::holding(&st) {
                st.calls.want();
                return Ok(t);
            }
            Waiting::begin(&self.rt, &mut st.calls, false)
        };
        #[cfg(test)]
        self.rt.woken_by.give();
        self.rt.wake.notify_one();
        self.wait_until(waiting, |_| None).await
    }

    /// Gets the hold if it is free, or fails: makes one attempt at once,
    /// and returns the token if it succeeds; why the voters refused; or
    /// [`HoldError::NoMajority`] if too few voters could be reached. The
    /// attempt has no deadline: it waits for voters that are slow to store
    /// their vote. To give up, drop the future. The worker contends only
    /// for this attempt, unless it is already a contender, and no holder
    /// gives way to it: to take the hold over from a worker that ranks
    /// later, use [`acquire`](Self::acquire).
    ///
    /// Fails with [`HoldError::Ended`] if the worker got the hold and the
    /// epoch ended, for whatever reason, before this call heard of it.
    ///
    /// A refused attempt tells the workers that the voters named. One that
    /// does not hold releases what the voters still keep for it, so a later
    /// attempt can succeed.
    pub async fn try_acquire(&self) -> Result<Token, HoldError> {
        let (waiting, failures) = {
            let mut st = self.rt.lock();
            if st.stopped || self.mesh.leaving.begun() {
                return Err(HoldError::Stopped);
            }
            if let Some(t) = HoldRt::holding(&st) {
                st.calls.want();
                return Ok(t);
            }
            let waiting = Waiting::begin(&self.rt, &mut st.calls, true);
            st.kick = true;
            self.rt.refresh(&self.mesh, &mut st);
            self.rt.kick(&self.mesh, &mut st);
            (waiting, st.failures)
        };
        #[cfg(test)]
        self.rt.woken_by.give();
        self.rt.wake.notify_one();
        self.wait_until(waiting, move |st| {
            (st.failures > failures).then_some(match st.last_failure {
                Some(r) => HoldError::Refused(r),
                None => HoldError::NoMajority,
            })
        })
        .await
    }

    /// Waits until this worker gets the hold, or `fail` says why not.
    async fn wait_until(
        &self,
        waiting: Waiting<'_>,
        fail: impl Fn(&RtState) -> Option<HoldError>,
    ) -> Result<Token, HoldError> {
        loop {
            let changed = self.rt.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            {
                let mut st = self.rt.lock();
                if st.stopped {
                    return Err(HoldError::Stopped);
                }
                if let Some(result) = waiting.result(&mut st.calls) {
                    return result;
                }
                if let Some(e) = fail(&st) {
                    return Err(e);
                }
            }
            changed.await;
        }
    }

    /// The token under which this worker has the hold, as far as it
    /// knows now, or `None`. Check it before every action, and send the
    /// token with the action: a newer holder may exist that this worker
    /// has not heard of yet, and only a sink's fence refuses its effects.
    pub fn held(&self) -> Option<Token> {
        HoldRt::holding(&self.rt.lock())
    }

    /// The last epoch in which this worker had the hold and has it no
    /// more, and why it ended; `None` if none has ended since the worker
    /// started.
    pub fn ended(&self) -> Option<(Token, LostReason)> {
        self.rt.lock().ended
    }

    /// Asks a majority of the voters now whether this worker's token is
    /// still their newest and this worker's; returns the token once they
    /// answer yes. Narrows, before an effect on a sink that cannot check
    /// tokens, the time in which a newer holder may exist unknown to this
    /// worker; it cannot close it. [`HoldError::NotHeld`] if this worker
    /// does not have the hold, or stops holding it meanwhile.
    pub async fn confirm(&self) -> Result<Token, HoldError> {
        let (token, confirmed) = {
            let mut st = self.rt.lock();
            let Some(token) = HoldRt::holding(&st) else {
                return Err(HoldError::NotHeld);
            };
            // A round under way may have older votes: the one after counts.
            let under_way = u64::from(st.candidate.as_ref().is_some_and(|c| c.is_confirming()));
            let confirmed = st.confirmed + under_way;
            let out = st.candidate_mut().map(HoldCandidate::confirm);
            self.rt.run(&self.mesh, &mut st, out.unwrap_or_default());
            (token, confirmed)
        };
        loop {
            let changed = self.rt.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            {
                let st = self.rt.lock();
                if HoldRt::holding(&st) != Some(token) {
                    return Err(HoldError::NotHeld);
                }
                if st.confirmed > confirmed {
                    return Ok(token);
                }
            }
            changed.await;
        }
    }

    /// The certificate of the token under which this worker has the hold:
    /// the signed votes of the quorum that granted it. Send it with every
    /// effect to a sink that checks certificates.
    pub fn certificate(&self) -> Option<Certificate> {
        self.rt.certificate()
    }

    /// What a sink pins to check this hold's certificates with a
    /// [`Fence`]: the instance and the voters' keys, once this worker knows
    /// every voter's key from its signed answers.
    pub fn voter_set(&self) -> Option<VoterSet> {
        let st = self.rt.lock();
        self.rt.voter_set(&self.mesh, &st)
    }

    /// Takes in a token learned from a sink that cannot check certificates,
    /// such as the newest token it names when it refuses an effect: if it
    /// is newer than this worker's, this worker stops having the hold
    /// ([`LostReason::Superseded`]).
    pub fn observe(&self, token: Token) {
        let mut st = self.rt.lock();
        if let Some(c) = st.candidate_mut() {
            let out = c.observe(token);
            self.rt.run(&self.mesh, &mut st, out);
        }
    }

    /// Takes in a certified token learned elsewhere, such as the newest
    /// certificate a [`Fence`] names when it refuses an effect. A
    /// certificate that does not show a quorum of the hold's voters changes
    /// nothing; one for a newer epoch stops this worker having the hold
    /// ([`LostReason::Superseded`]), and one for this worker's own epoch
    /// with another holder convicts the voters that signed both.
    pub fn observe_certified(&self, certificate: &Certificate) {
        let mut st = self.rt.lock();
        self.rt
            .take_certificate(&self.mesh, &mut st, certificate.clone());
    }

    /// The holder this worker knows of: itself, or the worker that last
    /// announced the newest epoch, until it announces that it stopped.
    pub fn holder(&self) -> Option<(WorkerId, Token)> {
        let st = self.rt.lock();
        if let Some(t) = HoldRt::holding(&st) {
            return Some((self.rt.me, t));
        }
        st.holder
    }

    /// The pinned voter set this worker uses, once it knows one.
    pub fn voters(&self) -> Option<Vec<WorkerId>> {
        self.rt.lock().voters.clone()
    }

    /// A stream of [`HoldEvent`]s from now on. A subscriber that falls
    /// more than 256 events behind loses the oldest.
    pub fn watch(&self) -> broadcast::Receiver<HoldEvent> {
        self.rt.events.subscribe()
    }

    /// Stops contending, and if this worker has the hold, stops acting
    /// under it and releases it, so that another contender can be granted
    /// it. Returns once a majority of the voters took the release,
    /// however long that takes: the release is asked again of the voters
    /// that have not taken it. Fails with [`HoldError::NotHeld`] if this
    /// worker did not hold it, [`HoldError::NoMajority`] if it was handed
    /// the hold again before the release completed, or if membership
    /// declared so many voters dead or departed that no majority can take
    /// it, and
    /// [`HoldError::Assigned`] for an assigned hold.
    ///
    /// A majority that took the release frees this worker's epoch, not
    /// every voter: a voter of it may keep another worker's stray grant
    /// from a race this worker won, and the voters outside it may not have
    /// taken the release yet. An attempt that those refuse tells the
    /// workers they name, which release what they do not hold, and a later
    /// attempt is granted.
    pub async fn release(&self) -> Result<(), HoldError> {
        self.give_up(None).await
    }

    /// Stops acting under the hold and hands it over to worker `to`, in its
    /// current lifetime: each voter that takes the handover grants the next
    /// epoch to `to`, and with the votes of a majority this worker sends
    /// `to` the certificate, under which it has the hold at once. There is
    /// no gap and no overlap. This worker stops contending; `to` contends
    /// from then on, as if it had called [`acquire`](Self::acquire).
    ///
    /// Fails with [`HoldError::UnknownSuccessor`] if no link to `to` has
    /// told this worker its lifetime, and with [`HoldError::NoMajority`] if
    /// no majority of the voters can take the handover any more; the hold is
    /// then released, and `to` is told to ask for it.
    pub async fn handover(&self, to: WorkerId) -> Result<(), HoldError> {
        let successor = {
            let st = self.rt.lock();
            let incarnation = st
                .lifetimes
                .get(&to)
                .copied()
                .ok_or(HoldError::UnknownSuccessor)?;
            Holder {
                worker: to,
                incarnation,
            }
        };
        self.give_up(Some(successor)).await
    }

    /// Stops acting under the hold and hands it over to the worker the
    /// runtime library places next for it: the first candidate of its
    /// succession order, this worker left out, whose lifetime a link has
    /// told this worker. Otherwise as [`handover`](Self::handover): no gap,
    /// no overlap, and the successor contends from then on.
    ///
    /// Fails with [`HoldError::UnknownSuccessor`] if no other candidate's
    /// lifetime is known yet.
    pub async fn handover_next(&self) -> Result<(), HoldError> {
        let successor = {
            let st = self.rt.lock();
            self.rt
                .successor(&self.mesh, &st)
                .ok_or(HoldError::UnknownSuccessor)?
        };
        self.give_up(Some(successor)).await
    }

    /// Whether a link to `worker` told this worker its lifetime: a
    /// [`handover`](Self::handover) to it can go.
    #[cfg(test)]
    pub(crate) fn knows(&self, worker: WorkerId) -> bool {
        self.rt.lock().lifetimes.contains_key(&worker)
    }

    /// Whether an attempt for the hold is under way.
    #[cfg(test)]
    pub(crate) fn attempts(&self) -> bool {
        self.rt.lock().attempting
    }

    async fn give_up(&self, to: Option<Holder>) -> Result<(), HoldError> {
        if self.rt.options.assign == Assign::Runtime {
            return Err(HoldError::Assigned);
        }
        let (let_go, handed, not_handed) = {
            let mut st = self.rt.lock();
            let holds = HoldRt::holding(&st).is_some();
            st.calls.let_go(holds);
            if HoldRt::holding(&st).is_none() {
                // An attempt still under way is given up, so that it
                // cannot win a hold this worker no longer wants.
                if let Some(c) = st.candidate_mut() {
                    let out = c.abandon();
                    self.rt.run(&self.mesh, &mut st, out);
                }
                return Err(HoldError::NotHeld);
            }
            let c = st.candidate_mut().expect("a holder has a candidate");
            let out = match to {
                Some(to) => c.hand_over(to),
                None => c.release(),
            };
            let counts = (st.let_go, st.handed, st.not_handed);
            self.rt.run(&self.mesh, &mut st, out);
            counts
        };
        self.rt.wake.notify_one();
        loop {
            let changed = self.rt.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            {
                let st = self.rt.lock();
                if to.is_some() {
                    if st.handed > handed {
                        return Ok(());
                    }
                    if st.not_handed > not_handed {
                        return Err(HoldError::NoMajority);
                    }
                } else if st.let_go > let_go {
                    return Ok(());
                }
                if st.stopped {
                    return Err(HoldError::Stopped);
                }
                if st.candidate.as_ref().is_none_or(|c| !c.is_releasing()) {
                    return Err(HoldError::NoMajority);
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

/// Rounds between two asks for the voters' keys this worker does not know.
const PROBE_ROUNDS: u64 = 10;

/// Epochs whose certificates a worker keeps, to find two for one epoch.
const KNOWN_EPOCHS: usize = 16;

/// Signs a voter's answers with the worker's peer key.
pub(crate) struct PeerSigner<'a>(pub(crate) &'a PeerKey);

impl Signer for PeerSigner<'_> {
    fn key(&self) -> VoterKey {
        self.0.public_key()
    }

    fn sign(&self, message: &[u8]) -> Signature {
        self.0.sign(message)
    }
}

/// A proof against a voter, as a worker keeps it in its data directory.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
struct Evidence {
    /// The hold it was found in.
    hold: String,
    /// The instance both votes are about.
    #[serde(with = "wire::plain_bytes")]
    instance: Vec<u8>,
    /// The two votes.
    proof: HoldProof,
}

/// One declared hold on one worker: its voter, its candidate and its
/// rounds.
pub(crate) struct HoldRt {
    /// This hold, to hand to the tasks it starts.
    this: Weak<HoldRt>,
    name: String,
    options: HoldOptions,
    me: WorkerId,
    /// This start's incarnation: names the candidate's rounds.
    incarnation: Incarnation,
    /// Where proofs against voters are kept, if the worker has a data
    /// directory.
    evidence: Option<StoragePath>,
    /// The voter.
    desk: Desk,
    /// The members the join answer listed, the last if it joined again:
    /// the voter set is not chosen before they are in the view.
    admitted: Mutex<Vec<WorkerId>>,
    state: Mutex<RtState>,
    /// The members in scope, as last ranked.
    ranked: Mutex<Option<Arc<order::Ranked>>>,
    /// The pinned set, advertised in membership metadata. Kept apart from
    /// `state`, so that reading the metadata never waits for the hold.
    advert: Mutex<Option<Vec<WorkerId>>>,
    /// Rounds this worker ran.
    rounds: AtomicU64,
    /// Notified after every round.
    ticked: Notify,
    changed: Notify,
    wake: Notify,
    /// What woke the hold through `wake`, for the depth check.
    #[cfg(test)]
    woken_by: crate::depth::Handoff,
    events: broadcast::Sender<HoldEvent>,
}

struct RtState {
    /// The voter set this worker's candidate uses.
    voters: Option<Vec<WorkerId>>,
    candidate: Option<HoldCandidate>,
    /// The voter set the candidate was built with.
    cand_voters: Vec<WorkerId>,
    /// The rank that the last `back` to each member carried.
    told: told::Told,
    /// The voters this worker last asked the mesh for direct links to.
    linked: BTreeSet<WorkerId>,
    /// The program's calls that wait for the hold.
    calls: Calls,
    /// The worker leaves: it wants no hold any more.
    leaving: bool,
    /// The worker lends the hold to a client now: it keeps it until the
    /// lending ends, and hands it to no better-ranked candidate meanwhile.
    lent: bool,
    /// A `try_acquire` waits for its attempt to start.
    kick: bool,
    stopped: bool,
    /// The holder another worker announced, with the newest epoch.
    holder: Option<(WorkerId, Token)>,
    /// The refusals the current attempt got, each with the newest token its
    /// voter has granted.
    refusals: Vec<(Refusal, Token)>,
    attempting: bool,
    failures: u64,
    last_failure: Option<Refusal>,
    /// Releases and handovers a majority took.
    let_go: u64,
    /// Confirm rounds a majority answered.
    confirmed: u64,
    held: Option<Token>,
    /// The last epoch this worker held that ended, and why.
    ended: Option<(Token, LostReason)>,
    conflict: bool,
    /// Handovers a majority took, and those it did not.
    handed: u64,
    not_handed: u64,
    /// The lifetimes of other workers, as their handshakes said.
    lifetimes: BTreeMap<WorkerId, Incarnation>,
    /// The latest `back` of each worker outside this worker's view, taken
    /// once the view holds the sender: its rank is known only then.
    unranked: BTreeMap<WorkerId, PeerMessage>,
    /// Certificates seen for recent epochs, to find two for one epoch.
    known: BTreeMap<Token, Vec<Certificate>>,
    /// Keys that a proof shows lied: their answers do not count.
    evicted: BTreeSet<VoterKey>,
    /// Rounds until the next ask for voters' keys.
    probe_in: u64,
    /// [`Mesh::changes`] when the advertised voter sets were last read.
    looked: Option<u64>,
}

impl RtState {
    /// How much this worker wants the hold now.
    fn wish(&self) -> Wish {
        match self.leaving {
            true => Wish::Nothing,
            false => self.calls.wish(),
        }
    }

    fn contends(&self) -> bool {
        self.wish() > Wish::Nothing
    }

    /// The candidate, told how much this worker wants the hold now. Every
    /// step of it goes through here.
    fn candidate_mut(&mut self) -> Option<&mut HoldCandidate> {
        let wish = self.wish();
        let candidate = self.candidate.as_mut()?;
        candidate.set_wish(wish);
        Some(candidate)
    }
}

/// What a voter answers.
enum Answer {
    Reply(SignedReply),
    Voters(Vec<WorkerId>),
}

/// Where the voter of hold `name` keeps its state in `data_dir`. A data
/// directory that keeps it in the older place, `leases/`, has it moved
/// first, so that the voter never starts from nothing while its state
/// exists.
/// The number of voters that a hold chooses by default in a view of `n`
/// workers: `min(5, n)`, made odd.
pub(crate) const fn default_voters(n: usize) -> usize {
    let k = if n < 1 {
        1
    } else if n > 5 {
        5
    } else {
        n
    };
    if k % 2 == 0 { k - 1 } else { k }
}

fn voter_file(data_dir: &StoragePath, name: &str) -> std::io::Result<StoragePath> {
    let file = data_dir.join("holds").join(hex(name.as_bytes()));
    let older = data_dir.join("leases").join(hex(name.as_bytes()));
    if file.read()?.is_none() && older.read()?.is_some() {
        older.rename(&file)?;
    }
    Ok(file)
}

impl HoldRt {
    /// The hold `name` on worker `me` at its incarnation, with the voter's
    /// state loaded from `data_dir` if there is one.
    pub(crate) fn new(
        name: &str,
        options: HoldOptions,
        (me, incarnation): (WorkerId, Incarnation),
        data_dir: Option<&StoragePath>,
        admitted: Vec<WorkerId>,
    ) -> Result<Arc<Self>, WorkerError> {
        let file = data_dir.map(|d| voter_file(d, name)).transpose()?;
        let stored = match &file {
            None => None,
            Some(file) => match file.read()? {
                Some(bytes) => {
                    let stored: Stored = wire::from_cbor(&bytes).map_err(|f| {
                        WorkerError::Invalid(format!("{}: {}", file.path().display(), f.message))
                    })?;
                    // Another worker's state: this worker never voted.
                    (stored.worker == me).then(|| (stored.durable(), stored.voters))
                }
                None => None,
            },
        };
        let pinned = stored.as_ref().and_then(|(_, p)| p.clone());
        let store = file.map(|f| Arc::new(FileStore(f)) as Arc<dyn VoterStore>);
        let evidence = data_dir.map(|d| d.join("evidence"));
        let evicted = match &evidence {
            Some(dir) => load_evidence(dir)?,
            None => BTreeSet::new(),
        };
        let mut calls = Calls::default();
        if options.assign == Assign::Runtime {
            calls.want();
        }
        let (events, _) = broadcast::channel(256);
        let desk = Desk::new(me, store, stored);
        // No link tells the voter of its own worker's start: a grant it
        // stored for an earlier one is of a lifetime that is over.
        desk.lifetime(me, incarnation);
        Ok(Arc::new_cyclic(|this| Self {
            this: this.clone(),
            name: name.to_string(),
            options,
            me,
            incarnation,
            evidence,
            desk,
            admitted: Mutex::new(admitted),
            ranked: Mutex::default(),
            state: Mutex::new(RtState {
                voters: pinned.clone(),
                candidate: None,
                cand_voters: Vec::new(),
                told: told::Told::default(),
                linked: BTreeSet::new(),
                calls,
                leaving: false,
                lent: false,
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
                ended: None,
                conflict: false,
                handed: 0,
                not_handed: 0,
                lifetimes: BTreeMap::new(),
                unranked: BTreeMap::new(),
                known: BTreeMap::new(),
                evicted,
                probe_in: 0,
                looked: None,
            }),
            advert: Mutex::new(pinned),
            rounds: AtomicU64::new(0),
            ticked: Notify::new(),
            changed: Notify::new(),
            wake: Notify::new(),
            #[cfg(test)]
            woken_by: Default::default(),
            events,
        }))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, RtState> {
        self.state.lock().expect("hold lock")
    }

    /// Whether the worker lends the hold to a client now.
    pub(crate) fn set_lent(&self, lent: bool) {
        self.lock().lent = lent;
    }

    /// The hold's name.
    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    /// The certificate of the token this worker holds, if it has the hold.
    pub(crate) fn certificate(&self) -> Option<Certificate> {
        let st = self.lock();
        Self::holding(&st)?;
        st.candidate.as_ref()?.certificate().cloned()
    }

    /// This worker's id.
    pub(crate) fn me(&self) -> WorkerId {
        self.me
    }

    /// The options this worker runs the hold with.
    pub(crate) fn options(&self) -> &HoldOptions {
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

    /// A stream of the hold's events, as [`Hold::watch`] gives.
    pub(crate) fn subscribe(&self) -> broadcast::Receiver<HoldEvent> {
        self.events.subscribe()
    }

    /// The membership metadata entry that advertises the pinned set.
    pub(crate) fn advert(&self) -> Option<(String, String)> {
        let pinned = self.advert.lock().expect("advert lock").clone()?;
        Some((
            format!("{}{}", wire::META_HOLD, self.name),
            ids_text(&pinned),
        ))
    }

    fn holding(st: &RtState) -> Option<Token> {
        if st.stopped {
            return None;
        }
        st.candidate.as_ref()?.holding()
    }

    /// Stops the hold on this worker: it no longer holds it, contends or
    /// votes. Nothing is sent.
    pub(crate) fn stop(&self) {
        let mut st = self.lock();
        st.stopped = true;
        self.lost(&mut st, LostReason::Stopped);
        st.candidate = None;
        drop(st);
        self.changed.notify_waiters();
        self.ticked.notify_waiters();
    }

    /// Takes in that worker `member` runs incarnation `incarnation` now, as
    /// its handshake said.
    pub(crate) fn lifetime(&self, mesh: &Arc<Mesh>, member: WorkerId, incarnation: Incarnation) {
        self.desk.lifetime(member, incarnation);
        let mut st = self.lock();
        if st.lifetimes.insert(member, incarnation) != Some(incarnation) {
            st.told.forget(member);
        }
        drop(st);
        self.answer_waiting(mesh);
    }

    /// The instance this worker's hold is, at its scope: the bytes every
    /// vote signs.
    pub(crate) fn instance(&self, mesh: &Mesh) -> Instance {
        let scope = match self.options.scope {
            Scope::Group => "group".to_string(),
            Scope::Machine => match mesh.announced(wire::META_NODE) {
                Some(node) => format!("machine/{node}"),
                None => format!("machine/worker:{}", self.me),
            },
        };
        Instance::new(mesh.service(), &self.name, &scope, None)
    }

    /// The voters' keys, with the instance, once every voter's is known.
    fn voter_set(&self, mesh: &Mesh, st: &RtState) -> Option<VoterSet> {
        let c = st.candidate.as_ref()?;
        let known = c.voter_keys();
        let keys: Option<Vec<VoterKey>> = c
            .config()
            .voters()
            .iter()
            .map(|v| known.get(v).copied())
            .collect();
        Some(VoterSet::new(self.instance(mesh), keys?))
    }

    /// Hands the hold on before the worker leaves: an assigned hold to the
    /// next candidate, any other released. Returns once a handover round
    /// ends; a release is not waited for, as the worker's departure ends
    /// its lifetime at every voter, and with it the voter's grant.
    pub(crate) async fn hand_off(&self, mesh: &Arc<Mesh>) {
        {
            let mut st = self.lock();
            if Self::holding(&st).is_none() {
                return;
            }
            st.leaving = true;
            let successor = match self.options.assign {
                Assign::Runtime => self.successor(mesh, &st),
                Assign::Contend => None,
            };
            let c = st.candidate_mut().expect("a holder has a candidate");
            let out = match successor {
                Some(s) => c.hand_over(s),
                None => c.release(),
            };
            self.run(mesh, &mut st, out);
        }
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            {
                let st = self.lock();
                if st.stopped || st.candidate.as_ref().is_none_or(|c| !c.is_handing_over()) {
                    return;
                }
            }
            changed.await;
        }
    }

    /// Takes in what changed whenever something wakes the hold, until the
    /// worker stops. Its rounds come from the worker's pacer, every
    /// [`pace`](Self::pace).
    pub(crate) async fn drive(self: Arc<Self>, mesh: Weak<Mesh>) {
        loop {
            self.wake.notified().await;
            let Some(m) = mesh.upgrade() else { break };
            // In test builds, what an operation hands on to this task
            // continues its stack, for the depth check.
            #[cfg(test)]
            self.woken_by.run(|| self.look(&m));
            #[cfg(not(test))]
            self.look(&m);
        }
    }

    /// The time between two of this worker's rounds of the hold.
    pub(crate) fn pace(&self) -> Duration {
        self.options.pace
    }

    /// One round: the candidate's, if it contends or has a round under
    /// way.
    pub(crate) fn round(&self, mesh: &Arc<Mesh>) {
        self.rounds.fetch_add(1, Ordering::Relaxed);
        let mut st = self.lock();
        if !st.stopped {
            self.refresh(mesh, &mut st);
            self.kick(mesh, &mut st);
            // A release is asked again each round until it ends.
            if (st.candidate.as_ref()).is_some_and(HoldCandidate::waits_for_release) {
                self.tell_reach(mesh, &mut st);
            }
            self.let_go_unwanted(mesh, &mut st);
            let contends = st.contends();
            match st.candidate_mut() {
                Some(c) if contends => {
                    let out = c.resume();
                    self.run(mesh, &mut st, out);
                }
                _ => self.after(&mut st),
            }
            self.probe(mesh, &mut st);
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
        self.let_go_unwanted(mesh, &mut st);
        self.after(&mut st);
    }

    /// Lets go of what the program no longer waits for: a hold, an attempt
    /// under way, which has no other end while its votes decide nothing,
    /// and the epoch kept after a failed one.
    fn let_go_unwanted(&self, mesh: &Arc<Mesh>, st: &mut RtState) {
        if st.contends() {
            return;
        }
        let Some(c) = st.candidate_mut() else {
            return;
        };
        let out = match c.holding() {
            Some(_) => c.release(),
            None => c.abandon(),
        };
        self.run(mesh, st, out);
    }

    /// Starts the attempt a `try_acquire` waits for, once there is a
    /// candidate free to make it.
    fn kick(&self, mesh: &Arc<Mesh>, st: &mut RtState) {
        st.kick &= st.calls.tries();
        if !st.kick {
            return;
        }
        let out = match st.candidate_mut() {
            // Ask now, as a successor does, rather than after the rank's
            // wait.
            Some(c) if c.is_idle() => c.ask_now(),
            _ => return,
        };
        st.kick = false;
        self.run(mesh, st, out);
    }

    /// Learns a pinned voter set, pins one if this worker contends and none
    /// is known, and keeps the candidate in line with the set and the view.
    fn refresh(&self, mesh: &Arc<Mesh>, st: &mut RtState) {
        // What others advertise changes with what this worker knows of them.
        let changes = mesh.changes();
        if st.voters.is_none() && st.looked != Some(changes) {
            st.voters = self.advertised(mesh);
            st.looked = Some(changes);
        }
        let ranked = self.ranked(mesh);
        if st.voters.is_none() && st.contends() && self.settled(mesh) {
            let n = ranked.order.len();
            let k = self.options.voters.unwrap_or(default_voters(n));
            if n >= k {
                let mut set: Vec<WorkerId> = ranked.order.iter().copied().take(k).collect();
                set.sort_unstable();
                st.voters = Some(set);
            }
        }
        let Some(voters) = st.voters.clone() else {
            return;
        };
        let rank = ranked.own() as u32;
        let stale = st
            .candidate
            .as_ref()
            .is_some_and(|c| c.is_idle() && (c.rank() != rank || st.cand_voters != voters));
        let wish = st.wish();
        if st.candidate.is_none() || stale {
            let Ok(config) = self.options.config(voters.clone(), self.instance(mesh)) else {
                return;
            };
            let mut candidate = HoldCandidate::new(self.me, self.incarnation, config, rank);
            if let Some(earlier) = &st.candidate {
                candidate.continue_from(earlier);
            }
            for &key in &st.evicted {
                candidate.evict(key);
            }
            st.cand_voters = voters;
            st.candidate = Some(candidate);
            self.tell_reach(mesh, st);
        } else if let Some(c) = st.candidate.as_mut() {
            c.set_wish(wish);
            let changed = c.rank() != rank;
            let mut out = c.set_rank(rank);
            // Each member named in the attempt that this one now ranks
            // before hears its new rank, unless a `back` it took about the
            // same epoch ranks before it too: it made way on that one, and
            // each view that changes would tell it again for nothing. One
            // that left the view hears nothing.
            let after = |h: &WorkerId| {
                let needs = |o| c.named_epoch(*h).is_none_or(|t| st.told.needs(*h, t, o));
                ranked
                    .rank(*h)
                    .is_some_and(|o| (rank as usize) < o && needs(o))
            };
            if changed {
                let tell: Vec<WorkerId> = (c.named_holders().into_iter())
                    .filter(|h| after(h))
                    .collect();
                for holder in tell {
                    out.extend(c.tell_rank(holder));
                }
            }
            self.run(mesh, st, out);
        }
        self.take_ranked(mesh, st);
    }

    /// Whether the view has settled enough to choose a voter set from it,
    /// or to take a worker it does not hold for gone.
    fn settled(&self, mesh: &Mesh) -> bool {
        let view = mesh.view();
        let listed = self.listed().iter().all(|w| view.contains(*w));
        let enough = self.scoped(mesh).members().len() >= self.options.voters.unwrap_or(1);
        enough && (listed || self.rounds() >= SETTLE_ROUNDS)
    }

    /// The voter set another member in scope advertises, if any; the one
    /// most of them advertise if they disagree.
    fn advertised(&self, mesh: &Arc<Mesh>) -> Option<Vec<WorkerId>> {
        let key = format!("{}{}", wire::META_HOLD, self.name);
        let scoped = self.scoped(mesh);
        let mut counts: Vec<(Vec<WorkerId>, usize)> = Vec::new();
        for (w, text) in mesh.peer_meta_of(&key) {
            if !scoped.contains(w) {
                continue;
            }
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
                    // An attempt begins with its pre-vote; its grant round,
                    // and a probe for keys, begin none.
                    if let HoldRequest::PreVote {
                        round,
                        probe: false,
                        ..
                    } = request
                    {
                        st.told.asks(round);
                    }
                    let voters = st.voters.clone().unwrap_or_default();
                    if to == self.me {
                        self.ask_self(mesh, voters, request);
                    } else {
                        self.ask(mesh, to, voters, request);
                    }
                }
                Output::Peer(to, message) => {
                    // A holder that ranks before this worker does not hand
                    // it the hold: the epoch its attempt asked for is
                    // released at once, not kept for a handover. The back
                    // still goes, for a worker that no longer holds.
                    if let PeerMessage::Back { rank, token, .. } = message {
                        st.told.sent(to, token, rank);
                        let ranked = self.ranked(mesh);
                        let place = |w| ranked.rank(w);
                        if place(to).is_some_and(|h| place(self.me).is_none_or(|me| h < me))
                            && let Some(c) = st.candidate_mut()
                        {
                            queue.extend(c.release_kept());
                        }
                    }
                    if to == self.me {
                        if let Some(c) = st.candidate_mut() {
                            queue.extend(c.handle_peer(self.me, message));
                        }
                    } else {
                        let claims = matches!(message, PeerMessage::Back { claims: true, .. });
                        let voters = st.voters.clone().unwrap_or_default();
                        let message = HoldMessage::Peer {
                            voters,
                            message: peer_to_wire(message),
                        };
                        match claims {
                            true => self.claim(mesh, to, message),
                            false => self.send(mesh, to, message),
                        }
                    }
                }
                Output::Withdraw(to, round) if to == self.me => {
                    self.desk.withdraw((self.me, 0), round);
                    let own = self.post_due(mesh, self.desk.due());
                    if let Some(c) = st.candidate_mut() {
                        for reply in own {
                            queue.extend(c.handle(self.me, reply));
                        }
                    }
                }
                Output::Withdraw(to, round) => {
                    let round = round_to_wire(round);
                    self.send(mesh, to, HoldMessage::Withdraw { round });
                }
                Output::Event(event) => {
                    let unwanted = matches!(event, MachineEvent::Acquired { .. }) && !st.contends();
                    self.event(mesh, st, event);
                    // An attempt that began while the worker contended won
                    // after it stopped: it lets the hold go at once.
                    if unwanted && let Some(c) = st.candidate_mut() {
                        queue.extend(c.release());
                    }
                }
            }
        }
        self.link_voters(mesh, st);
        self.after(st);
    }

    /// A contender wants a direct link to each of its voters, so that its
    /// frames take one hop and each voter sees a path from it, as a
    /// handover to it needs; the mesh's links machine dials them, and
    /// nobody waits for that.
    fn link_voters(&self, mesh: &Arc<Mesh>, st: &mut RtState) {
        let voters = st.voters.as_deref().unwrap_or_default();
        let want: BTreeSet<WorkerId> = match st.contends() {
            true => voters.iter().copied().filter(|&v| v != self.me).collect(),
            false => BTreeSet::new(),
        };
        if want != st.linked {
            st.linked = want.clone();
            mesh.want_direct(&self.name, want);
        }
    }

    /// Hands a request of this worker's candidate to its own voter, in a
    /// task: the voter may have to store first.
    fn ask_self(&self, mesh: &Arc<Mesh>, voters: Vec<WorkerId>, request: HoldRequest) {
        let Some(rt) = self.this.upgrade() else {
            return;
        };
        let mesh = mesh.clone();
        mesh.driver.clone().spawn(async move {
            let Some(answer) = rt.answer(&mesh, rt.me, 0, &voters, &request).await else {
                return;
            };
            let mut st = rt.lock();
            if st.stopped {
                return;
            }
            match answer {
                Answer::Reply(reply) => rt.take_reply(&mesh, &mut st, rt.me, reply),
                Answer::Voters(set) => rt.adopt(&mesh, &mut st, rt.me, set),
            }
        });
    }

    fn take_reply(&self, mesh: &Arc<Mesh>, st: &mut RtState, from: WorkerId, reply: SignedReply) {
        match st.candidate_mut() {
            Some(c) => {
                let out = c.handle(from, reply);
                self.run(mesh, st, out);
            }
            None => self.after(st),
        }
    }

    /// Asks the voters whose keys this worker does not know yet, every
    /// [`PROBE_ROUNDS`] rounds, until it knows them all.
    fn probe(&self, mesh: &Arc<Mesh>, st: &mut RtState) {
        if self.voter_set(mesh, st).is_some() || st.candidate.is_none() {
            return;
        }
        if st.probe_in > 0 {
            st.probe_in -= 1;
            return;
        }
        st.probe_in = PROBE_ROUNDS;
        let out = st.candidate_mut().map(HoldCandidate::probe);
        self.run(mesh, st, out.unwrap_or_default());
    }

    /// Takes in a certificate shown by another worker or a sink: kept if
    /// valid, checked against the others for its epoch, and passed to the
    /// candidate, which stops holding an older epoch.
    fn take_certificate(&self, mesh: &Arc<Mesh>, st: &mut RtState, certificate: Certificate) {
        if !st
            .candidate
            .as_ref()
            .is_some_and(|c| c.certified(&certificate))
        {
            return;
        }
        self.remember(mesh, st, certificate.clone());
        if let Some(c) = st.candidate_mut() {
            let out = c.observe_certified(&certificate);
            self.run(mesh, st, out);
        }
    }

    /// Keeps `certificate`, already checked, among those of recent epochs;
    /// one for an epoch that another certificate gave another holder
    /// convicts the voters that signed both.
    fn remember(&self, mesh: &Arc<Mesh>, st: &mut RtState, certificate: Certificate) {
        let instance = self.instance(mesh);
        let seen = st.known.entry(certificate.token).or_default();
        let proofs: Vec<Proof> = seen
            .iter()
            .flat_map(|c| Proof::between(&instance, c, &certificate))
            .collect();
        if seen.iter().all(|c| c.holder != certificate.holder) {
            seen.push(certificate);
        }
        while st.known.len() > KNOWN_EPOCHS {
            st.known.pop_first();
        }
        for proof in proofs {
            self.convict(mesh, st, proof);
        }
    }

    /// Takes in a proof against a voter: once valid and new, its answers no
    /// longer count, it is kept and sent to the hold's members, and the
    /// program hears of it.
    fn convict(&self, mesh: &Arc<Mesh>, st: &mut RtState, proof: Proof) {
        if proof.instance != self.instance(mesh) || !proof.verify(Scheme::ED25519) {
            return;
        }
        let key = proof.liar();
        if !st.evicted.insert(key) {
            return;
        }
        let liar = worker_of_key(&key);
        if let Some(c) = st.candidate_mut() {
            let out = c.evict(key);
            self.run(mesh, st, out);
        }
        let wire = proof_to_wire(&proof);
        if let Some(dir) = &self.evidence {
            let record = Evidence {
                hold: self.name.clone(),
                instance: proof.instance.as_bytes().to_vec(),
                proof: wire.clone(),
            };
            let file = dir.join(hex(&key));
            let bytes = wire::to_cbor(&record);
            drop(mesh.driver.block(move || file.write(&bytes)));
        }
        for w in self.scoped(mesh).members() {
            if *w != self.me {
                self.send(mesh, *w, HoldMessage::Proof(wire.clone()));
            }
        }
        let _ = self.events.send(HoldEvent::Evicted(liar));
        fault(
            mesh,
            format!(
                "hold {}: voter {liar} signed grants of epoch {} to two holders; its answers no longer count",
                self.name, proof.first.token.epoch
            ),
        );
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
            MachineEvent::Acquired { token, certificate } => {
                st.held = Some(token);
                st.calls.granted(token);
                self.remember(mesh, st, certificate.clone());
                let _ = self.events.send(HoldEvent::Held(token));
                self.announce(mesh, token, Some(&certificate));
            }
            MachineEvent::Confirmed { token } => {
                st.confirmed += 1;
                let _ = self.events.send(HoldEvent::Confirmed(token));
            }
            MachineEvent::Unconfirmed { token } => {
                let _ = self.events.send(HoldEvent::Unconfirmed(token));
            }
            MachineEvent::Stopped { token, reason } => {
                self.lost(st, reason.into());
                self.announce(mesh, token, None);
            }
            MachineEvent::Released { .. } => st.let_go += 1,
            MachineEvent::HandedOver { certificate, .. } => {
                st.let_go += 1;
                st.handed += 1;
                self.remember(mesh, st, certificate);
            }
            MachineEvent::NotHandedOver { .. } => st.not_handed += 1,
            MachineEvent::Refused { refusal, highest } => st.refusals.push((refusal, highest)),
        }
    }

    /// The epoch this worker held has ended.
    fn lost(&self, st: &mut RtState, why: LostReason) {
        if let Some(token) = st.held.take() {
            st.ended = Some((token, why));
            st.calls.ended(why);
            let _ = self.events.send(HoldEvent::Lost(token, why));
        }
    }

    /// Tells every other member in scope that this worker holds the hold
    /// under `token`, by `certificate`, or, without one, that it stopped.
    /// One that comes later, or whose link was down, is told when it is
    /// [back](Self::back).
    fn announce(&self, mesh: &Arc<Mesh>, token: Token, certificate: Option<&Certificate>) {
        for w in self.scoped(mesh).members() {
            if *w != self.me {
                self.tell_holder(mesh, *w, token, certificate);
            }
        }
    }

    /// Tells `worker` what [`announce`](Self::announce) tells all.
    fn tell_holder(
        &self,
        mesh: &Arc<Mesh>,
        worker: WorkerId,
        token: Token,
        certificate: Option<&Certificate>,
    ) {
        let message = HoldMessage::Holder {
            token: token_to_wire(token),
            holding: certificate.is_some(),
            certificate: certificate.map(certificate_to_wire),
        };
        self.send(mesh, worker, message);
    }

    /// The voter's answer to `request` from `from`, over link `link` (0 for
    /// this worker's own candidate), which names `voters`,
    /// once any change it makes is stored; `None` means no answer.
    async fn answer(
        &self,
        mesh: &Arc<Mesh>,
        from: WorkerId,
        link: u64,
        voters: &[WorkerId],
        request: &HoldRequest,
    ) -> Option<Answer> {
        if !voters.contains(&self.me) {
            return None;
        }
        self.seed(mesh);
        self.desk.rank_by(mesh.salt(), &self.name);
        let reply = match self
            .desk
            .vote_seeing(&mesh.driver, (from, link), voters, request, |s| {
                mesh.sees_path_from(s)
            })
            .await
        {
            Decision::Reply { reply, pinned, due } => {
                let own = self.post_due(mesh, due);
                if !own.is_empty() {
                    let mut st = self.lock();
                    for reply in own {
                        if !st.stopped {
                            self.take_reply(mesh, &mut st, self.me, reply);
                        }
                    }
                }
                if let Some(set) = pinned {
                    *self.advert.lock().expect("advert lock") = Some(set.clone());
                    mesh.publish_meta();
                    let mut st = self.lock();
                    if st.voters.as_ref() != Some(&set) {
                        st.voters = Some(set);
                    }
                }
                reply
            }
            Decision::Voters(set) => return Some(Answer::Voters(set)),
            Decision::Copy => return None,
            // Told so, the candidate need not wait for this voter.
            Decision::Failed(e) => {
                let what = format!("hold {}: cannot store the voter's state: {e}", self.name);
                fault(mesh, what);
                recovering(request)
            }
        };
        let (instance, signer) = (self.instance(mesh), PeerSigner(mesh.peer_key()));
        Some(Answer::Reply(SignedReply::sign(
            reply, from, &instance, 0, &signer,
        )))
    }

    /// Tells the voter what membership knows of the holder its state
    /// names: whether its lifetime is over. A voter that restarted learns
    /// this way of deaths that happened before it.
    ///
    /// Membership's record of the holder's worker counts as a verdict on
    /// the holder only if it names the holder's own start, or one that
    /// succeeds it: a dead or left record of an older start, as news of an
    /// old start's death that comes after the holder's start began, says
    /// nothing of the holder. A worker that membership does not know, once
    /// the view has settled, counts as gone.
    fn seed(&self, mesh: &Arc<Mesh>) {
        let d = self.desk.durable();
        let Some(h) = d.holder.filter(|h| h.worker != self.me) else {
            return;
        };
        let (status, start) = mesh
            .with_membership(|ms| {
                let start = ms
                    .member(h.worker)
                    .and_then(|m| noxerve_membership::start_of(m.meta));
                (ms.status(h.worker), start)
            })
            .unwrap_or_default();
        let of_the_holder =
            |s: Incarnation| s == h.incarnation || crate::incarnation::succeeds(s, h.incarnation);
        let gone = match status {
            Some(Status::Dead | Status::Left) => start.is_some_and(of_the_holder),
            None => self.settled(mesh),
            Some(Status::Alive | Status::Suspect) => false,
        };
        if gone {
            self.desk
                .verdict(h.worker, Some(h.incarnation), Verdict::Dead);
        }
    }

    /// Posts the answers `due` to waiting pre-votes of other workers, each
    /// on the link its pre-vote came on, and returns those to this
    /// worker's own candidate, signed. One whose link closed is dropped:
    /// its pre-vote waits no more.
    fn post_due(&self, mesh: &Arc<Mesh>, due: Vec<(desk::From, HoldReply)>) -> Vec<SignedReply> {
        let mut own = Vec::new();
        if due.is_empty() {
            return own;
        }
        let (instance, signer) = (self.instance(mesh), PeerSigner(mesh.peer_key()));
        for ((to, link), reply) in due {
            let signed = SignedReply::sign(reply, to, &instance, 0, &signer);
            if to == self.me {
                own.push(signed);
                continue;
            }
            let Some(link) = mesh.link(link) else {
                continue;
            };
            let message = HoldMessage::Reply {
                reply: reply_to_wire(signed.reply),
                seal: HoldSeal {
                    key: signed.key.to_vec(),
                    trust: signed.trust,
                    signature: signed.signature.to_vec(),
                },
            };
            // Posting only queues the frame.
            let _ = link.post(&wire::Frame::Hold(HoldFrame {
                name: self.name.clone(),
                key: None,
                message,
            }));
        }
        own
    }

    /// Handles a hold frame from worker `link` of this service.
    pub(crate) fn receive(&self, mesh: &Arc<Mesh>, link: &Arc<Link>, message: HoldMessage) {
        let from = link.worker;
        if self.lock().stopped {
            return;
        }
        match message {
            HoldMessage::Request { voters, request } => {
                let request = request_from_wire(request);
                let (Some(rt), link, mesh) = (self.this.upgrade(), link.clone(), mesh.clone())
                else {
                    return;
                };
                mesh.driver.clone().spawn(async move {
                    let answer = match rt.answer(&mesh, from, link.id, &voters, &request).await {
                        Some(Answer::Reply(signed)) => HoldMessage::Reply {
                            reply: reply_to_wire(signed.reply),
                            seal: HoldSeal {
                                key: signed.key.to_vec(),
                                trust: signed.trust,
                                signature: signed.signature.to_vec(),
                            },
                        },
                        Some(Answer::Voters(pinned)) => HoldMessage::Voters(pinned),
                        None => return,
                    };
                    // Posting only queues the frame.
                    let _ = link.post(&wire::Frame::Hold(HoldFrame {
                        name: rt.name.clone(),
                        key: None,
                        message: answer,
                    }));
                });
                return;
            }
            HoldMessage::Reply { reply, seal } => {
                // Signed by the key of the link it came on, or not counted.
                let Some(seal) = seal_from_wire(seal) else {
                    return;
                };
                if PeerId::from_public_key(&seal.key) != link.peer_id() {
                    return;
                }
                let signed = SignedReply {
                    reply: reply_from_wire(reply),
                    key: seal.key,
                    trust: seal.trust,
                    signature: seal.signature,
                };
                let mut st = self.lock();
                self.take_reply(mesh, &mut st, from, signed);
            }
            HoldMessage::Voters(set) => self.adopt(mesh, &mut self.lock(), from, set),
            HoldMessage::Withdraw { round } => {
                self.desk.withdraw((from, link.id), round_from_wire(round));
                self.answer_waiting(mesh);
            }
            HoldMessage::Peer { voters, message } => {
                let Some(message) = peer_from_wire(message) else {
                    return;
                };
                let mut st = self.lock();
                if st.voters.is_none() && !voters.is_empty() {
                    st.voters = Some(voters);
                }
                if let PeerMessage::TakeOver {
                    token,
                    certificate,
                    back,
                    ..
                } = &message
                {
                    // The hold was handed to this worker: it takes it. One
                    // that has had the hold since is told of an earlier
                    // handover, and does not ask for it again. One that
                    // claimed it with a `back` takes it if its program
                    // still wants it, and else lets it go.
                    let late = (st.candidate.as_ref()).is_some_and(|c| c.has_held(*token));
                    if !late && !*back {
                        st.calls.want();
                    }
                    self.refresh(mesh, &mut st);
                    if let Some(c) = certificate
                        && st.candidate.as_ref().is_some_and(|cand| cand.certified(c))
                    {
                        self.remember(mesh, &mut st, c.clone());
                    }
                }
                if matches!(message, PeerMessage::Back { .. }) {
                    self.refresh(mesh, &mut st);
                }
                self.take_peer(mesh, &mut st, from, message);
            }
            HoldMessage::Holder {
                token,
                holding,
                certificate,
            } => {
                let token = token_from_wire(token);
                let mut st = self.lock();
                if !holding {
                    if st.holder == Some((from, token)) {
                        st.holder = None;
                    }
                } else if let Some(certificate) = certificate.and_then(certificate_from_wire)
                    && certificate.token == token
                    && certificate.holder.worker == from
                    && st
                        .candidate
                        .as_ref()
                        .is_some_and(|c| c.certified(&certificate))
                {
                    // Only a certified announcement counts: a member that
                    // invents an epoch stops no holder.
                    let newest = st.holder.is_none_or(|(_, t)| token >= t);
                    if newest && st.holder != Some((from, token)) {
                        st.holder = Some((from, token));
                        let _ = self.events.send(HoldEvent::Holder(from, token));
                    }
                    self.take_certificate(mesh, &mut st, certificate);
                    // Only a worker that ranks before the holder tells it
                    // again that it is back: the holder hands the hold to
                    // that one. Those after it would tell it nothing it can
                    // act on, and there may be a whole group of them.
                    if self.ranks_before(mesh, from)
                        && let Some(c) = st.candidate_mut()
                    {
                        let out = c.holder_heard(from);
                        self.run(mesh, &mut st, out);
                    }
                }
            }
            HoldMessage::Proof(proof) => {
                if let Some(proof) = proof_from_wire(self.instance(mesh), proof) {
                    let mut st = self.lock();
                    self.convict(mesh, &mut st, proof);
                }
            }
        }
        self.wake.notify_one();
    }

    /// Voter `from` said that it is pinned to `set`: use that, or go on
    /// without its vote.
    fn adopt(&self, mesh: &Arc<Mesh>, st: &mut RtState, from: WorkerId, set: Vec<WorkerId>) {
        self.take_set(mesh, st, set.clone());
        if st.cand_voters != set
            && let Some(c) = st.candidate_mut()
        {
            let out = c.abstains(from);
            self.run(mesh, st, out);
        }
    }

    /// Uses the voter set `set`, unless this worker's own voter is pinned
    /// to another one.
    fn take_set(&self, mesh: &Arc<Mesh>, st: &mut RtState, set: Vec<WorkerId>) {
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
                        "hold {}: voters pinned to different sets: {} and {}",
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
        // one with the set the voter named goes on from it, and asks at once
        // if the old one was asking: no round of its own starts an attempt
        // that the member made once.
        if let Some(c) = st.candidate.as_ref()
            && (c.is_idle() || c.is_attempting())
        {
            let earlier = c.clone();
            st.candidate = None;
            st.attempting = false;
            self.refresh(mesh, st);
            let out = match st.candidate_mut() {
                Some(c) => {
                    c.continue_from(&earlier);
                    match earlier.is_attempting() {
                        true => c.ask_now(),
                        false => Vec::new(),
                    }
                }
                None => Vec::new(),
            };
            self.run(mesh, st, out);
        }
    }
}

/// Reports a fault to the program from a task, so that its event callback
/// never runs under the hold's lock.
fn fault(mesh: &Arc<Mesh>, message: String) {
    let mesh = mesh.clone();
    mesh.driver
        .clone()
        .spawn(async move { mesh.fault(message) });
}

/// The refusal that says most about why an attempt failed. Of those that
/// name a holder, that is the one with the newest token: a voter that has not
/// stored a release yet still names the holder before.
fn most_telling(refusals: &[(Refusal, Token)]) -> Option<Refusal> {
    let order = |r: &Refusal| match r {
        Refusal::Held { .. } => 0,
        Refusal::Recovering => 1,
        Refusal::Behind { .. } => 2,
        Refusal::Stale => 3,
        Refusal::Superseded => 4,
        Refusal::NoPath => 5,
        Refusal::Named { .. } => 6,
        Refusal::Dead => 7,
    };
    let best = refusals
        .iter()
        .min_by_key(|(r, highest)| (order(r), std::cmp::Reverse(*highest)));
    best.map(|(r, _)| *r)
}

/// The keys that the proofs kept in `dir` show lied. A record that does not
/// hold is not trusted.
fn load_evidence(dir: &StoragePath) -> std::io::Result<BTreeSet<VoterKey>> {
    let mut keys = BTreeSet::new();
    for name in dir.open()? {
        let Some(bytes) = dir.join(name).read()? else {
            continue;
        };
        let Ok(record) = wire::from_cbor::<Evidence>(&bytes) else {
            continue;
        };
        if let Some(proof) = proof_from_wire(Instance::from_bytes(record.instance), record.proof)
            && proof.verify(Scheme::ED25519)
        {
            keys.insert(proof.liar());
        }
    }
    Ok(keys)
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

pub(crate) fn token_to_wire(t: Token) -> HoldToken {
    HoldToken {
        epoch: t.epoch,
        sequence: t.sequence,
    }
}

pub(crate) fn token_from_wire(t: HoldToken) -> Token {
    Token {
        epoch: t.epoch,
        sequence: t.sequence,
    }
}

fn round_to_wire(r: RoundId) -> HoldRound {
    HoldRound {
        incarnation: r.incarnation,
        seq: r.seq,
    }
}

fn round_from_wire(r: HoldRound) -> RoundId {
    RoundId {
        incarnation: r.incarnation,
        seq: r.seq,
    }
}

fn holder_to_wire(h: Holder) -> HoldHolder {
    HoldHolder {
        worker: h.worker,
        incarnation: h.incarnation,
    }
}

fn holder_from_wire(h: HoldHolder) -> Holder {
    Holder {
        worker: h.worker,
        incarnation: h.incarnation,
    }
}

fn seal_to_wire(s: &VoteSeal) -> HoldSeal {
    HoldSeal {
        key: s.key.to_vec(),
        trust: s.trust,
        signature: s.signature.to_vec(),
    }
}

/// A seal from the wire; `None` unless the key has 32 bytes and the
/// signature 64.
fn seal_from_wire(s: HoldSeal) -> Option<VoteSeal> {
    Some(VoteSeal {
        key: s.key.try_into().ok()?,
        trust: s.trust,
        signature: s.signature.try_into().ok()?,
    })
}

pub(crate) fn certificate_to_wire(c: &Certificate) -> HoldCertificate {
    HoldCertificate {
        token: token_to_wire(c.token),
        holder: holder_to_wire(c.holder),
        votes: c.votes.iter().map(seal_to_wire).collect(),
    }
}

/// A certificate in CBOR, as docs/protocol.md section 9.5 encodes it: the
/// form a component's `token.certificate` gives, and a sink receives with
/// an effect.
pub fn certificate_to_cbor(certificate: &Certificate) -> Vec<u8> {
    wire::to_cbor(&certificate_to_wire(certificate))
}

/// A certificate from CBOR; `None` if the bytes are not one. A decoded
/// certificate is not yet checked: a sink checks it against its voter set
/// ([`Certificate::verify`], or a [`Fence`]).
pub fn certificate_from_cbor(bytes: &[u8]) -> Option<Certificate> {
    certificate_from_wire(wire::from_cbor(bytes).ok()?)
}

/// A certificate from the wire; `None` if a seal is malformed.
pub(crate) fn certificate_from_wire(c: HoldCertificate) -> Option<Certificate> {
    Some(Certificate {
        token: token_from_wire(c.token),
        holder: holder_from_wire(c.holder),
        votes: c
            .votes
            .into_iter()
            .map(seal_from_wire)
            .collect::<Option<_>>()?,
    })
}

fn vote_to_wire(v: &SignedVote) -> HoldVote {
    HoldVote {
        token: token_to_wire(v.token),
        holder: holder_to_wire(v.holder),
        seal: seal_to_wire(&v.seal),
    }
}

fn vote_from_wire(v: HoldVote) -> Option<SignedVote> {
    Some(SignedVote {
        token: token_from_wire(v.token),
        holder: holder_from_wire(v.holder),
        seal: seal_from_wire(v.seal)?,
    })
}

fn proof_to_wire(p: &Proof) -> HoldProof {
    HoldProof {
        first: vote_to_wire(&p.first),
        second: vote_to_wire(&p.second),
    }
}

fn proof_from_wire(instance: Instance, p: HoldProof) -> Option<Proof> {
    Some(Proof {
        instance,
        first: vote_from_wire(p.first)?,
        second: vote_from_wire(p.second)?,
    })
}

pub(crate) fn refusal_to_wire(r: Refusal) -> HoldRefusal {
    match r {
        Refusal::Recovering => HoldRefusal::Recovering,
        Refusal::Behind { version } => HoldRefusal::Behind { version },
        Refusal::Held { holder } => HoldRefusal::Held { holder },
        Refusal::Stale => HoldRefusal::Stale,
        Refusal::Superseded => HoldRefusal::Superseded,
        Refusal::NoPath => HoldRefusal::NoPath,
        Refusal::Named { holder } => HoldRefusal::Named { holder },
        Refusal::Dead => HoldRefusal::Dead,
    }
}

fn refusal_from_wire(r: HoldRefusal) -> Refusal {
    match r {
        HoldRefusal::Recovering => Refusal::Recovering,
        HoldRefusal::Behind { version } => Refusal::Behind { version },
        HoldRefusal::Held { holder } => Refusal::Held { holder },
        HoldRefusal::Stale => Refusal::Stale,
        HoldRefusal::Superseded => Refusal::Superseded,
        HoldRefusal::NoPath => Refusal::NoPath,
        HoldRefusal::Named { holder } => Refusal::Named { holder },
        HoldRefusal::Dead => Refusal::Dead,
    }
}

pub(crate) fn request_to_wire(r: HoldRequest) -> wire::HoldRequest {
    match r {
        HoldRequest::PreVote {
            round,
            version,
            probe,
        } => wire::HoldRequest::PreVote {
            round: round_to_wire(round),
            version,
            probe,
        },
        HoldRequest::Grant {
            round,
            token,
            version,
        } => wire::HoldRequest::Grant {
            round: round_to_wire(round),
            token: token_to_wire(token),
            version,
        },
        HoldRequest::Confirm {
            round,
            token,
            version,
        } => wire::HoldRequest::Confirm {
            round: round_to_wire(round),
            token: token_to_wire(token),
            version,
        },
        HoldRequest::Release {
            round,
            token,
            successor,
            version,
            waits,
        } => wire::HoldRequest::Release {
            round: round_to_wire(round),
            token: token_to_wire(token),
            successor: successor.map(holder_to_wire),
            version,
            waits,
        },
    }
}

pub(crate) fn request_from_wire(r: wire::HoldRequest) -> HoldRequest {
    match r {
        wire::HoldRequest::PreVote {
            round,
            version,
            probe,
        } => HoldRequest::PreVote {
            round: round_from_wire(round),
            version,
            probe,
        },
        wire::HoldRequest::Grant {
            round,
            token,
            version,
        } => HoldRequest::Grant {
            round: round_from_wire(round),
            token: token_from_wire(token),
            version,
        },
        wire::HoldRequest::Confirm {
            round,
            token,
            version,
        } => HoldRequest::Confirm {
            round: round_from_wire(round),
            token: token_from_wire(token),
            version,
        },
        wire::HoldRequest::Release {
            round,
            token,
            successor,
            version,
            waits,
        } => HoldRequest::Release {
            round: round_from_wire(round),
            token: token_from_wire(token),
            successor: successor.map(holder_from_wire),
            version,
            waits,
        },
    }
}

pub(crate) fn reply_to_wire(r: HoldReply) -> wire::HoldReply {
    match r {
        HoldReply::PreVote {
            round,
            refusal,
            highest,
        } => wire::HoldReply::PreVote {
            round: round_to_wire(round),
            refusal: refusal.map(refusal_to_wire),
            highest: token_to_wire(highest),
        },
        HoldReply::Granted {
            round,
            token,
            holder,
        } => wire::HoldReply::Granted {
            round: round_to_wire(round),
            token: token_to_wire(token),
            holder: holder_to_wire(holder),
        },
        HoldReply::Released { round } => wire::HoldReply::Released {
            round: round_to_wire(round),
        },
        HoldReply::Refused {
            round,
            refusal,
            highest,
        } => wire::HoldReply::Refused {
            round: round_to_wire(round),
            refusal: refusal_to_wire(refusal),
            highest: token_to_wire(highest),
        },
    }
}

fn reply_from_wire(r: wire::HoldReply) -> HoldReply {
    match r {
        wire::HoldReply::PreVote {
            round,
            refusal,
            highest,
        } => HoldReply::PreVote {
            round: round_from_wire(round),
            refusal: refusal.map(refusal_from_wire),
            highest: token_from_wire(highest),
        },
        wire::HoldReply::Granted {
            round,
            token,
            holder,
        } => HoldReply::Granted {
            round: round_from_wire(round),
            token: token_from_wire(token),
            holder: holder_from_wire(holder),
        },
        wire::HoldReply::Released { round } => HoldReply::Released {
            round: round_from_wire(round),
        },
        wire::HoldReply::Refused {
            round,
            refusal,
            highest,
        } => HoldReply::Refused {
            round: round_from_wire(round),
            refusal: refusal_from_wire(refusal),
            highest: token_from_wire(highest),
        },
    }
}

pub(crate) fn peer_to_wire(m: PeerMessage) -> HoldPeer {
    match m {
        PeerMessage::Back {
            rank,
            version,
            incarnation,
            token,
            claims,
        } => HoldPeer::Back {
            rank,
            version,
            incarnation,
            token: token_to_wire(token),
            claims,
        },
        PeerMessage::TakeOver {
            token,
            certificate,
            version,
            back,
        } => HoldPeer::TakeOver {
            token: token_to_wire(token),
            certificate: certificate.as_ref().map(certificate_to_wire),
            version,
            back,
        },
        PeerMessage::Unreleased { token, voter } => HoldPeer::Unreleased {
            token: token_to_wire(token),
            voter,
        },
    }
}

/// A message between candidates from the wire; `None` if its certificate
/// is malformed.
fn peer_from_wire(m: HoldPeer) -> Option<PeerMessage> {
    Some(match m {
        HoldPeer::Back {
            rank,
            version,
            incarnation,
            token,
            claims,
        } => PeerMessage::Back {
            rank,
            version,
            incarnation,
            token: token_from_wire(token),
            claims,
        },
        HoldPeer::TakeOver {
            token,
            certificate,
            version,
            back,
        } => PeerMessage::TakeOver {
            token: token_from_wire(token),
            certificate: match certificate {
                Some(c) => Some(certificate_from_wire(c)?),
                None => None,
            },
            version,
            back,
        },
        HoldPeer::Unreleased { token, voter } => PeerMessage::Unreleased {
            token: token_from_wire(token),
            voter,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_are_checked() {
        assert!(HoldOptions::new().check().is_ok());
        assert!(HoldOptions::new().voters(4).check().is_err());
        assert!(HoldOptions::new().voters(0).check().is_err());
        assert!(HoldOptions::new().pace(Duration::ZERO).check().is_err());
    }

    #[test]
    fn a_failed_attempt_names_the_newest_holder() {
        let held = |holder| Refusal::Held { holder };
        let at = |epoch| Token { epoch, sequence: 0 };
        let told = [
            (Refusal::Recovering, at(0)),
            (held(1), at(4)),
            (held(2), at(5)),
            (held(1), at(4)),
        ];
        assert_eq!(most_telling(&told), Some(held(2)));
        assert_eq!(most_telling(&told[..1]), Some(Refusal::Recovering));
        assert_eq!(most_telling(&[]), None);
    }

    #[test]
    fn ids_round_trip_as_text() {
        assert_eq!(parse_ids(&ids_text(&[3, 1, 2])), Some(vec![1, 2, 3]));
        assert_eq!(parse_ids(""), None);
        assert_eq!(parse_ids("1 x"), None);
    }
}
