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
mod convert;
pub(crate) mod desk;
mod events;
mod gate;
mod installs;
mod moves;
mod order;
mod peer;
mod receive;
mod recovery;
mod refusals;
mod rounds;
mod seed;
mod send;
mod split;
mod told;
mod vote;
#[cfg(test)]
mod voters_stored;
#[cfg(test)]
pub(crate) use voters_stored::{store_dropped_voter, store_voter};

use std::collections::{BTreeMap, BTreeSet, VecDeque};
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
    VoterDurable, VoterKey, VoterRecovery, Wish, answered_once_recovered, follow, recovering,
    succession, takes_the_place, worker_of_key,
};
pub use noxerve_replication::hold::{
    Certificate, CertificateError, Fence, FenceRefusal, Proof, Refusal, SinkFence, SinkRefusal,
    VoterSet,
};
use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, broadcast};

use self::calls::{Calls, Waiting};
pub use self::convert::*;
pub(crate) use self::desk::NamedSet;
use self::desk::{Decision, Desk, FileStore, Stored, VoterStore};
use self::split::Elsewhere;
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

/// What a refusal leaves a program to do, where it stays until others act.
fn refusal_detail(refusal: Refusal) -> &'static str {
    match refusal {
        // A voter that cannot vote yet answers nothing: one that refuses so
        // has no storage, or could not write to it.
        Refusal::Recovering => {
            "; those voters cannot store their votes: give each worker a data directory it can \
             write to"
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
    /// This worker cannot make an attempt: it knows no voter set, or awaits
    /// the moves to the one it knows, and has not caught up; its catch-up
    /// waits for workers that are down, out of reach or wait for others
    /// themselves, one of which may be the only one that knows the hold's
    /// voters or their moves.
    /// [`Hold::waits_for`] names them; a person brings back those that are
    /// down, or replaces one gone for good by a worker with its peer key
    /// and an empty data directory.
    #[error(
        "unavailable until the workers this worker's catch-up waits for answer, which are down, \
         out of reach or wait for others themselves; bring back those that are down, or replace \
         one gone for good by a worker with its peer key and an empty data directory"
    )]
    CatchingUp,
    /// The first set this worker's voter is pinned to, or refused, or that
    /// it asks as no voter of it, is refused for good by so many of its
    /// voters that the rest are no majority: each is pinned to another set, used another, or is not
    /// pinned and does not place it; and too few are pinned elsewhere for
    /// its voter to drop it (docs/protocol.md, voter set, rule 7). The set
    /// is dead. [`Hold::first_sets`] names it, and the set others hold on
    /// or named, if any. Sets are reconciled only by an agreed stem set
    /// (docs/protocol.md, section 13, item 26), which is not there yet; a
    /// person forces it: the workers pinned to the dead set, or, if no
    /// other set is named, those that refused it, are replaced one at a
    /// time by workers with their peer keys and empty data directories,
    /// which catch up and take the other set or place again.
    #[error(
        "unavailable until forced: the first set this worker asks is refused for good by most of \
         its voters, and only an agreed stem set, not there yet, reconciles first sets; to force \
         it, replace one at a time the workers pinned to that set, or if no other set is named \
         those that refused it, by workers with their peer keys and empty data directories"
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
        #[cfg(test)]
        self.rt.woken_by.give();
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
    /// attempt can succeed. [`Refusal::Named`] says that the voters grant
    /// only a worker ranked before this one, which wants the hold: this one
    /// gives way, and [`acquire`](Self::acquire) would wait for it.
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
        #[cfg(test)]
        self.rt.woken_by.give();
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
                if st.firsts.two.is_some() {
                    return Err(HoldError::FirstSets);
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
        let unsettled = self.rt.lock().unsettled;
        let blocked = self.mesh.state.catch_up_blocked(&self.mesh);
        blocked.into_iter().filter(|_| unsettled).collect()
    }

    /// This worker's voter's first set, and the one that others hold on or
    /// named, empty if none, while it cannot get the hold for that: see
    /// [`HoldError::FirstSets`].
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
            .take_certificate(&self.mesh, &mut st, certificate.clone(), None);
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

    /// Whether this worker, as a voter, took the release of the tenure it
    /// granted last, or granted none.
    #[cfg(test)]
    pub(crate) fn took_release(&self) -> bool {
        let durable = self.rt.desk.durable();
        durable.holder.is_none() || durable.released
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

/// Rounds a mover waits per place of its rank before it moves again,
/// after a refused or given-up move.
const MOVE_STEP: u64 = 2;

#[cfg(test)]
thread_local! {
    /// A planted bug, for the test that finds it: a worker whose move
    /// ended unmade does not move again.
    pub(crate) static MOVES_NOT_AGAIN: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

/// Whether a worker whose move ended unmade moves again, after its wait:
/// always, but for the bug a test plants.
fn moves_again() -> bool {
    #[cfg(test)]
    let planted = MOVES_NOT_AGAIN.with(std::cell::Cell::get);
    #[cfg(not(test))]
    let planted = false;
    !planted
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
    /// Notified after every round.
    ticked: Notify,
    changed: Notify,
    /// Held for reading by every answer, from the check of the voter's
    /// first set until it is stored; an answer to a worker that catches up
    /// waits for one under way.
    firsts: tokio::sync::RwLock<()>,
    wake: Notify,
    /// What woke the hold through `wake`, for the depth check.
    #[cfg(test)]
    woken_by: crate::depth::Handoff,
    events: broadcast::Sender<HoldEvent>,
    /// What others asked the voter while it did not know its state.
    waiting: Mutex<BTreeMap<WorkerId, Unanswered>>,
    /// Counts the times the voter answered those that wait: a request it
    /// could not vote on, kept after one of those began, is decided again,
    /// as the change may have come between its decision and its keeping.
    woken: std::sync::atomic::AtomicU64,
    /// A planted bug, for the test that finds it: a release refused as
    /// `recovering` is not kept, and never answered once the voter can vote.
    #[cfg(test)]
    pub(crate) forgets_refused: std::sync::atomic::AtomicBool,
    /// How often the countdown to asking for the voters' keys that the
    /// candidate does not know ran out, for the tests that open a way at
    /// such a round.
    #[cfg(test)]
    probes: std::sync::atomic::AtomicU64,
}

/// What a worker asked a voter that could not answer yet, to be answered
/// once it can: whoever asked does not have to find that out by asking.
#[derive(Default)]
struct Unanswered {
    /// A recovery: the link it came over, and the set it named.
    recovery: Option<(Weak<Link>, Vec<WorkerId>)>,
    /// A move's look.
    look: Option<MoveRequest>,
    /// An ask for the moves the voter knows, with what it was pinned to,
    /// and how many moves it knew, when it answered, if it was pinned: it
    /// answers again once that changes (see the module `awaits`).
    asks: Option<Told>,
    /// The newest request of its candidate that the voter could not vote
    /// on yet ([`desk::Decision::NotYet`]): decided once it can, against
    /// what it holds then.
    request: Option<Kept>,
}

/// What a voter answers an ask for moves with: the set it is pinned to and
/// the number of moves it knows that led to it, if it is pinned.
type Told = Option<(Vec<WorkerId>, usize)>;

/// A request a voter decides once it can vote: the link it came on (0 for
/// this worker's own candidate), and the set it named (docs/protocol.md,
/// section 7.5, a voter that cannot vote yet). It is kept in memory alone,
/// one for each candidate, and dropped once a newer one of that candidate
/// comes, a later start of it is known or it is declared dead, a
/// withdrawal covers its round, or its link closed before it is decided.
/// A crash of this worker loses it, and that is safe: the request was
/// never answered, every link to this worker closes with the crash, and
/// once the candidate's link opens again it takes this voter as back
/// ([`HoldCandidate::voter_back`]) and asks again what its round lacks.
struct Kept {
    link: u64,
    voters: Vec<WorkerId>,
    request: HoldRequest,
    /// The voter refused it as `recovering` already, as it could not come
    /// to vote with the workers in reach then, and keeps it all the same
    /// ([`answered_once_recovered`]): it decides it once it can vote, and
    /// refuses it no more meanwhile.
    refused: bool,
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
    /// The voter set the candidate was built with, or that moves took it
    /// to: the set its requests and announcements name, and the one its
    /// certificate is of, whatever set `voters` came to name since.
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
    /// The newest announcement of a holder that this worker could not
    /// check yet, having no candidate to check it with: it is checked once
    /// there is one.
    unheard: Option<(WorkerId, Token, Certificate, Option<Vec<WorkerId>>)>,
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
    /// and its voter refused too, and another set that others hold on or a
    /// voter is pinned to.
    first_sets: Option<(Vec<WorkerId>, Vec<WorkerId>)>,
    /// `first_sets` names a dead set that this worker, no voter of it, was
    /// told of because its own placement gave it: one it places again, as
    /// its universe grows, may give another set.
    dead_placed: bool,
    /// The first pin this worker's voter drops now, on its answers.
    dropping: Option<Vec<WorkerId>>,
    /// The first sets in use that it knows of.
    firsts: split::Firsts,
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
    /// The moves that brought the hold to `voters`, oldest first.
    moves: Vec<MoveCertificate>,
    /// The set that others named for the hold, which a move made, with the
    /// set it grew from, while this worker knows no moves to it: its
    /// candidate waits for them (see the module `awaits`).
    awaits: Option<NamedSet>,
    /// The asks for them (see the module `awaits`).
    asks: awaits::Asks,
    /// The move of the voter set this worker runs, if any.
    mover: Option<Mover>,
    /// The largest ballot round of a move this worker used or was refused
    /// for: its next move goes above it.
    move_round: u64,
    /// Rounds until this worker may move the voter set again.
    move_wait: u64,
    /// A voter said it promised a move of the set: this worker completes
    /// it. A move of its own that ended unmade keeps it so: the freeze it
    /// or another mover left stays until a move is made.
    frozen: bool,
    /// The recovery of this worker's voter, which lost its state, while it
    /// reads the others of its set.
    recovery: Option<VoterRecovery>,
    /// The recovered state is being stored.
    storing_recovery: bool,
    /// [`Mesh::changes`] when the advertised voter sets were last read.
    looked: Option<u64>,
    /// The voters installed as they put a request of the candidate aside
    /// (see the module `installs`).
    installs: installs::Installs,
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
    /// Lets go of the set it uses, to place one again at once (rule 3).
    fn place_again(&mut self) {
        self.voters = None;
        self.chosen = false;
        self.rechoose = true;
    }

    /// Whether so many voters of the first set `set` refused it for good in
    /// this call that the rest are no majority: it is dead (rule 7).
    fn dead(&self, set: &[WorkerId]) -> bool {
        let refusers = self.refusing.get(set).map_or(0, |(r, _)| r.len());
        refusers > 0 && set.len() - refusers <= set.len() / 2
    }

    /// Counts the refusals of the voter's first pin afresh, for a call that
    /// begins: a voter that placed another set may place this one now.
    fn recount(&mut self) {
        self.refusing = Default::default();
        self.first_sets = None;
        self.dead_placed = false;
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
        match self.leaving || self.firsts.two.is_some() {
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
    /// named a set placement does not give; then the set it places.
    Voters(Vec<WorkerId>, Vec<WorkerId>),
    /// The moves from the set the request named to the voter's.
    Moved(Vec<MoveCertificate>),
}

/// The file whose presence says that the voter whose state is in `file`
/// stored a state once: it is written, synced, before the first state, so
/// that a voter whose state is gone later is not taken for a new one.
pub(crate) fn voted_marker(file: &StoragePath) -> StoragePath {
    file.with_suffix(".voted")
}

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
                told: told::Told::default(),
                linked: BTreeSet::new(),
                calls,
                leaving: false,
                lent: false,
                kick: false,
                stopped: false,
                holder: None,
                unheard: None,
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
                dead_placed: false,
                dropping: None,
                firsts: Default::default(),
                handed: 0,
                not_handed: 0,
                lifetimes: BTreeMap::new(),
                unranked: BTreeMap::new(),
                known: BTreeMap::new(),
                evicted,
                probe_in: 0,
                moves,
                awaits: None,
                asks: awaits::Asks::default(),
                mover: None,
                move_round: 0,
                move_wait: 0,
                frozen: false,
                recovery: None,
                storing_recovery: false,
                looked: None,
                installs: Default::default(),
            }),
            certified: Mutex::default(),
            ticked: Notify::new(),
            changed: Notify::new(),
            wake: Notify::new(),
            firsts: tokio::sync::RwLock::new(()),
            #[cfg(test)]
            woken_by: Default::default(),
            #[cfg(test)]
            forgets_refused: Default::default(),
            #[cfg(test)]
            probes: Default::default(),
            events,
            waiting: Mutex::default(),
            woken: Default::default(),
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

    /// Waits for this worker's next round.
    pub(crate) async fn next_round(&self) {
        self.ticked.notified().await;
    }

    /// How often the countdown to asking for the voters' keys that the
    /// candidate does not know ran out.
    #[cfg(test)]
    pub(crate) fn probes(&self) -> u64 {
        self.probes.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// The voters whose keys the candidate does not know.
    #[cfg(test)]
    pub(crate) fn lacks_keys(&self) -> Vec<WorkerId> {
        let st = self.lock();
        let Some(c) = st.candidate.as_ref() else {
            return Vec::new();
        };
        let known = c.voter_keys();
        let voters = c.config().voters().iter().copied();
        voters.filter(|v| !known.contains_key(v)).collect()
    }

    /// The rounds until the candidate asks again for the keys it does not
    /// know, none if it asks in its next round.
    #[cfg(test)]
    pub(crate) fn rounds_to_probe(&self) -> u64 {
        self.lock().probe_in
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
        if st.stopped || st.firsts.two.is_some() {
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
        // The request of a start that is over is not decided later.
        self.drop_kept(member, |kept| kept.incarnation < incarnation);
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
        let mut st = self.lock();
        if !st.stopped {
            self.refresh(mesh, &mut st);
            self.kick(mesh, &mut st);
            // A release under way ends once too few voters are left in reach
            // to take it: each round tells the candidate who is. It is not
            // sent again here: a voter that a request did not reach gets it
            // again once it counts as back.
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
            self.move_round(mesh, &mut st);
            self.recovery_round(mesh, &mut st, None);
            self.ask_for_moves(mesh, &mut st);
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
        self.look_in_use(mesh, st);
        self.dead_heard(mesh, st);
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
        self.place_dead_again(mesh, st);
        let awaits = st.awaits.is_some();
        let open = open && !awaits && (st.voters.is_none() || st.chosen);
        // Chosen on the `pins` state machine's events: once it settled, and
        // again as the universe grows, never on a count of rounds.
        if open && st.rechoose && st.contends() && self.settled(mesh) {
            st.rechoose = false;
            if let Some(set) = self.placed(mesh, &[]) {
                st.voters = Some(set);
                st.chosen = true;
            }
        }
        // Knowing no set, or awaiting its moves, it waits for its catch-up.
        let blocked = || !mesh.state.catch_up_blocked(mesh).is_empty();
        let unsettled = (st.voters.is_none() || awaits) && blocked();
        if st.unsettled != unsettled {
            st.unsettled = unsettled;
            self.changed.notify_waiters();
        }
        let Some(voters) = st.voters.clone().filter(|_| !awaits) else {
            return;
        };
        let ranked = self.ranked(mesh);
        let rank = ranked.own() as u32;
        // An attempt under way with another set gives its round up, as an
        // idle candidate does: none goes on asking a set no longer used.
        let other = st.cand_voters != voters;
        let stale = st.candidate.as_ref().is_some_and(|c| {
            c.is_idle() && c.rank() != rank || (c.is_idle() || c.is_attempting()) && other
        });
        let asking = stale
            && st
                .candidate
                .as_ref()
                .is_some_and(HoldCandidate::is_attempting);
        if asking {
            st.attempting = false;
        }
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
            candidate.moved(st.moves.clone());
            st.cand_voters = voters;
            st.candidate = Some(candidate);
            self.tell_reach(mesh, st);
            // An announcement that came before the candidate is checked now.
            if let Some((from, token, certificate, of)) = st.unheard.take() {
                self.take_holder(mesh, st, from, token, certificate, of);
            }
            // It asks at once if the one before was asking: no round of
            // its own starts an attempt that the member made once.
            if asking && let Some(c) = st.candidate_mut() {
                let out = c.ask_now();
                self.run(mesh, st, out);
            }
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
        let k = self.options.voters.unwrap_or(default_voters(n));
        (n >= k).then(|| {
            let mut set: Vec<WorkerId> = order.into_iter().take(k).collect();
            set.sort_unstable();
            set
        })
    }

    /// Whether this worker's `pins` state machine settled: it may choose a
    /// voter set now, and take a worker that membership does not know for
    /// gone.
    fn settled(&self, mesh: &Mesh) -> bool {
        mesh.pins(Pins::is_settled)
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

    /// The member this worker's voter names, if any.
    #[cfg(test)]
    pub(crate) fn voter_names(&self) -> Option<WorkerId> {
        self.desk.names()
    }

    /// Pins the voter to the voter set the workers in scope named as this
    /// worker caught up, if they named one, or has it await the moves to that
    /// set if a move made it; returns whether that is stored. Run by
    /// [`crate::replicas::Replicas::catch_up`] before it ends.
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
        // A drop stored between the read and the turn: the set is dead.
        if from.is_empty() && self.desk.refuses(&set) {
            return true;
        }
        self.learn_name(&mut self.lock(), set, from);
        true
    }

    /// The set the workers in scope named as it caught up, unless its voter
    /// refused it since.
    fn listed(&self, mesh: &Mesh) -> Option<PinnedSet> {
        let near = self.in_scope(mesh);
        mesh.pins(|p| p.hold_set(&self.name, near))
            .filter(|p| !self.desk.refuses(&p.set))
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
    /// worker's knowledge of them changed. A first set that this call found
    /// dead it does not take again (rule 7). It is read also before this
    /// worker has caught up: a set taken so is one in use, certified or
    /// named by a voter of it, never a first set of this worker's own, and
    /// the voters, not the set a candidate asks, keep two holders apart
    /// (docs/protocol.md, voter set, rule 3).
    fn known_set(&self, mesh: &Mesh, st: &mut RtState) -> Option<NamedSet> {
        let listed = self.listed(mesh).filter(|p| !st.dead(&p.set));
        let listed = || listed.map(|p| (p.set, p.from));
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
        let first = first.filter(|(_, set)| !st.dead(set));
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
                    let voters = st.cand_voters.clone();
                    let first = st.moves.is_empty();
                    st.firsts.sent(request.round(), &voters, first);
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
                        let voters = st.cand_voters.clone();
                        let message = HoldMessage::Peer {
                            voters,
                            from: st.grew_from(),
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
                    let recorded = self.desk.recorded();
                    if let Some(c) = st.candidate_mut() {
                        for reply in own {
                            c.lifetime_of(self.me, self.incarnation, &recorded);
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
        Refusal::NoPath => 6,
        Refusal::Named { .. } => 7,
        Refusal::Dead => 8,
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
        // A certificate was checked against the voter set when its proof
        // was kept: its votes are checked again.
        let votes = |p: &Proof, c: &Certificate| {
            c.signed_votes()
                .all(|v| v.verify(&p.instance, Scheme::ED25519))
        };
        if let Some(proof) = proof_from_wire(Instance::from_bytes(record.instance), record.proof)
            && proof.verify(Scheme::ED25519, |c| votes(&proof, c))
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

/// The incarnation the hello of `link` named: the lifetime of the worker
/// at its other end.
fn link_incarnation(link: &Link) -> Incarnation {
    link.incarnation().unwrap_or(0)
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
