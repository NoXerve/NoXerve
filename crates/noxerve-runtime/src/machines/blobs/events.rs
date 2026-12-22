//! What goes into the machine and what comes out: its settings, the pins
//! and items restored at the start, inputs and outputs.

use std::collections::{BTreeMap, BTreeSet};

use noxerve_placement::{GroupSalt, WorkerId};
use noxerve_replication::Incarnation;
use noxerve_replication::blob::{
    BlobConfig, BlobId, BlobMessage, Checked, Hash, Manifest, PinNumber, Pinner,
};

/// What a blob object is declared with, on one worker.
#[derive(Clone, Debug)]
pub(crate) struct Settings {
    /// This worker.
    pub(crate) me: WorkerId,
    /// Its incarnation, for the numbers of its pins.
    pub(crate) incarnation: Incarnation,
    /// The group's placement salt.
    pub(crate) salt: GroupSalt,
    /// The placement domain of the object.
    pub(crate) domain: Vec<u8>,
    /// The replicas of each blob.
    pub(crate) replicas: usize,
    /// The store's limits.
    pub(crate) config: BlobConfig,
}

/// A pin this worker made for one of its holders, as stable storage keeps
/// it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MyPin {
    /// The holder.
    pub(crate) holder: Vec<u8>,
    /// Its number.
    pub(crate) number: PinNumber,
    /// The holder unpinned it; the unpins are still going out.
    pub(crate) unpinning: bool,
    /// The workers a pin went to, that have not confirmed an unpin, each
    /// with the number of the last pin it got.
    pub(crate) sent: Vec<(WorkerId, PinNumber)>,
}

/// A blob's pins, as stable storage keeps them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Pins {
    /// The other workers' holders that pin it on this worker.
    pub(crate) pinners: Vec<Pinner>,
    /// Where it is pulled from.
    pub(crate) sources: Vec<WorkerId>,
    /// This worker's own pins.
    pub(crate) mine: Vec<MyPin>,
}

/// What an earlier start of the worker left in stable storage.
#[derive(Clone, Debug, Default)]
pub(crate) struct Restored {
    /// The items stored.
    pub(crate) items: BTreeSet<Hash>,
    /// The pins of each blob, with its manifest if that is stored.
    pub(crate) pins: BTreeMap<BlobId, (Pins, Option<Manifest>)>,
}

/// One input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Input {
    /// The members of the view, as they are now.
    View(Vec<WorkerId>),
    /// Members a request or a pin could not be sent to: those requests go
    /// elsewhere, and a write does not wait for them. Members that leave
    /// the view are lost the same way, and are no source any more.
    Unreachable(Vec<WorkerId>),
    /// Members whose answers may not come: a link to them closed, or
    /// membership began to suspect them. The items asked of them are asked
    /// again, of the best source now, and the pins and unpins they have
    /// not confirmed are sent to them again.
    Closed(Vec<WorkerId>),
    /// A round of the object.
    Tick,
    /// Go on with the scans, as [`Output::Continue`] asked.
    Continue,
    /// No write is under way: collect, as [`Output::Collect`] asked, or go
    /// on with it ([`Blobs::is_collecting`](super::Blobs::is_collecting)).
    Collect,
    /// A write stored this item: a chunk, or at its end the manifest.
    Stored(Hash),
    /// Pin `blob` for `holder`, a holder of this worker.
    Pin {
        /// The blob.
        blob: BlobId,
        /// Its manifest, if it is stored.
        manifest: Option<Manifest>,
        /// The holder.
        holder: Vec<u8>,
    },
    /// A write stored every item of the blob: pin it for `holder` until the
    /// write is over.
    Written {
        /// The write, by a number no other write of this start has.
        write: u64,
        /// The blob's manifest.
        manifest: Manifest,
        /// The holder.
        holder: Vec<u8>,
    },
    /// The write is over. If its pin was stored and the blob is whole, the
    /// holder keeps it pinned; if not, the write's own pin ends, and no
    /// other. [`Output::WriteOver`] says which.
    WriteOver {
        /// The write.
        write: u64,
        /// The blob.
        blob: BlobId,
        /// The holder.
        holder: Vec<u8>,
        /// Whether what [`Input::Written`] led to was stored.
        stored: bool,
    },
    /// Unpin the blob for this holder of this worker.
    Unpin(BlobId, Vec<u8>),
    /// A read of the blob begins; its manifest, if it is stored here.
    Read(BlobId, Option<Manifest>),
    /// A read waits for this item: if it was reported unavailable, ask its
    /// sources once more.
    Wait(Hash),
    /// A read of the blob ended.
    ReadOver(BlobId),
    /// A message came, other than a `get` or an item. A `pin` carries the
    /// manifest stored here if it came without one.
    Receive(WorkerId, BlobMessage),
    /// A piece of an item came.
    Piece {
        /// From this worker.
        from: WorkerId,
        /// The item.
        hash: Hash,
        /// The number of the request it answers.
        request: u64,
        /// Where the piece starts.
        offset: u64,
        /// The size of the whole item.
        size: u64,
        /// The piece.
        data: Vec<u8>,
    },
    /// An item that arrived whole, answering the request with this
    /// number, was checked, and stored unless it is corrupt.
    Checked(WorkerId, Hash, u64, Checked),
    /// An item that arrived whole, answering the request with this
    /// number, could not be stored.
    Unkept(WorkerId, Hash, u64),
    /// An item stored here is gone or damaged.
    Lost(Hash),
    /// The blob's pins could not be written or removed: they are given
    /// again at the next repair.
    Unsaved(BlobId),
    /// The blob's manifest could not be stored: it is given again at the
    /// next repair.
    Unstored(BlobId),
}

/// One output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Output {
    /// Store this item, a manifest.
    Store(Hash, Vec<u8>),
    /// Remove this item.
    Remove(Hash),
    /// Write the blob's pins to stable storage, or remove them.
    Persist(BlobId, Option<Pins>),
    /// This write is over: whether it left the blob whole and pinned.
    WriteOver(u64, bool),
    /// Send a message to a worker.
    Send(WorkerId, BlobMessage),
    /// An item arrived whole, answering the request with this number, in
    /// these pieces: check it, store it unless it is corrupt, then give
    /// [`Input::Checked`].
    Arrived(WorkerId, Hash, u64, Vec<Vec<u8>>),
    /// This worker sent an item that does not match its hash.
    Corrupt(WorkerId),
    /// A manifest or a chunk was stored, or a write placed: reads and
    /// writes look again.
    Changed,
    /// No source can give this item for now: every source failed it after
    /// failure number `after` of [`BlobStore::failures`]. The reads that
    /// began to wait for it no later than that failure end.
    Unavailable(Hash, u64),
    /// A blob is not scanned to its end: give [`Input::Continue`], other
    /// inputs first, for as long as [`Blobs::is_busy`](super::Blobs::is_busy).
    Continue,
    /// Blobs may be due for collection: give [`Input::Collect`] once no
    /// write of a blob is under way, which may have stored items it has
    /// not pinned yet.
    Collect,
}
