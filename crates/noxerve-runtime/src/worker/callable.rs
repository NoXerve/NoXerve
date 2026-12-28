//! Callables of a program: functions it lends to others.

use std::future::Future;
use std::sync::atomic::Ordering;

use noxerve_datatype::Value;

use super::{Reply, Request, Worker, function};
use crate::callables::{CallableRef, Handle};
use crate::wire::{Failure, FailureKind};

/// A callable handle: a function value that can be passed in arguments
/// and results to other workers and clients, and invoked with
/// [`Worker::invoke`]. It belongs to the worker that created it, which runs
/// its invocations. Dropping the last handle anywhere frees it.
#[derive(Debug)]
pub struct Callable(pub(crate) Handle);

impl Callable {
    /// Its name: the worker that owns it and its id there.
    pub fn name(&self) -> CallableRef {
        self.0.name()
    }
}

impl Clone for Callable {
    fn clone(&self) -> Self {
        Callable(self.0.duplicate())
    }
}

impl Worker {
    /// Creates a callable that `f` answers, to lend to others in results
    /// and arguments. Only a worker with native functions has native
    /// callables; a hosted component makes its own.
    pub fn callable<F, Fut>(&self, f: F) -> Result<Callable, Failure>
    where
        F: Fn(Request) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Reply, Failure>> + Send + 'static,
    {
        if !self.inner.is_native {
            return Err(Failure::new(
                FailureKind::Invalid,
                "a worker that hosts a component creates callables in the component",
            ));
        }
        let local_id = self.inner.next_local.fetch_add(1, Ordering::Relaxed) + 1;
        self.inner
            .native
            .lock()
            .expect("native lock")
            .insert(local_id, function(f));
        let name = CallableRef {
            owner: self.id(),
            local_id,
        };
        Ok(Callable(
            Handle::own_uncounted(name).counted(self.mesh().counts()),
        ))
    }

    /// Invokes `callable` with `arg`, whose [`Value::Callable`]s refer to
    /// `callables`, wherever its owner is.
    pub async fn invoke(
        &self,
        callable: &Callable,
        arg: Value,
        callables: Vec<Callable>,
    ) -> Result<Reply, Failure> {
        self.mesh().takes_writes()?;
        let handles = callables.into_iter().map(|c| c.0).collect();
        let deadline = self.mesh().driver.deadline(crate::mesh::CALL_DEADLINE);
        self.mesh()
            .invoke(&callable.0, arg, handles, None, deadline, false)
            .await
            .map(Reply::from_answer)
    }
}
