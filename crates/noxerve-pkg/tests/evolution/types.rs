//! Random types, and random changes to them.

use noxerve_pkg::describe::{Ty, TypeInfo, TypeKind};
use noxerve_pkg::evolution::Types;
use proptest::prelude::*;

/// A type with its named types inline; [`flatten`] gives it a type table,
/// as a description has one.
#[derive(Clone, Debug)]
pub(super) enum Tree {
    Prim(Ty),
    List(Box<Tree>),
    Option(Box<Tree>),
    Tuple(Vec<Tree>),
    Result(Option<Box<Tree>>, Option<Box<Tree>>),
    Record(Vec<(String, Tree)>),
    Variant(Vec<(String, Option<Tree>)>),
    Enum(Vec<String>),
    Flags(Vec<String>),
    Own(u8),
    Alias(Box<Tree>),
}

const NAMES: [&str; 5] = ["a", "b", "c", "d", "e"];

fn prim() -> impl Strategy<Value = Ty> {
    prop_oneof![
        Just(Ty::Bool),
        Just(Ty::U8),
        Just(Ty::S16),
        Just(Ty::U32),
        Just(Ty::S64),
        Just(Ty::F64),
        Just(Ty::Char),
        Just(Ty::String),
    ]
}

pub(super) fn names() -> impl Strategy<Value = Vec<String>> {
    proptest::sample::subsequence(NAMES.to_vec(), 1..4)
        .prop_map(|n| n.into_iter().map(str::to_string).collect())
}

fn dedup<T>(items: Vec<(String, T)>) -> Vec<(String, T)> {
    let mut out: Vec<(String, T)> = Vec::new();
    for (n, t) in items {
        if !out.iter().any(|(m, _)| *m == n) {
            out.push((n, t));
        }
    }
    out
}

pub(super) fn tree() -> impl Strategy<Value = Tree> {
    let leaf = prop_oneof![
        4 => prim().prop_map(Tree::Prim),
        1 => names().prop_map(Tree::Enum),
        1 => names().prop_map(Tree::Flags),
        1 => (0u8..2).prop_map(Tree::Own),
    ];
    leaf.prop_recursive(4, 32, 4, |inner| {
        let name = proptest::sample::select(NAMES.to_vec()).prop_map(str::to_string);
        prop_oneof![
            inner.clone().prop_map(|t| Tree::List(Box::new(t))),
            inner.clone().prop_map(|t| Tree::Option(Box::new(t))),
            proptest::collection::vec(inner.clone(), 1..4).prop_map(Tree::Tuple),
            (
                proptest::option::of(inner.clone()),
                proptest::option::of(inner.clone())
            )
                .prop_map(|(o, e)| Tree::Result(o.map(Box::new), e.map(Box::new))),
            proptest::collection::vec((name.clone(), inner.clone()), 0..4)
                .prop_map(|f| Tree::Record(dedup(f))),
            proptest::collection::vec((name, proptest::option::of(inner.clone())), 1..4)
                .prop_map(|c| Tree::Variant(dedup(c))),
            inner.prop_map(|t| Tree::Alias(Box::new(t))),
        ]
    })
}

/// The type `tree` stands for, its named types put in a table under
/// `interface`, which has a version as a real one does.
pub(super) fn flatten(tree: &Tree, interface: &str) -> (Ty, Types) {
    let mut types = Types::new();
    for r in 0..2 {
        types.insert(
            format!("{interface}#r{r}"),
            TypeInfo {
                docs: String::new(),
                kind: TypeKind::Resource,
            },
        );
    }
    let ty = flat(tree, interface, &mut types);
    (ty, types)
}

fn flat(tree: &Tree, interface: &str, types: &mut Types) -> Ty {
    let named = |kind: TypeKind, types: &mut Types| {
        let name = format!("{interface}#t{}", types.len());
        types.insert(
            name.clone(),
            TypeInfo {
                docs: String::new(),
                kind,
            },
        );
        Ty::Named(name)
    };
    match tree {
        Tree::Prim(t) => t.clone(),
        Tree::List(t) => Ty::List(Box::new(flat(t, interface, types))),
        Tree::Option(t) => Ty::Option(Box::new(flat(t, interface, types))),
        Tree::Tuple(ts) => Ty::Tuple(ts.iter().map(|t| flat(t, interface, types)).collect()),
        Tree::Result(o, e) => Ty::Result(
            o.as_ref().map(|t| Box::new(flat(t, interface, types))),
            e.as_ref().map(|t| Box::new(flat(t, interface, types))),
        ),
        Tree::Record(fields) => {
            let fields = fields
                .iter()
                .map(|(n, t)| (n.clone(), flat(t, interface, types)))
                .collect();
            named(TypeKind::Record(fields), types)
        }
        Tree::Variant(cases) => {
            let cases = cases
                .iter()
                .map(|(n, t)| (n.clone(), t.as_ref().map(|t| flat(t, interface, types))))
                .collect();
            named(TypeKind::Variant(cases), types)
        }
        Tree::Enum(n) => named(TypeKind::Enum(n.clone()), types),
        Tree::Flags(n) => named(TypeKind::Flags(n.clone()), types),
        Tree::Own(r) => Ty::Own(format!("{interface}#r{r}")),
        Tree::Alias(t) => {
            let t = flat(t, interface, types);
            named(TypeKind::Alias(t), types)
        }
    }
}

/// A small deterministic generator.
pub(super) struct Rng(pub(super) u64);

impl Rng {
    pub(super) fn next(&mut self) -> u64 {
        // SplitMix64.
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    pub(super) fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    pub(super) fn chance(&mut self, one_in: usize) -> bool {
        self.below(one_in) == 0
    }
}

/// `tree` after one random change somewhere inside it: one a later
/// version could make, safe or not.
pub(super) fn mutate(tree: &Tree, rng: &mut Rng) -> Tree {
    let children = match tree {
        Tree::List(_) | Tree::Option(_) | Tree::Alias(_) => 1,
        Tree::Tuple(ts) => ts.len(),
        Tree::Result(..) => 2,
        Tree::Record(f) => f.len(),
        Tree::Variant(c) => c.len(),
        _ => 0,
    };
    // Descend, or change this node.
    if children > 0 && rng.chance(2) {
        let i = rng.below(children);
        return match tree {
            Tree::List(t) => Tree::List(Box::new(mutate(t, rng))),
            Tree::Option(t) => Tree::Option(Box::new(mutate(t, rng))),
            Tree::Alias(t) => Tree::Alias(Box::new(mutate(t, rng))),
            Tree::Tuple(ts) => {
                let mut ts = ts.clone();
                ts[i] = mutate(&ts[i], rng);
                Tree::Tuple(ts)
            }
            Tree::Result(o, e) => {
                let side = |t: &Option<Box<Tree>>, rng: &mut Rng| {
                    t.as_ref().map(|t| Box::new(mutate(t, rng)))
                };
                if i == 0 {
                    Tree::Result(side(o, rng), e.clone())
                } else {
                    Tree::Result(o.clone(), side(e, rng))
                }
            }
            Tree::Record(f) => {
                let mut f = f.clone();
                f[i].1 = mutate(&f[i].1, rng);
                Tree::Record(f)
            }
            Tree::Variant(c) => {
                let mut c = c.clone();
                c[i].1 = c[i].1.as_ref().map(|t| mutate(t, rng));
                Tree::Variant(c)
            }
            _ => unreachable!(),
        };
    }
    let fresh = |rng: &mut Rng| -> String { NAMES[rng.below(NAMES.len())].to_string() };
    let leaf = |rng: &mut Rng| -> Tree {
        match rng.below(4) {
            0 => Tree::Prim(Ty::String),
            1 => Tree::Prim(Ty::U32),
            2 => Tree::Option(Box::new(Tree::Prim(Ty::Bool))),
            _ => Tree::Enum(vec!["a".into()]),
        }
    };
    match (tree, rng.below(4)) {
        (Tree::Record(f), 0) => {
            // Add a field: an option, mostly.
            let mut f = f.clone();
            let name = fresh(rng);
            if !f.iter().any(|(n, _)| *n == name) {
                let t = if rng.chance(4) {
                    leaf(rng)
                } else {
                    Tree::Option(Box::new(leaf(rng)))
                };
                f.push((name, t));
            }
            Tree::Record(f)
        }
        (Tree::Record(f), 1) if !f.is_empty() => {
            let mut f = f.clone();
            f.remove(rng.below(f.len()));
            Tree::Record(f)
        }
        (Tree::Variant(c), 0) => {
            let mut c = c.clone();
            let name = fresh(rng);
            if !c.iter().any(|(n, _)| *n == name) {
                c.push((name, rng.chance(2).then(|| leaf(rng))));
            }
            Tree::Variant(c)
        }
        (Tree::Variant(c), 1) if c.len() > 1 => {
            let mut c = c.clone();
            c.remove(rng.below(c.len()));
            Tree::Variant(c)
        }
        (Tree::Variant(c), 2) => {
            let mut c = c.clone();
            let i = rng.below(c.len());
            c[i].1 = match &c[i].1 {
                Some(_) => None,
                None => Some(leaf(rng)),
            };
            Tree::Variant(c)
        }
        (Tree::Enum(n) | Tree::Flags(n), 0 | 1) => {
            let mut n = n.clone();
            let name = fresh(rng);
            if n.contains(&name) {
                if n.len() > 1 {
                    n.retain(|m| *m != name);
                }
            } else {
                n.push(name);
            }
            if matches!(tree, Tree::Enum(_)) {
                Tree::Enum(n)
            } else {
                Tree::Flags(n)
            }
        }
        (Tree::Tuple(ts), 0) => {
            let mut ts = ts.clone();
            ts.push(leaf(rng));
            Tree::Tuple(ts)
        }
        (Tree::Result(o, e), 0) => {
            if rng.chance(2) {
                Tree::Result(
                    if o.is_some() {
                        None
                    } else {
                        Some(Box::new(leaf(rng)))
                    },
                    e.clone(),
                )
            } else {
                Tree::Result(
                    o.clone(),
                    if e.is_some() {
                        None
                    } else {
                        Some(Box::new(leaf(rng)))
                    },
                )
            }
        }
        (Tree::Option(t), 0) => (**t).clone(),
        (Tree::Alias(t), 0) => (**t).clone(),
        (Tree::Own(r), 0) => Tree::Own(1 - r),
        (Tree::Prim(_), 0 | 1) => leaf(rng),
        (t, 2) => Tree::Alias(Box::new(t.clone())),
        (t, 3) if rng.chance(3) => Tree::Option(Box::new(t.clone())),
        (t, _) => t.clone(),
    }
}
