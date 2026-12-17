//! Rate limiting: the workers together never admit more than the limit,
//! through crashes; a split by view does, during a partition.
#![cfg(unix)]

use std::sync::Arc;

use noxerve_example_challenges::cluster::Cluster;
use noxerve_example_challenges::ratelimit::{self, Limiter, SplitLimiter};

const SERVICE: &str = "org.example.challenges.ratelimit";
const LIMIT: i64 = 120;

async fn admit_many(limiter: Arc<Limiter>, n: usize) -> i64 {
    let mut admitted = 0;
    for _ in 0..n {
        if let Ok(true) = limiter.admit().await {
            admitted += 1;
        }
    }
    admitted
}

#[tokio::test(flavor = "multi_thread")]
async fn never_more_than_the_limit() {
    let mut c = Cluster::start(SERVICE, 4, true, |b, _| ratelimit::declare(b)).await;

    // Period 1: four workers ask for 30 each, at once.
    let limiters: Vec<Arc<Limiter>> = (0..4)
        .map(|i| Arc::new(Limiter::new(c.worker(i), 1, LIMIT, 8).unwrap()))
        .collect();
    let tasks: Vec<_> = limiters
        .iter()
        .map(|l| tokio::spawn(admit_many(l.clone(), 30)))
        .collect();
    let mut total = 0;
    for t in tasks {
        total += t.await.unwrap();
    }
    assert!(total <= LIMIT, "admitted {total}");
    eprintln!("period 1, four workers at once: admitted {total} of {LIMIT}");
    // Chunks lost to contention are never handed out again, so fewer may
    // pass; but one worker alone then takes what is left, to the limit.
    assert!(total > 0);
    total += admit_many(limiters[0].clone(), LIMIT as usize).await;
    assert!(total <= LIMIT, "admitted {total}");
    eprintln!("period 1: admitted {total} of {LIMIT}");

    // Period 2: a worker crashes holding tokens, and comes back; the rest
    // go on. Its tokens are lost, never admitted twice.
    let limiters: Vec<Arc<Limiter>> = (0..4)
        .map(|i| Arc::new(Limiter::new(c.worker(i), 2, LIMIT, 8).unwrap()))
        .collect();
    let mut total = admit_many(limiters[3].clone(), 5).await;
    c.crash(3).await;
    c.restart(3, true).await;
    c.until_views(&[0, 1, 2, 3]).await;
    let again = Arc::new(Limiter::new(c.worker(3), 2, LIMIT, 8).unwrap());
    let tasks: Vec<_> = limiters[..3]
        .iter()
        .cloned()
        .chain([again])
        .map(|l| tokio::spawn(admit_many(l, 30)))
        .collect();
    for t in tasks {
        total += t.await.unwrap();
    }
    assert!(total <= LIMIT, "admitted {total}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_split_by_view_admits_too_much_in_a_partition() {
    let c = Cluster::start(SERVICE, 4, false, |b, _| ratelimit::declare(b)).await;
    // The three on one side declare worker 3 dead and split the limit three
    // ways; worker 3, cut off, declares nobody dead and keeps its quarter.
    c.net.partition(&[&[0, 1, 2], &[3]]);
    c.until_views(&[0, 1, 2]).await;
    c.until_degraded(3).await;
    let mut total = 0;
    for i in 0..4 {
        let split = SplitLimiter::new(c.worker(i), LIMIT);
        total += (0..100).filter(|_| split.admit()).count() as i64;
    }
    assert!(
        total > LIMIT,
        "the sides together admit more than the limit: {total}"
    );
}
