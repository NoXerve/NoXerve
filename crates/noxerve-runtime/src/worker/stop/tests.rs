use std::sync::{Arc, Mutex};

use super::*;
use crate::{Reply, Value};

/// What the function of a callable keeps. As it is dropped, it notes
/// whether the lock on the functions its worker runs itself is free.
struct Witness {
    worker: Worker,
    free: Arc<Mutex<Option<bool>>>,
}

impl Drop for Witness {
    fn drop(&mut self) {
        let free = self.worker.inner.native.try_lock().is_ok();
        *self.free.lock().unwrap() = Some(free);
    }
}

/// A worker that shuts down drops the functions of its callables with
/// their lock released. What a function keeps may take that lock as it
/// goes, as a handle on the worker does to make a callable.
#[tokio::test(flavor = "multi_thread")]
async fn a_shutdown_drops_the_functions_of_its_callables_with_their_lock_released() {
    let worker = Worker::builder("org.example.functions")
        .admit_any()
        .start()
        .await
        .unwrap();
    let free = Arc::new(Mutex::new(None));
    let witness = Witness {
        worker: worker.clone(),
        free: free.clone(),
    };
    let callable = worker
        .callable(move |_| {
            let _kept = &witness;
            async { Ok(Reply::new(Value::Null)) }
        })
        .unwrap();
    worker.shutdown().await;
    assert_eq!(
        *free.lock().unwrap(),
        Some(true),
        "the function was dropped under the lock of the worker's functions, or not at all"
    );
    drop(callable);
}
