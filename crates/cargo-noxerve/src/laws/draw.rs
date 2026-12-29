//! The inputs of the law checks, values of a function's WIT types drawn
//! from small domains by a seed.
//!
//! Every draw is a function of the seed, what it is for and its index, so
//! one seed gives the same inputs on every machine and in every run, and
//! the inputs of one function do not move when another is added. Nothing
//! reads a clock or the system's randomness.
//!
//! The domains are small on purpose. Inputs drawn from a few values meet
//! each other, so a function's runs land on the keys and values that the
//! runs before them wrote, and no input makes a call cost more than a
//! small one does.

use std::collections::BTreeMap;

use noxerve_pkg::describe::{Ty, TypeInfo, TypeKind};
use noxerve_runtime::Value;

/// Signed integers.
const SIGNED: [i64; 5] = [-2, -1, 0, 1, 2];
/// Unsigned integers.
const UNSIGNED: [i64; 4] = [0, 1, 2, 3];
/// Texts.
const TEXTS: [&str; 6] = ["", "a", "b", "ab", "ba", "é"];
/// Characters.
const CHARS: [&str; 3] = ["a", "b", "é"];
/// Bytes.
const BYTES: [u8; 3] = [0, 1, 255];
/// Fractions whose sums round, so that a sum of three of them depends on
/// its grouping a third of the time. Three draws of four take one.
const FRACTIONS: [f64; 6] = [0.1, 0.2, 0.3, 0.6, 0.7, 0.9];
/// The other classes of float, zeros of both signs, units, the largest
/// magnitudes, the smallest subnormal, the infinities and NaN. One draw of four
/// takes one, since they absorb what they are added to and so hide rounding.
const SPECIAL: [f64; 10] = [
    0.0,
    -0.0,
    1.0,
    -1.0,
    1e308,
    -1e308,
    5e-324,
    f64::INFINITY,
    f64::NEG_INFINITY,
    f64::NAN,
];
/// Floats whose sums and products of a few are exact, or are the same
/// whatever their order. Small integers, the zeros of both signs, the
/// infinities and NaN, which a host gives back in one canonical form.
const EXACT: [f64; 10] = [
    0.0,
    -0.0,
    1.0,
    2.0,
    3.0,
    -1.0,
    -2.0,
    f64::INFINITY,
    f64::NEG_INFINITY,
    f64::NAN,
];
/// The most items a drawn list, map or set of flags holds.
const ITEMS: usize = 2;

/// A stream of draws, for one purpose and index under one seed.
pub(crate) struct Stream(u64);

impl Stream {
    /// The draws for `what`, number `index`, under `seed`.
    pub(crate) fn new(seed: &[u8; 32], what: &str, index: u64) -> Self {
        let mut h = blake3::Hasher::new_keyed(seed);
        h.update(what.as_bytes());
        h.update(&[0]);
        h.update(&index.to_le_bytes());
        let bytes = h.finalize();
        let mut first = [0u8; 8];
        first.copy_from_slice(&bytes.as_bytes()[..8]);
        Stream(u64::from_le_bytes(first))
    }

    /// The next draw (SplitMix64).
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// A draw below `n`, which is at least 1.
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    fn pick<T: Copy>(&mut self, items: &[T]) -> T {
        items[self.below(items.len())]
    }
}

/// Which floats a draw gives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Floats {
    /// Every class of float.
    Any,
    /// Floats whose arithmetic is exact ([`EXACT`]).
    Exact,
}

/// Draws values of the types a description names.
pub(crate) struct Values<'a> {
    /// The named types, by `interface#name`.
    pub(crate) types: &'a BTreeMap<String, TypeInfo>,
    /// Which floats to draw.
    pub(crate) floats: Floats,
}

impl Values<'_> {
    /// Whether a value of `ty` can be drawn. A handle, a callable, a
    /// future or a stream cannot, since none exists before a call.
    pub(crate) fn can_draw(&self, ty: &Ty) -> bool {
        match ty {
            Ty::Callable
            | Ty::ErrorContext
            | Ty::Own(_)
            | Ty::Borrow(_)
            | Ty::Future(_)
            | Ty::Stream(_) => false,
            Ty::Map(k, v) => **k == Ty::String && self.can_draw(v),
            Ty::List(t) | Ty::FixedList(t, _) | Ty::Option(t) => self.can_draw(t),
            Ty::Tuple(ts) => ts.iter().all(|t| self.can_draw(t)),
            Ty::Result(ok, err) => [ok, err].into_iter().flatten().all(|t| self.can_draw(t)),
            Ty::Named(name) => match self.types.get(name).map(|t| &t.kind) {
                Some(TypeKind::Record(fields)) => fields.iter().all(|(_, t)| self.can_draw(t)),
                Some(TypeKind::Variant(cases)) => cases
                    .iter()
                    .filter_map(|(_, t)| t.as_ref())
                    .all(|t| self.can_draw(t)),
                Some(TypeKind::Enum(_) | TypeKind::Flags(_)) => true,
                Some(TypeKind::Alias(t)) => self.can_draw(t),
                Some(TypeKind::Resource) | None => false,
            },
            _ => true,
        }
    }

    /// Whether a value of `ty` may hold a float.
    pub(crate) fn has_floats(&self, ty: &Ty) -> bool {
        match ty {
            Ty::F32 | Ty::F64 => true,
            Ty::List(t) | Ty::FixedList(t, _) | Ty::Option(t) | Ty::Map(_, t) => self.has_floats(t),
            Ty::Tuple(ts) => ts.iter().any(|t| self.has_floats(t)),
            Ty::Result(ok, err) => [ok, err].into_iter().flatten().any(|t| self.has_floats(t)),
            Ty::Named(name) => match self.types.get(name).map(|t| &t.kind) {
                Some(TypeKind::Record(fields)) => fields.iter().any(|(_, t)| self.has_floats(t)),
                Some(TypeKind::Variant(cases)) => cases
                    .iter()
                    .filter_map(|(_, t)| t.as_ref())
                    .any(|t| self.has_floats(t)),
                Some(TypeKind::Alias(t)) => self.has_floats(t),
                _ => false,
            },
            _ => false,
        }
    }

    /// Arguments for parameters of `params`, all of which [`Self::can_draw`].
    pub(crate) fn args(&self, params: &[Ty], s: &mut Stream) -> Vec<Value> {
        params.iter().map(|t| self.value(t, s)).collect()
    }

    /// A value of `ty`, as the runtime library gives one back from a
    /// component. `ty` is one that [`Self::can_draw`].
    pub(crate) fn value(&self, ty: &Ty, s: &mut Stream) -> Value {
        match ty {
            Ty::Bool => Value::Bool(s.below(2) == 1),
            Ty::S8 | Ty::S16 | Ty::S32 | Ty::S64 => Value::Int(s.pick(&SIGNED)),
            Ty::U8 | Ty::U16 | Ty::U32 | Ty::U64 => Value::Int(s.pick(&UNSIGNED)),
            Ty::F32 => Value::Float(self.float(s) as f32 as f64),
            Ty::F64 => Value::Float(self.float(s)),
            Ty::Char => Value::Text(s.pick(&CHARS).into()),
            Ty::String => Value::Text(s.pick(&TEXTS).into()),
            Ty::List(t) => self.list(t, s.below(ITEMS + 1), s),
            Ty::FixedList(t, n) => self.list(t, *n as usize, s),
            Ty::Map(_, v) => {
                let n = s.below(ITEMS + 1);
                Value::Map(
                    (0..n)
                        .map(|_| (s.pick(&TEXTS).to_string(), self.value(v, s)))
                        .collect(),
                )
            }
            Ty::Tuple(ts) => Value::List(ts.iter().map(|t| self.value(t, s)).collect()),
            Ty::Option(t) => match s.below(2) {
                0 => Value::Null,
                _ => self.value(t, s),
            },
            Ty::Result(ok, err) => {
                let (case, payload) = match s.below(2) {
                    0 => ("ok", ok),
                    _ => ("err", err),
                };
                let payload = payload.as_ref().map_or(Value::Null, |t| self.value(t, s));
                Value::Map(BTreeMap::from([(case.to_string(), payload)]))
            }
            Ty::Named(name) => self.named(name, s),
            Ty::Callable
            | Ty::ErrorContext
            | Ty::Own(_)
            | Ty::Borrow(_)
            | Ty::Future(_)
            | Ty::Stream(_) => unreachable!("no value of {ty:?} is drawn"),
        }
    }

    fn float(&self, s: &mut Stream) -> f64 {
        match self.floats {
            Floats::Any if s.below(4) < 3 => s.pick(&FRACTIONS),
            Floats::Any => s.pick(&SPECIAL),
            Floats::Exact => s.pick(&EXACT),
        }
    }

    /// A list of `n` items; bytes as the runtime library gives them back,
    /// `Bytes` unless empty.
    fn list(&self, t: &Ty, n: usize, s: &mut Stream) -> Value {
        if *t == Ty::U8 && n > 0 {
            return Value::Bytes((0..n).map(|_| s.pick(&BYTES)).collect());
        }
        Value::List((0..n).map(|_| self.value(t, s)).collect())
    }

    fn named(&self, name: &str, s: &mut Stream) -> Value {
        let kind = &self.types[name].kind;
        match kind {
            TypeKind::Record(fields) => Value::Map(
                fields
                    .iter()
                    .map(|(f, t)| (f.clone(), self.value(t, s)))
                    .collect(),
            ),
            TypeKind::Variant(cases) => {
                let (case, payload) = &cases[s.below(cases.len())];
                match payload {
                    None => Value::Text(case.clone()),
                    Some(t) => Value::Map(BTreeMap::from([(case.clone(), self.value(t, s))])),
                }
            }
            TypeKind::Enum(cases) => Value::Text(cases[s.below(cases.len())].clone()),
            TypeKind::Flags(names) => Value::List(
                names
                    .iter()
                    .filter(|_| s.below(ITEMS) == 0)
                    .map(|n| Value::Text(n.clone()))
                    .collect(),
            ),
            TypeKind::Alias(t) => self.value(t, s),
            TypeKind::Resource => unreachable!("no value of a resource is drawn"),
        }
    }
}
