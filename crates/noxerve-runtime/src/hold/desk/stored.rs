//! The voter's durable state as it is stored, and where it goes.

use super::*;

/// Where a voter's durable state goes.
pub(crate) trait VoterStore: Send + Sync + 'static {
    /// Writes `bytes` so that a crash leaves either the old or the new
    /// contents. Called on a blocking thread.
    fn write(&self, bytes: &[u8]) -> std::io::Result<()>;
}

/// A voter's state in a file of the worker's data directory. Before the
/// first state it writes, it writes the marker that says it voted
/// ([`crate::hold::voted_marker`]): a later start that finds the marker
/// but not the state knows the voter lost it.
pub(crate) struct FileStore {
    file: StoragePath,
    marked: std::sync::atomic::AtomicBool,
}

impl FileStore {
    pub(crate) fn new(file: StoragePath, marked: bool) -> Self {
        Self {
            file,
            marked: std::sync::atomic::AtomicBool::new(marked),
        }
    }
}

impl VoterStore for FileStore {
    fn write(&self, bytes: &[u8]) -> std::io::Result<()> {
        use std::sync::atomic::Ordering;
        if !self.marked.load(Ordering::Acquire) {
            crate::hold::voted_marker(&self.file).write(&[])?;
            self.marked.store(true, Ordering::Release);
        }
        self.file.write(bytes)
    }
}

/// A set named for the hold, and the one it grew from: empty for a first
/// set.
pub(crate) type NamedSet = (Vec<WorkerId>, Vec<WorkerId>);

/// The voter's durable state as stored, with the voter set it is pinned to
/// and what it keeps of moves of that set.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) struct Stored {
    pub(crate) worker: WorkerId,
    pub(crate) voters: Option<Vec<WorkerId>>,
    pub(crate) highest: (u64, u64),
    pub(crate) holder: Option<WorkerId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) holder_incarnation: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) released: Option<bool>,
    pub(crate) version: u64,
    /// The open tenures, newest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) open: Vec<StoredTenure>,
    /// The set that a move made and others named for the hold, with the set
    /// it grew from, while the voter awaits its moves.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) awaits: Option<NamedSet>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) moving: Option<wire::HoldMoveState>,
    /// The voter lost its state and has not recovered yet: it answers
    /// `recovering` until it has.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) lost: bool,
    /// The recoveries it recorded: each voter that recovered, with the
    /// incarnation it recovered in. Its replies name them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) recovered: Vec<(WorkerId, Incarnation)>,
    /// While it recovers: the voter sets that workers named for the hold,
    /// each with the set it grew from.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) named: Vec<NamedSet>,
    /// While it is pinned to a first set: the first sets it refused, and
    /// those it dropped. It never pins one of them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) refused: Vec<Vec<WorkerId>>,
    /// Of those, the first sets it was pinned to and dropped. Not pinned,
    /// a voter with one hears the others again at each start.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) dropped: Vec<Vec<WorkerId>>,
}

/// An open tenure as stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) struct StoredTenure {
    pub(crate) token: (u64, u64),
    pub(crate) holder: WorkerId,
    pub(crate) holder_incarnation: u64,
    pub(crate) proven: bool,
    pub(crate) signs: bool,
}

impl std::convert::From<OpenTenure> for StoredTenure {
    fn from(o: OpenTenure) -> Self {
        let Tenure { token, holder } = o.tenure;
        Self {
            token: (token.epoch, token.sequence),
            holder: holder.worker,
            holder_incarnation: holder.incarnation,
            proven: o.proven,
            signs: o.signs,
        }
    }
}

impl std::convert::From<StoredTenure> for OpenTenure {
    fn from(s: StoredTenure) -> Self {
        Self {
            tenure: Tenure {
                token: Token {
                    epoch: s.token.0,
                    sequence: s.token.1,
                },
                holder: Holder {
                    worker: s.holder,
                    incarnation: s.holder_incarnation,
                },
            },
            proven: s.proven,
            signs: s.signs,
        }
    }
}

impl Stored {
    pub(crate) fn new(
        worker: WorkerId,
        d: VoterDurable,
        voters: Option<Vec<WorkerId>>,
        moving: &MoveDurable,
    ) -> Self {
        Self {
            worker,
            voters,
            highest: (d.highest.epoch, d.highest.sequence),
            holder: d.holder.map(|h| h.worker),
            holder_incarnation: d.holder.map(|h| h.incarnation),
            released: Some(d.released),
            version: d.version,
            open: d.open.iter().map(|&o| o.into()).collect(),
            awaits: None,
            moving: (*moving != MoveDurable::default())
                .then(|| crate::hold::move_state_to_wire(moving)),
            lost: false,
            recovered: Vec::new(),
            named: Vec::new(),
            refused: Vec::new(),
            dropped: Vec::new(),
        }
    }

    pub(super) fn refused(mut self, refused: &[Vec<WorkerId>], dropped: &[Vec<WorkerId>]) -> Self {
        self.refused = refused.to_vec();
        self.dropped = dropped.to_vec();
        self
    }

    pub(super) fn lost(mut self, lost: bool, named: &BTreeSet<NamedSet>) -> Self {
        self.lost = lost;
        if lost {
            self.named = named.iter().cloned().collect();
        }
        self
    }

    pub(super) fn awaits(mut self, awaits: Option<NamedSet>) -> Self {
        self.awaits = awaits;
        self
    }

    pub(super) fn recovered(mut self, recorded: &BTreeMap<WorkerId, Incarnation>) -> Self {
        self.recovered = recorded.iter().map(|(&w, &i)| (w, i)).collect();
        self
    }

    /// What a start reads back.
    pub(crate) fn loaded(&self) -> Option<Loaded> {
        Some(Loaded {
            durable: self.durable(),
            pinned: self.voters.clone(),
            awaits: self.awaits.clone(),
            moving: self.moving()?,
            lost: self.lost,
            recorded: self.recovered.iter().copied().collect(),
            named: self.named.iter().cloned().collect(),
            refused: self.refused.clone(),
            dropped: self.dropped.clone(),
        })
    }

    /// What the voter keeps of moves; `None` if a stored seal is
    /// malformed.
    pub(crate) fn moving(&self) -> Option<MoveDurable> {
        match &self.moving {
            None => Some(MoveDurable::default()),
            Some(m) => crate::hold::move_state_from_wire(m.clone()),
        }
    }

    /// The voter's state. A record without `released` names no holder the
    /// voter keeps the hold for: its holder counts as released, and the
    /// next grant takes the epoch after `highest`.
    pub(crate) fn durable(&self) -> VoterDurable {
        VoterDurable {
            highest: Token {
                epoch: self.highest.0,
                sequence: self.highest.1,
            },
            holder: self.holder.map(|worker| Holder {
                worker,
                incarnation: self.holder_incarnation.unwrap_or(0),
            }),
            released: self.released.unwrap_or(true),
            version: self.version,
            open: self.open.iter().map(|&o| o.into()).collect(),
        }
    }
}

/// A voter's state as a start reads it back.
#[derive(Debug, Default)]
pub(crate) struct Loaded {
    pub(crate) durable: VoterDurable,
    /// The set it is pinned to.
    pub(crate) pinned: Option<Vec<WorkerId>>,
    /// The set it awaits the moves to.
    pub(crate) awaits: Option<NamedSet>,
    /// What it keeps of moves.
    pub(crate) moving: MoveDurable,
    /// It lost its state and has not recovered yet.
    pub(crate) lost: bool,
    /// The recoveries it recorded.
    pub(crate) recorded: BTreeMap<WorkerId, Incarnation>,
    /// While it recovers: the sets named for the hold.
    pub(crate) named: BTreeSet<NamedSet>,
    /// The first sets it refused or dropped.
    pub(crate) refused: Vec<Vec<WorkerId>>,
    /// The first sets it dropped.
    pub(crate) dropped: Vec<Vec<WorkerId>>,
}
