//! Declared replicated state, read and written as NoxDataType values.

use core::marker::PhantomData;

use crate::bindings::noxerve::platform0_1_0::state::Store;
use crate::law::{Changes, Law, MayChange};
use crate::{Error, Payload, Value};

/// A state object declared in the manifest as `[state.<name>]`, opened
/// with the grade `G` of the function that opened it.
///
/// Keys are bytes, values are [`Value`]s; the payload encoding is hidden.
/// The declared `kind` sets the consistency (see docs/replication.md).
/// Values that carry callables need [`State::store`].
///
/// A function opens it with `self.state(name)`. Every function may read
/// it, and only a function that takes `&mut self` may write it, so a write
/// in a function that takes `&self` does not compile. A service whose laws
/// are in its manifest's `[laws]` opens it with `Service::state(name)`,
/// whose functions have no grade.
///
/// Writes are merges: `put` writes a whole value, and copies of a `map`
/// that receive the same writes agree, in any order. There is no
/// read-modify-write, since a value read, changed and written back loses
/// the writes other workers made in between, and a retry would apply the
/// change twice (rule S2). `update(|v| ...)` does not compile.
///
/// ```ignore
/// pub fn visit(&mut self, name: String) -> noxerve::Result<()> {
///     let visitors = self.state("visitors")?;
///     visitors.put(&name, &noxerve::Value::Int(7))?;
///     Ok(())
/// }
/// ```
#[derive(Debug)]
pub struct State<G: Law = Changes> {
    store: Store,
    grade: PhantomData<fn() -> G>,
}

impl<G: Law> State<G> {
    /// Opens the object declared as `[state.<name>]` with the grade `G`.
    /// Used by the code `#[noxerve::service]` generates, which gives each
    /// function its own grade; code that calls it by hand bypasses that.
    #[doc(hidden)]
    pub fn __open(name: &str) -> Result<State<G>, Error> {
        Ok(State {
            store: Store::open(name)?,
            grade: PhantomData,
        })
    }

    /// Reads the value under `key`.
    pub fn get(&self, key: impl AsRef<[u8]>) -> Result<Option<Value>, Error> {
        self.store
            .get(key.as_ref())?
            .map(|p| p.decode())
            .transpose()
    }

    /// Refused at compile time: declared state has no read-modify-write.
    /// See the type's documentation.
    #[doc(hidden)]
    pub fn update<F>(&self, _key: impl AsRef<[u8]>, _f: F) -> Result<(), Error>
    where
        F: crate::__private::ReadModifyWrite,
    {
        Err(Error::Denied(
            "declared state has no read-modify-write; put a whole value".into(),
        ))
    }

    /// Writes `value` under `key`. Only a function that changes writes.
    pub fn put(&self, key: impl AsRef<[u8]>, value: &Value) -> Result<(), Error>
    where
        G: MayChange,
    {
        Ok(self.store.put(key.as_ref(), Payload::encode(value)?)?)
    }

    /// Removes `key`. Only a function that changes writes.
    pub fn remove(&self, key: impl AsRef<[u8]>) -> Result<(), Error>
    where
        G: MayChange,
    {
        Ok(self.store.remove(key.as_ref())?)
    }

    /// The underlying `state.store` handle, for payloads with callables.
    /// It writes, so only a function that changes has it.
    pub fn store(&self) -> &Store
    where
        G: MayChange,
    {
        &self.store
    }
}
