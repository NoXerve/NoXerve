//! Converting between NoxDataType values, the WIT `payload` record and
//! level 2's `values.value`, and platform errors into strings.

use crate::__private::platform::values::{Element, Value as WitValue};
use crate::{Callable, CallableIndex, Error, Payload, Value};

impl Payload {
    /// Encodes a value that holds no callables.
    pub fn encode(value: &Value) -> Result<Payload, Error> {
        Payload::encode_with(value, Vec::new())
    }

    /// Encodes a value together with the callables it refers to: each
    /// [`Value::Callable`] in `value` is an index into `callables`.
    pub fn encode_with(value: &Value, callables: Vec<Callable>) -> Result<Payload, Error> {
        let p = noxerve_datatype::Payload::encode(value, callables).map_err(invalid)?;
        Ok(Payload {
            data: p.data,
            callables: p.callables,
        })
    }

    /// Decodes the value. Its [`Value::Callable`] indices refer to
    /// `self.callables`.
    pub fn decode(&self) -> Result<Value, Error> {
        noxerve_datatype::Payload {
            data: self.data.clone(),
            callables: vec![(); self.callables.len()],
        }
        .decode()
        .map_err(invalid)
    }
}

fn invalid(e: noxerve_datatype::Error) -> Error {
    Error::Invalid(e.to_string())
}

/// A value as level 2's `values.value`: its elements in preorder, and the
/// callables its `callable` elements refer to.
pub(crate) fn to_wit(value: &Value, callables: Vec<Callable>) -> WitValue {
    let mut elements = Vec::new();
    push_elements(value, &mut elements);
    WitValue {
        elements,
        callables,
    }
}

fn push_elements(value: &Value, out: &mut Vec<Element>) {
    match value {
        Value::Null => out.push(Element::Null),
        Value::Bool(b) => out.push(Element::Boolean(*b)),
        Value::Int(i) => out.push(Element::Int(*i)),
        Value::Float(f) => out.push(Element::Float(*f)),
        Value::Text(t) => out.push(Element::Text(t.clone())),
        Value::Bytes(b) => out.push(Element::Bytes(b.clone())),
        Value::List(items) => {
            out.push(Element::List(count(items.len())));
            for item in items {
                push_elements(item, out);
            }
        }
        Value::Map(map) => {
            out.push(Element::Map(count(map.len())));
            for (key, item) in map {
                out.push(Element::Text(key.clone()));
                push_elements(item, out);
            }
        }
        Value::Callable(i) => out.push(Element::Callable(i.0)),
    }
}

/// The length of a list or a map, as an element counts it. A value of more
/// than 2^32 items does not fit in a call anyway.
fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// The value of level 2's `values.value`, and its callables. Refuses
/// elements that do not make one value, deeper than 256 levels, or a map
/// whose key is not text.
pub(crate) fn from_wit(value: WitValue) -> Result<(Value, Vec<Callable>), Error> {
    let mut elements = value.elements.into_iter();
    let out = take_value(&mut elements, 0)?;
    if elements.next().is_some() {
        return Err(Error::Invalid("elements left after the value".into()));
    }
    Ok((out, value.callables))
}

/// How deep a value may be, as `values` says.
const DEPTH: usize = 256;

fn take_value(elements: &mut impl Iterator<Item = Element>, depth: usize) -> Result<Value, Error> {
    if depth >= DEPTH {
        return Err(Error::Invalid(format!(
            "a value is at most {DEPTH} levels deep"
        )));
    }
    let Some(element) = elements.next() else {
        return Err(Error::Invalid("a value's elements end early".into()));
    };
    Ok(match element {
        Element::Null => Value::Null,
        Element::Boolean(b) => Value::Bool(b),
        Element::Int(i) => Value::Int(i),
        Element::Float(f) => Value::Float(f),
        Element::Text(t) => Value::Text(t),
        Element::Bytes(b) => Value::Bytes(b),
        Element::List(n) => Value::List(
            (0..n)
                .map(|_| take_value(elements, depth + 1))
                .collect::<Result<_, _>>()?,
        ),
        Element::Map(n) => {
            let mut map = std::collections::BTreeMap::new();
            for _ in 0..n {
                let Some(Element::Text(key)) = elements.next() else {
                    return Err(Error::Invalid("a map's key is text".into()));
                };
                let item = take_value(elements, depth + 1)?;
                if map.insert(key.clone(), item).is_some() {
                    return Err(Error::Invalid(format!("a map names `{key}` twice")));
                }
            }
            Value::Map(map)
        }
        Element::Callable(i) => Value::Callable(CallableIndex(i)),
    })
}

/// A payload as level 2's `values.value`.
pub(crate) fn payload_to_wit(payload: Payload) -> Result<WitValue, Error> {
    let value = payload.decode()?;
    Ok(to_wit(&value, payload.callables))
}

/// Level 2's `values.value` as a payload.
pub(crate) fn payload_from_wit(value: WitValue) -> Result<Payload, Error> {
    let (value, callables) = from_wit(value)?;
    Payload::encode_with(&value, callables)
}

/// Lets `?` turn a platform error into the `string` error that a service's
/// own WIT functions often return.
impl From<Error> for String {
    fn from(e: Error) -> String {
        format!("{e:?}")
    }
}

/// The same for the error of one of level 1's interfaces, which level 2
/// keeps.
impl From<crate::platform::types::Error> for String {
    fn from(e: crate::platform::types::Error) -> String {
        format!("{e:?}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_go_through_elements_and_back() {
        let value = Value::Map(std::collections::BTreeMap::from([
            (
                "a".to_string(),
                Value::List(vec![Value::Int(-1), Value::Null]),
            ),
            ("b".to_string(), Value::Bytes(vec![1, 2])),
            ("c".to_string(), Value::Callable(CallableIndex(0))),
        ]));
        let wit = to_wit(&value, Vec::new());
        assert_eq!(wit.elements.len(), 9);
        assert_eq!(from_wit(wit).unwrap().0, value);
        let short = WitValue {
            elements: vec![Element::List(2), Element::Null],
            callables: Vec::new(),
        };
        assert!(matches!(from_wit(short), Err(Error::Invalid(_))));
        let twice = WitValue {
            elements: vec![
                Element::Map(2),
                Element::Text("k".into()),
                Element::Null,
                Element::Text("k".into()),
                Element::Null,
            ],
            callables: Vec::new(),
        };
        assert!(matches!(from_wit(twice), Err(Error::Invalid(_))));
    }

    #[test]
    fn values_roundtrip() {
        let value = Value::List(vec![Value::Int(7), Value::Text("ada".into())]);
        assert_eq!(Payload::encode(&value).unwrap().decode().unwrap(), value);
    }

    #[test]
    fn a_dangling_callable_is_invalid() {
        let value = Value::Callable(CallableIndex(0));
        assert!(matches!(Payload::encode(&value), Err(Error::Invalid(_))));
    }
}
