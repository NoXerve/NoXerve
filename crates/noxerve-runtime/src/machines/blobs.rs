//! The `blobs` state machine: one declared `blob` object on one worker.
//!
//! It wraps the blob store of `noxerve-replication`, which decides what to
//! pull from whom, and keeps what a worker adds to it: the pins this worker
//! made for its holders and where they went, the repair of the replica sets
//! as the view changes, the items that arrive in pieces, the reads that
//! keep a blob here, and when to collect.
//!
//! It holds no item: it knows which ones are stored, and the driver stores,
//! reads, checks and removes them. The outputs of one input come in the
//! order the driver carries them out: items to store or remove, then pins
//! to write, then messages. So a pin is on stable storage before anything
//! that follows from it leaves.
//!
//! One step looks at a bounded number of chunks ([`BlobStore`]): the scan
//! of a large blob goes on with [`Input::Continue`], and its removal with
//! [`Input::Collect`], so that other inputs come between.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use noxerve_machine::Machine;
use noxerve_placement::{GroupSalt, View, WorkerId, place};
use noxerve_replication::blob::{
    BlobConfig, BlobEvent, BlobId, BlobMessage, BlobOutput, BlobStore, Checked, Hash, ItemState,
    Manifest, Storage,
};

/// The time between two rounds of an object ([`Input::Tick`]). It paces
/// only: the machine counts its rounds, and the options' durations become
/// counts at this pace.
pub(crate) const ROUND: Duration = Duration::from_millis(100);

/// The largest item: a chunk, or a manifest of up to 16 MiB (a blob of up
/// to 512 GiB in chunks of 1 MiB).
pub(crate) const MAX_ITEM: usize = 16 << 20;

/// The largest manifest sent inside a `pin` message; a larger one is
/// fetched like a chunk.
const INLINE_MANIFEST: usize = 256 << 10;

/// Every this many ticks of the object, and on every view change, a worker
/// pins its holders' blobs on the members of their replica sets that have
/// not confirmed, and resends unpins.
const REPAIR_TICKS: u64 = 10;

/// How many workers past the replica set a read also asks: those that held
/// the blob before the view changed.
const SPARE: usize = 2;

/// The holder of the pins a read makes on the reading worker.
pub(crate) const READ_HOLDER: &[u8] = b"noxerve/read";

/// What a blob object is declared with, on one worker.
#[derive(Clone, Debug)]
pub(crate) struct Settings {
    /// This worker.
    pub(crate) me: WorkerId,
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
    /// The holder unpinned it; the unpins are still going out.
    pub(crate) unpinning: bool,
    /// The workers the pin went to, that have not confirmed an unpin.
    pub(crate) sent: Vec<WorkerId>,
}

/// A blob's pins, as stable storage keeps them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Pins {
    /// The holders that pin it on this worker.
    pub(crate) holders: Vec<Vec<u8>>,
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
    /// Members a request could not be sent to, or that membership
    /// suspects: their requests go elsewhere at once.
    Unreachable(Vec<WorkerId>),
    /// A round of the object.
    Tick,
    /// Go on with the scans, as [`Output::Continue`] asked.
    Continue,
    /// No write is under way: collect, as [`Output::Collect`] asked, or go
    /// on with it ([`Blobs::is_collecting`]).
    Collect,
    /// A write stored this item: a chunk, or at its end the manifest.
    Stored(Hash),
    /// Pin `blob` for `holder`, a holder of this worker. `manifest` is the
    /// one of the write just stored, or the one stored before, if any.
    Pin {
        /// The blob.
        blob: BlobId,
        /// Its manifest.
        manifest: Option<Manifest>,
        /// The holder.
        holder: Vec<u8>,
    },
    /// Unpin the blob for this holder of this worker.
    Unpin(BlobId, Vec<u8>),
    /// A read of the blob begins; its manifest, if it is stored here.
    Read(BlobId, Option<Manifest>),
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
        /// Where the piece starts.
        offset: u64,
        /// The size of the whole item.
        size: u64,
        /// The piece.
        data: Vec<u8>,
    },
    /// An item that arrived whole was checked, and stored unless it is
    /// corrupt.
    Checked(WorkerId, Hash, Checked),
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
    /// Send a message to a worker.
    Send(WorkerId, BlobMessage),
    /// An item arrived whole, in these pieces: check it, store it unless
    /// it is corrupt, then give [`Input::Checked`].
    Arrived(WorkerId, Hash, Vec<Vec<u8>>),
    /// This worker sent an item that does not match its hash.
    Corrupt(WorkerId),
    /// A manifest or a chunk was stored: reads look again.
    Changed,
    /// A blob is not scanned to its end: give [`Input::Continue`], other
    /// inputs first, for as long as [`Blobs::is_busy`].
    Continue,
    /// Blobs may be due for collection: give [`Input::Collect`] once no
    /// write of a blob is under way, which may have stored items it has
    /// not pinned yet.
    Collect,
}

/// Which items are stored here, and the changes to them the driver has yet
/// to carry out.
#[derive(Clone, Debug, Default)]
struct Index {
    present: BTreeSet<Hash>,
    changes: Vec<Output>,
}

impl Storage for Index {
    /// Nothing: the driver gives the manifest of a blob it has with each
    /// input that may need it, and serves chunks itself.
    fn get(&self, _: &Hash) -> Option<Vec<u8>> {
        None
    }

    fn contains(&self, hash: &Hash) -> bool {
        self.present.contains(hash)
    }

    fn put(&mut self, hash: Hash, bytes: Vec<u8>) {
        if self.present.insert(hash) {
            self.changes.push(Output::Store(hash, bytes));
        }
    }

    fn remove(&mut self, hash: &Hash) {
        if self.present.remove(hash) {
            self.changes.push(Output::Remove(*hash));
        }
    }
}

/// A pin this worker made for one of its holders.
#[derive(Clone, Debug, Default)]
struct Mine {
    unpinning: bool,
    sent: BTreeSet<WorkerId>,
    /// The workers that confirmed the pin in the current view.
    confirmed: BTreeSet<WorkerId>,
}

/// An item arriving in pieces.
#[derive(Clone, Debug)]
struct Assembly {
    size: u64,
    got: u64,
    pieces: Vec<Vec<u8>>,
    /// The object's tick at which the last piece arrived.
    last: u64,
}

/// What an input led to, until it is given in order.
#[derive(Default)]
struct Acts {
    persist: BTreeSet<BlobId>,
    rest: Vec<Output>,
}

/// The `blobs` state machine. See the module documentation.
#[derive(Clone, Debug)]
pub(crate) struct Blobs {
    settings: Settings,
    store: BlobStore<Index>,
    view: View,
    /// This worker's pins, by blob and holder.
    mine: BTreeMap<(BlobId, Vec<u8>), Mine>,
    /// Reads in progress, by blob.
    reads: BTreeMap<BlobId, usize>,
    /// Items arriving, by sender and hash.
    arriving: BTreeMap<(WorkerId, Hash), Assembly>,
    /// The blobs whose pins stable storage holds.
    recorded: BTreeSet<BlobId>,
    /// The blobs whose pins or manifest it failed to take.
    unsaved: BTreeSet<BlobId>,
    /// Items stored that no blob used then, of a write or an answer that
    /// came late: the next collection removes those no blob uses.
    unwanted: BTreeSet<Hash>,
    /// Whether [`Output::Continue`] is given and the scans go on.
    scanning: bool,
    /// The object's ticks at the last repair and the last collection.
    repaired: u64,
    collected: u64,
}

impl Blobs {
    /// The machine of an object, from what an earlier start left; and the
    /// items to remove, which no blob kept here uses: chunks of a write
    /// that did not finish, and copies kept for reads.
    pub(crate) fn new(settings: Settings, restored: Restored) -> (Self, Vec<Output>) {
        let me = settings.me;
        let index = Index {
            present: restored.items,
            changes: Vec::new(),
        };
        let mut store = BlobStore::new(settings.me, settings.config, index);
        let mut mine = BTreeMap::new();
        let mut recorded = BTreeSet::new();
        for (id, (pins, manifest)) in restored.pins {
            recorded.insert(id);
            if pins.holders.is_empty() {
                // Within its grace period when the worker stopped: the
                // grace period starts again.
                let _ = store.pin(id, manifest.clone(), READ_HOLDER, &pins.sources);
                store.unpin(id, READ_HOLDER);
            }
            for holder in &pins.holders {
                let _ = store.pin(id, manifest.clone(), holder, &pins.sources);
            }
            for m in pins.mine {
                mine.insert(
                    (id, m.holder),
                    Mine {
                        unpinning: m.unpinning,
                        sent: m.sent.into_iter().collect(),
                        confirmed: BTreeSet::new(),
                    },
                );
            }
        }
        // The core does not run yet: the scans run to their ends.
        while store.busy() {
            store.scan();
        }
        let present = store.storage().present.iter().copied();
        let unused: Vec<Hash> = present.filter(|h| store.is_unused(h)).collect();
        let index = store.storage_mut();
        for hash in &unused {
            index.remove(hash);
        }
        let changes = std::mem::take(&mut index.changes);
        let blobs = Self {
            settings,
            store,
            view: View::new(0, [me]),
            mine,
            reads: BTreeMap::new(),
            arriving: BTreeMap::new(),
            recorded,
            unsaved: BTreeSet::new(),
            unwanted: BTreeSet::new(),
            scanning: false,
            repaired: 0,
            collected: 0,
        };
        (blobs, changes)
    }

    /// The store, for questions.
    pub(crate) fn store(&self) -> &BlobStore<impl Storage + use<>> {
        &self.store
    }

    /// Whether a blob is not scanned to its end.
    pub(crate) fn is_busy(&self) -> bool {
        self.store.busy()
    }

    /// Whether a collection has more to remove.
    pub(crate) fn is_collecting(&self) -> bool {
        self.store.collecting() || !self.unwanted.is_empty()
    }

    /// The replica set of `id` in the current view.
    pub(crate) fn replica_set(&self, id: BlobId) -> Vec<WorkerId> {
        self.ranked(id, 0)
    }

    /// The replica set of `id`, and `spare` workers past it in the ranking.
    fn ranked(&self, id: BlobId, spare: usize) -> Vec<WorkerId> {
        let k = self.settings.replicas.max(1) + spare;
        let s = &self.settings;
        place(&s.salt, &self.view, &s.domain, &id.0, k)
    }

    /// The pins of `id` as stable storage is to keep them; `None` once
    /// nothing is left of them, or for a blob only read here.
    fn pins(&self, id: BlobId) -> Option<Pins> {
        let holders: Vec<Vec<u8>> = self
            .store
            .holders(id)
            .filter(|h| *h != READ_HOLDER)
            .map(<[u8]>::to_vec)
            .collect();
        let mine: Vec<MyPin> = self
            .mine
            .range((id, Vec::new())..)
            .take_while(|((b, _), _)| *b == id)
            .map(|((_, holder), m)| MyPin {
                holder: holder.clone(),
                unpinning: m.unpinning,
                sent: m.sent.iter().copied().collect(),
            })
            .collect();
        let kept = self.store.keeps(id);
        let unrecorded = holders.is_empty() && !self.recorded.contains(&id);
        if mine.is_empty() && (!kept || unrecorded) {
            return None;
        }
        Some(Pins {
            holders,
            sources: self.store.sources(id).collect(),
            mine,
        })
    }

    /// Takes in what the store asked for.
    fn store_outputs(&mut self, out: Vec<BlobOutput>, acts: &mut Acts) {
        for o in out {
            match o {
                BlobOutput::Send(to, message) => acts.rest.push(Output::Send(to, message)),
                BlobOutput::Event(BlobEvent::Complete(_)) => acts.rest.push(Output::Changed),
                BlobOutput::Event(BlobEvent::Corrupt { from, .. }) => {
                    acts.rest.push(Output::Corrupt(from));
                }
                BlobOutput::Event(BlobEvent::Pinned { by, blob, holder }) => {
                    if let Some(m) = self.mine.get_mut(&(blob, holder))
                        && !m.unpinning
                    {
                        m.confirmed.insert(by);
                        if m.sent.insert(by) {
                            acts.persist.insert(blob);
                        }
                    }
                }
                BlobOutput::Event(BlobEvent::Unpinned { by, blob, holder }) => {
                    let key = (blob, holder);
                    if let Some(m) = self.mine.get_mut(&key)
                        && m.unpinning
                    {
                        m.sent.remove(&by);
                        if m.sent.is_empty() {
                            self.mine.remove(&key);
                        }
                        acts.persist.insert(blob);
                    }
                }
            }
        }
    }

    /// Pins this worker's blobs on the members of their replica sets that
    /// have not confirmed, sends unpins that are still unconfirmed, and
    /// adds the current replica sets to the sources of every blob kept
    /// here.
    fn repair(&mut self, acts: &mut Acts) {
        self.repaired = self.store.ticks();
        for id in std::mem::take(&mut self.unsaved) {
            acts.persist.insert(id);
            if let Some(m) = self.store.manifest(id).map(Manifest::encode) {
                self.store.storage_mut().put(id.0, m);
            }
        }
        let ids: BTreeSet<BlobId> = self.mine.keys().map(|(id, _)| *id).collect();
        for id in ids {
            self.repair_blob(id, acts);
        }
        let kept: Vec<BlobId> = self.store.blobs().collect();
        for id in kept {
            let set = self.replica_set(id);
            self.store.add_sources(id, &set);
        }
    }

    fn repair_blob(&mut self, id: BlobId, acts: &mut Acts) {
        let me = self.settings.me;
        let set = self.replica_set(id);
        let mut sources = set.clone();
        sources.push(me);
        let manifest = self
            .store
            .manifest(id)
            .filter(|m| m.chunks().len() * 32 < INLINE_MANIFEST)
            .cloned();
        let pins = self
            .mine
            .range_mut((id, Vec::new())..)
            .take_while(|((b, _), _)| *b == id);
        for ((_, holder), m) in pins {
            if m.unpinning {
                let targets: BTreeSet<WorkerId> = m
                    .sent
                    .iter()
                    .chain(&set)
                    .copied()
                    .filter(|&w| w != me && self.view.contains(w))
                    .collect();
                for to in targets {
                    if m.sent.insert(to) {
                        acts.persist.insert(id);
                    }
                    acts.rest.push(Output::Send(
                        to,
                        BlobMessage::Unpin {
                            blob: id,
                            holder: holder.clone(),
                        },
                    ));
                }
            } else {
                for &to in &set {
                    if to == me || m.confirmed.contains(&to) {
                        continue;
                    }
                    if m.sent.insert(to) {
                        acts.persist.insert(id);
                    }
                    acts.rest.push(Output::Send(
                        to,
                        BlobMessage::Pin {
                            blob: id,
                            manifest: manifest.clone(),
                            holder: holder.clone(),
                            sources: sources.clone(),
                        },
                    ));
                }
            }
        }
    }

    fn unreachable(&mut self, workers: impl IntoIterator<Item = WorkerId>, acts: &mut Acts) {
        for w in workers {
            let out = self.store.unreachable(w);
            self.store_outputs(out, acts);
        }
    }

    fn view_changed(&mut self, members: Vec<WorkerId>, acts: &mut Acts) {
        let view = View::new(0, members);
        if view.members() == self.view.members() {
            return;
        }
        let left: Vec<WorkerId> = self
            .view
            .members()
            .iter()
            .copied()
            .filter(|&w| !view.contains(w))
            .collect();
        self.view = view;
        for m in self.mine.values_mut() {
            m.confirmed.clear();
        }
        self.repair(acts);
        let out = self.store.view_changed();
        self.store_outputs(out, acts);
        self.unreachable(left, acts);
    }

    fn tick(&mut self, acts: &mut Acts) {
        let out = self.store.tick();
        self.store_outputs(out, acts);
        let now = self.store.ticks();
        let config = self.settings.config;
        let stale = config.timeout_ticks.saturating_mul(2);
        self.arriving
            .retain(|_, a| now.saturating_sub(a.last) < stale);
        if now >= self.repaired + REPAIR_TICKS {
            self.repair(acts);
        }
        if now >= self.collected + (config.grace_ticks / 2).clamp(1, 50) {
            acts.rest.push(Output::Collect);
        }
    }

    /// Takes in a piece of an item this worker asked `from` for. Pieces
    /// come in order; anything else drops what arrived of the item.
    fn piece(
        &mut self,
        from: WorkerId,
        hash: Hash,
        (offset, size): (u64, u64),
        data: Vec<u8>,
        acts: &mut Acts,
    ) {
        let key = (from, hash);
        let now = self.store.ticks();
        if offset == 0 {
            let asked = matches!(
                self.store.item(&hash),
                ItemState::Fetching { from: f, .. } if f == from
            );
            self.arriving.remove(&key);
            if !asked || size > MAX_ITEM as u64 {
                return;
            }
            self.arriving.insert(
                key,
                Assembly {
                    size,
                    got: 0,
                    pieces: Vec::new(),
                    last: now,
                },
            );
        }
        let Some(a) = self.arriving.get_mut(&key) else {
            return;
        };
        let got = a.got + data.len() as u64;
        if a.got != offset || a.size != size || got > size {
            self.arriving.remove(&key);
            return;
        }
        a.got = got;
        a.pieces.push(data);
        a.last = now;
        self.store.touch(from, &hash);
        if got == size
            && let Some(a) = self.arriving.remove(&key)
        {
            acts.rest.push(Output::Arrived(from, hash, a.pieces));
        }
    }

    fn act(&mut self, input: Input, acts: &mut Acts) {
        let me = self.settings.me;
        match input {
            Input::View(members) => self.view_changed(members, acts),
            Input::Unreachable(workers) => self.unreachable(workers, acts),
            Input::Tick => self.tick(acts),
            Input::Continue => {
                let out = self.store.poll();
                self.store_outputs(out, acts);
            }
            Input::Collect => {
                acts.persist.extend(self.store.collect());
                if !self.store.busy() && !self.store.collecting() {
                    for _ in 0..self.settings.config.step.max(1) {
                        let Some(hash) = self.unwanted.pop_first() else {
                            break;
                        };
                        if self.store.is_unused(&hash) {
                            self.store.storage_mut().remove(&hash);
                        }
                    }
                }
                if !self.is_collecting() {
                    self.collected = self.store.ticks();
                }
            }
            Input::Stored(hash) => {
                self.store.storage_mut().present.insert(hash);
                self.store.stored(&hash);
                if self.store.is_unused(&hash) {
                    self.unwanted.insert(hash);
                }
            }
            Input::Pin {
                blob,
                manifest,
                holder,
            } => {
                let mut sources = self.replica_set(blob);
                sources.push(me);
                // Only a manifest of another blob fails, and none is given.
                if self.store.pin(blob, manifest, &holder, &sources).is_ok() {
                    let m = self.mine.entry((blob, holder)).or_default();
                    m.unpinning = false;
                    m.confirmed.clear();
                    acts.persist.insert(blob);
                    let out = self.store.poll();
                    self.store_outputs(out, acts);
                    self.repair_blob(blob, acts);
                }
            }
            Input::Unpin(blob, holder) => {
                self.store.unpin(blob, &holder);
                let key = (blob, holder);
                if let Some(m) = self.mine.get_mut(&key) {
                    m.unpinning = true;
                    m.confirmed.clear();
                    if m.sent.is_empty() {
                        self.mine.remove(&key);
                    }
                }
                acts.persist.insert(blob);
                self.repair_blob(blob, acts);
            }
            Input::Read(blob, manifest) => {
                let sources = self.ranked(blob, SPARE);
                let count = self.reads.entry(blob).or_default();
                *count += 1;
                if *count == 1 {
                    let _ = self.store.pin(blob, manifest, READ_HOLDER, &sources);
                } else {
                    self.store.add_sources(blob, &sources);
                }
                let out = self.store.poll();
                self.store_outputs(out, acts);
            }
            Input::ReadOver(blob) => {
                if let Some(count) = self.reads.get_mut(&blob) {
                    *count -= 1;
                    if *count == 0 {
                        self.reads.remove(&blob);
                        self.store.unpin(blob, READ_HOLDER);
                    }
                }
            }
            Input::Receive(from, message) => {
                if let BlobMessage::Pin { blob, .. } | BlobMessage::Unpin { blob, .. } = &message {
                    acts.persist.insert(*blob);
                }
                let out = self.store.handle(from, message);
                self.store_outputs(out, acts);
            }
            Input::Piece {
                from,
                hash,
                offset,
                size,
                data,
            } => self.piece(from, hash, (offset, size), data, acts),
            Input::Checked(from, hash, item) => {
                if item != Checked::Corrupt {
                    self.store.storage_mut().present.insert(hash);
                    if self.store.is_unused(&hash) {
                        self.unwanted.insert(hash);
                    }
                }
                let out = self.store.checked(from, hash, item);
                self.store_outputs(out, acts);
                acts.rest.push(Output::Changed);
            }
            Input::Lost(hash) => {
                if self.store.storage().contains(&hash) {
                    self.store.lost(&hash);
                    let out = self.store.poll();
                    self.store_outputs(out, acts);
                }
            }
            Input::Unsaved(id) => {
                // What stable storage holds of them is not known.
                self.recorded.insert(id);
                self.unsaved.insert(id);
            }
            Input::Unstored(id) => {
                self.store.storage_mut().present.remove(&id.0);
                self.unsaved.insert(id);
            }
        }
    }
}

impl Machine for Blobs {
    type Input = Input;
    type Output = Output;

    fn step(&mut self, input: Input, out: &mut Vec<Output>) {
        let mut acts = Acts::default();
        self.act(input, &mut acts);
        out.append(&mut self.store.storage_mut().changes);
        for id in acts.persist {
            let pins = self.pins(id);
            let recorded = match &pins {
                Some(_) => {
                    self.recorded.insert(id);
                    true
                }
                None => self.recorded.remove(&id),
            };
            if recorded {
                out.push(Output::Persist(id, pins));
            }
        }
        out.append(&mut acts.rest);
        if !self.store.busy() {
            self.scanning = false;
        } else if !std::mem::replace(&mut self.scanning, true) {
            out.push(Output::Continue);
        }
    }
}

#[cfg(test)]
mod tests {
    use noxerve_machine::law;
    use noxerve_replication::blob::chunk_hash;

    use super::*;

    const CHUNK: u32 = 4;

    fn settings(me: WorkerId) -> Settings {
        Settings {
            me,
            salt: GroupSalt::derive(b"blobs"),
            domain: b"org.example/state/files".to_vec(),
            replicas: 2,
            config: BlobConfig {
                grace_ticks: 4,
                ..BlobConfig::default()
            },
        }
    }

    fn machine(me: WorkerId) -> Blobs {
        let mut m = Blobs::new(settings(me), Restored::default()).0;
        step(&mut m, Input::View(vec![1, 2]));
        m
    }

    fn step(m: &mut Blobs, input: Input) -> Vec<Output> {
        let mut out = Vec::new();
        m.step(input, &mut out);
        out
    }

    fn content() -> (Manifest, Vec<Vec<u8>>) {
        Manifest::split(b"one two three", CHUNK).expect("a manifest")
    }

    fn pin() -> Input {
        Input::Pin {
            blob: content().0.id(),
            manifest: Some(content().0),
            holder: b"a".to_vec(),
        }
    }

    /// The chunks of a write are stored.
    fn write(m: &mut Blobs) {
        for hash in content().0.chunks() {
            assert_eq!(step(m, Input::Stored(*hash)), []);
        }
    }

    #[test]
    fn a_pin_is_written_before_it_is_sent_or_confirmed() {
        let id = content().0.id();
        let mut m = machine(1);
        write(&mut m);
        let out = step(&mut m, pin());
        assert!(matches!(out[0], Output::Store(h, _) if h == id.0));
        assert!(matches!(&out[1], Output::Persist(b, Some(p)) if *b == id
            && p.mine[0].sent == [2] && p.holders == [b"a".to_vec()]));
        assert!(matches!(
            out[2..],
            [Output::Changed, Output::Send(2, BlobMessage::Pin { .. })]
                | [Output::Send(2, BlobMessage::Pin { .. }), Output::Changed]
        ));
        let received = BlobMessage::Pin {
            blob: id,
            manifest: Some(content().0),
            holder: b"a".to_vec(),
            sources: vec![1, 2],
        };
        let out = step(&mut machine(2), Input::Receive(1, received));
        let at = |f: fn(&Output) -> bool| out.iter().position(f).expect("an output");
        let written = at(|o| matches!(o, Output::Persist(_, Some(_))));
        assert!(written < at(|o| matches!(o, Output::Send(1, BlobMessage::Pinned { .. }))));
    }

    #[test]
    fn pins_that_could_not_be_written_are_given_again_at_the_next_repair() {
        let id = content().0.id();
        let mut m = machine(1);
        write(&mut m);
        step(&mut m, pin());
        assert_eq!(step(&mut m, Input::Unsaved(id)), []);
        assert_eq!(step(&mut m, Input::Unstored(id)), []);
        let mut again = Vec::new();
        for _ in 0..REPAIR_TICKS {
            again.extend(step(&mut m, Input::Tick));
        }
        again.retain(|o| *o != Output::Collect);
        assert!(matches!(again[0], Output::Store(h, _) if h == id.0));
        assert!(matches!(&again[1], Output::Persist(b, Some(_)) if *b == id));
    }

    #[test]
    fn pieces_out_of_order_drop_the_item() {
        let mut m = machine(1);
        step(&mut m, pin());
        let hash = content().0.chunks()[0];
        let from = match m.store().item(&hash) {
            ItemState::Fetching { from, .. } => from,
            s => panic!("{s:?}"),
        };
        let piece = |offset, data: &[u8]| Input::Piece {
            from,
            hash,
            offset,
            size: 4,
            data: data.to_vec(),
        };
        assert_eq!(step(&mut m, piece(0, b"on")), []);
        assert_eq!(step(&mut m, piece(3, b" ")), []);
        assert_eq!(step(&mut m, piece(2, b"e ")), []);
        step(&mut m, piece(0, b"on"));
        let whole = vec![b"on".to_vec(), b"e ".to_vec()];
        assert_eq!(
            step(&mut m, piece(2, b"e ")),
            [Output::Arrived(from, hash, whole)]
        );
    }

    #[test]
    fn a_start_removes_the_items_no_blob_uses() {
        let (manifest, chunks) = content();
        let mut items: BTreeSet<Hash> = chunks.iter().map(|c| chunk_hash(c)).collect();
        items.insert(manifest.id().0);
        let stray = chunk_hash(b"stray");
        items.insert(stray);
        let pins = Pins {
            holders: vec![b"a".to_vec()],
            sources: vec![2],
            mine: Vec::new(),
        };
        let restored = Restored {
            items,
            pins: BTreeMap::from([(manifest.id(), (pins, Some(manifest.clone())))]),
        };
        let (m, removed) = Blobs::new(settings(1), restored);
        assert_eq!(removed, [Output::Remove(stray)]);
        assert!(m.store().is_complete(manifest.id()));
    }

    #[test]
    fn the_blobs_machine_obeys_the_laws_of_state_machines() {
        let (manifest, chunks) = content();
        let id = manifest.id();
        let hash = manifest.chunks()[0];
        let mut inputs = vec![
            Input::View(vec![1, 2, 3]),
            pin(),
            Input::Read(id, None),
            Input::Unreachable(vec![2]),
        ];
        for from in [2, 3] {
            inputs.push(Input::Piece {
                from,
                hash,
                offset: 0,
                size: 4,
                data: chunks[0].clone(),
            });
            inputs.push(Input::Checked(from, hash, Checked::Chunk));
            inputs.push(Input::Receive(
                from,
                BlobMessage::Pinned {
                    blob: id,
                    holder: b"a".to_vec(),
                },
            ));
        }
        inputs.extend([
            Input::Stored(hash),
            Input::Continue,
            pin(),
            Input::Lost(hash),
            Input::Unsaved(id),
            Input::View(vec![1, 3]),
        ]);
        inputs.extend(std::iter::repeat_n(Input::Tick, 12));
        inputs.extend([Input::ReadOver(id), Input::Unpin(id, b"a".to_vec())]);
        for by in [2, 3] {
            inputs.push(Input::Receive(
                by,
                BlobMessage::Unpinned {
                    blob: id,
                    holder: b"a".to_vec(),
                },
            ));
        }
        inputs.extend(std::iter::repeat_n(Input::Tick, 12));
        inputs.push(Input::Collect);
        let build = || Blobs::new(settings(1), Restored::default()).0;
        law::determinism(build, &inputs).unwrap();
        law::whole_state(build(), &inputs).unwrap();
        let mut m = build();
        let out: Vec<Output> = inputs.into_iter().flat_map(|i| step(&mut m, i)).collect();
        assert!(out.contains(&Output::Persist(id, None)), "{out:?}");
        assert!(out.contains(&Output::Remove(hash)), "{out:?}");
    }
}
