//! Law tests for the data algebra: the lattice carriers of results, the
//! change group of Z-sets and its edge (R12), and queries labelled
//! monotone or linear, their composition, derived state and partitioned
//! derived state (R13). One property test per law, named after the law,
//! with the law stated in its doc comment.
//!
//! Maps are generated with one write per tag, as the tag order guarantees
//! (R3): a tag fixes the key it was written to, the premise it named and
//! the value it wrote.

use std::num::NonZeroUsize;

use noxerve_replication::Stamp;
use noxerve_replication::lattice::{Lattice, Max, Min, Pointwise, Set};
use noxerve_replication::log::{self, Log};
use noxerve_replication::map::{self, Delta, Map};
use noxerve_replication::partition::{Contributions, Partitioned};
use noxerve_replication::query::{
    Carrier, Compose, Derived, Label, Query, both, edge, filter, flat_image, fold, group_by, image,
    join, label_of, laws, nest, rekey, revalue, union, weigh,
};
use noxerve_replication::zset::{Group, Rows, ZSet};
use proptest::prelude::*;
use proptest::sample::Index;

const CASES: u32 = 256;

// ---------------------------------------------------------------------------
// Generators
// ---------------------------------------------------------------------------

/// The one write a tag names: its key, its premise and its value (or a
/// removal) are functions of the tag.
fn write((counter, writer, incarnation): (u64, u64, u64)) -> (Vec<u8>, map::Premise, map::Entry) {
    let h = counter * 31 + writer * 7 + incarnation * 3;
    let value = (h % 4 != 0).then(|| vec![(h % 11) as u8]);
    let premise = map::Premise {
        stamp: Stamp {
            epoch: 0,
            sequence: h % 3,
        },
        ..map::Premise::default()
    };
    (
        vec![(h % 5) as u8],
        premise,
        map::Entry {
            tag: map::Tag {
                counter,
                writer,
                incarnation,
            },
            value,
        },
    )
}

fn a_map() -> impl Strategy<Value = Map> {
    prop::collection::vec((0u64..8, 1u64..4, 0u64..2), 0..8).prop_map(|tags| {
        let mut d = Delta::default();
        for t in tags {
            let (k, c, e) = write(t);
            d.insert_with(k, c, e);
        }
        Map::from(d)
    })
}

fn a_set() -> impl Strategy<Value = Set<u8>> {
    prop::collection::btree_set(0u8..16, 0..8).prop_map(Set::from_iter)
}

fn a_zset() -> impl Strategy<Value = ZSet<u8>> {
    prop::collection::vec((0u8..10, -3i64..4), 0..8).prop_map(ZSet::from_iter)
}

fn a_relation() -> impl Strategy<Value = Set<(u8, u8)>> {
    prop::collection::btree_set((0u8..4, 0u8..4), 0..6).prop_map(Set::from_iter)
}

fn a_weighted_relation() -> impl Strategy<Value = ZSet<(u8, u8)>> {
    prop::collection::vec(((0u8..4, 0u8..4), -2i64..3), 0..6).prop_map(ZSet::from_iter)
}

fn a_pointwise() -> impl Strategy<Value = Pointwise<u8, Max<u8>>> {
    prop::collection::vec((0u8..4, 0u8..8), 0..6).prop_map(|v| {
        let mut p = Pointwise::new();
        for (k, m) in v {
            p.insert(k, Max::of(m));
        }
        p
    })
}

/// A sequence of changes drawn from a pool, so that a change may come
/// again: a duplicate delivery.
fn changes<T: Clone + std::fmt::Debug>(
    pool: impl Strategy<Value = T>,
) -> impl Strategy<Value = Vec<T>> {
    (
        prop::collection::vec(pool, 1..5),
        prop::collection::vec(any::<Index>(), 0..10),
    )
        .prop_map(|(pool, picks)| {
            picks
                .iter()
                .map(|i| pool[i.index(pool.len())].clone())
                .collect()
        })
}

fn pairs<A: Clone + std::fmt::Debug, B: Clone + std::fmt::Debug>(
    a: impl Strategy<Value = A>,
    b: impl Strategy<Value = B>,
) -> impl Strategy<Value = Vec<(A, B)>> {
    changes((a, b))
}

/// The block of a byte: the split used by the partition tests.
fn block_of(b: u8, n: usize) -> usize {
    (b as usize * 7 + 3) % n
}

type Row = (Vec<u8>, Vec<u8>);

/// Two relations, the input of a monotone join.
type Relations = (Set<(u8, u8)>, Set<(u8, u8)>);

/// Two weighted relations, the input of a linear join.
type Weighted = (ZSet<(u8, u8)>, ZSet<(u8, u8)>);

// ---------------------------------------------------------------------------
// The queries under test
// ---------------------------------------------------------------------------
//
// Each is a function so that every test builds the same composite.

/// Monotone on a map: keep even values, halve them, group by key parity.
fn map_pipeline() -> impl Query<Map, Out = Pointwise<u8, Map>> + Clone {
    filter(|r: &Row| r.1[0].is_multiple_of(2))
        .then(revalue(|_: &[u8], v: &[u8]| vec![v[0] / 2]))
        .then(nest(|k: &[u8]| k[0] % 2))
}

/// Monotone on a map: every key moved to its parity; keys that meet keep
/// the newest write.
fn map_rekeyed() -> impl Query<Map, Out = Map> + Clone {
    rekey(|k: &[u8]| vec![k[0] % 2])
}

/// Monotone on a set: keep even rows, divide by 3, maximum per parity.
fn set_pipeline() -> impl Query<Set<u8>, Out = Pointwise<u8, Max<u8>>> + Clone {
    filter(|x: &u8| x.is_multiple_of(2))
        .then(image(|x: &u8| x / 3))
        .then(group_by(|x: &u8| x % 2, |x: &u8| Max::of(*x)))
}

/// Monotone on a set: each row and its successor, then the minimum.
fn set_flat() -> impl Query<Set<u8>, Out = Min<u8>> + Clone {
    flat_image(|x: &u8| [*x, x.wrapping_add(1)]).then(fold(|x: &u8| Min::of(*x)))
}

/// Linear on a Z-set: keep rows below 8, weigh each by its value plus
/// one, sum by parity.
fn zset_pipeline() -> impl Query<ZSet<u8>, Out = ZSet<u8>> + Clone {
    filter(|x: &u8| *x < 8)
        .then(weigh(|x: &u8| i64::from(*x) + 1))
        .then(image(|x: &u8| x % 2))
}

/// Linear on a Z-set: each row and its double.
fn zset_flat() -> impl Query<ZSet<u8>, Out = ZSet<u8>> + Clone {
    flat_image(|x: &u8| [*x, x.wrapping_mul(2)])
}

/// Linear on a map, through the edge: the number of present keys per
/// value class.
fn map_count() -> impl Query<Map, Out = ZSet<u8>> + Clone {
    edge().then(image(|r: &Row| r.1[0] % 3))
}

/// Linear on a map, through the edge after a monotone stage: the sum of
/// the values per key parity, over the values not divisible by 3.
fn map_sum() -> impl Query<Map, Out = ZSet<u8>> + Clone {
    filter(|r: &Row| !r.1[0].is_multiple_of(3))
        .then(edge())
        .then(weigh(|r: &Row| i64::from(r.1[0])))
        .then(image(|r: &Row| r.0[0] % 2))
}

/// Linear on a set, through the edge after an image that makes rows
/// meet: the number of distinct classes, by class parity.
fn set_distinct() -> impl Query<Set<u8>, Out = ZSet<u8>> + Clone {
    image(|x: &u8| x % 5)
        .then(edge())
        .then(image(|x: &u8| x % 2))
}

/// Linear on a map, through the edge after grouping: the present rows
/// of each key-parity group.
fn nested_rows() -> impl Query<Map, Out = ZSet<(u8, Row)>> + Clone {
    nest(|k: &[u8]| k[0] % 2).then(edge())
}

/// Linear on a pointwise maximum: the current maxima, through the edge.
fn pointwise_rows() -> impl Query<Pointwise<u8, Max<u8>>, Out = ZSet<(u8, u8)>> + Clone {
    edge()
}

fn set_join() -> impl Query<Relations, Out = Set<(u8, u8)>> + Clone {
    join().then(image(|(_, a, b): &(u8, u8, u8)| (*a, *b)))
}

fn zset_join() -> impl Query<Weighted, Out = ZSet<(u8, u8, u8)>> + Clone {
    join().then(weigh(|(k, _, _): &(u8, u8, u8)| i64::from(*k) + 1))
}

/// A planted fault: the size of a set as a maximum. Monotone in the
/// order, but not join-preserving, so not an operator.
#[derive(Clone)]
struct Size;

impl Query<Set<u8>> for Size {
    type Out = Max<usize>;
    type Kept = ();
    const HOMOMORPHISM: bool = true;
    fn eval(&self, input: &Set<u8>) -> Max<usize> {
        if input.is_empty() {
            Max(None)
        } else {
            Max::of(input.len())
        }
    }
    fn step(&self, _: &mut (), change: &Set<u8>) -> Max<usize> {
        self.eval(change)
    }
}

/// A planted fault: squares every weight. Not linear.
#[derive(Clone)]
struct Square;

impl Query<ZSet<u8>> for Square {
    type Out = ZSet<u8>;
    type Kept = ();
    const HOMOMORPHISM: bool = true;
    fn eval(&self, input: &ZSet<u8>) -> ZSet<u8> {
        input.iter().map(|(t, w)| (*t, w.wrapping_mul(w))).collect()
    }
    fn step(&self, _: &mut (), change: &ZSet<u8>) -> ZSet<u8> {
        self.eval(change)
    }
}

// ---------------------------------------------------------------------------
// R1: the lattice carriers of results
// ---------------------------------------------------------------------------

fn lattice_laws<L: Lattice>(a: &L, b: &L, c: &L) -> Result<(), TestCaseError> {
    prop_assert_eq!(a.joined(&b.joined(c)), a.joined(b).joined(c));
    prop_assert_eq!(a.joined(b), b.joined(a));
    prop_assert_eq!(a.joined(a), a.clone());
    prop_assert_eq!(L::default().joined(a), a.clone());
    prop_assert!(a.le(&a.joined(b)) && b.le(&a.joined(b)));
    let mut x = a.clone();
    prop_assert_eq!(x.join(b), !b.le(a));
    Ok(())
}

fn delta_laws<L: Lattice>(a: &L, b: &L) -> Result<(), TestCaseError> {
    let d = a.delta(b);
    prop_assert_eq!(d.joined(b), a.joined(b));
    prop_assert!(d.le(a));
    prop_assert!(a.delta(a).is_bottom());
    Ok(())
}

fn accumulate_laws<C: Carrier + Lattice>(x: &C, c: &C) -> Result<(), TestCaseError> {
    let mut r = x.clone();
    let took = r.accumulate(c);
    prop_assert_eq!(&took, &c.delta(x));
    prop_assert_eq!(&r, &x.joined(c));
    prop_assert!(r.accumulate(c).is_bottom());
    Ok(())
}

fn contributions() -> impl Strategy<Value = Contributions<ZSet<u8>>> {
    prop::collection::vec((0u64..3, 0u64..3, 0u64..3, a_zset()), 0..4).prop_map(|v| {
        let mut c = Contributions::new();
        for (block, epoch, sequence, partial) in v {
            c.join(&Contributions::of(
                block,
                Stamp { epoch, sequence },
                partial,
            ));
        }
        c
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(CASES))]

    /// R1 (carriers): every carrier of monotone results is a
    /// join-semilattice: join is associative, commutative and idempotent,
    /// ⊥ is its identity, it is an upper bound, and it reports exactly
    /// whether the value grew.
    #[test]
    fn carriers_are_join_semilattices(
        (a, b, c) in (a_set(), a_set(), a_set()),
        (p, q, r) in (a_pointwise(), a_pointwise(), a_pointwise()),
        (x, y, z) in (0u8..5, 0u8..5, 0u8..5),
        (m, n, o) in (a_map(), a_map(), a_map()),
        (s, t, u) in (contributions(), contributions(), contributions()),
    ) {
        lattice_laws(&a, &b, &c)?;
        lattice_laws(&p, &q, &r)?;
        lattice_laws(&Max::of(x), &Max::of(y), &Max(None::<u8>))?;
        lattice_laws(&Min::of(x), &Min::of(y), &Min::of(z))?;
        lattice_laws(&Min(None::<u8>), &Min::of(y), &Min::of(z))?;
        lattice_laws(&(a.clone(), Max::of(x)), &(b.clone(), Max::of(y)), &(c, Max::of(z)))?;
        lattice_laws(&m, &n, &o)?;
        lattice_laws(&s, &t, &u)?;
    }

    /// R1 (carriers): the optimal delta brings the base up: Δ(a, b) ⊔ b =
    /// a ⊔ b; it is part of a; and Δ(a, a) = ⊥.
    #[test]
    fn carrier_optimal_delta_joined_with_its_base_is_the_join(
        (a, b) in (a_set(), a_set()),
        (p, q) in (a_pointwise(), a_pointwise()),
        (x, y) in (prop::option::of(0u8..5), prop::option::of(0u8..5)),
        (m, n) in (a_map(), a_map()),
        (s, t) in (contributions(), contributions()),
    ) {
        delta_laws(&a, &b)?;
        delta_laws(&p, &q)?;
        delta_laws(&Max(x), &Max(y))?;
        delta_laws(&Min(x), &Min(y))?;
        delta_laws(&(a, Max(x)), &(b, Max(y)))?;
        delta_laws(&m, &n)?;
        delta_laws(&s, &t)?;
    }

    /// R1 (carriers): accumulating a change into a monotone result returns
    /// exactly the parts that raised it, Δ(change, result), and a change
    /// accumulated twice returns ⊥ the second time.
    #[test]
    fn accumulating_a_monotone_change_returns_what_raised_the_result(
        (a, b) in (a_set(), a_set()),
        (p, q) in (a_pointwise(), a_pointwise()),
        (m, n) in (a_map(), a_map()),
        (s, t) in (contributions(), contributions()),
    ) {
        accumulate_laws(&a, &b)?;
        accumulate_laws(&p, &q)?;
        accumulate_laws(&m, &n)?;
        accumulate_laws(&s, &t)?;
    }
}

// ---------------------------------------------------------------------------
// R12: the change group and the edge
// ---------------------------------------------------------------------------

fn edge_laws<L: Rows>(x: &L, deltas: &[L]) -> Result<(), TestCaseError> {
    let mut state = x.clone();
    let mut sum = x.rows();
    for d in deltas {
        let before = state.clone();
        let change = state.edge(d);
        prop_assert_eq!(&state, &before.joined(d));
        prop_assert_eq!(&change, &state.rows().minus(&before.rows()));
        prop_assert!(state.edge(d).is_zero());
        sum.add(&change);
    }
    prop_assert_eq!(sum, state.rows());
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(CASES))]

    /// R12: Z-sets under addition are an abelian group: addition is
    /// associative and commutative, 0 is its identity, and z + (−z) = 0.
    #[test]
    fn zset_addition_is_an_abelian_group(a in a_zset(), b in a_zset(), c in a_zset()) {
        prop_assert_eq!(a.plus(&b.plus(&c)), a.plus(&b).plus(&c));
        prop_assert_eq!(a.plus(&b), b.plus(&a));
        prop_assert_eq!(a.plus(&ZSet::new()), a.clone());
        prop_assert!(a.plus(&a.neg()).is_zero());
        prop_assert_eq!(a.neg().neg(), a.clone());
        prop_assert!(a.iter().all(|(_, w)| w != 0));
    }

    /// R12: weights are integers modulo 2⁶⁴, so the group laws hold on
    /// overflow too.
    #[test]
    fn zset_weights_wrap_and_stay_a_group(w in any::<i64>(), v in any::<i64>()) {
        let a = ZSet::weighted(0u8, w);
        let b = ZSet::weighted(0u8, v);
        prop_assert_eq!(a.plus(&b), b.plus(&a));
        prop_assert!(a.plus(&a.neg()).is_zero());
        prop_assert_eq!(a.plus(&b).weight(&0), w.wrapping_add(v));
    }

    /// R12: the edge is the change of the rows: edge(x, δ) = rows(x ⊔ δ) −
    /// rows(x), and it moves x to x ⊔ δ; edge(x ⊔ δ, δ) = 0, so a
    /// duplicate delivery yields nothing; and the changes add up to the
    /// rows of the state reached: rows(x₀) + Σ edge = rows(xₙ). For maps,
    /// sets, maxima, minima and pointwise maxima.
    #[test]
    fn edge_is_the_change_of_the_rows(
        (m, ms) in (a_map(), changes(a_map())),
        (s, ss) in (a_set(), changes(a_set())),
        (p, ps) in (a_pointwise(), changes(a_pointwise())),
        xs in prop::collection::vec(prop::option::of(0u8..6), 0..6),
    ) {
        edge_laws(&m, &ms)?;
        edge_laws(&s, &ss)?;
        edge_laws(&p, &ps)?;
        let maxima: Vec<Max<u8>> = xs.iter().copied().map(Max).collect();
        let minima: Vec<Min<u8>> = xs.iter().copied().map(Min).collect();
        edge_laws(&Max(None), &maxima)?;
        edge_laws(&Min(None), &minima)?;
    }
}

// ---------------------------------------------------------------------------
// R13: operators, composition and derived state
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig::with_cases(CASES))]

    /// R13: monotone operators commute with joins: Q(a ⊔ b) = Q(a) ⊔ Q(b)
    /// and Q(⊥) = ⊥. For filter, image, flat image, fold and group on
    /// sets; filter, rekey, revalue and nest on maps; union; pairing; and
    /// their composites.
    #[test]
    fn monotone_operators_commute_with_joins(
        (a, b) in (a_set(), a_set()),
        (m, n) in (a_map(), a_map()),
        (c, d) in (a_set(), a_set()),
    ) {
        prop_assert!(laws::preserves(&filter(|x: &u8| x.is_multiple_of(3)), &a, &b));
        prop_assert!(laws::preserves(&image(|x: &u8| x / 4), &a, &b));
        prop_assert!(laws::preserves(&set_flat(), &a, &b));
        prop_assert!(laws::preserves(&fold(|x: &u8| Max::of(*x)), &a, &b));
        prop_assert!(laws::preserves(&set_pipeline(), &a, &b));
        prop_assert!(laws::preserves(&filter(|r: &Row| r.1[0] > 4), &m, &n));
        prop_assert!(laws::preserves(&map_rekeyed(), &m, &n));
        prop_assert!(laws::preserves(&revalue(|k: &[u8], v: &[u8]| vec![k[0] ^ v[0]]), &m, &n));
        prop_assert!(laws::preserves(&map_pipeline(), &m, &n));
        prop_assert!(laws::preserves(&union(), &(a.clone(), c.clone()), &(b.clone(), d.clone())));
        prop_assert!(laws::preserves(&both(set_flat(), set_pipeline()), &a, &b));
        prop_assert_eq!(label_of(&set_pipeline()), Label::Monotone);
        prop_assert_eq!(label_of(&map_pipeline()), Label::Monotone);
    }

    /// R13: linear operators distribute over sums: Q(a + b) = Q(a) + Q(b)
    /// and Q(0) = 0, hence Q(−a) = −Q(a). For filter, image, flat image
    /// and weigh on Z-sets; union; pairing; and their composites.
    #[test]
    fn linear_operators_distribute_over_sums(
        (a, b) in (a_zset(), a_zset()),
        (c, d) in (a_zset(), a_zset()),
    ) {
        prop_assert!(laws::preserves(&filter(|x: &u8| x.is_multiple_of(3)), &a, &b));
        prop_assert!(laws::preserves(&image(|x: &u8| x / 4), &a, &b));
        prop_assert!(laws::preserves(&zset_flat(), &a, &b));
        prop_assert!(laws::preserves(&weigh(|x: &u8| i64::from(*x) - 3), &a, &b));
        prop_assert!(laws::preserves(&zset_pipeline(), &a, &b));
        prop_assert!(laws::preserves(&union(), &(a.clone(), c.clone()), &(b.clone(), d.clone())));
        prop_assert!(laws::preserves(&both(zset_flat(), zset_pipeline()), &a, &b));
        prop_assert_eq!(zset_pipeline().eval(&a.neg()), zset_pipeline().eval(&a).neg());
        prop_assert_eq!(label_of(&zset_pipeline()), Label::Linear);
    }

    /// R13: the join of two sets is a bimorphism: it commutes with joins
    /// in each argument, (a ⊔ a′) ⋈ b = (a ⋈ b) ⊔ (a′ ⋈ b) and a ⋈ (b ⊔ b′)
    /// = (a ⋈ b) ⊔ (a ⋈ b′), and ⊥ ⋈ b = a ⋈ ⊥ = ⊥.
    #[test]
    fn set_join_is_a_bimorphism(a in a_relation(), a2 in a_relation(), b in a_relation(), b2 in a_relation()) {
        let j = |x: &Set<(u8, u8)>, y: &Set<(u8, u8)>| join().eval(&(x.clone(), y.clone()));
        prop_assert_eq!(j(&a.joined(&a2), &b), j(&a, &b).joined(&j(&a2, &b)));
        prop_assert_eq!(j(&a, &b.joined(&b2)), j(&a, &b).joined(&j(&a, &b2)));
        prop_assert!(j(&Set::new(), &b).is_empty() && j(&a, &Set::new()).is_empty());
    }

    /// R13: the join of two Z-sets is bilinear: it distributes over sums
    /// in each argument, (a + a′) ⋈ b = a ⋈ b + a′ ⋈ b and a ⋈ (b + b′) =
    /// a ⋈ b + a ⋈ b′, and 0 ⋈ b = a ⋈ 0 = 0.
    #[test]
    fn zset_join_is_bilinear(
        a in a_weighted_relation(),
        a2 in a_weighted_relation(),
        b in a_weighted_relation(),
        b2 in a_weighted_relation(),
    ) {
        let j = |x: &ZSet<(u8, u8)>, y: &ZSet<(u8, u8)>| join().eval(&(x.clone(), y.clone()));
        prop_assert_eq!(j(&a.plus(&a2), &b), j(&a, &b).plus(&j(&a2, &b)));
        prop_assert_eq!(j(&a, &b.plus(&b2)), j(&a, &b).plus(&j(&a, &b2)));
        prop_assert!(j(&ZSet::new(), &b).is_zero() && j(&a, &ZSet::new()).is_zero());
    }

    /// R13: a filter on a map keeps exactly the rows that satisfy it, and
    /// a revalue maps them: rows ∘ filter = filter ∘ rows, and rows ∘
    /// revalue = image ∘ rows.
    #[test]
    fn map_operators_act_on_rows(m in a_map()) {
        let p = |r: &Row| r.1[0] % 2 == 1;
        prop_assert_eq!(filter(p).eval(&m).rows(), filter(p).eval(&m.rows()));
        let g = |k: &[u8], v: &[u8]| vec![k[0].wrapping_add(v[0])];
        prop_assert_eq!(
            revalue(g).eval(&m).rows(),
            image(|(k, v): &Row| (k.clone(), g(k, v))).eval(&m.rows())
        );
    }

    /// R13: incremental equals recomputed, for monotone queries: the
    /// result kept from lattice changes, each delivered any number of
    /// times, equals the query on the join of every change, after each
    /// change. On maps, sets, a log's entries and pairs of relations.
    #[test]
    fn monotone_incremental_equals_recomputed(
        ms in changes(a_map()),
        ss in changes(a_set()),
        rs in pairs(a_relation(), a_relation()),
    ) {
        prop_assert_eq!(laws::incremental(map_pipeline(), &ms), Ok(()));
        prop_assert_eq!(laws::incremental(map_rekeyed(), &ms), Ok(()));
        prop_assert_eq!(laws::incremental(set_pipeline(), &ss), Ok(()));
        prop_assert_eq!(laws::incremental(set_flat(), &ss), Ok(()));
        prop_assert_eq!(laws::incremental(set_join(), &rs), Ok(()));
    }

    /// R13: incremental equals recomputed, for linear queries: the result
    /// kept from signed changes, each taken once, equals the query on the
    /// sum of every change, after each change. On Z-sets and pairs of
    /// weighted relations.
    #[test]
    fn linear_incremental_equals_recomputed(
        zs in prop::collection::vec(a_zset(), 0..8),
        rs in prop::collection::vec((a_weighted_relation(), a_weighted_relation()), 0..6),
    ) {
        prop_assert_eq!(laws::incremental(zset_pipeline(), &zs), Ok(()));
        prop_assert_eq!(laws::incremental(zset_flat(), &zs), Ok(()));
        prop_assert_eq!(laws::incremental(both(zset_flat(), zset_pipeline()), &zs), Ok(()));
        prop_assert_eq!(laws::incremental(zset_join(), &rs), Ok(()));
    }

    /// R13: incremental equals recomputed, for linear queries after the
    /// edge: from lattice changes delivered any number of times, the
    /// signed result equals the query on the join of every change. A
    /// duplicate yields the zero change.
    #[test]
    fn edge_incremental_equals_recomputed(
        ms in changes(a_map()),
        ss in changes(a_set()),
        ps in changes(a_pointwise()),
    ) {
        prop_assert_eq!(laws::incremental(map_count(), &ms), Ok(()));
        prop_assert_eq!(laws::incremental(map_sum(), &ms), Ok(()));
        prop_assert_eq!(laws::incremental(both(map_count(), map_sum()), &ms), Ok(()));
        prop_assert_eq!(laws::incremental(set_distinct(), &ss), Ok(()));
        prop_assert_eq!(laws::incremental(pointwise_rows(), &ps), Ok(()));
        prop_assert_eq!(laws::incremental(nested_rows(), &ms), Ok(()));
        prop_assert_eq!(label_of(&map_sum()), Label::Linear);
        let mut d = Derived::new(map_sum());
        for m in &ms {
            d.apply(m);
            prop_assert!(d.apply(m).is_zero());
        }
    }

    /// R13: a log's entries, merged as they arrive at a replica, keep a
    /// monotone result and a linear one equal to the query over every
    /// entry the replica holds.
    #[test]
    fn a_log_keeps_derived_state_from_what_merge_returns(
        batches in prop::collection::vec(prop::collection::vec((1u64..4, 1u64..5), 0..4), 0..6),
    ) {
        let entry = |w: u64, s: u64| log::Entry { writer: w, seq: s, counter: s * 10 + w, payload: vec![(w * s % 3) as u8] };
        let per_writer = group_by(|e: &log::Entry| e.writer, |e: &log::Entry| Max::of(e.seq));
        let count = edge().then(image(|e: &log::Entry| e.payload[0]));
        let mut log = Log::new();
        let mut kept = Derived::new(per_writer);
        let mut counted = Derived::new(count);
        for batch in &batches {
            let batch: Vec<log::Entry> = batch.iter().map(|&(w, s)| entry(w, s)).collect();
            for _ in 0..2 {
                let changed: Set<log::Entry> = log.merge(&batch).into_iter().collect();
                kept.apply(&changed);
                counted.apply(&changed);
            }
        }
        let held: Set<log::Entry> = log.since(&log::Digest::default()).into_iter().collect();
        prop_assert_eq!(kept.result(), &kept.query().eval(&held));
        prop_assert_eq!(counted.result(), &counted.query().eval(&held));
    }
}

/// R13: composition follows the label table: monotone after monotone is
/// monotone, linear after linear or after monotone (through the edge) is
/// linear, and monotone after linear does not exist.
#[test]
fn composition_follows_the_label_table() {
    use Label::{Linear, Monotone};
    assert_eq!(Monotone.then(Monotone), Some(Monotone));
    assert_eq!(Monotone.then(Linear), Some(Linear));
    assert_eq!(Linear.then(Linear), Some(Linear));
    assert_eq!(Linear.then(Monotone), None);
    assert_eq!(label_of(&map_pipeline()), Monotone);
    assert_eq!(label_of(&set_pipeline()), Monotone);
    assert_eq!(label_of(&zset_pipeline()), Linear);
    assert_eq!(label_of(&map_count()), Linear);
    assert_eq!(label_of(&map_sum()), Linear);
    assert_eq!(label_of(&set_join()), Monotone);
    assert_eq!(label_of(&zset_join()), Linear);
    assert_eq!(label_of(&both(map_count(), map_sum())), Linear);
}

/// R13: operators state that they are homomorphisms, and composition
/// carries the properties: a composite of operators is an operator; the
/// edge is not one, but splits and keeps splits, so a filter before it
/// and operators after it still split; an image that can make rows of
/// different blocks meet keeps no split, so the edge after it does not
/// split.
#[test]
fn composition_carries_the_properties() {
    fn props<In, Q: Query<In>>(_: &Q) -> (bool, bool, bool) {
        (Q::HOMOMORPHISM, Q::SPLITS, Q::KEEPS_SPLITS)
    }
    assert_eq!(props(&map_pipeline()), (true, true, true));
    assert_eq!(props(&map_rekeyed()), (true, true, false));
    assert_eq!(props(&set_pipeline()), (true, true, false));
    assert_eq!(props(&zset_pipeline()), (true, true, false));
    assert_eq!(props(&map_count()), (false, true, false));
    assert_eq!(props(&map_sum()), (false, true, false));
    assert_eq!(props(&set_distinct()), (false, false, false));
    assert_eq!(props(&pointwise_rows()), (false, true, true));
    assert_eq!(props(&nested_rows()), (false, true, true));
    assert_eq!(props(&set_join()), (false, true, false));
    assert_eq!(props(&zset_join()), (false, true, true));
    assert_eq!(props(&both(map_count(), map_sum())), (false, true, false));
}

/// R13: an image that makes rows of different blocks meet, followed by
/// the edge, does not split: the classes of the whole are fewer than the
/// sum of the blocks' classes. This is why it states that it does not.
#[test]
fn a_query_that_does_not_split_says_so() {
    let x: Set<u8> = [0, 5].into_iter().collect();
    let split = |x: &Set<u8>, i: usize| x.restrict(|r| usize::from(*r) % 2 == i);
    assert!(laws::is_split(&x, 2, split));
    assert!(!laws::splits(&set_distinct(), &x, 2, split));
}

/// R13: the law checkers find a planted fault: a set's size as a maximum
/// is monotone in the order but does not commute with joins, and squaring
/// weights does not distribute over sums.
#[test]
fn a_planted_false_operator_is_found() {
    let a: Set<u8> = [1].into_iter().collect();
    let b: Set<u8> = [2].into_iter().collect();
    assert!(!laws::preserves(&Size, &a, &b));
    let x = ZSet::of(1u8);
    assert!(!laws::preserves(&Square, &x, &x));
    assert!(laws::incremental(Size, &[a, b]).is_err());
}

// ---------------------------------------------------------------------------
// R13: partitioned derived state
// ---------------------------------------------------------------------------

fn n_blocks(n: usize) -> NonZeroUsize {
    NonZeroUsize::new(n).expect("at least one block")
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(CASES))]

    /// R13: partitioned equals whole: for a query that splits, the blocks'
    /// results, each kept from its restriction of every change, combine
    /// to the query's result over the whole input, after each change; a
    /// split's blocks combine to the whole. Monotone queries on sets and
    /// maps split by key, a linear one on Z-sets, linear ones through the
    /// edge on maps split by key and by output group, and joins split by
    /// join key.
    #[test]
    fn partitioned_equals_whole(
        n in 1usize..4,
        ms in changes(a_map()),
        ss in changes(a_set()),
        zs in prop::collection::vec(a_zset(), 0..8),
        rs in pairs(a_relation(), a_relation()),
        ws in prop::collection::vec((a_weighted_relation(), a_weighted_relation()), 0..6),
    ) {
        let by_key = move |x: &Map, i: usize| x.restrict(|k| block_of(k[0], n) == i);
        let by_row = move |x: &Set<u8>, i: usize| x.restrict(|r| block_of(*r, n) == i);
        let by_zrow = move |x: &ZSet<u8>, i: usize| x.restrict(|r| block_of(*r, n) == i);
        // Output group of `map_count`: the value class.
        let by_group = move |x: &Map, i: usize| filter(move |r: &Row| block_of(r.1[0] % 3, n) == i).eval(x);
        let by_join_key = move |x: &Relations, i: usize| {
            (x.0.restrict(|r| block_of(r.0, n) == i), x.1.restrict(|r| block_of(r.0, n) == i))
        };
        let by_zjoin_key = move |x: &Weighted, i: usize| {
            (x.0.restrict(|r| block_of(r.0, n) == i), x.1.restrict(|r| block_of(r.0, n) == i))
        };

        fn check<In: Carrier, Q: Query<In> + Clone>(
            query: Q,
            n: usize,
            split: impl Fn(&In, usize) -> In + Copy,
            changes: &[In],
        ) -> Result<(), TestCaseError> {
            let mut p = Partitioned::new(query.clone(), n_blocks(n), split);
            let mut whole = In::default();
            for c in changes {
                p.apply(c);
                whole.plus(c);
                prop_assert!(laws::is_split(&whole, n, split));
                prop_assert!(laws::splits(&query, &whole, n, split));
                prop_assert_eq!(p.combined(), query.eval(&whole));
                for i in 0..n {
                    prop_assert_eq!(p.result(i), Some(&query.eval(&split(&whole, i))));
                }
            }
            Ok(())
        }

        check(map_pipeline(), n, by_key, &ms)?;
        check(map_rekeyed(), n, by_key, &ms)?;
        check(map_count(), n, by_key, &ms)?;
        check(map_sum(), n, by_key, &ms)?;
        check(map_count(), n, by_group, &ms)?;
        check(set_pipeline(), n, by_row, &ss)?;
        check(zset_pipeline(), n, by_zrow, &zs)?;
        check(set_join(), n, by_join_key, &rs)?;
        check(zset_join(), n, by_zjoin_key, &ws)?;
    }

    /// R13: placed by output group, each block's rows hold only its own
    /// groups: a key whose value moves to another group leaves its old
    /// block, because the tombstone the block's filter leaves outranks
    /// the old value.
    #[test]
    fn blocks_by_output_group_hold_only_their_groups(n in 2usize..4, ms in changes(a_map())) {
        let by_group = move |x: &Map, i: usize| filter(move |r: &Row| block_of(r.1[0] % 3, n) == i).eval(x);
        let mut p = Partitioned::new(map_count(), n_blocks(n), by_group);
        for m in &ms {
            p.apply(m);
            for i in 0..n {
                let mine = p.result(i).expect("block");
                prop_assert!(mine.iter().all(|(g, _)| block_of(*g, n) == i));
            }
        }
    }

    /// R13: linear partials cross as contributions: blocks publish their
    /// partials stamped (epoch, changes taken), delivered in any order and
    /// any number of times, while a block moves to a new worker that
    /// recomputes from the block's input and the old one, which takes no
    /// more changes, goes on publishing its stale partial with larger
    /// counts; the total of the contributions is the query's result over
    /// the whole input.
    #[test]
    fn contributions_total_the_whole(
        n in 1usize..4,
        ms in changes(a_map()),
        moved in any::<Index>(),
        at in any::<Index>(),
        order in any::<u64>(),
    ) {
        let by_key = move |x: &Map, i: usize| x.restrict(|k| block_of(k[0], n) == i);
        let query = map_sum();
        let mut p = Partitioned::new(query.clone(), n_blocks(n), by_key);
        let moved = moved.index(n);
        let at = if ms.is_empty() { 0 } else { at.index(ms.len()) };
        // The new worker of block `moved`, from change `at` on, at epoch 2.
        let mut successor: Option<(Derived<Map, _>, u64)> = None;
        let mut block_input = Map::new();
        let mut steps = vec![0u64; n];
        let mut sent: Vec<Contributions<ZSet<u8>>> = Vec::new();
        let mut whole = Map::new();
        for (j, m) in ms.iter().enumerate() {
            whole.join(m);
            block_input.join(&by_key(m, moved));
            if j == at {
                let mut fresh = Derived::new(query.clone());
                fresh.apply(&block_input);
                successor = Some((fresh, 1));
            } else if let Some((s, taken)) = successor.as_mut() {
                s.apply(&by_key(m, moved));
                *taken += 1;
            }
            for (i, taken) in steps.iter_mut().enumerate() {
                // Once moved, the old worker takes no more changes, but
                // goes on publishing its stale partial at epoch 1, with
                // ever larger counts.
                if i != moved || successor.is_none() {
                    p.apply_block(i, m);
                }
                *taken += 1;
                sent.push(p.contribution(i, Stamp { epoch: 1, sequence: *taken }).expect("block"));
            }
            if let Some((s, taken)) = &successor {
                sent.push(Contributions::of(moved as u64, Stamp { epoch: 2, sequence: *taken }, s.result().clone()));
            }
        }
        // Deliver in a scrambled order, each twice.
        let mut deliveries: Vec<usize> = (0..sent.len()).chain(0..sent.len()).collect();
        deliveries.sort_by_key(|&i| (i as u64 ^ order).wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let mut received = Contributions::new();
        for i in deliveries {
            received.join(&sent[i]);
        }
        prop_assert_eq!(received.total(), query.eval(&whole));
    }
}
