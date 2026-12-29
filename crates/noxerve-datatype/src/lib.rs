//! NoxDataType.
//!
//! A NoxDataType value is ordinary data (numbers, text, bytes, lists, maps) that may
//! also contain **callables**: functions owned by some worker that anyone
//! holding the value can invoke. Callables can be nested inside values, passed
//! on to third workers, returned from calls and stored in replicated group
//! objects.
//!
//! On the wire and across the WIT boundary a value is a [`Payload`]: CBOR
//! bytes plus a table of callable handles. Inside the CBOR, a callable is
//! just an index into that table. This keeps the format language-agnostic
//! (WIT has no recursive types and no way to embed a handle inside bytes).
//!
//! The semantics of callables follow object-capability RPC (CapTP,
//! Cap'n Proto): the runtime library keeps import/export tables per peer, routes
//! calls to the owner, and releases a callable when no holder is left.
//!
//! With the `json` feature, the `json` module converts values to and from
//! JSON, for tools.

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[cfg(feature = "json")]
pub mod json;

/// A position in a [`Payload`]'s callable table.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct CallableIndex(pub u32);

/// A self-describing NoxDataType value.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Value {
    /// Nothing.
    Null,
    /// A boolean.
    Bool(bool),
    /// A signed integer.
    Int(i64),
    /// A float.
    Float(f64),
    /// UTF-8 text.
    Text(String),
    /// Raw bytes, a CBOR byte string.
    Bytes(#[serde(with = "byte_string")] Vec<u8>),
    /// An ordered list.
    List(Vec<Value>),
    /// A map with text keys.
    Map(BTreeMap<String, Value>),
    /// A callable, by its index in the payload's callable table.
    Callable(CallableIndex),
}

/// An encoded value plus the callable handles it refers to.
///
/// `H` is whatever the host uses as a handle (a WIT resource, a
/// table id, ...).
#[derive(Clone, Debug, PartialEq)]
pub struct Payload<H> {
    /// CBOR encoding of a [`Value`].
    pub data: Vec<u8>,
    /// Handles referenced by [`Value::Callable`] indices inside `data`.
    pub callables: Vec<H>,
}

/// Encoding and decoding errors.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// CBOR encoding failed.
    #[error("encode: {0}")]
    Encode(String),
    /// CBOR decoding failed.
    #[error("decode: {0}")]
    Decode(String),
    /// A value referred to a callable index that is not in the table.
    #[error("callable index {0} out of range (table has {1})")]
    DanglingCallable(u32, usize),
}

impl<H> Payload<H> {
    /// Encodes `value` together with the handles it refers to.
    pub fn encode(value: &Value, callables: Vec<H>) -> Result<Self, Error> {
        check_indices(value, callables.len())?;
        let mut data = Vec::new();
        ciborium::into_writer(value, &mut data).map_err(|e| Error::Encode(e.to_string()))?;
        Ok(Self { data, callables })
    }

    /// Decodes the value. Callable indices are validated against the table.
    pub fn decode(&self) -> Result<Value, Error> {
        let value: Value = ciborium::from_reader(self.data.as_slice())
            .map_err(|e| Error::Decode(e.to_string()))?;
        check_indices(&value, self.callables.len())?;
        Ok(value)
    }
}

/// `Vec<u8>` as a CBOR byte string (major type 2), and only as an untagged
/// one. An array of integers or a tagged byte string is refused
/// (docs/protocol.md, section 5.1).
mod byte_string {
    use ciborium::tag::Captured;
    use serde::de::{Deserialize, Deserializer, Error, Visitor};
    use serde::ser::Serializer;

    pub fn serialize<S: Serializer>(bytes: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_bytes(bytes)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        match Captured::<Buf>::deserialize(d)? {
            Captured(None, Buf(bytes)) => Ok(bytes),
            Captured(Some(tag), _) => Err(D::Error::custom(format!(
                "bytes under tag {tag}, not an untagged byte string"
            ))),
        }
    }

    /// The byte string under a tag, if there is one.
    struct Buf(Vec<u8>);

    impl<'de> Deserialize<'de> for Buf {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            d.deserialize_byte_buf(ByteString).map(Buf)
        }
    }

    /// Takes a byte string and nothing else. It has no `visit_seq`, so an
    /// array is an invalid type.
    struct ByteString;

    impl Visitor<'_> for ByteString {
        type Value = Vec<u8>;

        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("a byte string")
        }

        fn visit_bytes<E: Error>(self, v: &[u8]) -> Result<Vec<u8>, E> {
            Ok(v.to_vec())
        }

        fn visit_byte_buf<E: Error>(self, v: Vec<u8>) -> Result<Vec<u8>, E> {
            Ok(v)
        }
    }
}

fn check_indices(value: &Value, table_len: usize) -> Result<(), Error> {
    match value {
        Value::Callable(CallableIndex(i)) if *i as usize >= table_len => {
            Err(Error::DanglingCallable(*i, table_len))
        }
        Value::List(items) => items.iter().try_for_each(|v| check_indices(v, table_len)),
        Value::Map(entries) => entries
            .values()
            .try_for_each(|v| check_indices(v, table_len)),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_callables_roundtrip() {
        // A callable next to a list that holds another callable.
        let value = Value::Map(BTreeMap::from([
            ("haha".into(), Value::Callable(CallableIndex(0))),
            (
                "inner".into(),
                Value::List(vec![Value::Callable(CallableIndex(1)), Value::Int(321)]),
            ),
        ]));
        let payload = Payload::encode(&value, vec!["handle-a", "handle-b"]).unwrap();
        assert_eq!(payload.decode().unwrap(), value);
    }

    #[test]
    fn bytes_decode_as_deep_as_any_value() {
        // The tag check reads one level deeper than other kinds, and bytes
        // still decode inside as many lists as null does.
        let deepest = |inner: Value| {
            let mut depth = 0;
            loop {
                let mut value = inner.clone();
                for _ in 0..depth + 1 {
                    value = Value::List(vec![value]);
                }
                let payload = Payload::encode(&value, Vec::<()>::new()).unwrap();
                if payload.decode().is_err() {
                    return depth;
                }
                depth += 1;
            }
        };
        assert_eq!(deepest(Value::Bytes(vec![1, 2])), deepest(Value::Null));
    }

    #[test]
    fn dangling_index_is_rejected() {
        let value = Value::Callable(CallableIndex(2));
        assert!(matches!(
            Payload::<()>::encode(&value, vec![()]),
            Err(Error::DanglingCallable(2, 1))
        ));
    }
}
