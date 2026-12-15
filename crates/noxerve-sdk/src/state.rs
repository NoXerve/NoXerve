//! Declared replicated state, read and written as NoxDataType values.

use crate::platform::state::Store;
use crate::{Error, Payload, Value};

/// A state object declared in the manifest as `[state.<name>]`.
///
/// Keys are bytes, values are [`Value`]s; the payload encoding is hidden.
/// The declared `kind` sets the consistency (see docs/replication.md).
/// Values that carry callables need [`State::store`].
///
/// ```ignore
/// let visitors = noxerve::State::open("visitors")?;
/// visitors.put("ada", &noxerve::Value::Int(7))?;
/// assert_eq!(visitors.get("ada")?, Some(noxerve::Value::Int(7)));
/// ```
#[derive(Debug)]
pub struct State {
    store: Store,
}

impl State {
    /// Opens the object declared as `[state.<name>]`. Fails with
    /// [`Error::NotFound`] when the manifest does not declare it.
    pub fn open(name: &str) -> Result<State, Error> {
        Ok(State {
            store: Store::open(name)?,
        })
    }

    /// Reads the value under `key`.
    pub fn get(&self, key: impl AsRef<[u8]>) -> Result<Option<Value>, Error> {
        self.store
            .get(key.as_ref())?
            .map(|p| p.decode())
            .transpose()
    }

    /// Writes `value` under `key`.
    pub fn put(&self, key: impl AsRef<[u8]>, value: &Value) -> Result<(), Error> {
        self.store.put(key.as_ref(), Payload::encode(value)?)
    }

    /// Removes `key`.
    pub fn remove(&self, key: impl AsRef<[u8]>) -> Result<(), Error> {
        self.store.remove(key.as_ref())
    }

    /// The underlying `state.store` handle, for payloads with callables.
    pub fn store(&self) -> &Store {
        &self.store
    }
}
