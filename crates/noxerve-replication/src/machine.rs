//! The quorum replicas, the hold and the blob store as [`Machine`]s: one
//! input per call of their methods that change them, the outputs of each
//! in order.
//!
//! A replica whose decision changes its durable state says so in its
//! output: the driver stores the state first, feeds it back as
//! [`VoterInput::Stored`] (a voter) or keeps it (a register or epoch
//! replica), and only then sends the reply. A reply whose state could not
//! be stored is never sent.

use std::collections::BTreeSet;

use noxerve_machine::Machine;
use noxerve_placement::WorkerId;

use crate::blob::{BlobId, BlobMessage, BlobOutput, BlobStore, Hash, Manifest, Storage};
use crate::epoch::{EpochDurable, EpochReplica, EpochReply, EpochRequest};
use crate::hold::{
    Certificate, HoldCandidate, HoldReply, HoldRequest, HoldVoter, Holder, Output, PeerMessage,
    RoundId, SignedReply, Verdict, VoterDurable, VoterKey, Wish,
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
        /// The link it came on.
        link: u64,
        /// The request.
        request: HoldRequest,
        /// It carries a valid certificate ([`HoldRequest::proves`]).
        proven: bool,
    },
    /// A state the voter asked to store is on stable storage:
    /// [`HoldVoter::stored`].
    Stored(VoterDurable),
    /// Membership's verdict on lifetime `incarnation` of a member:
    /// [`HoldVoter::verdict_on`].
    Verdict(WorkerId, Incarnation, Verdict),
    /// A member's link names the incarnation it runs:
    /// [`HoldVoter::lifetime`].
    Lifetime(WorkerId, Incarnation),
    /// Candidate `from` withdrew what waits of its rounds up to `round`:
    /// [`HoldVoter::withdraw`].
    Withdraw {
        /// The candidate, as its link proved.
        from: WorkerId,
        /// Its round when it withdrew.
        round: RoundId,
    },
    /// The link with this id to this member closed:
    /// [`HoldVoter::link_closed`].
    LinkClosed(WorkerId, u64),
}

/// What a hold voter gives: a reply to a candidate, with the state to
/// store before it leaves. After any input, pre-votes that waited may be
/// answered: [`HoldVoter::due`], each of them.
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
            VoterInput::Request {
                from,
                link,
                request,
                proven,
            } => {
                let vote = self.vote(from, &request, proven);
                self.take_pre_vote(from, link, &request, &vote.reply);
                out.push(VoterOutput {
                    to: from,
                    reply: vote.reply,
                    store: vote.store,
                });
            }
            VoterInput::Stored(durable) => self.stored(durable),
            VoterInput::Verdict(member, incarnation, verdict) => {
                self.verdict_on(member, incarnation, verdict)
            }
            VoterInput::Lifetime(member, incarnation) => self.lifetime(member, incarnation),
            VoterInput::Withdraw { from, round } => self.withdraw(from, round),
            VoterInput::LinkClosed(from, link) => self.link_closed(from, link),
        }
        while let Some((to, reply)) = self.due() {
            out.push(VoterOutput {
                to,
                reply,
                store: None,
            });
        }
    }
}

/// One input to a hold candidate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CandidateInput {
    /// The member may want the hold now: [`HoldCandidate::resume`].
    Resume,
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
    /// Membership suspected this worker: [`HoldCandidate::suspected`].
    Suspected,
    /// The program confirms it still holds: [`HoldCandidate::confirm`].
    Confirm,
    /// Release the hold: [`HoldCandidate::release`].
    Release,
    /// Hand the hold over: [`HoldCandidate::hand_over`].
    HandOver(Holder),
    /// These voters are out of reach:
    /// [`HoldCandidate::voters_out_of_reach`].
    VotersOutOfReach(BTreeSet<WorkerId>),
    /// These members, in membership's view, are out of reach:
    /// [`HoldCandidate::members_apart`].
    MembersApart(BTreeSet<WorkerId>),
    /// The link to this voter closed: [`HoldCandidate::link_closed`].
    LinkClosed(WorkerId),
    /// This voter is back: [`HoldCandidate::voter_back`].
    VoterBack(WorkerId),
    /// Membership's heartbeat: [`HoldCandidate::heartbeat`].
    Heartbeat,
    /// The request of this round did not reach this voter:
    /// [`HoldCandidate::unreachable`].
    Unreachable(WorkerId, RoundId),
    /// Release a hold kept from an earlier lifetime:
    /// [`HoldCandidate::release_kept`].
    ReleaseKept,
    /// Stop taking part: [`HoldCandidate::abandon`].
    Abandon,
    /// Stop counting the answers signed by this key: [`HoldCandidate::evict`].
    Evict(VoterKey),
    /// This candidate's rank among the candidates: [`HoldCandidate::set_rank`].
    SetRank(u32),
    /// Tell a member named holder this candidate's new rank, as it now
    /// ranks before it: [`HoldCandidate::tell_rank`].
    TellRank(WorkerId),
    /// The version of the state this candidate has:
    /// [`HoldCandidate::set_version`].
    SetVersion(u64),
    /// How much this candidate wants the hold: [`HoldCandidate::set_wish`].
    SetWish(Wish),
}

impl Machine for HoldCandidate {
    type Input = CandidateInput;
    type Output = Output;

    fn step(&mut self, input: CandidateInput, out: &mut Vec<Output>) {
        out.extend(match input {
            CandidateInput::Resume => self.resume(),
            CandidateInput::Probe => self.probe(),
            CandidateInput::Reply(from, signed) => self.handle(from, signed),
            CandidateInput::Peer(from, message) => self.handle_peer(from, message),
            CandidateInput::Observe(token) => self.observe(token),
            CandidateInput::ObserveCertified(certificate) => self.observe_certified(&certificate),
            CandidateInput::Suspected => self.suspected(),
            CandidateInput::Confirm => self.confirm(),
            CandidateInput::Release => self.release(),
            CandidateInput::HandOver(successor) => self.hand_over(successor),
            CandidateInput::VotersOutOfReach(gone) => self.voters_out_of_reach(gone),
            CandidateInput::MembersApart(apart) => self.members_apart(apart),
            CandidateInput::LinkClosed(voter) => self.link_closed(voter),
            CandidateInput::VoterBack(voter) => self.voter_back(voter),
            CandidateInput::Heartbeat => self.heartbeat(),
            CandidateInput::Unreachable(voter, round) => self.unreachable(voter, round),
            CandidateInput::ReleaseKept => self.release_kept(),
            CandidateInput::Abandon => self.abandon(),
            CandidateInput::Evict(key) => self.evict(key),
            CandidateInput::SetRank(rank) => self.set_rank(rank),
            CandidateInput::TellRank(holder) => self.tell_rank(holder),
            CandidateInput::SetVersion(version) => {
                self.set_version(version);
                Vec::new()
            }
            CandidateInput::SetWish(wish) => {
                self.set_wish(wish);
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
        // A notice is not answered, and changes nothing durable.
        let Some(reply) = self.handle(input.from, &input.set, input.request) else {
            return;
        };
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

/// One input to a blob store: one call of a [`BlobStore`] method that
/// changes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BlobInput {
    /// A tick of the pacer: [`BlobStore::tick`].
    Tick,
    /// Bring the wants up to date and ask for items: [`BlobStore::poll`].
    Poll,
    /// A message from peer `from`: [`BlobStore::handle`].
    Receive(WorkerId, BlobMessage),
    /// A source cannot be reached: [`BlobStore::unreachable`].
    Unreachable(WorkerId),
    /// The view changed: [`BlobStore::view_changed`].
    ViewChanged,
    /// Store chunks and pin them: [`BlobStore::put_chunks`].
    Put {
        /// The blob's manifest.
        manifest: Manifest,
        /// Its chunks.
        chunks: Vec<Vec<u8>>,
        /// The holder of the pin.
        holder: Vec<u8>,
        /// The blob's other replicas.
        sources: Vec<WorkerId>,
    },
    /// Pin a blob: [`BlobStore::pin`].
    Pin {
        /// The blob.
        blob: BlobId,
        /// Its manifest, if known.
        manifest: Option<Manifest>,
        /// The holder of the pin.
        holder: Vec<u8>,
        /// The blob's other replicas.
        sources: Vec<WorkerId>,
    },
    /// Unpin a blob: [`BlobStore::unpin`].
    Unpin(BlobId, Vec<u8>),
    /// More sources of a blob: [`BlobStore::add_sources`].
    AddSources(BlobId, Vec<WorkerId>),
    /// A piece of a peer's answer to a request came:
    /// [`BlobStore::touch`].
    Touch(WorkerId, Hash, u64),
    /// A stored item turned out lost or corrupt: [`BlobStore::lost`].
    Lost(Hash),
    /// Collect what no pin keeps: [`BlobStore::collect`].
    Collect,
}

/// What a blob store gives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BlobStoreOutput {
    /// A message to send, or an event.
    Out(BlobOutput),
    /// A call failed, with this error, as text.
    Refused(String),
    /// The answer of an unpin: whether the holder had pinned it.
    Unpinned(bool),
    /// Blobs collected: their items are gone.
    Collected(Vec<BlobId>),
}

impl<S: Storage> Machine for BlobStore<S> {
    type Input = BlobInput;
    type Output = BlobStoreOutput;

    fn step(&mut self, input: BlobInput, out: &mut Vec<BlobStoreOutput>) {
        let outs = match input {
            BlobInput::Tick => self.tick(),
            BlobInput::Poll => self.poll(),
            BlobInput::Receive(from, message) => self.handle(from, message),
            BlobInput::Unreachable(source) => self.unreachable(source),
            BlobInput::ViewChanged => self.view_changed(),
            BlobInput::Put {
                manifest,
                chunks,
                holder,
                sources,
            } => {
                if let Err(e) = self.put_chunks(&manifest, chunks, &holder, &sources) {
                    out.push(BlobStoreOutput::Refused(e.to_string()));
                }
                Vec::new()
            }
            BlobInput::Pin {
                blob,
                manifest,
                holder,
                sources,
            } => {
                if let Err(e) = self.pin(blob, manifest, &holder, &sources) {
                    out.push(BlobStoreOutput::Refused(e.to_string()));
                }
                Vec::new()
            }
            BlobInput::Unpin(blob, holder) => {
                out.push(BlobStoreOutput::Unpinned(self.unpin(blob, &holder)));
                Vec::new()
            }
            BlobInput::AddSources(blob, sources) => {
                self.add_sources(blob, &sources);
                Vec::new()
            }
            BlobInput::Touch(from, hash, request) => {
                self.touch(from, &hash, request);
                Vec::new()
            }
            BlobInput::Lost(hash) => {
                self.lost(&hash);
                Vec::new()
            }
            BlobInput::Collect => {
                out.push(BlobStoreOutput::Collected(self.collect()));
                Vec::new()
            }
        };
        out.extend(outs.into_iter().map(BlobStoreOutput::Out));
    }
}
