//! The envelope: every frame that two runtimes, or a client and a worker,
//! exchange on a link.
//!
//! **Version 0, provisional.** This module is the only place that defines
//! these frames; docs/protocol.md (section 9) describes them. A written
//! specification with versioning and size limits will replace it.
//!
//! Every frame is one CBOR data item: a [`Frame`], in serde's externally
//! tagged form (`{"call": {...}}`). The side that opened the connection
//! sends [`Hello`] first, the other its own once it has admitted that one. The
//! kinds of frame share one connection:
//!
//! | Frame | Purpose |
//! |---|---|
//! | [`Frame::Hello`] | who the sender is: protocol version, service, package digest, listen address, credential, proof and detail |
//! | [`Frame::Join`] | a newcomer asks the member it contacted to let it into the group |
//! | [`Frame::Joining`] | the answer of a worker that is joining itself: wait on this link; what it and the workers it waits for depend on |
//! | [`Frame::Admitted`] | the member's yes to a [`Frame::Join`]: what the newcomer needs to start |
//! | [`Frame::Refused`] | the member's no to a hello or a join, with the reason; the link closes |
//! | [`Frame::Membership`] | one membership message (`noxerve-membership`), between workers of one service |
//! | [`Frame::Call`] | calls `interface.function`, here or, with a key, on the worker placement picks |
//! | [`Frame::Invoke`] | invokes a callable |
//! | [`Frame::Reply`] | the answer to a call or an invocation |
//! | [`Frame::Release`] | gives back references to a callable that the receiver lent |
//! | [`Frame::State`] | replicates declared state between workers of one service |
//! | [`Frame::Hold`] | runs a declared hold between workers of one service |
//! | [`Frame::Blob`] | pins, fetches and sends the blobs of a declared `blob` object between workers of one service |
//! | [`Frame::LocalHold`] | a local client asks about a hold the worker lends |
//! | [`Frame::LocalHoldReply`] | the answer to a [`Frame::LocalHold`] |
//! | [`Frame::LocalHoldEvent`] | news of a lent hold, for a client that watches it |
//! | [`Frame::RelayOpen`] | opens a relayed stream to a member the sender has no link to |
//! | [`Frame::RelayOpened`] | the next hop's yes to a [`Frame::RelayOpen`], with the first credit for the stream's bytes |
//! | [`Frame::RelayRefused`] | the next hop's no to a [`Frame::RelayOpen`], with the reason |
//! | [`Frame::RelayData`] | bytes of a relayed stream: the end-to-end session's ciphertext |
//! | [`Frame::RelayCredit`] | lets the receiver send more bytes of a relayed stream |
//! | [`Frame::RelayClose`] | ends a relayed stream |
//! | [`Frame::RelayHeld`] | the next hop holds a [`Frame::RelayOpen`] until its view holds both ends |
//!
//! Callables travel as [`Desc`]riptors, in a table next to the value, as in
//! a NoxDataType payload: inside the value a callable is its index in that
//! table. Each side of a connection keeps an **export table** (callables it
//! lent on this connection, by export id) and an **import table**
//! (callables it borrowed on it), as in CapTP.

use std::collections::BTreeMap;

use bytes::Bytes;
use noxerve_datatype::Value;
use noxerve_placement::WorkerId;
use serde::{Deserialize, Serialize};

mod hello;
mod invoke;
mod join;
mod pins;
mod record;
mod relay;

pub use hello::{Asks, Hello};
pub use invoke::{Invoke, Target};
pub use join::{
    Admitted, Join, Joining, MAX_JOIN_ADDRESSES, MAX_REPORTS, Report, Start, StartGone, WatchStart,
};
pub use pins::{
    KeyPin, Knows, NodeWorkers, ObjectPins, PinPlace, PinsMessage, RangePart, RangesAsked,
    RangesNamed, WorkersRange,
};
pub use record::{RegisterRecord, RegisterSeal};
pub use relay::{
    RelayClose, RelayCredit, RelayData, RelayHeld, RelayOpen, RelayOpened, RelayRefusal,
    RelayRefused,
};

/// The version this runtime speaks, sent in [`Hello`]. Peers of two
/// versions refuse each other before any other frame. The number is
/// [`ProtocolVersion::CURRENT`](noxerve_version::ProtocolVersion::CURRENT),
/// beside the other version numbers of NoXerve: raise it there, once per
/// release, with every change of a frame's fields, or of what an answer
/// lets its receiver do.
pub const VERSION: u32 = noxerve_version::ProtocolVersion::CURRENT.get();

/// Whether this runtime speaks envelope version `version`: today its own
/// only ([`ProtocolRange::SPOKEN`](noxerve_version::ProtocolRange::SPOKEN)).
pub fn speaks(version: u32) -> bool {
    noxerve_version::ProtocolRange::SPOKEN.contains(noxerve_version::ProtocolVersion::new(version))
}

/// The request name that lists a worker's functions.
pub const FUNCTIONS: &str = "functions";

/// The request name that lists the members of a worker's view, with the
/// node each runs on and its addresses.
pub const MEMBERS: &str = "members";

/// The request name that asks a worker for its service's description: what
/// it exports, with types and laws (protocol.md, section 9.9).
pub const DESCRIBE: &str = "describe";

/// The request name that closes one session the caller holds on the
/// worker, given as its only argument, `session:<n>`.
pub const DROP_SESSION: &str = "drop-session";

/// One frame.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Frame {
    /// The first frame each way.
    Hello(Hello),
    /// A newcomer asks to join the sender's group.
    Join(Join),
    /// The answer to a [`Join`] from a worker that is joining itself: the
    /// newcomer's answer follows on this link once the sender's own join
    /// ends. Sent again as the reports in it change.
    Joining(Joining),
    /// The answer to a [`Join`] that lets the newcomer in.
    Admitted(Admitted),
    /// The receiver refused the sender's hello or join. The sender closes
    /// the link after it.
    Refused(Refused),
    /// A worker in limbo asks a member to say when a start leaves its view.
    WatchStart(WatchStart),
    /// The answer to a [`WatchStart`]: that start left the sender's view.
    StartGone(StartGone),
    /// A membership message, accepted only between workers of the same
    /// service and package.
    Membership(noxerve_membership::Message),
    /// A call.
    Call(Call),
    /// An invocation of a callable.
    Invoke(Invoke),
    /// The answer to a [`Call`] or an [`Invoke`].
    Reply(Reply),
    /// The sender drops `count` references to the receiver's export.
    Release(Release),
    /// Replication of one declared state object.
    State(StateFrame),
    /// A message of one declared hold.
    Hold(HoldFrame),
    /// A worker that catches up asks which sets its objects are pinned to,
    /// or the answer.
    Pins(PinsMessage),
    /// A message of one declared `blob` object.
    Blob(BlobFrame),
    /// A local client's request about a hold the worker lends.
    LocalHold(LocalHold),
    /// The answer to a [`LocalHold`].
    LocalHoldReply(LocalHoldReply),
    /// News of a lent hold, for a client that watches it.
    LocalHoldEvent(LocalHoldEvent),
    /// Opens a relayed stream: the receiver passes it on towards `to`, or
    /// ends it if it is `to`.
    RelayOpen(RelayOpen),
    /// The stream is open from here to its end.
    RelayOpened(RelayOpened),
    /// The stream could not be opened.
    RelayRefused(RelayRefused),
    /// Bytes of a relayed stream.
    RelayData(RelayData),
    /// More bytes of a relayed stream that the receiver may send.
    RelayCredit(RelayCredit),
    /// Ends a relayed stream.
    RelayClose(RelayClose),
    /// A hop holds a [`RelayOpen`] until its view holds both ends.
    RelayHeld(RelayHeld),
    /// An attempt waits for the attempt that runs under a claim of the
    /// receiver's (protocol.md, section 9.11).
    EffectWait(EffectWait),
    /// No attempt runs under the claim on the sender any more.
    EffectDone(EffectDone),
    /// Asks the receiver to send `echoed` back on the same link: proof
    /// that the link carries frames both ways (protocol.md, section 9.2).
    Echo(Echo),
    /// The answer to an [`Echo`], with its id.
    Echoed(Echo),
    /// The sender opens no request on this link any more, and closes it
    /// once every request on it is answered (protocol.md, section 9.2).
    Drain(Drain),
}

/// A drain of a link; it carries nothing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Drain {}

/// An echo between two workers, and its answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct Echo {
    /// Chosen by the side that asks; the answer carries it back.
    pub id: u64,
}

/// A refusal, and why.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct Refused {
    /// The request's id, for the answer to a [`Join`]; 0 for a refused
    /// hello.
    #[serde(default)]
    pub id: u64,
    /// Why.
    pub reason: RefusedReason,
    /// A message for people.
    #[serde(default)]
    pub message: String,
    /// With the reason `superseded`, the newest incarnation of the sender
    /// of the hello that the receiver knows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incarnation: Option<noxerve_replication::Incarnation>,
}

/// Why a hello or a join was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RefusedReason {
    /// Every member would refuse: for the credential or detail, another
    /// service, package or version, or a list of members no frame carries.
    Denied,
    /// The receiver cannot tell the group: it is not in a group yet, or it
    /// has left.
    NotAnnounced,
    /// The receiver knows a later start of the sender's worker id.
    Superseded,
    /// Any other reason, and any reason this version does not know.
    #[serde(other)]
    Unknown,
}

impl std::fmt::Display for RefusedReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            RefusedReason::Denied => "denied",
            RefusedReason::NotAnnounced => "not announced",
            RefusedReason::Superseded => "superseded",
            RefusedReason::Unknown => "unknown",
        })
    }
}

/// A call of `interface.function`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct Call {
    /// Chosen by the caller, unique among its open requests on this
    /// connection; the reply carries it back.
    pub id: u64,
    /// `interface.function`, or [`FUNCTIONS`].
    pub function: String,
    /// The arguments, one value per parameter.
    #[serde(default)]
    pub args: Vec<Value>,
    /// The callables the arguments refer to.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub callables: Vec<Desc>,
    /// Route by placement: the receiver runs the call on the worker that
    /// placement ranks first for this key, forwarding it once if needed.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "opt_bytes")]
    pub key: Option<Vec<u8>>,
    /// How long the caller waits, in milliseconds. The receiver gives up
    /// after that, and passes what is left on when it forwards.
    pub deadline_ms: u64,
    /// A hint: the sender believes the call is safe to repeat. It never
    /// decides a retry: the receiver retries only a function whose own law
    /// (`read-only` or `idempotent`) allows it, whatever this says.
    #[serde(default, skip_serializing_if = "is_false")]
    pub idempotent: bool,
    /// Without a key: the sender lets the receiver run the call on any
    /// worker of its group, which the receiver chooses by load and
    /// forwards the call to once. Without it, a call without a key runs on
    /// the receiver.
    #[serde(default, skip_serializing_if = "is_false")]
    pub any: bool,
    /// The caller's credential (docs/protocol.md, section 14), presented
    /// with this call. With [`Call::credential_ref`], the receiver keeps it
    /// under that number for later calls on this connection.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "opt_bytes")]
    pub credential: Option<Vec<u8>>,
    /// The number of the caller's credential on this connection, from 1 to
    /// [`MAX_PRESENTED`](crate::credentials::MAX_PRESENTED): the one
    /// presented with this call, or without it, one presented earlier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_ref: Option<u64>,
    /// For a call that another worker of the receiver's group passes on:
    /// the peer ID of the caller that presented the credential to the
    /// group. The receiver ignores it from any other peer.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "opt_bytes")]
    pub caller_peer: Option<Vec<u8>>,
    /// The call's request id, 16 bytes: the same for every attempt of the
    /// call (protocol.md, section 9.3). The draws that route it are taken
    /// at it.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "opt_bytes")]
    pub request: Option<Vec<u8>>,
    /// Between workers of one group: where the call's tree began. The
    /// receiver ignores it from any other peer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<Root>,
    /// With [`Call::root`]: the mark of the root's start as the sender
    /// knows it. Every root of that start with a smaller number is closed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mark: Option<u64>,
}

/// Where a call tree began: one root call of one start of a worker.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct Root {
    /// The worker where the tree began.
    pub worker: WorkerId,
    /// That worker's incarnation.
    pub incarnation: u64,
    /// The root's number among that start's roots.
    pub number: u64,
}

/// The answer to a [`Call`] or an [`Invoke`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct Reply {
    /// The request's id.
    pub id: u64,
    /// The result, or why there is none.
    pub result: Result<Returned, Failure>,
}

/// A result.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct Returned {
    /// The value; `Null` for a function without a result.
    pub value: Value,
    /// The callables the value refers to.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub callables: Vec<Desc>,
}

/// How a callable travels: a descriptor in the table next to a value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", rename_all_fields = "kebab-case")]
pub enum Desc {
    /// A callable the sender lends: entry `export` of the sender's export
    /// table. Each time a sender sends an export, the receiver holds one
    /// more reference to it, which it gives back with [`Release`]. `owner`
    /// and `local-id` name the callable for people; they grant nothing.
    Lent {
        /// The sender's export id.
        export: u64,
        /// The worker that created the callable.
        owner: WorkerId,
        /// Its id there.
        local_id: u64,
    },
    /// A callable the receiver lent earlier: entry `export` of the
    /// receiver's own export table. Sending it back changes no count.
    Returned {
        /// The receiver's export id.
        export: u64,
    },
    /// A callable named by owner and local id, as kept in replicated state.
    /// Holders invoke it with [`Target::Named`] through a link to the owner,
    /// and no table counts it. Only workers of the group send it, since
    /// the local id carries the law the callable was made under.
    Named {
        /// The worker that created the callable.
        owner: WorkerId,
        /// Its id there.
        local_id: u64,
    },
}

/// A claim of an effect record (protocol.md, section 9.11): the worker
/// that runs an attempt, its incarnation, and the run's number on that
/// start.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct EffectClaim {
    /// The worker that runs the attempt.
    pub worker: u64,
    /// Its incarnation.
    pub incarnation: u64,
    /// The run's number on that start.
    pub run: u64,
}

/// An attempt of a call waits for the attempt that runs its effect key
/// under `claim`: the receiver, the claim's worker, answers with an
/// [`EffectDone`] once no attempt runs under the claim there, at once if
/// none does.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct EffectWait {
    /// The effect key's hash.
    #[serde(with = "plain_bytes")]
    pub key: Vec<u8>,
    /// The claim the record runs under.
    pub claim: EffectClaim,
}

/// No attempt runs under `claim` on the sender any more: the record of
/// `key` holds its outcome, or no longer runs under the claim.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct EffectDone {
    /// The effect key's hash.
    #[serde(with = "plain_bytes")]
    pub key: Vec<u8>,
    /// The claim.
    pub claim: EffectClaim,
}

/// Gives back references to an export.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct Release {
    /// The receiver's export id.
    pub export: u64,
    /// How many references: the number of times the sender received it.
    pub count: u32,
}

/// Replication of the declared state object `name`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct StateFrame {
    /// The object's name, `[state.<name>]`.
    pub name: String,
    /// The message.
    pub message: StateMessage,
}

/// The messages of the state kinds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", rename_all_fields = "kebab-case")]
pub enum StateMessage {
    /// `map`: entries to merge.
    MapDelta(Vec<MapEntry>),
    /// `map`: starts anti-entropy with the sender's digest.
    MapDigest(#[serde(with = "plain_bytes")] Vec<u8>),
    /// `map`: the entries the asker lacks, and the answerer's digest.
    MapRepair {
        /// Entries in the buckets that differ.
        delta: Vec<MapEntry>,
        /// The answerer's digest.
        #[serde(with = "plain_bytes")]
        digest: Vec<u8>,
    },
    /// `map`: from a worker that leaves and takes no more writes: "do you
    /// hold what I hold?" Answered with [`StateMessage::MapHeld`] or
    /// [`StateMessage::MapLeaving`].
    MapHandOver {
        /// Numbers the question, among all that the asker asks.
        id: u64,
    },
    /// `map`: the answerer stays, and this is the digest of its copy, with
    /// everything merged that came before the question on the link.
    MapHeld {
        /// The question's id.
        id: u64,
        /// The digest.
        #[serde(with = "plain_bytes")]
        digest: Vec<u8>,
    },
    /// `map`: the answerer leaves too.
    MapLeaving {
        /// The question's id.
        id: u64,
    },
    /// `map`: a read from a worker outside the key's replica set.
    MapGet {
        /// Matches the answer.
        id: u64,
        /// The key.
        #[serde(with = "plain_bytes")]
        key: Vec<u8>,
    },
    /// `map`: the answer to [`StateMessage::MapGet`].
    MapGot {
        /// The request's id.
        id: u64,
        /// The entry, tombstones included, if the replica has one.
        entry: Option<MapEntry>,
    },
    /// `map` watch: "serve my watch `id` of the keys that start with
    /// `prefix`; this is the digest of my copy of them". Opens a watch,
    /// resumes one on another replica, and repeated, keeps it served and
    /// repairs what was lost. Answered with [`StateMessage::WatchBatch`].
    WatchOpen {
        /// The watch, among the sender's watches.
        id: u64,
        /// The keys watched: those that start with it.
        #[serde(with = "plain_bytes")]
        prefix: Vec<u8>,
        /// The digest of the watcher's copy of those keys.
        #[serde(with = "plain_bytes")]
        digest: Vec<u8>,
    },
    /// `map` watch: entries for the watch `id`, tombstones included.
    WatchBatch {
        /// The watch.
        id: u64,
        /// The entries.
        entries: Vec<MapEntry>,
        /// Whether it answers a [`StateMessage::WatchOpen`]: once it is
        /// merged, the watcher holds everything the sender held of the
        /// keys watched when it answered.
        synced: bool,
    },
    /// `map` watch: "stop serving my watch `id`".
    WatchClose {
        /// The watch.
        id: u64,
    },
    /// `register`: a request from an operation to a replica.
    RegisterRequest {
        /// The register's key.
        #[serde(with = "plain_bytes")]
        key: Vec<u8>,
        /// The key's replica set as the sender knows it, sorted: a replica
        /// pinned to another set answers with its own.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        set: Vec<WorkerId>,
        /// The request.
        request: RegisterRequest,
    },
    /// `register`: a replica's reply.
    RegisterReply {
        /// The register's key.
        #[serde(with = "plain_bytes")]
        key: Vec<u8>,
        /// The reply.
        reply: RegisterReply,
    },
    /// `register`: requests of a worker that leaves, for many keys at once,
    /// each as a [`StateMessage::RegisterRequest`] carries it. Answered
    /// with [`StateMessage::RegisterReplies`].
    RegisterRequests(Vec<RegisterBatched>),
    /// `register`: the replies to the requests of one
    /// [`StateMessage::RegisterRequests`] that the replicas answered, in
    /// one or more frames.
    RegisterReplies(Vec<RegisterAnswered>),
    /// The epoch counter of a register key: a request to a replica.
    EpochRequest {
        /// The register's key.
        #[serde(with = "plain_bytes")]
        key: Vec<u8>,
        /// The request.
        request: EpochRequest,
        /// The set the operation asks, sorted: a replica that does not know
        /// the key's set names the losses of these workers alone, and
        /// takes it for nothing else.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        set: Vec<WorkerId>,
    },
    /// The epoch counter of a register key: a replica's reply.
    EpochReply {
        /// The register's key.
        #[serde(with = "plain_bytes")]
        key: Vec<u8>,
        /// The reply.
        reply: EpochReply,
    },
}

/// One request of a [`StateMessage::RegisterRequests`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct RegisterBatched {
    /// The register's key.
    #[serde(with = "plain_bytes")]
    pub key: Vec<u8>,
    /// The key's replica set as the sender knows it, sorted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub set: Vec<WorkerId>,
    /// The request.
    pub request: RegisterRequest,
}

/// One reply of a [`StateMessage::RegisterReplies`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct RegisterAnswered {
    /// The register's key.
    #[serde(with = "plain_bytes")]
    pub key: Vec<u8>,
    /// The reply.
    pub reply: RegisterReply,
}

/// An epoch: its number, the worker that made it and that worker's
/// incarnation (protocol.md, section 7.8).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct EpochValue {
    /// The number.
    pub number: u64,
    /// The worker that made it.
    pub maker: WorkerId,
    /// The maker's incarnation.
    pub incarnation: u64,
    /// The maker's operation, numbered within the incarnation. State stored
    /// before epochs named it reads as 0.
    #[serde(default)]
    pub op: u64,
}

/// A request to an epoch counter's replica.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", rename_all_fields = "kebab-case")]
pub enum EpochRequest {
    /// "What epoch do you hold, and what did you promise?"
    Query {
        /// The request.
        id: RegisterId,
    },
    /// The same, from a replica that lost its state and recovers in the
    /// incarnation `id.incarnation`.
    Recover {
        /// The request.
        id: RegisterId,
    },
    /// "Promise to store nothing below `ballot`."
    Prepare {
        /// The request.
        id: RegisterId,
        /// The ballot.
        ballot: EpochValue,
        /// The largest epoch number the operation had seen when it began to
        /// contend.
        since: u64,
        /// The rounds it has started, with this one.
        bids: u64,
    },
    /// "Hold `epoch` if it is larger than yours", under `ballot`.
    Store {
        /// The request.
        id: RegisterId,
        /// The epoch.
        epoch: EpochValue,
        /// The ballot.
        ballot: EpochValue,
    },
}

/// One recovery an epoch counter's replica recorded.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct Recovered {
    /// The replica's worker.
    pub worker: WorkerId,
    /// The latest incarnation it recovered in.
    pub incarnation: u64,
}

/// The claim of the round an epoch counter's replica promised last: its
/// operation goes before those that began later.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct EpochClaim {
    /// The prepare's `since`.
    pub since: u64,
    /// The prepare's `bids`.
    pub bids: u64,
}

/// What an epoch counter's replica answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", rename_all_fields = "kebab-case")]
pub enum EpochAnswer {
    /// The epoch it accepted last, the ballot it accepted it under, and
    /// the largest ballot it promised.
    Query {
        /// The epoch.
        epoch: EpochValue,
        /// Its ballot.
        accepted: EpochValue,
        /// The replica took the epoch from others when it recovered.
        #[serde(default, skip_serializing_if = "is_false")]
        adopted: bool,
        /// The promise.
        promised: EpochValue,
        /// What the round that `promised` belongs to claims, from its
        /// operation's second round on.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        claim: Option<EpochClaim>,
    },
    /// It promised; the epoch it accepted last, and its ballot.
    Promise {
        /// The epoch.
        epoch: EpochValue,
        /// Its ballot.
        accepted: EpochValue,
        /// The replica took the epoch from others when it recovered.
        #[serde(default, skip_serializing_if = "is_false")]
        adopted: bool,
    },
    /// It refuses: it promised `above`.
    Rejected {
        /// Its promise.
        above: EpochValue,
        /// The same for `above`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        claim: Option<EpochClaim>,
    },
    /// It accepted the epoch under the ballot.
    Stored {},
    /// It lost its state and has not recovered yet.
    Recovering {},
}

/// An epoch counter's replica's reply.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct EpochReply {
    /// The request.
    pub id: RegisterId,
    /// The replica's incarnation.
    pub incarnation: u64,
    /// The recoveries it recorded.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recovered: Vec<Recovered>,
    /// The answer.
    pub answer: EpochAnswer,
}

/// One `map` entry: key, tag (Lamport counter, writer and the writer's
/// incarnation) and value, or no value for a tombstone.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct MapEntry {
    /// The key.
    #[serde(with = "plain_bytes")]
    pub key: Vec<u8>,
    /// The tag's Lamport counter.
    pub counter: u64,
    /// The tag's writer.
    pub writer: WorkerId,
    /// The tag's incarnation: the writer's, when it wrote.
    pub incarnation: u64,
    /// The value, a [`Stored`] value in CBOR; `None` for a tombstone.
    #[serde(default, with = "opt_bytes")]
    pub value: Option<Vec<u8>>,
}

/// A register tag: stamp, then writer, the writer's incarnation and its
/// operation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct RegisterTag {
    /// The stamp's epoch.
    pub epoch: u64,
    /// The stamp's sequence.
    pub sequence: u64,
    /// The writer.
    pub writer: WorkerId,
    /// The writer's incarnation (protocol.md, section 2.5). Stored state
    /// of earlier versions names it `boot`.
    #[serde(alias = "boot")]
    pub incarnation: u64,
    /// The writer's operation, numbered within the incarnation.
    pub op: u64,
}

/// A register request id: the client's incarnation, the operation number and the
/// attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct RegisterId {
    /// The client's incarnation (protocol.md, section 2.5).
    pub incarnation: u64,
    /// The operation, numbered by its client within the incarnation.
    pub op: u64,
    /// Raised each time the operation is fenced and starts over.
    pub attempt: u32,
}

/// A request from a `register` operation to a replica.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", rename_all_fields = "kebab-case")]
pub enum RegisterRequest {
    /// "What tag and value do you hold?"
    Query {
        /// The request.
        id: RegisterId,
        /// The client's epoch.
        epoch: u64,
    },
    /// "What do you hold of the key, and in which set?" From a replica that
    /// lost its state and recovers in the incarnation `id.incarnation`: the
    /// replica asked records it, and answers whatever its set is.
    Recover {
        /// The request.
        id: RegisterId,
    },
    /// "Promise to store nothing older than `ballot`, and tell me what you
    /// hold": the first phase of a round of Paxos, for a compare-and-set.
    Prepare {
        /// The request.
        id: RegisterId,
        /// The client's epoch.
        epoch: u64,
        /// The ballot.
        ballot: RegisterTag,
    },
    /// "Hold this value unless you hold a newer one."
    Store {
        /// The request.
        id: RegisterId,
        /// The client's epoch.
        epoch: u64,
        /// The value's tag.
        tag: RegisterTag,
        /// The value (a [`Slot`] in CBOR); `None` writes back a register
        /// never written.
        #[serde(default, with = "opt_bytes")]
        value: Option<Vec<u8>>,
        /// The value's lineage: its origin, then the origins of the values
        /// it descends from, newest first.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        lineage: Vec<RegisterTag>,
    },
    /// "Promise `ballot` for moving the key to `to`, and tell me what you
    /// hold": the first phase of a growth, sent for the old set.
    Freeze {
        /// The request.
        id: RegisterId,
        /// The client's epoch.
        epoch: u64,
        /// The growth's ballot.
        ballot: RegisterTag,
        /// The set the key moves to, sorted.
        to: Vec<WorkerId>,
    },
    /// "Hold this value and move to `to`": the second phase of a growth,
    /// sent for the old set.
    Seal {
        /// The request.
        id: RegisterId,
        /// The client's epoch.
        epoch: u64,
        /// The growth's ballot.
        ballot: RegisterTag,
        /// The new set, sorted.
        to: Vec<WorkerId>,
        /// The value's tag, as it was stored.
        tag: RegisterTag,
        /// The value; `None` for a register never written.
        #[serde(default, with = "opt_bytes")]
        value: Option<Vec<u8>>,
        /// The value's lineage.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        lineage: Vec<RegisterTag>,
    },
    /// "The key's set is the one this request is sent for: hold this value
    /// in it." Only this moves a replica to another set.
    Install {
        /// The request.
        id: RegisterId,
        /// The client's epoch.
        epoch: u64,
        /// The value's tag.
        tag: RegisterTag,
        /// The value; `None` for a register never written.
        #[serde(default, with = "opt_bytes")]
        value: Option<Vec<u8>>,
        /// The value's lineage.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        lineage: Vec<RegisterTag>,
        /// The value was read from a replica of the set rather than sealed.
        #[serde(default, skip_serializing_if = "is_false")]
        adopted: bool,
        /// The set the new one grew from, sorted.
        from: Vec<WorkerId>,
    },
    /// "The round of `ballot` is over": a notice, not answered, that the
    /// replica keeps in memory only.
    Finished {
        /// The request of the operation that ran the round.
        id: RegisterId,
        /// The round's ballot.
        ballot: RegisterTag,
    },
}

/// What a register replica answers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", rename_all_fields = "kebab-case")]
pub enum RegisterAnswer {
    /// The tag and value the replica holds.
    Query {
        /// Its tag.
        tag: RegisterTag,
        /// Its value, if it was ever written.
        #[serde(default, with = "opt_bytes")]
        value: Option<Vec<u8>>,
        /// The value's lineage.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        lineage: Vec<RegisterTag>,
        /// The replica took the value from others when it recovered.
        #[serde(default, skip_serializing_if = "is_false")]
        adopted: bool,
        /// The largest ballot it promised; absent means none.
        #[serde(default, skip_serializing_if = "is_zero_tag")]
        promised: RegisterTag,
        /// The largest ballot it was told is over; absent means none.
        #[serde(default, skip_serializing_if = "is_zero_tag")]
        finished: RegisterTag,
    },
    /// All that the replica holds of the key: the answer to a recovery.
    Record {
        /// It recovers itself: it holds nothing yet, and names the set it
        /// learned.
        #[serde(default, skip_serializing_if = "is_false")]
        unresolved: bool,
        /// The record.
        record: Box<RegisterRecord>,
    },
    /// The replica promised the ballot; the tag and value it holds.
    Promise {
        /// Its tag.
        tag: RegisterTag,
        /// Its value, if it was ever written.
        #[serde(default, with = "opt_bytes")]
        value: Option<Vec<u8>>,
        /// The value's lineage.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        lineage: Vec<RegisterTag>,
        /// The replica took the value from others when it recovered.
        #[serde(default, skip_serializing_if = "is_false")]
        adopted: bool,
    },
    /// The replica refuses a prepare or a store: it holds or promised
    /// `above`.
    Rejected {
        /// The larger of its tag and its promise.
        above: RegisterTag,
    },
    /// The replica holds that tag or a newer one.
    Stored {},
    /// The request's epoch is older than the replica's.
    Fenced {
        /// The replica's epoch.
        epoch: u64,
    },
    /// The request names another replica set than the key's: the key's
    /// replicas are these.
    Pinned {
        /// The set, sorted.
        set: Vec<WorkerId>,
    },
    /// It lost its state and has not recovered yet.
    Recovering {},
    /// It promised a growth of the key to `to`, and refuses prepares and
    /// stores until the growth completes.
    Moving {
        /// The set, sorted.
        to: Vec<WorkerId>,
    },
    /// It sealed a growth of its set, the one the request names: its record.
    Sealed {
        /// The ballot the seal was stored under.
        ballot: RegisterTag,
        /// The largest ballot of a growth of the old set it promised.
        promised: RegisterTag,
        /// The set the growth moves the key to, sorted.
        to: Vec<WorkerId>,
        /// The value's tag.
        tag: RegisterTag,
        /// The value sealed.
        #[serde(default, with = "opt_bytes")]
        value: Option<Vec<u8>>,
        /// The value's lineage.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        lineage: Vec<RegisterTag>,
        /// The replica took the record from others when it recovered: it
        /// counts for nothing in the quorum that decides.
        #[serde(default, skip_serializing_if = "is_false")]
        adopted: bool,
    },
    /// A growth added it to the key's set while it caught up, and it has
    /// not had the install: it holds nothing of that set yet.
    Awaiting {},
}

/// A register replica's reply to a [`RegisterRequest`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct RegisterReply {
    /// The request.
    pub id: RegisterId,
    /// The replica's incarnation.
    pub incarnation: u64,
    /// The recoveries it recorded.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recovered: Vec<Recovered>,
    /// The set that the one it is pinned to grew from, sorted; absent for a
    /// first set.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub from: Vec<WorkerId>,
    /// The answer.
    pub answer: RegisterAnswer,
}

fn is_zero_tag(t: &RegisterTag) -> bool {
    *t == RegisterTag::default()
}

/// A message of the declared hold `name`, between workers of one service
/// (protocol.md, section 9.5).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct HoldFrame {
    /// The hold's name.
    pub name: String,
    /// The key of a per-key hold's instance; absent for a hold with one
    /// instance per scope.
    #[serde(default, with = "opt_bytes", skip_serializing_if = "Option::is_none")]
    pub key: Option<Vec<u8>>,
    /// The message.
    pub message: HoldMessage,
}

/// The messages of a hold.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", rename_all_fields = "kebab-case")]
pub enum HoldMessage {
    /// From a candidate to a voter.
    Request {
        /// The voter set the candidate uses, sorted.
        voters: Vec<WorkerId>,
        /// The request.
        request: HoldRequest,
    },
    /// From a voter to a candidate: the answer to a request, signed.
    Reply {
        /// The answer.
        reply: HoldReply,
        /// The voter's signature of it.
        seal: HoldSeal,
        /// The recoveries of voters this voter recorded.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        recovered: Vec<HoldRecovery>,
    },
    /// From a voter to a candidate: the request named a voter set other
    /// than the one this voter is pinned to.
    Voters {
        /// The set this voter is pinned to, a first set; empty from a voter
        /// not pinned yet that does not place the request's set.
        set: Vec<WorkerId>,
        /// The set the request named.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        asked: Vec<WorkerId>,
        /// The set this voter places with the request's set, from a voter
        /// not pinned yet that does not place the request's set.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        placed: Vec<WorkerId>,
    },
    /// From a candidate to a voter: its pre-votes of this round and older
    /// ones wait no more, and a yes to one names it no more
    /// (protocol.md, section 7.5).
    Withdraw {
        /// The round it withdraws as of.
        round: HoldRound,
    },
    /// Between candidates.
    Peer {
        /// The voter set the sender uses, sorted.
        voters: Vec<WorkerId>,
        /// The set it grew from, sorted; absent for the hold's first set. A
        /// receiver that knows no moves to a grown set asks for them.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        from: Vec<WorkerId>,
        /// The message.
        message: HoldPeer,
    },
    /// From the holder to every other member: it has the hold under
    /// `token`, whose epoch orders holders, with the certificate of its
    /// grant; or, with `holding` false, it stopped. A receiver that holds
    /// an older epoch stops.
    Holder {
        /// The holder's token: its epoch.
        token: HoldToken,
        /// Whether it has the hold.
        holding: bool,
        /// The certificate of the token's grant, while holding.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        certificate: Option<HoldCertificate>,
        /// The voter set that granted it, while holding: a quorum of more
        /// than one set may have signed it, as a vote names no set.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        voters: Option<Vec<WorkerId>>,
    },
    /// To every member: two votes by one voter for one epoch and two
    /// holders, which prove that the voter lied.
    Proof(HoldProof),
    /// From a mover to a voter: a step of a move of the voter set.
    Move(HoldMoveRequest),
    /// From a voter to a mover: the answer to a step of a move.
    MoveReply {
        /// The answer.
        reply: HoldMoveReply,
        /// The recoveries of voters this voter recorded.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        recovered: Vec<HoldRecovery>,
    },
    /// From a voter to a candidate: the request named a voter set that
    /// moved; these are the moves, oldest first, the last of which ends at
    /// the set this voter is pinned to.
    Moved(Vec<HoldMoveCertificate>),
    /// From a voter that lost its state to a voter of a set the hold was on:
    /// "give me your state, and record that I recover in the incarnation of
    /// this link".
    Recover {
        /// The voter set it reads, sorted.
        voters: Vec<WorkerId>,
    },
    /// The answer to [`HoldMessage::Recover`], once the recovery is
    /// recorded.
    Recovery(HoldRecoveryAnswer),
}

/// A voter's recovery, as another voter recorded it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct HoldRecovery {
    /// The voter that recovered.
    pub worker: WorkerId,
    /// The incarnation it recovered in: answers of its earlier
    /// incarnations count for nothing.
    pub incarnation: u64,
}

/// A voter's state, as it answers a recovery read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct HoldRecoveryAnswer {
    /// The set that the request named.
    pub asked: Vec<WorkerId>,
    /// Whether the voter lost its state and recovers itself. The rest then
    /// says nothing.
    #[serde(default, skip_serializing_if = "is_false")]
    pub lost: bool,
    /// Its newest epoch.
    pub highest: HoldToken,
    /// The holder it granted it to, if it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holder: Option<HoldHolder>,
    /// Whether that holder released it.
    pub released: bool,
    /// The open tenures it keeps, newest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub open: Vec<HoldTenure>,
    /// The newest state version it knows.
    pub version: u64,
    /// What it keeps of moves.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moving: Option<HoldMoveState>,
    /// The voter set it is pinned to, or awaits the moves to, sorted;
    /// empty if none.
    pub voters: Vec<WorkerId>,
    /// If it awaits the moves to `voters`: the set that one grew from,
    /// sorted. Absent otherwise.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub awaits: Vec<WorkerId>,
    /// The recoveries it recorded, this one included.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recovered: Vec<HoldRecovery>,
}

/// The ballot of a move of a hold's voter set.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct HoldBallot {
    /// The mover's attempt.
    pub round: u64,
    /// The mover.
    pub mover: WorkerId,
}

/// An epoch and the lifetime it was granted to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct HoldTenure {
    /// The epoch.
    pub token: HoldToken,
    /// The lifetime.
    pub holder: HoldHolder,
}

/// One voter's seal of a move: what it says of its epochs, signed with the
/// move (protocol.md, section 9.5).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct HoldMoveSeal {
    /// The voter's 32-byte Ed25519 public key.
    #[serde(with = "plain_bytes")]
    pub key: Vec<u8>,
    /// The trust epoch; 0 for now.
    #[serde(default)]
    pub trust: u64,
    /// The voter's newest epoch.
    pub highest: HoldToken,
    /// The holder it granted that epoch to, if it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holder: Option<HoldHolder>,
    /// Whether that holder released it.
    #[serde(default, skip_serializing_if = "is_false")]
    pub released: bool,
    /// The open tenures it keeps, newest first: epochs that may be held,
    /// which it did not grant.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub open: Vec<HoldTenure>,
    /// The 64-byte signature.
    #[serde(with = "plain_bytes")]
    pub signature: Vec<u8>,
}

/// The seals of a quorum of a voter set for one move.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct HoldMoveCertificate {
    /// The ballot it was sealed under.
    pub ballot: HoldBallot,
    /// The old set, sorted.
    pub from: Vec<WorkerId>,
    /// The new set, sorted.
    pub to: Vec<WorkerId>,
    /// The seals.
    pub seals: Vec<HoldMoveSeal>,
}

/// A move a voter sealed: its ballot and new set.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct HoldSealedMove {
    /// The ballot.
    pub ballot: HoldBallot,
    /// The new set, sorted.
    pub to: Vec<WorkerId>,
}

/// A step of a move, from a mover to a voter.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", rename_all_fields = "kebab-case")]
pub enum HoldMoveRequest {
    /// "Can you vote?", to a voter of the new set.
    Look {
        /// The set that moves, sorted.
        from: Vec<WorkerId>,
    },
    /// "Promise this ballot for a move of `from`."
    Freeze {
        /// The ballot.
        ballot: HoldBallot,
        /// The set that moves, sorted.
        from: Vec<WorkerId>,
    },
    /// "Seal the move of `from` to `to` under this ballot."
    Seal {
        /// The ballot.
        ballot: HoldBallot,
        /// The set that moves, sorted.
        from: Vec<WorkerId>,
        /// The set it moves to, sorted.
        to: Vec<WorkerId>,
    },
    /// "Take these moves."
    Install {
        /// The moves, oldest first.
        chain: Vec<HoldMoveCertificate>,
    },
}

/// A voter's answer to a step of a move.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", rename_all_fields = "kebab-case")]
pub enum HoldMoveReply {
    /// The voter can vote.
    Ready,
    /// The voter promised the ballot.
    Promised {
        /// The ballot.
        ballot: HoldBallot,
        /// The move it sealed, if any.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sealed: Option<HoldSealedMove>,
        /// The moves that brought the hold to its set.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        moves: Vec<HoldMoveCertificate>,
    },
    /// The voter sealed the move.
    Sealed {
        /// The ballot.
        ballot: HoldBallot,
        /// Its seal.
        seal: HoldMoveSeal,
    },
    /// The voter installed the moves, or had.
    Installed,
    /// The voter promised a larger ballot.
    Refused {
        /// That ballot.
        promised: HoldBallot,
    },
    /// The voter's set moved already: the moves.
    Moved {
        /// The moves, oldest first.
        chain: Vec<HoldMoveCertificate>,
    },
}

/// What a voter keeps of moves of its set, as stored.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct HoldMoveState {
    /// The largest ballot of a move of its set it promised.
    #[serde(default)]
    pub promised: HoldBallot,
    /// The move it sealed, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sealed: Option<HoldSealedMove>,
    /// The moves that brought the hold to its set.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub moves: Vec<HoldMoveCertificate>,
}

/// A holder's lifetime: its worker and incarnation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct HoldHolder {
    /// The worker.
    pub worker: WorkerId,
    /// Its incarnation (protocol.md, section 2.5).
    pub incarnation: u64,
}

/// A voter's signature of a statement (protocol.md, section 7.5).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct HoldSeal {
    /// The voter's 32-byte Ed25519 public key.
    #[serde(with = "plain_bytes")]
    pub key: Vec<u8>,
    /// The trust epoch the statement was made under; 0 for now.
    #[serde(default)]
    pub trust: u64,
    /// The voter's incarnation, which a vote signs (protocol.md, section
    /// 7.5).
    #[serde(default)]
    pub incarnation: u64,
    /// The 64-byte signature.
    #[serde(with = "plain_bytes")]
    pub signature: Vec<u8>,
}

/// The votes of a quorum of a hold's voters for one epoch and one holder:
/// the proof that the epoch was granted, and to whom.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct HoldCertificate {
    /// The epoch.
    pub token: HoldToken,
    /// The holder it was granted to.
    pub holder: HoldHolder,
    /// The voters' signatures of the vote.
    pub votes: Vec<HoldSeal>,
    /// The moves of the voter set, oldest first, from a set a fence may
    /// have pinned to the one whose voters signed the votes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub moves: Vec<HoldMoveCertificate>,
}

/// One signed vote: a voter granted `token` to `holder`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct HoldVote {
    /// The epoch.
    pub token: HoldToken,
    /// The holder.
    pub holder: HoldHolder,
    /// The voter's signature.
    pub seal: HoldSeal,
}

/// Two votes by one key for one epoch and two holders.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct HoldProof {
    /// One vote.
    pub first: HoldVote,
    /// The other.
    pub second: HoldVote,
    /// A certificate that counts `first`, where the votes are of two
    /// incarnations of the voter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub certificate: Option<HoldCertificate>,
}

/// The epoch of a hold, as a stamp: a grant's is `(epoch, 0)`; a voter's
/// stored newest epoch may carry a sequence, and the next grant takes the
/// next epoch all the same.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct HoldToken {
    /// The stamp's epoch.
    pub epoch: u64,
    /// The stamp's sequence.
    pub sequence: u64,
}

/// A candidate's round: its incarnation and a counter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct HoldRound {
    /// The candidate's incarnation (protocol.md, section 2.5).
    pub incarnation: u64,
    /// The round's number within the incarnation.
    pub seq: u64,
}

/// A request from a candidate to a voter (protocol.md, section 7.5).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", rename_all_fields = "kebab-case")]
pub enum HoldRequest {
    /// "Would you grant me the hold now?"
    PreVote {
        /// Matches the reply.
        round: HoldRound,
        /// The candidate's state version.
        version: u64,
        /// The candidate only asks for the voter's key: the pre-vote waits
        /// nowhere. Absent when false.
        #[serde(default, skip_serializing_if = "is_false")]
        probe: bool,
    },
    /// "Grant me the hold under this token."
    Grant {
        /// Matches the reply.
        round: HoldRound,
        /// The new token.
        token: HoldToken,
        /// The candidate's state version.
        version: u64,
    },
    /// "Is my token still your newest, and mine?"
    Confirm {
        /// Matches the reply.
        round: HoldRound,
        /// The holder's token.
        token: HoldToken,
        /// The holder's state version.
        version: u64,
        /// The certificate of the token, for a voter that asked to see it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        certificate: Option<HoldCertificate>,
    },
    /// "I have stopped; drop my hold", and with a successor, "grant the
    /// next epoch to that lifetime".
    Release {
        /// Matches the reply.
        round: HoldRound,
        /// The holder's token.
        token: HoldToken,
        /// The lifetime the hold is handed to.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        successor: Option<HoldHolder>,
        /// The holder's state version.
        version: u64,
        /// The sender makes way and waits for the hold still: the voter
        /// names it. Left out when false.
        #[serde(default, skip_serializing_if = "is_false")]
        waits: bool,
    },
}

/// A voter's reply (protocol.md, section 7.5).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", rename_all_fields = "kebab-case")]
pub enum HoldReply {
    /// The answer to a pre-vote.
    PreVote {
        /// The request's round.
        round: HoldRound,
        /// Why the voter would not grant now; absent if it would.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        refusal: Option<HoldRefusal>,
        /// The newest token the voter has granted.
        highest: HoldToken,
    },
    /// The grant was given, or the confirm answered, or the handover
    /// taken: a vote for `holder` in epoch `token`.
    Granted {
        /// The request's round.
        round: HoldRound,
        /// The token accepted.
        token: HoldToken,
        /// The lifetime it is granted to.
        holder: HoldHolder,
    },
    /// Yes to a confirm, by its certificate, from a voter that gives no
    /// vote for the token.
    Confirmed {
        /// The request's round.
        round: HoldRound,
        /// The token.
        token: HoldToken,
        /// The lifetime that holds it: the sender's of the request.
        holder: HoldHolder,
    },
    /// The release was applied.
    Released {
        /// The request's round.
        round: HoldRound,
    },
    /// The request was refused.
    Refused {
        /// The request's round.
        round: HoldRound,
        /// Why.
        refusal: HoldRefusal,
        /// The newest token the voter has granted.
        highest: HoldToken,
    },
}

/// Why a voter said no.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", rename_all_fields = "kebab-case")]
pub enum HoldRefusal {
    /// The voter keeps no durable state it can vouch for.
    Recovering,
    /// The candidate's state version is behind the voter's.
    Behind {
        /// The voter's version.
        version: u64,
    },
    /// Another member has the hold, and its lifetime is not over.
    Held {
        /// That holder.
        holder: WorkerId,
    },
    /// The token is not newer than the newest the voter has granted.
    Stale,
    /// The token is no longer the voter's newest, or is another member's.
    Superseded,
    /// The voter sees no path from the successor of a handover: it took
    /// the release and votes for no successor.
    NoPath,
    /// The voter named a better-ranked member, and grants only that one
    /// while it names it.
    Named {
        /// The member named.
        holder: WorkerId,
    },
    /// The voter takes the asker's lifetime for over, by membership's
    /// verdict on it.
    Dead,
    /// The voter promised a move of its voter set: it grants, confirms
    /// and releases nothing for this set any more.
    Moving,
    /// The voter did not grant the token, and cannot tell whether a quorum
    /// did: it asks for the certificate.
    Unproven,
}

/// A message between candidates.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", rename_all_fields = "kebab-case")]
pub enum HoldPeer {
    /// "I am back, at this rank and state version, in this lifetime; a
    /// voter named you as holder of `token`."
    Back {
        /// The sender's rank.
        rank: u32,
        /// The sender's state version.
        version: u64,
        /// The sender's incarnation.
        incarnation: u64,
        /// The newest epoch that a voter which named the receiver as
        /// holder keeps for it.
        token: HoldToken,
        /// The sender's program waits for the hold: a holder that ranks
        /// later gives way. Left out when false: the program made one
        /// attempt, and a holder keeps the hold.
        #[serde(default, skip_serializing_if = "is_false")]
        claims: bool,
    },
    /// "The hold is yours under `token`, by this certificate"; without one,
    /// "ask now" with `failed`, and "no handover comes" without it.
    TakeOver {
        /// The epoch after the one the sender held.
        token: HoldToken,
        /// The certificate of the epoch's grant to the receiver.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        certificate: Option<HoldCertificate>,
        /// The sender's state version; the receiver holds only at this
        /// version or a newer one.
        version: u64,
        /// It answers the receiver's `back`.
        #[serde(default, skip_serializing_if = "is_false")]
        back: bool,
        /// Without a certificate, the handover did not gather a quorum and
        /// the receiver asks. Left out when false, as in a take-over that
        /// only tells that no handover comes.
        #[serde(default, skip_serializing_if = "is_false")]
        failed: bool,
    },
    /// "My release of `token` found no way to `voter`, which keeps it for
    /// me": to a member that claimed the sender's hold.
    Unreleased {
        /// The epoch released.
        token: HoldToken,
        /// The voter that no way took the release to.
        voter: u64,
    },
}

/// A message of the declared `blob` object `name`, between workers of one
/// service (protocol.md, section 9.5).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct BlobFrame {
    /// The object's name, `[state.<name>]`.
    pub name: String,
    /// The message.
    pub message: BlobMessage,
}

/// The number of a pin (protocol.md, section 9.5): which pin of a worker for
/// one holder a message is about.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct PinNumber {
    /// The incarnation of the worker that pins.
    pub incarnation: u64,
    /// Rises with every pin of the incarnation.
    pub count: u64,
}

impl From<PinNumber> for noxerve_replication::blob::PinNumber {
    fn from(n: PinNumber) -> Self {
        Self {
            incarnation: n.incarnation,
            count: n.count,
        }
    }
}

impl From<noxerve_replication::blob::PinNumber> for PinNumber {
    fn from(n: noxerve_replication::blob::PinNumber) -> Self {
        Self {
            incarnation: n.incarnation,
            count: n.count,
        }
    }
}

/// The messages of a `blob` object (protocol.md, sections 7.7 and 9.5).
/// Hashes and blob ids are 32-byte byte strings.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", rename_all_fields = "kebab-case")]
pub enum BlobMessage {
    /// From a holder to a replica: "keep this blob for me". Answered with
    /// [`BlobMessage::Pinned`].
    Pin {
        /// The blob id.
        #[serde(with = "plain_bytes")]
        blob: Vec<u8>,
        /// The blob's manifest, if the sender has it and it is small.
        #[serde(default, with = "opt_bytes", skip_serializing_if = "Option::is_none")]
        manifest: Option<Vec<u8>>,
        /// Whoever references the blob.
        #[serde(with = "plain_bytes")]
        holder: Vec<u8>,
        /// The pin's number.
        number: PinNumber,
        /// The members to pull the blob from.
        sources: Vec<WorkerId>,
    },
    /// From a holder to a replica: "I no longer need this blob". Ends the
    /// pin with this number and those before it. Answered with
    /// [`BlobMessage::Unpinned`], or with [`BlobMessage::Pinned`] if another
    /// pin of the holder stays.
    Unpin {
        /// The blob id.
        #[serde(with = "plain_bytes")]
        blob: Vec<u8>,
        /// The holder.
        #[serde(with = "plain_bytes")]
        holder: Vec<u8>,
        /// The number of the pin that ends.
        number: PinNumber,
    },
    /// The replica pins the blob for the holder.
    Pinned {
        /// The blob id.
        #[serde(with = "plain_bytes")]
        blob: Vec<u8>,
        /// The holder.
        #[serde(with = "plain_bytes")]
        holder: Vec<u8>,
        /// The number of the pin it keeps.
        number: PinNumber,
    },
    /// The replica does not pin the blob for the holder.
    Unpinned {
        /// The blob id.
        #[serde(with = "plain_bytes")]
        blob: Vec<u8>,
        /// The holder.
        #[serde(with = "plain_bytes")]
        holder: Vec<u8>,
        /// The number of the [`BlobMessage::Unpin`] it answers.
        number: PinNumber,
    },
    /// "Send me the item stored under this hash": a manifest under its
    /// blob id, or a chunk under its own hash. Answered with
    /// [`BlobMessage::Item`] pieces or [`BlobMessage::Missing`], which
    /// carry `request` back.
    Get {
        /// The hash.
        #[serde(with = "plain_bytes")]
        hash: Vec<u8>,
        /// The asker's number for the request, at least 1.
        request: u64,
    },
    /// One piece of an item: bytes `offset .. offset + data.len()` of the
    /// `size` bytes stored under `hash`.
    Item {
        /// The hash.
        #[serde(with = "plain_bytes")]
        hash: Vec<u8>,
        /// The number of the `get` it answers.
        request: u64,
        /// Where the piece starts.
        offset: u64,
        /// The whole item's size.
        size: u64,
        /// The piece's bytes.
        #[serde(with = "plain_bytes")]
        data: Vec<u8>,
    },
    /// "I do not have this item, or cannot send it now; these members may
    /// have it": the sources and pinners of the blobs that use it on the
    /// answering worker.
    Missing {
        /// The hash.
        #[serde(with = "plain_bytes")]
        hash: Vec<u8>,
        /// The number of the `get` it answers; 0 if it answers a `pin`.
        request: u64,
        /// Where the item may still be found.
        sources: Vec<WorkerId>,
    },
}

/// A local client's request about the hold `name`, which the receiving
/// worker lends to the clients on its node (protocol.md, section 9.5.1).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct LocalHold {
    /// Chosen by the client, unique among its open requests on this
    /// connection; the reply carries it back.
    pub id: u64,
    /// The hold's name.
    pub name: String,
    /// What the client asks.
    pub op: LocalHoldOp,
}

/// What a local client asks about a lent hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", rename_all_fields = "kebab-case")]
pub enum LocalHoldOp {
    /// "Take the hold for me": the worker contends until it holds the
    /// hold for this client, or the client sends `release`, or its
    /// connection closes.
    Acquire,
    /// "Try once to have the hold for me": one attempt, to which no holder
    /// gives way.
    Try,
    /// "Do I still hold it?"
    Held,
    /// "Do I still hold it? Ask a majority of the voters."
    Confirm,
    /// "I have stopped acting; release it."
    Release,
    /// "I have stopped acting; hand it over to the worker the runtime
    /// library places next for it, or release it if none is known."
    Handover,
    /// "Who holds it?"
    Holder,
    /// "Send me its news on this connection."
    Watch,
    /// "Which voters' keys does a certificate of it need?"
    Voters,
}

/// The answer to a [`LocalHold`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct LocalHoldReply {
    /// The request's id.
    pub id: u64,
    /// The answer, or why there is none.
    pub result: Result<LocalHoldAnswer, Failure>,
}

/// What a worker answers about a lent hold.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", rename_all_fields = "kebab-case")]
pub enum LocalHoldAnswer {
    /// The client has the hold under `token`, which `certificate` shows
    /// was granted.
    Held {
        /// The epoch.
        token: HoldToken,
        /// The certificate of the epoch's grant.
        certificate: HoldCertificate,
    },
    /// The client does not have the hold.
    NotHeld,
    /// The voters name a worker ranked before this one, which wants the
    /// hold: this worker's one attempt for a `try` is over.
    GivesWay,
    /// The voters refused the attempt; the most telling reason.
    Refused(HoldRefusal),
    /// Done.
    Done,
    /// The holder the worker knows of, if any.
    Holder(Option<LocalHolder>),
    /// What a sink pins to check the hold's certificates.
    Voters {
        /// The instance's bytes, which every vote signs (protocol.md,
        /// section 7.5).
        #[serde(with = "plain_bytes")]
        instance: Vec<u8>,
        /// The voters' public keys.
        keys: Vec<HoldKey>,
    },
}

/// A 32-byte Ed25519 public key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct HoldKey(#[serde(with = "plain_bytes")] pub Vec<u8>);

/// A holder of a hold, as a worker knows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct LocalHolder {
    /// The worker that holds it.
    pub worker: WorkerId,
    /// Its token.
    pub token: HoldToken,
    /// Whether it holds it for the client that asked.
    #[serde(default)]
    pub yours: bool,
}

/// News of a lent hold, sent to a client that asked to watch it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct LocalHoldEvent {
    /// The id of the client's `watch` request.
    pub id: u64,
    /// The hold's name.
    pub name: String,
    /// What happened.
    pub event: LocalHoldNews,
}

/// What happened to a lent hold.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", rename_all_fields = "kebab-case")]
pub enum LocalHoldNews {
    /// The client that watches now has the hold under the token, which the
    /// certificate shows was granted.
    Held {
        /// The epoch.
        token: HoldToken,
        /// The certificate of its grant.
        certificate: HoldCertificate,
    },
    /// The client that watches no longer has the hold it held under the
    /// token.
    Lost(HoldToken),
    /// A worker, or another client through this worker, has the hold
    /// under the token.
    Holder {
        /// The worker.
        worker: WorkerId,
        /// The token.
        token: HoldToken,
    },
}

/// A value as replicated state keeps it: the NoxDataType data and the
/// callables it refers to, by name.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct Stored {
    /// The CBOR encoding of the value.
    #[serde(with = "plain_bytes")]
    pub data: Vec<u8>,
    /// The callables, as [`Desc::Named`] would name them: (owner, local id).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub callables: Vec<(WorkerId, u64)>,
}

/// What a register holds: a value, or nothing after a removal.
pub type Slot = Option<Stored>;

/// Why a call failed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[error("{kind}: {message}")]
pub struct Failure {
    /// What kind of failure.
    pub kind: FailureKind,
    /// A message for people.
    pub message: String,
    /// Whether the outcome is settled, so that every copy of the call, sent
    /// anywhere, answers alike and NoXerve sends none again, whatever the
    /// kind. It is set for an unknown outcome, a run cut short under its
    /// claim, and for a copy whose root is closed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub settled: bool,
    /// What this process knows of the failure beyond its kind, which no
    /// frame carries yet: a call it refused, or the chain of a cycle.
    #[serde(skip)]
    pub(crate) local: Option<Local>,
}

/// The start of the message of a refusal of a change in a call whose law
/// is `read-only`. Until the wire has a kind for refusals, such a refusal
/// travels as `invalid`, which is never sent again, with this message.
pub(crate) const READ_ONLY: &str = "read-only: ";

/// What a [`Failure`] says beyond its kind, inside the process it arose
/// in. On the wire a refusal is `unavailable`, and a cycle and a refusal
/// of a change in a call that reads are `invalid`, with the same message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Local {
    /// The worker refused to start the call, which never ran, for this
    /// reason.
    Refused(String),
    /// The call would come back to a function still waiting on its chain:
    /// the chain's functions, the first one called first.
    Cycle(Vec<String>),
    /// The host refused a change in a call whose law reads, with this
    /// message, which starts with [`READ_ONLY`].
    ReadOnly(String),
}

/// The kinds of [`Failure`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FailureKind {
    /// The function, callable or worker does not exist.
    NotFound,
    /// The worker cannot answer right now.
    Unavailable,
    /// The caller may not call it.
    Denied,
    /// The arguments do not fit the function, or the request is malformed.
    Invalid,
    /// The deadline passed.
    Timeout,
    /// The worker trapped or failed while running the call, or the
    /// function returned an error of the platform.
    Failed,
}

impl std::fmt::Display for FailureKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            FailureKind::NotFound => "not found",
            FailureKind::Unavailable => "unavailable",
            FailureKind::Denied => "denied",
            FailureKind::Invalid => "invalid",
            FailureKind::Timeout => "timeout",
            FailureKind::Failed => "failed",
        })
    }
}

impl Failure {
    /// A failure of `kind`.
    pub fn new(kind: FailureKind, message: impl Into<String>) -> Self {
        Failure {
            kind,
            message: message.into(),
            settled: false,
            local: None,
        }
    }

    /// A worker's refusal to start a call, for the reason `why`. The call
    /// never ran, so another worker may run it if the callee's law allows.
    pub(crate) fn refused(why: impl std::fmt::Display) -> Self {
        let why = why.to_string();
        Failure {
            kind: FailureKind::Unavailable,
            message: format!("refused: {why}"),
            settled: false,
            local: Some(Local::Refused(why)),
        }
    }

    /// The host's refusal of a change in a call whose law is `read-only`,
    /// for the reason `why`. Every run of the call would be refused alike,
    /// so it is definite and never sent again. It is `read-only` at level 2,
    /// and `invalid` with a message that starts with [`READ_ONLY`] at level
    /// 1 and on the wire.
    pub(crate) fn read_only(why: impl std::fmt::Display) -> Self {
        Failure::read_only_message(format!("{READ_ONLY}{why}"))
    }

    /// [`Failure::read_only`], from its whole `message`.
    pub(crate) fn read_only_message(message: String) -> Self {
        Failure {
            kind: FailureKind::Invalid,
            message: message.clone(),
            settled: false,
            local: Some(Local::ReadOnly(message)),
        }
    }

    /// This failure, settled, since every copy of the call answers it.
    pub(crate) fn settled(mut self) -> Self {
        self.settled = true;
        self
    }

    /// The refusal of a call that would come back along `path`.
    pub(crate) fn cycle(path: Vec<String>) -> Self {
        Failure {
            kind: FailureKind::Invalid,
            message: format!("cycle: {}", path.join(" -> ")),
            settled: false,
            local: Some(Local::Cycle(path)),
        }
    }

    /// Whether another worker may succeed where this one failed. A settled
    /// outcome answers the same anywhere, so it is never sent again.
    pub fn is_retryable(&self) -> bool {
        !self.settled && matches!(self.kind, FailureKind::Unavailable | FailureKind::Timeout)
    }
}

/// Encodes a frame.
pub fn encode(frame: &Frame) -> Result<Bytes, Failure> {
    // Where the depth check reads the stack of a hot path.
    #[cfg(test)]
    crate::depth::encoded();
    let mut out = Vec::new();
    ciborium::into_writer(frame, &mut out)
        .map_err(|e| Failure::new(FailureKind::Invalid, format!("cannot encode: {e}")))?;
    Ok(out.into())
}

/// Decodes a frame.
pub fn decode(frame: &[u8]) -> Result<Frame, Failure> {
    ciborium::from_reader(frame)
        .map_err(|e| Failure::new(FailureKind::Invalid, format!("malformed frame: {e}")))
}

/// Encodes a value for replicated state.
pub(crate) fn to_cbor<T: Serialize>(value: &T) -> Vec<u8> {
    let mut out = Vec::new();
    ciborium::into_writer(value, &mut out).expect("writing to a Vec cannot fail");
    out
}

/// Decodes a value of replicated state.
pub(crate) fn from_cbor<T: for<'de> Deserialize<'de>>(bytes: &[u8]) -> Result<T, Failure> {
    ciborium::from_reader(bytes)
        .map_err(|e| Failure::new(FailureKind::Invalid, format!("malformed state: {e}")))
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// The membership metadata key of the service id.
pub(crate) const META_SERVICE: &str = "service";
/// The membership metadata key of the package digest.
pub(crate) const META_DIGEST: &str = "digest";
/// The membership metadata key of the addresses a worker advertises
/// besides its member address, separated by spaces.
pub(crate) const META_ADDRS: &str = "addrs";
/// The prefix of the membership metadata keys that hold a worker's detail.
pub(crate) const META_DETAIL: &str = "detail.";
/// The member metadata key of the node a worker runs on, as its host names
/// it.
pub(crate) const META_NODE: &str = "node";
/// The member metadata key of a worker's health.
pub(crate) const META_HEALTH: &str = "health";
/// The prefix of the membership metadata keys that hold the voter set a
/// worker is pinned to, per hold: `hold.<name>`, worker ids separated by
/// spaces.
pub(crate) const META_HOLD: &str = "hold.";

/// The membership metadata key of a worker's incarnation, in decimal.
pub(crate) const META_START: &str = "start";
/// The membership metadata key of a worker's peer ID, in its text form.
pub(crate) const META_PEER: &str = "peer";
/// The membership metadata key of the members that hold a direct link to
/// a worker, at most three, by worker id in decimal, separated by spaces:
/// the relays others try first when they cannot link to it.
pub(crate) const META_VIA: &str = "via";
/// The membership metadata key a worker sets to `1` when it dialled every
/// direct link it holds: it accepted none, so only the members it dialled,
/// which its `via` lists as many as fit, can reach it.
pub(crate) const META_VIA_DIALLED: &str = "via-dialled";

/// A metadata map for membership: the service, the package digest, the
/// other addresses and the detail.
pub(crate) fn member_meta(
    service: &str,
    digest: &str,
    addrs: &[String],
    detail: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let mut meta = BTreeMap::from([
        (META_SERVICE.to_string(), service.to_string()),
        (META_DIGEST.to_string(), digest.to_string()),
    ]);
    if !addrs.is_empty() {
        meta.insert(META_ADDRS.to_string(), addrs.join(" "));
    }
    for (k, v) in detail {
        meta.insert(format!("{META_DETAIL}{k}"), v.clone());
    }
    meta
}

/// `Vec<u8>` as a CBOR byte string.
pub(crate) mod plain_bytes {
    use serde::de::{Deserializer, Error, SeqAccess, Visitor};
    use serde::ser::Serializer;

    pub fn serialize<S: Serializer>(bytes: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_bytes(bytes)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        d.deserialize_byte_buf(BytesVisitor)
    }

    pub(super) struct BytesVisitor;

    impl<'de> Visitor<'de> for BytesVisitor {
        type Value = Vec<u8>;

        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("a byte string")
        }

        fn visit_bytes<E: Error>(self, v: &[u8]) -> Result<Vec<u8>, E> {
            Ok(v.to_vec())
        }

        fn visit_byte_buf<E: Error>(self, v: Vec<u8>) -> Result<Vec<u8>, E> {
            Ok(v)
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Vec<u8>, A::Error> {
            let mut out = Vec::new();
            while let Some(b) = seq.next_element::<u8>()? {
                out.push(b);
            }
            Ok(out)
        }
    }
}

/// `Option<Vec<u8>>` as null or a CBOR byte string.
pub(crate) mod opt_bytes {
    use serde::de::{Deserializer, Error, Visitor};
    use serde::ser::Serializer;

    pub fn serialize<S: Serializer>(bytes: &Option<Vec<u8>>, s: S) -> Result<S::Ok, S::Error> {
        match bytes {
            Some(b) => s.serialize_bytes(b),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Vec<u8>>, D::Error> {
        d.deserialize_option(OptVisitor)
    }

    struct OptVisitor;

    impl<'de> Visitor<'de> for OptVisitor {
        type Value = Option<Vec<u8>>;

        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("null or a byte string")
        }

        fn visit_none<E: Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_unit<E: Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
            d.deserialize_byte_buf(super::plain_bytes::BytesVisitor)
                .map(Some)
        }
    }
}

#[cfg(test)]
mod tests;
