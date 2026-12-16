//! NoxDataType values to and from JSON, for tools that show values to people.
//!
//! | NoxDataType | JSON |
//! |---|---|
//! | `Null` | `null` |
//! | `Bool` | `true`, `false` |
//! | `Int` | an integer |
//! | `Float` | a number; NaN and the infinities become `null` |
//! | `Text` | a string |
//! | `Bytes` | an array of integers from 0 to 255 |
//! | `List` | an array |
//! | `Map` | an object |
//! | `Callable` | an opaque string that names the handle |
//!
//! JSON cannot tell bytes from a list of small integers, or a callable from
//! a string, so [`from_json`] never produces `Bytes` or `Callable`: an array
//! becomes a `List` and a string becomes `Text`. Whoever knows the expected
//! type converts further.

pub use serde_json::Value as Json;

use crate::{CallableIndex, Value};

/// A JSON value that has no NoxDataType equivalent.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// An integer above `i64::MAX`.
    #[error("{0} is too large for a NoxDataType integer (at most {max})", max = i64::MAX)]
    OutOfRange(serde_json::Number),
}

/// Converts JSON to a value.
pub fn from_json(json: &Json) -> Result<Value, Error> {
    Ok(match json {
        Json::Null => Value::Null,
        Json::Bool(b) => Value::Bool(*b),
        Json::Number(n) => {
            if let Some(i) = n.as_i64() {
                Value::Int(i)
            } else if n.is_u64() {
                return Err(Error::OutOfRange(n.clone()));
            } else {
                Value::Float(n.as_f64().unwrap_or(f64::NAN))
            }
        }
        Json::String(s) => Value::Text(s.clone()),
        Json::Array(items) => Value::List(items.iter().map(from_json).collect::<Result<_, _>>()?),
        Json::Object(entries) => Value::Map(
            entries
                .iter()
                .map(|(k, v)| Ok((k.clone(), from_json(v)?)))
                .collect::<Result<_, Error>>()?,
        ),
    })
}

/// Converts a value to JSON. A callable becomes the string
/// `callable:<index>`, its index in the payload's callable table.
pub fn to_json(value: &Value) -> Json {
    to_json_with(value, &mut |CallableIndex(i)| {
        Json::String(format!("callable:{i}"))
    })
}

/// Converts a value to JSON, writing each callable as `callable` returns
/// it, typically an opaque string that names the handle.
pub fn to_json_with(value: &Value, callable: &mut dyn FnMut(CallableIndex) -> Json) -> Json {
    match value {
        Value::Null => Json::Null,
        Value::Bool(b) => Json::Bool(*b),
        Value::Int(i) => Json::from(*i),
        Value::Float(f) => serde_json::Number::from_f64(*f).map_or(Json::Null, Json::Number),
        Value::Text(s) => Json::String(s.clone()),
        Value::Bytes(bytes) => Json::Array(bytes.iter().map(|b| Json::from(*b)).collect()),
        Value::List(items) => {
            Json::Array(items.iter().map(|v| to_json_with(v, callable)).collect())
        }
        Value::Map(entries) => Json::Object(
            entries
                .iter()
                .map(|(k, v)| (k.clone(), to_json_with(v, callable)))
                .collect(),
        ),
        Value::Callable(index) => callable(*index),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::BTreeMap;

    #[test]
    fn json_round_trips() {
        let json = json!({
            "name": "ada",
            "visits": 7,
            "score": 1.5,
            "tags": ["a", null, true],
            "nested": {"empty": []},
            "negative": -3,
        });
        let value = from_json(&json).unwrap();
        assert_eq!(
            value,
            Value::Map(BTreeMap::from([
                ("name".into(), Value::Text("ada".into())),
                ("visits".into(), Value::Int(7)),
                ("score".into(), Value::Float(1.5)),
                (
                    "tags".into(),
                    Value::List(vec![
                        Value::Text("a".into()),
                        Value::Null,
                        Value::Bool(true)
                    ])
                ),
                (
                    "nested".into(),
                    Value::Map(BTreeMap::from([("empty".into(), Value::List(vec![]))]))
                ),
                ("negative".into(), Value::Int(-3)),
            ]))
        );
        assert_eq!(to_json(&value), json);
    }

    #[test]
    fn bytes_floats_and_callables() {
        let value = Value::List(vec![
            Value::Bytes(vec![0, 255]),
            Value::Float(f64::NAN),
            Value::Callable(CallableIndex(1)),
        ]);
        assert_eq!(to_json(&value), json!([[0, 255], null, "callable:1"]));
        let named = to_json_with(&value, &mut |i| Json::String(format!("handle {}", i.0)));
        assert_eq!(named[2], json!("handle 1"));
    }

    #[test]
    fn large_integers_are_refused() {
        assert!(matches!(
            from_json(&json!(u64::MAX)),
            Err(Error::OutOfRange(_))
        ));
        assert_eq!(from_json(&json!(i64::MIN)).unwrap(), Value::Int(i64::MIN));
    }
}
