//! The envelope: every frame that two runtimes, or a client and a worker,
//! exchange on a link.
//!
//! **Version 0, provisional.** This module is the only place that defines
//! these frames; docs/protocol.md (section 9) describes them. A written
//! specification with versioning and size limits will replace it.
//!
//! Every frame is one CBOR data item: a [`Frame`], in serde's externally
//! tagged form (`{"call": {...}}`). Each side sends [`Hello`] first. The
//! kinds of frame share one connection:
//!
//! | Frame | Purpose |
//! |---|---|
//! | [`Frame::Hello`] | who the sender is: protocol version, service, package digest, listen address, credential and detail |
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

pub use record::{RegisterRecord, RegisterSeal};

mod record;

/// The version this runtime speaks, sent in [`Hello`]. Peers of two
/// versions refuse each other before any other frame: raise it with every
/// change of a frame's fields, or of what an answer lets its receiver do.
pub const VERSION: u32 = 4;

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
    /// An attempt waits for the attempt that runs under a claim of the
    /// receiver's (protocol.md, section 9.11).
    EffectWait(EffectWait),
    /// No attempt runs under the claim on the sender any more.
    EffectDone(EffectDone),
}

/// Who the sender is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct Hello {
    /// The envelope version, [`VERSION`].
    pub version: u32,
    /// The service the sending worker runs; `None` for a client.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service: Option<String>,
    /// The digest of the sending worker's package (hex).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
    /// The sending worker's listen address, its member address.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listen: Option<String>,
    /// The sending worker's incarnation: names this start of its process
    /// (protocol.md, section 2.5). Absent for a client.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incarnation: Option<u64>,
    /// What the sender presents for admission, such as a token. Its meaning
    /// is up to the programs on both sides; the protocol only carries it.
    /// Links are encrypted and authenticated, so it travels to the peer
    /// that proved its peer ID and to no one else.
    #[serde(default, skip_serializing_if = "Vec::is_empty", with = "plain_bytes")]
    pub credential: Vec<u8>,
    /// Facts about the sender for people and programs, such as a name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub detail: BTreeMap<String, String>,
}

/// A newcomer's request to join the receiver's group. The receiver has
/// already admitted the newcomer's [`Hello`]; it answers with
/// [`Frame::Admitted`] or [`Frame::Refused`], or first with
/// [`Frame::Joining`] if it is joining a group itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct Join {
    /// Matches the answer.
    pub id: u64,
}

/// The most addresses a worker may join through, and so the most starts a
/// [`Report`] names (protocol.md, section 9.7).
pub const MAX_JOIN_ADDRESSES: usize = 64;

/// The most reports a [`Joining`] frame carries, and the most a newcomer
/// keeps from one link (protocol.md, section 9.7).
pub const MAX_REPORTS: usize = 256;

/// One start of a worker: its id and the incarnation of that start.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct Start {
    /// The worker.
    pub worker: WorkerId,
    /// Its incarnation.
    pub incarnation: u64,
}

/// What one start of a worker that is joining says of its join: which
/// starts it waits for. Of two reports of one start, the one with the
/// larger number holds.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct Report {
    /// The start the report is of.
    pub of: Start,
    /// Grows with every change of the report.
    pub number: u64,
    /// Whether it starts a group when no admission can reach it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub founds: bool,
    /// The starts that can still admit it, all of them joining themselves;
    /// `None` while anyone else can.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on: Option<Vec<Start>>,
}

/// The answer to a [`Join`] of a worker that is joining itself.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct Joining {
    /// The request's id.
    pub id: u64,
    /// The sender's own report and those of the starts it depends on, as
    /// far as they changed since it last sent them on this link.
    pub reports: Vec<Report>,
}

/// What a newcomer needs to start: the answer to a [`Join`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct Admitted {
    /// The request's id.
    pub id: u64,
    /// The newcomer's worker id, as the group knows it.
    pub worker: WorkerId,
    /// The epoch of the member's view.
    pub epoch: u64,
    /// The workers in the member's view.
    pub members: Vec<WorkerId>,
    /// The group's placement seed, from which every member derives the
    /// same placement salt.
    #[serde(with = "plain_bytes")]
    pub seed: Vec<u8>,
    /// If the member has heard of the newcomer's worker id before this
    /// start, the newest start it knows of; 0 if it knows none. A newcomer
    /// without state then lost what it had.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub earlier: Option<noxerve_replication::Incarnation>,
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
    /// The receiver's admission decision refused the credential or detail,
    /// or the sender runs another service or package.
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

/// An invocation of a callable.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct Invoke {
    /// As in [`Call::id`].
    pub id: u64,
    /// Which callable.
    pub target: Target,
    /// The argument.
    pub args: Value,
    /// The callables the argument refers to.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub callables: Vec<Desc>,
    /// As in [`Call::deadline_ms`].
    pub deadline_ms: u64,
}

/// The callable an [`Invoke`] names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Target {
    /// An entry of the receiver's export table on this connection.
    Export(u64),
    /// One of the receiving worker's own callables, by its local id, as
    /// named in replicated state. Only workers of the same service may
    /// invoke by name.
    Named(u64),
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
    /// Holders invoke it with [`Target::Named`] through a link to the owner;
    /// no table counts it.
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
    /// The epoch counter of a register key: a request to a replica.
    EpochRequest {
        /// The register's key.
        #[serde(with = "plain_bytes")]
        key: Vec<u8>,
        /// The request.
        request: EpochRequest,
    },
    /// The epoch counter of a register key: a replica's reply.
    EpochReply {
        /// The register's key.
        #[serde(with = "plain_bytes")]
        key: Vec<u8>,
        /// The reply.
        reply: EpochReply,
    },
    /// `register`: from a worker that joins without state, or lost it,
    /// "which keys of this object are pinned, and to which sets?"
    RegisterKeys {
        /// Matches the answer.
        id: u64,
        /// The asker's incarnation, if it lost the state it had before this
        /// start.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lost: Option<u64>,
    },
    /// `register`: the answer to [`StateMessage::RegisterKeys`].
    RegisterKeysAnswer {
        /// The request's id.
        id: u64,
        /// Every key of the object the answerer holds a pin for, with the
        /// set.
        pins: Vec<KeyPin>,
        /// The answerer's universe: every worker it has seen, sorted.
        universe: Vec<WorkerId>,
        /// The answerer's view, sorted: the asker asks these too.
        view: Vec<WorkerId>,
        /// Whether the answer is complete: false while the answerer lost
        /// its state and has not caught up, and while another worker that
        /// asked it has neither entered its view nor gone.
        complete: bool,
        /// Whether the answerer lost its state and has not caught up.
        #[serde(default, skip_serializing_if = "is_false")]
        lost: bool,
        /// The workers it knows to have lost their state, each with the
        /// incarnation it started again in, itself included: what they
        /// answered before counts for nothing.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        losses: Vec<Recovered>,
    },
}

/// A register key and the replica set it is pinned to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct KeyPin {
    /// The key.
    #[serde(with = "plain_bytes")]
    pub key: Vec<u8>,
    /// The set, sorted.
    pub set: Vec<WorkerId>,
    /// The set that one grew from, sorted; absent for a first set
    /// (protocol.md, section 9.5).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub from: Vec<WorkerId>,
    /// The set that a growth of the set seals, sorted; absent if this
    /// replica sealed none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sealed: Vec<WorkerId>,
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
    /// than the one this voter is pinned to, which is this one.
    Voters(Vec<WorkerId>),
    /// Between candidates.
    Peer {
        /// The voter set the sender uses, sorted.
        voters: Vec<WorkerId>,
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
    },
    /// To every member: two votes by one voter for one epoch and two
    /// holders, which prove that the voter lied.
    Proof(HoldProof),
    /// From a worker that starts without state and catches up: "which
    /// voter set do you use?"
    PinQuery {
        /// Matches the answer.
        id: u64,
        /// As in [`StateMessage::RegisterKeys`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lost: Option<u64>,
    },
    /// The answer to [`HoldMessage::PinQuery`].
    PinAnswer {
        /// The query's id.
        id: u64,
        /// The voter set the sender's voter is pinned to, or else the one
        /// its candidate uses, if another worker named that one, sorted;
        /// empty if it knows none.
        voters: Vec<WorkerId>,
        /// The set it grew from, sorted; empty for the hold's first set, or
        /// if the sender does not know.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        grew_from: Vec<WorkerId>,
        /// Whether the sender's voter is pinned to it.
        pinned: bool,
        /// As in [`StateMessage::RegisterKeysAnswer`].
        universe: Vec<WorkerId>,
        /// As in [`StateMessage::RegisterKeysAnswer`].
        view: Vec<WorkerId>,
        /// As in [`StateMessage::RegisterKeysAnswer`].
        complete: bool,
        /// As in [`StateMessage::RegisterKeysAnswer`].
        #[serde(default, skip_serializing_if = "is_false")]
        lost: bool,
        /// As in [`StateMessage::RegisterKeysAnswer`].
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        losses: Vec<Recovered>,
    },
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
    /// The newest epoch it granted.
    pub highest: HoldToken,
    /// The holder it granted it to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holder: Option<HoldHolder>,
    /// Whether that holder released it.
    pub released: bool,
    /// The newest state version it knows.
    pub version: u64,
    /// What it keeps of moves.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moving: Option<HoldMoveState>,
    /// The voter set it is pinned to, sorted; empty if none.
    pub voters: Vec<WorkerId>,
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

/// One voter's seal of a move: its newest epoch and the holder it keeps
/// it for, signed with the move (protocol.md, section 9.5).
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
    /// The holder it keeps that epoch for, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holder: Option<HoldHolder>,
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
        /// Its newest epoch.
        highest: HoldToken,
        /// The holder it keeps that epoch for, if any.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        holder: Option<HoldHolder>,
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
    /// The voter promised a move of its voter set: it grants, confirms
    /// and releases nothing for this set any more.
    Moving,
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
    },
    /// "The hold is yours under `token`, by this certificate"; without one,
    /// "ask now".
    TakeOver {
        /// The epoch handed over, or the newest the sender knows.
        token: HoldToken,
        /// The certificate of the epoch's grant to the receiver.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        certificate: Option<HoldCertificate>,
        /// The sender's state version; the receiver holds only at this
        /// version or a newer one.
        version: u64,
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
    /// [`BlobMessage::Item`] pieces or [`BlobMessage::Missing`].
    Get {
        /// The hash.
        #[serde(with = "plain_bytes")]
        hash: Vec<u8>,
        /// How long the asker waits for the first piece, in milliseconds.
        deadline_ms: u64,
    },
    /// One piece of an item: bytes `offset .. offset + data.len()` of the
    /// `size` bytes stored under `hash`.
    Item {
        /// The hash.
        #[serde(with = "plain_bytes")]
        hash: Vec<u8>,
        /// Where the piece starts.
        offset: u64,
        /// The whole item's size.
        size: u64,
        /// The piece's bytes.
        #[serde(with = "plain_bytes")]
        data: Vec<u8>,
    },
    /// "I do not have this item, or cannot send it now."
    Missing(#[serde(with = "plain_bytes")] Vec<u8>),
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
    /// "Try once to have the hold for me": one attempt.
    Try,
    /// "Do I still hold it?"
    Held,
    /// "Do I still hold it? Ask a majority of the voters."
    Confirm,
    /// "I have stopped acting; release it."
    Release,
    /// "I have stopped acting; hand it over to worker `to`."
    Handover {
        /// The worker of the same service that takes the hold.
        to: WorkerId,
    },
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
        }
    }

    /// Whether another worker may succeed where this one failed.
    pub fn is_retryable(&self) -> bool {
        matches!(self.kind, FailureKind::Unavailable | FailureKind::Timeout)
    }
}

/// Encodes a frame.
pub fn encode(frame: &Frame) -> Result<Bytes, Failure> {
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

/// Opens a relayed stream between two members that have no link of their
/// own. Sent by the member that opens it, and by each relay to the next
/// hop. Relays read these routing fields only; the stream's bytes are an
/// end-to-end TLS session that they cannot read or change.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct RelayOpen {
    /// Chosen by the sender, unique among the streams it opened on this
    /// connection.
    pub stream: u64,
    /// The peer ID of the member the stream ends at (32 bytes).
    #[serde(with = "plain_bytes")]
    pub to: Vec<u8>,
    /// The peer ID of the member that opened the stream (32 bytes). The end
    /// checks it against the peer ID the session proves.
    #[serde(with = "plain_bytes")]
    pub from: Vec<u8>,
    /// How many more relays the stream may pass through. A relay refuses
    /// a stream with 0, and passes it on with one less.
    pub hops: u8,
    /// How long the sender waits for the answer, in milliseconds. Each
    /// relay passes on what is left.
    pub deadline_ms: u64,
}

/// The answer to a [`RelayOpen`]: the stream is open from here to its end.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct RelayOpened {
    /// The id its opener chose.
    pub stream: u64,
    /// How many bytes of `data` the opener may send on the stream before
    /// the answerer grants more with [`RelayCredit`].
    pub credit: u64,
}

/// Why a relayed stream was not opened.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct RelayRefused {
    /// The id its opener chose.
    pub stream: u64,
    /// Why.
    pub reason: RelayRefusal,
    /// A message for people.
    #[serde(default)]
    pub message: String,
}

/// Why a relay or the end refused a stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RelayRefusal {
    /// The stream may pass through no more relays.
    HopLimit,
    /// The receiver cannot reach `to`.
    Unreachable,
    /// The previous hop or `from` is not an admitted member of the
    /// receiver's group.
    Denied,
    /// The receiver passes on as many streams as it allows.
    Busy,
    /// The frame is malformed.
    Invalid,
}

impl std::fmt::Display for RelayRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            RelayRefusal::HopLimit => "hop limit",
            RelayRefusal::Unreachable => "unreachable",
            RelayRefusal::Denied => "denied",
            RelayRefusal::Busy => "busy",
            RelayRefusal::Invalid => "invalid",
        })
    }
}

/// Bytes of a relayed stream, in order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct RelayData {
    /// The id the stream's opener chose on this connection.
    pub stream: u64,
    /// Whether the sender opened the stream on this connection. Both sides
    /// of a connection open streams, so the id and this flag together
    /// name one.
    #[serde(default, skip_serializing_if = "is_false")]
    pub opener: bool,
    /// The bytes.
    #[serde(with = "plain_bytes")]
    pub data: Vec<u8>,
}

/// Lets the receiver send `bytes` more bytes of `data` on a relayed
/// stream, on top of what it was granted before. Each side grants the
/// other on each connection a stream crosses; a sender never has more
/// bytes out than the receiver granted, and a receiver that gets more
/// closes the stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct RelayCredit {
    /// As in [`RelayData::stream`].
    pub stream: u64,
    /// As in [`RelayData::opener`].
    #[serde(default, skip_serializing_if = "is_false")]
    pub opener: bool,
    /// How many more bytes.
    pub bytes: u64,
}

/// Ends a relayed stream. A relay passes it on to the other side.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct RelayClose {
    /// As in [`RelayData::stream`].
    pub stream: u64,
    /// As in [`RelayData::opener`].
    #[serde(default, skip_serializing_if = "is_false")]
    pub opener: bool,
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
mod tests {
    use super::*;

    fn round_trip(frame: Frame) {
        assert_eq!(decode(&encode(&frame).unwrap()).unwrap(), frame);
    }

    /// A refusal reason this version does not know reads as `unknown`.
    #[test]
    fn unknown_refusal_reasons_read_as_unknown() {
        let mut bytes = Vec::new();
        ciborium::into_writer(
            &BTreeMap::from([(
                "refused",
                BTreeMap::from([
                    ("id", ciborium::Value::Integer(4.into())),
                    ("reason", ciborium::Value::Text("collision".into())),
                    ("message", ciborium::Value::Text("old".into())),
                ]),
            )]),
            &mut bytes,
        )
        .unwrap();
        let Frame::Refused(refused) = decode(&bytes).unwrap() else {
            panic!("not a refusal");
        };
        assert_eq!(refused.reason, RefusedReason::Unknown);
        assert_eq!(refused.id, 4);
    }

    #[test]
    fn frames_round_trip() {
        round_trip(Frame::Hello(Hello {
            version: VERSION,
            service: Some("org.example.a".into()),
            digest: Some("ab".into()),
            listen: Some("quic://127.0.0.1:1".into()),
            incarnation: Some(3),
            credential: b"secret".to_vec(),
            detail: [("name".to_string(), "a".to_string())].into(),
        }));
        round_trip(Frame::Hello(Hello {
            version: VERSION,
            service: None,
            digest: None,
            listen: None,
            incarnation: None,
            credential: vec![],
            detail: BTreeMap::new(),
        }));
        round_trip(Frame::Join(Join { id: 1 }));
        let start = |worker| Start {
            worker,
            incarnation: 2,
        };
        round_trip(Frame::Joining(Joining {
            id: 1,
            reports: vec![
                Report {
                    of: start(1),
                    number: 3,
                    founds: true,
                    on: Some(vec![start(4)]),
                },
                Report {
                    of: start(4),
                    number: 1,
                    founds: false,
                    on: None,
                },
            ],
        }));
        round_trip(Frame::Admitted(Admitted {
            id: 1,
            worker: 7,
            epoch: 3,
            members: vec![1, 7],
            seed: b"lab".to_vec(),
            earlier: Some(6),
        }));
        round_trip(Frame::Refused(Refused {
            id: 0,
            reason: RefusedReason::NotAnnounced,
            message: "not in a group".into(),
            incarnation: None,
        }));
        round_trip(Frame::Refused(Refused {
            id: 0,
            reason: RefusedReason::Superseded,
            message: "start 9 is known".into(),
            incarnation: Some(9),
        }));
        round_trip(Frame::Call(Call {
            id: 3,
            function: "greet.echo".into(),
            args: vec![
                Value::Text("hi".into()),
                Value::Callable(noxerve_datatype::CallableIndex(0)),
            ],
            callables: vec![Desc::Returned { export: 4 }],
            key: Some(b"k".to_vec()),
            deadline_ms: 10_000,
            idempotent: true,
            any: true,
            credential: Some(b"token".to_vec()),
            credential_ref: Some(2),
            caller_peer: Some(vec![7; 32]),
            request: Some(vec![5; 16]),
            root: Some(Root {
                worker: 7,
                incarnation: 2,
                number: 40,
            }),
            mark: Some(38),
        }));
        round_trip(Frame::Call(Call {
            id: 4,
            function: "greet.echo".into(),
            args: vec![],
            callables: vec![],
            key: None,
            deadline_ms: 10,
            idempotent: false,
            any: false,
            credential: None,
            credential_ref: Some(2),
            caller_peer: None,
            request: None,
            root: None,
            mark: None,
        }));
        round_trip(Frame::Reply(Reply {
            id: 3,
            result: Ok(Returned {
                value: Value::Callable(noxerve_datatype::CallableIndex(0)),
                callables: vec![Desc::Lent {
                    export: 1,
                    owner: 9,
                    local_id: 2,
                }],
            }),
        }));
        round_trip(Frame::Reply(Reply {
            id: 4,
            result: Err(Failure::new(FailureKind::Timeout, "late")),
        }));
        round_trip(Frame::Invoke(Invoke {
            id: 5,
            target: Target::Named(7),
            args: Value::Null,
            callables: vec![Desc::Named {
                owner: 1,
                local_id: 2,
            }],
            deadline_ms: 1,
        }));
        round_trip(Frame::Release(Release {
            export: 1,
            count: 2,
        }));
        round_trip(Frame::State(StateFrame {
            name: "visitors".into(),
            message: StateMessage::MapRepair {
                delta: vec![MapEntry {
                    key: b"ada".to_vec(),
                    counter: 1,
                    writer: 3,
                    incarnation: 2,
                    value: None,
                }],
                digest: vec![0; 16],
            },
        }));
        round_trip(Frame::State(StateFrame {
            name: "visitors".into(),
            message: StateMessage::WatchOpen {
                id: 4,
                prefix: b"room/".to_vec(),
                digest: vec![0; 16],
            },
        }));
        round_trip(Frame::State(StateFrame {
            name: "visitors".into(),
            message: StateMessage::WatchBatch {
                id: 4,
                entries: vec![MapEntry {
                    key: b"room/1".to_vec(),
                    counter: 1,
                    writer: 3,
                    incarnation: 2,
                    value: Some(vec![1]),
                }],
                synced: true,
            },
        }));
        round_trip(Frame::State(StateFrame {
            name: "visitors".into(),
            message: StateMessage::WatchClose { id: 4 },
        }));
        round_trip(Frame::State(StateFrame {
            name: "config".into(),
            message: StateMessage::RegisterRequest {
                key: vec![],
                set: vec![1, 2, 3],
                request: RegisterRequest::Store {
                    id: RegisterId {
                        incarnation: 0x5eed,
                        op: 1,
                        attempt: 0,
                    },
                    epoch: 2,
                    tag: RegisterTag {
                        epoch: 2,
                        sequence: 1,
                        writer: 3,
                        incarnation: 0x5eed,
                        op: 1,
                    },
                    value: Some(vec![1, 2]),
                    lineage: vec![RegisterTag {
                        epoch: 2,
                        sequence: 1,
                        writer: 3,
                        incarnation: 0x5eed,
                        op: 1,
                    }],
                },
            },
        }));
        round_trip(Frame::State(StateFrame {
            name: "config".into(),
            message: StateMessage::RegisterReply {
                key: vec![],
                reply: RegisterReply {
                    id: RegisterId {
                        incarnation: 0x5eed,
                        op: 1,
                        attempt: 0,
                    },
                    incarnation: 4,
                    recovered: vec![Recovered {
                        worker: 2,
                        incarnation: 9,
                    }],
                    from: vec![1],
                    answer: RegisterAnswer::Pinned { set: vec![1, 2, 3] },
                },
            },
        }));
        round_trip(Frame::Hold(HoldFrame {
            name: "leader".into(),
            key: None,
            message: HoldMessage::Request {
                voters: vec![1, 2, 3],
                request: HoldRequest::Release {
                    round: HoldRound {
                        incarnation: 7,
                        seq: 2,
                    },
                    token: HoldToken {
                        epoch: 1,
                        sequence: 4,
                    },
                    successor: Some(HoldHolder {
                        worker: 2,
                        incarnation: 9,
                    }),
                    version: 4,
                },
            },
        }));
        round_trip(Frame::Hold(HoldFrame {
            name: "leader".into(),
            key: None,
            message: HoldMessage::Request {
                voters: vec![1, 2, 3],
                request: HoldRequest::Confirm {
                    round: HoldRound {
                        incarnation: 7,
                        seq: 4,
                    },
                    token: HoldToken {
                        epoch: 5,
                        sequence: 0,
                    },
                    version: 3,
                },
            },
        }));
        round_trip(Frame::Hold(HoldFrame {
            name: "leader".into(),
            key: None,
            message: HoldMessage::Holder {
                token: HoldToken {
                    epoch: 5,
                    sequence: 0,
                },
                holding: true,
                certificate: Some(certificate()),
            },
        }));
        round_trip(Frame::Hold(HoldFrame {
            name: "leader".into(),
            key: None,
            message: HoldMessage::Reply {
                reply: HoldReply::Refused {
                    round: HoldRound {
                        incarnation: 7,
                        seq: 3,
                    },
                    refusal: HoldRefusal::Held { holder: 3 },
                    highest: HoldToken::default(),
                },
                seal: seal(1),
                recovered: Vec::new(),
            },
        }));
        round_trip(Frame::Hold(HoldFrame {
            name: "leader".into(),
            key: Some(b"order-7".to_vec()),
            message: HoldMessage::Reply {
                reply: HoldReply::Granted {
                    round: HoldRound {
                        incarnation: 7,
                        seq: 4,
                    },
                    token: HoldToken {
                        epoch: 5,
                        sequence: 0,
                    },
                    holder: HoldHolder {
                        worker: 2,
                        incarnation: 9,
                    },
                },
                seal: seal(2),
                recovered: vec![HoldRecovery {
                    worker: 4,
                    incarnation: 2,
                }],
            },
        }));
        round_trip(Frame::Hold(HoldFrame {
            name: "leader".into(),
            key: None,
            message: HoldMessage::PinQuery { id: 7, lost: None },
        }));
        round_trip(Frame::Hold(HoldFrame {
            name: "leader".into(),
            key: None,
            message: HoldMessage::PinAnswer {
                id: 7,
                voters: vec![1, 2, 3],
                grew_from: vec![1],
                pinned: true,
                universe: vec![1, 2, 3],
                view: vec![1, 2],
                complete: true,
                lost: false,
                losses: vec![Recovered {
                    worker: 2,
                    incarnation: 9,
                }],
            },
        }));
        round_trip(Frame::Hold(HoldFrame {
            name: "leader".into(),
            key: None,
            message: HoldMessage::Proof(HoldProof {
                first: HoldVote {
                    token: HoldToken {
                        epoch: 5,
                        sequence: 0,
                    },
                    holder: HoldHolder {
                        worker: 2,
                        incarnation: 9,
                    },
                    seal: seal(3),
                },
                second: HoldVote {
                    token: HoldToken {
                        epoch: 5,
                        sequence: 0,
                    },
                    holder: HoldHolder {
                        worker: 4,
                        incarnation: 1,
                    },
                    seal: seal(3),
                },
            }),
        }));
        round_trip(Frame::Hold(HoldFrame {
            name: "leader".into(),
            key: None,
            message: HoldMessage::Peer {
                voters: vec![1, 2, 3],
                message: HoldPeer::TakeOver {
                    token: HoldToken {
                        epoch: 5,
                        sequence: 0,
                    },
                    certificate: Some(certificate()),
                    version: 6,
                },
            },
        }));
        round_trip(Frame::Hold(HoldFrame {
            name: "leader".into(),
            key: None,
            message: HoldMessage::Peer {
                voters: vec![1, 2, 3],
                message: HoldPeer::Back {
                    rank: 0,
                    version: 0,
                    incarnation: 4,
                    token: HoldToken::default(),
                },
            },
        }));
        round_trip(Frame::LocalHold(LocalHold {
            id: 1,
            name: "leader".into(),
            op: LocalHoldOp::Acquire,
        }));
        round_trip(Frame::LocalHold(LocalHold {
            id: 6,
            name: "leader".into(),
            op: LocalHoldOp::Confirm,
        }));
        round_trip(Frame::LocalHold(LocalHold {
            id: 2,
            name: "leader".into(),
            op: LocalHoldOp::Handover { to: 7 },
        }));
        round_trip(Frame::LocalHoldReply(LocalHoldReply {
            id: 1,
            result: Ok(LocalHoldAnswer::Held {
                token: HoldToken {
                    epoch: 5,
                    sequence: 0,
                },
                certificate: certificate(),
            }),
        }));
        round_trip(Frame::LocalHoldReply(LocalHoldReply {
            id: 8,
            result: Ok(LocalHoldAnswer::Voters {
                instance: b"leader".to_vec(),
                keys: vec![HoldKey(vec![1; 32]), HoldKey(vec![2; 32])],
            }),
        }));
        round_trip(Frame::LocalHoldEvent(LocalHoldEvent {
            id: 5,
            name: "leader".into(),
            event: LocalHoldNews::Held {
                token: HoldToken {
                    epoch: 5,
                    sequence: 0,
                },
                certificate: certificate(),
            },
        }));
        round_trip(Frame::LocalHoldReply(LocalHoldReply {
            id: 3,
            result: Ok(LocalHoldAnswer::Refused(HoldRefusal::Held { holder: 4 })),
        }));
        round_trip(Frame::LocalHoldReply(LocalHoldReply {
            id: 4,
            result: Ok(LocalHoldAnswer::Holder(Some(LocalHolder {
                worker: 4,
                token: HoldToken::default(),
                yours: false,
            }))),
        }));
        round_trip(Frame::LocalHoldEvent(LocalHoldEvent {
            id: 5,
            name: "leader".into(),
            event: LocalHoldNews::Holder {
                worker: 4,
                token: HoldToken::default(),
            },
        }));
        assert!(decode(b"\xff").is_err());
    }

    fn seal(i: u8) -> HoldSeal {
        HoldSeal {
            key: vec![i; 32],
            trust: 0,
            signature: vec![i; 64],
        }
    }

    fn certificate() -> HoldCertificate {
        HoldCertificate {
            token: HoldToken {
                epoch: 5,
                sequence: 0,
            },
            holder: HoldHolder {
                worker: 2,
                incarnation: 9,
            },
            votes: vec![seal(1), seal(2)],
            moves: Vec::new(),
        }
    }

    #[test]
    fn local_hold_frames_have_the_documented_form() {
        use ciborium::Value as Cbor;
        use ciborium::cbor;
        // protocol.md, section 9.5.1.
        let frame = Frame::LocalHold(LocalHold {
            id: 1,
            name: "leader".into(),
            op: LocalHoldOp::Held,
        });
        let mut expected = Vec::new();
        ciborium::into_writer(
            &cbor!({"local-hold" => {"id" => 1, "name" => "leader", "op" => "held"}}).unwrap(),
            &mut expected,
        )
        .unwrap();
        assert_eq!(encode(&frame).unwrap().as_ref(), expected.as_slice());
        let frame = Frame::LocalHoldReply(LocalHoldReply {
            id: 1,
            result: Ok(LocalHoldAnswer::Held {
                token: HoldToken {
                    epoch: 5,
                    sequence: 0,
                },
                certificate: HoldCertificate {
                    votes: vec![seal(1)],
                    ..certificate()
                },
            }),
        });
        let k = Cbor::Bytes(vec![1; 32]);
        let sig = Cbor::Bytes(vec![1; 64]);
        let mut expected = Vec::new();
        ciborium::into_writer(
            &cbor!({"local-hold-reply" => {"id" => 1, "result" => {"Ok" => {"held" => {
            "token" => {"epoch" => 5, "sequence" => 0},
            "certificate" => {
                "token" => {"epoch" => 5, "sequence" => 0},
                "holder" => {"worker" => 2, "incarnation" => 9},
                "votes" => [{"key" => k, "trust" => 0, "signature" => sig}]
            }}}}}})
            .unwrap(),
            &mut expected,
        )
        .unwrap();
        assert_eq!(encode(&frame).unwrap().as_ref(), expected.as_slice());
    }

    #[test]
    fn relay_frames_have_the_documented_form() {
        use ciborium::Value as Cbor;
        // protocol.md, section 9.8.
        let bytes = |b: &[u8]| Cbor::Bytes(b.to_vec());
        let text = |t: &str| Cbor::Text(t.into());
        let map = |kind: &str, fields: Vec<(&str, Cbor)>| {
            Cbor::Map(vec![(
                text(kind),
                Cbor::Map(fields.into_iter().map(|(k, v)| (text(k), v)).collect()),
            )])
        };
        let cbor = |v: Cbor| {
            let mut out = Vec::new();
            ciborium::into_writer(&v, &mut out).unwrap();
            out
        };
        let cases = [
            (
                Frame::RelayOpen(RelayOpen {
                    stream: 1,
                    to: vec![0xc; 32],
                    from: vec![0xa; 32],
                    hops: 2,
                    deadline_ms: 5000,
                }),
                map(
                    "relay-open",
                    vec![
                        ("stream", 1.into()),
                        ("to", bytes(&[0xc; 32])),
                        ("from", bytes(&[0xa; 32])),
                        ("hops", 2.into()),
                        ("deadline-ms", 5000.into()),
                    ],
                ),
            ),
            (
                Frame::RelayOpened(RelayOpened {
                    stream: 1,
                    credit: 131072,
                }),
                map(
                    "relay-opened",
                    vec![("stream", 1.into()), ("credit", 131072.into())],
                ),
            ),
            (
                Frame::RelayRefused(RelayRefused {
                    stream: 1,
                    reason: RelayRefusal::HopLimit,
                    message: "no".into(),
                }),
                map(
                    "relay-refused",
                    vec![
                        ("stream", 1.into()),
                        ("reason", text("hop-limit")),
                        ("message", text("no")),
                    ],
                ),
            ),
            (
                Frame::RelayData(RelayData {
                    stream: 1,
                    opener: true,
                    data: vec![1, 2, 3],
                }),
                map(
                    "relay-data",
                    vec![
                        ("stream", 1.into()),
                        ("opener", true.into()),
                        ("data", bytes(&[1, 2, 3])),
                    ],
                ),
            ),
            (
                Frame::RelayData(RelayData {
                    stream: 4,
                    opener: false,
                    data: vec![],
                }),
                map(
                    "relay-data",
                    vec![("stream", 4.into()), ("data", bytes(&[]))],
                ),
            ),
            (
                Frame::RelayCredit(RelayCredit {
                    stream: 1,
                    opener: false,
                    bytes: 65536,
                }),
                map(
                    "relay-credit",
                    vec![("stream", 1.into()), ("bytes", 65536.into())],
                ),
            ),
            (
                Frame::RelayClose(RelayClose {
                    stream: 1,
                    opener: true,
                }),
                map(
                    "relay-close",
                    vec![("stream", 1.into()), ("opener", true.into())],
                ),
            ),
        ];
        for (frame, expected) in cases {
            assert_eq!(encode(&frame).unwrap().as_ref(), cbor(expected).as_slice());
            round_trip(frame);
        }
    }

    #[test]
    fn blob_frames_have_the_documented_form() {
        use ciborium::Value as Cbor;
        // protocol.md, section 9.5.
        let bytes = |b: &[u8]| Cbor::Bytes(b.to_vec());
        let text = |t: &str| Cbor::Text(t.into());
        let kind = |kind: &str, value: Cbor| Cbor::Map(vec![(text(kind), value)]);
        let fields = |fields: Vec<(&str, Cbor)>| {
            Cbor::Map(fields.into_iter().map(|(k, v)| (text(k), v)).collect())
        };
        let frame = |message: Cbor| {
            kind(
                "blob",
                fields(vec![("name", text("files")), ("message", message)]),
            )
        };
        let cbor = |v: Cbor| {
            let mut out = Vec::new();
            ciborium::into_writer(&v, &mut out).unwrap();
            out
        };
        let id = vec![0xb; 32];
        let number = PinNumber {
            incarnation: 5,
            count: 2,
        };
        let numbered = || {
            Cbor::Map(vec![
                (text("incarnation"), 5.into()),
                (text("count"), 2.into()),
            ])
        };
        let cases = [
            (
                BlobMessage::Pin {
                    blob: id.clone(),
                    manifest: Some(vec![1, 2]),
                    holder: b"h".to_vec(),
                    number,
                    sources: vec![3, 4],
                },
                kind(
                    "pin",
                    fields(vec![
                        ("blob", bytes(&id)),
                        ("manifest", bytes(&[1, 2])),
                        ("holder", bytes(b"h")),
                        ("number", numbered()),
                        ("sources", Cbor::Array(vec![3.into(), 4.into()])),
                    ]),
                ),
            ),
            (
                BlobMessage::Pin {
                    blob: id.clone(),
                    manifest: None,
                    holder: vec![],
                    number,
                    sources: vec![],
                },
                kind(
                    "pin",
                    fields(vec![
                        ("blob", bytes(&id)),
                        ("holder", bytes(&[])),
                        ("number", numbered()),
                        ("sources", Cbor::Array(vec![])),
                    ]),
                ),
            ),
            (
                BlobMessage::Unpinned {
                    blob: id.clone(),
                    holder: b"h".to_vec(),
                    number,
                },
                kind(
                    "unpinned",
                    fields(vec![
                        ("blob", bytes(&id)),
                        ("holder", bytes(b"h")),
                        ("number", numbered()),
                    ]),
                ),
            ),
            (
                BlobMessage::Get {
                    hash: id.clone(),
                    deadline_ms: 2000,
                },
                kind(
                    "get",
                    fields(vec![("hash", bytes(&id)), ("deadline-ms", 2000.into())]),
                ),
            ),
            (
                BlobMessage::Item {
                    hash: id.clone(),
                    offset: 65536,
                    size: 70000,
                    data: vec![7; 3],
                },
                kind(
                    "item",
                    fields(vec![
                        ("hash", bytes(&id)),
                        ("offset", 65536.into()),
                        ("size", 70000.into()),
                        ("data", bytes(&[7; 3])),
                    ]),
                ),
            ),
            (
                BlobMessage::Missing(id.clone()),
                kind("missing", bytes(&id)),
            ),
        ];
        for (message, expected) in cases {
            let f = Frame::Blob(BlobFrame {
                name: "files".into(),
                message,
            });
            assert_eq!(
                encode(&f).unwrap().as_ref(),
                cbor(frame(expected)).as_slice()
            );
            round_trip(f);
        }
    }

    #[test]
    fn byte_strings_are_compact() {
        let frame = Frame::State(StateFrame {
            name: "m".into(),
            message: StateMessage::MapDigest(vec![0xab; 1024]),
        });
        // A byte string, not an array of integers.
        assert!(encode(&frame).unwrap().len() < 1100);
    }

    #[test]
    fn names_are_kebab_case() {
        let frame = Frame::Reply(Reply {
            id: 1,
            result: Ok(Returned {
                value: Value::Null,
                callables: vec![Desc::Lent {
                    export: 1,
                    owner: 2,
                    local_id: 3,
                }],
            }),
        });
        let bytes = encode(&frame).unwrap();
        let text = String::from_utf8_lossy(&bytes);
        for name in ["reply", "Ok", "lent", "local-id"] {
            assert!(text.contains(name), "{name} in {text:?}");
        }
    }
}
