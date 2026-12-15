//! Converting between NoxDataType values and the WIT `payload` record, and
//! platform errors into strings.

use crate::{Callable, Error, Payload, Value};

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

/// Lets `?` turn a platform error into the `string` error that a service's
/// own WIT functions often return.
impl From<Error> for String {
    fn from(e: Error) -> String {
        e.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CallableIndex;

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
