//! Membership and failure detection: no false death under slowness, and
//! one view again after a partition heals.
#![cfg(unix)]

use noxerve_example_challenges::cluster::Cluster;

const SERVICE: &str = "org.example.challenges.membership";

/// A partition long enough for each side to declare the other failed;
/// once it heals, one view again.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "members declared failed are not merged back after a partition heals (planned)"]
async fn views_split_and_merge_with_a_partition() {
    let c = Cluster::start(SERVICE, 3, false, |b, _| b).await;
    c.net.partition(&[&[0], &[1, 2]]);
    c.until_views(&[1, 2]).await;
    c.until_views(&[0]).await;
    c.net.heal();
    c.until_views(&[0, 1, 2]).await;
}

/// A worker whose traffic is slowed down, both ways, is suspected at
/// worst, never declared failed: no worker reports it gone.
#[tokio::test(flavor = "multi_thread")]
async fn a_slow_worker_is_not_declared_dead() {
    let c = Cluster::start(SERVICE, 4, false, |b, _| b).await;
    let mut events: Vec<_> = (0..3).map(|i| c.worker(i).events()).collect();
    c.net.slow(3, Some(std::time::Duration::from_millis(300)));
    // Long enough for many rounds of probes: membership probes each member
    // every few protocol periods.
    tokio::time::sleep(std::time::Duration::from_secs(20)).await;
    c.net.slow(3, None);
    let slow = c.id(3);
    for e in events.iter_mut() {
        while let Ok(event) = e.try_recv() {
            if let noxerve_runtime::Event::Left { worker, how } = event {
                assert_ne!(worker, slow, "the slow worker was declared {how:?}");
            }
        }
    }
    c.until_views(&[0, 1, 2, 3]).await;
}
