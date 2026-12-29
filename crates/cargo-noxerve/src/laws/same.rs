//! When two outcomes of the law checks are the same, and how one is shown
//! in a refusal.
//!
//! Values are the same only bit for bit. A float equals only a float of
//! the same bits, so `-0.0` differs from `0.0` and a NaN equals a NaN of
//! its bits. A callable is the same as one of the same name, the worker
//! that owns it and its id there. Two callables of different names may
//! still do the same, which the checks cannot tell, so such outcomes are
//! neither the same nor different. A failure is an outcome too, the same
//! as another of its kind and text.

use noxerve_runtime::{CallableRef, FailureKind, Value};

/// A value as a call or a read gave it, with the names of the callables
/// it holds. [`Value::Callable`] `i` is `callables[i]`.
#[derive(Clone, Debug)]
pub(crate) struct Answer {
    pub(crate) value: Value,
    pub(crate) callables: Vec<CallableRef>,
}

impl Answer {
    /// A value that holds no callables.
    pub(crate) fn plain(value: Value) -> Self {
        Answer {
            value,
            callables: Vec::new(),
        }
    }
}

/// What a call gave, its value or its definite failure.
#[derive(Clone, Debug)]
pub(crate) enum Outcome {
    /// The value it answered.
    Value(Answer),
    /// The failure it ended with, of a kind that every run would give.
    Failed(FailureKind, String),
}

/// What comparing two outcomes tells.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// The same, bit for bit.
    Same,
    /// Different.
    Differ,
    /// The same but for callables of different names, which may or may
    /// not do the same.
    Unknown,
}

/// Whether `a` and `b` are the same bit for bit, taking every callable for
/// every other. [`compare`] tells callables apart.
pub(crate) fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Float(x), Value::Float(y)) => x.to_bits() == y.to_bits(),
        (Value::List(x), Value::List(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(a, b)| same(a, b))
        }
        (Value::Map(x), Value::Map(y)) => {
            x.len() == y.len()
                && x.iter()
                    .zip(y)
                    .all(|((ka, a), (kb, b))| ka == kb && same(a, b))
        }
        (Value::Callable(_), Value::Callable(_)) => true,
        _ => a == b,
    }
}

/// The callables `v` holds, in the order a walk of it meets them.
fn callables_in(v: &Value, out: &mut Vec<u32>) {
    match v {
        Value::Callable(i) => out.push(i.0),
        Value::List(items) => items.iter().for_each(|v| callables_in(v, out)),
        Value::Map(entries) => entries.values().for_each(|v| callables_in(v, out)),
        _ => {}
    }
}

/// Compares two answers.
pub(crate) fn compare(a: &Answer, b: &Answer) -> Verdict {
    if !same(&a.value, &b.value) {
        return Verdict::Differ;
    }
    let (mut ours, mut theirs) = (Vec::new(), Vec::new());
    callables_in(&a.value, &mut ours);
    callables_in(&b.value, &mut theirs);
    let name = |of: &Answer, i: u32| of.callables.get(i as usize).copied();
    for (i, j) in ours.into_iter().zip(theirs) {
        match (name(a, i), name(b, j)) {
            (Some(x), Some(y)) if x == y => {}
            (Some(_), Some(_)) => return Verdict::Unknown,
            _ => return Verdict::Differ,
        }
    }
    Verdict::Same
}

/// Compares two outcomes.
pub(crate) fn compare_outcomes(a: &Outcome, b: &Outcome) -> Verdict {
    match (a, b) {
        (Outcome::Value(a), Outcome::Value(b)) => compare(a, b),
        (Outcome::Failed(ka, ma), Outcome::Failed(kb, mb)) if ka == kb && ma == mb => Verdict::Same,
        _ => Verdict::Differ,
    }
}

/// `v` as a refusal shows it.
pub(crate) fn show(v: &Value) -> String {
    match v {
        Value::Null => "none".into(),
        Value::Bool(b) => b.to_string(),
        Value::Int(i) => i.to_string(),
        Value::Float(f) => format!("{f:?} (bits {:#018x})", f.to_bits()),
        Value::Text(t) => format!("{t:?}"),
        Value::Bytes(b) => format!(
            "bytes [{}]",
            b.iter()
                .map(|b| b.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Value::List(items) => format!(
            "[{}]",
            items.iter().map(show).collect::<Vec<_>>().join(", ")
        ),
        Value::Map(entries) => format!(
            "{{{}}}",
            entries
                .iter()
                .map(|(k, v)| format!("{k}: {}", show(v)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Value::Callable(i) => format!("callable {}", i.0),
    }
}

/// Arguments as a refusal shows them.
pub(crate) fn show_args(args: &[Value]) -> String {
    format!("({})", args.iter().map(show).collect::<Vec<_>>().join(", "))
}

/// An outcome as a refusal shows it.
pub(crate) fn show_outcome(o: &Outcome) -> String {
    match o {
        Outcome::Value(a) => show(&a.value),
        Outcome::Failed(kind, message) => format!("failed ({kind}): {message}"),
    }
}
