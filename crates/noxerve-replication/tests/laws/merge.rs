//! R1 merge: the laws of `map`, `log` and `blob` merges, optimal deltas and
//! the inflation filter.

use noxerve_replication::blob::{Manifest, chunk_hash};
use noxerve_replication::log::{self, Log};
use noxerve_replication::map::{self, Delta, Map, MapReplica};
use proptest::prelude::*;

use super::CASES;
use super::generators::{
    a_log, a_map, blob_data, blob_join, blob_state, blob_store, held, honest_entries, log_entry,
    log_from, log_join, log_le, map_from, map_join, map_le, map_of_delta, premise, puts,
};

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
