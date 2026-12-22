//! The `blobs` state machine: one declared `blob` object on one worker.
//!
//! It wraps the blob store of `noxerve-replication`, which decides what to
//! pull from whom, and keeps what a worker adds to it: the pins this worker
//! made for its holders and where they went, the repair of the replica sets
//! as the view changes, the writes that wait for their replica sets to
//! confirm, the items that arrive in pieces, the reads that keep a blob
//! here, and when to collect.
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
use noxerve_placement::{View, WorkerId, place};
use noxerve_replication::blob::{
    BlobEvent, BlobId, BlobMessage, BlobOutput, BlobStore, Checked, Hash, ItemState,
    MISSING_SOURCES, Manifest, PinNumber, Pinner, Storage,
};

mod events;

pub(crate) use events::{Input, MyPin, Output, Pins, Restored, Settings};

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
    /// The pin's number.
    number: PinNumber,
    /// The holder asked for the pin, or a write of its that found the blob
    /// whole.
    asked: bool,
    /// The holder's writes of the blob that are not over: each keeps it
    /// pinned.
    writes: BTreeSet<u64>,
    /// The workers a pin went to, and that may keep one: the number of the
    /// last that each got, or says it keeps.
    sent: BTreeMap<WorkerId, PinNumber>,
    /// The workers that confirmed the pin in the current view.
    confirmed: BTreeSet<WorkerId>,
}

impl Mine {
    /// Whether the pin ended, and its unpins go out.
    fn unpinning(&self) -> bool {
        !self.asked && self.writes.is_empty()
    }
}

/// An item arriving in pieces.
#[derive(Clone, Debug)]
struct Assembly {
    size: u64,
    got: u64,
    pieces: Vec<Vec<u8>>,
}

/// A write that waits for its replica set to confirm its pin.
#[derive(Clone, Debug)]
struct Placing {
    blob: BlobId,
    holder: Vec<u8>,
    /// The members of the set the write began with that are still in the
    /// set, and neither confirmed nor were lost.
    waiting: BTreeSet<WorkerId>,
    /// Whether one of them confirmed.
    confirmed: bool,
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
    /// The replica sets in this view of the blobs pinned or kept here, as
    /// the last repair used them.
    sets: BTreeMap<BlobId, Vec<WorkerId>>,
    /// This worker's pins, by blob and holder.
    mine: BTreeMap<(BlobId, Vec<u8>), Mine>,
    /// The number of the last pin this start made.
    count: u64,
    /// Reads in progress, by blob.
    reads: BTreeMap<BlobId, usize>,
    /// Items arriving, by sender, hash and request.
    arriving: BTreeMap<(WorkerId, Hash, u64), Assembly>,
    /// Writes waiting for their replica sets, by number.
    placing: BTreeMap<u64, Placing>,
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
            let pinned = !pins.pinners.is_empty() || pins.mine.iter().any(|m| !m.unpinning);
            if !pinned {
                // Within its grace period when the worker stopped: the
                // grace period starts again.
                let _ = store.pin(id, manifest.clone(), READ_HOLDER, &pins.sources);
                store.unpin(id, READ_HOLDER);
            }
            for pinner in pins.pinners {
                let _ = store.pin_for(pinner, id, manifest.clone(), &pins.sources);
            }
            for m in pins.mine {
                if m.unpinning && m.sent.is_empty() {
                    continue;
                }
                if !m.unpinning {
                    let _ = store.pin(id, manifest.clone(), &m.holder, &pins.sources);
                }
                mine.insert(
                    (id, m.holder),
                    Mine {
                        number: m.number,
                        asked: !m.unpinning,
                        writes: BTreeSet::new(),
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
            sets: BTreeMap::new(),
            mine,
            count: 0,
            reads: BTreeMap::new(),
            arriving: BTreeMap::new(),
            placing: BTreeMap::new(),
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

    /// Whether write `write` is placed: `None` while a member of its
    /// replica set has neither confirmed its pin nor been lost; then
    /// whether any other worker confirmed it.
    pub(crate) fn placed(&self, write: u64) -> Option<bool> {
        let p = self.placing.get(&write)?;
        p.waiting.is_empty().then_some(p.confirmed)
    }

    /// The members a `missing` answer for `hash` names: the sources and
    /// pinners of the blobs here that use it.
    pub(crate) fn named(&self, hash: &Hash) -> Vec<WorkerId> {
        self.store.named(hash, |w| self.view.contains(w))
    }

    /// Takes in that member `by` confirmed a pin, or was lost: a write
    /// that waited only for it is placed.
    fn placing(&mut self, by: WorkerId, pin: Option<(BlobId, &[u8])>, acts: &mut Acts) {
        let mut placed = false;
        for p in self.placing.values_mut() {
            let ours = pin.is_none_or(|(blob, holder)| p.blob == blob && p.holder == holder);
            if ours && p.waiting.remove(&by) {
                p.confirmed |= pin.is_some();
                placed |= p.waiting.is_empty();
            }
        }
        if placed {
            acts.rest.push(Output::Changed);
        }
    }

    /// Member `by` answered the pin of `blob` with `missing`: it declares
    /// no such `blob` object, and a write that waits for it counts it lost.
    fn unpinnable(&mut self, by: WorkerId, blob: BlobId, acts: &mut Acts) {
        let mut placed = false;
        for p in self.placing.values_mut().filter(|p| p.blob == blob) {
            placed |= p.waiting.remove(&by) && p.waiting.is_empty();
        }
        if placed {
            acts.rest.push(Output::Changed);
        }
    }

    /// The replica set of `id` in the current view.
    pub(crate) fn replica_set(&self, id: BlobId) -> Vec<WorkerId> {
        let known = self.sets.get(&id).cloned();
        known.unwrap_or_else(|| self.ranked(id, 0))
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
        let me = self.settings.me;
        let pinners: Vec<Pinner> = (self.store.pinners(id))
            .filter(|p| p.worker != me)
            .collect();
        let mine: Vec<MyPin> = self
            .mine
            .range((id, Vec::new())..)
            .take_while(|((b, _), _)| *b == id)
            .map(|((_, holder), m)| MyPin {
                holder: holder.clone(),
                number: m.number,
                unpinning: m.unpinning(),
                sent: m.sent.iter().map(|(&w, &n)| (w, n)).collect(),
            })
            .collect();
        let kept = self.store.keeps(id);
        let unrecorded = pinners.is_empty() && !self.recorded.contains(&id);
        if mine.is_empty() && (!kept || unrecorded) {
            return None;
        }
        Some(Pins {
            pinners,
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
                BlobOutput::Event(BlobEvent::Unavailable(hash)) => {
                    let after = self.store.reported(&hash);
                    acts.rest.push(Output::Unavailable(hash, after));
                }
                BlobOutput::Event(BlobEvent::Corrupt { from, .. }) => {
                    acts.rest.push(Output::Corrupt(from));
                }
                BlobOutput::Event(BlobEvent::Pinned {
                    by,
                    blob,
                    holder,
                    number,
                }) => {
                    let Some(m) = self.mine.get_mut(&(blob, holder.clone())) else {
                        // A pin that ended, kept since its `pin` came late:
                        // it ends there too. Nothing is kept about it here,
                        // so that nobody fills this worker by naming pins.
                        let ended = BlobMessage::Unpin {
                            blob,
                            holder,
                            number,
                        };
                        acts.rest.push(Output::Send(by, ended));
                        continue;
                    };
                    if m.sent.insert(by, number) != Some(number) {
                        acts.persist.insert(blob);
                    }
                    if !m.unpinning() && number == m.number {
                        m.confirmed.insert(by);
                        self.placing(by, Some((blob, &holder)), acts);
                    } else {
                        m.confirmed.remove(&by);
                    }
                }
                BlobOutput::Event(BlobEvent::Unpinned {
                    by,
                    blob,
                    holder,
                    number,
                }) => {
                    let key = (blob, holder);
                    if let Some(m) = self.mine.get_mut(&key)
                        && m.sent.get(&by) == Some(&number)
                    {
                        // Also after the holder pinned the blob again, if no
                        // pin of the new number went to `by`.
                        m.sent.remove(&by);
                        m.confirmed.remove(&by);
                        if m.unpinning() && m.sent.is_empty() {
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
        let mine: BTreeSet<BlobId> = self.mine.keys().map(|(id, _)| *id).collect();
        let kept: BTreeSet<BlobId> = self.store.blobs().collect();
        // Ranked once a view: a repair in which nothing changed ranks
        // nobody.
        let mut known = std::mem::take(&mut self.sets);
        for &id in mine.union(&kept) {
            let set = known.remove(&id).unwrap_or_else(|| self.ranked(id, 0));
            self.sets.insert(id, set);
        }
        for id in mine {
            self.repair_blob(id, None, acts);
        }
        for id in kept {
            self.store.add_sources(id, &self.sets[&id]);
        }
    }

    /// Sends the pins of `id` that a member of its set has not confirmed,
    /// and its unpins that are not confirmed: to `only`, if given.
    fn repair_blob(&mut self, id: BlobId, only: Option<WorkerId>, acts: &mut Acts) {
        let me = self.settings.me;
        let set = self.replica_set(id);
        let pins = || {
            (self.mine.range((id, Vec::new())..))
                .take_while(|((b, _), _)| *b == id)
                .map(|(_, m)| m)
        };
        let done = |m: &Mine| {
            let confirmed = |w: &WorkerId| *w == me || m.confirmed.contains(w);
            !m.unpinning() && set.iter().all(confirmed)
        };
        if pins().all(done) {
            return;
        }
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
            if m.unpinning() {
                let targets = (m.sent.iter())
                    .filter(|(w, _)| self.view.contains(**w) && only.is_none_or(|o| o == **w));
                for (&to, &number) in targets {
                    acts.rest.push(Output::Send(
                        to,
                        BlobMessage::Unpin {
                            blob: id,
                            holder: holder.clone(),
                            number,
                        },
                    ));
                }
            } else {
                for &to in &set {
                    if to == me || m.confirmed.contains(&to) || only.is_some_and(|o| o != to) {
                        continue;
                    }
                    if m.sent.insert(to, m.number) != Some(m.number) {
                        acts.persist.insert(id);
                    }
                    acts.rest.push(Output::Send(
                        to,
                        BlobMessage::Pin {
                            blob: id,
                            manifest: manifest.clone(),
                            holder: holder.clone(),
                            number: m.number,
                            sources: sources.clone(),
                        },
                    ));
                }
            }
        }
    }

    /// Pins `blob` for `holder`, for the reason that `add` notes.
    fn pin(
        &mut self,
        blob: BlobId,
        manifest: Option<Manifest>,
        holder: Vec<u8>,
        add: impl FnOnce(&mut Mine),
        acts: &mut Acts,
    ) {
        let mut sources = self.replica_set(blob);
        sources.push(self.settings.me);
        // Only a manifest of another blob fails, and none is given.
        if self.store.pin(blob, manifest, &holder, &sources).is_err() {
            return;
        }
        let m = self.mine.entry((blob, holder)).or_default();
        if m.unpinning() {
            self.count += 1;
            m.number = PinNumber {
                incarnation: self.settings.incarnation,
                count: self.count,
            };
        }
        add(m);
        m.confirmed.clear();
        acts.persist.insert(blob);
        let out = self.store.poll();
        self.store_outputs(out, acts);
        self.repair_blob(blob, None, acts);
    }

    /// Takes back a reason to pin `blob` for `holder`, as `drop` notes, and
    /// ends the pin if none is left.
    fn unpin(
        &mut self,
        blob: BlobId,
        holder: Vec<u8>,
        drop: impl FnOnce(&mut Mine),
        acts: &mut Acts,
    ) {
        let key = (blob, holder);
        if let Some(m) = self.mine.get_mut(&key) {
            drop(m);
            if !m.unpinning() {
                return;
            }
            m.confirmed.clear();
            if m.sent.is_empty() {
                self.mine.remove(&key);
            }
        }
        self.store.unpin(blob, &key.1);
        acts.persist.insert(blob);
        self.repair_blob(blob, None, acts);
    }

    /// The pins and unpins sent to `to` that it has not confirmed may not
    /// have reached it: a link to it closed, or membership began to
    /// suspect it. They are sent again, as requests for items are.
    fn resend_pins(&mut self, to: WorkerId, acts: &mut Acts) {
        let unconfirmed = |m: &Mine| m.sent.contains_key(&to) && !m.confirmed.contains(&to);
        let blobs: BTreeSet<BlobId> = (self.mine.iter())
            .filter(|(_, m)| unconfirmed(m))
            .map(|((id, _), _)| *id)
            .collect();
        for id in blobs {
            self.repair_blob(id, Some(to), acts);
        }
    }

    /// The replica sets changed: a write no longer waits for a member that
    /// left the set of its blob. A member that joined the set is pinned by
    /// the repair, but the write does not wait for it.
    fn regroup(&mut self, acts: &mut Acts) {
        let sets: Vec<(u64, Vec<WorkerId>)> = (self.placing.iter())
            .map(|(&write, p)| (write, self.replica_set(p.blob)))
            .collect();
        let mut placed = false;
        for (write, set) in sets {
            let Some(p) = self.placing.get_mut(&write) else {
                continue;
            };
            let waited = !p.waiting.is_empty();
            p.waiting.retain(|w| set.contains(w));
            placed |= waited && p.waiting.is_empty();
        }
        if placed {
            acts.rest.push(Output::Changed);
        }
    }

    /// Members lost: a request or a pin could not be sent to them, or, if
    /// `gone`, membership declared them dead or gone.
    fn unreachable(&mut self, workers: Vec<WorkerId>, gone: bool, acts: &mut Acts) {
        for w in workers {
            self.placing(w, None, acts);
            let out = match gone {
                true => self.store.gone(w),
                false => self.store.unreachable(w),
            };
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
        self.sets.clear();
        for m in self.mine.values_mut() {
            m.confirmed.clear();
        }
        self.repair(acts);
        self.regroup(acts);
        let out = self.store.view_changed();
        self.store_outputs(out, acts);
        self.unreachable(left, true, acts);
    }

    fn tick(&mut self, acts: &mut Acts) {
        let out = self.store.tick();
        self.store_outputs(out, acts);
        let now = self.store.ticks();
        let config = self.settings.config;
        // An item arrives only while the request for it is out to its
        // sender: the rest of one moved on is dropped.
        let store = &self.store;
        self.arriving.retain(|(from, hash, request), _| {
            matches!(store.item(hash), ItemState::Fetching { from: f, request: r, .. }
                if (f, r) == (*from, *request))
        });
        if now >= self.repaired + REPAIR_TICKS {
            self.repair(acts);
        }
        if now >= self.collected + (config.grace_ticks / 2).clamp(1, 50) {
            acts.rest.push(Output::Collect);
        }
    }

    /// Takes in a piece of the answer of `from` to request `request` for
    /// `hash`. The pieces of each answer are kept apart, and only those of
    /// the request out are kept. They come in order on one link: an answer
    /// that does not, or is larger than an item may be, fails its check.
    fn piece(
        &mut self,
        (from, hash, request): (WorkerId, Hash, u64),
        (offset, size): (u64, u64),
        data: Vec<u8>,
        acts: &mut Acts,
    ) {
        let key = (from, hash, request);
        let asked = matches!(
            self.store.item(&hash),
            ItemState::Fetching { from: f, request: r, .. } if (f, r) == (from, request)
        );
        if offset == 0 {
            self.arriving.remove(&key);
            if !asked {
                return;
            }
            if size > MAX_ITEM as u64 {
                let out = self.store.checked(from, hash, request, Checked::Corrupt);
                self.store_outputs(out, acts);
                return;
            }
            self.arriving.insert(
                key,
                Assembly {
                    size,
                    got: 0,
                    pieces: Vec::new(),
                },
            );
        }
        let Some(a) = self.arriving.get_mut(&key) else {
            return;
        };
        let got = a.got + data.len() as u64;
        if a.got != offset || a.size != size || got > size {
            self.arriving.remove(&key);
            if asked {
                let out = self.store.checked(from, hash, request, Checked::Corrupt);
                self.store_outputs(out, acts);
            }
            return;
        }
        a.got = got;
        a.pieces.push(data);
        self.store.touch(from, &hash, request);
        if got == size
            && let Some(a) = self.arriving.remove(&key)
        {
            acts.rest
                .push(Output::Arrived(from, hash, request, a.pieces));
        }
    }

    fn act(&mut self, input: Input, acts: &mut Acts) {
        match input {
            Input::View(members) => self.view_changed(members, acts),
            Input::Unreachable(workers) => self.unreachable(workers, false, acts),
            Input::Closed(workers) => {
                for w in workers {
                    let out = self.store.resend(w);
                    self.store_outputs(out, acts);
                    self.resend_pins(w, acts);
                }
            }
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
            } => self.pin(blob, manifest, holder, |m| m.asked = true, acts),
            Input::Written {
                write,
                manifest,
                holder,
            } => {
                let blob = manifest.id();
                let writes = |m: &mut Mine| {
                    m.writes.insert(write);
                };
                self.pin(blob, Some(manifest), holder.clone(), writes, acts);
                let me = self.settings.me;
                let set = self.replica_set(blob).into_iter().filter(|&w| w != me);
                let placing = Placing {
                    blob,
                    holder,
                    waiting: set.collect(),
                    confirmed: false,
                };
                if placing.waiting.is_empty() {
                    acts.rest.push(Output::Changed);
                }
                self.placing.insert(write, placing);
            }
            Input::WriteOver {
                write,
                blob,
                holder,
                stored,
            } => {
                self.placing.remove(&write);
                let whole = stored && self.store.is_settled(blob);
                let over = |m: &mut Mine| {
                    m.writes.remove(&write);
                    m.asked |= whole;
                };
                self.unpin(blob, holder, over, acts);
                acts.rest.push(Output::WriteOver(write, whole));
            }
            Input::Unpin(blob, holder) => self.unpin(blob, holder, |m| m.asked = false, acts),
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
            Input::Wait(hash) => {
                self.store.renew(&hash);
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
            Input::Receive(from, mut message) => {
                if let BlobMessage::Pin { blob, .. } | BlobMessage::Unpin { blob, .. } = &message {
                    acts.persist.insert(*blob);
                }
                // The names outside the view are dropped, then the first
                // that a `missing` may name are kept.
                if let BlobMessage::Missing {
                    hash,
                    request,
                    sources,
                } = &mut message
                {
                    sources.retain(|&w| self.view.contains(w));
                    sources.truncate(MISSING_SOURCES);
                    // A worker without this blob object answers a pin so,
                    // with request 0; any other answers a `get`.
                    if *request == 0 {
                        self.unpinnable(from, BlobId(*hash), acts);
                    }
                }
                let out = self.store.handle(from, message);
                self.store_outputs(out, acts);
            }
            Input::Piece {
                from,
                hash,
                request,
                offset,
                size,
                data,
            } => self.piece((from, hash, request), (offset, size), data, acts),
            Input::Checked(from, hash, request, item) => {
                if item != Checked::Corrupt {
                    self.store.storage_mut().present.insert(hash);
                    if self.store.is_unused(&hash) {
                        self.unwanted.insert(hash);
                    }
                }
                let out = self.store.checked(from, hash, request, item);
                self.store_outputs(out, acts);
                acts.rest.push(Output::Changed);
            }
            Input::Unkept(from, hash, request) => {
                let out = self.store.unkept(from, hash, request);
                self.store_outputs(out, acts);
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
mod tests;
