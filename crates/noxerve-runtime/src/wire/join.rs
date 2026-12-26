//! The frames of admission and joining (protocol.md, section 9.7).

use noxerve_placement::WorkerId;
use serde::{Deserialize, Serialize};

use super::plain_bytes;

/// A newcomer's request to join the receiver's group. The receiver has
/// already admitted the newcomer's [`Hello`](super::Hello); it answers
/// with [`Frame::Admitted`](super::Frame::Admitted) or
/// [`Frame::Refused`](super::Frame::Refused), or first with
/// [`Frame::Joining`](super::Frame::Joining) if it is joining a group
/// itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct Join {
    /// Matches the answer.
    pub id: u64,
    /// Whether the asker holds stored membership of the group: a start it
    /// asks counts it as one that depends on it (protocol.md, section 2.5).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub holds: bool,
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
    /// Whether it holds stored membership of its group, and resumes that
    /// group once the starts that depend on it wait for it alone
    /// (protocol.md, section 2.5).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub resumes: bool,
    /// Whether the worker holds stored membership of its group, whether or
    /// not it still claims to resume it (protocol.md, section 2.5).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub holds: bool,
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

/// A worker in limbo asks a member of its group to say when the start
/// that admitted it leaves the member's view: declared dead, left, or
/// passed by a later start of its worker. The member answers with
/// [`StartGone`] once it does, or with a refusal if it has left the group
/// or is not of it; a member that is joining or in limbo itself keeps the
/// request until it is in the group. One request per worker and start is
/// kept; a later one replaces it, and the link's end drops it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct WatchStart {
    /// Matches the answer.
    pub id: u64,
    /// The start to watch.
    pub start: Start,
}

/// The answer to a [`WatchStart`]: the start has left the sender's view.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct StartGone {
    /// The request's id.
    pub id: u64,
    /// The start watched.
    pub start: Start,
    /// The later start of its worker that the sender knows, if one passed
    /// it; absent if the start was declared dead or left.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub later: Option<u64>,
}
