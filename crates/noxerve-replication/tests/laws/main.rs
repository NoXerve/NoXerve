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
//! - Reconciliation, which R1's deltas travel by: digests, pieces, what a
//!   copy covers, and the exchange ([`noxerve_replication::reconcile`]).
//!
//! Placement (R5) and fan-out trees (R6) are tested in `noxerve-placement`.
//! Inputs come from small ranges so that ties and collisions are frequent;
//! case counts keep the whole file to a few seconds.

use std::collections::BTreeSet;

use noxerve_placement::WorkerId;
use noxerve_replication::hold::{SinkFence, SinkRefusal};
use noxerve_replication::map::{self, Map};
use noxerve_replication::register::{self, Answer, RegisterReplica, Request, RequestId};
use noxerve_replication::{Error, Quorum, Replica, Stamp};
use proptest::prelude::*;

mod epochs;
mod generators;
mod merge;
mod reconcile;
#[path = "../reconcile_net/mod.rs"]
mod reconcile_net;
mod stamps;

use generators::{map_entry, map_from, map_join, stamp};

const CASES: u32 = 256;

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
        let first = r.handle(9, &[1, 2, 3], store(epoch, s, writer)).unwrap();
        let once = r.clone();
        let second = r.handle(9, &[1, 2, 3], store(epoch, s, writer)).unwrap();
        prop_assert_eq!(&r, &once);
        prop_assert_eq!(&first, &second);
        let answered = matches!(first.answer, Answer::Stored | Answer::Fenced { .. });
        prop_assert!(answered, "{:?}", first);
    }
}
