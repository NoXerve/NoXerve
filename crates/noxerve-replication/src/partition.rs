//! Partitioned derived state: the result of a query kept per block of a
//! split of its input, and combined.
//!
//! A **split** of an input carrier into n **blocks** is a family of
//! restrictions s₀, …, sₙ₋₁ (each keeps the parts whose key, or row, lies
//! in its block) whose combination is the whole, ⊕ᵢ sᵢ(x) = x, and whose
//! rows are disjoint, rows(x) = Σᵢ rows(sᵢ(x)). Restrictions are
//! homomorphisms, so a block's input can be kept up to date from any
//! change of the whole: block i takes sᵢ(δ). When the blocks are chosen by
//! placement, each block is a shard.
//!
//! For a query that splits ([`Query::SPLITS`]), the combination of the
//! blocks' results is the result of the whole: Q(x) = ⊕ᵢ Q(sᵢ(x)) (law
//! `partitioned equals whole`). Which combination depends on the label:
//!
//! - **Monotone**: the blocks' results join. Each block's changes are
//!   lattice deltas, so they may reach the place that combines them any
//!   number of times, in any order, over any hop.
//! - **Linear**: the blocks' results add. A block's partial result is a
//!   Z-set, which never crosses a hop as a change; it crosses as a
//!   [`Contributions`] part instead: the block's whole partial, stamped by
//!   the epoch of the hold under which a worker keeps the block and the
//!   number of changes it took. Per block the largest stamp wins, so
//!   contributions are a lattice, and the total is the sum of the winning
//!   partials.
//!
//! Splitting by the input's key keeps a key's parts in one block. Splitting
//! a `map` by a function of its rows, with [`filter`](crate::query::filter)
//! for each block (an entry whose row is not in the block becomes a
//! tombstone with its tag), places a linear result by its output key: a
//! key whose value moves to another group leaves its old block's rows,
//! because the tombstone outranks the old value there.

use std::fmt::Debug;
use std::num::NonZeroUsize;

use crate::Stamp;
use crate::lattice::{Lattice, Max, Pointwise};
use crate::query::{Carrier, Derived, Label, Query};
use crate::zset::Group;

/// The result of a query kept per block of a split of its input.
pub struct Partitioned<In, Q: Query<In>, S> {
    blocks: Vec<Derived<In, Q>>,
    split: S,
}

impl<In, Q, S> Partitioned<In, Q, S>
where
    In: Carrier,
    Q: Query<In> + Clone,
    S: Fn(&In, usize) -> In,
{
    /// `blocks` blocks of `query`, each over the input restricted by
    /// `split(input, block)`, all empty. A query that does not split
    /// ([`Query::SPLITS`]) is refused when this is compiled.
    pub fn new(query: Q, blocks: NonZeroUsize, split: S) -> Self {
        let () = Self::SPLITS;
        Self {
            blocks: (0..blocks.get())
                .map(|_| Derived::new(query.clone()))
                .collect(),
            split,
        }
    }

    const SPLITS: () = assert!(
        Q::SPLITS,
        "only a query that splits is partitioned: its result over the whole must combine from the blocks"
    );

    /// Number of blocks.
    pub fn blocks(&self) -> usize {
        self.blocks.len()
    }

    /// Takes a change of the whole input: each block takes its
    /// restriction. Returns the blocks whose result changed, with the
    /// change.
    pub fn apply(&mut self, change: &In) -> Vec<(usize, Q::Out)> {
        (0..self.blocks.len())
            .filter_map(|i| {
                let c = self.apply_block(i, change)?;
                (c != Q::Out::default()).then_some((i, c))
            })
            .collect()
    }

    /// Takes a change into block `block` alone: the block takes its
    /// restriction, so a change of the whole, or of the block, may be
    /// given. Returns the change of the block's result, or `None` if there
    /// is no such block.
    pub fn apply_block(&mut self, block: usize, change: &In) -> Option<Q::Out> {
        let part = (self.split)(change, block);
        let derived = self.blocks.get_mut(block)?;
        if part == In::default() {
            return Some(Q::Out::default());
        }
        Some(derived.apply(&part))
    }

    /// The result of block `block`.
    pub fn result(&self, block: usize) -> Option<&Q::Out> {
        self.blocks.get(block).map(Derived::result)
    }

    /// The blocks' results combined: their join, or their sum. Equals the
    /// query's result over the whole input.
    pub fn combined(&self) -> Q::Out {
        let mut out = Q::Out::default();
        for b in &self.blocks {
            out.plus(b.result());
        }
        out
    }

    /// The label of the query, which says how the blocks combine.
    pub fn label(&self) -> Label {
        <Q::Out as Carrier>::LABEL
    }
}

impl<In, Q, S> Partitioned<In, Q, S>
where
    In: Carrier,
    Q: Query<In> + Clone,
    Q::Out: Group + Ord,
    S: Fn(&In, usize) -> In,
{
    /// Block `block`'s partial result as a contribution, stamped `stamp`:
    /// the epoch of the hold under which this worker keeps the block, and
    /// the number of changes it has taken in that epoch. `None` if there
    /// is no such block.
    pub fn contribution(&self, block: usize, stamp: Stamp) -> Option<Contributions<Q::Out>> {
        let partial = self.result(block)?.clone();
        Some(Contributions::of(block as u64, stamp, partial))
    }
}

/// The partial results of the blocks of a linear query, one per block,
/// each stamped: per block, the partial with the largest [`Stamp`] wins.
/// A product of chains, so a join-semilattice: contributions may be
/// delivered any number of times, in any order, over any hop, and the
/// [`total`](Self::total) is the sum of the winning partials.
///
/// A block's stamp is (epoch, sequence): the epoch of the hold under
/// which a worker keeps the block, and the number of changes that worker
/// has taken in that epoch. A worker that takes the block over, under a
/// newer epoch, computes the block's partial from the block's whole input,
/// so its first contribution replaces every contribution of an earlier
/// epoch, however many changes that one had taken. A hold has one holder
/// per epoch, so two partials never share a stamp; if they did, the
/// larger partial would win, which keeps the join deterministic.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Contributions<G: Ord>(Pointwise<u64, Max<(Stamp, G)>>);

impl<G: Ord> Default for Contributions<G> {
    fn default() -> Self {
        Contributions(Pointwise::default())
    }
}

impl<G: Group + Ord> Contributions<G> {
    /// No contribution.
    pub fn new() -> Self {
        Self::default()
    }

    /// Block `block`'s partial `partial`, stamped `stamp`: a
    /// join-irreducible part.
    pub fn of(block: u64, stamp: Stamp, partial: G) -> Self {
        Contributions(Pointwise::of(block, Max::of((stamp, partial))))
    }

    /// The winning partial of `block`, with its stamp.
    pub fn partial(&self, block: u64) -> Option<(Stamp, &G)> {
        let (s, g) = self.0.get(&block)?.0.as_ref()?;
        Some((*s, g))
    }

    /// The blocks that contributed, in order.
    pub fn blocks(&self) -> impl Iterator<Item = u64> + '_ {
        self.0.iter().map(|(b, _)| *b)
    }

    /// The sum of the winning partials.
    pub fn total(&self) -> G {
        let mut t = G::default();
        for (_, m) in self.0.iter() {
            if let Some((_, g)) = &m.0 {
                t.add(g);
            }
        }
        t
    }
}

impl<G: Group + Ord> Lattice for Contributions<G> {
    fn join(&mut self, other: &Self) -> bool {
        self.0.join(&other.0)
    }

    fn delta(&self, base: &Self) -> Self {
        Contributions(self.0.delta(&base.0))
    }
}

impl<G: Group + Ord> Carrier for Contributions<G> {
    const LABEL: Label = Label::Monotone;

    fn plus(&mut self, other: &Self) {
        self.join(other);
    }

    fn accumulate(&mut self, change: &Self) -> Self {
        let d = change.delta(self);
        self.join(&d);
        d
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::zset::ZSet;

    #[test]
    fn a_newer_epoch_replaces_a_partial_whatever_its_count() {
        let old = Contributions::of(
            0,
            Stamp {
                epoch: 1,
                sequence: 90,
            },
            ZSet::weighted("a", 7),
        );
        let new = Contributions::of(
            0,
            Stamp {
                epoch: 2,
                sequence: 1,
            },
            ZSet::weighted("a", 5),
        );
        let mut c = new.clone();
        assert!(!c.join(&old));
        let mut d = old;
        assert!(d.join(&new));
        assert_eq!(c, d);
        assert_eq!(c.total(), ZSet::weighted("a", 5));
    }
}
