//! Configuration distribution: every worker applies the newest version,
//! versions only grow, and every read after a write sees it.
#![cfg(unix)]

use noxerve_example_challenges::cluster::{Cluster, on_news};
use noxerve_example_challenges::config::{self, Config, Follower};

const SERVICE: &str = "org.example.challenges.config";

/// Waits until the followers of `workers` applied version `version`,
/// each looking again when it applies a version.
async fn until_applied(followers: &[Follower], workers: &[usize], version: i64) {
    for &i in workers {
        let f = &followers[i];
        on_news(
            &format!("worker {i} to apply version {version}"),
            &f.news,
            || f.newest() == version,
        )
        .await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn every_worker_applies_the_newest_configuration() {
    let mut c = Cluster::start(SERVICE, 4, true, |b, _| config::declare(b)).await;
    let mut followers: Vec<Follower> = (0..4)
        .map(|i| config::follow(c.worker(i).clone()).unwrap())
        .collect();
    let bump = |old: Option<&Config>| format!("limit = {}", old.map_or(1, |c| c.version + 1));

    // Every read after a write returns, on any worker, sees it.
    for _ in 0..5 {
        let wrote = config::change(c.worker(0), bump).await.unwrap();
        for i in 0..4 {
            assert_eq!(
                config::read(c.worker(i)).await.unwrap(),
                Some(wrote.clone())
            );
        }
    }

    // Two operators change it at once: neither change is lost.
    let by = |who: &'static str| move |old: Option<&Config>| format!("{}, set by {who}", bump(old));
    let (a, b) = tokio::join!(
        config::change(c.worker(1), by("ada")),
        config::change(c.worker(2), by("grace"))
    );
    let (a, b) = (a.unwrap(), b.unwrap());
    assert_ne!(a.version, b.version);
    assert!(a.version.min(b.version) >= 6);
    let mut newest_version = a.version.max(b.version);

    // Worker 3 is cut off while the majority changes it; it catches up
    // once the partition heals.
    c.net.partition(&[&[0, 1, 2], &[3]]);
    for _ in 0..3 {
        newest_version = config::change(c.worker(0), bump).await.unwrap().version;
    }
    c.net.heal();
    until_applied(&followers, &[3], newest_version).await;

    // Worker 2 restarts without its data, and applies the newest version.
    c.crash(2).await;
    c.restart(2, false).await;
    followers[2] = config::follow(c.worker(2).clone()).unwrap();
    let last = config::change(c.worker(1), bump).await.unwrap().version;
    until_applied(&followers, &[0, 1, 2, 3], last).await;
    for f in &followers {
        let versions: Vec<i64> = f
            .applied
            .lock()
            .unwrap()
            .iter()
            .map(|c| c.version)
            .collect();
        assert!(versions.windows(2).all(|w| w[0] < w[1]), "{versions:?}");
    }
}

/// A worker that missed the news of the last changes changes the
/// configuration: it read the newest version from the register, and every
/// worker applies the version it wrote, though its news was written
/// without knowing the news before it.
#[tokio::test(flavor = "multi_thread")]
async fn a_change_by_a_worker_that_missed_the_news_is_news() {
    let c = Cluster::start(SERVICE, 4, true, |b, _| config::declare(b)).await;
    let followers: Vec<Follower> = (0..4)
        .map(|i| config::follow(c.worker(i).clone()).unwrap())
        .collect();
    let bump = |old: Option<&Config>| format!("limit = {}", old.map_or(1, |c| c.version + 1));
    config::change(c.worker(1), bump).await.unwrap();
    c.net.partition(&[&[0, 2, 3], &[1]]);
    for _ in 0..5 {
        config::change(c.worker(0), bump).await.unwrap();
    }
    c.net.heal();
    let last = config::change(c.worker(1), bump).await.unwrap().version;
    until_applied(&followers, &[0, 1, 2, 3], last).await;
}
