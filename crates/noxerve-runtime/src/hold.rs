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
//! [`Frame::Hold`](crate::wire::Frame::Hold) frames, runs the candidate's
//! rounds at the pace [`HoldOptions::pace`] sets, feeds the voter
//! membership's verdicts, and stores each voter's durable state.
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
//! The voters are pinned by the rule that pins a register key's replicas,
//! which the `pins` state machine keeps ([`crate::machines::pins`]):
//!
//! - They are the first `k` workers of the hold's succession order over
//!   the universe, every worker seen, in the hold's scope, with `k` from
//!   [`HoldOptions::voters`] or, by default, `min(5, n)` made odd for `n`
//!   such workers. The universe only grows; a view also shrinks, and voter
//!   sets taken from two different views could hold two disjoint
//!   majorities.
//! - A worker chooses only once it is settled: its first view is complete,
//!   and it caught up if it started without state, learning the set every
//!   worker of its universe uses, which its voter pins. A set it chose that
//!   no voter named yet follows the universe as it grows.
//! - Every request carries the candidate's voter set. A voter takes the set
//!   of the first grant it accepts as its pin, stores it with its durable
//!   state, and answers requests that name another set with its own, which
//!   the candidate then uses. A voter not pinned yet votes only for the
//!   set placement over its own universe gives.
//! - Every worker advertises the set it is pinned to in its membership
//!   metadata.
//!
//! A set with fewer voters than placement gives moves to a larger one by an
//! agreed step on the old set, with its holder holding on across it
//! (`noxerve_replication::hold`): a hold first chosen with one
//! worker alone gets `k` voters once `k` workers have been seen, and
//! outlives its first worker from then on.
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

mod awaits;
mod calls;
pub(crate) mod desk;
mod order;
mod send;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use noxerve_membership::Event as MemberEvent;
use noxerve_membership::Status;
use noxerve_net::{PeerId, PeerKey};
use noxerve_placement::{View, WorkerId};
use noxerve_replication::Incarnation;
use noxerve_replication::hold::{
    Ballot, HoldCandidate, HoldConfig, HoldEvent as MachineEvent, HoldReply, HoldRequest, Holder,
    Instance, MoveCertificate, MoveContext, MoveDurable, MoveOutcome, MoveReply, MoveRequest,
    MoveSeal, Mover, OpenTenure, Output, PeerMessage, RecoveryAnswer, RoundId, Scheme, Sealed,
    SealedState, Signature, SignedReply, SignedVote, Signer, StopReason, Tenure, Verdict, VoteSeal,
    VoterDurable, VoterKey, VoterRecovery, Wish, follow, recovering, succession, worker_of_key,
};
pub use noxerve_replication::hold::{
    Certificate, CertificateError, Fence, FenceRefusal, Proof, Refusal, SinkFence, SinkRefusal,
    VoterSet,
};
use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, broadcast};

use self::calls::{Calls, Waiting};
pub(crate) use self::desk::NamedSet;
use self::desk::{Decision, Desk, FileStore, Stored, VoterStore};
use crate::machines::pins::{PinnedSet, Pins};
use crate::mesh::{Link, Mesh};
use crate::storage::StoragePath;
use crate::wire::{
    self, HoldBallot, HoldCertificate, HoldFrame, HoldHolder, HoldMessage, HoldMoveCertificate,
    HoldMoveReply, HoldMoveRequest, HoldMoveSeal, HoldMoveState, HoldPeer, HoldProof, HoldRecovery,
    HoldRecoveryAnswer, HoldRefusal, HoldRound, HoldSeal, HoldSealedMove, HoldTenure, HoldToken,
    HoldVote,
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
    step: u32,
    confirm_every: u32,
    stop_after: u32,
    voters: Option<usize>,
    scope: Scope,
    assign: Assign,
}

impl Default for HoldOptions {
    fn default() -> Self {
        Self {
            pace: Duration::from_millis(100),
            step: 2,
            confirm_every: 5,
            stop_after: 20,
            voters: None,
            scope: Scope::Group,
            assign: Assign::Contend,
        }
    }
}

impl HoldOptions {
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
    /// [`Hold::confirm`] asks for.
    pub fn confirm_every(mut self, rounds: u32) -> Self {
        self.confirm_every = rounds;
        self
    }

    /// Rounds without a successful confirm after which the holder stops on
    /// its own, and without a question after which a local client loses
    /// the hold it holds through this worker; 0 for never. Must exceed
    /// [`confirm_every`](Self::confirm_every).
    pub fn stop_after(mut self, rounds: u32) -> Self {
        self.stop_after = rounds;
        self
    }

    /// The number of voters, odd. By default `min(5, n)`, made odd, for the
    /// `n` workers the worker that chooses the voter set has seen. When set,
    /// the voter set is chosen only once that many workers have been seen. A
    /// set chosen before that, by default, grows as more are: until then
    /// the hold does not outlive the first worker of its group.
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

    pub(crate) fn stop_rounds(&self) -> u64 {
        u64::from(self.stop_after)
    }

    fn config(&self, voters: Vec<WorkerId>, instance: Instance) -> Result<HoldConfig, String> {
        HoldConfig::new(voters)
            .map(|c| c.with_instance(instance).with_step(u64::from(self.step)))
            .and_then(|c| c.with_confirm(u64::from(self.confirm_every), u64::from(self.stop_after)))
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
    /// Membership suspected this worker; it asks again at once.
    Suspected,
    /// No confirm round succeeded in [`HoldOptions::stop_after`] rounds.
    Unconfirmed,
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
            StopReason::Suspected => Self::Suspected,
            StopReason::Unconfirmed => Self::Unconfirmed,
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
    /// This worker no longer has the hold it held under the token.
    Lost(Token, LostReason),
    /// Another worker said it has the hold under the token, with a valid
    /// certificate.
    Holder(WorkerId, Token),
    /// A voter signed grants of one epoch to two holders: its answers no
    /// longer count, and the proof is kept.
    Evicted(WorkerId),
}

/// What a refusal leaves a program to do, where it stays until others act.
fn refusal_detail(refusal: Refusal) -> &'static str {
    match refusal {
        Refusal::Recovering => {
            "; unavailable until those voters catch up, which waits for the workers their \
             catch-up asks: bring back a worker that is down, or replace one gone for good by a \
             worker with its peer key and an empty data directory"
        }
        _ => "",
    }
}

/// Why a hold operation failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum HoldError {
    /// The voters refused this worker's attempt; the most telling reason.
    #[error("the voters refused: {:?}{}", .0, refusal_detail(*.0))]
    Refused(Refusal),
    /// This worker cannot make an attempt: it has not caught up, and waits
    /// for workers that are down, out of reach or wait for others
    /// themselves, one of which may be the only one that knows the hold's
    /// voters.
    /// [`Hold::waits_for`] names them; a person brings back those that are
    /// down, or replaces one gone for good by a worker with its peer key
    /// and an empty data directory.
    #[error(
        "unavailable until the workers this worker's catch-up waits for answer, which are down, \
         out of reach or wait for others themselves; bring back those that are down, or replace \
         one gone for good by a worker with its peer key and an empty data directory"
    )]
    CatchingUp,
    /// The first set this worker asks is refused by so many of its voters
    /// that the rest are no majority, while others hold the hold on
    /// another set, or a voter is pinned to one, and too few are pinned to
    /// others for its voter to drop it (docs/protocol.md, voter set, rule
    /// 7). [`Hold::first_sets`] names both. They are reconciled only once
    /// the group has an agreed stem set (docs/protocol.md, section 13,
    /// item 26); until then a person replaces the workers whose voters are
    /// pinned to the refused set by workers with their peer keys and empty
    /// data directories, which catch up and take the other set.
    #[error(
        "unavailable until a person acts: the first set this worker asks is refused by most of \
         its voters, which hold on or are pinned to another set; the two are reconciled only by \
         an agreed stem set: replace the workers pinned to the refused set by workers with their \
         peer keys and empty data directories"
    )]
    FirstSets,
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
    /// from the next holder. Fails with [`HoldError::FirstSets`] if it
    /// cannot get the hold before a person acts.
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
            st.recount();
            Waiting::begin(&self.rt, &mut st.calls, false)
        };
        self.rt.wake.notify_one();
        let stuck = |st: &RtState| st.first_sets.is_some().then_some(HoldError::FirstSets);
        self.wait_until(waiting, stuck).await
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
            st.recount();
            let waiting = Waiting::begin(&self.rt, &mut st.calls, true);
            st.kick = true;
            self.rt.refresh(&self.mesh, &mut st);
            self.rt.kick(&self.mesh, &mut st);
            (waiting, st.failures)
        };
        self.rt.wake.notify_one();
        self.wait_until(waiting, move |st| {
            if st.unsettled {
                return Some(HoldError::CatchingUp);
            }
            if st.first_sets.is_some() {
                return Some(HoldError::FirstSets);
            }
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

    /// The workers that this worker's catch-up waits for and that are down,
    /// while no attempt can be made for that: see [`HoldError::CatchingUp`].
    pub fn waits_for(&self) -> Vec<WorkerId> {
        self.mesh.state.catch_up_blocked(&self.mesh)
    }

    /// This worker's voter's first set, and the one that others hold on,
    /// while it cannot get the hold for that: see [`HoldError::FirstSets`].
    pub fn first_sets(&self) -> Option<(Vec<WorkerId>, Vec<WorkerId>)> {
        self.rt.lock().first_sets.clone()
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
            let out = st.candidate_mut().map(HoldCandidate::confirm);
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

/// Rounds between two asks for the voters' keys this worker does not know.
const PROBE_ROUNDS: u64 = 10;

/// Epochs whose certificates a worker keeps, to find two for one epoch.
const KNOWN_EPOCHS: usize = 16;

/// Rounds of the hold between two sends of a move's unanswered requests.
const MOVE_RESEND: u64 = 2;

/// Rounds of the hold between two asks of a voter that recovers to those
/// that have not answered.
const RECOVERY_RESEND: u64 = 3;

/// Rounds of the hold a move runs before its mover gives it up; it moves
/// again, under a larger ballot, after its rank's wait.
const MOVE_ATTEMPT: u64 = 20;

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
    state: Mutex<RtState>,
    /// The members in scope, as last ranked.
    ranked: Mutex<Option<Arc<order::Ranked>>>,
    /// The voter set of the newest certificate this worker held or
    /// checked: its voter's pin is advertised once it is certified so, or
    /// a move made it.
    certified: Mutex<Option<Vec<WorkerId>>>,
    /// Rounds this worker ran.
    rounds: AtomicU64,
    /// Notified after every round.
    ticked: Notify,
    changed: Notify,
    /// Held for reading from the check of the voter's first set until it is
    /// stored; an answer to a worker that catches up waits for one under way.
    firsts: tokio::sync::RwLock<()>,
    wake: Notify,
    events: broadcast::Sender<HoldEvent>,
    /// What others asked the voter while it did not know its state.
    waiting: Mutex<BTreeMap<WorkerId, Unanswered>>,
}

/// What a worker asked a voter that could not answer yet, to be answered
/// once it can: whoever asked does not have to find that out by asking.
#[derive(Default)]
struct Unanswered {
    /// A recovery: the link it came over, and the set it named.
    recovery: Option<(Weak<Link>, Vec<WorkerId>)>,
    /// A move's look.
    look: Option<MoveRequest>,
}

struct RtState {
    /// The voter set this worker's candidate uses.
    voters: Option<Vec<WorkerId>>,
    /// Why there is none: this worker has not caught up, and waits for
    /// workers that are down.
    unsettled: bool,
    /// `voters` is this worker's own choice, which no voter named yet.
    chosen: bool,
    /// The `pins` state machine settled, or its universe grew, since the
    /// last choice.
    rechoose: bool,
    candidate: Option<HoldCandidate>,
    /// The voter set the candidate was built with.
    cand_voters: Vec<WorkerId>,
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
    /// The voter's first pin, with the members of it that refused it,
    /// each pinned to another first set.
    elsewhere: (Vec<WorkerId>, BTreeSet<WorkerId>),
    /// Per first set this worker asked in the current call, the members of
    /// it that refused it, and the last set one of them named instead.
    refusing: Refusals,
    /// The first set this worker asks, which too many refuse to grant it,
    /// and another set that others hold on or a voter is pinned to, while
    /// too few are pinned to others for its voter to drop it.
    first_sets: Option<(Vec<WorkerId>, Vec<WorkerId>)>,
    /// Handovers a majority took, and those it did not.
    handed: u64,
    not_handed: u64,
    /// The lifetimes of other workers, as their handshakes said.
    lifetimes: BTreeMap<WorkerId, Incarnation>,
    /// Certificates seen for recent epochs, to find two for one epoch.
    known: BTreeMap<Token, Vec<Certificate>>,
    /// Keys that a proof shows lied: their answers do not count.
    evicted: BTreeSet<VoterKey>,
    /// Rounds until the next ask for voters' keys.
    probe_in: u64,
    /// The moves that brought the hold to `voters`, oldest first.
    moves: Vec<MoveCertificate>,
    /// The set that others named for the hold, which a move made, with the
    /// set it grew from, while this worker knows no moves to it: its
    /// candidate waits for them (see the module `awaits`).
    awaits: Option<NamedSet>,
    /// Rounds until it asks for them again.
    ask_in: u64,
    /// The move of the voter set this worker runs, if any.
    mover: Option<Mover>,
    /// The largest ballot round of a move this worker used or was refused
    /// for: its next move goes above it.
    move_round: u64,
    /// Rounds until this worker may move the voter set again.
    move_wait: u64,
    /// A voter said it promised a move of the set: this worker completes
    /// it.
    frozen: bool,
    /// The recovery of this worker's voter, which lost its state, while it
    /// reads the others of its set.
    recovery: Option<VoterRecovery>,
    /// The recovered state is being stored.
    storing_recovery: bool,
    /// [`Mesh::changes`] when the advertised voter sets were last read.
    looked: Option<u64>,
}

/// The first sets of those named for a hold.
pub(crate) fn first_sets(named: impl IntoIterator<Item = NamedSet>) -> Vec<Vec<WorkerId>> {
    let first = named.into_iter().filter(|(_, from)| from.is_empty());
    first.map(|(set, _)| set).collect()
}

/// Per first set asked, the voters that refused it, and the last set one
/// of them named instead.
type Refusals = BTreeMap<Vec<WorkerId>, (BTreeSet<WorkerId>, Option<Vec<WorkerId>>)>;

impl RtState {
    /// Counts the refusals of the voter's first pin afresh, for a call that
    /// begins: a voter that placed another set may place this one now.
    fn recount(&mut self) {
        self.refusing = Default::default();
        self.first_sets = None;
    }

    /// The set that the one this worker uses grew from; none for a first
    /// set.
    fn grew_from(&self) -> Vec<WorkerId> {
        let last = self.moves.last();
        let last = last.filter(|m| self.voters.as_ref() == Some(&m.to));
        last.map(|m| m.from.clone()).unwrap_or_default()
    }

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
    /// step of it goes through here; it takes none while it awaits the
    /// moves to its set.
    fn candidate_mut(&mut self) -> Option<&mut HoldCandidate> {
        if self.awaits.is_some() {
            return None;
        }
        let wish = self.wish();
        let candidate = self.candidate.as_mut()?;
        candidate.set_wish(wish);
        Some(candidate)
    }
}

/// What a voter answers.
enum Answer {
    Reply(SignedReply),
    /// The voter's pinned set, or none if it is not pinned and the request
    /// named a set placement does not give.
    Voters(Vec<WorkerId>),
    /// The moves from the set the request named to the voter's.
    Moved(Vec<MoveCertificate>),
}

/// The file whose presence says that the voter whose state is in `file`
/// stored a state once: it is written, synced, before the first state, so
/// that a voter whose state is gone later is not taken for a new one.
pub(crate) fn voted_marker(file: &StoragePath) -> StoragePath {
    file.with_suffix(".voted")
}

/// Where the voter of hold `name` keeps its state in `data_dir`. A data
/// directory that keeps it in the older place, `leases/`, has it moved
/// first, so that the voter never starts from nothing while its state
/// exists.
pub(crate) fn voter_file(data_dir: &StoragePath, name: &str) -> std::io::Result<StoragePath> {
    let file = data_dir.join("holds").join(hex(name.as_bytes()));
    let older = data_dir.join("leases").join(hex(name.as_bytes()));
    if file.read()?.is_none() && older.read()?.is_some() {
        older.rename(&file)?;
    }
    Ok(file)
}

/// Leaves in `data_dir` the state of a voter of hold `name` on worker `me`
/// that is pinned to `voters` and granted epoch `epoch`.
#[cfg(test)]
pub(crate) fn store_voter(
    data_dir: &StoragePath,
    name: &str,
    me: WorkerId,
    voters: &[WorkerId],
    epoch: u64,
) {
    let stored = Stored {
        worker: me,
        voters: Some(voters.to_vec()),
        awaits: None,
        highest: (epoch, 0),
        holder: None,
        holder_incarnation: None,
        released: None,
        open: Vec::new(),
        version: 0,
        moving: None,
        lost: false,
        recovered: Vec::new(),
        named: Vec::new(),
        refused: Vec::new(),
    };
    let file = voter_file(data_dir, name).unwrap();
    voted_marker(&file).write(&[]).unwrap();
    file.write(&wire::to_cbor(&stored)).unwrap();
}

impl HoldRt {
    /// The hold `name` on worker `me` at its incarnation, with the voter's
    /// state loaded from `data_dir` if there is one.
    pub(crate) fn new(
        name: &str,
        options: HoldOptions,
        (me, incarnation): (WorkerId, Incarnation),
        data_dir: Option<&StoragePath>,
    ) -> Result<Arc<Self>, WorkerError> {
        let file = data_dir.map(|d| voter_file(d, name)).transpose()?;
        // The voter stored a state once: its file is gone, or not its own,
        // and it lost its state.
        let voted = match &file {
            Some(f) => voted_marker(f).read()?.is_some(),
            None => false,
        };
        let stored = match &file {
            None => None,
            Some(file) => match file.read()? {
                Some(bytes) => {
                    let stored: Stored = wire::from_cbor(&bytes).map_err(|f| {
                        WorkerError::Invalid(format!("{}: {}", file.path().display(), f.message))
                    })?;
                    let loaded = stored.loaded().ok_or_else(|| {
                        WorkerError::Invalid(format!("{}: a malformed move", file.path().display()))
                    })?;
                    // Another worker's state: not this voter's.
                    (stored.worker == me).then_some(loaded)
                }
                None => None,
            },
        };
        let lost = voted && stored.is_none();
        let pinned = stored.as_ref().and_then(|l| l.pinned.clone());
        let store = file.map(|f| Arc::new(FileStore::new(f, voted)) as Arc<dyn VoterStore>);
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
        let moves = desk.moves();
        if lost {
            desk.lose();
        }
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
            ranked: Mutex::default(),
            state: Mutex::new(RtState {
                voters: pinned.clone(),
                unsettled: false,
                chosen: false,
                rechoose: false,
                candidate: None,
                cand_voters: Vec::new(),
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
                elsewhere: Default::default(),
                refusing: Default::default(),
                first_sets: None,
                handed: 0,
                not_handed: 0,
                lifetimes: BTreeMap::new(),
                known: BTreeMap::new(),
                evicted,
                probe_in: 0,
                moves,
                awaits: None,
                ask_in: 0,
                mover: None,
                move_round: 0,
                move_wait: 0,
                frozen: false,
                recovery: None,
                storing_recovery: false,
                looked: None,
            }),
            certified: Mutex::default(),
            rounds: AtomicU64::new(0),
            ticked: Notify::new(),
            changed: Notify::new(),
            wake: Notify::new(),
            firsts: tokio::sync::RwLock::new(()),
            events,
            waiting: Mutex::default(),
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

    /// The membership metadata entry that advertises the pinned set, once
    /// it is certified: a pin alone is no sign that a majority granted it
    /// (docs/protocol.md, voter set, rule 4).
    pub(crate) fn advert(&self) -> Option<(String, String)> {
        let named = self.desk.named_pin()?;
        let certified = self.certified.lock().expect("certified lock");
        if named.1.is_empty() && certified.as_ref() != Some(&named.0) {
            return None;
        }
        drop(certified);
        Some((
            format!("{}{}", wire::META_HOLD, self.name),
            awaits::set_text(&named),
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

    /// Takes in a membership event: the voter's verdicts on other workers'
    /// lifetimes, and a suspicion of this worker's own, which stops it
    /// having the hold until it is granted again.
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
                if let Some(c) = st.candidate_mut() {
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
        self.lock().lifetimes.insert(member, incarnation);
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
            self.gone(mesh, &mut st);
            self.let_go_unwanted(mesh, &mut st);
            let contends = st.contends();
            match st.candidate_mut() {
                Some(c) if contends || !c.is_idle() => {
                    let out = c.tick();
                    self.run(mesh, &mut st, out);
                }
                _ => self.after(&mut st),
            }
            self.probe(mesh, &mut st);
            self.move_round(mesh, &mut st);
            self.recovery_round(mesh, &mut st, None);
            self.awaits_round(mesh, &mut st);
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

    /// Tells an attempt or a release under way which voters membership
    /// declared dead or departed: one that those left can no longer finish
    /// ends.
    fn gone(&self, mesh: &Arc<Mesh>, st: &mut RtState) {
        let under_way = st
            .candidate
            .as_ref()
            .is_some_and(|c| c.is_attempting() || (c.is_releasing() && !c.is_handing_over()));
        let Some(voters) = st.voters.as_ref().filter(|_| under_way) else {
            return;
        };
        let gone: BTreeSet<WorkerId> = voters
            .iter()
            .copied()
            .filter(|&w| {
                w != self.me
                    && matches!(
                        mesh.with_membership(|ms| ms.status(w)).flatten(),
                        Some(Status::Dead | Status::Left)
                    )
            })
            .collect();
        if gone.is_empty() {
            return;
        }
        if let Some(c) = st.candidate_mut() {
            let out = c.voters_gone(&gone);
            self.run(mesh, st, out);
        }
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
        // A set of its own choice that no voter named yet follows what this
        // worker learns, between attempts: the candidate counts votes for
        // the set its requests name.
        let open =
            st.voters.is_none() || (st.chosen && st.candidate.as_ref().is_none_or(|c| c.is_idle()));
        if open && let Some((set, moves)) = self.desk.pinned_moves() {
            st.moves = moves;
            st.awaits = None;
            st.voters = Some(set);
            st.chosen = false;
        } else if open && let Some((set, from)) = self.known_set(mesh, st) {
            self.learn_name(st, set, from);
        }
        if st.awaits.is_some() {
            return;
        }
        let ranked = self.ranked(mesh);
        let open = open && (st.voters.is_none() || st.chosen);
        // Chosen on the `pins` state machine's events: once it settled, and
        // again as the universe grows, never on a count of rounds.
        if open && st.rechoose && st.contends() && mesh.pins(Pins::is_settled) {
            st.rechoose = false;
            if let Some(set) = self.placed(mesh, &[]) {
                st.voters = Some(set);
                st.chosen = true;
            }
        }
        let unsettled = st.voters.is_none() && !mesh.state.catch_up_blocked(mesh).is_empty();
        if st.unsettled != unsettled {
            st.unsettled = unsettled;
            self.changed.notify_waiters();
        }
        let Some(voters) = st.voters.clone() else {
            return;
        };
        let rank = ranked.own() as u32;
        let stale = st
            .candidate
            .as_ref()
            .is_some_and(|c| c.is_idle() && (c.rank() != rank || st.cand_voters != voters));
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
            candidate.moved(st.moves.clone());
            st.cand_voters = voters;
            st.candidate = Some(candidate);
        } else if let Some(c) = st.candidate_mut() {
            c.set_rank(rank);
        }
    }

    /// The voter set placement gives over this worker's base and `with`, the
    /// members of a set a request names ([`crate::replicas::Replicas::pin_base`]),
    /// in this hold's scope: the first `k` of the succession order over
    /// them, with `k` from [`HoldOptions::voters`] or `min(5, n)` made odd;
    /// `None` with fewer than `k` workers.
    fn placed(&self, mesh: &Mesh, with: &[WorkerId]) -> Option<Vec<WorkerId>> {
        let near = self.in_scope(mesh);
        let base: BTreeSet<WorkerId> = crate::replicas::Replicas::pin_base(mesh, with)
            .into_iter()
            .filter(|&w| with.contains(&w) || near(w))
            .collect();
        let order = succession(mesh.salt(), &View::new(0, base), self.name.as_bytes());
        let n = order.len();
        let k = match self.options.voters {
            Some(k) => k,
            None => {
                let k = n.clamp(1, 5);
                if k.is_multiple_of(2) { k - 1 } else { k }
            }
        };
        (n >= k).then(|| {
            let mut set: Vec<WorkerId> = order.into_iter().take(k).collect();
            set.sort_unstable();
            set
        })
    }

    /// Takes in that this worker lost its state: a member before this start
    /// whose data directory holds no state of an earlier one. Its voter, if
    /// it did not read back a state of its own, recovers before it votes.
    pub(crate) fn lost_state(&self) {
        self.desk.lose();
    }

    /// Whether the voter lost its state, and with it the set it is pinned
    /// to: the worker catches up, to learn that set from the others.
    pub(crate) fn lost_pin(&self) -> bool {
        self.desk.is_lost() && self.desk.pinned().is_none() && self.desk.awaits().is_none()
    }

    /// Whether the voter lost its state, and has not read yet what it held
    /// on its set.
    pub(crate) fn is_unresolved(&self) -> bool {
        self.desk.is_lost() && (self.desk.pinned().is_some() || self.desk.awaits().is_some())
    }

    /// The voter set this worker's voter is pinned to.
    #[cfg(test)]
    pub(crate) fn pinned_set(&self) -> Option<Vec<WorkerId>> {
        self.desk.pinned()
    }

    /// Pins the voter to the voter set the workers in scope named as this
    /// worker caught up, if they named one, or has it await the moves to
    /// that set if a move made it; returns whether that is stored. Run by [`crate::replicas::Replicas::catch_up`] before it
    /// ends.
    pub(crate) async fn learned(&self, mesh: &Mesh) -> bool {
        // A voter that lost its state keeps knowing it once the worker's
        // data directory no longer says so, which is after this.
        let near = self.in_scope(mesh);
        let named = mesh.pins(|p| p.hold_named(&self.name, near));
        if !self.desk.keep_lost(&mesh.driver, named).await {
            return false;
        }
        let Some(PinnedSet { set, from, .. }) = self.listed(mesh) else {
            return true;
        };
        let (driver, learned) = (&mesh.driver, (set.clone(), from.clone()));
        if !self.desk.learn(driver, learned.0, learned.1).await {
            return false;
        }
        self.learn_name(&mut self.lock(), set, from);
        true
    }

    /// The voter set the workers in scope named as this worker caught up.
    fn listed(&self, mesh: &Mesh) -> Option<PinnedSet> {
        let near = self.in_scope(mesh);
        mesh.pins(|p| p.hold_set(&self.name, near))
    }

    /// Tells the hold that the `pins` state machine settled, or that the
    /// universe grew since: a voter set may be chosen now, or a chosen one
    /// that no voter took yet may follow the universe.
    pub(crate) fn pins_changed(&self) {
        self.lock().rechoose = true;
        self.wake.notify_one();
    }

    /// The voter set this worker learned as it caught up, with the one it
    /// grew from, or else the one another member in scope advertises: one
    /// that a move made before a first set, and the one most of them name
    /// if they disagree. What they advertise is read again once this
    /// worker's knowledge of them changed.
    fn known_set(&self, mesh: &Mesh, st: &mut RtState) -> Option<NamedSet> {
        let listed = || self.listed(mesh).map(|p| (p.set, p.from));
        let own = self.desk.awaits().or_else(listed);
        let changes = mesh.changes();
        if own.is_some() || st.looked == Some(changes) {
            return own;
        }
        st.looked = Some(changes);
        let (grown, first): (Vec<_>, Vec<_>) =
            (self.advertised(mesh).into_iter()).partition(|(_, (_, from))| !from.is_empty());
        let grown = grown.into_iter().map(|(_, named)| named);
        if let Some(widest) = grown.max_by_key(|(set, _)| set.len()) {
            return Some(widest);
        }
        let first = first.into_iter().map(|(w, (set, _))| (w, set));
        let set = most_named(first).into_iter().next()?;
        Some((set, Vec::new()))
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
                        self.ask(mesh, to, voters, request);
                    }
                }
                Output::Peer(to, message) => {
                    // A holder that ranks before this worker does not hand
                    // it the hold: the epoch its attempt asked for is
                    // released at once, not kept for a handover. The back
                    // still goes, for a worker that no longer holds.
                    if matches!(message, PeerMessage::Back { .. }) {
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
                        let voters = st.voters.clone().unwrap_or_default();
                        self.send(
                            mesh,
                            to,
                            HoldMessage::Peer {
                                voters,
                                from: st.grew_from(),
                                message: peer_to_wire(message),
                            },
                        );
                    }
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
        self.after(st);
    }

    /// One round of the recovery of this worker's voter, if it lost its
    /// state: once the worker caught up, it starts on the set the voter is
    /// pinned to, or, if it is not pinned, on `asked`, a set that a request
    /// named; it asks again those that have not answered. It ends when
    /// enough voters answered, and never otherwise: a set none of whose
    /// other voters keeps state, such as a set of one that holds this
    /// worker, cannot recover, and the voter answers `recovering` until an
    /// operator gives it a new identity.
    fn recovery_round(&self, mesh: &Arc<Mesh>, st: &mut RtState, asked: Option<Vec<WorkerId>>) {
        if !self.desk.is_lost() || st.storing_recovery || mesh.pins(Pins::is_catching_up) {
            return;
        }
        let ask = match st.recovery.as_mut() {
            Some(r) => {
                if asked.is_some() {
                    return;
                }
                // A worker heard since may have named another set.
                let mut ask: Vec<WorkerId> = Vec::new();
                for (set, from) in self.desk.named() {
                    ask.extend(r.name(&set, &from));
                }
                ask.extend(r.places(&self.placed_first(mesh, r.sets())));
                ask.extend(r.tick());
                ask
            }
            None => {
                let awaited = || self.desk.awaits().map(|(set, _)| set);
                let Some(set) = self.desk.pinned().or_else(awaited).or(asked) else {
                    return;
                };
                let Ok(config) = self.options.config(set.clone(), self.instance(mesh)) else {
                    return;
                };
                let (mut r, _) =
                    VoterRecovery::start(self.me, set, &[], config.faults(), RECOVERY_RESEND);
                for (set, from) in self.desk.named() {
                    r.name(&set, &from);
                }
                r.places(&self.placed_first(mesh, r.sets()));
                let ask = r.unanswered();
                st.recovery = Some(r);
                ask
            }
        };
        self.ask_recovery(mesh, st, ask);
    }

    /// The first set that placement gives the hold over everyone this worker
    /// knows, with the members of `sets`.
    fn placed_first(&self, mesh: &Mesh, sets: Vec<&[WorkerId]>) -> Vec<WorkerId> {
        self.placed(mesh, &sets.concat()).unwrap_or_default()
    }

    /// Lets the voter's recovery start over if it could not tell which set
    /// the voter belongs to: the view changed, or a candidate asks for a
    /// vote, so the others may have settled on one.
    pub(crate) fn look_again(&self, mesh: &Arc<Mesh>) {
        if !self.desk.is_lost() {
            return;
        }
        let mut st = self.lock();
        if st.recovery.as_ref().is_some_and(VoterRecovery::is_stuck) {
            st.recovery = None;
            self.recovery_round(mesh, &mut st, None);
        }
    }

    fn ask_recovery(&self, mesh: &Arc<Mesh>, st: &RtState, ask: Vec<WorkerId>) {
        let Some(voters) = st.recovery.as_ref().map(|r| r.set().to_vec()) else {
            return;
        };
        for to in ask {
            self.send(
                mesh,
                to,
                HoldMessage::Recover {
                    voters: voters.clone(),
                },
            );
        }
    }

    /// Answers a recovery read from the worker at the other end of `link`,
    /// in a task: the voter records the recovery, stored, before it
    /// answers.
    fn answer_recovery(&self, mesh: &Arc<Mesh>, link: &Arc<Link>, asked: Vec<WorkerId>) {
        let (Some(rt), mesh, link) = (self.this.upgrade(), mesh.clone(), link.clone()) else {
            return;
        };
        mesh.driver.clone().spawn(async move {
            // Kept before the state is read, so that a recovery that ends
            // in between answers it.
            let again = Some((Arc::downgrade(&link), asked.clone()));
            rt.waits(link.worker, |w| w.recovery = again);
            let incarnation = link_incarnation(&link);
            let answer = match rt
                .desk
                .answer_recovery(&mesh.driver, link.worker, incarnation, &asked)
                .await
            {
                Ok(Some(a)) => a,
                Ok(None) => return,
                Err(e) => {
                    fault(
                        &mesh,
                        format!("hold {}: cannot store the voter's state: {e}", rt.name),
                    );
                    return;
                }
            };
            if answer.resolved {
                rt.waits(link.worker, |w| w.recovery = None);
            }
            let _ = link.post(&wire::Frame::Hold(HoldFrame {
                name: rt.name.clone(),
                key: None,
                message: HoldMessage::Recovery(recovery_answer_to_wire(asked, &answer)),
            }));
        });
    }

    /// Changes what `from` waits for.
    fn waits(&self, from: WorkerId, change: impl FnOnce(&mut Unanswered)) {
        let mut waiting = self.waiting.lock().expect("waiting lock");
        let of = waiting.entry(from).or_default();
        change(of);
        if of.recovery.is_none() && of.look.is_none() {
            waiting.remove(&from);
        }
    }

    /// Answers those that asked the voter what it did not know then. Called
    /// when that may have changed; a message that is lost is made up for by
    /// the one who asked.
    pub(crate) fn answer_waiting(&self, mesh: &Arc<Mesh>) {
        let waiting = std::mem::take(&mut *self.waiting.lock().expect("waiting lock"));
        for (from, Unanswered { recovery, look }) in waiting {
            if let Some((link, asked)) = recovery
                && let Some(link) = link.upgrade()
            {
                self.answer_recovery(mesh, &link, asked);
            }
            if let Some(look) = look {
                self.vote_move(mesh, from, look);
            }
        }
    }

    /// Takes a voter's answer to this worker's recovery; once enough
    /// answered, stores the state recovered, in a task, and the voter
    /// votes again.
    fn take_recovery(
        &self,
        mesh: &Arc<Mesh>,
        from: WorkerId,
        asked: &[WorkerId],
        answer: RecoveryAnswer,
    ) {
        let mut st = self.lock();
        let Some(r) = st.recovery.as_mut() else {
            return;
        };
        let Ok(config) = self.options.config(r.set().to_vec(), self.instance(mesh)) else {
            return;
        };
        let ask = r.handle(from, asked, answer, config.instance(), config.scheme());
        let done = r.done();
        self.ask_recovery(mesh, &st, ask);
        let Some(recovered) = done else {
            return;
        };
        st.recovery = None;
        st.storing_recovery = true;
        drop(st);
        let (Some(rt), mesh) = (self.this.upgrade(), mesh.clone()) else {
            return;
        };
        mesh.driver.clone().spawn(async move {
            let set = recovered.set.clone();
            let moves = recovered.moving.moves.clone();
            let stored = rt
                .desk
                .recovered(&mesh.driver, recovered, rt.incarnation)
                .await;
            if !stored {
                fault(
                    &mesh,
                    format!("hold {}: cannot store the voter's recovered state", rt.name),
                );
            }
            mesh.publish_meta();
            let mut st = rt.lock();
            st.storing_recovery = false;
            if stored {
                if !set.is_empty() && (st.voters.is_none() || st.chosen) {
                    st.voters = Some(set);
                    st.chosen = false;
                }
                rt.take_moves(&mesh, &mut st, moves);
                drop(st);
                rt.answer_waiting(&mesh);
                mesh.state.note_restored(&mesh);
            }
        });
    }

    /// Hands a request of this worker's candidate to its own voter, in a
    /// task: the voter may have to store first.
    fn ask_self(&self, mesh: &Arc<Mesh>, voters: Vec<WorkerId>, request: HoldRequest) {
        let Some(rt) = self.this.upgrade() else {
            return;
        };
        let mesh = mesh.clone();
        mesh.driver.clone().spawn(async move {
            let Some(answer) = rt.answer(&mesh, rt.me, &voters, &request).await else {
                return;
            };
            let mut st = rt.lock();
            if st.stopped {
                return;
            }
            match answer {
                Answer::Reply(reply) => {
                    let recorded = rt.desk.recorded();
                    if let Some(c) = st.candidate.as_mut() {
                        c.lifetime_of(rt.me, rt.incarnation, &recorded);
                    }
                    rt.take_reply(&mesh, &mut st, rt.me, reply);
                }
                Answer::Voters(set) => rt.adopt(&mesh, &mut st, rt.me, set, &voters),
                Answer::Moved(chain) => rt.take_moves(&mesh, &mut st, chain),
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
        if let Some(voters) = &st.voters {
            self.desk.shown(voters);
            let mut certified = self.certified.lock().expect("certified lock");
            if certified.as_ref() != Some(voters) {
                *certified = Some(voters.clone());
                drop(certified);
                mesh.publish_meta();
            }
        }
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
                let certificate = st.candidate.as_ref().and_then(|c| c.certificate().cloned());
                self.announce(mesh, token, certificate.as_ref());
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
            MachineEvent::Moving => st.frozen = true,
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
    fn announce(&self, mesh: &Arc<Mesh>, token: Token, certificate: Option<&Certificate>) {
        for w in self.scoped(mesh).members() {
            if *w != self.me {
                self.send(
                    mesh,
                    *w,
                    HoldMessage::Holder {
                        token: token_to_wire(token),
                        holding: certificate.is_some(),
                        certificate: certificate.map(certificate_to_wire),
                    },
                );
            }
        }
    }

    /// The voter's answer to `request` from `from`, which names `voters`,
    /// once any change it makes is stored; `None` means no answer.
    async fn answer(
        &self,
        mesh: &Arc<Mesh>,
        from: WorkerId,
        voters: &[WorkerId],
        request: &HoldRequest,
    ) -> Option<Answer> {
        if !voters.contains(&self.me) {
            return None;
        }
        self.seed(mesh);
        // Only the first votes of a voter take it: see [`HoldRt::firsts`].
        let first = match self.desk.pinned() {
            None => Some(self.firsts.read().await),
            Some(_) => None,
        };
        // A voter without a pin grants nothing while this worker catches
        // up or cannot store its universe, nor on a set that those it has
        // not heard since it lost its state may know.
        let silent = mesh.pins(|p| p.is_catching_up() || p.withholds(voters))
            || first.is_some() && !mesh.state.keeps_lists(mesh);
        let agreed = (!silent).then(|| self.placed(mesh, voters));
        let agreed = agreed.as_ref().map(|a| a.as_deref().unwrap_or_default());
        // A voter that lost its state and is not pinned recovers on the
        // set a request names, if placement over its base gives it.
        if self.desk.is_lost() && self.desk.pinned().is_none() && agreed == Some(voters) {
            self.recovery_round(mesh, &mut self.lock(), Some(voters.to_vec()));
        }
        self.look_again(mesh);
        let reply = match self
            .desk
            .vote(&mesh.driver, from, voters, request, agreed, |set, moves| {
                request.shows_certificate()
                    && (self.options.config(voters.to_vec(), self.instance(mesh))).is_ok_and(|c| {
                        request.proves(from, c.instance(), set, moves, c.faults(), c.scheme())
                    })
            })
            .await
        {
            Decision::Reply { reply, pinned } => {
                if let Some(set) = pinned {
                    mesh.publish_meta();
                    let mut st = self.lock();
                    st.chosen = false;
                    if st.voters.as_ref() != Some(&set) {
                        st.voters = Some(set);
                    }
                }
                reply
            }
            Decision::Voters(set) => return Some(Answer::Voters(set)),
            Decision::Moved(chain) => return Some(Answer::Moved(chain)),
            // Not pinned: it says so, so that a candidate that knows moves
            // ending at the set it named installs them.
            Decision::Disagree => return Some(Answer::Voters(Vec::new())),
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

    /// Tells the voter what membership knows of the lifetimes that its
    /// state names, its newest vote's and those that may hold besides:
    /// whether they are over. A worker that membership does not know, once
    /// the view has settled, counts as gone. A voter that restarted learns
    /// this way of deaths that happened before it.
    fn seed(&self, mesh: &Arc<Mesh>) {
        for w in self.desk.holders().into_iter().filter(|&w| w != self.me) {
            let status = mesh.with_membership(|ms| ms.status(w)).flatten();
            let gone = match status {
                Some(Status::Dead | Status::Left) => true,
                None => mesh.pins(Pins::is_settled),
                Some(Status::Alive | Status::Suspect) => false,
            };
            if gone {
                self.desk.verdict(w, Verdict::Dead);
            }
        }
    }

    /// The voter set this worker names to one that catches up, which is in
    /// the universe already: the one its voter is pinned to, or else the one
    /// its candidate learned of another worker. A stopped hold names it too.
    pub(crate) async fn named_set(&self) -> Option<PinnedSet> {
        // A first set checked without the asker in the base is named: its
        // store ends before the pin is read.
        drop(self.firsts.write().await);
        if let Some((set, from)) = self.desk.named_pin() {
            let lost = self.desk.is_lost();
            let rivals = lost.then(|| first_sets(self.desk.named()));
            return Some(PinnedSet {
                from,
                ..PinnedSet::told(set, rivals)
            });
        }
        // A set this worker chose alone is no pin: it places that one
        // again, with the asker in the base. One it awaits the moves to, or
        // a candidate follows, it names by what it knows.
        let st = self.lock();
        let of_candidate = || {
            let set = st.voters.clone().filter(|_| !st.chosen)?;
            Some((set, st.grew_from()))
        };
        let (set, from) = (self.desk.awaits())
            .or_else(|| st.awaits.clone())
            .or_else(of_candidate)?;
        Some(PinnedSet {
            pinned: false,
            from,
            ..PinnedSet::first(set)
        })
    }

    /// Handles a hold frame from worker `link` of this service.
    pub(crate) fn receive(&self, mesh: &Arc<Mesh>, link: &Arc<Link>, message: HoldMessage) {
        let from = link.worker;
        if self.lock().stopped {
            return;
        }
        match message {
            HoldMessage::Request { voters, request } => {
                let (Some(rt), Some(request)) = (self.this.upgrade(), request_from_wire(request))
                else {
                    return;
                };
                let (link, mesh) = (link.clone(), mesh.clone());
                mesh.driver.clone().spawn(async move {
                    let answer = match rt.answer(&mesh, from, &voters, &request).await {
                        Some(Answer::Reply(signed)) => HoldMessage::Reply {
                            reply: reply_to_wire(signed.reply),
                            seal: HoldSeal {
                                key: signed.key.to_vec(),
                                trust: signed.trust,
                                signature: signed.signature.to_vec(),
                            },
                            recovered: recoveries_to_wire(&rt.desk.recorded()),
                        },
                        Some(Answer::Voters(set)) => HoldMessage::Voters {
                            set,
                            asked: voters.clone(),
                        },
                        Some(Answer::Moved(chain)) => HoldMessage::Moved(chain_to_wire(&chain)),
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
            HoldMessage::Reply {
                reply,
                seal,
                recovered,
            } => {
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
                if let Some(c) = st.candidate.as_mut() {
                    c.lifetime_of(
                        from,
                        link_incarnation(link),
                        &recoveries_from_wire(&recovered),
                    );
                }
                self.take_reply(mesh, &mut st, from, signed);
            }
            HoldMessage::Voters { set, asked } => {
                self.adopt(mesh, &mut self.lock(), from, set, &asked);
            }
            HoldMessage::Moved(chain) => {
                if let Some(chain) = chain_from_wire(chain) {
                    self.named_moves(mesh, &mut self.lock(), from, chain);
                }
            }
            HoldMessage::Move(request) => {
                if let Some(request) = move_request_from_wire(request) {
                    self.vote_move(mesh, from, request);
                }
                return;
            }
            HoldMessage::MoveReply { reply, recovered } => {
                if let Some(reply) = move_reply_from_wire(reply) {
                    let mut st = self.lock();
                    if let Some(m) = st.mover.as_mut() {
                        m.lifetime_of(
                            from,
                            link_incarnation(link),
                            &recoveries_from_wire(&recovered),
                        );
                    }
                    match reply {
                        MoveReply::Moved { chain } if st.mover.is_none() => {
                            self.told(mesh, &mut st, from, chain);
                        }
                        reply => self.take_move_reply(mesh, &mut st, from, reply),
                    }
                }
            }
            HoldMessage::Recover { voters } => {
                self.answer_recovery(mesh, link, voters);
                return;
            }
            HoldMessage::Recovery(answer) => {
                let asked = answer.asked.clone();
                if let Some(answer) = recovery_answer_from_wire(answer) {
                    self.take_recovery(mesh, from, &asked, answer);
                }
                return;
            }
            HoldMessage::Peer {
                voters,
                from: grew_from,
                message,
            } => {
                let Some(message) = peer_from_wire(message) else {
                    return;
                };
                let mut st = self.lock();
                // A handover brings the moves with its certificate.
                if let PeerMessage::TakeOver {
                    certificate: Some(c),
                    ..
                } = &message
                {
                    self.take_moves(mesh, &mut st, c.moves.clone());
                }
                if !voters.is_empty() {
                    self.learn_name(&mut st, voters, grew_from);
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
                // Ranks from two views do not compare: the holder ranks the
                // sender of a back in its own view, beside its own rank
                // there, and leaves a sender outside that view unanswered.
                let message = match message {
                    PeerMessage::Back {
                        version,
                        incarnation,
                        token,
                        claims,
                        ..
                    } => {
                        self.refresh(mesh, &mut st);
                        let Some(rank) = self.ranked(mesh).rank(from) else {
                            return;
                        };
                        PeerMessage::Back {
                            rank: rank as u32,
                            version,
                            incarnation,
                            token,
                            claims,
                        }
                    }
                    other => other,
                };
                // A lent hold stays with its lessee: the lending ends only
                // as protocol.md section 9.5.1 says.
                let lent_away = st.lent
                    && matches!(message, PeerMessage::Back { .. })
                    && Self::holding(&st).is_some();
                if let Some(c) = st.candidate_mut()
                    && !lent_away
                {
                    let out = c.handle_peer(from, message);
                    self.run(mesh, &mut st, out);
                }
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

    /// The set a move of `voters` goes to: `voters` and the first workers
    /// of the succession order over this worker's base that are not in it,
    /// up to the `k` voters [`HoldRt::placed`] would place; `None` if
    /// `voters` has `k` already, or the base too few others.
    fn grown(&self, mesh: &Mesh, voters: &[WorkerId]) -> Option<Vec<WorkerId>> {
        let placed = self.placed(mesh, voters)?;
        if placed.len() <= voters.len() {
            return None;
        }
        let near = self.in_scope(mesh);
        let base: BTreeSet<WorkerId> = crate::replicas::Replicas::pin_base(mesh, voters)
            .into_iter()
            .filter(|&w| voters.contains(&w) || near(w))
            .collect();
        let order = succession(mesh.salt(), &View::new(0, base), self.name.as_bytes());
        let mut to: Vec<WorkerId> = voters.to_vec();
        to.extend(
            order
                .into_iter()
                .filter(|w| !voters.contains(w))
                .take(placed.len() - voters.len()),
        );
        to.sort_unstable();
        (to.len() == placed.len()).then_some(to)
    }

    /// One round of moves of the voter set. A move under way ticks. Else,
    /// once this worker caught up and its `pins` state machine settled, it
    /// starts one if it holds the hold on fewer voters than placement over
    /// the universe gives now, or if a voter said it promised a move, which
    /// this worker then completes: under a ballot above every one it saw,
    /// after its rank's wait if a larger ballot refused it.
    fn move_round(&self, mesh: &Arc<Mesh>, st: &mut RtState) {
        if let Some(m) = st.mover.as_mut() {
            let out = m.tick();
            self.send_moves(mesh, out);
            self.after_move(mesh, st);
            return;
        }
        if st.move_wait > 0 {
            st.move_wait -= 1;
            return;
        }
        if mesh.pins(Pins::is_catching_up) || !mesh.pins(Pins::is_settled) {
            return;
        }
        let Some(voters) = st.voters.clone().filter(|_| !st.chosen) else {
            return;
        };
        // A worker that places no larger set leaves a frozen set to one
        // that does: its universe is behind the mover's, and grows.
        let Some(to) = self
            .grown(mesh, &voters)
            .filter(|_| st.frozen || Self::holding(st).is_some())
        else {
            return;
        };
        st.frozen = false;
        let Ok(config) = self.options.config(voters.clone(), self.instance(mesh)) else {
            return;
        };
        st.move_round = st.move_round.saturating_add(1);
        let ballot = Ballot {
            round: st.move_round,
            mover: self.me,
        };
        let (mover, out) = Mover::start(
            config.instance().clone(),
            config.faults(),
            config.scheme(),
            ballot,
            voters,
            to,
            st.moves.clone(),
            MOVE_RESEND,
            MOVE_ATTEMPT,
        );
        st.mover = Some(mover);
        self.send_moves(mesh, out);
    }

    /// Sends a mover's requests: to this worker's own voter in a task, to
    /// the others as frames.
    fn send_moves(&self, mesh: &Arc<Mesh>, out: Vec<(WorkerId, MoveRequest)>) {
        for (to, request) in out {
            self.send_move(mesh, to, request);
        }
    }

    fn send_move(&self, mesh: &Arc<Mesh>, to: WorkerId, request: MoveRequest) {
        if to == self.me {
            self.vote_move(mesh, self.me, request);
        } else {
            self.send(mesh, to, HoldMessage::Move(move_request_to_wire(&request)));
        }
    }

    /// Takes a voter's answer to this worker's move.
    fn take_move_reply(
        &self,
        mesh: &Arc<Mesh>,
        st: &mut RtState,
        from: WorkerId,
        reply: MoveReply,
    ) {
        if let MoveReply::Refused { promised } = &reply {
            st.move_round = st.move_round.max(promised.round);
        }
        let Some(m) = st.mover.as_mut() else {
            return;
        };
        let out = m.handle(from, reply);
        self.send_moves(mesh, out);
        self.after_move(mesh, st);
    }

    /// Ends a move that ended: its moves are taken; a refused or given-up
    /// mover waits its rank's rounds before it moves again.
    fn after_move(&self, mesh: &Arc<Mesh>, st: &mut RtState) {
        let Some(outcome) = st.mover.as_ref().and_then(Mover::outcome) else {
            return;
        };
        st.mover = None;
        match outcome {
            MoveOutcome::Moved { chain } => self.take_moves(mesh, st, chain),
            MoveOutcome::Refused { promised } => {
                st.move_round = st.move_round.max(promised.round);
                st.move_wait = self.move_wait(st);
            }
            MoveOutcome::GaveUp => st.move_wait = self.move_wait(st),
        }
    }

    /// The rounds a worker waits before it moves again: by its rank, so
    /// that the first in the succession order moves first.
    fn move_wait(&self, st: &RtState) -> u64 {
        let rank = st.candidate.as_ref().map_or(0, HoldCandidate::rank);
        1 + u64::from(rank) * u64::from(self.options.step)
    }

    /// Hands a move request from `from` to this worker's voter, in a task:
    /// the voter stores before it answers. A voter whose set the move
    /// installs pins to the new set and advertises it.
    fn vote_move(&self, mesh: &Arc<Mesh>, from: WorkerId, request: MoveRequest) {
        let (Some(rt), mesh) = (self.this.upgrade(), mesh.clone()) else {
            return;
        };
        mesh.driver.clone().spawn(async move {
            let instance = rt.instance(&mesh);
            let Ok(config) = rt.options.config(vec![rt.me], instance.clone()) else {
                return;
            };
            // A voter that is pinned to nothing knows no moves to name: an
            // answer without any would be taken for a first set.
            let asks = matches!(&request, MoveRequest::Install { chain } if chain.is_empty());
            if asks && rt.desk.pinned().is_none() {
                return;
            }
            let looks = matches!(request, MoveRequest::Look { .. });
            if let MoveRequest::Look { from: set } = &request {
                rt.waits(from, |w| w.look = Some(request.clone()));
                if rt.lost_pin() {
                    rt.recovery_round(&mesh, &mut rt.lock(), Some(set.clone()));
                }
            }
            let key = mesh.peer_key().clone();
            let me = rt.me;
            let decided = rt
                .desk
                .step_move(&mesh.driver, |voter, set| {
                    let signer = PeerSigner(&key);
                    let cx = MoveContext {
                        me,
                        instance: &instance,
                        faults: config.faults(),
                        scheme: config.scheme(),
                        trust: 0,
                        signer: &signer,
                    };
                    voter.move_vote(set, &request, &cx)
                })
                .await;
            let (reply, pin) = match decided {
                Ok(Some(d)) => d,
                Ok(None) => return,
                Err(e) => {
                    fault(
                        &mesh,
                        format!("hold {}: cannot store the voter's state: {e}", rt.name),
                    );
                    return;
                }
            };
            if looks {
                rt.waits(from, |w| w.look = None);
            }
            if pin.is_some() {
                mesh.publish_meta();
                let chain = rt.desk.moves();
                let mut st = rt.lock();
                rt.take_moves(&mesh, &mut st, chain);
            }
            if from == rt.me {
                let recorded = rt.desk.recorded();
                let mut st = rt.lock();
                if let Some(m) = st.mover.as_mut() {
                    m.lifetime_of(me, rt.incarnation, &recorded);
                }
                rt.take_move_reply(&mesh, &mut st, me, reply);
            } else {
                rt.send(
                    &mesh,
                    from,
                    HoldMessage::MoveReply {
                        reply: move_reply_to_wire(&reply),
                        recovered: recoveries_to_wire(&rt.desk.recorded()),
                    },
                );
            }
        });
    }

    /// Takes moves of the voter set that a voter named or a move
    /// installed, if they are longer than the ones this worker knows and
    /// pass through its set: its candidate follows them to the set they end
    /// at, and its own voter, pinned to a set they moved on from or not
    /// pinned, is installed, and so keeps them, whether the end set holds it
    /// or not.
    fn take_moves(&self, mesh: &Arc<Mesh>, st: &mut RtState, chain: Vec<MoveCertificate>) {
        let Some(first) = chain.first() else {
            return;
        };
        if chain.len() <= st.moves.len() {
            return;
        }
        let through =
            |set: &Vec<WorkerId>| first.from == *set || chain.iter().any(|m| m.to == *set);
        if st
            .voters
            .as_ref()
            .is_some_and(|v| !st.chosen && !through(v))
        {
            let end = chain.last().map(|m| m.to.clone()).unwrap_or_default();
            self.conflict(mesh, st, &end);
            return;
        }
        let Ok(config) = self.options.config(first.from.clone(), self.instance(mesh)) else {
            return;
        };
        let Ok(end) = follow(
            &chain,
            &first.from,
            config.instance(),
            config.faults(),
            config.scheme(),
        ) else {
            return;
        };
        st.moves.clone_from(&chain);
        st.awaits = None;
        st.voters = Some(end.clone());
        st.chosen = false;
        // A refusal for the set the moves left says nothing of the new one.
        st.frozen = false;
        if let Some(c) = st.candidate.as_mut() {
            let out = c.moved(chain.clone());
            if c.config().voters() == end.as_slice() {
                st.cand_voters.clone_from(&end);
                self.run(mesh, st, out);
            } else if c.is_idle() || c.is_attempting() {
                // A candidate on a set of its own choice: a new one on the
                // set the moves end at goes on from it.
                let earlier = c.clone();
                st.candidate = None;
                st.attempting = false;
                self.refresh(mesh, st);
                if let Some(c) = st.candidate.as_mut() {
                    c.continue_from(&earlier);
                }
            }
        }
        let behind = match self.desk.pinned_moves() {
            Some((set, moves)) => {
                moves.len() < chain.len() && chain.iter().any(|m| m.from == set || m.to == set)
            }
            None => true,
        };
        if behind {
            self.vote_move(mesh, self.me, MoveRequest::Install { chain });
        }
        self.wake.notify_one();
    }

    /// Reports, once, that the voters are pinned to sets that no moves
    /// connect: this worker's and `other`.
    fn conflict(&self, mesh: &Arc<Mesh>, st: &mut RtState, other: &[WorkerId]) {
        if st.conflict {
            return;
        }
        st.conflict = true;
        let own = self.desk.pinned().or_else(|| st.voters.clone());
        fault(
            mesh,
            format!(
                "hold {}: voters pinned to different sets: {} and {}",
                self.name,
                ids_text(&own.unwrap_or_default()),
                ids_text(other)
            ),
        );
    }

    /// Counts voter `from`'s answer to this worker's request for `asked`,
    /// a first set, that names `set` instead: once too few of its voters
    /// are left to grant it, and others hold on another set, or a voter
    /// named one it is pinned to, the program hears that this worker cannot
    /// get the hold ([`HoldError::FirstSets`]).
    fn refusal(
        &self,
        mesh: &Arc<Mesh>,
        st: &mut RtState,
        from: WorkerId,
        set: &[WorkerId],
        asked: &[WorkerId],
    ) {
        let first = st.moves.is_empty() && st.voters.as_deref() == Some(asked);
        if !first || !asked.contains(&from) || set == asked {
            return;
        }
        let (refusers, instead) = st.refusing.entry(asked.to_vec()).or_default();
        refusers.insert(from);
        if !set.is_empty() {
            *instead = Some(set.to_vec());
        }
        if asked.len() - refusers.len() > asked.len() / 2 {
            return;
        }
        let instead = instead.clone();
        let advertised = self.advertised(mesh).into_iter().map(|(_, (s, _))| s);
        let held = advertised.into_iter().find(|s| s != asked);
        if let Some(other) = held.or(instead) {
            st.first_sets = Some((asked.to_vec(), other));
            self.changed.notify_waiters();
        }
    }

    /// Counts voter `from`'s answer to a request for `asked`, that it is
    /// pinned to another first set, against `pinned`, this worker's voter's
    /// pin: `pinned` once more than half of its voters answered so to a
    /// request for it, if it is a first set. Each of them stored that it
    /// never pins it.
    fn refused_by_most(
        &self,
        st: &mut RtState,
        from: WorkerId,
        pinned: Vec<WorkerId>,
        asked: &[WorkerId],
    ) -> Option<Vec<WorkerId>> {
        let first = self
            .desk
            .pinned_moves()
            .is_some_and(|(_, moves)| moves.is_empty());
        if !first || !pinned.contains(&from) || asked != pinned.as_slice() {
            return None;
        }
        if st.elsewhere.0 != pinned {
            st.elsewhere = (pinned.clone(), BTreeSet::new());
        }
        st.elsewhere.1.insert(from);
        (st.elsewhere.1.len() > pinned.len() / 2).then_some(pinned)
    }

    /// Drops the voter's first pin `pinned`, in a task, since the voter
    /// stores first; then uses `set`, which voter `from` named, as a voter
    /// that is not pinned does (docs/protocol.md, voter set, rule 7).
    fn drop_pin(
        &self,
        mesh: &Arc<Mesh>,
        pinned: Vec<WorkerId>,
        from: WorkerId,
        set: Vec<WorkerId>,
    ) {
        let Some(rt) = self.this.upgrade() else {
            return;
        };
        let mesh = mesh.clone();
        mesh.driver.clone().spawn(async move {
            match rt.desk.drop_pin(&mesh.driver, &pinned).await {
                Ok(true) => {}
                Ok(false) => return,
                Err(e) => {
                    let what = format!("hold {}: cannot store the voter's state: {e}", rt.name);
                    return fault(&mesh, what);
                }
            }
            mesh.publish_meta();
            let mut st = rt.lock();
            st.elsewhere = Default::default();
            st.refusing = Default::default();
            st.first_sets = None;
            if !st.stopped {
                rt.adopt(&mesh, &mut st, from, set, &[]);
            }
        });
    }

    /// A voter said it is pinned to `set`, a first set: use it, unless this worker's own
    /// voter is pinned to another one.
    fn adopt(
        &self,
        mesh: &Arc<Mesh>,
        st: &mut RtState,
        from: WorkerId,
        set: Vec<WorkerId>,
        asked: &[WorkerId],
    ) {
        self.refusal(mesh, st, from, &set, asked);
        if st.voters.as_ref() == Some(&set) {
            return;
        }
        // A voter of this worker's set that missed the moves into it, still
        // pinned to a set they moved on from, or not pinned: it is
        // installed now.
        let behind = st.moves.iter().any(|m| m.from == set)
            || (set.is_empty() && st.voters.as_ref().is_some_and(|v| v.contains(&from)));
        if behind {
            if !st.moves.is_empty() {
                let install = MoveRequest::Install {
                    chain: st.moves.clone(),
                };
                self.send_move(mesh, from, install);
            }
            return;
        }
        if set.is_empty() {
            return;
        }
        if st.awaits.is_some() {
            return;
        }
        if let Some(pinned) = self.desk.pinned().filter(|pinned| *pinned != set) {
            match self.refused_by_most(st, from, pinned.clone(), asked) {
                Some(pinned) => self.drop_pin(mesh, pinned, from, set),
                None => self.conflict(mesh, st, &set),
            }
            return;
        }
        st.voters = Some(set);
        st.chosen = false;
        // A candidate under way with the old set gives its round up; a new
        // one with the set the voter named goes on from it.
        if let Some(c) = st.candidate.as_ref()
            && (c.is_idle() || c.is_attempting())
        {
            let earlier = c.clone();
            st.candidate = None;
            st.attempting = false;
            self.refresh(mesh, st);
            if let Some(c) = st.candidate_mut() {
                c.continue_from(&earlier);
            }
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
        Refusal::Moving | Refusal::Unproven => 5,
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

/// The incarnation the hello of `link` named: the lifetime of the worker
/// at its other end.
fn link_incarnation(link: &Link) -> Incarnation {
    link.incarnation().unwrap_or(0)
}

fn recoveries_to_wire(r: &[(WorkerId, Incarnation)]) -> Vec<HoldRecovery> {
    r.iter()
        .map(|&(worker, incarnation)| HoldRecovery {
            worker,
            incarnation,
        })
        .collect()
}

fn recoveries_from_wire(r: &[HoldRecovery]) -> Vec<(WorkerId, Incarnation)> {
    r.iter().map(|r| (r.worker, r.incarnation)).collect()
}

pub(crate) fn recovery_answer_to_wire(
    asked: Vec<WorkerId>,
    a: &RecoveryAnswer,
) -> HoldRecoveryAnswer {
    HoldRecoveryAnswer {
        asked,
        lost: !a.resolved,
        highest: token_to_wire(a.durable.highest),
        holder: a.durable.holder.map(holder_to_wire),
        released: a.durable.released,
        open: a
            .durable
            .open_tenures()
            .iter()
            .map(tenure_to_wire)
            .collect(),
        version: a.durable.version,
        moving: (a.moving != MoveDurable::default()).then(|| move_state_to_wire(&a.moving)),
        voters: a.set.clone(),
        awaits: a.awaits.clone(),
        recovered: recoveries_to_wire(&a.recorded),
    }
}

/// A recovery answer from the wire; `None` if a seal is malformed.
pub(crate) fn recovery_answer_from_wire(a: HoldRecoveryAnswer) -> Option<RecoveryAnswer> {
    Some(RecoveryAnswer {
        resolved: !a.lost,
        durable: VoterDurable {
            highest: token_from_wire(a.highest),
            holder: a.holder.map(holder_from_wire),
            released: a.released,
            version: a.version,
            open: a.open.into_iter().map(open_from_wire).collect(),
        },
        moving: match a.moving {
            Some(m) => move_state_from_wire(m)?,
            None => MoveDurable::default(),
        },
        set: a.voters,
        awaits: a.awaits,
        recorded: recoveries_from_wire(&a.recovered),
    })
}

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

/// The sets named, each once, the one most workers named first.
fn most_named(named: impl Iterator<Item = (WorkerId, Vec<WorkerId>)>) -> Vec<Vec<WorkerId>> {
    let mut counts: Vec<(Vec<WorkerId>, usize)> = Vec::new();
    for (_, set) in named {
        match counts.iter_mut().find(|(s, _)| *s == set) {
            Some((_, n)) => *n += 1,
            None => counts.push((set, 1)),
        }
    }
    counts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    counts.into_iter().map(|(s, _)| s).collect()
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

fn tenure_to_wire(t: &Tenure) -> HoldTenure {
    HoldTenure {
        token: token_to_wire(t.token),
        holder: holder_to_wire(t.holder),
    }
}

/// An open tenure that another voter keeps. What that voter may do with it
/// is its own matter, and does not travel.
fn open_from_wire(t: HoldTenure) -> OpenTenure {
    OpenTenure {
        tenure: tenure_from_wire(t),
        proven: false,
        signs: false,
    }
}

fn tenure_from_wire(t: HoldTenure) -> Tenure {
    Tenure {
        token: token_from_wire(t.token),
        holder: holder_from_wire(t.holder),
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
        moves: c.moves.iter().map(move_certificate_to_wire).collect(),
    }
}

fn ballot_to_wire(b: Ballot) -> HoldBallot {
    HoldBallot {
        round: b.round,
        mover: b.mover,
    }
}

fn ballot_from_wire(b: HoldBallot) -> Ballot {
    Ballot {
        round: b.round,
        mover: b.mover,
    }
}

fn move_seal_to_wire(s: &MoveSeal) -> HoldMoveSeal {
    HoldMoveSeal {
        key: s.key.to_vec(),
        trust: s.trust,
        highest: token_to_wire(s.state.highest),
        holder: s.state.holder.map(holder_to_wire),
        released: s.state.released,
        open: s.state.open.iter().map(tenure_to_wire).collect(),
        signature: s.signature.to_vec(),
    }
}

fn move_seal_from_wire(s: HoldMoveSeal) -> Option<MoveSeal> {
    Some(MoveSeal {
        key: s.key.try_into().ok()?,
        trust: s.trust,
        state: SealedState {
            highest: token_from_wire(s.highest),
            holder: s.holder.map(holder_from_wire),
            released: s.released,
            open: s.open.into_iter().map(tenure_from_wire).collect(),
        },
        signature: s.signature.try_into().ok()?,
    })
}

pub(crate) fn move_certificate_to_wire(m: &MoveCertificate) -> HoldMoveCertificate {
    HoldMoveCertificate {
        ballot: ballot_to_wire(m.ballot),
        from: m.from.clone(),
        to: m.to.clone(),
        seals: m.seals.iter().map(move_seal_to_wire).collect(),
    }
}

/// A move from the wire; `None` if a seal is malformed.
pub(crate) fn move_certificate_from_wire(m: HoldMoveCertificate) -> Option<MoveCertificate> {
    Some(MoveCertificate {
        ballot: ballot_from_wire(m.ballot),
        from: m.from,
        to: m.to,
        seals: m
            .seals
            .into_iter()
            .map(move_seal_from_wire)
            .collect::<Option<_>>()?,
    })
}

pub(crate) fn chain_to_wire(chain: &[MoveCertificate]) -> Vec<HoldMoveCertificate> {
    chain.iter().map(move_certificate_to_wire).collect()
}

pub(crate) fn chain_from_wire(chain: Vec<HoldMoveCertificate>) -> Option<Vec<MoveCertificate>> {
    chain.into_iter().map(move_certificate_from_wire).collect()
}

fn sealed_to_wire(s: &Option<Sealed>) -> Option<HoldSealedMove> {
    s.as_ref().map(|(ballot, to)| HoldSealedMove {
        ballot: ballot_to_wire(*ballot),
        to: to.clone(),
    })
}

fn sealed_from_wire(s: Option<HoldSealedMove>) -> Option<Sealed> {
    s.map(|s| (ballot_from_wire(s.ballot), s.to))
}

pub(crate) fn move_state_to_wire(m: &MoveDurable) -> HoldMoveState {
    HoldMoveState {
        promised: ballot_to_wire(m.promised),
        sealed: sealed_to_wire(&m.sealed),
        moves: chain_to_wire(&m.moves),
    }
}

/// What a voter keeps of moves, from storage; `None` if a seal is
/// malformed.
pub(crate) fn move_state_from_wire(m: HoldMoveState) -> Option<MoveDurable> {
    Some(MoveDurable {
        promised: ballot_from_wire(m.promised),
        sealed: sealed_from_wire(m.sealed),
        moves: chain_from_wire(m.moves)?,
    })
}

pub(crate) fn move_request_to_wire(r: &MoveRequest) -> HoldMoveRequest {
    match r {
        MoveRequest::Look { from } => HoldMoveRequest::Look { from: from.clone() },
        MoveRequest::Freeze { ballot, from } => HoldMoveRequest::Freeze {
            ballot: ballot_to_wire(*ballot),
            from: from.clone(),
        },
        MoveRequest::Seal { ballot, from, to } => HoldMoveRequest::Seal {
            ballot: ballot_to_wire(*ballot),
            from: from.clone(),
            to: to.clone(),
        },
        MoveRequest::Install { chain } => HoldMoveRequest::Install {
            chain: chain_to_wire(chain),
        },
    }
}

pub(crate) fn move_request_from_wire(r: HoldMoveRequest) -> Option<MoveRequest> {
    Some(match r {
        HoldMoveRequest::Look { from } => MoveRequest::Look { from },
        HoldMoveRequest::Freeze { ballot, from } => MoveRequest::Freeze {
            ballot: ballot_from_wire(ballot),
            from,
        },
        HoldMoveRequest::Seal { ballot, from, to } => MoveRequest::Seal {
            ballot: ballot_from_wire(ballot),
            from,
            to,
        },
        HoldMoveRequest::Install { chain } => MoveRequest::Install {
            chain: chain_from_wire(chain)?,
        },
    })
}

pub(crate) fn move_reply_to_wire(r: &MoveReply) -> HoldMoveReply {
    match r {
        MoveReply::Promised {
            ballot,
            sealed,
            moves,
        } => HoldMoveReply::Promised {
            ballot: ballot_to_wire(*ballot),
            sealed: sealed_to_wire(sealed),
            moves: chain_to_wire(moves),
        },
        MoveReply::Sealed { ballot, seal } => HoldMoveReply::Sealed {
            ballot: ballot_to_wire(*ballot),
            seal: move_seal_to_wire(seal),
        },
        MoveReply::Ready => HoldMoveReply::Ready,
        MoveReply::Installed => HoldMoveReply::Installed,
        MoveReply::Refused { promised } => HoldMoveReply::Refused {
            promised: ballot_to_wire(*promised),
        },
        MoveReply::Moved { chain } => HoldMoveReply::Moved {
            chain: chain_to_wire(chain),
        },
    }
}

pub(crate) fn move_reply_from_wire(r: HoldMoveReply) -> Option<MoveReply> {
    Some(match r {
        HoldMoveReply::Promised {
            ballot,
            sealed,
            moves,
        } => MoveReply::Promised {
            ballot: ballot_from_wire(ballot),
            sealed: sealed_from_wire(sealed),
            moves: chain_from_wire(moves)?,
        },
        HoldMoveReply::Sealed { ballot, seal } => MoveReply::Sealed {
            ballot: ballot_from_wire(ballot),
            seal: move_seal_from_wire(seal)?,
        },
        HoldMoveReply::Ready => MoveReply::Ready,
        HoldMoveReply::Installed => MoveReply::Installed,
        HoldMoveReply::Refused { promised } => MoveReply::Refused {
            promised: ballot_from_wire(promised),
        },
        HoldMoveReply::Moved { chain } => MoveReply::Moved {
            chain: chain_from_wire(chain)?,
        },
    })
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
        moves: chain_from_wire(c.moves)?,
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
        Refusal::Moving => HoldRefusal::Moving,
        Refusal::Unproven => HoldRefusal::Unproven,
    }
}

fn refusal_from_wire(r: HoldRefusal) -> Refusal {
    match r {
        HoldRefusal::Recovering => Refusal::Recovering,
        HoldRefusal::Behind { version } => Refusal::Behind { version },
        HoldRefusal::Held { holder } => Refusal::Held { holder },
        HoldRefusal::Stale => Refusal::Stale,
        HoldRefusal::Superseded => Refusal::Superseded,
        HoldRefusal::Moving => Refusal::Moving,
        HoldRefusal::Unproven => Refusal::Unproven,
    }
}

pub(crate) fn request_to_wire(r: HoldRequest) -> wire::HoldRequest {
    match r {
        HoldRequest::PreVote { round, version } => wire::HoldRequest::PreVote {
            round: round_to_wire(round),
            version,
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
            certificate,
        } => wire::HoldRequest::Confirm {
            round: round_to_wire(round),
            token: token_to_wire(token),
            version,
            certificate: certificate.as_ref().map(certificate_to_wire),
        },
        HoldRequest::Release {
            round,
            token,
            successor,
            version,
        } => wire::HoldRequest::Release {
            round: round_to_wire(round),
            token: token_to_wire(token),
            successor: successor.map(holder_to_wire),
            version,
        },
    }
}

/// A request from the wire; `None` if its certificate is malformed.
pub(crate) fn request_from_wire(r: wire::HoldRequest) -> Option<HoldRequest> {
    Some(match r {
        wire::HoldRequest::PreVote { round, version } => HoldRequest::PreVote {
            round: round_from_wire(round),
            version,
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
            certificate,
        } => HoldRequest::Confirm {
            round: round_from_wire(round),
            token: token_from_wire(token),
            version,
            certificate: match certificate {
                Some(c) => Some(certificate_from_wire(c)?),
                None => None,
            },
        },
        wire::HoldRequest::Release {
            round,
            token,
            successor,
            version,
        } => HoldRequest::Release {
            round: round_from_wire(round),
            token: token_from_wire(token),
            successor: successor.map(holder_from_wire),
            version,
        },
    })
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
        HoldReply::Confirmed {
            round,
            token,
            holder,
        } => wire::HoldReply::Confirmed {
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
        wire::HoldReply::Confirmed {
            round,
            token,
            holder,
        } => HoldReply::Confirmed {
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
        assert!(HoldOptions::new().confirm_every(20).check().is_err());
        assert!(HoldOptions::new().confirm_every(0).check().is_err());
        assert!(
            HoldOptions::new()
                .confirm_every(0)
                .stop_after(0)
                .check()
                .is_ok()
        );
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
