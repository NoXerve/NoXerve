//! The barrier: nobody passes before all have arrived; a crash before
//! arriving holds everyone back, and an arrival survives a restart.
#![cfg(unix)]

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use noxerve_example_challenges::barrier;
use noxerve_example_challenges::cluster::{Cluster, on_watch};
use noxerve_runtime::Worker;

const SERVICE: &str = "org.example.challenges.barrier";
const N: usize = 4;

/// A counter that orders the test's events.
#[derive(Default)]
struct Clock(AtomicU64);

impl Clock {
    fn now(&self) -> u64 {
        self.0.fetch_add(1, Ordering::SeqCst) + 1
    }
}

/// Worker `w` waits at `round`; returns when it passed.
fn wait(w: &Worker, round: u64, clock: &Arc<Clock>) -> tokio::task::JoinHandle<u64> {
    let (w, clock) = (w.clone(), clock.clone());
    tokio::spawn(async move {
        barrier::wait(&w, round, N).await.unwrap();
        clock.now()
    })
}

/// Worker `w` arrives at `round`; returns when it began to. Another worker
/// may hear of the arrival, and pass, before this returns.
async fn arrive(w: &Worker, round: u64, clock: &Clock) -> u64 {
    let began = clock.now();
    barrier::arrive(w, round).await.unwrap();
    began
}

#[tokio::test(flavor = "multi_thread")]
async fn nobody_passes_before_everyone_arrived() {
    let mut c = Cluster::start(SERVICE, N, false, |b, _| barrier::declare(b)).await;
    let clock = Arc::new(Clock::default());

    // Round 1: everyone arrives and passes.
    let waiting: Vec<_> = (0..N).map(|i| wait(c.worker(i), 1, &clock)).collect();
    let mut last = 0;
    for i in 0..N {
        last = arrive(c.worker(i), 1, &clock).await;
    }
    for w in waiting {
        assert!(w.await.unwrap() > last);
    }

    // Round 2: worker 3 crashes before arriving; the others wait for it,
    // and pass only once it has come back and arrived.
    c.crash(3).await;
    let waiting: Vec<_> = (0..3).map(|i| wait(c.worker(i), 2, &clock)).collect();
    for i in 0..3 {
        arrive(c.worker(i), 2, &clock).await;
    }
    c.restart(3, false).await;
    c.until_views(&[0, 1, 2, 3]).await;
    let mine = wait(c.worker(3), 2, &clock);
    let last = arrive(c.worker(3), 2, &clock).await;
    for w in waiting.into_iter().chain([mine]) {
        assert!(w.await.unwrap() > last, "passed before the last arrival");
    }

    // Round 3: worker 1 arrives, then crashes and restarts without its
    // data. Its arrival, held by the others, still counts.
    let waiting: Vec<_> = [0, 2, 3]
        .iter()
        .map(|&i| wait(c.worker(i), 3, &clock))
        .collect();
    arrive(c.worker(1), 3, &clock).await;
    // The others see it through their watches of the round. Each of them
    // that is a replica of the round watches its own copy, so the arrival
    // reached every replica of the round but worker 1.
    let arrival = format!("{:010}/{}", 3, c.id(1)).into_bytes();
    for i in [0, 2, 3] {
        let mut watch = c
            .worker(i)
            .map(barrier::ARRIVALS)
            .unwrap()
            .watch(format!("{:010}/", 3).as_bytes(), None)
            .unwrap();
        on_watch(
            &format!("the arrival of worker 1 to reach worker {i}"),
            &mut watch,
            |seen| seen.entries.contains_key(&arrival),
        )
        .await;
    }
    c.crash(1).await;
    c.restart(1, false).await;
    let again = wait(c.worker(1), 3, &clock);
    let mut last = 0;
    for i in [0, 2, 3] {
        last = arrive(c.worker(i), 3, &clock).await;
    }
    for w in waiting.into_iter().chain([again]) {
        assert!(w.await.unwrap() > last);
    }
}
