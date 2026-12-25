//! What a service keeps: its replicated state, its holds and its storage
//! spaces.

use serde::{Deserialize, Serialize};

/// `[state.<name>]`: a replicated object, opened in code by its name.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct State {
    /// The kind, which sets the consistency.
    pub kind: StateKind,
    /// The placement key of entries, such as `room-id`: related state and
    /// work with the same key land on the same workers. Not for a `blob`,
    /// which is placed by its id.
    #[serde(default)]
    pub key: Option<String>,
    /// How many workers keep each blob, for a `blob` only; by default
    /// `[workers].replicas`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replicas: Option<u32>,
}

/// `[holds.<name>]`: a hold, opened in code by its name (docs/protocol.md,
/// section 7.5). Its voters grant each epoch to one holder, with a
/// certificate of their signed votes.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Hold {
    /// Where the hold has its instances, and who votes on each.
    #[serde(default)]
    pub scope: HoldScope,
    /// Who decides which worker holds it.
    #[serde(default)]
    pub assign: Assign,
    /// How many workers vote on each instance: odd. By default the
    /// smaller of 5 and the workers in scope, made odd.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voters: Option<u32>,
    /// Whether the workers lend the hold to clients on their node; for a
    /// `machine` hold that workers contend for only.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub lend: bool,
    /// The faults the voters tolerate.
    #[serde(default)]
    pub faults: Faults,
}

/// Where a hold has its instances.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HoldScope {
    /// One instance for the whole group; every worker is a candidate.
    #[default]
    Group,
    /// One instance per node: the workers on the node vote and are its
    /// candidates.
    Machine,
}

/// Who decides which worker holds a hold.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Assign {
    /// Workers ask for it in code (`acquire`, `try-acquire`).
    #[default]
    Contend,
    /// The runtime library keeps it on the first live candidate of the
    /// succession order, and calls the service's `holds` export when its
    /// worker holds it and when it lost it.
    Runtime,
}

/// The faults a hold's voters tolerate.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Faults {
    /// Crashes: a majority of the voters grants each epoch. Votes are
    /// signed all the same, and a voter that signs two grants of one
    /// epoch is proved to have lied and is evicted.
    #[default]
    Crash,
}

/// The kind of a state object, from the weakest coordination that is
/// correct for it (see docs/replication.md).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StateKind {
    /// A counter that merges without coordination (CRDT).
    Counter,
    /// A set that merges without coordination (CRDT).
    Set,
    /// A map whose entries merge without coordination (CRDT,
    /// last-writer-wins per entry).
    Map,
    /// Linearizable read/write values through a leaderless quorum.
    Register,
    /// Immutable byte strings addressed by their content, cut into chunks
    /// that replicas pull from each other (coordination-free).
    Blob,
    /// Mutual exclusion; needs a reachable majority.
    Lock,
    /// A FIFO queue; needs a reachable majority.
    Queue,
}

/// `[storage]`: where a worker may keep files. A service never chooses host
/// paths: the host mounts each declared space at a fixed path inside the
/// sandbox (through WASI preopens) and enforces its size. Nothing else on
/// the host is visible. The package's `assets/` is always mounted
/// read-only at `/assets`.
///
/// Files are local to one node. Data that must survive a worker moving to
/// another node belongs in declared `[state]` or in a storage service.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Storage {
    /// `/data`: private to this worker, kept across restarts and upgrades.
    #[serde(default)]
    pub data: Option<Space>,
    /// `/cache`: private to this worker; the host may empty it at any time.
    #[serde(default)]
    pub cache: Option<Space>,
}

/// One storage space.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Space {
    /// The most it may hold, in MiB.
    pub size_mb: u32,
}

impl Space {
    /// The most it may hold, in bytes: what the host enforces.
    pub fn size_bytes(&self) -> u64 {
        u64::from(self.size_mb) << 20
    }
}

impl Storage {
    /// The fixed path of the private persistent space.
    pub const DATA: &'static str = noxerve_layout::guest::DATA;
    /// The fixed path of the evictable space.
    pub const CACHE: &'static str = noxerve_layout::guest::CACHE;
    /// The fixed path of the package's read-only assets.
    pub const ASSETS: &'static str = noxerve_layout::guest::ASSETS;
}
