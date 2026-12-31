//! The frames of a catch-up: a worker that started without state asks every
//! other one which sets the objects it declares are pinned to (protocol.md,
//! section 9.5).

use noxerve_placement::WorkerId;
use serde::{Deserialize, Serialize};

use super::{Recovered, is_false, plain_bytes};

/// A message of a catch-up. `id` is the asker's number of it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PinsMessage {
    /// "Which pins do you hold for these objects?"
    Query {
        /// Matches the answer.
        id: u64,
        /// The digest of the names of these objects.
        #[serde(with = "plain_bytes")]
        objects: Vec<u8>,
        /// The register objects, sorted; absent unless the receiver asked
        /// for the names.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        registers: Vec<String>,
        /// The holds, sorted; absent unless the receiver asked for the
        /// names.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        holds: Vec<String>,
        /// The last place the receiver named in this catch-up; absent
        /// before the first.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<PinPlace>,
        /// The receiver leaves no pin out. Without this, it leaves out
        /// those that enough other workers in its view name.
        #[serde(default, skip_serializing_if = "is_false")]
        all: bool,
        /// The asker's incarnation, if it lost its state: the receiver
        /// records that before it answers.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lost: Option<u64>,
    },
    /// "Which objects are these?", from a worker that declares others than
    /// the query's digest is of.
    ObjectsQuery {
        /// The query's id.
        id: u64,
    },
    /// The answer.
    Answer {
        /// The query's id.
        id: u64,
        /// The query's `after`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<PinPlace>,
        /// The pins after that place, in order: registers before holds,
        /// each kind by name, and the keys of a register in ascending
        /// order.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        pins: Vec<ObjectPins>,
        /// There are more after the last of these, and the answer is not
        /// complete.
        #[serde(default, skip_serializing_if = "is_false")]
        more: bool,
        /// Whom the sender knows; its view as it picked these pins.
        knows: Knows,
        /// Whether these are all pins it holds or may have held: not while
        /// it waits for a newcomer, nor while it is `lost`.
        #[serde(default, skip_serializing_if = "is_false")]
        complete: bool,
        /// The sender lost its state and has not caught up: it names no
        /// pin.
        #[serde(default, skip_serializing_if = "is_false")]
        lost: bool,
        /// The sender's node and the workers it has seen on it; absent if
        /// its host named no node.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        nearby: Option<NodeWorkers>,
    },
    /// "Which workers are in these ranges?", about the lists whose
    /// digests an answer named.
    WorkersQuery {
        /// Matches the answer.
        id: u64,
        /// Ranges of the universe.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        universe: Option<RangesAsked>,
        /// Ranges of the view.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        view: Option<RangesAsked>,
        /// Ranges of the losses.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        losses: Option<RangesAsked>,
    },
    /// The answer: what the sender knows now of what was asked for.
    Workers {
        /// The query's id.
        id: u64,
        /// The ranges of its universe asked about.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        universe: Option<RangesNamed>,
        /// The ranges of its view and the asker asked about.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        view: Option<RangesNamed>,
        /// The ranges of its losses asked about: the last loss of state it
        /// recorded of each worker.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        losses: Option<RangesNamed<Recovered>>,
    },
}

/// Where a pin is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PinPlace {
    /// A key of a register object.
    Register {
        /// The object.
        name: String,
        /// The key.
        #[serde(with = "plain_bytes")]
        key: Vec<u8>,
    },
    /// A hold.
    Hold {
        /// The object.
        name: String,
    },
}

/// The pins of one object.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ObjectPins {
    /// Keys of a register object.
    Register {
        /// The object.
        name: String,
        /// Keys with a pin, in ascending order.
        keys: Vec<KeyPin>,
    },
    /// A hold.
    Hold {
        /// The object.
        name: String,
        /// The voter set that the sender's voter is pinned to, or else the
        /// one its candidate uses, if another worker named that one,
        /// sorted.
        voters: Vec<WorkerId>,
        /// The set that one grew from, sorted; absent for the hold's first
        /// set, or if the sender does not know.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        from: Vec<WorkerId>,
        /// Whether the sender's voter is pinned to it.
        #[serde(default, skip_serializing_if = "is_false")]
        pinned: bool,
        /// Present if the sender lost its state and cannot tell yet
        /// whether it is pinned to this set: the other first sets it was
        /// told of, each sorted. Absent otherwise.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        unsure: Option<Vec<Vec<WorkerId>>>,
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
    /// Present if the sender lost its state and cannot tell yet
    /// whether it is pinned to this set: the other first sets it was
    /// told of, each sorted. Absent otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unsure: Option<Vec<Vec<WorkerId>>>,
}

/// The workers a worker has seen on its node (protocol.md, section 9.5,
/// voter set): those its view held with the node's `node` metadata, and
/// those named to it so, as it caught up.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct NodeWorkers {
    /// The node.
    pub node: String,
    /// The workers, sorted.
    pub workers: Vec<WorkerId>,
}

/// Whom a worker knows: digests of sets of worker ids (protocol.md, section
/// 9.5), each the same for every worker that knows the same.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct Knows {
    /// Every worker it has seen.
    #[serde(with = "plain_bytes")]
    pub universe: Vec<u8>,
    /// Its view and the asker.
    #[serde(with = "plain_bytes")]
    pub view: Vec<u8>,
    /// The losses it recorded.
    #[serde(with = "plain_bytes")]
    pub losses: Vec<u8>,
}

/// The first bits of a path in a digest tree of workers (protocol.md,
/// section 9.5, digests): the range of every worker whose path begins with
/// them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct WorkersRange {
    /// How many bits.
    pub bits: u16,
    /// The bits, in as many bytes as they need, the bits past them clear.
    #[serde(with = "plain_bytes")]
    pub path: Vec<u8>,
}

/// Ranges of a list of workers asked about.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct RangesAsked {
    /// The digest of the list that the answer gave.
    #[serde(with = "plain_bytes")]
    pub of: Vec<u8>,
    /// The ranges.
    pub ranges: Vec<WorkersRange>,
}

/// What a worker names of ranges of one of its lists, of workers or of
/// losses.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct RangesNamed<T = WorkerId> {
    /// The digest the question named.
    #[serde(with = "plain_bytes")]
    pub of: Vec<u8>,
    /// The digest of the list now.
    #[serde(with = "plain_bytes")]
    pub now: Vec<u8>,
    /// What the list holds in each range asked about, in the order asked.
    pub parts: Vec<RangePart<T>>,
}

/// What a list holds in one range.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RangePart<T = WorkerId> {
    /// Every entry of the range, in the order of their paths.
    Workers {
        /// The range.
        range: WorkersRange,
        /// The entries.
        workers: Vec<T>,
    },
    /// The entries of the range are many: the node of the tree that holds
    /// them.
    Split {
        /// The range.
        range: WorkersRange,
        /// The bits every worker of the node shares.
        common: WorkersRange,
        /// The digest of the node's half whose next bit is clear.
        #[serde(with = "plain_bytes")]
        low: Vec<u8>,
        /// The digest of the half whose next bit is set.
        #[serde(with = "plain_bytes")]
        high: Vec<u8>,
    },
}
