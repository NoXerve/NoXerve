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

#[cfg(test)]
mod tests {
    use super::*;

    /// A callable of Rust code has no law of its own, so its worker refuses
    /// an invocation from a call that reads, definitely, and runs one from
    /// a call that changes something.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_call_that_reads_invokes_no_callable_of_rust_code() {
        let worker = Worker::builder("org.example.functions")
            .admit_any()
            .start()
            .await
            .unwrap();
        let callable = worker
            .callable(|_| async { Ok(Reply::new(Value::Null)) })
            .unwrap();
        let mesh = worker.mesh().clone();
        let deadline = mesh.driver.deadline(crate::mesh::CALL_DEADLINE);
        let read = mesh
            .invoke(&callable.0, Value::Null, Vec::new(), None, deadline, true)
            .await;
        assert!(
            matches!(&read, Err(f) if f.kind == FailureKind::Invalid
                && f.message.starts_with(crate::wire::READ_ONLY)
                && !f.is_retryable()),
            "{read:?}"
        );
        let changed = worker.invoke(&callable, Value::Null, Vec::new()).await;
        assert!(changed.is_ok(), "{changed:?}");
        worker.shutdown().await;
    }

    /// A handle that names one of this worker's own callables, as one lent
    /// to another worker of the group and given back does, runs here, as a
    /// handle of its own does, and never goes out on a link.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_named_handle_to_its_own_callable_runs_here() {
        let worker = Worker::builder("org.example.functions")
            .admit_any()
            .start()
            .await
            .unwrap();
        let callable = worker
            .callable(|_| async { Ok(Reply::new(Value::Text("here".into()))) })
            .unwrap();
        let named = Callable(Handle::named(callable.name()));
        let answer = worker.invoke(&named, Value::Null, Vec::new()).await;
        assert_eq!(answer.unwrap().value, Value::Text("here".into()));
        let received = worker.mesh().invocations_received.load(Ordering::Relaxed);
        assert_eq!(received, 0, "it went out on a link");
        worker.shutdown().await;
    }

    /// A call that reads refuses, itself, an invocation of a callable
    /// minted in a call that changes something, wherever its owner is, so
    /// that the refusal is its own, `read-only` at level 2, and the owner
    /// never hears of the invocation.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_reading_invoker_refuses_another_workers_callable_itself() {
        let start = |join: Option<String>| async move {
            let mut builder = Worker::builder("org.example.functions").admit_any();
            if let Some(at) = join {
                builder = builder.join(at);
            }
            builder.start().await.unwrap()
        };
        let a = start(None).await;
        let b = start(Some(a.addrs()[0].clone())).await;
        // `b` names `a`'s callable, so it waits until `a` is in its view.
        // It subscribes before it looks, so that no change is missed.
        let mut events = b.events();
        b.view_complete().await;
        while b.peers().len() < 2 {
            use tokio::sync::broadcast::error::RecvError;
            match events.recv().await {
                Ok(_) | Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => panic!("the worker stopped"),
            }
        }
        let callable = a
            .callable(|_| async { Ok(Reply::new(Value::Text("ran".into()))) })
            .unwrap();
        let named = Handle::named(callable.name());
        let mesh = b.mesh().clone();
        let received = || a.mesh().invocations_received.load(Ordering::Relaxed);
        let deadline = mesh.driver.deadline(crate::mesh::CALL_DEADLINE);
        let read = mesh
            .invoke(&named, Value::Null, Vec::new(), None, deadline, true)
            .await;
        assert!(
            matches!(&read, Err(f) if matches!(f.local, Some(crate::wire::Local::ReadOnly(_)))),
            "{read:?}"
        );
        assert_eq!(received(), 0);
        // From a call that changes something, the same handle reaches `a`.
        let deadline = mesh.driver.deadline(crate::mesh::CALL_DEADLINE);
        let changed = mesh
            .invoke(&named, Value::Null, Vec::new(), None, deadline, false)
            .await;
        assert!(changed.is_ok(), "{changed:?}");
        assert_eq!(received(), 1);
        b.shutdown().await;
        a.shutdown().await;
    }
}
