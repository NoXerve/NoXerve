//! Reading the untyped values that calls and state carry.
//!
//! Calls and state carry NoxDataType [`Value`]s; a program worker turns
//! them into its own types by hand. These are the conversions the
//! challenges share.

use noxerve_runtime::{Failure, FailureKind, Reply, Value};

/// A failure for a value of the wrong shape.
pub fn invalid(what: &str, got: &Value) -> Failure {
    Failure::new(FailureKind::Invalid, format!("{what}: not {got:?}"))
}

/// The integer a value holds.
pub fn int(v: &Value) -> Result<i64, Failure> {
    match v {
        Value::Int(i) => Ok(*i),
        other => Err(invalid("an integer", other)),
    }
}

/// The integer a stored or returned value holds, if any.
pub fn int_of(r: Option<Reply>) -> Result<Option<i64>, Failure> {
    r.map(|r| int(&r.value)).transpose()
}

/// The text a value holds.
pub fn text(v: &Value) -> Result<&str, Failure> {
    match v {
        Value::Text(t) => Ok(t),
        other => Err(invalid("text", other)),
    }
}

/// Field `name` of a map value.
pub fn field<'a>(v: &'a Value, name: &str) -> Result<&'a Value, Failure> {
    match v {
        Value::Map(m) => m
            .get(name)
            .ok_or_else(|| Failure::new(FailureKind::Invalid, format!("no field {name}"))),
        other => Err(invalid("a map", other)),
    }
}

/// A map value from fields.
pub fn record<const N: usize>(fields: [(&str, Value); N]) -> Value {
    Value::Map(
        fields
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect(),
    )
}
