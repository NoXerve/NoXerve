//! Law tests for the runtime primitives this crate implements: one property
//! test per law, named after the law, with the law stated in its doc
//! comment.
//!
//! - R1 merge: `map`, `log` and `blob` state are join-semilattices; `map`
//!   and `log` have optimal deltas, and merge reports exactly the entries
//!   that inflated the state.
//! - R2 reduction: no monoid or homomorphism helpers exist yet; the map's
//!   digest fold (XOR of entry hashes per bucket) is tested as one.
//! - R3 stamp order: stamps, tags and Lamport clocks, map tags and the
//!   register tags map writes name as premises, and [`freshest`].
//! - R4 quorum system: [`Quorum`].
//! - R7 scoped composition: no scope object exists yet; a pure model of
//!   the deadline meet pins the law the scope must keep.
//! - R8 effect keys: [`SinkFence`], and repeated register writes.
//! - R10 epoch counter: [`epoch`], in seeded runs of three replicas and
//!   three clients over a network that loses, duplicates and reorders
//!   messages, with restarts that keep or lose state, and partitions.
//!
//! Placement (R5) and fan-out trees (R6) are tested in `noxerve-placement`.
//! Inputs come from small ranges so that ties and collisions are frequent;
//! case counts keep the whole file to a few seconds.

use std::collections::{BTreeMap, BTreeSet};

use noxerve_placement::WorkerId;
use noxerve_replication::blob::{
    BlobConfig, BlobId, BlobStore, Manifest, MemoryStorage, chunk_hash,
};
use noxerve_replication::epoch::{
    self, Epoch, EpochClient, EpochDurable, EpochOp, EpochOutcome, EpochReplica, EpochReply,
    EpochRequest, Recovery,
};
use noxerve_replication::hold::{SinkFence, SinkRefusal};
use noxerve_replication::lamport::Clock;
use noxerve_replication::log::{self, Log};
use noxerve_replication::map::{self, Delta, Map, MapReplica};
use noxerve_replication::register::{self, Answer, RegisterReplica, Request, RequestId};
use noxerve_replication::{Error, Quorum, Replica, Stamp, freshest};
use proptest::prelude::*;

const CASES: u32 = 256;

// ---------------------------------------------------------------------------
// Generators
// ---------------------------------------------------------------------------

fn stamp() -> impl Strategy<Value = Stamp> {
    (0u64..3, 0u64..3).prop_map(|(epoch, sequence)| Stamp { epoch, sequence })
}

fn any_stamp() -> impl Strategy<Value = Stamp> {
    (any::<u64>(), any::<u64>()).prop_map(|(epoch, sequence)| Stamp { epoch, sequence })
}

/// A register tag from a short chain, to name as a map write's premise:
/// the zero tag for `0`, larger tags for larger `i`.
fn premise(i: u8) -> map::Premise {
    if i == 0 {
        return map::Premise::default();
    }
    register::Tag {
        stamp: Stamp {
            epoch: 1,
            sequence: u64::from(i / 2),
        },
        writer: u64::from(i % 2) + 1,
        incarnation: 1,
        op: u64::from(i),
    }
}

fn map_entry() -> impl Strategy<Value = (Vec<u8>, map::Premise, map::Entry)> {
    (
        prop::collection::vec(0u8..4, 1..3),
        0u8..4,
        0u64..6,
        1u64..4,
        0u64..2,
        prop::option::of(prop::collection::vec(any::<u8>(), 0..3)),
    )
        .prop_map(|(key, ctx, counter, writer, incarnation, value)| {
            (
                key,
                premise(ctx),
                map::Entry {
                    tag: map::Tag {
                        counter,
                        writer,
                        incarnation,
                    },
                    value,
                },
            )
        })
}

fn map_from(entries: Vec<(Vec<u8>, map::Premise, map::Entry)>) -> Map {
    let mut delta = Delta::default();
    for (k, c, e) in entries {
        delta.insert_with(k, c, e);
    }
    let mut m = Map::new();
    m.merge(&delta);
    m
}

fn a_map() -> impl Strategy<Value = Map> {
    prop::collection::vec(map_entry(), 0..10).prop_map(map_from)
}

fn map_join(a: &Map, b: &Map) -> Map {
    let mut m = a.clone();
    m.merge(&b.to_delta());
    m
}

/// `a ≤ b` in the map's order: joining `a` into `b` changes nothing.
fn map_le(a: &Map, b: &Map) -> bool {
    map_join(b, a) == *b
}

fn map_of_delta(d: &Delta) -> Map {
    let mut m = Map::new();
    m.merge(d);
    m
}

/// Any entries, including two at the same position: only a writer that
/// reused a sequence number makes those, but merge must stay a lattice.
fn log_entry() -> impl Strategy<Value = log::Entry> {
    (
        1u64..4,
        1u64..5,
        0u64..6,
        prop::collection::vec(0u8..3, 0..2),
    )
        .prop_map(|(writer, seq, counter, payload)| log::Entry {
            writer,
            seq,
            counter,
            payload,
        })
}

/// An entry of a well-behaved writer: one entry per position.
fn honest_entry(writer: WorkerId, seq: u64) -> log::Entry {
    log::Entry {
        writer,
        seq,
        counter: seq * 10 + writer,
        payload: vec![writer as u8, seq as u8],
    }
}

fn honest_entries() -> impl Strategy<Value = Vec<log::Entry>> {
    prop::collection::vec((1u64..4, 1u64..6), 0..12)
        .prop_map(|v| v.into_iter().map(|(w, s)| honest_entry(w, s)).collect())
}

fn log_from(entries: &[log::Entry]) -> Log {
    let mut l = Log::new();
    for e in entries {
        l.insert(e);
    }
    l
}

fn a_log() -> impl Strategy<Value = Log> {
    prop::collection::vec(log_entry(), 0..10).prop_map(|v| log_from(&v))
}

/// Every entry `l` holds, gaps or not.
fn held(l: &Log) -> Vec<log::Entry> {
    l.since(&log::Digest::default())
}

fn log_join(a: &Log, b: &Log) -> Log {
    let mut l = a.clone();
    for e in held(b) {
        l.insert(&e);
    }
    l
}

fn log_le(a: &Log, b: &Log) -> bool {
    log_join(b, a) == *b
}

/// Six small blobs over a pool of shared chunk contents, with chunk sizes
/// of 1 to 3 bytes, so that blobs share chunks.
fn blob_data(i: usize) -> (Vec<u8>, u32) {
    let data: Vec<u8> = (0..(i as u8 % 4 + 1) * 2).map(|b| b % 3).collect();
    (data, (i % 3) as u32 + 1)
}

/// Puts: (blob, holder).
fn puts() -> impl Strategy<Value = Vec<(usize, u8)>> {
    prop::collection::vec((0usize..6, 0u8..3), 0..8)
}

fn blob_store(puts: &[(usize, u8)]) -> BlobStore<MemoryStorage> {
    let mut s = BlobStore::new(1, BlobConfig::default(), MemoryStorage::new());
    for &(i, holder) in puts {
        let (data, size) = blob_data(i);
        s.put(&data, size, &[holder], &[]).unwrap();
    }
    s
}

/// What a blob store's state is, for the lattice: the items stored, and
/// who pins which blob.
type BlobState = (MemoryStorage, BTreeMap<BlobId, BTreeSet<Vec<u8>>>);

fn blob_state(s: &BlobStore<MemoryStorage>) -> BlobState {
    let pins = s
        .blobs()
        .map(|b| (b, s.holders(b).map(<[u8]>::to_vec).collect()))
        .collect();
    (s.storage().clone(), pins)
}

/// Joins `b` into `a`: every blob of `b`, pinned by its holders.
fn blob_join(
    a: &BlobStore<MemoryStorage>,
    b: &BlobStore<MemoryStorage>,
) -> BlobStore<MemoryStorage> {
    let mut s = a.clone();
    for id in b.blobs() {
        let m = b.manifest(id).expect("manifest").clone();
        let data = b.read(id).expect("complete");
        let chunks = if m.size() == 0 {
            Vec::new()
        } else {
            data.chunks(m.chunk_size() as usize)
                .map(<[u8]>::to_vec)
                .collect()
        };
        for holder in b.holders(id) {
            s.put_chunks(&m, chunks.clone(), holder, &[]).unwrap();
        }
    }
    s
}

// ---------------------------------------------------------------------------
// R1 merge: map
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig::with_cases(CASES))]

    /// R1 (map): merge is associative: (a ⊔ b) ⊔ c = a ⊔ (b ⊔ c).
    #[test]
    fn map_merge_is_associative(a in a_map(), b in a_map(), c in a_map()) {
        prop_assert_eq!(map_join(&map_join(&a, &b), &c), map_join(&a, &map_join(&b, &c)));
    }

    /// R1 (map): merge is commutative: a ⊔ b = b ⊔ a.
    #[test]
    fn map_merge_is_commutative(a in a_map(), b in a_map()) {
        prop_assert_eq!(map_join(&a, &b), map_join(&b, &a));
    }

    /// R1 (map): merge is idempotent: a ⊔ a = a.
    #[test]
    fn map_merge_is_idempotent(a in a_map()) {
        prop_assert_eq!(map_join(&a, &a), a);
    }

    /// R1 (map): ⊥, the empty map, is the identity: a ⊔ ⊥ = ⊥ ⊔ a = a.
    #[test]
    fn map_empty_is_the_identity(a in a_map()) {
        prop_assert_eq!(map_join(&a, &Map::new()), a.clone());
        prop_assert_eq!(map_join(&Map::new(), &a), a);
    }

    /// R1 (map): merge is the least upper bound: a ≤ a ⊔ b, b ≤ a ⊔ b, and
    /// a ⊔ b ≤ c for every upper bound c of a and b.
    #[test]
    fn map_merge_is_the_least_upper_bound(a in a_map(), b in a_map(), x in a_map()) {
        let j = map_join(&a, &b);
        prop_assert!(map_le(&a, &j));
        prop_assert!(map_le(&b, &j));
        // Any upper bound of a and b: a, b and anything else.
        let c = map_join(&map_join(&x, &a), &b);
        prop_assert!(map_le(&a, &c) && map_le(&b, &c));
        prop_assert!(map_le(&j, &c));
    }

    /// R1 (map): updates are inflationary: s ≤ s • u, for a local put or
    /// remove, with or without a premise, and for the merge of any delta.
    /// A superseded write leaves s as it was.
    #[test]
    fn map_updates_are_inflationary(
        a in a_map(),
        d in a_map(),
        key in prop::collection::vec(0u8..4, 1..3),
        value in prop::option::of(any::<u8>()),
        after in prop::option::of(0u8..4),
    ) {
        let mut r = MapReplica::new(2, 1);
        r.handle(map::MapMessage::Delta(a.to_delta()));
        let before = r.map().clone();
        let sent = match (value, after.map(premise)) {
            (Some(v), None) => Some(r.put(key, vec![v])),
            (None, None) => Some(r.remove(key)),
            (Some(v), Some(c)) => match r.put_after(key, vec![v], c) {
                map::Outcome::Written(m) => Some(m),
                map::Outcome::Superseded { .. } => None,
            },
            (None, Some(c)) => match r.remove_after(key, c) {
                map::Outcome::Written(m) => Some(m),
                map::Outcome::Superseded { .. } => None,
            },
        };
        prop_assert!(map_le(&before, r.map()));
        match sent {
            // The delta a write sends is part of the new state.
            Some(map::MapMessage::Delta(sent)) => prop_assert!(map_le(&map_of_delta(&sent), r.map())),
            Some(_) => panic!("a write sends a delta"),
            None => prop_assert_eq!(r.map(), &before),
        }

        let mut merged = a.clone();
        merged.merge(&d.to_delta());
        prop_assert!(map_le(&a, &merged));
    }

    /// R1 (map): the delta law: delta_since(d) ⊔ peer = full ⊔ peer, where d
    /// is the peer's digest; and a delta is bounded by the full state:
    /// delta_since(d) ≤ full.
    #[test]
    fn map_delta_since_a_digest_is_the_full_state_for_that_peer(a in a_map(), peer in a_map()) {
        let delta = a.delta_since(&peer.digest());
        let mut p = peer.clone();
        p.merge(&delta);
        prop_assert_eq!(p, map_join(&peer, &a));
        prop_assert!(map_le(&map_of_delta(&delta), &a));
    }
}

// ---------------------------------------------------------------------------
// R1 merge: log
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig::with_cases(CASES))]

    /// R1 (log): merge is associative: (a ⊔ b) ⊔ c = a ⊔ (b ⊔ c).
    #[test]
    fn log_merge_is_associative(a in a_log(), b in a_log(), c in a_log()) {
        prop_assert_eq!(log_join(&log_join(&a, &b), &c), log_join(&a, &log_join(&b, &c)));
    }

    /// R1 (log): merge is commutative: a ⊔ b = b ⊔ a.
    #[test]
    fn log_merge_is_commutative(a in a_log(), b in a_log()) {
        prop_assert_eq!(log_join(&a, &b), log_join(&b, &a));
    }

    /// R1 (log): merge is idempotent: a ⊔ a = a.
    #[test]
    fn log_merge_is_idempotent(a in a_log()) {
        prop_assert_eq!(log_join(&a, &a), a);
    }

    /// R1 (log): ⊥, the empty log, is the identity: a ⊔ ⊥ = ⊥ ⊔ a = a.
    #[test]
    fn log_empty_is_the_identity(a in a_log()) {
        prop_assert_eq!(log_join(&a, &Log::new()), a.clone());
        prop_assert_eq!(log_join(&Log::new(), &a), a);
    }

    /// R1 (log): merge is the least upper bound: a ≤ a ⊔ b, b ≤ a ⊔ b, and
    /// a ⊔ b ≤ c for every upper bound c of a and b.
    #[test]
    fn log_merge_is_the_least_upper_bound(a in a_log(), b in a_log(), x in a_log()) {
        let j = log_join(&a, &b);
        prop_assert!(log_le(&a, &j));
        prop_assert!(log_le(&b, &j));
        let c = log_join(&log_join(&x, &a), &b);
        prop_assert!(log_le(&j, &c));
    }

    /// R1 (log): updates are inflationary: inserting an entry, or appending
    /// one, never loses anything: s ≤ s • u.
    #[test]
    fn log_updates_are_inflationary(a in a_log(), e in log_entry(), payload in any::<u8>()) {
        let mut l = a.clone();
        l.insert(&e);
        prop_assert!(log_le(&a, &l));

        let mut r = log::LogReplica::new(9, |s, e| s.extend(&e.payload));
        r.handle(log::LogMessage::Delta(held(&a)));
        let before = r.log().clone();
        r.append(vec![payload]).unwrap();
        prop_assert!(log_le(&before, r.log()));
    }

    /// R1 (log): the fold is invariant under insertion order: any order,
    /// with any duplicates, gives the same log, digest and fold.
    #[test]
    fn log_fold_is_invariant_under_insertion_order(
        (entries, shuffled) in prop::collection::vec(log_entry(), 0..12)
            .prop_flat_map(|v| (Just(v.clone()), Just(v).prop_shuffle())),
        dup in any::<prop::sample::Index>(),
    ) {
        let a = log_from(&entries);
        let mut again = shuffled.clone();
        if !shuffled.is_empty() {
            again.push(dup.get(&shuffled).clone());
        }
        let b = log_from(&again);
        prop_assert_eq!(a.digest(), b.digest());
        prop_assert_eq!(a.fold(), b.fold());
        prop_assert_eq!(a, b);
    }

    /// R1 (log): the delta law, for writers that never reuse a sequence
    /// number: since(d) ⊔ peer = full ⊔ peer, where d is the peer's digest;
    /// and a delta is bounded by the full state: since(d) ≤ full.
    #[test]
    fn log_since_a_digest_is_the_full_state_for_that_peer(a in honest_entries(), p in honest_entries()) {
        let (a, peer) = (log_from(&a), log_from(&p));
        let delta = a.since(&peer.digest());
        let mut caught_up = peer.clone();
        for e in &delta {
            caught_up.insert(e);
        }
        prop_assert_eq!(caught_up, log_join(&peer, &a));
        prop_assert!(log_le(&log_from(&delta), &a));
    }
}

// ---------------------------------------------------------------------------
// R1 merge: optimal deltas and the inflation filter
// ---------------------------------------------------------------------------
//
// The join-irreducible parts of a map are single entries, and those of a
// log single entries at a (writer, sequence) position. The optimal delta
// Δ(a, b) is the set of a's irreducible parts that b does not already hold
// or beat. Merge returns exactly the parts that strictly inflated the state.

/// The entries of `m` whose index is set in `mask`, as a map.
fn map_subset(m: &Map, mask: &[bool]) -> Map {
    let entries: Vec<(Vec<u8>, map::Premise, map::Entry)> = m
        .with_premises()
        .zip(mask.iter().chain(std::iter::repeat(&false)))
        .filter(|(_, keep)| **keep)
        .map(|((k, c, e), _)| (k.to_vec(), c, e.clone()))
        .collect();
    map_from(entries)
}

/// The entries of `l` whose index is set in `mask`, as a log.
fn log_subset(l: &Log, mask: &[bool]) -> Log {
    let entries: Vec<log::Entry> = held(l)
        .into_iter()
        .zip(mask.iter().chain(std::iter::repeat(&false)))
        .filter(|(_, keep)| **keep)
        .map(|(e, _)| e)
        .collect();
    log_from(&entries)
}

/// Every entry in the fold comes after every earlier entry of its writer.
fn folds_without_gaps(l: &Log) -> bool {
    l.fold()
        .iter()
        .all(|e| (1..e.seq).all(|s| l.entry(e.writer, s).is_some()))
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(CASES))]

    /// R1 (map): the optimal delta brings the base up: Δ(a, b) ⊔ b = a ⊔ b;
    /// it is part of a: Δ(a, b) ≤ a; and Δ(a, a) = ⊥.
    #[test]
    fn map_optimal_delta_joined_with_its_base_is_the_join(a in a_map(), b in a_map()) {
        let d = a.delta(&b);
        prop_assert_eq!(map_join(&b, &map_of_delta(&d)), map_join(&a, &b));
        prop_assert!(map_le(&map_of_delta(&d), &a));
        prop_assert!(a.delta(&a).is_empty());
        prop_assert!(Map::new().delta(&b).is_empty());
    }

    /// R1 (map): the optimal delta is minimal: dropping any of its entries
    /// no longer brings the base up, and every c with c ⊔ b = a ⊔ b is at
    /// least Δ(a, b).
    #[test]
    fn map_optimal_delta_is_minimal(
        a in a_map(),
        b in a_map(),
        mask in prop::collection::vec(any::<bool>(), 0..24),
    ) {
        let d = a.delta(&b);
        let target = map_join(&a, &b);
        for (k, _) in d.entries() {
            let mut fewer = Delta::default();
            for (k2, e) in d.entries().filter(|(k2, _)| *k2 != k) {
                fewer.insert(k2.to_vec(), e.clone());
            }
            prop_assert_ne!(map_join(&b, &map_of_delta(&fewer)), target.clone());
        }
        for c in [map_subset(&target, &mask), map_subset(&a, &mask), a.clone(), target.clone()] {
            if map_join(&c, &b) == target {
                prop_assert!(map_le(&map_of_delta(&d), &c));
            }
        }
    }

    /// R1 (map): merge reports exactly the inflated entries: merging δ into
    /// s returns Δ(δ, s), and a duplicate delivery returns nothing.
    #[test]
    fn map_merge_reports_exactly_the_inflated_entries(s in a_map(), d in a_map()) {
        let mut m = s.clone();
        let changed = m.merge(&d.to_delta());
        prop_assert_eq!(&changed, &d.delta(&s));
        prop_assert_eq!(m.clone(), map_join(&s, &d));
        prop_assert!(m.merge(&d.to_delta()).is_empty());
        prop_assert!(m.merge(&changed).is_empty());
    }

    /// R1 (map): a map delta needs no base: merged into any state s, before
    /// or after its base b, it gives the same state: (s ⊔ Δ(a, b)) ⊔ b =
    /// (s ⊔ b) ⊔ Δ(a, b) = s ⊔ a ⊔ b.
    #[test]
    fn map_delta_needs_no_base(a in a_map(), b in a_map(), s in a_map()) {
        let d = map_of_delta(&a.delta(&b));
        let first = map_join(&map_join(&s, &d), &b);
        let after = map_join(&map_join(&s, &b), &d);
        prop_assert_eq!(&first, &after);
        prop_assert_eq!(first, map_join(&map_join(&s, &a), &b));
    }

    /// R1 (log): the optimal delta brings the base up: Δ(a, b) ⊔ b = a ⊔ b;
    /// it is part of a; and Δ(a, a) = ⊥.
    #[test]
    fn log_optimal_delta_joined_with_its_base_is_the_join(a in a_log(), b in a_log()) {
        let d = a.delta(&b);
        let mut up = b.clone();
        up.merge(&d);
        prop_assert_eq!(up, log_join(&a, &b));
        prop_assert!(log_le(&log_from(&d), &a));
        prop_assert!(a.delta(&a).is_empty());
        prop_assert!(Log::new().delta(&b).is_empty());
    }

    /// R1 (log): the optimal delta is minimal: dropping any of its entries
    /// no longer brings the base up, and every c with c ⊔ b = a ⊔ b is at
    /// least Δ(a, b).
    #[test]
    fn log_optimal_delta_is_minimal(
        a in a_log(),
        b in a_log(),
        mask in prop::collection::vec(any::<bool>(), 0..24),
    ) {
        let d = a.delta(&b);
        let target = log_join(&a, &b);
        for i in 0..d.len() {
            let mut fewer = d.clone();
            fewer.remove(i);
            let mut up = b.clone();
            up.merge(&fewer);
            prop_assert_ne!(up, target.clone());
        }
        for c in [log_subset(&target, &mask), log_subset(&a, &mask), a.clone(), target.clone()] {
            if log_join(&c, &b) == target {
                prop_assert!(log_le(&log_from(&d), &c));
            }
        }
    }

    /// R1 (log): merge reports exactly the inflated entries: merging δ into
    /// s returns Δ(δ, s), and a duplicate delivery returns nothing.
    #[test]
    fn log_merge_reports_exactly_the_inflated_entries(s in a_log(), d in a_log()) {
        let mut l = s.clone();
        let mut changed = l.merge(&held(&d));
        let mut expect = d.delta(&s);
        changed.sort_by_key(|e| (e.writer, e.seq));
        expect.sort_by_key(|e| (e.writer, e.seq));
        prop_assert_eq!(&changed, &expect);
        prop_assert_eq!(l.clone(), log_join(&s, &d));
        prop_assert!(l.merge(&held(&d)).is_empty());
        prop_assert!(l.merge(&changed).is_empty());
    }

    /// R1 (log): a log delta is folded only on its base: merged into any
    /// state, no entry is folded before every earlier entry of its writer
    /// is held; merged into a state s that holds its base b, it folds as
    /// s ⊔ a does.
    #[test]
    fn log_delta_is_folded_only_on_its_base(
        a in honest_entries(),
        b in honest_entries(),
        s in honest_entries(),
    ) {
        let (a, b, s) = (log_from(&a), log_from(&b), log_from(&s));
        let d = a.delta(&b);
        let mut any = s.clone();
        any.merge(&d);
        prop_assert!(folds_without_gaps(&any));
        let on_base = log_join(&s, &b);
        let mut up = on_base.clone();
        up.merge(&d);
        prop_assert!(folds_without_gaps(&up));
        let whole = log_join(&on_base, &a);
        prop_assert_eq!(up.fold(), whole.fold());
    }
}

// ---------------------------------------------------------------------------
// R1 merge: blob
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    /// R1 (blob): a blob's id is a pure function of its bytes and chunk
    /// size: split twice gives the same manifest and id, the chunks
    /// concatenate to the data, each chunk matches its hash, and the
    /// manifest survives encoding.
    #[test]
    fn blob_id_is_a_pure_function_of_the_data(data in prop::collection::vec(any::<u8>(), 0..64), size in 1u32..9) {
        let (m1, c1) = Manifest::split(&data, size).unwrap();
        let (m2, c2) = Manifest::split(&data, size).unwrap();
        prop_assert_eq!(&m1, &m2);
        prop_assert_eq!(&c1, &c2);
        prop_assert_eq!(m1.id(), m2.id());
        prop_assert_eq!(c1.concat(), data);
        for (c, h) in c1.iter().zip(m1.chunks()) {
            prop_assert_eq!(chunk_hash(c), *h);
        }
        prop_assert_eq!(Manifest::decode(&m1.encode()).unwrap(), m1);
    }

    /// R1 (blob): the chunk store is independent of insertion order: puts
    /// in any order, repeated or not, store the same items and pins.
    #[test]
    fn blob_store_is_independent_of_insertion_order(
        (p, shuffled) in puts().prop_flat_map(|v| (Just(v.clone()), Just(v).prop_shuffle())),
    ) {
        let a = blob_store(&p);
        let twice: Vec<_> = shuffled.iter().chain(&shuffled).copied().collect();
        prop_assert_eq!(blob_state(&a), blob_state(&blob_store(&shuffled)));
        prop_assert_eq!(blob_state(&a), blob_state(&blob_store(&twice)));
    }

    /// R1 (blob): merge is associative: (a ⊔ b) ⊔ c = a ⊔ (b ⊔ c).
    #[test]
    fn blob_merge_is_associative(a in puts(), b in puts(), c in puts()) {
        let (a, b, c) = (blob_store(&a), blob_store(&b), blob_store(&c));
        prop_assert_eq!(
            blob_state(&blob_join(&blob_join(&a, &b), &c)),
            blob_state(&blob_join(&a, &blob_join(&b, &c)))
        );
    }

    /// R1 (blob): merge is commutative: a ⊔ b = b ⊔ a.
    #[test]
    fn blob_merge_is_commutative(a in puts(), b in puts()) {
        let (a, b) = (blob_store(&a), blob_store(&b));
        prop_assert_eq!(blob_state(&blob_join(&a, &b)), blob_state(&blob_join(&b, &a)));
    }

    /// R1 (blob): merge is idempotent: a ⊔ a = a.
    #[test]
    fn blob_merge_is_idempotent(a in puts()) {
        let a = blob_store(&a);
        prop_assert_eq!(blob_state(&blob_join(&a, &a)), blob_state(&a));
    }

    /// R1 (blob): updates are inflationary: a put never removes an item or
    /// a pin: s ≤ s • u.
    #[test]
    fn blob_updates_are_inflationary(p in puts(), i in 0usize..6, holder in 0u8..3) {
        let mut s = blob_store(&p);
        let (items, pins) = blob_state(&s);
        let (data, size) = blob_data(i);
        s.put(&data, size, &[holder], &[]).unwrap();
        let (items2, pins2) = blob_state(&s);
        prop_assert!(items.hashes().all(|h| items2.hashes().any(|h2| h2 == h)));
        for (b, holders) in pins {
            prop_assert!(holders.is_subset(&pins2[&b]));
        }
    }
}

// ---------------------------------------------------------------------------
// R2 reduction
// ---------------------------------------------------------------------------
//
// No monoid or homomorphism helpers exist yet (gather and reduce are
// planned). The one reduction in this crate is the map's digest: per
// bucket, the XOR of the hashes of the entries in it, kept up to date on
// every change. XOR is a commutative monoid with identity 0, and the digest
// is a homomorphism from maps with disjoint keys to it.

proptest! {
    #![proptest_config(ProptestConfig::with_cases(CASES))]

    /// R2: the digest of the empty map is the identity of XOR: every bucket
    /// is 0.
    #[test]
    fn map_digest_of_the_empty_map_is_the_identity(_x in Just(())) {
        prop_assert!(Map::new().digest().buckets().iter().all(|&b| b == 0));
    }

    /// R2: the digest is a homomorphism: for maps a and b with disjoint
    /// keys, digest(a ⊔ b) = digest(a) ⊕ digest(b), bucket by bucket.
    #[test]
    fn map_digest_is_a_homomorphism(a in prop::collection::vec(map_entry(), 0..10), b in prop::collection::vec(map_entry(), 0..10)) {
        // Disjoint keys: a's keys start with 0, b's with 1.
        let tag = |first: u8, v: Vec<(Vec<u8>, map::Premise, map::Entry)>| {
            v.into_iter().map(|(mut k, c, e)| { k.insert(0, first); (k, c, e) }).collect::<Vec<_>>()
        };
        let (a, b) = (map_from(tag(0, a)), map_from(tag(1, b)));
        let joined = map_join(&a, &b).digest();
        let xor: Vec<u128> = a.digest().buckets().iter().zip(b.digest().buckets()).map(|(x, y)| x ^ y).collect();
        prop_assert_eq!(joined.buckets(), &xor[..]);
    }
}

// ---------------------------------------------------------------------------
// R3 stamp order
// ---------------------------------------------------------------------------

/// A read reply as the replica that sent it holds it.
fn reply() -> impl Strategy<Value = Replica<u8>> {
    (1u64..4, stamp(), prop::option::of(0u8..3)).prop_map(|(owner, stamp, value)| Replica {
        owner: value.map(|_| owner),
        stamp,
        value,
    })
}

#[derive(Clone, Debug)]
enum ClockOp {
    Tick,
    Observe(u64),
}

/// One step of a run of map replicas: replica `at` writes `key`, naming
/// the premise `after` or none, or the delta of an earlier write is
/// delivered to replica `to`, or replica `at` restarts with nothing, at a
/// new incarnation.
#[derive(Clone, Debug)]
enum MapStep {
    Write {
        at: usize,
        key: u8,
        after: Option<u8>,
    },
    Deliver {
        write: prop::sample::Index,
        to: usize,
    },
    Restart {
        at: usize,
    },
}

fn map_steps() -> impl Strategy<Value = Vec<MapStep>> {
    prop::collection::vec(
        prop_oneof![
            3 => (0usize..3, 0u8..2, prop::option::of(0u8..6))
                .prop_map(|(at, key, after)| MapStep::Write { at, key, after }),
            3 => (any::<prop::sample::Index>(), 0usize..3)
                .prop_map(|(write, to)| MapStep::Deliver { write, to }),
            1 => (0usize..3).prop_map(|at| MapStep::Restart { at }),
        ],
        1..40,
    )
}

/// One write of a map run that took effect: its key, the premise it named
/// (if any), the one its replica held for the key and the one it took, its
/// tag, the writes its replica had merged (or made) before it, and those
/// writes with the writes before each of them: its causal past.
struct Write {
    key: u8,
    named: Option<map::Premise>,
    held: Option<map::Premise>,
    premise: map::Premise,
    tag: map::Tag,
    delta: map::MapMessage,
    merged: BTreeSet<usize>,
    past: BTreeSet<usize>,
}

/// One write of a map run that was superseded: the premise it named, the
/// one its replica held for the key, the one the outcome named, and
/// whether the replica's map changed.
struct Superseded {
    named: map::Premise,
    held: Option<map::Premise>,
    by: map::Premise,
    changed: bool,
}

/// What a map run did: the writes that took effect, in the order they were
/// made, those that were superseded, and the replicas at the end.
struct MapRun {
    writes: Vec<Write>,
    superseded: Vec<Superseded>,
    replicas: Vec<MapReplica>,
}

/// Runs `steps` over three map replicas of workers 1, 2 and 3.
fn run_map(steps: &[MapStep]) -> MapRun {
    let mut incarnations = [1u64; 3];
    let mut rs: Vec<MapReplica> = (0..3)
        .map(|i| MapReplica::new(i as WorkerId + 1, 1))
        .collect();
    // The writes each replica has made or merged, and those with their
    // causal pasts.
    let mut merged: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); 3];
    let mut seen: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); 3];
    let mut writes: Vec<Write> = Vec::new();
    let mut superseded = Vec::new();
    for step in steps {
        match step {
            MapStep::Write { at, key, after } => {
                let r = &mut rs[*at];
                let before = r.map().clone();
                let value = vec![writes.len() as u8];
                let named = after.map(premise);
                let delta = match named {
                    None => r.put(vec![*key], value),
                    Some(c) => match r.put_after(vec![*key], value, c) {
                        map::Outcome::Written(d) => d,
                        map::Outcome::Superseded { premise: by } => {
                            superseded.push(Superseded {
                                named: c,
                                held: before.premise(&[*key]),
                                by,
                                changed: r.map() != &before,
                            });
                            continue;
                        }
                    },
                };
                let map::MapMessage::Delta(d) = &delta else {
                    unreachable!()
                };
                writes.push(Write {
                    key: *key,
                    named,
                    held: before.premise(&[*key]),
                    premise: d.premise(&[*key]).unwrap(),
                    tag: d.get(&[*key]).unwrap().tag,
                    delta: delta.clone(),
                    merged: merged[*at].clone(),
                    past: seen[*at].clone(),
                });
                merged[*at].insert(writes.len() - 1);
                seen[*at].insert(writes.len() - 1);
            }
            MapStep::Deliver { write, to } if !writes.is_empty() => {
                let i = write.index(writes.len());
                rs[*to].handle(writes[i].delta.clone());
                let past = writes[i].past.clone();
                merged[*to].insert(i);
                seen[*to].insert(i);
                seen[*to].extend(past);
            }
            MapStep::Deliver { .. } => {}
            MapStep::Restart { at } => {
                incarnations[*at] += 1;
                rs[*at] = MapReplica::new(*at as WorkerId + 1, incarnations[*at]);
                merged[*at].clear();
                seen[*at].clear();
            }
        }
    }
    MapRun {
        writes,
        superseded,
        replicas: rs,
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// R3: the stamp order is a strict total order: exactly one of a < b,
    /// a = b, a > b holds, and < is transitive.
    #[test]
    fn stamp_order_is_a_strict_total_order(a in any_stamp(), b in any_stamp(), c in any_stamp()) {
        let relations = [a < b, a == b, a > b];
        prop_assert_eq!(relations.iter().filter(|&&r| r).count(), 1);
        if a < b && b < c {
            prop_assert!(a < c);
        }
    }

    /// R3: the stamp order is consistent with epochs: a stamp of a later
    /// epoch is newer than every stamp of an earlier one, and so is every
    /// tag that carries it.
    #[test]
    fn stamp_order_is_consistent_with_epochs(
        a in any_stamp(),
        b in any_stamp(),
        wa in any::<(u64, u64, u64)>(),
        wb in any::<(u64, u64, u64)>(),
    ) {
        if a.epoch < b.epoch {
            prop_assert!(a < b);
            let tag = |stamp, (writer, incarnation, op)| register::Tag { stamp, writer, incarnation, op };
            let (ta, tb) = (tag(a, wa), tag(b, wb));
            prop_assert!(ta < tb);
        }
    }

    /// R3: register tags are ordered by stamp first; the writer, its
    /// incarnation and its operation break ties only between equal stamps,
    /// and two tags are equal only if all four are.
    #[test]
    fn register_tags_order_by_stamp_then_writer_incarnation_and_op(
        a in any_stamp(),
        b in any_stamp(),
        wa in (0u64..3, 0u64..3, 0u64..3),
        wb in (0u64..3, 0u64..3, 0u64..3),
    ) {
        let tag = |stamp, (writer, incarnation, op)| register::Tag { stamp, writer, incarnation, op };
        let (ta, tb) = (tag(a, wa), tag(b, wb));
        if a != b {
            prop_assert_eq!(ta.cmp(&tb), a.cmp(&b));
        } else {
            prop_assert_eq!(ta.cmp(&tb), wa.cmp(&wb));
        }
        prop_assert_eq!(ta == tb, a == b && wa == wb);
    }

    /// R3: a Lamport clock is monotone: under any sequence of local events
    /// and observed counters, every tick is larger than everything the
    /// clock issued or observed before, and the clock never goes back.
    #[test]
    fn lamport_counters_grow_strictly(ops in prop::collection::vec(
        prop_oneof![
            Just(ClockOp::Tick),
            (0u64..40).prop_map(ClockOp::Observe),
        ],
        1..30,
    )) {
        let mut clock = Clock::new();
        let mut seen: Option<u64> = None;
        for op in ops {
            let before = clock.last();
            match op {
                ClockOp::Tick => {
                    let t = clock.tick();
                    if let Some(s) = seen {
                        prop_assert!(t > s, "{t} after {s}");
                    }
                    seen = Some(t);
                }
                ClockOp::Observe(t) => {
                    clock.observe(t);
                    seen = seen.max(Some(t));
                }
            }
            prop_assert!(clock.last() >= before);
        }
    }

    /// R3: map tags are unique per writer and incarnation: under any run of
    /// writes, deliveries and restarts that forget everything, no two
    /// writes share a tag, and a writer's tags grow within an incarnation.
    #[test]
    fn map_tags_are_unique_per_writer_and_incarnation(steps in map_steps()) {
        let writes = run_map(&steps).writes;
        let tags: BTreeSet<map::Tag> = writes.iter().map(|w| w.tag).collect();
        prop_assert_eq!(tags.len(), writes.len());
        for (i, a) in writes.iter().enumerate() {
            for b in &writes[i + 1..] {
                if (a.tag.writer, a.tag.incarnation) == (b.tag.writer, b.tag.incarnation) {
                    prop_assert!(a.tag.counter < b.tag.counter);
                }
            }
        }
    }

    /// R3: causally later map writes win, after the register order: a
    /// write made after another has a larger tag, so every replica that
    /// merges both keeps the later one, whatever the order of delivery,
    /// unless the earlier one names a larger premise. A write made after
    /// its replica merged (or made) another write of the same key has a
    /// premise at least as large, so it always wins over it.
    #[test]
    fn map_causally_later_writes_win(steps in map_steps()) {
        let writes = run_map(&steps).writes;
        for w in &writes {
            for &p in &w.merged {
                if writes[p].key == w.key {
                    prop_assert!(writes[p].premise <= w.premise);
                }
            }
            for &p in &w.past {
                prop_assert!(writes[p].tag < w.tag, "{:?} after {:?}", w.tag, writes[p].tag);
                if writes[p].key == w.key && writes[p].premise <= w.premise {
                    let mut r = MapReplica::new(9, 1);
                    r.handle(w.delta.clone());
                    r.handle(writes[p].delta.clone());
                    let map::MapMessage::Delta(d) = &w.delta else { unreachable!() };
                    prop_assert_eq!(r.get(&[w.key]), d.get(&[w.key]).unwrap().value.as_deref());
                }
            }
        }
    }

    /// R3: a map write made from a newer register value wins: of two
    /// writes of one key that name premises, every replica that merges both
    /// keeps the one that names the larger premise, whatever each writer
    /// had merged of the map and whatever the order of delivery.
    #[test]
    fn map_writes_from_newer_register_reads_win(steps in map_steps()) {
        let writes = run_map(&steps).writes;
        let value = |w: &Write| {
            let map::MapMessage::Delta(d) = &w.delta else { unreachable!() };
            d.get(&[w.key]).unwrap().value.clone()
        };
        for older in &writes {
            for newer in &writes {
                let (Some(a), Some(b)) = (older.named, newer.named) else { continue };
                if older.key != newer.key || a >= b {
                    continue;
                }
                for order in [[older, newer], [newer, older]] {
                    let mut r = MapReplica::new(9, 1);
                    for w in order {
                        r.handle(w.delta.clone());
                    }
                    prop_assert_eq!(r.get(&[newer.key]).map(<[u8]>::to_vec), value(newer));
                }
            }
        }
    }

    /// R3: a map write is written in order or superseded, never lost in
    /// silence. A write that names a premise is superseded exactly when its
    /// replica holds a larger premise for the key: it changes nothing, and
    /// its outcome names the premise held. Otherwise it takes the premise
    /// it names; a write that names none takes the premise held, or the
    /// zero premise. Once one replica has merged every write, each key holds
    /// the largest premise any of its writes took.
    #[test]
    fn map_writes_are_written_in_order_or_superseded(steps in map_steps()) {
        let run = run_map(&steps);
        for s in &run.superseded {
            prop_assert_eq!(Some(s.by), s.held);
            prop_assert!(s.by > s.named);
            prop_assert!(!s.changed);
        }
        for w in &run.writes {
            match w.named {
                Some(c) => {
                    prop_assert!(w.held.is_none_or(|h| h <= c));
                    prop_assert_eq!(w.premise, c);
                }
                None => prop_assert_eq!(w.premise, w.held.unwrap_or_default()),
            }
        }
        let mut all = MapReplica::new(9, 1);
        for r in &run.replicas {
            all.handle(map::MapMessage::Delta(r.map().to_delta()));
        }
        for w in &run.writes {
            all.handle(w.delta.clone());
        }
        for key in 0..2u8 {
            let largest = run.writes.iter().filter(|w| w.key == key).map(|w| w.premise).max();
            prop_assert_eq!(all.map().premise(&[key]), largest);
        }
    }

    /// R3: `freshest` picks the reply with the largest stamp among those
    /// that hold a value.
    #[test]
    fn freshest_picks_the_largest_stamp(replies in prop::collection::vec(reply(), 0..6)) {
        let best = replies.iter().filter(|r| r.value.is_some()).map(|r| r.stamp).max();
        prop_assert_eq!(freshest(&replies).map(|r| r.stamp), best);
    }

    /// R3: `freshest` is invariant under permutation of the replies: its
    /// tie-break is a fixed key, not the order replies arrived in.
    #[test]
    fn freshest_is_permutation_invariant(
        (replies, shuffled) in prop::collection::vec(reply(), 0..6)
            .prop_flat_map(|v| (Just(v.clone()), Just(v).prop_shuffle())),
    ) {
        prop_assert_eq!(freshest(&replies), freshest(&shuffled));
    }
}

// ---------------------------------------------------------------------------
// R4 quorum system
// ---------------------------------------------------------------------------

/// Whether every write quorum meets every write quorum and every read
/// quorum, over all subsets of `n` replicas.
fn quorums_intersect(n: usize, w: usize, r: usize) -> bool {
    let sets = |size: usize| (0u32..1 << n).filter(move |s| s.count_ones() as usize == size);
    sets(w).all(|a| sets(w).all(|b| a & b != 0) && sets(r).all(|b| a & b != 0))
}

/// R4: any two quorums intersect: for every configuration `Quorum::new`
/// accepts, with up to 9 replicas, every two write quorums share a replica,
/// and so does every write quorum with every read quorum. Exhaustive over
/// all subsets.
#[test]
fn any_two_quorums_intersect() {
    for n in 0..=9 {
        for w in 0..=n + 1 {
            for r in 0..=n + 1 {
                if Quorum::new(n, w, r).is_ok() {
                    assert!(quorums_intersect(n, w, r), "n {n}, w {w}, r {r}");
                }
            }
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// R4: every quorum is attainable: an accepted configuration has
    /// 1 ≤ w ≤ n and 1 ≤ r ≤ n.
    #[test]
    fn quorums_are_attainable(n in 0usize..12, w in 0usize..15, r in 0usize..15) {
        if let Ok(q) = Quorum::new(n, w, r) {
            prop_assert!(1 <= q.write() && q.write() <= q.n(), "{q:?}");
            prop_assert!(1 <= q.read() && q.read() <= q.n(), "{q:?}");
        }
    }

    /// R4: `Quorum::new` accepts exactly the valid configurations:
    /// 2w > n, r + w > n, w ≤ n and r ≤ n.
    #[test]
    fn quorum_new_accepts_exactly_the_valid_configurations(n in 0usize..12, w in 0usize..15, r in 0usize..15) {
        let valid = 2 * w > n && r + w > n && w <= n && r <= n;
        prop_assert_eq!(Quorum::new(n, w, r).is_ok(), valid);
    }

    /// R4: the majority is the smallest valid quorum: for n ≥ 1,
    /// w = r = ⌊n / 2⌋ + 1 > n / 2 is valid and one less is not; for n = 0
    /// there is no quorum, and `majority(0)` is refused.
    #[test]
    fn majority_is_the_smallest_valid_quorum(n in 0usize..64) {
        match Quorum::majority(n) {
            Err(e) => prop_assert!(n == 0 && e == Error::NoReplicas, "{n}: {e}"),
            Ok(m) => {
                prop_assert!(n >= 1);
                prop_assert_eq!((m.n(), m.write(), m.read()), (n, n / 2 + 1, n / 2 + 1));
                prop_assert!(2 * m.write() > n);
                prop_assert_eq!(Quorum::new(n, m.write(), m.read()), Ok(m));
                prop_assert!(Quorum::new(n, m.write() - 1, m.read()).is_err());
            }
        }
    }
}

// ---------------------------------------------------------------------------
// R7 scoped composition
// ---------------------------------------------------------------------------
//
// No scope object exists yet: today a call has a deadline, and the remaining
// time travels with each forwarded hop. This is a pure model of the law the
// scope object must keep: a child's deadline is the meet (min) of its
// parent's and its own, with "no deadline" as the top. When the scope object
// lands, these tests move to it.

/// A deadline; `None` is no deadline, later than every time.
type Deadline = Option<u64>;

fn meet(a: Deadline, b: Deadline) -> Deadline {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (x, None) | (None, x) => x,
    }
}

/// `a ≤ b`: a ends no later than b.
fn ends_by(a: Deadline, b: Deadline) -> bool {
    meet(a, b) == a
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// R7: deadlines form a meet-semilattice: meet is associative,
    /// commutative and idempotent, and "no deadline" is its identity.
    #[test]
    fn deadline_meet_is_a_semilattice(a in prop::option::of(0u64..50), b in prop::option::of(0u64..50), c in prop::option::of(0u64..50)) {
        prop_assert_eq!(meet(meet(a, b), c), meet(a, meet(b, c)));
        prop_assert_eq!(meet(a, b), meet(b, a));
        prop_assert_eq!(meet(a, a), a);
        prop_assert_eq!(meet(a, None), a);
    }

    /// R7: no child outlives its scope: down any chain of nested scopes,
    /// child deadline = min(parent, own), so each deadline ends no later than
    /// every enclosing one.
    #[test]
    fn no_child_outlives_its_scope(own in prop::collection::vec(prop::option::of(0u64..50), 1..8)) {
        let mut chain: Vec<Deadline> = vec![None];
        for d in own {
            let parent = *chain.last().unwrap();
            chain.push(meet(parent, d));
        }
        for (i, &inner) in chain.iter().enumerate() {
            for &outer in &chain[..i] {
                prop_assert!(ends_by(inner, outer));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// R8 effect keys
// ---------------------------------------------------------------------------

/// The value a writer writes with a stamp: a stamp and a writer name one
/// write (docs/protocol.md, section 7.2).
fn value_of(owner: WorkerId, s: Stamp) -> (WorkerId, Stamp) {
    (owner, s)
}

fn effects() -> impl Strategy<Value = Vec<(Stamp, u8)>> {
    prop::collection::vec((stamp(), 0u8..5), 0..16)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// R8: a sink fence takes each effect key at most once.
    #[test]
    fn sink_fence_takes_each_key_at_most_once(effects in effects()) {
        let mut sink = SinkFence::new();
        let mut taken = BTreeSet::new();
        for (token, id) in effects {
            if sink.accept(token, id).is_ok() {
                prop_assert!(taken.insert(id), "{id} taken twice");
            }
        }
        prop_assert_eq!(sink.len(), taken.len());
    }

    /// R8: a sink fence refuses stale tokens: an effect whose token is
    /// older than the newest accepted one is never taken, and the newest
    /// token only grows.
    #[test]
    fn sink_fence_refuses_stale_tokens(effects in effects()) {
        let mut sink = SinkFence::new();
        let mut newest: Option<Stamp> = None;
        for (token, id) in effects {
            let result = sink.accept(token, id);
            if newest.is_some_and(|n| token < n) {
                prop_assert!(result.is_err());
            }
            if result.is_ok() {
                newest = newest.max(Some(token));
            }
            prop_assert_eq!(sink.newest(), newest);
        }
    }

    /// R8: a sink fence is idempotent under duplicate delivery:
    /// apply(apply(s, (k, op)), (k, op)) = apply(s, (k, op)) in state, and
    /// the repeat is told apart from a first delivery: a taken effect
    /// delivered again is refused, as `Duplicate`, or as `Stale` once a
    /// newer token has come in between (fencing comes first, so a former
    /// holder learns it was superseded), and never changes the state.
    #[test]
    fn sink_fence_is_idempotent_under_duplicate_delivery(effects in effects(), again in any::<prop::sample::Index>()) {
        let mut sink = SinkFence::new();
        let mut taken = Vec::new();
        for &(token, id) in &effects {
            let first = sink.accept(token, id);
            if first.is_ok() {
                taken.push((token, id));
            }
            // An immediate repeat changes nothing, and is answered as a
            // duplicate if the first was taken, else as the first was.
            let before = sink.clone();
            let repeat = sink.accept(token, id);
            prop_assert_eq!(&sink, &before);
            match first {
                Ok(()) => prop_assert_eq!(repeat, Err(SinkRefusal::Duplicate)),
                refused => prop_assert_eq!(repeat, refused),
            }
        }
        if !taken.is_empty() {
            let (token, id) = *again.get(&taken);
            let before = sink.clone();
            let repeat = sink.accept(token, id);
            prop_assert_eq!(&sink, &before);
            let newest = sink.newest().expect("an effect was taken");
            let expected = if token < newest {
                SinkRefusal::Stale { newest }
            } else {
                SinkRefusal::Duplicate
            };
            prop_assert_eq!(repeat, Err(expected));
        }
    }

    /// R8 (Q14): a repeated stamped write is idempotent in state and in its
    /// reply: applying the same write (writer, stamp, value) twice in a row
    /// leaves the replica as once, and answers the same.
    #[test]
    fn replica_write_is_idempotent_in_state_and_reply(
        earlier in prop::collection::vec((1u64..4, stamp()), 0..6),
        owner in 1u64..4,
        s in stamp(),
    ) {
        let mut r = Replica::default();
        for (o, st) in earlier {
            let _ = r.apply(o, st, value_of(o, st));
        }
        let first = r.apply(owner, s, value_of(owner, s));
        let once = r.clone();
        let second = r.apply(owner, s, value_of(owner, s));
        prop_assert_eq!(&r, &once);
        prop_assert_eq!(first, second);
    }

    /// R8: a repeated register store is idempotent in state and reply: a
    /// replica that gets the same store twice holds and answers as once.
    #[test]
    fn register_store_is_idempotent_in_state_and_reply(
        earlier in prop::collection::vec((0u64..3, stamp(), 1u64..4), 0..6),
        epoch in 0u64..3,
        s in stamp(),
        writer in 1u64..4,
    ) {
        let mut r = RegisterReplica::new(1);
        let store = |epoch, stamp, writer| Request::Store {
            id: RequestId { op: writer, ..RequestId::default() },
            epoch,
            tag: register::Tag { stamp, writer, ..register::Tag::default() },
            value: Some(value_of(writer, stamp)),
            lineage: Vec::new(),
        };
        for (e, st, w) in earlier {
            r.handle(9, &[1, 2, 3], store(e, st, w));
        }
        let first = r.handle(9, &[1, 2, 3], store(epoch, s, writer));
        let once = r.clone();
        let second = r.handle(9, &[1, 2, 3], store(epoch, s, writer));
        prop_assert_eq!(&r, &once);
        prop_assert_eq!(&first, &second);
        let answered = matches!(first.answer, Answer::Stored | Answer::Fenced { .. });
        prop_assert!(answered, "{:?}", first);
    }
}

// ---------------------------------------------------------------------------
// R10 epoch counter
// ---------------------------------------------------------------------------

/// One step of an epoch counter run.
#[derive(Clone, Debug)]
enum EpochStep {
    /// Client `c` starts an operation, if it has none running: a read, an
    /// increment, or a compare-and-set from the last epoch it saw.
    Start { c: usize, kind: u8 },
    /// Delivers a message in flight, maybe keeping a copy.
    Deliver {
        pick: prop::sample::Index,
        keep: bool,
    },
    /// Loses a message in flight.
    Drop { pick: prop::sample::Index },
    /// Every running operation and recovery sends its current phase again.
    Resend,
    /// Replica `r` restarts with its stored state.
    Restart { r: usize },
    /// Replica `r` restarts without its state, and recovers.
    Lose { r: usize },
    /// Replicas in `side` (a bit set) can only reach each other and the
    /// clients in `side >> 3`; `0` heals.
    Partition { side: u8 },
}

fn epoch_steps() -> impl Strategy<Value = Vec<EpochStep>> {
    prop::collection::vec(
        prop_oneof![
            3 => (0usize..3, 0u8..3).prop_map(|(c, kind)| EpochStep::Start { c, kind }),
            12 => (any::<prop::sample::Index>(), prop::bool::weighted(0.1))
                .prop_map(|(pick, keep)| EpochStep::Deliver { pick, keep }),
            1 => any::<prop::sample::Index>().prop_map(|pick| EpochStep::Drop { pick }),
            2 => Just(EpochStep::Resend),
            1 => (0usize..3).prop_map(|r| EpochStep::Restart { r }),
            1 => (0usize..3).prop_map(|r| EpochStep::Lose { r }),
            1 => (0u8..64).prop_map(|side| EpochStep::Partition { side }),
        ],
        1..120,
    )
}

/// One operation of a run, as the client saw it.
#[derive(Clone, Debug)]
struct EpochCall {
    client: usize,
    kind: u8,
    expected: Epoch,
    call: usize,
    ret: Option<(usize, EpochOutcome)>,
}

/// Where a message goes: a replica, a client, or a recovering replica.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EpochTo {
    Replica(usize),
    Client(usize),
    Recovery(usize),
}

#[derive(Clone, Debug)]
enum EpochMsg {
    Request(WorkerId, EpochRequest),
    Reply(WorkerId, EpochReply),
}

struct EpochRun {
    replicas: Vec<EpochReplica>,
    incarnations: Vec<u64>,
    /// The recovery of each replica that lost its state, while it runs.
    recoveries: Vec<Option<Recovery>>,
    /// The largest epoch completed when each replica's last recovery
    /// started.
    floors: Vec<Epoch>,
    clients: Vec<EpochClient>,
    running: Vec<Option<(usize, EpochOp)>>,
    seen: Vec<Epoch>,
    net: Vec<(EpochTo, EpochMsg)>,
    side: u8,
    calls: Vec<EpochCall>,
    /// Whether no replica's epoch ever went down, restarts included.
    monotone: bool,
    /// Whether a recovering replica ever answered anything but
    /// `Recovering`.
    answered_while_recovering: bool,
    /// Whether a replica ended recovery without every epoch that
    /// completed before its recovery started.
    recovered_short: bool,
}

const CLIENT_IDS: [WorkerId; 3] = [10, 20, 30];

fn replica_id(r: usize) -> WorkerId {
    r as WorkerId + 1
}

impl EpochRun {
    fn new() -> Self {
        let config = || register::Config::majority([1, 2, 3]).unwrap();
        Self {
            replicas: (0..3).map(|_| EpochReplica::new(1)).collect(),
            incarnations: vec![1; 3],
            recoveries: vec![None, None, None],
            floors: vec![Epoch::ZERO; 3],
            clients: CLIENT_IDS
                .iter()
                .map(|&id| EpochClient::new(id, 1, config()))
                .collect(),
            running: vec![None, None, None],
            seen: vec![Epoch::ZERO; 3],
            net: Vec::new(),
            side: 0,
            calls: Vec::new(),
            monotone: true,
            answered_while_recovering: false,
            recovered_short: false,
        }
    }

    /// Whether a message between replica `r` and an endpoint gets through
    /// the partition.
    fn reaches(&self, r: usize, other: EpochTo) -> bool {
        if self.side == 0 {
            return true;
        }
        let inside = |bit: usize| self.side & (1 << bit) != 0;
        match other {
            EpochTo::Replica(o) | EpochTo::Recovery(o) => inside(r) == inside(o),
            EpochTo::Client(c) => inside(r) == inside(3 + c),
        }
    }

    fn send(&mut self, from: EpochTo, out: Vec<(WorkerId, EpochRequest)>) {
        let me = match from {
            EpochTo::Client(c) => CLIENT_IDS[c],
            EpochTo::Recovery(r) | EpochTo::Replica(r) => replica_id(r),
        };
        for (to, req) in out {
            let r = to as usize - 1;
            if self.reaches(r, from) {
                self.net
                    .push((EpochTo::Replica(r), EpochMsg::Request(me, req)));
            }
        }
    }

    /// The largest epoch of an increment or swap that completed by now.
    fn completed_max(&self) -> Epoch {
        self.calls
            .iter()
            .filter_map(|c| match c.ret {
                Some((_, EpochOutcome::Incremented(e) | EpochOutcome::Swapped(e))) => Some(e),
                _ => None,
            })
            .max()
            .unwrap_or(Epoch::ZERO)
    }

    fn step(&mut self, now: usize, step: &EpochStep) {
        match *step {
            EpochStep::Start { c, kind } if self.running[c].is_none() => {
                let expected = self.seen[c];
                let (op, out) = match kind {
                    0 => self.clients[c].read(),
                    1 => self.clients[c].increment(),
                    _ => self.clients[c].advance_if(expected),
                };
                self.calls.push(EpochCall {
                    client: c,
                    kind,
                    expected,
                    call: now,
                    ret: None,
                });
                self.running[c] = Some((self.calls.len() - 1, op));
                self.send(EpochTo::Client(c), out);
            }
            EpochStep::Start { .. } => {}
            EpochStep::Deliver { pick, keep } if !self.net.is_empty() => {
                let i = pick.index(self.net.len());
                let (to, msg) = if keep {
                    self.net[i].clone()
                } else {
                    self.net.swap_remove(i)
                };
                self.deliver(now, to, msg);
            }
            EpochStep::Drop { pick } if !self.net.is_empty() => {
                let i = pick.index(self.net.len());
                self.net.swap_remove(i);
            }
            EpochStep::Deliver { .. } | EpochStep::Drop { .. } => {}
            EpochStep::Resend => {
                for c in 0..3 {
                    if let Some((_, op)) = &mut self.running[c] {
                        let out = op.tick();
                        self.send(EpochTo::Client(c), out);
                    }
                }
                for r in 0..3 {
                    if let Some(rec) = &self.recoveries[r] {
                        let out = rec.resend();
                        self.send(EpochTo::Recovery(r), out);
                    }
                }
            }
            EpochStep::Restart { r } => {
                // Recovery state is volatile: a replica that restarts while
                // recovering is still without its state.
                self.incarnations[r] += 1;
                let inc = self.incarnations[r];
                if self.replicas[r].is_recovering() {
                    self.lose(r);
                } else {
                    let before = self.replicas[r].accepted();
                    let durable: EpochDurable = self.replicas[r].durable().clone();
                    self.replicas[r] = EpochReplica::from_durable(durable, inc);
                    if self.replicas[r].accepted() < before {
                        self.monotone = false;
                    }
                }
            }
            EpochStep::Lose { r } => {
                self.incarnations[r] += 1;
                self.lose(r);
            }
            EpochStep::Partition { side } => self.side = side,
        }
    }

    fn lose(&mut self, r: usize) {
        let inc = self.incarnations[r];
        self.replicas[r] = EpochReplica::recovering(inc);
        let config = register::Config::majority([1, 2, 3]).unwrap();
        let (rec, out) = Recovery::start(replica_id(r), inc, config, 1);
        self.recoveries[r] = Some(rec);
        self.floors[r] = self.completed_max();
        self.send(EpochTo::Recovery(r), out);
    }

    fn deliver(&mut self, now: usize, to: EpochTo, msg: EpochMsg) {
        match (to, msg) {
            (EpochTo::Replica(r), EpochMsg::Request(from, req)) => {
                let before = self.replicas[r].accepted();
                let recovering = self.replicas[r].is_recovering();
                let reply = self.replicas[r].handle(from, req);
                if recovering && reply.answer != epoch::EpochAnswer::Recovering {
                    self.answered_while_recovering = true;
                }
                if self.replicas[r].accepted() < before {
                    self.monotone = false;
                }
                let back = match from {
                    10 => EpochTo::Client(0),
                    20 => EpochTo::Client(1),
                    30 => EpochTo::Client(2),
                    w => EpochTo::Recovery(w as usize - 1),
                };
                if self.reaches(r, back) {
                    self.net.push((back, EpochMsg::Reply(replica_id(r), reply)));
                }
            }
            (EpochTo::Client(c), EpochMsg::Reply(from, reply)) => {
                let Some((call, op)) = &mut self.running[c] else {
                    return;
                };
                let call = *call;
                let out = op.handle(from, reply);
                if let Some(outcome) = op.outcome() {
                    self.calls[call].ret = Some((now, outcome));
                    match outcome {
                        EpochOutcome::Read(e)
                        | EpochOutcome::Incremented(e)
                        | EpochOutcome::Swapped(e)
                        | EpochOutcome::Mismatch(e) => self.seen[c] = self.seen[c].max(e),
                        EpochOutcome::Conflict => {}
                    }
                    self.running[c] = None;
                } else {
                    self.send(EpochTo::Client(c), out);
                }
            }
            (EpochTo::Recovery(r), EpochMsg::Reply(from, reply)) => {
                let Some(rec) = &mut self.recoveries[r] else {
                    return;
                };
                rec.handle(from, reply);
                if let Some(found) = rec.done().cloned() {
                    if found.epoch < self.floors[r] {
                        self.recovered_short = true;
                    }
                    self.replicas[r].recover(&found);
                    self.recoveries[r] = None;
                }
            }
            _ => {}
        }
    }
}

fn run_epochs(steps: &[EpochStep]) -> EpochRun {
    let mut run = EpochRun::new();
    for (now, step) in steps.iter().enumerate() {
        run.step(now, step);
    }
    // Heal, and let operations finish, so that runs complete calls.
    // Competing compare-and-sets may reject each other without end: the
    // delivery budget bounds that.
    run.side = 0;
    let mut now = steps.len();
    for _ in 0..8 {
        run.step(now, &EpochStep::Resend);
        drain(&mut run, &mut now);
    }
    run
}

/// Delivers the messages in flight, newest first, up to a budget.
fn drain(run: &mut EpochRun, now: &mut usize) {
    let budget = *now + 400;
    while let Some((to, msg)) = run.net.pop() {
        *now += 1;
        run.deliver(*now, to, msg);
        if *now > budget {
            break;
        }
    }
}

/// The epoch an increment or a swap made, for completed ones.
fn made(c: &EpochCall) -> Option<(usize, Epoch)> {
    match c.ret {
        Some((t, EpochOutcome::Incremented(e) | EpochOutcome::Swapped(e))) => Some((t, e)),
        _ => None,
    }
}

/// The epoch a read or a mismatch found, for completed ones.
fn found(c: &EpochCall) -> Option<(usize, Epoch)> {
    match c.ret {
        Some((t, EpochOutcome::Read(e) | EpochOutcome::Mismatch(e))) => Some((t, e)),
        _ => None,
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    /// R10 law 1: a replica's epoch never decreases, whatever requests it
    /// handles, and across restarts with its stored state.
    #[test]
    fn epoch_replicas_are_monotone(steps in epoch_steps()) {
        prop_assert!(run_epochs(&steps).monotone);
    }

    /// R10 law 2: no two completed increments (or swaps) return the same
    /// epoch, and each names its maker and the maker's incarnation.
    #[test]
    fn epoch_increments_are_unique(steps in epoch_steps()) {
        let run = run_epochs(&steps);
        let mut made_epochs = BTreeSet::new();
        for c in &run.calls {
            if let Some((_, e)) = made(c) {
                prop_assert!(made_epochs.insert(e), "{e:?} made twice");
                prop_assert_eq!(e.maker, CLIENT_IDS[c.client]);
                prop_assert_eq!(e.incarnation, 1);
            }
        }
    }

    /// R10 law 3: an increment that completes before another starts returns
    /// a smaller epoch with a smaller number.
    #[test]
    fn epoch_increments_are_ordered_in_real_time(steps in epoch_steps()) {
        let run = run_epochs(&steps);
        for a in &run.calls {
            for b in &run.calls {
                if let (Some((ta, ea)), Some(_)) = (made(a), made(b))
                    && ta < b.call
                {
                    let (_, eb) = made(b).unwrap();
                    prop_assert!(ea.number < eb.number, "{ea:?} then {eb:?}");
                }
            }
        }
    }

    /// R10 law 4: a read that starts after an increment completed returns
    /// that epoch or a larger one; reads never go back in real time; and a
    /// compare-and-set swaps only from the epoch the counter held.
    #[test]
    fn epoch_reads_see_completed_increments(steps in epoch_steps()) {
        let run = run_epochs(&steps);
        for r in &run.calls {
            let Some((tr, er)) = found(r) else { continue };
            for w in &run.calls {
                if let Some((tw, ew)) = made(w).or(found(w))
                    && tw < r.call
                {
                    prop_assert!(er >= ew, "read {er:?} after {ew:?}");
                }
                if let Some((_, ew)) = made(w)
                    && tr < w.call
                {
                    prop_assert!(er < ew, "read {er:?} before {ew:?} was made");
                }
            }
            if r.kind == 2 {
                prop_assert_ne!(er, r.expected, "a mismatch found what it expected");
            }
        }
        for s in &run.calls {
            let Some((_, es)) = made(s).filter(|_| s.kind == 2) else { continue };
            // Nothing completed between the expected epoch and the swap's.
            for o in &run.calls {
                if let Some((_, eo)) = made(o).or(found(o)) {
                    prop_assert!(!(s.expected < eo && eo < es), "{eo:?} inside a swap from {:?} to {es:?}", s.expected);
                }
            }
        }
    }

    /// R10 law 5: a side of a partition without a quorum of the replicas
    /// completes nothing, however long it runs.
    #[test]
    fn epoch_needs_a_quorum(steps in epoch_steps(), lone in 0usize..3, kinds in prop::collection::vec(0u8..3, 3)) {
        let mut run = run_epochs(&steps);
        // Replica `lone` and every client on one side; the rest away.
        run.side = (1 << lone) | (0b111 << 3);
        run.net.clear();
        let start = run.calls.len();
        let mut now = 100_000;
        for (c, &kind) in kinds.iter().enumerate() {
            run.step(now, &EpochStep::Start { c, kind });
        }
        for _ in 0..4 {
            now += 1;
            run.step(now, &EpochStep::Resend);
            drain(&mut run, &mut now);
        }
        for c in &run.calls[start..] {
            prop_assert!(c.ret.is_none(), "{c:?} completed on a minority");
        }
    }

    /// R10 law 6: a replica that lost its state answers only `recovering`
    /// until it has read a quorum of the others, and then holds every epoch
    /// completed before its recovery started.
    #[test]
    fn epoch_recovery_reads_a_quorum_first(steps in epoch_steps()) {
        let run = run_epochs(&steps);
        prop_assert!(!run.answered_while_recovering);
        prop_assert!(!run.recovered_short);
    }
}

/// The epoch counter's runs must exercise what the laws are about: losses
/// of state, recoveries, swaps and mismatches.
#[test]
fn epoch_runs_cover_recovery_and_compare_and_set() {
    use proptest::strategy::ValueTree;
    let mut runner = proptest::test_runner::TestRunner::deterministic();
    let (mut recovered, mut swapped, mut mismatched, mut incremented) = (0, 0, 0, 0);
    for _ in 0..200 {
        let steps = epoch_steps().new_tree(&mut runner).unwrap().current();
        let run = run_epochs(&steps);
        recovered += steps
            .iter()
            .filter(|s| matches!(s, EpochStep::Lose { .. }))
            .count()
            * usize::from(run.recoveries.iter().all(Option::is_none));
        for c in &run.calls {
            match c.ret {
                Some((_, EpochOutcome::Swapped(_))) => swapped += 1,
                Some((_, EpochOutcome::Mismatch(_))) => mismatched += 1,
                Some((_, EpochOutcome::Incremented(_))) => incremented += 1,
                _ => {}
            }
        }
    }
    assert!(recovered > 20, "{recovered} recoveries");
    assert!(
        swapped > 20 && mismatched > 5 && incremented > 50,
        "{swapped} {mismatched} {incremented}"
    );
}

/// A replica's stored state round-trips: a restart with it answers as
/// before.
#[test]
fn an_epoch_replica_restarts_from_its_durable_state() {
    let mut r = EpochReplica::new(1);
    let e = Epoch {
        number: 3,
        maker: 7,
        incarnation: 2,
    };
    let id = RequestId::default();
    r.handle(
        9,
        EpochRequest::Store {
            id,
            epoch: e,
            ballot: e,
        },
    );
    r.handle(
        2,
        EpochRequest::Recover {
            id: RequestId {
                incarnation: 5,
                ..id
            },
        },
    );
    let back = EpochReplica::from_durable(r.durable().clone(), 2);
    assert_eq!(back.durable(), r.durable());
    assert_eq!(back.durable().recovered, vec![(2, 5)]);
}
