//! A replica that comes back without its data recovers before it answers,
//! also when the workers that admit it no longer have it in their view.
#![cfg(unix)]
// The tests act as programs do: they start tasks and wait on the clock.
#![allow(clippy::disallowed_methods)]

use std::time::Duration;

use noxerve_example_challenges::cluster::Cluster;
use noxerve_example_challenges::kv;

const SERVICE: &str = "org.noxerve.challenge.kv";

/// Worker 0 misses write 2, which workers 1 and 2 acknowledge; worker 2
/// goes as `gone` makes it, loses its disk and starts again. Worker 1 is
/// slow, so workers 0 and 2 answer first: the read must not return write 1.
async fn reads_the_last_write(gone: impl AsyncFnOnce(&mut Cluster)) {
    let mut c = Cluster::start(SERVICE, 3, true, |b, _| kv::declare(b)).await;
    let first = kv::Client {
        worker: c.worker(0),
    };
    first.put("k", 1, "w1").await.unwrap();
    c.net.isolate(0);
    let one = c.worker(1).register(kv::KV).unwrap();
    let two = noxerve_runtime::Value::Int(2);
    one.put(b"k", &two, vec![]).await.unwrap();
    c.net.heal();
    gone(&mut c).await;
    c.until_views(&[0, 1]).await;
    c.restart(2, false).await;
    c.until_views(&[0, 1, 2]).await;
    c.net.slow(1, Some(Duration::from_millis(500)));
    assert_eq!(kv::get_local(c.worker(0), "k").await.unwrap(), Some(2));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_replica_declared_dead_comes_back_without_data_and_recovers() {
    reads_the_last_write(async |c| c.crash(2).await).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_replica_that_left_comes_back_without_data_and_recovers() {
    reads_the_last_write(async |c| c.stop(2).await).await;
}
