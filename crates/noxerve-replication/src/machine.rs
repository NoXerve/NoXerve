//! The quorum replicas and the hold as [`Machine`]s: one input per call of
//! their methods that change them, the outputs of each in order.
//!
//! A replica whose decision changes its durable state says so in its
//! output: the driver stores the state first, feeds it back as
//! [`VoterInput::Stored`] (a voter) or keeps it (a register or epoch
//! replica), and only then sends the reply. A reply whose state could not
//! be stored is never sent.

use std::collections::BTreeSet;

use noxerve_machine::Machine;
use noxerve_placement::WorkerId;

use crate::epoch::{EpochDurable, EpochReplica, EpochReply, EpochRequest};
use crate::hold::{
    Certificate, HoldCandidate, HoldReply, HoldRequest, HoldVoter, Holder, Output, PeerMessage,
    SignedReply, Verdict, VoterDurable, VoterKey,
};
use crate::register::{RegisterDurable, RegisterReplica, Reply, Request};
use crate::{Incarnation, Stamp};

/// One input to a hold voter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VoterInput {
    /// A request from candidate `from`: [`HoldVoter::vote`].
    Request {
        /// The candidate, as its link proved.
        from: WorkerId,
        /// The request.
        request: HoldRequest,
    },
    /// A state the voter asked to store is on stable storage:
    /// [`HoldVoter::stored`].
    Stored(VoterDurable),
    /// Membership's verdict on a member's current lifetime:
    /// [`HoldVoter::verdict`].
    Verdict(WorkerId, Verdict),
    /// A member's link names the incarnation it runs:
    /// [`HoldVoter::lifetime`].
    Lifetime(WorkerId, Incarnation),
}

/// What a hold voter gives: a reply to a candidate, with the state to
/// store before it leaves.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VoterOutput {
    /// The candidate to answer.
    pub to: WorkerId,
    /// The reply, to send once `store` is stored.
    pub reply: HoldReply,
    /// The state to store first, if the decision changes it.
    pub store: Option<VoterDurable>,
}

impl Machine for HoldVoter {
    type Input = VoterInput;
    type Output = VoterOutput;

    fn step(&mut self, input: VoterInput, out: &mut Vec<VoterOutput>) {
        match input {
            VoterInput::Request { from, request } => {
                let vote = self.vote(from, &request);
                out.push(VoterOutput {
                    to: from,
                    reply: vote.reply,
                    store: vote.store,
                });
            }
            VoterInput::Stored(durable) => self.stored(durable),
            VoterInput::Verdict(member, verdict) => self.verdict(member, verdict),
            VoterInput::Lifetime(member, incarnation) => self.lifetime(member, incarnation),
        }
    }
}

/// One input to a hold candidate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CandidateInput {
    /// One round of the candidate's loop: [`HoldCandidate::tick`].
    Tick,
    /// Ask the voters again now: [`HoldCandidate::probe`].
    Probe,
    /// A signed reply from voter `from`: [`HoldCandidate::handle`].
    Reply(WorkerId, SignedReply),
    /// A message from another candidate: [`HoldCandidate::handle_peer`].
    Peer(WorkerId, PeerMessage),
    /// A sink or a peer showed this epoch: [`HoldCandidate::observe`].
    Observe(Stamp),
    /// A certificate of a newer epoch: [`HoldCandidate::observe_certified`].
    ObserveCertified(Certificate),
    /// Membership suspects this worker: [`HoldCandidate::suspected`].
    Suspected,
    /// The program confirms it still holds: [`HoldCandidate::confirm`].
    Confirm,
    /// Release the hold: [`HoldCandidate::release`].
    Release,
    /// Hand the hold over: [`HoldCandidate::hand_over`].
    HandOver(Holder),
    /// These voters left the view: [`HoldCandidate::voters_gone`].
    VotersGone(BTreeSet<WorkerId>),
    /// Release a hold kept from an earlier lifetime:
    /// [`HoldCandidate::release_kept`].
    ReleaseKept,
    /// Stop taking part: [`HoldCandidate::abandon`].
    Abandon,
    /// Stop counting the answers signed by this key: [`HoldCandidate::evict`].
    Evict(VoterKey),
    /// This candidate's rank among the candidates: [`HoldCandidate::set_rank`].
    SetRank(u32),
    /// The version of the state this candidate has:
    /// [`HoldCandidate::set_version`].
    SetVersion(u64),
    /// Whether this candidate contends: [`HoldCandidate::set_contending`].
    SetContending(bool),
}

impl Machine for HoldCandidate {
    type Input = CandidateInput;
    type Output = Output;

    fn step(&mut self, input: CandidateInput, out: &mut Vec<Output>) {
        out.extend(match input {
            CandidateInput::Tick => self.tick(),
            CandidateInput::Probe => self.probe(),
            CandidateInput::Reply(from, signed) => self.handle(from, signed),
            CandidateInput::Peer(from, message) => self.handle_peer(from, message),
            CandidateInput::Observe(token) => self.observe(token),
            CandidateInput::ObserveCertified(certificate) => self.observe_certified(&certificate),
            CandidateInput::Suspected => self.suspected(),
            CandidateInput::Confirm => self.confirm(),
            CandidateInput::Release => self.release(),
            CandidateInput::HandOver(successor) => self.hand_over(successor),
            CandidateInput::VotersGone(gone) => self.voters_gone(&gone),
            CandidateInput::ReleaseKept => self.release_kept(),
            CandidateInput::Abandon => self.abandon(),
            CandidateInput::Evict(key) => {
                self.evict(key);
                Vec::new()
            }
            CandidateInput::SetRank(rank) => {
                self.set_rank(rank);
                Vec::new()
            }
            CandidateInput::SetVersion(version) => {
                self.set_version(version);
                Vec::new()
            }
            CandidateInput::SetContending(contends) => {
                self.set_contending(contends);
                Vec::new()
            }
        });
    }
}

/// A request to a quorum replica, and the reply it gives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplicaInput<Q> {
    /// The client, as its link proved.
    pub from: WorkerId,
    /// The replica set the client sent the request for (sorted; empty to
    /// claim none). Epoch replicas take no set.
    pub set: Vec<WorkerId>,
    /// The request.
    pub request: Q,
}

/// A replica's reply, with the durable state to store before it leaves.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplicaOutput<R, D> {
    /// The client to answer.
    pub to: WorkerId,
    /// The reply, to send once `store` is stored.
    pub reply: R,
    /// The new durable state, if the request changed it.
    pub store: Option<D>,
}

impl<V: Clone + PartialEq> Machine for RegisterReplica<V> {
    type Input = ReplicaInput<Request<V>>;
    type Output = ReplicaOutput<Reply<V>, RegisterDurable<V>>;

    fn step(&mut self, input: Self::Input, out: &mut Vec<Self::Output>) {
        let before = self.durable().clone();
        let reply = self.handle(input.from, &input.set, input.request);
        let store = (self.durable() != &before).then(|| self.durable().clone());
        out.push(ReplicaOutput {
            to: input.from,
            reply,
            store,
        });
    }
}

impl Machine for EpochReplica {
    type Input = ReplicaInput<EpochRequest>;
    type Output = ReplicaOutput<EpochReply, EpochDurable>;

    fn step(&mut self, input: Self::Input, out: &mut Vec<Self::Output>) {
        let before = self.durable().clone();
        let reply = self.handle(input.from, input.request);
        let store = (self.durable() != &before).then(|| self.durable().clone());
        out.push(ReplicaOutput {
            to: input.from,
            reply,
            store,
        });
    }
}
