//! State kind `map`: a coordination-free, delta-state CRDT map.
//!
//! Keys and values are opaque bytes. Every entry carries a [`Tag`]: the
//! writer's Lamport counter ([`lamport`](crate::lamport)), its [`WorkerId`]
//! and its [`Incarnation`]; and a [`Premise`]: the tag of the register value
//! whose read the write depends on, or the zero tag. On merge, the entry
//! with the larger premise wins, key by key, then the one with the larger
//! tag (last writer wins). Merging is commutative, associative and
//! idempotent, so replicas that have received the same writes hold the same
//! map, whatever the order, duplication or batching of delivery.
//!
//! No clock decides the winner. Each replica's counter takes in the
//! counters of every entry it merges, so a write made after its writer saw
//! another write has a larger counter and wins. Writes that did not see each
//! other are concurrent; the larger counter wins, then the larger writer,
//! then the larger incarnation. A tag names one write: a writer's counter
//! grows within an incarnation, and a restarted writer has a new one.
//!
//! # Writes that depend on a register read
//!
//! The counter orders a key's writes by what each writer had merged of the
//! map. A write whose value comes from a register read depends on that read
//! too, and the map cannot see it: a writer that read a newer register value
//! than the one the key's entry was made from, but merged nothing newer of
//! the map, writes with a smaller counter, and its write would lose. So such
//! a write names the read's tag as its premise ([`MapReplica::put_after`]),
//! and the key's writes are ordered by premise first: a register's tags
//! follow its linearization, so the write made from the newer register
//! value wins on every replica. A write names its premise, or none:
//!
//! - [`MapReplica::put`] and [`MapReplica::remove`] name none. They depend
//!   only on what the replica merged, so they take the premise of the entry
//!   the replica holds for the key, and win over it.
//! - [`MapReplica::put_after`] and [`MapReplica::remove_after`] name a
//!   premise. If the replica holds an entry for the key under a larger
//!   premise, the write was made from an older register value than that
//!   entry: it changes nothing and returns [`Outcome::Superseded`], so its
//!   caller learns of it. Otherwise it takes the premise it names and wins
//!   over the entry held.
//!
//! The premises named for one key are tags of one register: tags of two
//! registers have no common order.
//!
//! # Optimal deltas and the inflation filter
//!
//! The map's join-irreducible parts are single entries `{key ↦ entry}`:
//! every map is the join of its entries, and none of them is the join of
//! others. The optimal delta [`Map::delta`]`(a, b)` is the set of `a`'s
//! entries that `b` does not already hold or beat: Δ(a, b) ⊔ b = a ⊔ b,
//! and no smaller delta does that. [`Map::merge`] returns exactly the
//! entries that strictly changed the map, so a duplicate delivery returns
//! nothing, and only real changes are passed on (to watchers, for example).
//! Entries are independent of each other, so a map delta may be merged
//! into any state: it needs no base.
//!
//! # Tombstones
//!
//! [`MapReplica::remove`] keeps the key with a tombstone (an entry with no
//! value) so that the removal wins over older writes that arrive later.
//! Tombstones are never dropped. Dropping one is safe only once no replica
//! can still deliver an older write for that key, and knowing that needs
//! every replica of the set to confirm it has merged the tombstone: an
//! agreement that a coordination-free map does not have and must not wait
//! for. A tombstone costs its key, its tag and its premise; it holds no
//! value.

use std::collections::BTreeMap;

use noxerve_placement::WorkerId;

use crate::Incarnation;
use crate::lamport::Clock;
use crate::register;

/// Number of buckets in a [`Digest`].
pub const BUCKETS: usize = 64;

/// Orders writes to the same key that name the same [`Premise`]: by
/// counter, then by writer, then by incarnation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Tag {
    /// The writer's Lamport counter when it wrote.
    pub counter: u64,
    /// The writer, which breaks ties between equal counters.
    pub writer: WorkerId,
    /// The writer's incarnation, which breaks ties between its lifetimes.
    pub incarnation: Incarnation,
}

/// The premise of a write: the tag of the register value whose read
/// the write depends on. Premises order a key's writes before their
/// [`Tag`]s do. The zero tag, that of a register never written, is the
/// least premise: the premise of a write that depends on no register.
pub type Premise = register::Tag;

/// One key's current entry: a value, or a tombstone. The [`Premise`] it
/// names is kept beside it, in the [`Map`] or [`Delta`] that holds it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Entry {
    /// Which write it is.
    pub tag: Tag,
    /// The value; `None` is a tombstone left by a removal.
    pub value: Option<Vec<u8>>,
}

/// An entry with the premise it names: what a map holds under a key, and
/// the unit its order compares.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Held {
    premise: Premise,
    entry: Entry,
}

impl Held {
    /// Whether `self` replaces `other` on merge: the larger premise wins,
    /// then the larger tag. Two entries with the same tag come from the same
    /// write, so their premises and values are equal; if they are not, the
    /// larger value wins, which keeps merge a total, deterministic rule.
    fn beats(&self, other: &Held) -> bool {
        (self.premise, self.entry.tag, &self.entry.value)
            > (other.premise, other.entry.tag, &other.entry.value)
    }

    /// 128-bit hash of the key, tag, value and premise, for digests. The
    /// zero premise adds nothing, so an entry that names no premise hashes
    /// as it would without one.
    fn hash(&self, key: &[u8]) -> u128 {
        let Entry { tag, value } = &self.entry;
        let mut h = blake3::Hasher::new_derive_key("noxerve 2026 map entry");
        h.update(&(key.len() as u64).to_be_bytes());
        h.update(key);
        h.update(&tag.counter.to_be_bytes());
        h.update(&tag.writer.to_be_bytes());
        h.update(&tag.incarnation.to_be_bytes());
        match value {
            None => {
                h.update(&[0]);
            }
            Some(v) => {
                h.update(&[1]);
                h.update(&(v.len() as u64).to_be_bytes());
                h.update(v);
            }
        }
        let c = &self.premise;
        if *c != Premise::default() {
            for n in [
                c.stamp.epoch,
                c.stamp.sequence,
                c.writer,
                c.incarnation,
                c.op,
            ] {
                h.update(&n.to_be_bytes());
            }
        }
        let bytes = h.finalize();
        u128::from_be_bytes(bytes.as_bytes()[..16].try_into().expect("16 bytes"))
    }
}

/// Which digest bucket a key belongs to.
fn bucket_of(key: &[u8]) -> usize {
    let h = blake3::Hasher::new_derive_key("noxerve 2026 map bucket")
        .update(key)
        .finalize();
    h.as_bytes()[0] as usize % BUCKETS
}

/// A set of entries to merge into a map: the result of a local write, or
/// what anti-entropy found missing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Delta {
    entries: BTreeMap<Vec<u8>, Held>,
}

impl Delta {
    /// Whether the delta holds no entries.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Number of entries, tombstones included.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// The entries, tombstones included, ordered by key, without their
    /// premises. A copy of the delta made from these alone loses the
    /// premises: [`with_premises`](Self::with_premises) gives both.
    pub fn entries(&self) -> impl Iterator<Item = (&[u8], &Entry)> {
        self.entries.iter().map(|(k, h)| (k.as_slice(), &h.entry))
    }

    /// The entries, tombstones included, ordered by key, each with the
    /// premise it names.
    pub fn with_premises(&self) -> impl Iterator<Item = (&[u8], Premise, &Entry)> {
        self.entries
            .iter()
            .map(|(k, h)| (k.as_slice(), h.premise, &h.entry))
    }

    /// The entry under `key`, if the delta holds one.
    pub fn get(&self, key: &[u8]) -> Option<&Entry> {
        self.entries.get(key).map(|h| &h.entry)
    }

    /// The premise of the entry under `key`, if the delta holds one.
    pub fn premise(&self, key: &[u8]) -> Option<Premise> {
        self.entries.get(key).map(|h| h.premise)
    }

    /// Adds an entry that names no premise, keeping the winner if the key
    /// is already present.
    pub fn insert(&mut self, key: Vec<u8>, entry: Entry) {
        self.insert_with(key, Premise::default(), entry);
    }

    /// Adds an entry that names `premise`, keeping the winner if the key is
    /// already present.
    pub fn insert_with(&mut self, key: Vec<u8>, premise: Premise, entry: Entry) {
        self.put_held(key, Held { premise, entry });
    }

    fn put_held(&mut self, key: Vec<u8>, held: Held) {
        match self.entries.get_mut(&key) {
            Some(old) if !held.beats(old) => {}
            Some(old) => *old = held,
            None => {
                self.entries.insert(key, held);
            }
        }
    }
}

/// A summary of a map for anti-entropy: one 128-bit hash per bucket of keys.
///
/// Two maps whose digests agree on a bucket hold the same entries in it,
/// except with negligible probability.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Digest {
    buckets: Vec<u128>,
}

impl Digest {
    /// The per-bucket hashes; [`BUCKETS`] of them.
    pub fn buckets(&self) -> &[u128] {
        &self.buckets
    }

    /// A digest from its per-bucket hashes, as a peer sent them. A digest
    /// of the wrong size differs from every map in every bucket.
    pub fn from_buckets(buckets: Vec<u128>) -> Self {
        Self { buckets }
    }
}

/// The replicated state of one map: the CRDT itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Map {
    entries: BTreeMap<Vec<u8>, Held>,
    /// XOR of the hashes of the entries in each bucket, kept up to date on
    /// every change.
    buckets: [u128; BUCKETS],
}

impl Default for Map {
    fn default() -> Self {
        Self {
            entries: BTreeMap::new(),
            buckets: [0; BUCKETS],
        }
    }
}

impl Map {
    /// An empty map.
    pub fn new() -> Self {
        Self::default()
    }

    /// The value under `key`, if present and not removed.
    pub fn get(&self, key: &[u8]) -> Option<&[u8]> {
        self.entries.get(key)?.entry.value.as_deref()
    }

    /// The entry under `key`, tombstones included.
    pub fn entry(&self, key: &[u8]) -> Option<&Entry> {
        self.entries.get(key).map(|h| &h.entry)
    }

    /// The premise of the entry under `key`, tombstones included.
    pub fn premise(&self, key: &[u8]) -> Option<Premise> {
        self.entries.get(key).map(|h| h.premise)
    }

    /// The entries, tombstones included, ordered by key, without their
    /// premises: the map's join-irreducible parts are these with their
    /// premises, [`with_premises`](Self::with_premises).
    pub fn entries(&self) -> impl Iterator<Item = (&[u8], &Entry)> {
        self.entries.iter().map(|(k, h)| (k.as_slice(), &h.entry))
    }

    /// The entries, tombstones included, ordered by key, each with the
    /// premise it names: the map's join-irreducible parts.
    pub fn with_premises(&self) -> impl Iterator<Item = (&[u8], Premise, &Entry)> {
        self.entries
            .iter()
            .map(|(k, h)| (k.as_slice(), h.premise, &h.entry))
    }

    /// The present keys and values, ordered by key.
    pub fn iter(&self) -> impl Iterator<Item = (&[u8], &[u8])> {
        self.entries
            .iter()
            .filter_map(|(k, h)| Some((k.as_slice(), h.entry.value.as_deref()?)))
    }

    /// Up to `limit` present keys that start with `prefix`, in ascending
    /// byte order, after `after` if given (not included); and whether more
    /// such keys follow. Tombstones are skipped.
    pub fn keys(&self, prefix: &[u8], after: Option<&[u8]>, limit: usize) -> (Vec<Vec<u8>>, bool) {
        use std::ops::Bound;
        let start = match after {
            Some(a) if a >= prefix => Bound::Excluded(a.to_vec()),
            _ => Bound::Included(prefix.to_vec()),
        };
        let mut present = self
            .entries
            .range((start, Bound::Unbounded))
            .take_while(|(k, _)| k.starts_with(prefix))
            .filter(|(_, h)| h.entry.value.is_some())
            .map(|(k, _)| k.clone());
        let keys: Vec<Vec<u8>> = present.by_ref().take(limit).collect();
        let more = present.next().is_some();
        (keys, more)
    }

    /// Number of present keys.
    pub fn len(&self) -> usize {
        self.iter().count()
    }

    /// Whether no key is present.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Number of tombstones kept.
    pub fn tombstones(&self) -> usize {
        self.entries
            .values()
            .filter(|h| h.entry.value.is_none())
            .count()
    }

    /// Merges one entry. Returns whether it changed the map.
    fn merge_held(&mut self, key: &[u8], held: &Held) -> bool {
        let bucket = bucket_of(key);
        match self.entries.get_mut(key) {
            Some(old) if !held.beats(old) => false,
            Some(old) => {
                self.buckets[bucket] ^= old.hash(key) ^ held.hash(key);
                *old = held.clone();
                true
            }
            None => {
                self.buckets[bucket] ^= held.hash(key);
                self.entries.insert(key.to_vec(), held.clone());
                true
            }
        }
    }

    /// Merges a delta (or another map's [`to_delta`](Self::to_delta)).
    /// Returns the entries that strictly changed the map: those it did not
    /// hold and that beat what it held. That is the optimal delta of the
    /// incoming entries over the map as it was, `Δ(delta, self)`; a delta
    /// merged a second time returns nothing.
    pub fn merge(&mut self, delta: &Delta) -> Delta {
        Delta {
            entries: delta
                .entries
                .iter()
                .filter(|(k, h)| self.merge_held(k, h))
                .map(|(k, h)| (k.clone(), h.clone()))
                .collect(),
        }
    }

    /// The optimal delta Δ(self, base): the entries of `self` that `base`
    /// lacks, or holds with an entry they beat. Merged into `base`, it
    /// gives `self ⊔ base`, and it is the smallest delta that does: each
    /// of its entries is needed, and any delta `c` with `c ⊔ base = self ⊔
    /// base` holds an entry at least as large under each of its keys.
    pub fn delta(&self, base: &Map) -> Delta {
        Delta {
            entries: self
                .entries
                .iter()
                .filter(|(k, h)| base.entries.get(*k).is_none_or(|b| h.beats(b)))
                .map(|(k, h)| (k.clone(), h.clone()))
                .collect(),
        }
    }

    /// The entries whose keys start with `prefix`, tombstones included, as
    /// a map of their own: the projection a watch of that prefix holds.
    pub fn project(&self, prefix: &[u8]) -> Map {
        let mut m = Map::new();
        for (k, h) in self
            .entries
            .range(prefix.to_vec()..)
            .take_while(|(k, _)| k.starts_with(prefix))
        {
            m.merge_held(k, h);
        }
        m
    }

    /// The entries whose keys satisfy `keep`, tombstones included: a
    /// restriction by key, which preserves joins, as a projection to a
    /// prefix does.
    pub fn restrict(&self, keep: impl Fn(&[u8]) -> bool) -> Map {
        let mut m = Map::new();
        for (k, h) in self.entries.iter().filter(|(k, _)| keep(k)) {
            m.merge_held(k, h);
        }
        m
    }

    /// The whole map as a delta.
    pub fn to_delta(&self) -> Delta {
        Delta {
            entries: self.entries.clone(),
        }
    }

    /// This map's digest.
    pub fn digest(&self) -> Digest {
        Digest {
            buckets: self.buckets.to_vec(),
        }
    }

    /// The entries in every bucket where this map differs from `digest`:
    /// a delta that, merged into the map `digest` came from, gives it
    /// everything this map has. A digest of the wrong size counts as
    /// differing everywhere.
    pub fn delta_since(&self, digest: &Digest) -> Delta {
        let differs = |b: usize| digest.buckets.get(b) != Some(&self.buckets[b]);
        Delta {
            entries: self
                .entries
                .iter()
                .filter(|(k, _)| differs(bucket_of(k)))
                .map(|(k, h)| (k.clone(), h.clone()))
                .collect(),
        }
    }

    /// The largest counter of the entries, if any.
    fn max_counter(entries: &BTreeMap<Vec<u8>, Held>) -> Option<u64> {
        entries.values().map(|h| h.entry.tag.counter).max()
    }
}

impl From<Delta> for Map {
    /// The map holding exactly the delta's entries.
    fn from(delta: Delta) -> Self {
        let mut m = Map::new();
        for (k, h) in &delta.entries {
            m.merge_held(k, h);
        }
        m
    }
}

/// Messages between map replicas. Provisional: the wire format is defined
/// by the protocol specification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MapMessage {
    /// New entries to merge. Sent after a local write, and as the last step
    /// of anti-entropy. Needs no reply.
    Delta(Delta),
    /// Starts anti-entropy: "this is my digest; send me what I lack".
    Digest(Digest),
    /// The answer to a [`Digest`](MapMessage::Digest): the entries the
    /// asker lacks or holds differently, and the answerer's digest taken
    /// before merging anything, so the asker can send back what the
    /// answerer lacks.
    Repair {
        /// Entries in the buckets that differ.
        delta: Delta,
        /// The answerer's digest.
        digest: Digest,
    },
}

/// How a write that names a premise ended on the replica that made it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The write took effect on this replica, above every entry it held
    /// for the key. Send the delta to the other replicas.
    Written(MapMessage),
    /// The replica holds an entry for the key under a larger premise than
    /// the one the write names: the write was made from an older register
    /// value than that entry. It changed nothing, and there is nothing to
    /// send.
    Superseded {
        /// The premise of the entry held for the key.
        premise: Premise,
    },
}

/// One worker's replica of a map: a [`Map`] plus the worker's Lamport
/// clock. A plain state machine: local writes and incoming messages return
/// the messages to send. Which peers to send them to is the caller's
/// choice.
#[derive(Clone, Debug)]
pub struct MapReplica {
    id: WorkerId,
    incarnation: Incarnation,
    clock: Clock,
    map: Map,
}

impl MapReplica {
    /// An empty replica on worker `id`, at its `incarnation`: it must be new
    /// at each start of the worker's process.
    pub fn new(id: WorkerId, incarnation: Incarnation) -> Self {
        Self {
            id,
            incarnation,
            clock: Clock::new(),
            map: Map::new(),
        }
    }

    /// The worker this replica belongs to.
    pub fn id(&self) -> WorkerId {
        self.id
    }

    /// The replicated state.
    pub fn map(&self) -> &Map {
        &self.map
    }

    /// The value under `key`, if present.
    pub fn get(&self, key: &[u8]) -> Option<&[u8]> {
        self.map.get(key)
    }

    /// The replica's Lamport counter: the largest counter it issued or
    /// merged.
    pub fn counter(&self) -> u64 {
        self.clock.last()
    }

    /// Writes under `premise` with a fresh tag; the caller has checked that
    /// `premise` is at least the one held for the key.
    fn write(&mut self, key: Vec<u8>, value: Option<Vec<u8>>, premise: Premise) -> MapMessage {
        let held = Held {
            premise,
            entry: Entry {
                tag: Tag {
                    counter: self.clock.tick(),
                    writer: self.id,
                    incarnation: self.incarnation,
                },
                value,
            },
        };
        self.map.merge_held(&key, &held);
        let mut delta = Delta::default();
        delta.put_held(key, held);
        MapMessage::Delta(delta)
    }

    /// A write that depends on what the replica merged: it takes the
    /// premise held for the key, so it wins over the entry held.
    fn write_after_merged(&mut self, key: Vec<u8>, value: Option<Vec<u8>>) -> MapMessage {
        let premise = self.map.premise(&key).unwrap_or_default();
        self.write(key, value, premise)
    }

    /// A write that depends on a register read with tag `premise`.
    fn write_after(&mut self, key: Vec<u8>, value: Option<Vec<u8>>, premise: Premise) -> Outcome {
        match self.map.premise(&key) {
            Some(held) if held > premise => Outcome::Superseded { premise: held },
            _ => Outcome::Written(self.write(key, value, premise)),
        }
    }

    /// Writes `value` under `key`, above every entry the replica holds for
    /// the key: with the premise of that entry, and a tag above every tag
    /// the replica issued or merged. Returns the delta to send to the other
    /// replicas. Never waits for anyone.
    pub fn put(&mut self, key: Vec<u8>, value: Vec<u8>) -> MapMessage {
        self.write_after_merged(key, Some(value))
    }

    /// Removes `key`, leaving a tombstone above every entry the replica
    /// holds for the key, as [`put`](Self::put) writes. Returns the delta
    /// to send to the other replicas.
    pub fn remove(&mut self, key: Vec<u8>) -> MapMessage {
        self.write_after_merged(key, None)
    }

    /// Writes `value` under `key` as a write that depends on the register
    /// read whose tag is `premise`. If the replica holds an entry for the
    /// key under a larger premise, the write changes nothing and is
    /// [`Outcome::Superseded`]. Otherwise it takes `premise` and a tag
    /// above every tag the replica issued or merged, wins over the entry
    /// held, and is [`Outcome::Written`] with the delta to send. Never
    /// waits for anyone.
    pub fn put_after(&mut self, key: Vec<u8>, value: Vec<u8>, premise: Premise) -> Outcome {
        self.write_after(key, Some(value), premise)
    }

    /// Removes `key` as a write that depends on the register read whose
    /// tag is `premise`, as [`put_after`](Self::put_after) writes.
    pub fn remove_after(&mut self, key: Vec<u8>, premise: Premise) -> Outcome {
        self.write_after(key, None, premise)
    }

    /// Starts anti-entropy with one peer: send this to it.
    pub fn sync(&self) -> MapMessage {
        MapMessage::Digest(self.map.digest())
    }

    /// Merges entries from elsewhere, and takes their counters into the
    /// clock. Returns the entries that strictly changed the map (see
    /// [`Map::merge`]): what is worth passing on.
    pub fn merge(&mut self, delta: &Delta) -> Delta {
        if let Some(c) = Map::max_counter(&delta.entries) {
            self.clock.observe(c);
        }
        self.map.merge(delta)
    }

    /// Handles a message from a peer. Returns the reply to send back to that
    /// peer, if any.
    pub fn handle(&mut self, msg: MapMessage) -> Option<MapMessage> {
        self.receive(msg).0
    }

    /// Handles a message from a peer, as [`handle`](Self::handle) does.
    /// Also returns the entries that strictly changed the map; empty for a
    /// message that brought nothing new.
    pub fn receive(&mut self, msg: MapMessage) -> (Option<MapMessage>, Delta) {
        match msg {
            MapMessage::Delta(delta) => (None, self.merge(&delta)),
            MapMessage::Digest(digest) => {
                let mine = self.map.digest();
                let reply = (mine != digest).then(|| MapMessage::Repair {
                    delta: self.map.delta_since(&digest),
                    digest: mine,
                });
                (reply, Delta::default())
            }
            MapMessage::Repair { delta, digest } => {
                let changed = self.merge(&delta);
                let back = self.map.delta_since(&digest);
                (
                    (!back.is_empty()).then_some(MapMessage::Delta(back)),
                    changed,
                )
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn deliver(to: &mut MapReplica, msg: &MapMessage) {
        assert_eq!(to.handle(msg.clone()), None);
    }

    /// Full anti-entropy between two replicas.
    fn sync(a: &mut MapReplica, b: &mut MapReplica) {
        if let Some(repair) = b.handle(a.sync())
            && let Some(back) = a.handle(repair)
        {
            deliver(b, &back);
        }
    }

    #[test]
    fn keys_are_listed_by_prefix_in_pages() {
        let mut a = MapReplica::new(1, 1);
        for k in ["user/3", "user/1", "other", "user/2", "user/4", "usera"] {
            a.put(k.as_bytes().to_vec(), b"v".to_vec());
        }
        a.remove(b"user/2".to_vec());
        let m = a.map();
        let keys = |v: Vec<Vec<u8>>| -> Vec<String> {
            v.into_iter()
                .map(|k| String::from_utf8(k).unwrap())
                .collect()
        };
        let (page, more) = m.keys(b"user/", None, 2);
        assert_eq!(keys(page), ["user/1", "user/3"]);
        assert!(more);
        let (page, more) = m.keys(b"user/", Some(b"user/3"), 2);
        assert_eq!(keys(page), ["user/4"]);
        assert!(!more);
        // A cursor before the prefix starts at the prefix.
        let (page, _) = m.keys(b"user/", Some(b"a"), 10);
        assert_eq!(keys(page), ["user/1", "user/3", "user/4"]);
        let (page, more) = m.keys(b"", None, 10);
        assert_eq!(keys(page), ["other", "user/1", "user/3", "user/4", "usera"]);
        assert!(!more);
    }

    #[test]
    fn last_writer_wins_per_key() {
        let mut a = MapReplica::new(1, 1);
        let mut b = MapReplica::new(2, 1);
        let da = a.put(b"k".to_vec(), b"from a".to_vec());
        let db = b.put(b"k".to_vec(), b"from b".to_vec());
        deliver(&mut a, &db);
        deliver(&mut b, &da);
        // Concurrent writes with equal counters: the larger writer id wins,
        // on both replicas.
        assert_eq!(a.get(b"k"), Some(&b"from b"[..]));
        assert_eq!(a.map(), b.map());
    }

    #[test]
    fn a_write_after_a_merge_wins_whatever_the_counts() {
        let mut a = MapReplica::new(1, 1);
        let mut b = MapReplica::new(2, 1);
        // b wrote far more than a.
        for i in 0..50u8 {
            b.put(vec![i], vec![i]);
        }
        let db = b.put(b"k".to_vec(), b"b".to_vec());
        deliver(&mut a, &db);
        // a has written nothing yet, but it has seen b's write.
        let da = a.put(b"k".to_vec(), b"a".to_vec());
        deliver(&mut b, &da);
        assert_eq!(b.get(b"k"), Some(&b"a"[..]));
    }

    #[test]
    fn a_restarted_writer_never_reuses_a_tag() {
        let mut before = MapReplica::new(1, 1);
        let mut other = MapReplica::new(2, 1);
        let d1 = before.put(b"k".to_vec(), b"first".to_vec());
        // The writer restarts with nothing, and writes again before it
        // hears of its first write: the same counter, another incarnation.
        let mut after = MapReplica::new(1, 2);
        let d2 = after.put(b"k".to_vec(), b"second".to_vec());
        let tag = |d: &MapMessage| match d {
            MapMessage::Delta(d) => d.get(b"k").unwrap().tag,
            _ => unreachable!(),
        };
        assert_eq!(tag(&d1).counter, tag(&d2).counter);
        assert_ne!(tag(&d1), tag(&d2));
        deliver(&mut other, &d2);
        deliver(&mut other, &d1);
        assert_eq!(other.get(b"k"), Some(&b"second"[..]));
    }

    /// The tag of register value `n` in a run of compare-and-sets.
    fn version(n: u64) -> Premise {
        Premise {
            stamp: crate::Stamp {
                epoch: 1,
                sequence: n,
            },
            writer: n % 3 + 1,
            incarnation: 1,
            op: n,
        }
    }

    fn written(o: Outcome) -> MapMessage {
        match o {
            Outcome::Written(m) => m,
            Outcome::Superseded { premise } => panic!("superseded by {premise:?}"),
        }
    }

    #[test]
    fn a_write_after_a_newer_register_read_wins_though_its_writer_merged_less() {
        let mut a = MapReplica::new(1, 1);
        let mut b = MapReplica::new(2, 1);
        // b writes the news of versions 1 to 5, each after reading it from
        // the register; a hears of none of them.
        let mut news = Vec::new();
        for n in 1..=5u8 {
            news.push(written(b.put_after(
                b"news".to_vec(),
                vec![n],
                version(n.into()),
            )));
        }
        // a reads version 6 and writes its news, with a far smaller counter.
        let mine = written(a.put_after(b"news".to_vec(), vec![6], version(6)));
        assert!(a.counter() < b.counter());
        deliver(&mut b, &mine);
        for d in &news {
            deliver(&mut a, d);
        }
        assert_eq!(a.get(b"news"), Some(&[6][..]));
        assert_eq!(a.map(), b.map());
        assert_eq!(a.map().premise(b"news"), Some(version(6)));
    }

    #[test]
    fn a_write_that_names_no_register_read_loses_to_more_merged_writes() {
        // The same writes without premises: the map orders them by what
        // each writer merged, and the news of version 6 loses. This is why a
        // write fed by a register read names the read's tag.
        let mut a = MapReplica::new(1, 1);
        let mut b = MapReplica::new(2, 1);
        let news: Vec<_> = (1..=5u8)
            .map(|n| b.put(b"news".to_vec(), vec![n]))
            .collect();
        let mine = a.put(b"news".to_vec(), vec![6]);
        deliver(&mut b, &mine);
        for d in &news {
            deliver(&mut a, d);
        }
        assert_eq!(a.get(b"news"), Some(&[5][..]));
        assert_eq!(b.get(b"news"), Some(&[5][..]));
    }

    #[test]
    fn a_write_after_an_older_register_read_is_superseded() {
        let mut a = MapReplica::new(1, 1);
        let mut b = MapReplica::new(2, 1);
        let newer = written(b.put_after(b"news".to_vec(), vec![7], version(7)));
        deliver(&mut a, &newer);
        let before = a.map().clone();
        // a read version 6 before b's write reached it: its write is made
        // from an older register value than the entry it holds.
        assert_eq!(
            a.put_after(b"news".to_vec(), vec![6], version(6)),
            Outcome::Superseded {
                premise: version(7)
            }
        );
        assert_eq!(
            a.remove_after(b"news".to_vec(), version(6)),
            Outcome::Superseded {
                premise: version(7)
            }
        );
        assert_eq!(a.map(), &before);
        // A write from the same register value goes ahead, and wins as a
        // write made after merging does.
        let again = written(a.put_after(b"news".to_vec(), vec![8], version(7)));
        deliver(&mut b, &again);
        assert_eq!(b.get(b"news"), Some(&[8][..]));
        assert_eq!(a.map(), b.map());
    }

    #[test]
    fn a_write_that_names_no_premise_takes_the_premise_held() {
        let mut a = MapReplica::new(1, 1);
        let mut b = MapReplica::new(2, 1);
        let news = written(b.put_after(b"k".to_vec(), vec![1], version(3)));
        deliver(&mut a, &news);
        // a's next write depends on what it merged: it stays above b's.
        let plain = a.remove(b"k".to_vec());
        assert_eq!(a.map().premise(b"k"), Some(version(3)));
        deliver(&mut b, &plain);
        assert_eq!(b.get(b"k"), None);
        assert_eq!(a.map(), b.map());
        // A key never written takes the zero premise.
        a.put(b"fresh".to_vec(), vec![1]);
        assert_eq!(a.map().premise(b"fresh"), Some(Premise::default()));
    }

    #[test]
    fn removal_beats_older_writes_that_arrive_late() {
        let mut a = MapReplica::new(1, 1);
        let mut b = MapReplica::new(2, 1);
        let put = a.put(b"k".to_vec(), b"v".to_vec());
        deliver(&mut b, &put);
        let rm = b.remove(b"k".to_vec());
        deliver(&mut a, &rm);
        // The put is delivered again, late.
        deliver(&mut a, &put);
        assert_eq!(a.get(b"k"), None);
        assert_eq!(a.map().tombstones(), 1);
        assert!(a.map().is_empty());
    }

    #[test]
    fn anti_entropy_repairs_lost_deltas_both_ways() {
        let mut a = MapReplica::new(1, 1);
        let mut b = MapReplica::new(2, 1);
        for i in 0..200u32 {
            // Every delta is lost.
            a.put(format!("a{i}").into_bytes(), vec![1]);
            b.put(format!("b{i}").into_bytes(), vec![2]);
        }
        b.put(b"a7".to_vec(), vec![3]);
        sync(&mut a, &mut b);
        assert_eq!(a.map(), b.map());
        assert_eq!(a.map().len(), 400);
        assert_eq!(a.get(b"a7"), Some(&[3][..]));
        // In sync: a digest gets no answer.
        assert_eq!(b.handle(a.sync()), None);
    }

    // Property tests. Writers, counters, premises and keys come from small
    // ranges so that collisions (same key, same counter, same writer, same
    // premise) are frequent.

    /// A register tag from a small chain: the zero tag, or one of a few
    /// stamps by one of two writers.
    fn premise(i: u8) -> Premise {
        if i == 0 {
            return Premise::default();
        }
        Premise {
            stamp: crate::Stamp {
                epoch: 1,
                sequence: u64::from(i / 2),
            },
            writer: u64::from(i % 2) + 1,
            incarnation: 1,
            op: u64::from(i),
        }
    }

    fn entry() -> impl Strategy<Value = (Vec<u8>, Premise, Entry)> {
        (
            prop::collection::vec(0u8..4, 1..3),
            0u8..5,
            0u64..6,
            1u64..4,
            0u64..3,
            prop::option::of(prop::collection::vec(any::<u8>(), 0..3)),
        )
            .prop_map(|(key, ctx, counter, writer, incarnation, value)| {
                (
                    key,
                    premise(ctx),
                    Entry {
                        tag: Tag {
                            counter,
                            writer,
                            incarnation,
                        },
                        value,
                    },
                )
            })
    }

    fn map() -> impl Strategy<Value = Map> {
        prop::collection::vec(entry(), 0..12).prop_map(|entries| {
            let mut d = Delta::default();
            for (k, c, e) in entries {
                d.insert_with(k, c, e);
            }
            Map::from(d)
        })
    }

    fn join(a: &Map, b: &Map) -> Map {
        let mut m = a.clone();
        m.merge(&b.to_delta());
        m
    }

    /// The digest recomputed from scratch.
    fn fresh_buckets(m: &Map) -> [u128; BUCKETS] {
        let mut b = [0; BUCKETS];
        for (k, h) in &m.entries {
            b[bucket_of(k)] ^= h.hash(k);
        }
        b
    }

    /// A write in a property test: the replica, the key, the value (`None`
    /// removes) and the premise it names (`None`: it names none).
    type Op = (usize, Vec<u8>, Option<u8>, Option<u8>);

    fn op() -> impl Strategy<Value = Op> {
        (
            0usize..3,
            prop::collection::vec(0u8..3, 1..2),
            prop::option::of(any::<u8>()),
            prop::option::of(0u8..6),
        )
    }

    /// Runs `ops` on three replicas, delivering one earlier delta after
    /// each write as `deliveries` names it (some twice, the rest lost),
    /// then one round of anti-entropy along a chain and back.
    fn run(ops: &[Op], deliveries: &[(prop::sample::Index, usize)]) -> Vec<MapReplica> {
        let mut replicas: Vec<_> = (1..=3).map(|w| MapReplica::new(w, 1)).collect();
        let mut sent: Vec<MapMessage> = Vec::new();
        for (i, (at, key, value, ctx)) in ops.iter().enumerate() {
            let r = &mut replicas[*at];
            let msg = match (value, ctx) {
                (Some(v), None) => Some(r.put(key.clone(), vec![*v])),
                (None, None) => Some(r.remove(key.clone())),
                (Some(v), Some(c)) => match r.put_after(key.clone(), vec![*v], premise(*c)) {
                    Outcome::Written(m) => Some(m),
                    Outcome::Superseded { .. } => None,
                },
                (None, Some(c)) => match r.remove_after(key.clone(), premise(*c)) {
                    Outcome::Written(m) => Some(m),
                    Outcome::Superseded { .. } => None,
                },
            };
            sent.extend(msg);
            if let Some((idx, to)) = deliveries.get(i)
                && !sent.is_empty()
            {
                replicas[*to].handle(idx.get(&sent).clone());
            }
        }
        let (r0, rest) = replicas.split_at_mut(1);
        let (r1, r2) = rest.split_at_mut(1);
        sync(&mut r0[0], &mut r1[0]);
        sync(&mut r1[0], &mut r2[0]);
        sync(&mut r0[0], &mut r1[0]);
        replicas
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]

        #[test]
        fn merge_is_commutative(a in map(), b in map()) {
            prop_assert_eq!(join(&a, &b), join(&b, &a));
        }

        #[test]
        fn merge_is_associative(a in map(), b in map(), c in map()) {
            prop_assert_eq!(join(&join(&a, &b), &c), join(&a, &join(&b, &c)));
        }

        #[test]
        fn merge_is_idempotent(a in map(), b in map()) {
            prop_assert_eq!(join(&a, &a), a.clone());
            let ab = join(&a, &b);
            prop_assert_eq!(join(&ab, &b), ab);
        }

        #[test]
        fn digest_is_kept_up_to_date(a in map(), b in map()) {
            let ab = join(&a, &b);
            prop_assert_eq!(ab.buckets, fresh_buckets(&ab));
        }

        #[test]
        fn delta_since_digest_brings_the_peer_up(a in map(), b in map()) {
            // b receives what a has that differs from b's digest.
            let mut b2 = b.clone();
            b2.merge(&a.delta_since(&b.digest()));
            prop_assert_eq!(b2, join(&a, &b));
        }

        /// Writes that name premises and writes that name none, delivered
        /// in any order, some twice and the rest lost, converge after
        /// anti-entropy.
        #[test]
        fn replicas_converge_under_loss_and_reordering(
            ops in prop::collection::vec(op(), 1..40),
            deliveries in prop::collection::vec((any::<prop::sample::Index>(), 0usize..3), 0..40),
        ) {
            let replicas = run(&ops, &deliveries);
            prop_assert_eq!(replicas[0].map(), replicas[1].map());
            prop_assert_eq!(replicas[1].map(), replicas[2].map());
        }
    }
}
