//! The sharded cache: every key goes to one worker while views agree, and
//! a join or a crash moves only the keys of the worker that came or went.
#![cfg(unix)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use noxerve_example_challenges::cache::{self, Stats};
use noxerve_example_challenges::cluster::Cluster;
use noxerve_runtime::WorkerId;

const SERVICE: &str = "org.example.challenges.cache";
const KEYS: usize = 300;

/// Gets every key through worker `via`; returns who answered each.
async fn sweep(c: &Cluster, via: usize) -> BTreeMap<String, WorkerId> {
    let mut by = BTreeMap::new();
    for k in 0..KEYS {
        let key = format!("key-{k}");
        let (_, worker) = cache::get(c.worker(via), &key).await.unwrap();
        by.insert(key, worker);
    }
    by
}

fn moved(
    a: &BTreeMap<String, WorkerId>,
    b: &BTreeMap<String, WorkerId>,
) -> Vec<(WorkerId, WorkerId)> {
    a.iter()
        .filter(|&(k, w)| b[k] != *w)
        .map(|(k, &w)| (w, b[k]))
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_keys_of_a_joining_or_leaving_worker_move() {
    let stats: Vec<Arc<Mutex<Stats>>> = (0..5).map(|_| Arc::default()).collect();
    let s = stats.clone();
    let mut c = Cluster::start(SERVICE, 4, false, move |b, i| {
        cache::declare(b, s[i].clone())
    })
    .await;

    // Every worker sends each key to the same worker.
    let before = sweep(&c, 0).await;
    for via in 1..4 {
        assert_eq!(
            sweep(&c, via).await,
            before,
            "worker {via} routes differently"
        );
    }
    let hits: u64 = stats.iter().map(|s| s.lock().unwrap().hits).sum();
    let misses: u64 = stats.iter().map(|s| s.lock().unwrap().misses).sum();
    assert_eq!(misses as usize, KEYS, "each key computed once");
    assert_eq!(hits as usize, 3 * KEYS);

    // A worker joins: keys move only to it, about a fifth of them.
    let joined = c.add().await;
    c.until_views(&[0, 1, 2, 3, 4]).await;
    let after_join = sweep(&c, 0).await;
    let moves = moved(&before, &after_join);
    assert!(moves.iter().all(|&(_, to)| to == c.id(joined)), "{moves:?}");
    assert!(
        moves.len() > KEYS / 10 && moves.len() < KEYS * 2 / 5,
        "{} moved",
        moves.len()
    );

    // A worker crashes: only its keys move, to the others.
    c.crash(1).await;
    c.until_views(&[0, 2, 3, 4]).await;
    let after_crash = sweep(&c, 0).await;
    let moves = moved(&after_join, &after_crash);
    assert!(moves.iter().all(|&(from, _)| from == c.id(1)), "{moves:?}");
    let owned = after_join.values().filter(|&&w| w == c.id(1)).count();
    assert_eq!(moves.len(), owned);
}
