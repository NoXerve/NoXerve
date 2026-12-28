//! Rust values to and from NoxDataType values, as the host converts the
//! WIT values of a call: the arguments of a typed call go out as one value
//! per parameter, and its result comes back the same way.
//!
//! | Rust | NoxDataType |
//! |---|---|
//! | `bool` | `Bool` |
//! | integers | `Int` (a `u64` above `i64::MAX` does not fit) |
//! | `f32`, `f64` | `Float` |
//! | `char`, `String` | `Text` |
//! | `Vec<T>`, tuples of up to 12 | `List` (a `list<u8>` comes back as `Bytes`) |
//! | a WIT record | `Map` by field, under the WIT names; a field that is not there is `Null` |
//! | a WIT variant | `Text` (its case) or `Map` `{case: payload}` |
//! | a WIT enum | `Text` |
//! | WIT flags | `List` of the names of those set |
//! | `Option<T>` | `Null`, or the value itself |
//! | `Result<T, E>` | `Map` `{"ok": T}` or `{"err": E}`, `Null` without a payload |
//! | `()` | `Null` |
//! | [`Error`] | `Text` (`"cancelled"`) or `Map` `{case: payload}` |
//! | [`Value`] | itself |

use std::collections::BTreeMap;

use crate::{Error, Value};

/// A value that a typed call sends as an argument.
pub trait ToValue {
    /// The NoxDataType value.
    fn to_value(&self) -> Result<Value, Error>;
}

/// A value that a typed call gets back as its result.
pub trait FromValue: Sized {
    /// The Rust value, or [`Error::Invalid`] naming what did not fit.
    fn from_value(value: Value) -> Result<Self, Error>;
}

/// The refusal of a value that does not fit.
fn mismatch(want: &str, got: &Value) -> Error {
    let got = match got {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Int(_) => "an integer",
        Value::Float(_) => "a float",
        Value::Text(_) => "text",
        Value::Bytes(_) => "bytes",
        Value::List(_) => "a list",
        Value::Map(_) => "a map",
        Value::Callable(_) => "a callable",
    };
    Error::Invalid(format!("expected {want}, got {got}"))
}

impl ToValue for Value {
    fn to_value(&self) -> Result<Value, Error> {
        Ok(self.clone())
    }
}

impl FromValue for Value {
    fn from_value(value: Value) -> Result<Self, Error> {
        Ok(value)
    }
}

impl ToValue for bool {
    fn to_value(&self) -> Result<Value, Error> {
        Ok(Value::Bool(*self))
    }
}

impl FromValue for bool {
    fn from_value(value: Value) -> Result<Self, Error> {
        match value {
            Value::Bool(b) => Ok(b),
            other => Err(mismatch("a boolean", &other)),
        }
    }
}

macro_rules! integers {
    ($($t:ty)*) => {$(
        impl ToValue for $t {
            fn to_value(&self) -> Result<Value, Error> {
                i64::try_from(*self).map(Value::Int).map_err(|_| {
                    Error::Invalid(format!("{} is too large for a NoxDataType integer", self))
                })
            }
        }

        impl FromValue for $t {
            fn from_value(value: Value) -> Result<Self, Error> {
                match value {
                    Value::Int(i) => <$t>::try_from(i).map_err(|_| {
                        Error::Invalid(format!("{i} does not fit {}", stringify!($t)))
                    }),
                    other => Err(mismatch("an integer", &other)),
                }
            }
        }
    )*};
}
integers!(i8 i16 i32 i64 u8 u16 u32 u64);

impl ToValue for f64 {
    fn to_value(&self) -> Result<Value, Error> {
        Ok(Value::Float(*self))
    }
}

impl FromValue for f64 {
    fn from_value(value: Value) -> Result<Self, Error> {
        match value {
            Value::Float(f) => Ok(f),
            Value::Int(i) => Ok(i as f64),
            other => Err(mismatch("a float", &other)),
        }
    }
}

impl ToValue for f32 {
    fn to_value(&self) -> Result<Value, Error> {
        Ok(Value::Float(f64::from(*self)))
    }
}

impl FromValue for f32 {
    fn from_value(value: Value) -> Result<Self, Error> {
        f64::from_value(value).map(|f| f as f32)
    }
}

impl ToValue for char {
    fn to_value(&self) -> Result<Value, Error> {
        Ok(Value::Text(self.to_string()))
    }
}

impl FromValue for char {
    fn from_value(value: Value) -> Result<Self, Error> {
        match value {
            Value::Text(t) => {
                let mut chars = t.chars();
                match (chars.next(), chars.next()) {
                    (Some(c), None) => Ok(c),
                    _ => Err(Error::Invalid(format!("not one character: {t:?}"))),
                }
            }
            other => Err(mismatch("a character", &other)),
        }
    }
}

impl ToValue for String {
    fn to_value(&self) -> Result<Value, Error> {
        Ok(Value::Text(self.clone()))
    }
}

impl ToValue for str {
    fn to_value(&self) -> Result<Value, Error> {
        Ok(Value::Text(self.to_string()))
    }
}

impl FromValue for String {
    fn from_value(value: Value) -> Result<Self, Error> {
        match value {
            Value::Text(t) => Ok(t),
            other => Err(mismatch("text", &other)),
        }
    }
}

impl ToValue for () {
    fn to_value(&self) -> Result<Value, Error> {
        Ok(Value::Null)
    }
}

impl FromValue for () {
    fn from_value(value: Value) -> Result<Self, Error> {
        match value {
            Value::Null => Ok(()),
            other => Err(mismatch("null", &other)),
        }
    }
}

impl<T: ToValue + ?Sized> ToValue for &T {
    fn to_value(&self) -> Result<Value, Error> {
        (**self).to_value()
    }
}

impl<T: ToValue> ToValue for Vec<T> {
    fn to_value(&self) -> Result<Value, Error> {
        self.as_slice().to_value()
    }
}

impl<T: ToValue> ToValue for [T] {
    fn to_value(&self) -> Result<Value, Error> {
        self.iter()
            .map(ToValue::to_value)
            .collect::<Result<_, _>>()
            .map(Value::List)
    }
}

impl<T: FromValue> FromValue for Vec<T> {
    fn from_value(value: Value) -> Result<Self, Error> {
        match value {
            Value::List(items) => items.into_iter().map(T::from_value).collect(),
            // A `list<u8>` comes back as bytes.
            Value::Bytes(bytes) => bytes
                .into_iter()
                .map(|b| T::from_value(Value::Int(b.into())))
                .collect(),
            other => Err(mismatch("a list", &other)),
        }
    }
}

impl<T: ToValue> ToValue for Option<T> {
    fn to_value(&self) -> Result<Value, Error> {
        match self {
            Some(v) => v.to_value(),
            None => Ok(Value::Null),
        }
    }
}

impl<T: FromValue> FromValue for Option<T> {
    fn from_value(value: Value) -> Result<Self, Error> {
        match value {
            Value::Null => Ok(None),
            v => T::from_value(v).map(Some),
        }
    }
}

/// A result's payload: `Null` for `()`.
fn payload<T: ToValue>(name: &str, value: &T) -> Result<Value, Error> {
    Ok(Value::Map(BTreeMap::from([(
        name.to_string(),
        value.to_value()?,
    )])))
}

impl<T: ToValue, E: ToValue> ToValue for Result<T, E> {
    fn to_value(&self) -> Result<Value, Error> {
        match self {
            Ok(v) => payload("ok", v),
            Err(e) => payload("err", e),
        }
    }
}

impl<T: FromValue, E: FromValue> FromValue for Result<T, E> {
    fn from_value(value: Value) -> Result<Self, Error> {
        match value {
            Value::Map(mut m) if m.len() == 1 => match (m.remove("ok"), m.pop_first()) {
                (Some(v), _) => T::from_value(v).map(Ok),
                (None, Some((name, v))) if name == "err" => E::from_value(v).map(Err),
                _ => Err(Error::Invalid("a result is `ok` or `err`".into())),
            },
            other => Err(mismatch("a result", &other)),
        }
    }
}

macro_rules! tuples {
    ($(($($t:ident $i:tt),+))*) => {$(
        impl<$($t: ToValue),+> ToValue for ($($t,)+) {
            fn to_value(&self) -> Result<Value, Error> {
                Ok(Value::List(vec![$(self.$i.to_value()?),+]))
            }
        }

        impl<$($t: FromValue),+> FromValue for ($($t,)+) {
            fn from_value(value: Value) -> Result<Self, Error> {
                const LEN: usize = [$($i),+].len();
                match value {
                    Value::List(items) if items.len() == LEN => {
                        let mut items = items.into_iter();
                        Ok(($($t::from_value(items.next().unwrap_or(Value::Null))?,)+))
                    }
                    other => Err(mismatch("a tuple", &other)),
                }
            }
        }
    )*};
}
tuples! {
    (A 0, B 1)
    (A 0, B 1, C 2)
    (A 0, B 1, C 2, D 3)
    (A 0, B 1, C 2, D 3, E 4)
    (A 0, B 1, C 2, D 3, E 4, F 5)
    (A 0, B 1, C 2, D 3, E 4, F 5, G 6)
    (A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7)
    (A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7, I 8)
    (A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7, I 8, J 9)
    (A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7, I 8, J 9, K 10)
    (A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7, I 8, J 9, K 10, L 11)
}

/// What `#[noxerve::service]` generates for the records, variants, enums
/// and flags of a service's WIT uses: they convert as the host converts
/// them. Not a stable API.
#[doc(hidden)]
pub mod __derive {
    use std::collections::BTreeMap;

    use super::{FromValue, mismatch};
    use crate::{Error, Value};

    /// A record: a map by field, under the WIT names.
    pub fn record(fields: Vec<(&str, Result<Value, Error>)>) -> Result<Value, Error> {
        let mut map = BTreeMap::new();
        for (name, value) in fields {
            map.insert(name.to_string(), value?);
        }
        Ok(Value::Map(map))
    }

    /// A record's fields, from a map.
    pub fn fields(value: Value, what: &str) -> Result<BTreeMap<String, Value>, Error> {
        match value {
            Value::Map(map) => Ok(map),
            other => Err(mismatch(what, &other)),
        }
    }

    /// The field `name`, taken from `map`. A field that is not there is
    /// `Null`, which an `option` reads as `None`.
    pub fn field<T: FromValue>(map: &mut BTreeMap<String, Value>, name: &str) -> Result<T, Error> {
        let value = map.remove(name).unwrap_or(Value::Null);
        T::from_value(value).map_err(|e| match e {
            Error::Invalid(m) => Error::Invalid(format!("field `{name}`: {m}")),
            other => other,
        })
    }

    /// Refuses the fields left in `map` once the record's own are taken.
    pub fn no_other_fields(map: BTreeMap<String, Value>, fields: &[&str]) -> Result<(), Error> {
        match map.keys().next() {
            None => Ok(()),
            Some(extra) => Err(Error::Invalid(format!(
                "no field `{extra}`; the fields are {}",
                fields.join(", ")
            ))),
        }
    }

    /// A case of a variant or an enum: its name as text, or a map from
    /// its name to its payload.
    pub fn case(name: &str, payload: Option<Result<Value, Error>>) -> Result<Value, Error> {
        Ok(match payload {
            None => Value::Text(name.to_string()),
            Some(payload) => Value::Map(BTreeMap::from([(name.to_string(), payload?)])),
        })
    }

    /// A case's name, and its payload if it has one.
    pub fn which(value: Value, what: &str) -> Result<(String, Option<Value>), Error> {
        match value {
            Value::Text(name) => Ok((name, None)),
            Value::Map(mut map) if map.len() == 1 => {
                let (name, payload) = map.pop_first().expect("one entry");
                Ok((name, Some(payload)))
            }
            other => Err(mismatch(what, &other)),
        }
    }

    /// The payload of case `name`.
    pub fn payload<T: FromValue>(name: &str, payload: Option<Value>) -> Result<T, Error> {
        match payload {
            Some(value) => T::from_value(value),
            None => Err(Error::Invalid(format!("case `{name}` needs a payload"))),
        }
    }

    /// Refuses a payload for case `name`, which has none.
    pub fn no_payload(name: &str, payload: Option<Value>) -> Result<(), Error> {
        match payload {
            None | Some(Value::Null) => Ok(()),
            Some(_) => Err(Error::Invalid(format!("case `{name}` has no payload"))),
        }
    }

    /// The refusal of a case that is not one of `cases`.
    pub fn no_case(name: &str, cases: &[&str]) -> Error {
        Error::Invalid(format!(
            "no case `{name}`; the cases are {}",
            cases.join(", ")
        ))
    }

    /// Flags: the list of the names of those that are set.
    pub fn flags(set: Vec<&str>) -> Value {
        Value::List(
            set.into_iter()
                .map(|n| Value::Text(n.to_string()))
                .collect(),
        )
    }

    /// The names of the flags that are set.
    pub fn flag_names(value: Value, what: &str) -> Result<Vec<String>, Error> {
        match value {
            Value::List(items) => items
                .into_iter()
                .map(|item| match item {
                    Value::Text(name) => Ok(name),
                    other => Err(mismatch("a flag's name", &other)),
                })
                .collect(),
            other => Err(mismatch(what, &other)),
        }
    }
}

/// A callable goes in a typed call's payload with its handle, which comes
/// in a later version: until then a typed call refuses one.
impl ToValue for crate::Callable {
    fn to_value(&self) -> Result<Value, Error> {
        Err(Error::Invalid(
            "a typed call does not carry callables yet: pass the callable in a call \
             through a `Function` handle"
                .into(),
        ))
    }
}

impl FromValue for crate::Callable {
    fn from_value(_: Value) -> Result<Self, Error> {
        Err(Error::Invalid(
            "a typed call does not return callables yet".into(),
        ))
    }
}

impl ToValue for Error {
    fn to_value(&self) -> Result<Value, Error> {
        let text = |case: &str, m: &str| {
            Value::Map(BTreeMap::from([(case.into(), Value::Text(m.into()))]))
        };
        Ok(match self {
            Error::NotFound(m) => text("not-found", m),
            Error::Unavailable(m) => text("unavailable", m),
            Error::Denied(m) => text("denied", m),
            Error::Invalid(m) => text("invalid", m),
            Error::Remote(m) => text("remote", m),
            Error::Cancelled => Value::Text("cancelled".into()),
            Error::Refused(m) => text("refused", m),
            Error::Cycle(path) => Value::Map(BTreeMap::from([("cycle".into(), path.to_value()?)])),
            Error::Fenced(token) => {
                Value::Map(BTreeMap::from([("fenced".into(), token.to_value()?)]))
            }
        })
    }
}

impl FromValue for Error {
    fn from_value(value: Value) -> Result<Self, Error> {
        let (case, payload) = match value {
            Value::Text(case) => (case, None),
            Value::Map(mut m) if m.len() == 1 => match m.pop_first() {
                Some((case, v)) => (case, Some(v)),
                None => unreachable!("a map of one entry"),
            },
            other => return Err(mismatch("an error", &other)),
        };
        let text = |payload: Option<Value>| payload.map_or(Ok(String::new()), String::from_value);
        Ok(match case.as_str() {
            "not-found" => Error::NotFound(text(payload)?),
            "unavailable" => Error::Unavailable(text(payload)?),
            "denied" => Error::Denied(text(payload)?),
            "invalid" => Error::Invalid(text(payload)?),
            "remote" => Error::Remote(text(payload)?),
            // Level 1's `timeout`, as values a level-1 package stored or
            // wrote carry it: the call ended by its deadline.
            "cancelled" | "timeout" => Error::Cancelled,
            "refused" => Error::Refused(text(payload)?),
            "cycle" => Error::Cycle(payload.map_or(Ok(Vec::new()), Vec::from_value)?),
            "fenced" => Error::Fenced(payload.map_or(Ok(0), u64::from_value)?),
            other => return Err(Error::Invalid(format!("no error case `{other}`"))),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round<T: ToValue + FromValue + PartialEq + std::fmt::Debug>(v: T) {
        assert_eq!(T::from_value(v.to_value().unwrap()).unwrap(), v);
    }

    #[test]
    fn values_go_out_and_come_back() {
        round(7u64);
        round(-3i32);
        round(true);
        round(2.5f64);
        round('π');
        round(String::from("ada"));
        round(vec![1u32, 2, 3]);
        round(Some(String::from("x")));
        round(None::<u64>);
        round((1u8, String::from("b")));
        round((
            1u8,
            2u16,
            3u32,
            4u64,
            5i8,
            6i16,
            7i32,
            8i64,
            'a',
            true,
            0.5f64,
            (),
        ));
        round(Ok::<u64, String>(4));
        round(Err::<u64, String>("no".into()));
        for e in [
            Error::Cancelled,
            Error::Remote("busy".into()),
            Error::Cycle(vec!["a.f".into(), "a.g".into()]),
            Error::Fenced(9),
        ] {
            let back = Error::from_value(e.to_value().unwrap()).unwrap();
            assert_eq!(format!("{back:?}"), format!("{e:?}"));
        }
        // A level-1 package's `timeout` reads as `Cancelled`.
        let old = Error::from_value(Value::Text("timeout".into())).unwrap();
        assert!(matches!(old, Error::Cancelled), "{old:?}");
        let unit = Result::<(), Error>::from_value(Ok::<(), Error>(()).to_value().unwrap());
        assert!(matches!(unit, Ok(Ok(()))));
    }

    #[test]
    fn a_list_of_bytes_comes_back_as_bytes() {
        assert_eq!(
            Vec::<u8>::from_value(Value::Bytes(vec![1, 2])).unwrap(),
            [1, 2]
        );
    }

    #[test]
    fn what_does_not_fit_is_invalid() {
        assert!(matches!(u64::MAX.to_value(), Err(Error::Invalid(_))));
        assert!(matches!(
            u8::from_value(Value::Int(300)),
            Err(Error::Invalid(_))
        ));
        assert!(matches!(
            String::from_value(Value::Int(1)),
            Err(Error::Invalid(_))
        ));
    }

    /// The host's refusal of a change in a call that reads, passed up with
    /// `?`, stays definite at level 1, so no caller sends the call again,
    /// while another refusal is one a later attempt may pass.
    #[test]
    fn a_read_only_refusal_passed_up_stays_definite() {
        use crate::platform::types::Error as One;
        let passed = One::from(Error::Refused("read-only: `p.f` reads".into()));
        assert!(matches!(passed, One::Invalid(m) if m.starts_with("read-only: ")));
        let busy = One::from(Error::Refused("worker at its limit".into()));
        assert!(matches!(busy, One::Unavailable(m) if m.starts_with("refused: ")));
    }
}
