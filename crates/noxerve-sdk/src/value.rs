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
//! | `Vec<T>`, tuples | `List` (a `list<u8>` comes back as `Bytes`) |
//! | `Option<T>` | `Null`, or the value itself |
//! | `Result<T, E>` | `Map` `{"ok": T}` or `{"err": E}`, `Null` without a payload |
//! | `()` | `Null` |
//! | [`Error`] | `Text` (`"timeout"`) or `Map` `{case: text}` |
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

/// The cases of the platform's `error` variant, by WIT name.
fn error_case(e: &Error) -> (&'static str, Option<&str>) {
    match e {
        Error::NotFound(m) => ("not-found", Some(m)),
        Error::Unavailable(m) => ("unavailable", Some(m)),
        Error::Denied(m) => ("denied", Some(m)),
        Error::Invalid(m) => ("invalid", Some(m)),
        Error::Timeout => ("timeout", None),
        Error::Remote(m) => ("remote", Some(m)),
    }
}

impl ToValue for Error {
    fn to_value(&self) -> Result<Value, Error> {
        Ok(match error_case(self) {
            (case, None) => Value::Text(case.into()),
            (case, Some(m)) => Value::Map(BTreeMap::from([(case.into(), Value::Text(m.into()))])),
        })
    }
}

impl FromValue for Error {
    fn from_value(value: Value) -> Result<Self, Error> {
        let (case, message) = match value {
            Value::Text(case) => (case, String::new()),
            Value::Map(mut m) if m.len() == 1 => match m.pop_first() {
                Some((case, v)) => (case, String::from_value(v)?),
                None => unreachable!("a map of one entry"),
            },
            other => return Err(mismatch("an error", &other)),
        };
        Ok(match case.as_str() {
            "not-found" => Error::NotFound(message),
            "unavailable" => Error::Unavailable(message),
            "denied" => Error::Denied(message),
            "invalid" => Error::Invalid(message),
            "timeout" => Error::Timeout,
            "remote" => Error::Remote(message),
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
        round(Ok::<u64, String>(4));
        round(Err::<u64, String>("no".into()));
        for e in [Error::Timeout, Error::Remote("busy".into())] {
            let back = Error::from_value(e.to_value().unwrap()).unwrap();
            assert_eq!(format!("{back:?}"), format!("{e:?}"));
        }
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
}
