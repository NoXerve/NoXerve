//! The evolution relation (docs/protocol.md, section 8.11): its laws as
//! properties over random types, its soundness against a model of the
//! runtime library's decoder, and the version rules on real components.

use std::collections::BTreeMap;
use std::path::Path;

use noxerve_datatype::Value;
use noxerve_pkg::describe::{Ty, TypeInfo, TypeKind};
use noxerve_pkg::evolution::{self, Change, Step, Types, type_le};
use noxerve_pkg::{Description, FunctionLaw, Law, Manifest};
use proptest::prelude::*;
use proptest::strategy::ValueTree;
use semver::Version;

// ----- Random types ----------------------------------------------------------

/// A type with its named types inline; [`flatten`] gives it a type table,
/// as a description has one.
#[derive(Clone, Debug)]
enum Tree {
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

fn names() -> impl Strategy<Value = Vec<String>> {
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

fn tree() -> impl Strategy<Value = Tree> {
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
fn flatten(tree: &Tree, interface: &str) -> (Ty, Types) {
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
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        // SplitMix64.
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    fn chance(&mut self, one_in: usize) -> bool {
        self.below(one_in) == 0
    }
}

/// `tree` after one random change somewhere inside it: one a later
/// version could make, safe or not.
fn mutate(tree: &Tree, rng: &mut Rng) -> Tree {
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

// ----- Values and the model decoder ------------------------------------------

fn resolve<'a>(mut ty: &'a Ty, types: &'a Types) -> Result<&'a Ty, &'a TypeKind> {
    loop {
        let Ty::Named(n) = ty else { return Ok(ty) };
        match &types[n].kind {
            TypeKind::Alias(t) => ty = t,
            kind => return Err(kind),
        }
    }
}

fn int_range(t: &Ty) -> Option<(i64, i64)> {
    Some(match t {
        Ty::U8 => (0, 255),
        Ty::S8 => (-128, 127),
        Ty::U16 => (0, 65535),
        Ty::S16 => (-32768, 32767),
        Ty::U32 => (0, u32::MAX as i64),
        Ty::S32 => (i32::MIN as i64, i32::MAX as i64),
        Ty::U64 | Ty::S64 => (i64::MIN, i64::MAX),
        _ => return None,
    })
}

/// A value of `ty`, as a caller of a function with that type sends it.
fn value(ty: &Ty, types: &Types, rng: &mut Rng) -> Value {
    match resolve(ty, types) {
        Err(TypeKind::Record(fields)) => {
            let mut map = BTreeMap::new();
            for (n, t) in fields {
                // A caller may leave out an option field.
                if matches!(resolve(t, types), Ok(Ty::Option(_))) && rng.chance(3) {
                    continue;
                }
                map.insert(n.clone(), value(t, types, rng));
            }
            Value::Map(map)
        }
        Err(TypeKind::Variant(cases)) => {
            let (name, payload) = &cases[rng.below(cases.len())];
            match payload {
                None => Value::Text(name.clone()),
                Some(t) => Value::Map(BTreeMap::from([(name.clone(), value(t, types, rng))])),
            }
        }
        Err(TypeKind::Enum(names)) => Value::Text(names[rng.below(names.len())].clone()),
        Err(TypeKind::Flags(names)) => Value::List(
            names
                .iter()
                .filter(|_| rng.chance(2))
                .map(|n| Value::Text(n.clone()))
                .collect(),
        ),
        Err(TypeKind::Resource) => Value::Text("session:1".into()),
        Err(TypeKind::Alias(_)) => unreachable!("resolved"),
        Ok(t) => match t {
            Ty::Bool => Value::Bool(rng.chance(2)),
            Ty::F32 | Ty::F64 => Value::Float((rng.next() % 1000) as f64 / 8.0),
            Ty::Char => Value::Text(['x', 'é', '1'][rng.below(3)].to_string()),
            Ty::String => Value::Text(["", "hi", "a b"][rng.below(3)].to_string()),
            Ty::List(e) if matches!(resolve(e, types), Ok(Ty::U8)) => {
                Value::Bytes((0..rng.below(3) + 1).map(|i| i as u8).collect())
            }
            Ty::List(e) => Value::List((0..rng.below(3)).map(|_| value(e, types, rng)).collect()),
            Ty::Tuple(ts) => Value::List(ts.iter().map(|t| value(t, types, rng)).collect()),
            Ty::Option(t) => {
                if rng.chance(3) {
                    Value::Null
                } else {
                    value(t, types, rng)
                }
            }
            Ty::Result(ok, err) => {
                let (name, side) = if rng.chance(2) {
                    ("ok", ok)
                } else {
                    ("err", err)
                };
                match side {
                    None => Value::Text(name.into()),
                    Some(t) => Value::Map(BTreeMap::from([(name.into(), value(t, types, rng))])),
                }
            }
            Ty::Own(_) | Ty::Borrow(_) => Value::Text("session:1".into()),
            t => {
                let (lo, hi) = int_range(t).expect("an integer");
                let span = (hi as i128 - lo as i128 + 1) as u128;
                Value::Int((lo as i128 + (rng.next() as u128 % span) as i128) as i64)
            }
        },
    }
}

/// A case, as `"name"` or `{"name": payload}`.
fn case(v: &Value) -> Option<(&str, Option<&Value>)> {
    match v {
        Value::Text(n) => Some((n, None)),
        Value::Map(m) if m.len() == 1 => m.iter().next().map(|(n, p)| (n.as_str(), Some(p))),
        _ => None,
    }
}

/// The runtime library's decoder of arguments (noxerve-runtime,
/// `values.rs`, `to_val`), followed by its encoder of results
/// (`from_val`): the value `v` becomes as type `ty`, or `None` if refused.
fn decode(v: &Value, ty: &Ty, types: &Types) -> Option<Value> {
    match resolve(ty, types) {
        Err(TypeKind::Record(fields)) => {
            let Value::Map(m) = v else { return None };
            if m.keys().any(|k| !fields.iter().any(|(n, _)| n == k)) {
                return None;
            }
            let mut out = BTreeMap::new();
            for (n, t) in fields {
                let field = match m.get(n) {
                    Some(v) => decode(v, t, types)?,
                    None if matches!(resolve(t, types), Ok(Ty::Option(_))) => Value::Null,
                    None => return None,
                };
                out.insert(n.clone(), field);
            }
            Some(Value::Map(out))
        }
        Err(TypeKind::Variant(cases)) => {
            let (name, payload) = case(v)?;
            let (_, t) = cases.iter().find(|(n, _)| n == name)?;
            match (t, payload) {
                (None, None | Some(Value::Null)) => Some(Value::Text(name.into())),
                (Some(t), Some(p)) => Some(Value::Map(BTreeMap::from([(
                    name.to_string(),
                    decode(p, t, types)?,
                )]))),
                _ => None,
            }
        }
        Err(TypeKind::Enum(names)) => match v {
            Value::Text(n) if names.contains(n) => Some(v.clone()),
            _ => None,
        },
        Err(TypeKind::Flags(names)) => match v {
            Value::List(items)
                if items
                    .iter()
                    .all(|i| matches!(i, Value::Text(n) if names.contains(n))) =>
            {
                Some(v.clone())
            }
            _ => None,
        },
        Err(TypeKind::Resource) => matches!(v, Value::Text(_)).then(|| v.clone()),
        Err(TypeKind::Alias(_)) => unreachable!("resolved"),
        Ok(t) => match (t, v) {
            (Ty::Bool, Value::Bool(_)) => Some(v.clone()),
            (Ty::F32 | Ty::F64, Value::Float(_) | Value::Int(_)) => Some(Value::Float(match v {
                Value::Float(f) => *f,
                Value::Int(i) => *i as f64,
                _ => unreachable!(),
            })),
            (Ty::Char, Value::Text(s)) if s.chars().count() == 1 => Some(v.clone()),
            (Ty::String, Value::Text(_)) => Some(v.clone()),
            (Ty::List(e), Value::Bytes(b)) if matches!(resolve(e, types), Ok(Ty::U8)) => {
                Some(if b.is_empty() {
                    Value::List(vec![])
                } else {
                    v.clone()
                })
            }
            (Ty::List(e), Value::List(items)) => {
                let items: Vec<Value> = items
                    .iter()
                    .map(|i| decode(i, e, types))
                    .collect::<Option<_>>()?;
                let bytes = !items.is_empty()
                    && matches!(resolve(e, types), Ok(Ty::U8))
                    && items.iter().all(|i| matches!(i, Value::Int(_)));
                Some(if bytes {
                    Value::Bytes(
                        items
                            .iter()
                            .map(|i| match i {
                                Value::Int(b) => *b as u8,
                                _ => 0,
                            })
                            .collect(),
                    )
                } else {
                    Value::List(items)
                })
            }
            (Ty::Tuple(ts), Value::List(items)) if ts.len() == items.len() => Some(Value::List(
                items
                    .iter()
                    .zip(ts)
                    .map(|(i, t)| decode(i, t, types))
                    .collect::<Option<_>>()?,
            )),
            (Ty::Option(_), Value::Null) => Some(Value::Null),
            (Ty::Option(t), v) => decode(v, t, types),
            (Ty::Result(ok, err), v) => {
                let (name, payload) = case(v)?;
                let side = match name {
                    "ok" => ok,
                    "err" => err,
                    _ => return None,
                };
                let payload = match (side, payload) {
                    (None, None | Some(Value::Null)) => Value::Null,
                    (Some(t), Some(p)) => decode(p, t, types)?,
                    _ => return None,
                };
                Some(Value::Map(BTreeMap::from([(name.to_string(), payload)])))
            }
            (Ty::Own(_) | Ty::Borrow(_), Value::Text(_)) => Some(v.clone()),
            (t, Value::Int(i)) => {
                let (lo, hi) = int_range(t)?;
                (lo..=hi).contains(i).then(|| v.clone())
            }
            _ => None,
        },
    }
}

/// A value with the map entries that hold nothing left out: a missing
/// `option` field and one that is `none` mean the same.
fn meaning(v: Value) -> Value {
    match v {
        Value::Map(m) => Value::Map(
            m.into_iter()
                .filter(|(_, v)| *v != Value::Null)
                .map(|(k, v)| (k, meaning(v)))
                .collect(),
        ),
        Value::List(items) => Value::List(items.into_iter().map(meaning).collect()),
        v => v,
    }
}

fn le(a: &(Ty, Types), b: &(Ty, Types)) -> bool {
    type_le((&a.0, &a.1), (&b.0, &b.1)).is_ok()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    /// `≤` is reflexive.
    #[test]
    fn fits_itself(t in tree()) {
        let a = flatten(&t, "x:y/i@1.0.0");
        let b = flatten(&t, "x:y/i@1.4.2");
        prop_assert!(le(&a, &a));
        // The interface's version is not part of a type's identity.
        prop_assert!(le(&a, &b), "{:?}", type_le((&a.0, &a.1), (&b.0, &b.1)));
    }

    /// `≤` is transitive, over chains of random changes.
    #[test]
    fn fits_transitively(t in tree(), seed in any::<u64>()) {
        let mut rng = Rng(seed);
        let u = mutate(&t, &mut rng);
        let w = mutate(&u, &mut rng);
        let (a, b, c) = (
            flatten(&t, "x:y/i@1.0.0"),
            flatten(&u, "x:y/i@1.1.0"),
            flatten(&w, "x:y/i@1.2.0"),
        );
        if le(&a, &b) && le(&b, &c) {
            prop_assert!(le(&a, &c));
        }
        if le(&c, &b) && le(&b, &a) {
            prop_assert!(le(&c, &a));
        }
    }

    /// `≤` is sound: when `a` fits `b`, the decoder of `b` accepts every
    /// value of `a` and reads it as `a` does.
    #[test]
    fn fits_soundly(t in tree(), seed in any::<u64>()) {
        let mut rng = Rng(seed);
        let u = mutate(&t, &mut rng);
        for (from, to) in [(&t, &u), (&u, &t)] {
            let a = flatten(from, "x:y/i@1.0.0");
            let b = flatten(to, "x:y/i@2.0.0");
            if !le(&a, &b) {
                continue;
            }
            for _ in 0..16 {
                let v = value(&a.0, &a.1, &mut rng);
                let as_a = decode(&v, &a.0, &a.1);
                prop_assert!(as_a.is_some(), "the model refuses its own value {v:?}");
                let as_b = decode(&v, &b.0, &b.1);
                prop_assert!(as_b.is_some(), "{v:?} of {from:?} is refused by {to:?}");
                prop_assert_eq!(meaning(as_a.unwrap()), meaning(as_b.unwrap()));
            }
        }
    }
}

/// The random changes are not all safe or all breaking: the properties
/// above test both sides.
#[test]
fn changes_are_mixed() {
    let mut runner = proptest::test_runner::TestRunner::deterministic();
    let (mut fit, mut not) = (0, 0);
    for seed in 0..400u64 {
        let t = tree().new_tree(&mut runner).unwrap().current();
        let u = mutate(&t, &mut Rng(seed));
        if le(&flatten(&t, "x:y/i"), &flatten(&u, "x:y/i")) {
            fit += 1;
        } else {
            not += 1;
        }
    }
    assert!(fit > 40 && not > 40, "{fit} fit, {not} do not");
}

// ----- Types, by case --------------------------------------------------------

fn record(fields: &[(&str, Ty)]) -> (Ty, Types) {
    let types = Types::from([(
        "x:y/i#r".to_string(),
        TypeInfo {
            docs: String::new(),
            kind: TypeKind::Record(
                fields
                    .iter()
                    .map(|(n, t)| (n.to_string(), t.clone()))
                    .collect(),
            ),
        },
    )]);
    (Ty::Named("x:y/i#r".into()), types)
}

fn variant(cases: &[(&str, Option<Ty>)]) -> (Ty, Types) {
    let types = Types::from([(
        "x:y/i#v".to_string(),
        TypeInfo {
            docs: String::new(),
            kind: TypeKind::Variant(
                cases
                    .iter()
                    .map(|(n, t)| (n.to_string(), t.clone()))
                    .collect(),
            ),
        },
    )]);
    (Ty::Named("x:y/i#v".into()), types)
}

fn why(a: &(Ty, Types), b: &(Ty, Types)) -> String {
    type_le((&a.0, &a.1), (&b.0, &b.1)).unwrap_err()
}

#[test]
fn records_gain_only_option_fields() {
    let opt = Ty::Option(Box::new(Ty::String));
    let old = record(&[("a", Ty::U32)]);
    assert!(le(&old, &record(&[("a", Ty::U32), ("b", opt.clone())])));
    assert_eq!(
        why(&old, &record(&[("a", Ty::U32), ("b", Ty::String)])),
        "field `b` added, and it is not an option"
    );
    assert_eq!(why(&old, &record(&[])), "field `a` removed");
    assert_eq!(why(&old, &record(&[("a", Ty::U64)])), "a: u32 became u64");
    // Results flow the other way: a new version that leaves out an option
    // field still gives what an old caller reads.
    assert!(le(
        &record(&[("a", Ty::U32)]),
        &record(&[("a", Ty::U32), ("b", opt)])
    ));
}

#[test]
fn variants_gain_cases() {
    let old = variant(&[("a", None), ("b", Some(Ty::String))]);
    assert!(le(
        &old,
        &variant(&[("a", None), ("b", Some(Ty::String)), ("c", None)])
    ));
    assert_eq!(why(&old, &variant(&[("a", None)])), "case `b` removed");
    assert_eq!(
        why(
            &old,
            &variant(&[("a", Some(Ty::U8)), ("b", Some(Ty::String))])
        ),
        "case `a` gained its payload"
    );
    assert_eq!(
        why(&old, &variant(&[("a", None), ("b", Some(Ty::Char))])),
        "b: string became char"
    );
}

#[test]
fn primitives_fit_only_themselves() {
    let prims = [
        Ty::Bool,
        Ty::S8,
        Ty::U8,
        Ty::S16,
        Ty::U16,
        Ty::S32,
        Ty::U32,
        Ty::S64,
        Ty::U64,
        Ty::F32,
        Ty::F64,
        Ty::Char,
        Ty::String,
        Ty::Callable,
    ];
    for a in &prims {
        for b in &prims {
            let fits = type_le((a, &Types::new()), (b, &Types::new())).is_ok();
            assert_eq!(fits, a == b, "{a:?} and {b:?}");
        }
    }
    // Nor does a type fit an option of it: the decoder would read a
    // `none` inside as the outer one.
    assert!(
        type_le(
            (&Ty::U8, &Types::new()),
            (&Ty::Option(Box::new(Ty::U8)), &Types::new())
        )
        .is_err()
    );
}

// ----- Laws ------------------------------------------------------------------

fn laws() -> Vec<FunctionLaw> {
    let mut out = Vec::new();
    for law in Law::ALL {
        out.push(FunctionLaw {
            law,
            effect_key: None,
        });
    }
    for key in ["k", "j"] {
        out.push(FunctionLaw {
            law: Law::Once,
            effect_key: Some(key.into()),
        });
    }
    out
}

/// The order of laws is a preorder: a later version may promise more,
/// never less.
#[test]
fn laws_are_preordered() {
    let le = |a: &FunctionLaw, b: &FunctionLaw| evolution::law_le(a, b, false).is_ok();
    let all = laws();
    for a in &all {
        assert!(le(a, a));
        for b in &all {
            for c in &all {
                if le(a, b) && le(b, c) {
                    assert!(le(a, c), "{a:?} {b:?} {c:?}");
                }
            }
        }
    }
    let once = |key: Option<&str>| FunctionLaw {
        law: Law::Once,
        effect_key: key.map(str::to_string),
    };
    let plain = |law| FunctionLaw {
        law,
        effect_key: None,
    };
    assert!(le(&plain(Law::Once), &plain(Law::Idempotent)));
    assert!(le(&plain(Law::Idempotent), &plain(Law::ReadOnly)));
    assert!(!le(&plain(Law::Idempotent), &plain(Law::Once)));
    assert!(le(&once(None), &once(Some("k"))));
    assert!(!le(&once(Some("k")), &once(None)));
    assert!(!le(&once(Some("k")), &once(Some("j"))));
    assert!(le(&once(Some("k")), &plain(Law::Idempotent)));
    assert_eq!(
        evolution::law_le(&plain(Law::Idempotent), &once(Some("k")), false),
        Err("law `idempotent` became `once` with effect key `k`".into())
    );
}

// ----- Versions --------------------------------------------------------------

#[test]
fn version_steps_follow_cargo() {
    let step =
        |a: &str, b: &str| Step::between(&Version::parse(a).unwrap(), &Version::parse(b).unwrap());
    assert_eq!(step("1.2.3", "1.2.3"), Some(Step::None));
    assert_eq!(step("1.2.3", "1.2.4"), Some(Step::Fix));
    assert_eq!(step("1.2.3", "1.3.0"), Some(Step::Feature));
    assert_eq!(step("1.2.3", "2.0.0"), Some(Step::Class));
    assert_eq!(step("0.2.3", "0.2.4"), Some(Step::Feature));
    assert_eq!(step("0.2.3", "0.3.0"), Some(Step::Class));
    assert_eq!(step("0.0.3", "0.0.4"), Some(Step::Class));
    assert_eq!(step("1.0.0-rc.1", "1.0.0"), Some(Step::Fix));
    assert_eq!(step("1.2.3", "1.2.2"), None);
    assert!(Change::Same.needs() < Change::Compatible.needs());
    assert!(Change::Compatible.needs() < Change::Breaking.needs());
}

// ----- Components ------------------------------------------------------------

/// The description of a component of `interface` (WIT text), with `laws`
/// for its functions, and its manifest, at `version`.
fn service(
    version: &str,
    iface_version: &str,
    interface: &str,
    laws: &str,
) -> (Description, Manifest) {
    let wit = format!(
        "package test:evo@{iface_version};\n\ninterface api {{\n{interface}\n}}\n\n\
         world service {{\n    include noxerve:platform/service-worker@0.1.0;\n    export api;\n}}\n"
    );
    let mut resolve = wit_parser::Resolve::default();
    resolve
        .push_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../wit"))
        .unwrap();
    let pkg = resolve.push_str("evo.wit", &wit).unwrap();
    let world = resolve.select_world(&[pkg], Some("service")).unwrap();
    let mut module = wit_component::dummy_module(
        &resolve,
        world,
        wit_parser::ManglingAndAbi::Standard32,
        wit_component::IndexType::I32,
    );
    wit_component::embed_component_metadata(
        &mut module,
        &resolve,
        world,
        wit_component::StringEncoding::UTF8,
        false,
    )
    .unwrap();
    let wasm = wit_component::ComponentEncoder::default()
        .module(&module)
        .unwrap()
        .validate(true)
        .encode()
        .unwrap();
    let name = format!("test:evo/api@{iface_version}");
    let laws: String = laws
        .split(';')
        .filter(|l| !l.is_empty())
        .map(|l| {
            let (f, law) = l.split_once('=').unwrap();
            format!("\"{name}#{}\" = {}\n", f.trim(), law.trim())
        })
        .collect();
    let manifest = Manifest::parse(&format!(
        "[service]\nid = \"org.example.evo\"\nname = \"Evo\"\nversion = \"{version}\"\n\
         [interfaces]\nexports = [\"{name}\"]\n[state.rooms]\nkind = \"map\"\nkey = \"room\"\n\
         [laws]\n{laws}"
    ))
    .unwrap();
    let description = Description::of_component(&wasm, &manifest, "").unwrap();
    (description, manifest)
}

const V1: &str = "
    record query { text: string, limit: u32 }
    variant reply { found(list<string>), empty }
    find: func(q: query) -> reply;
    remove: func(id: string);
";
const V1_LAWS: &str = "find = \"read-only\";remove = { law = \"once\", effect-key = \"id\" }";

fn evolve(old: &(Description, Manifest), new: &(Description, Manifest)) -> evolution::Evolution {
    evolution::evolve((&old.0, &old.1), (&new.0, &new.1)).unwrap()
}

fn shown(e: &evolution::Evolution) -> Vec<String> {
    e.differences.iter().map(ToString::to_string).collect()
}

#[test]
fn the_same_api_may_keep_its_version() {
    let old = service("1.0.0", "1.0.0", V1, V1_LAWS);
    for v in ["1.0.0", "1.0.1", "1.1.0", "2.0.0"] {
        let e = evolve(&old, &service(v, "1.0.0", V1, V1_LAWS));
        assert_eq!(e.change, Change::Same);
        assert!(e.allowed(), "{v}: {:?}", e.refusals);
    }
    let e = evolve(&old, &service("0.9.0", "1.0.0", V1, V1_LAWS));
    assert_eq!(
        e.refusals,
        ["org.example.evo: version 0.9.0 is lower than 1.0.0"]
    );
}

#[test]
fn additions_need_a_feature_version() {
    let old = service("1.0.0", "1.0.0", V1, V1_LAWS);
    let added = V1.replace(
        "record query { text: string, limit: u32 }",
        "record query { text: string, limit: u32, lang: option<string> }",
    ) + "    count: func() -> u64;\n";
    let laws = format!("{V1_LAWS};count = \"read-only\"");

    let e = evolve(&old, &service("1.0.1", "1.0.1", &added, &laws));
    assert_eq!(e.change, Change::Compatible);
    assert_eq!(
        shown(&e),
        [
            "compatible at api.count: function added",
            "compatible at api.find: parameter `q`: field `lang` added",
        ]
    );
    assert_eq!(
        e.refusals,
        [
            "org.example.evo: a compatible change needs a new feature version, and 1.0.0 to 1.0.1 is a fix",
            "test:evo/api@1.0.1: a compatible change needs a new feature version, and 1.0.0 to 1.0.1 is a fix",
        ]
    );
    assert!(evolve(&old, &service("1.1.0", "1.1.0", &added, &laws)).allowed());
    // Below 1.0.0, the patch version is the feature version.
    let old = service("0.3.0", "0.3.0", V1, V1_LAWS);
    assert!(evolve(&old, &service("0.3.1", "0.3.1", &added, &laws)).allowed());
}

#[test]
fn breaking_changes_need_a_major_version() {
    let old = service("1.0.0", "1.0.0", V1, V1_LAWS);
    let cases = [
        (
            V1.replace("    remove: func(id: string);\n", ""),
            "find = \"read-only\"",
            "breaking at api.remove: function removed",
        ),
        (
            V1.replace(
                "found(list<string>), empty",
                "found(list<string>), empty, later",
            ),
            V1_LAWS,
            "breaking at api.find: result: case `later` added",
        ),
        (
            V1.replace("limit: u32", "limit: u64"),
            V1_LAWS,
            "breaking at api.find: parameter `q`: limit: u32 became u64",
        ),
        (
            V1.replace("remove: func(id: string)", "remove: func(key: string)"),
            "find = \"read-only\";remove = { law = \"once\", effect-key = \"key\" }",
            "breaking at api.remove: law `once` with effect key `id` became `once` with effect key `key`\n\
             breaking at api.remove: parameters (id) became (key)",
        ),
        (
            V1.to_string(),
            "find = \"idempotent\";remove = { law = \"once\", effect-key = \"id\" }",
            "breaking at api.find: law `read-only` became `idempotent`",
        ),
        (
            V1.to_string(),
            "find = \"read-only\";remove = \"once\"",
            "breaking at api.remove: law `once` with effect key `id` became `once`",
        ),
    ];
    for (wit, laws, difference) in cases {
        let e = evolve(&old, &service("1.1.0", "1.1.0", &wit, laws));
        assert_eq!(e.change, Change::Breaking);
        assert_eq!(shown(&e).join("\n"), difference);
        assert_eq!(e.refusals.len(), 2, "{:?}", e.refusals);
        assert!(evolve(&old, &service("2.0.0", "2.0.0", &wit, laws)).allowed());
        // The interface's own version counts too.
        let e = evolve(&old, &service("2.0.0", "1.1.0", &wit, laws));
        assert_eq!(
            e.refusals,
            [
                "test:evo/api@1.1.0: a breaking change needs a new major version, and 1.0.0 to 1.1.0 is a new feature version"
            ]
        );
    }
}

#[test]
fn promising_more_is_compatible() {
    let old = service("1.0.0", "1.0.0", V1, V1_LAWS);
    let added = V1.replace("found(list<string>), empty", "found(list<string>)");
    let e = evolve(
        &old,
        &service(
            "1.1.0",
            "1.1.0",
            &added,
            "find = \"read-only\";remove = \"idempotent\"",
        ),
    );
    assert_eq!(
        shown(&e),
        [
            "compatible at api.find: result: case `empty` removed",
            "compatible at api.remove: law `once` with effect key `id` became `idempotent`",
        ]
    );
    assert!(e.allowed());
}

#[test]
fn state_is_declared_again() {
    let old = service("1.0.0", "1.0.0", V1, V1_LAWS);
    let mut new = service("1.0.0", "1.0.0", V1, V1_LAWS);
    new.1.state.get_mut("rooms").unwrap().key = None;
    let e = evolve(&old, &new);
    assert_eq!(
        shown(&e),
        ["breaking at state `rooms`: key room became (none)"]
    );
    new.1.state.clear();
    assert_eq!(
        shown(&evolve(&old, &new)),
        ["breaking at state `rooms`: removed"]
    );
    let mut more = service("1.1.0", "1.0.0", V1, V1_LAWS);
    more.1
        .state
        .insert("seen".into(), old.1.state["rooms"].clone());
    let e = evolve(&old, &more);
    assert_eq!(shown(&e), ["compatible at state `seen`: added"]);
    assert!(e.allowed(), "{:?}", e.refusals);
}

#[test]
fn another_service_is_refused() {
    let old = service("1.0.0", "1.0.0", V1, V1_LAWS);
    let mut other = service("1.0.0", "1.0.0", V1, V1_LAWS);
    other.1.service.id = "org.example.other".into();
    assert_eq!(
        evolve(&old, &other).refusals,
        ["the previous package is another service, org.example.evo, not org.example.other"]
    );
    let mut unversioned = old.clone();
    unversioned.1.service.version = "1".into();
    assert!(evolution::evolve((&unversioned.0, &unversioned.1), (&old.0, &old.1)).is_err());
}
