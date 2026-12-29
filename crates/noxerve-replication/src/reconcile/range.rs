//! Half-open ranges of names, and finite unions of them.

use super::Name;

/// The names `n` with `from ≤ n < to`; `None` is no bound on that side.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Range<N> {
    /// The first name, if there is a bound.
    pub from: Option<N>,
    /// The first name after the range, if there is a bound.
    pub to: Option<N>,
}

impl<N: Name> Range<N> {
    /// All names.
    pub fn all() -> Self {
        Self {
            from: None,
            to: None,
        }
    }

    /// The range from `from` up to `to`.
    pub fn new(from: Option<N>, to: Option<N>) -> Self {
        Self { from, to }
    }

    /// The range that holds `name` alone.
    pub fn one(name: N) -> Self {
        let to = name.successor();
        Self {
            from: Some(name),
            to,
        }
    }

    /// Whether it holds no name, whatever the names are.
    pub fn is_empty(&self) -> bool {
        matches!((&self.from, &self.to), (Some(a), Some(b)) if a >= b)
    }

    /// Whether it holds `name`.
    pub fn contains(&self, name: &N) -> bool {
        self.from.as_ref().is_none_or(|a| a <= name) && self.to.as_ref().is_none_or(|b| name < b)
    }

    /// Whether it holds every name of `other`.
    pub fn covers(&self, other: &Self) -> bool {
        other.is_empty() || (self.from <= other.from && ends(&other.to, &self.to))
    }

    /// The names in both.
    pub fn meet(&self, other: &Self) -> Self {
        Self {
            from: self.from.clone().max(other.from.clone()),
            to: if ends(&self.to, &other.to) {
                self.to.clone()
            } else {
                other.to.clone()
            },
        }
    }

    /// About the bytes it takes in a message.
    pub fn weight(&self) -> u64 {
        [&self.from, &self.to]
            .into_iter()
            .map(|b| b.as_ref().map_or(1, Name::weight))
            .sum()
    }
}

/// Whether a range that ends at `a` ends no later than one that ends at `b`.
fn ends<N: Ord>(a: &Option<N>, b: &Option<N>) -> bool {
    match (a, b) {
        (_, None) => true,
        (None, Some(_)) => false,
        (Some(a), Some(b)) => a <= b,
    }
}

/// Whether a range that ends at `to` leaves a gap before one that starts at
/// `from`.
fn gap<N: Ord>(to: &Option<N>, from: &Option<N>) -> bool {
    matches!((to, from), (Some(to), Some(from)) if to < from)
}

/// A finite union of ranges. They form a join-semilattice under union, with
/// no name as ⊥ and all names as ⊤. Kept as ranges in ascending order with
/// a gap between any two, so one union has one form.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Ranges<N>(Vec<Range<N>>);

impl<N> Default for Ranges<N> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<N: Name> Ranges<N> {
    /// No name.
    pub fn none() -> Self {
        Self::default()
    }

    /// The names of one range.
    pub fn of(range: Range<N>) -> Self {
        let mut one = Self::none();
        one.insert(range);
        one
    }

    /// All names.
    pub fn all() -> Self {
        Self(vec![Range::all()])
    }

    /// Whether these are all names.
    pub fn is_all(&self) -> bool {
        matches!(self.0.as_slice(), [r] if r.from.is_none() && r.to.is_none())
    }

    /// Whether this is no name.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The ranges, in ascending order, with a gap between any two.
    pub fn iter(&self) -> impl Iterator<Item = &Range<N>> {
        self.0.iter()
    }

    /// How many ranges with gaps between them these are.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// The ranges from the first that ends at or after the start of `r` to
    /// the last that starts at or before its end: those it meets or touches.
    fn touching(&self, r: &Range<N>) -> std::ops::Range<usize> {
        let start = self.0.partition_point(|x| gap(&x.to, &r.from));
        let end = self.0.partition_point(|x| !gap(&r.to, &x.from));
        start..end.max(start)
    }

    /// Adds the names of `r`. Returns whether any was new.
    pub fn insert(&mut self, r: Range<N>) -> bool {
        if r.is_empty() || self.covers(&r) {
            return false;
        }
        let at = self.touching(&r);
        let mut union = r;
        for x in &self.0[at.clone()] {
            union.from = union.from.min(x.from.clone());
            if ends(&union.to, &x.to) {
                union.to = x.to.clone();
            }
        }
        self.0.splice(at, [union]);
        true
    }

    /// Takes the names of `r` away.
    pub fn remove(&mut self, r: &Range<N>) {
        if r.is_empty() {
            return;
        }
        let at = self.touching(r);
        let mut rest = Vec::new();
        for x in &self.0[at.clone()] {
            let before = r.from.is_some().then(|| Range::new(None, r.from.clone()));
            let after = r.to.is_some().then(|| Range::new(r.to.clone(), None));
            let sides = [before, after].into_iter().flatten();
            rest.extend(sides.map(|side| x.meet(&side)).filter(|x| !x.is_empty()));
        }
        self.0.splice(at, rest);
    }

    /// Whether they hold every name of `r`. One of them does then: between
    /// two there is a gap.
    pub fn covers(&self, r: &Range<N>) -> bool {
        r.is_empty() || self.0[self.touching(r)].iter().any(|x| x.covers(r))
    }

    /// The names of `r` that these hold.
    pub fn within(&self, r: &Range<N>) -> Vec<Range<N>> {
        self.0[self.touching(r)]
            .iter()
            .map(|x| x.meet(r))
            .filter(|x| !x.is_empty())
            .collect()
    }

    /// The names of `r` that these do not hold.
    pub fn missing(&self, r: &Range<N>) -> Vec<Range<N>> {
        let mut rest = Self(if r.is_empty() {
            vec![]
        } else {
            vec![r.clone()]
        });
        for x in &self.0[self.touching(r)] {
            rest.remove(x);
        }
        rest.0
    }

    /// The smallest range that holds them all, if they hold any name.
    pub fn span(&self) -> Option<Range<N>> {
        Some(Range::new(
            self.0.first()?.from.clone(),
            self.0.last()?.to.clone(),
        ))
    }
}
