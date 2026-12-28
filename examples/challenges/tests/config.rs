//! Configuration distribution: every worker applies the newest version,
//! versions only grow, and every read after a write sees it.
#![cfg(unix)]

use std::sync::{Arc, Mutex};

use noxerve_example_challenges::cluster::{Cluster, on_news};
use noxerve_example_challenges::config::{self, Config};
use tokio::sync::Notify;

const SERVICE: &str = "org.example.challenges.config";

type Applied = Arc<Mutex<Vec<Config>>>;

fn follow(c: &Cluster, i: usize, applying: &Arc<Notify>) -> Applied {
    let applied = Applied::default();
    config::follow(c.worker(i).clone(), applied.clone(), applying.clone()).unwrap();
    applied
}

/// Waits until the followers of `workers` applied version `version`,
/// looking again each time one applies a version.
async fn until_applied(applied: &[Applied], workers: &[usize], applying: &Notify, version: i64) {
    for &i in workers {
        on_news(
            &format!("worker {i} to apply version {version}"),
            applying,
            || newest(&applied[i]) == version,
        )
        .await;
    }
}

fn newest(applied: &Applied) -> i64 {
    applied.lock().unwrap().last().map_or(0, |c| c.version)
}

#[tokio::test(flavor = "multi_thread")]
async fn every_worker_applies_the_newest_configuration() {
    let mut c = Cluster::start(SERVICE, 4, true, |b, _| config::declare(b)).await;
    let applying = Arc::new(Notify::new());
    let mut applied: Vec<Applied> = (0..4).map(|i| follow(&c, i, &applying)).collect();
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
    until_applied(&applied, &[3], &applying, newest_version).await;

    // Worker 2 restarts without its data, and applies the newest version.
    c.crash(2).await;
    c.restart(2, false).await;
    applied[2] = follow(&c, 2, &applying);
    let last = config::change(c.worker(1), bump).await.unwrap().version;
    until_applied(&applied, &[0, 1, 2, 3], &applying, last).await;
    for a in &applied {
        let versions: Vec<i64> = a.lock().unwrap().iter().map(|c| c.version).collect();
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
    let applying = Arc::new(Notify::new());
    let applied: Vec<Applied> = (0..4).map(|i| follow(&c, i, &applying)).collect();
    let bump = |old: Option<&Config>| format!("limit = {}", old.map_or(1, |c| c.version + 1));
    config::change(c.worker(1), bump).await.unwrap();
    c.net.partition(&[&[0, 2, 3], &[1]]);
    for _ in 0..5 {
        config::change(c.worker(0), bump).await.unwrap();
    }
    c.net.heal();
    let last = config::change(c.worker(1), bump).await.unwrap().version;
    until_applied(&applied, &[0, 1, 2, 3], &applying, last).await;
}
