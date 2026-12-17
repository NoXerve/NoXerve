//! Queries on replicated state: operators labelled monotone or linear,
//! their composition, and derived state kept up to date from changes.
//!
//! A **query** maps an input to a result. Its result lives in a
//! [`Carrier`], and the carrier's [`Label`] says how the result is kept up
//! to date:
//!
//! - **Monotone**: the result is a join-semilattice ([`Lattice`]), and a
//!   change of the result is a lattice delta, joined in. Joins are
//!   idempotent, so such a change may be delivered any number of times, in
//!   any order and over any hop: it needs no coordination.
//! - **Linear**: the result is an abelian group ([`Group`]), a Z-set, and
//!   a change of the result is signed, added in. Addition is not
//!   idempotent, so such a change is applied exactly once, inside the one
//!   worker that derived it; it never crosses a hop.
//!
//! An **operator** is a query that is a homomorphism of its carrier
//! ([`Query::HOMOMORPHISM`]): a monotone operator commutes with joins,
//! Q(a ⊔ b) = Q(a) ⊔ Q(b) and Q(⊥) = ⊥, a morphism of join-semilattices;
//! a linear operator distributes over sums, Q(a + b) = Q(a) + Q(b) and
//! Q(0) = 0, a morphism of abelian groups. Either way the result of the
//! whole input is the combination of the results of its changes, so an
//! operator keeps up from changes alone, Q(x ⊕ δ) = Q(x) ⊕ Q(δ), and keeps
//! no state.
//!
//! | Operator | On | Label | Keeps |
//! |---|---|---|---|
//! | [`filter`] | [`Set`], [`Map`] / [`ZSet`] | monotone / linear | nothing |
//! | [`image`], [`flat_image`] | [`Set`] / [`ZSet`] | monotone / linear | nothing |
//! | [`fold`], [`group_by`] | [`Set`] into any lattice | monotone | nothing |
//! | [`rekey`], [`revalue`], [`nest`] | [`Map`] | monotone | nothing |
//! | [`weigh`] | [`ZSet`] | linear | nothing |
//! | [`union`] | pairs of one carrier | its label | nothing |
//! | [`both`] | the pairing of two queries | theirs | theirs |
//! | [`join`] | pairs of [`Set`] / pairs of [`ZSet`] | monotone / linear | both inputs |
//! | [`edge`] | a lattice with [`Rows`], to a [`ZSet`] | linear | its input |
//!
//! Two queries compose ([`Then`]) when the result carrier of the first is
//! the input carrier of the second. The label of a composite is the label
//! of its last stage, and composition follows [`Label::then`]: monotone
//! after monotone is monotone, linear after linear is linear, and linear
//! after monotone is linear, through the [`edge`], the one operator that
//! changes the label: it differentiates lattice deltas into Z-sets against
//! the integrated state it keeps, so a duplicate delta yields the zero
//! change. Monotone after linear does not exist: a Z-set has no join, and
//! such a composite fails to compile.
//!
//! [`Derived`] keeps the result of a query up to date: it takes changes of
//! the input and returns the changes of the result, and its result equals
//! the query evaluated on the whole input after every change.
//!
//! Nothing here sends a message or reads a clock.

use std::collections::BTreeMap;
use std::fmt::Debug;
use std::marker::PhantomData;

use crate::lattice::{Lattice, Max, Min, Pointwise, Set};
use crate::map::{Delta, Entry, Map};
use crate::zset::{Group, Rows, ZSet};

/// How a result is kept up to date: by joins or by sums.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Label {
    /// The result is a join-semilattice; changes are idempotent lattice
    /// deltas, joined in.
    Monotone,
    /// The result is an abelian group; changes are signed and added in,
    /// each exactly once.
    Linear,
}

impl Label {
    /// The label of `next ∘ self`, a query of label `next` after one of
    /// label `self`; `None` where no such composite exists.
    pub const fn then(self, next: Label) -> Option<Label> {
        match (self, next) {
            (Label::Monotone, Label::Monotone) => Some(Label::Monotone),
            // Through the edge, which keeps the integrated input.
            (Label::Monotone, Label::Linear) => Some(Label::Linear),
            (Label::Linear, Label::Linear) => Some(Label::Linear),
            // A Z-set has no join.
            (Label::Linear, Label::Monotone) => None,
        }
    }

    /// The label of a pair of results: both must have the same.
    const fn pair(self, other: Label) -> Label {
        match (self, other) {
            (Label::Monotone, Label::Monotone) => Label::Monotone,
            (Label::Linear, Label::Linear) => Label::Linear,
            _ => panic!("a pair of results needs one label: two lattices or two groups"),
        }
    }
}

/// A carrier of results: a join-semilattice or an abelian group, with its
/// [`Label`]. Its [`Default`] value is ⊥ or 0.
pub trait Carrier: Clone + Debug + Default + PartialEq {
    /// Whether results here are kept by joins or by sums.
    const LABEL: Label;

    /// `self ⊕= other`: a join for a lattice, a sum for a group.
    fn plus(&mut self, other: &Self);

    /// Takes a change of the result into it, and returns the change as it
    /// took effect. For a lattice that is the optimal delta Δ(change,
    /// self), the parts that strictly raised the result, so a change taken
    /// twice returns ⊥ the second time; for a group, the change itself.
    fn accumulate(&mut self, change: &Self) -> Self;
}

fn accumulate_join<L: Lattice>(result: &mut L, change: &L) -> L {
    let d = change.delta(result);
    result.join(&d);
    d
}

fn accumulate_sum<G: Group>(result: &mut G, change: &G) -> G {
    result.add(change);
    change.clone()
}

impl<T: Ord + Clone + Debug> Carrier for Set<T> {
    const LABEL: Label = Label::Monotone;
    fn plus(&mut self, other: &Self) {
        self.join(other);
    }
    fn accumulate(&mut self, change: &Self) -> Self {
        accumulate_join(self, change)
    }
}

impl<T: Ord + Clone + Debug> Carrier for Max<T> {
    const LABEL: Label = Label::Monotone;
    fn plus(&mut self, other: &Self) {
        self.join(other);
    }
    fn accumulate(&mut self, change: &Self) -> Self {
        accumulate_join(self, change)
    }
}

impl<T: Ord + Clone + Debug> Carrier for Min<T> {
    const LABEL: Label = Label::Monotone;
    fn plus(&mut self, other: &Self) {
        self.join(other);
    }
    fn accumulate(&mut self, change: &Self) -> Self {
        accumulate_join(self, change)
    }
}

impl<K: Ord + Clone + Debug, L: Lattice> Carrier for Pointwise<K, L> {
    const LABEL: Label = Label::Monotone;
    fn plus(&mut self, other: &Self) {
        self.join(other);
    }
    fn accumulate(&mut self, change: &Self) -> Self {
        accumulate_join(self, change)
    }
}

impl Carrier for Map {
    const LABEL: Label = Label::Monotone;
    fn plus(&mut self, other: &Self) {
        self.join(other);
    }
    fn accumulate(&mut self, change: &Self) -> Self {
        Map::from(self.merge(&change.to_delta()))
    }
}

impl<T: Ord + Clone + Debug> Carrier for ZSet<T> {
    const LABEL: Label = Label::Linear;
    fn plus(&mut self, other: &Self) {
        self.add(other);
    }
    fn accumulate(&mut self, change: &Self) -> Self {
        accumulate_sum(self, change)
    }
}

/// A pair of results of one label: the product of two lattices, or the
/// direct sum of two groups.
impl<A: Carrier, B: Carrier> Carrier for (A, B) {
    const LABEL: Label = A::LABEL.pair(B::LABEL);
    fn plus(&mut self, other: &Self) {
        self.0.plus(&other.0);
        self.1.plus(&other.1);
    }
    fn accumulate(&mut self, change: &Self) -> Self {
        (self.0.accumulate(&change.0), self.1.accumulate(&change.1))
    }
}

/// A query from inputs `In` to results in a [`Carrier`], kept up to date
/// from changes of its input.
///
/// Laws: the result of the empty input is the carrier's ⊥ or 0; and
/// incremental equals recomputed: for every sequence of changes c₁, …,
/// cₙ, accumulating `step`'s results, from the default `Kept`, gives
/// `eval(c₁ ⊕ … ⊕ cₙ)` ([`laws::incremental`]).
///
/// A query also states three properties, each a law when true, which
/// composition carries ([`Then`]). Each defaults to false, which claims
/// nothing.
///
/// A **split** of an input into n blocks is a family of restrictions
/// s₀, …, sₙ₋₁ whose combination is the whole, ⊕ᵢ sᵢ(x) = x, and whose
/// rows are disjoint, rows(x) = Σᵢ rows(sᵢ(x)): each keeps the parts whose
/// key, or row, lies in its block ([`partition`](crate::partition)).
pub trait Query<In> {
    /// Where results live; its label is the query's.
    type Out: Carrier;

    /// What the query keeps besides its result: nothing for an operator,
    /// both integrated inputs for a [`join`], the integrated input for the
    /// [`edge`].
    type Kept: Clone + Debug + Default;

    /// Whether the query is an **operator**: a homomorphism of carriers of
    /// one label, Q(a ⊕ b) = Q(a) ⊕ Q(b) and Q(0) = 0. A monotone
    /// operator commutes with joins, a morphism of join-semilattices; a
    /// linear operator distributes over sums, a morphism of abelian
    /// groups. It keeps up from changes alone: its `step` is its `eval`.
    /// [`laws::preserves`] checks it.
    const HOMOMORPHISM: bool = false;

    /// Whether the result over a split input is the combination of the
    /// results over its blocks: Q(x) = ⊕ᵢ Q(sᵢ(x)), for every split that
    /// keeps together what the query combines. Every operator does, for
    /// every split; the [`edge`] does, because the blocks' rows are
    /// disjoint; a [`join`] does for splits by its join key.
    /// [`laws::splits`] checks it.
    const SPLITS: bool = false;

    /// Whether the query takes every split of its input to a split of its
    /// result: the results over the blocks have disjoint rows. True of
    /// queries that keep each row's key, such as a filter, and false of
    /// those that can make rows of different blocks meet, such as an
    /// image or a rekey.
    const KEEPS_SPLITS: bool = false;

    /// The result for the whole input.
    fn eval(&self, input: &In) -> Self::Out;

    /// The change of the result for a change of the input, given what is
    /// kept, which it brings up to date.
    fn step(&self, kept: &mut Self::Kept, change: &In) -> Self::Out;
}

/// The label of a query: the label of its result carrier.
pub fn label_of<In, Q: Query<In>>(_query: &Q) -> Label {
    <Q::Out as Carrier>::LABEL
}

/// Keeps the result of a query up to date from changes of its input:
/// derived state.
pub struct Derived<In, Q: Query<In>> {
    query: Q,
    kept: Q::Kept,
    result: Q::Out,
    input: PhantomData<fn(&In)>,
}

impl<In, Q: Query<In> + Clone> Clone for Derived<In, Q> {
    fn clone(&self) -> Self {
        Self {
            query: self.query.clone(),
            kept: self.kept.clone(),
            result: self.result.clone(),
            input: PhantomData,
        }
    }
}

impl<In, Q: Query<In>> Derived<In, Q> {
    /// The result of `query` over the empty input: ⊥ or 0.
    pub fn new(query: Q) -> Self {
        Self {
            query,
            kept: Q::Kept::default(),
            result: Q::Out::default(),
            input: PhantomData,
        }
    }

    /// Takes a change of the input. Returns the change of the result as it
    /// took effect: for a monotone query only the parts that raised it,
    /// so a change taken twice returns ⊥ the second time; for a linear
    /// query the signed change.
    pub fn apply(&mut self, change: &In) -> Q::Out {
        let c = self.query.step(&mut self.kept, change);
        self.result.accumulate(&c)
    }

    /// The result.
    pub fn result(&self) -> &Q::Out {
        &self.result
    }

    /// What the query keeps besides its result.
    pub fn kept(&self) -> &Q::Kept {
        &self.kept
    }

    /// The query.
    pub fn query(&self) -> &Q {
        &self.query
    }

    /// The query's label.
    pub fn label(&self) -> Label {
        <Q::Out as Carrier>::LABEL
    }
}

// ---------------------------------------------------------------------------
// Composition
// ---------------------------------------------------------------------------

/// `B ∘ A`: the query `A`, then the query `B` on its result. Its label is
/// `B`'s, and [`Label::then`] must allow it: a monotone query after a
/// linear one is refused when the composite is compiled.
///
/// ```compile_fail
/// use noxerve_replication::lattice::Set;
/// use noxerve_replication::query::{Compose, Query, filter};
/// use noxerve_replication::zset::ZSet;
///
/// /// The rows of positive weight, as a set: a Z-set has no join, so this
/// /// is no monotone query of a Z-set.
/// struct Support;
///
/// impl Query<ZSet<u8>> for Support {
///     type Out = Set<u8>;
///     type Kept = ();
///     fn eval(&self, z: &ZSet<u8>) -> Set<u8> {
///         z.iter().filter(|(_, w)| *w > 0).map(|(t, _)| *t).collect()
///     }
///     fn step(&self, _: &mut (), z: &ZSet<u8>) -> Set<u8> {
///         self.eval(z)
///     }
/// }
///
/// let q = filter(|x: &u8| *x > 1).then(Support);
/// let _ = Query::<ZSet<u8>>::eval(&q, &ZSet::of(2));
/// ```
#[derive(Clone, Copy, Debug)]
pub struct Then<A, B>(pub A, pub B);

/// Composes queries: `a.then(b)` is [`Then`]`(a, b)`.
pub trait Compose: Sized {
    /// This query, then `next` on its result.
    fn then<B>(self, next: B) -> Then<Self, B> {
        Then(self, next)
    }
}

impl<T> Compose for T {}

/// Refuses, when the composite is built, a composite that
/// [`Label::then`] does not allow.
struct Composable<In, A, B>(Stages<In, A, B>);

type Stages<In, A, B> = PhantomData<fn(&In) -> (A, B)>;

impl<In, A: Query<In>, B: Query<A::Out>> Composable<In, A, B> {
    const CHECKED: () = assert!(
        <A::Out as Carrier>::LABEL
            .then(<B::Out as Carrier>::LABEL)
            .is_some(),
        "a monotone query cannot follow a linear one: a Z-set has no join"
    );
}

impl<In, A: Query<In>, B: Query<A::Out>> Query<In> for Then<A, B> {
    type Out = B::Out;
    type Kept = (A::Kept, B::Kept);
    const HOMOMORPHISM: bool = A::HOMOMORPHISM && B::HOMOMORPHISM;
    const SPLITS: bool = (A::SPLITS && B::HOMOMORPHISM) || (A::KEEPS_SPLITS && B::SPLITS);
    const KEEPS_SPLITS: bool = A::KEEPS_SPLITS && B::KEEPS_SPLITS;

    fn eval(&self, input: &In) -> B::Out {
        let () = Composable::<In, A, B>::CHECKED;
        self.1.eval(&self.0.eval(input))
    }

    fn step(&self, kept: &mut Self::Kept, change: &In) -> B::Out {
        let () = Composable::<In, A, B>::CHECKED;
        let mid = self.0.step(&mut kept.0, change);
        self.1.step(&mut kept.1, &mid)
    }
}

/// ⟨A, B⟩: both queries on one input, their results paired. The pairing
/// is the product in the category of lattices and the direct sum in the
/// category of abelian groups, so it is an operator when both are.
#[derive(Clone, Copy, Debug)]
pub struct Both<A, B>(pub A, pub B);

/// Pairs two queries on one input: [`Both`].
pub fn both<A, B>(a: A, b: B) -> Both<A, B> {
    Both(a, b)
}

impl<In, A: Query<In>, B: Query<In>> Query<In> for Both<A, B> {
    type Out = (A::Out, B::Out);
    type Kept = (A::Kept, B::Kept);
    const HOMOMORPHISM: bool = A::HOMOMORPHISM && B::HOMOMORPHISM;
    const SPLITS: bool = A::SPLITS && B::SPLITS;
    const KEEPS_SPLITS: bool = A::KEEPS_SPLITS && B::KEEPS_SPLITS;

    fn eval(&self, input: &In) -> Self::Out {
        (self.0.eval(input), self.1.eval(input))
    }

    fn step(&self, kept: &mut Self::Kept, change: &In) -> Self::Out {
        (
            self.0.step(&mut kept.0, change),
            self.1.step(&mut kept.1, change),
        )
    }
}

/// The combination of the two sides of a pair: their join, or their sum.
/// The join is a morphism from the product L × L to L, and the sum one
/// from the direct sum G ⊕ G to G.
#[derive(Clone, Copy, Debug)]
pub struct Union;

/// Combines the two sides of a pair: [`Union`].
pub fn union() -> Union {
    Union
}

impl<C: Carrier> Query<(C, C)> for Union {
    type Out = C;
    type Kept = ();
    const HOMOMORPHISM: bool = true;
    const SPLITS: bool = true;

    fn eval(&self, input: &(C, C)) -> C {
        let mut c = input.0.clone();
        c.plus(&input.1);
        c
    }

    fn step(&self, _: &mut (), change: &(C, C)) -> C {
        self.eval(change)
    }
}

// ---------------------------------------------------------------------------
// Operators on rows: sets (monotone) and Z-sets (linear)
// ---------------------------------------------------------------------------

/// Keeps the rows that satisfy a predicate: a restriction to a subobject.
///
/// - On a [`Set`] it keeps the elements that satisfy it: monotone.
/// - On a [`ZSet`] it keeps the rows that satisfy it, with their weights:
///   linear.
/// - On a [`Map`], whose rows are its present `(key, value)` pairs, an
///   entry whose row fails becomes a tombstone with the same premise and
///   tag: monotone, because they still order it against every other write
///   of its key. Its rows are the rows of the map that satisfy the
///   predicate.
#[derive(Clone, Copy, Debug)]
pub struct Filter<F>(pub F);

/// Keeps the rows that satisfy `predicate`: [`Filter`].
pub fn filter<F>(predicate: F) -> Filter<F> {
    Filter(predicate)
}

impl<T: Ord + Clone + Debug, F: Fn(&T) -> bool> Query<Set<T>> for Filter<F> {
    type Out = Set<T>;
    type Kept = ();
    const HOMOMORPHISM: bool = true;
    const SPLITS: bool = true;
    const KEEPS_SPLITS: bool = true;

    fn eval(&self, input: &Set<T>) -> Set<T> {
        input.restrict(&self.0)
    }

    fn step(&self, _: &mut (), change: &Set<T>) -> Set<T> {
        self.eval(change)
    }
}

impl<T: Ord + Clone + Debug, F: Fn(&T) -> bool> Query<ZSet<T>> for Filter<F> {
    type Out = ZSet<T>;
    type Kept = ();
    const HOMOMORPHISM: bool = true;
    const SPLITS: bool = true;
    const KEEPS_SPLITS: bool = true;

    fn eval(&self, input: &ZSet<T>) -> ZSet<T> {
        input.restrict(&self.0)
    }

    fn step(&self, _: &mut (), change: &ZSet<T>) -> ZSet<T> {
        self.eval(change)
    }
}

impl<F: Fn(&(Vec<u8>, Vec<u8>)) -> bool> Query<Map> for Filter<F> {
    type Out = Map;
    type Kept = ();
    const HOMOMORPHISM: bool = true;
    const SPLITS: bool = true;
    const KEEPS_SPLITS: bool = true;

    fn eval(&self, input: &Map) -> Map {
        let mut d = Delta::default();
        for (k, c, e) in input.with_premises() {
            let keep = e
                .value
                .as_ref()
                .is_some_and(|v| (self.0)(&(k.to_vec(), v.clone())));
            let entry = if keep {
                e.clone()
            } else {
                Entry {
                    tag: e.tag,
                    value: None,
                }
            };
            d.insert_with(k.to_vec(), c, entry);
        }
        Map::from(d)
    }

    fn step(&self, _: &mut (), change: &Map) -> Map {
        self.eval(change)
    }
}

/// The image of the rows under a function f: the functor applied to f.
///
/// - On a [`Set`], the direct image {f(a) | a ∈ x}: rows that meet are
///   one row. Monotone.
/// - On a [`ZSet`], the pushforward: the weight of b is the sum of the
///   weights of the rows a with f(a) = b. Linear; a count by group is the
///   image under the group's key.
#[derive(Clone, Copy, Debug)]
pub struct Image<F>(pub F);

/// The image of the rows under `f`: [`Image`].
pub fn image<F>(f: F) -> Image<F> {
    Image(f)
}

impl<A, B, F> Query<Set<A>> for Image<F>
where
    A: Ord + Clone + Debug,
    B: Ord + Clone + Debug,
    F: Fn(&A) -> B,
{
    type Out = Set<B>;
    type Kept = ();
    const HOMOMORPHISM: bool = true;
    const SPLITS: bool = true;

    fn eval(&self, input: &Set<A>) -> Set<B> {
        input.iter().map(&self.0).collect()
    }

    fn step(&self, _: &mut (), change: &Set<A>) -> Set<B> {
        self.eval(change)
    }
}

impl<A, B, F> Query<ZSet<A>> for Image<F>
where
    A: Ord + Clone + Debug,
    B: Ord + Clone + Debug,
    F: Fn(&A) -> B,
{
    type Out = ZSet<B>;
    type Kept = ();
    const HOMOMORPHISM: bool = true;
    const SPLITS: bool = true;

    fn eval(&self, input: &ZSet<A>) -> ZSet<B> {
        input.iter().map(|(a, w)| ((self.0)(a), w)).collect()
    }

    fn step(&self, _: &mut (), change: &ZSet<A>) -> ZSet<B> {
        self.eval(change)
    }
}

/// The image of the rows under a function to finite lists, flattened: a
/// row may give no rows or many. On a [`Set`], monotone; on a [`ZSet`],
/// linear, each row given once per occurrence with the weight of the row
/// it came from.
#[derive(Clone, Copy, Debug)]
pub struct FlatImage<F>(pub F);

/// The flattened image of the rows under `f`: [`FlatImage`].
pub fn flat_image<F>(f: F) -> FlatImage<F> {
    FlatImage(f)
}

impl<A, B, I, F> Query<Set<A>> for FlatImage<F>
where
    A: Ord + Clone + Debug,
    B: Ord + Clone + Debug,
    I: IntoIterator<Item = B>,
    F: Fn(&A) -> I,
{
    type Out = Set<B>;
    type Kept = ();
    const HOMOMORPHISM: bool = true;
    const SPLITS: bool = true;

    fn eval(&self, input: &Set<A>) -> Set<B> {
        input.iter().flat_map(&self.0).collect()
    }

    fn step(&self, _: &mut (), change: &Set<A>) -> Set<B> {
        self.eval(change)
    }
}

impl<A, B, I, F> Query<ZSet<A>> for FlatImage<F>
where
    A: Ord + Clone + Debug,
    B: Ord + Clone + Debug,
    I: IntoIterator<Item = B>,
    F: Fn(&A) -> I,
{
    type Out = ZSet<B>;
    type Kept = ();
    const HOMOMORPHISM: bool = true;
    const SPLITS: bool = true;

    fn eval(&self, input: &ZSet<A>) -> ZSet<B> {
        input
            .iter()
            .flat_map(|(a, w)| (self.0)(a).into_iter().map(move |b| (b, w)))
            .collect()
    }

    fn step(&self, _: &mut (), change: &ZSet<A>) -> ZSet<B> {
        self.eval(change)
    }
}

/// The fold of a set into a lattice: ⊔ₐ f(a), the unique join-preserving
/// extension of f: A → L to `Set<A>`, since a set is the free
/// join-semilattice on its elements. Monotone, whatever f is: a maximum,
/// a minimum or a union of the rows.
#[derive(Clone, Copy, Debug)]
pub struct Fold<F>(pub F);

/// Folds a set into a lattice by `f`: [`Fold`].
pub fn fold<F>(f: F) -> Fold<F> {
    Fold(f)
}

impl<A, L, F> Query<Set<A>> for Fold<F>
where
    A: Ord + Clone + Debug,
    L: Lattice + Carrier,
    F: Fn(&A) -> L,
{
    type Out = L;
    type Kept = ();
    const HOMOMORPHISM: bool = true;
    const SPLITS: bool = true;

    fn eval(&self, input: &Set<A>) -> L {
        let mut out = L::default();
        for a in input.iter() {
            Lattice::join(&mut out, &(self.0)(a));
        }
        out
    }

    fn step(&self, _: &mut (), change: &Set<A>) -> L {
        self.eval(change)
    }
}

/// Groups a set's rows by a key and folds each group into a lattice:
/// a ↦ {key(a) ↦ value(a)}, joined. Monotone, as [`Fold`] into
/// [`Pointwise`]. A maximum per group is `group_by(key, |a| Max::of(..))`.
#[derive(Clone, Copy, Debug)]
pub struct GroupBy<K, V> {
    /// The group of a row.
    pub key: K,
    /// What a row adds to its group.
    pub value: V,
}

/// Groups rows by `key` and folds each group by `value`: [`GroupBy`].
pub fn group_by<K, V>(key: K, value: V) -> GroupBy<K, V> {
    GroupBy { key, value }
}

impl<A, G, L, K, V> Query<Set<A>> for GroupBy<K, V>
where
    A: Ord + Clone + Debug,
    G: Ord + Clone + Debug,
    L: Lattice,
    K: Fn(&A) -> G,
    V: Fn(&A) -> L,
{
    type Out = Pointwise<G, L>;
    type Kept = ();
    const HOMOMORPHISM: bool = true;
    const SPLITS: bool = true;

    fn eval(&self, input: &Set<A>) -> Pointwise<G, L> {
        let mut out = Pointwise::new();
        for a in input.iter() {
            out.insert((self.key)(a), (self.value)(a));
        }
        out
    }

    fn step(&self, _: &mut (), change: &Set<A>) -> Pointwise<G, L> {
        self.eval(change)
    }
}

/// Multiplies the weight of each row of a Z-set by an integer of the row:
/// linear. A sum by group is `weigh(value).then(image(key))`: the weight of
/// a group is the sum of the values of its rows, counted with their
/// weights.
#[derive(Clone, Copy, Debug)]
pub struct Weigh<F>(pub F);

/// Multiplies each row's weight by `f(row)`: [`Weigh`].
pub fn weigh<F>(f: F) -> Weigh<F> {
    Weigh(f)
}

impl<T: Ord + Clone + Debug, F: Fn(&T) -> i64> Query<ZSet<T>> for Weigh<F> {
    type Out = ZSet<T>;
    type Kept = ();
    const HOMOMORPHISM: bool = true;
    const SPLITS: bool = true;
    const KEEPS_SPLITS: bool = true;

    fn eval(&self, input: &ZSet<T>) -> ZSet<T> {
        input
            .iter()
            .map(|(t, w)| (t.clone(), w.wrapping_mul((self.0)(t))))
            .collect()
    }

    fn step(&self, _: &mut (), change: &ZSet<T>) -> ZSet<T> {
        self.eval(change)
    }
}

// ---------------------------------------------------------------------------
// Operators on the state kind `map`
// ---------------------------------------------------------------------------
//
// A map's parts are entries {key ↦ (premise, tag, value or tombstone)},
// ordered per key by premise, then tag. A function of its entries is
// join-preserving exactly when it keeps each entry's premise and tag: then
// the newer write of a key still wins in the result. These operators keep
// both. They assume one write per tag, which the tag order guarantees (R3).

/// Moves each entry to a new key, h(key), keeping its premise, tag and
/// value: keys that meet keep the largest entry. Monotone.
#[derive(Clone, Copy, Debug)]
pub struct Rekey<H>(pub H);

/// Moves each entry of a map to the key `h(key)`: [`Rekey`].
pub fn rekey<H>(h: H) -> Rekey<H> {
    Rekey(h)
}

impl<H: Fn(&[u8]) -> Vec<u8>> Query<Map> for Rekey<H> {
    type Out = Map;
    type Kept = ();
    const HOMOMORPHISM: bool = true;
    const SPLITS: bool = true;

    fn eval(&self, input: &Map) -> Map {
        let mut d = Delta::default();
        for (k, c, e) in input.with_premises() {
            d.insert_with((self.0)(k), c, e.clone());
        }
        Map::from(d)
    }

    fn step(&self, _: &mut (), change: &Map) -> Map {
        self.eval(change)
    }
}

/// Replaces each present value by g(key, value), keeping premises, tags
/// and tombstones. Monotone.
#[derive(Clone, Copy, Debug)]
pub struct Revalue<G>(pub G);

/// Replaces each value of a map by `g(key, value)`: [`Revalue`].
pub fn revalue<G>(g: G) -> Revalue<G> {
    Revalue(g)
}

impl<G: Fn(&[u8], &[u8]) -> Vec<u8>> Query<Map> for Revalue<G> {
    type Out = Map;
    type Kept = ();
    const HOMOMORPHISM: bool = true;
    const SPLITS: bool = true;
    const KEEPS_SPLITS: bool = true;

    fn eval(&self, input: &Map) -> Map {
        let mut d = Delta::default();
        for (k, c, e) in input.with_premises() {
            let entry = Entry {
                tag: e.tag,
                value: e.value.as_ref().map(|v| (self.0)(k, v)),
            };
            d.insert_with(k.to_vec(), c, entry);
        }
        Map::from(d)
    }

    fn step(&self, _: &mut (), change: &Map) -> Map {
        self.eval(change)
    }
}

/// Groups a map's entries by a function of their keys, h(key): a map per
/// group, the entries keeping their keys, premises and tags. Monotone. A group that
/// depends on the value is not monotone on a map, since an overwrite can
/// move a key out of its group; it is computed on rows, after the
/// [`edge`], with [`image`].
#[derive(Clone, Copy, Debug)]
pub struct Nest<H>(pub H);

/// Groups a map's entries by `h(key)`: [`Nest`].
pub fn nest<H>(h: H) -> Nest<H> {
    Nest(h)
}

impl<G: Ord + Clone + Debug, H: Fn(&[u8]) -> G> Query<Map> for Nest<H> {
    type Out = Pointwise<G, Map>;
    type Kept = ();
    const HOMOMORPHISM: bool = true;
    const SPLITS: bool = true;
    const KEEPS_SPLITS: bool = true;

    fn eval(&self, input: &Map) -> Pointwise<G, Map> {
        let mut groups: BTreeMap<G, Delta> = BTreeMap::new();
        for (k, c, e) in input.with_premises() {
            groups
                .entry((self.0)(k))
                .or_default()
                .insert_with(k.to_vec(), c, e.clone());
        }
        let mut out = Pointwise::new();
        for (g, d) in groups {
            out.insert(g, Map::from(d));
        }
        out
    }

    fn step(&self, _: &mut (), change: &Map) -> Pointwise<G, Map> {
        self.eval(change)
    }
}

// ---------------------------------------------------------------------------
// The edge: from monotone to linear
// ---------------------------------------------------------------------------

/// The rows of a lattice, as a Z-set: rows(x). Its changes are computed
/// by [`Rows::edge`] against the integrated input, which it keeps, so a
/// lattice delta delivered twice yields the zero change. Linear: its
/// result is a Z-set. It is not a homomorphism, since an overwrite raises
/// a `map` and removes a row; it is where a linear query starts on
/// replicated state.
#[derive(Clone, Copy, Debug, Default)]
pub struct Edge;

/// The rows of a lattice, as a Z-set: [`Edge`].
pub fn edge() -> Edge {
    Edge
}

impl<L: Rows> Query<L> for Edge {
    type Out = ZSet<L::Row>;
    type Kept = L;
    const SPLITS: bool = true;
    const KEEPS_SPLITS: bool = true;

    fn eval(&self, input: &L) -> ZSet<L::Row> {
        input.rows()
    }

    fn step(&self, kept: &mut L, change: &L) -> ZSet<L::Row> {
        kept.edge(change)
    }
}

// ---------------------------------------------------------------------------
// Join
// ---------------------------------------------------------------------------

/// The equi-join of two relations on their first column: (k, a) and
/// (k, b) give (k, a, b).
///
/// - On a pair of [`Set`]s, a bimorphism: it commutes with joins in each
///   argument, (a ⊔ a′) ⋈ b = (a ⋈ b) ⊔ (a′ ⋈ b), and likewise on the
///   right. Monotone.
/// - On a pair of [`ZSet`]s, bilinear: it distributes over sums in each
///   argument, and the weight of (k, a, b) is the product of the weights.
///   Linear.
///
/// Not a homomorphism of the pair: it keeps both integrated inputs, and a
/// change (δa, δb) of the pair changes the result by
/// δa ⋈ b + a ⋈ δb + δa ⋈ δb, with a and b the inputs before the change.
#[derive(Clone, Copy, Debug, Default)]
pub struct Join;

/// The equi-join of two relations on their first column: [`Join`].
pub fn join() -> Join {
    Join
}

/// The rows of a relation, indexed by their first column.
type SetIndex<K, A> = Pointwise<K, Set<A>>;

fn set_index<K: Ord + Clone + Debug, A: Ord + Clone + Debug>(rel: &Set<(K, A)>) -> SetIndex<K, A> {
    let mut idx = Pointwise::new();
    for (k, a) in rel.iter() {
        idx.insert(k.clone(), Set::of(a.clone()));
    }
    idx
}

fn set_join<K, A, B>(left: &SetIndex<K, A>, right: &SetIndex<K, B>) -> Set<(K, A, B)>
where
    K: Ord + Clone + Debug,
    A: Ord + Clone + Debug,
    B: Ord + Clone + Debug,
{
    let mut out = Set::new();
    for (k, l) in left.iter() {
        if let Some(r) = right.get(k) {
            for a in l.iter() {
                for b in r.iter() {
                    out.insert((k.clone(), a.clone(), b.clone()));
                }
            }
        }
    }
    out
}

impl<K, A, B> Query<(Set<(K, A)>, Set<(K, B)>)> for Join
where
    K: Ord + Clone + Debug,
    A: Ord + Clone + Debug,
    B: Ord + Clone + Debug,
{
    type Out = Set<(K, A, B)>;
    type Kept = (SetIndex<K, A>, SetIndex<K, B>);
    const SPLITS: bool = true;
    const KEEPS_SPLITS: bool = true;

    fn eval(&self, input: &(Set<(K, A)>, Set<(K, B)>)) -> Set<(K, A, B)> {
        set_join(&set_index(&input.0), &set_index(&input.1))
    }

    fn step(&self, kept: &mut Self::Kept, change: &(Set<(K, A)>, Set<(K, B)>)) -> Set<(K, A, B)> {
        let da = set_index(&change.0);
        let db = set_index(&change.1);
        // δa ⋈ (b ⊔ δb), then a ⋈ δb: together δa ⋈ b ⊔ a ⋈ δb ⊔ δa ⋈ δb.
        kept.1.join(&db);
        let mut out = set_join(&da, &kept.1);
        out.join(&set_join(&kept.0, &db));
        kept.0.join(&da);
        out
    }
}

/// The rows of a weighted relation, indexed by their first column.
type ZIndex<K, A> = BTreeMap<K, ZSet<A>>;

fn z_index<K: Ord + Clone + Debug, A: Ord + Clone + Debug>(rel: &ZSet<(K, A)>) -> ZIndex<K, A> {
    let mut idx: ZIndex<K, A> = BTreeMap::new();
    for ((k, a), w) in rel.iter() {
        idx.entry(k.clone()).or_default().insert(a.clone(), w);
    }
    idx
}

fn z_add<K: Ord + Clone + Debug, A: Ord + Clone + Debug>(
    idx: &mut ZIndex<K, A>,
    change: &ZIndex<K, A>,
) {
    for (k, z) in change {
        let slot = idx.entry(k.clone()).or_default();
        slot.add(z);
        if slot.is_empty() {
            idx.remove(k);
        }
    }
}

fn z_join<K, A, B>(left: &ZIndex<K, A>, right: &ZIndex<K, B>) -> ZSet<(K, A, B)>
where
    K: Ord + Clone + Debug,
    A: Ord + Clone + Debug,
    B: Ord + Clone + Debug,
{
    let mut out = ZSet::new();
    for (k, l) in left {
        if let Some(r) = right.get(k) {
            for (a, wa) in l.iter() {
                for (b, wb) in r.iter() {
                    out.insert((k.clone(), a.clone(), b.clone()), wa.wrapping_mul(wb));
                }
            }
        }
    }
    out
}

impl<K, A, B> Query<(ZSet<(K, A)>, ZSet<(K, B)>)> for Join
where
    K: Ord + Clone + Debug,
    A: Ord + Clone + Debug,
    B: Ord + Clone + Debug,
{
    type Out = ZSet<(K, A, B)>;
    type Kept = (ZIndex<K, A>, ZIndex<K, B>);
    const SPLITS: bool = true;
    const KEEPS_SPLITS: bool = true;

    fn eval(&self, input: &(ZSet<(K, A)>, ZSet<(K, B)>)) -> ZSet<(K, A, B)> {
        z_join(&z_index(&input.0), &z_index(&input.1))
    }

    fn step(
        &self,
        kept: &mut Self::Kept,
        change: &(ZSet<(K, A)>, ZSet<(K, B)>),
    ) -> ZSet<(K, A, B)> {
        let da = z_index(&change.0);
        let db = z_index(&change.1);
        // δa ⋈ b, then (a + δa) ⋈ δb: together δa ⋈ b + a ⋈ δb + δa ⋈ δb.
        let mut out = z_join(&da, &kept.1);
        z_add(&mut kept.0, &da);
        out.add(&z_join(&kept.0, &db));
        z_add(&mut kept.1, &db);
        out
    }
}

// ---------------------------------------------------------------------------
// Law checkers
// ---------------------------------------------------------------------------

/// Checks of the laws a query claims, on sample inputs: the same checks
/// the runtime library's law tests run, for queries written elsewhere.
pub mod laws {
    use super::{Carrier, Derived, Query};

    /// The homomorphism law on `a` and `b`, which a query that states
    /// [`Query::HOMOMORPHISM`] obeys: Q(a ⊕ b) = Q(a) ⊕ Q(b), and Q(0) = 0.
    /// For a monotone operator, it commutes with joins; for a linear one,
    /// it distributes over sums.
    pub fn preserves<In: Carrier, Q: Query<In>>(query: &Q, a: &In, b: &In) -> bool {
        let mut ab = a.clone();
        ab.plus(b);
        let mut sum = query.eval(a);
        sum.plus(&query.eval(b));
        query.eval(&ab) == sum && query.eval(&In::default()) == Q::Out::default()
    }

    /// Incremental equals recomputed: after each of `changes`, the result
    /// a [`Derived`] keeps from the changes equals the query evaluated on
    /// the combination of every change so far. Returns the index of the
    /// first change after which they differ.
    pub fn incremental<In: Carrier, Q: Query<In>>(query: Q, changes: &[In]) -> Result<(), usize> {
        let mut derived = Derived::new(query);
        let mut whole = In::default();
        if *derived.result() != derived.query().eval(&whole) {
            return Err(0);
        }
        for (i, c) in changes.iter().enumerate() {
            derived.apply(c);
            whole.plus(c);
            if *derived.result() != derived.query().eval(&whole) {
                return Err(i);
            }
        }
        Ok(())
    }

    /// The split law on `x`, which a query that states [`Query::SPLITS`]
    /// obeys: the combination of the query's results over the blocks
    /// `split(x, 0)`, …, `split(x, blocks − 1)` equals its result over `x`.
    pub fn splits<In, Q: Query<In>>(
        query: &Q,
        x: &In,
        blocks: usize,
        split: impl Fn(&In, usize) -> In,
    ) -> bool {
        let mut combined = Q::Out::default();
        for i in 0..blocks {
            combined.plus(&query.eval(&split(x, i)));
        }
        combined == query.eval(x)
    }

    /// A split of `x` into `blocks` combines to `x`. (That its blocks'
    /// rows are disjoint is checked where the carrier has rows.)
    pub fn is_split<In: Carrier>(x: &In, blocks: usize, split: impl Fn(&In, usize) -> In) -> bool {
        let mut combined = In::default();
        for i in 0..blocks {
            combined.plus(&split(x, i));
        }
        combined == *x
    }
}
