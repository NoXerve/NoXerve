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
//! | [`edge`] | a lattice with [`Rows`](crate::zset::Rows), to a [`ZSet`] | linear | its input |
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

use std::fmt::Debug;
use std::marker::PhantomData;

use crate::lattice::{Lattice, Max, Min, Pointwise, Set};
use crate::map::Map;
use crate::zset::{Group, ZSet};

mod compose;
mod entries;
mod joins;
mod rows;

pub use compose::{Both, Compose, Then, Union, both, union};
pub use entries::{Nest, Rekey, Revalue, nest, rekey, revalue};
pub use joins::{Edge, Join, edge, join};
pub use rows::{
    Filter, FlatImage, Fold, GroupBy, Image, Weigh, filter, flat_image, fold, group_by, image,
    weigh,
};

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
