//! A worker that starts again in the process where it ran: only once its
//! earlier start is over (protocol.md, section 2.5).

// The tests act as programs do: they start tasks.
#![allow(clippy::disallowed_methods)]

use std::path::Path;

use noxerve_runtime::{Value, Worker, WorkerBuilder, WorkerError};

const SERVICE: &str = "org.example.restart";

/// The worker whose key and data are in `home`.
fn worker(home: &Path) -> WorkerBuilder {
    Worker::builder(SERVICE)
        .admit_any()
        .register("r")
        .key_file(home.join("key"))
        .data_dir(home.join("data"))
}

fn taken(home: &Path) -> String {
    std::fs::read_to_string(home.join("data/incarnation")).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_worker_whose_handles_are_dropped_still_runs_and_does_not_start_twice() {
    let (one, two) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let a = worker(one.path()).start().await.unwrap();
    let (id, addr) = (a.id(), a.addrs()[0].clone());
    let b = worker(two.path()).join(addr.clone()).start().await.unwrap();
    b.view_complete().await;

    // Nobody shut it down: it still answers, as a majority of two needs it.
    drop(a);
    let r = b.register("r").unwrap();
    r.put(b"k", &Value::Int(1), vec![]).await.unwrap();

    // So a second start is refused, and leaves the data as it is.
    let before = taken(one.path());
    let refused = worker(one.path()).join(b.addrs()[0].clone()).start().await;
    assert!(
        matches!(refused, Err(WorkerError::Running(w)) if w == id),
        "{refused:?}"
    );
    assert_eq!(taken(one.path()), before);
    r.put(b"k", &Value::Int(2), vec![]).await.unwrap();
    b.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_worker_starts_again_once_its_shutdown_returned() {
    let home = tempfile::tempdir().unwrap();
    for start in 1..=5 {
        let w = worker(home.path()).start().await.unwrap();
        // Its upper half counts the starts.
        let taken: u64 = taken(home.path()).trim().parse().unwrap();
        assert_eq!(taken >> 32, start);
        // A handle that is kept holds up nothing.
        let _kept = w.clone();
        w.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_start_that_failed_holds_up_no_other() {
    let home = tempfile::tempdir().unwrap();
    let failed = worker(home.path()).listen("not an address").start().await;
    assert!(matches!(failed, Err(WorkerError::Invalid(_))), "{failed:?}");
    let w = worker(home.path()).start().await.unwrap();
    w.shutdown().await;
}

#[test]
fn a_worker_starts_again_once_its_async_runtime_is_gone() {
    let home = tempfile::tempdir().unwrap();
    let start = || {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let w = runtime.block_on(worker(home.path()).start()).unwrap();
        // The worker's tasks end with the runtime, and the handle stays.
        drop(runtime);
        w
    };
    let first = start();
    let second = start();
    assert_eq!(first.id(), second.id());
}

/// Every call to shut a worker down returns only once it is over: each of
/// them could be the one that the program waits for before it starts again.
#[tokio::test(flavor = "multi_thread")]
async fn a_worker_shut_down_through_two_handles_ends_for_both() {
    let home = tempfile::tempdir().unwrap();
    for _ in 0..5 {
        let w = worker(home.path()).start().await.unwrap();
        let first = tokio::spawn(w.clone().shutdown());
        w.shutdown().await;
        let again = worker(home.path()).start().await.unwrap();
        first.await.unwrap();
        again.shutdown().await;
    }
}

/// Two first starts at once make one key, and one of them runs.
#[tokio::test(flavor = "multi_thread")]
async fn of_two_starts_at_once_one_runs() {
    for _ in 0..10 {
        let home = tempfile::tempdir().unwrap();
        let starts = [(); 2].map(|()| tokio::spawn(worker(home.path()).start()));
        let [a, b] = starts;
        let (a, b) = (a.await.unwrap(), b.await.unwrap());
        let (runs, refused) = if a.is_ok() { (a, b) } else { (b, a) };
        assert!(
            matches!(
                refused,
                Err(WorkerError::Running(_) | WorkerError::Locked(_))
            ),
            "{refused:?}"
        );
        let w = runs.unwrap();
        let taken: u64 = taken(home.path()).trim().parse().unwrap();
        assert_eq!(taken >> 32, 1);
        let id = w.id();
        w.shutdown().await;
        let again = worker(home.path()).start().await.unwrap();
        assert_eq!(again.id(), id);
        again.shutdown().await;
    }
}
