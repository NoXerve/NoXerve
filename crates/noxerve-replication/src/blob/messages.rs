//! What a blob store sends, reports and asks of its driver.

use noxerve_placement::WorkerId;

use super::manifest::{BlobId, Hash, Manifest, chunk_hash};
use super::pins::{Holder, PinNumber};
use super::pull::Need;

/// Messages between blob replicas, and from holders to replicas.
/// Provisional: the wire format is defined by the protocol specification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BlobMessage {
    /// From a holder: "keep this blob for me". Carries the manifest if the
    /// holder has it, and the sources to pull from. The pinner is the
    /// sender, for `holder`. Answered with [`Pinned`](Self::Pinned).
    Pin {
        /// The blob.
        blob: BlobId,
        /// Its manifest, if known.
        manifest: Option<Manifest>,
        /// The holder.
        holder: Holder,
        /// The pin's number.
        number: PinNumber,
        /// Where to pull the blob from: its replica set, and the writer.
        sources: Vec<WorkerId>,
    },
    /// From a holder: "I no longer need this blob". Ends the pin with this
    /// number and those before it. Answered with
    /// [`Unpinned`](Self::Unpinned), or with [`Pinned`](Self::Pinned) if
    /// another pin of the holder stays.
    Unpin {
        /// The blob.
        blob: BlobId,
        /// The holder.
        holder: Holder,
        /// The number of the pin that ends.
        number: PinNumber,
    },
    /// The replica pins the blob for the holder.
    Pinned {
        /// The blob.
        blob: BlobId,
        /// The holder.
        holder: Holder,
        /// The number of the pin it keeps.
        number: PinNumber,
    },
    /// The replica does not pin the blob for the holder.
    Unpinned {
        /// The blob.
        blob: BlobId,
        /// The holder.
        holder: Holder,
        /// The number of the [`Unpin`](Self::Unpin) it answers.
        number: PinNumber,
    },
    /// "Send me the item stored under this hash": a manifest under its
    /// blob's id, or a chunk. Answered with [`Item`](Self::Item) or
    /// [`Missing`](Self::Missing), which carry `request` back.
    Get {
        /// The hash.
        hash: Hash,
        /// The asker's number for the request.
        request: u64,
    },
    /// An item.
    Item {
        /// The hash it is stored under.
        hash: Hash,
        /// The number of the request it answers.
        request: u64,
        /// Its bytes.
        bytes: Vec<u8>,
    },
    /// "I do not have this item; these workers may": the sources and the
    /// pinners of the blobs that use it on the answering replica, at most
    /// [`MISSING_SOURCES`](super::MISSING_SOURCES) of them.
    Missing {
        /// The item's hash.
        hash: Hash,
        /// The number of the request it answers.
        request: u64,
        /// Where the item may still be found.
        sources: Vec<WorkerId>,
    },
}

/// Something the caller should know about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BlobEvent {
    /// Every chunk of the blob is stored here.
    Complete(BlobId),
    /// A source sent an item that does not match its hash. It was dropped.
    Corrupt {
        /// The source.
        from: WorkerId,
        /// The item's hash.
        hash: Hash,
    },
    /// No source can give the item for now: each source of the blobs that
    /// use it answered `missing`, sent it corrupt, or could not be reached.
    /// [`BlobStore::reported`](super::BlobStore::reported) says after
    /// which failure: the waits that began before it end.
    Unavailable(Hash),
    /// A replica confirmed a pin.
    Pinned {
        /// The replica.
        by: WorkerId,
        /// The blob.
        blob: BlobId,
        /// The holder.
        holder: Holder,
        /// The pin's number.
        number: PinNumber,
    },
    /// A replica confirmed an unpin.
    Unpinned {
        /// The replica.
        by: WorkerId,
        /// The blob.
        blob: BlobId,
        /// The holder.
        holder: Holder,
        /// The pin's number.
        number: PinNumber,
    },
}

/// What checking an item against its hash found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Checked {
    /// A chunk.
    Chunk,
    /// The manifest of the blob whose id is the hash.
    Manifest(Manifest),
    /// Neither.
    Corrupt,
}

impl Checked {
    /// Whether it is what is needed.
    pub(super) fn is(&self, need: Need) -> bool {
        match self {
            Self::Chunk => need == Need::Chunk,
            Self::Manifest(_) => need == Need::Manifest,
            Self::Corrupt => false,
        }
    }

    /// Checks `bytes` against `hash`.
    pub fn of(hash: &Hash, bytes: &[u8]) -> Self {
        if chunk_hash(bytes) == *hash {
            return Self::Chunk;
        }
        match Manifest::decode(bytes) {
            Ok(m) if m.id().0 == *hash => Self::Manifest(m),
            _ => Self::Corrupt,
        }
    }
}

/// What a [`BlobStore`](super::BlobStore) asks the caller to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BlobOutput {
    /// Send a message to a peer.
    Send(WorkerId, BlobMessage),
    /// Report an event.
    Event(BlobEvent),
}

/// Where an item stands on one replica.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ItemState {
    /// Stored and checked.
    Have,
    /// Needed by a pinned blob; not asked for right now.
    Want,
    /// Asked for from a source.
    Fetching {
        /// The source.
        from: WorkerId,
        /// The store's tick at which it was asked, or at which the last
        /// piece of the answer arrived.
        since: u64,
        /// The number of the request.
        request: u64,
    },
    /// Neither stored nor needed.
    None,
}
