//! When two outcomes of the law checks are the same, and how one is shown
//! in a refusal.
//!
//! Values are the same only bit for bit: a float equals only a float of
//! the same bits, so `-0.0` differs from `0.0` and a NaN equals a NaN of
//! its bits. A failure is an outcome too, the same as another of its kind
//! and text.

use noxerve_runtime::{FailureKind, Value};

/// What a call gave: its value, or its definite failure.
#[derive(Clone, Debug)]
pub(crate) enum Outcome {
    /// The value it answered.
    Value(Value),
    /// The failure it ended with, of a kind that every run would give.
    Failed(FailureKind, String),
}

/// Whether `a` and `b` are the same, bit for bit.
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
        _ => a == b,
    }
}

/// Whether two outcomes are the same.
pub(crate) fn same_outcome(a: &Outcome, b: &Outcome) -> bool {
    match (a, b) {
        (Outcome::Value(a), Outcome::Value(b)) => same(a, b),
        (Outcome::Failed(ka, ma), Outcome::Failed(kb, mb)) => ka == kb && ma == mb,
        _ => false,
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
        Outcome::Value(v) => show(v),
        Outcome::Failed(kind, message) => format!("failed ({kind}): {message}"),
    }
}
