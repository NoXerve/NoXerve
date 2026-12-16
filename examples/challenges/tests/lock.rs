//! The lock and the classic pause bug: a holder that pauses until the
//! others give up on it, and then writes, is refused by fenced storage, and
//! only by fenced storage.
#![cfg(unix)]

use noxerve_example_challenges::cluster::Cluster;
use noxerve_example_challenges::lock::{self, Fenced, Lock, Unfenced};
use noxerve_runtime::SinkRefusal;

const SERVICE: &str = "org.example.challenges.lock";

#[tokio::test(flavor = "multi_thread")]
async fn a_paused_holder_cannot_write_after_losing_the_lock() {
    let c = Cluster::start(SERVICE, 3, true, |b, _| lock::declare(b)).await;
    let (mut naive, mut fenced) = (Unfenced::default(), Fenced::default());
    let files = |i: usize| c.worker(i).register(lock::FILES).unwrap();

    // Worker 0 takes the lock and is about to write...
    let a = Lock::new(c.worker(0));
    let old = a.lock().await.unwrap();

    // ...when it pauses: a long garbage collection. Nothing of it reaches
    // the others, and their membership declares it dead.
    c.net.isolate(0);

    // Worker 1 takes the lock under a newer epoch, and writes.
    let b = Lock::new(c.worker(1));
    let new = b.lock().await.unwrap();
    assert!(new.token > old.token);
    naive.write(new, "written by 1");
    fenced.write(new, "written by 1").unwrap();
    lock::fenced_put(&files(1), b"file", new, "written by 1")
        .await
        .unwrap();
    b.unlock().await.unwrap();

    // Worker 0 wakes up and writes, as if it still held the lock.
    c.net.heal();
    c.until_views(&[0, 1, 2]).await;
    naive.write(old, "written by 0");
    let refused = fenced.write(old, "written by 0").unwrap_err();
    assert!(matches!(refused, SinkRefusal::Stale { .. }));
    let refused = lock::fenced_put(&files(0), b"file", old, "written by 0")
        .await
        .unwrap_err();
    assert_eq!(refused.kind, noxerve_runtime::FailureKind::Denied);

    // Without the fence, the paused holder overwrote the newer write.
    assert_eq!(naive.contents, "written by 0");
    assert_eq!(fenced.contents, "written by 1");
    assert_eq!(
        lock::read(&files(2), b"file").await.unwrap().as_deref(),
        Some("written by 1")
    );
}
