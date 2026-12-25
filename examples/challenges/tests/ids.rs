//! Unique ids: no id is handed out twice, across crashes and restarts with
//! and without the worker's data directory.
#![cfg(unix)]

use std::collections::HashSet;

use noxerve_example_challenges::cluster::{Cluster, say};
use noxerve_example_challenges::ids::{self, BlockIds, Id, LocalIds};

const SERVICE: &str = "org.example.challenges.ids";

#[tokio::test(flavor = "multi_thread")]
async fn ids_stay_unique_across_restarts() {
    let mut c = Cluster::start(SERVICE, 3, true, |b, _| ids::declare(b)).await;
    let mut local: HashSet<Id> = HashSet::new();
    let mut dense: HashSet<u64> = HashSet::new();
    let take = |c: &Cluster, i: usize, with_data: bool| {
        let dir = c.data_dir(i);
        let made = LocalIds::new(c.worker(i), with_data.then_some(dir.as_path())).unwrap();
        (0..200).map(|_| made.next()).collect::<Vec<_>>()
    };
    let mut add_local = |ids: Vec<Id>| {
        for id in ids {
            assert!(local.insert(id), "{id:?} handed out twice");
        }
    };

    // Each worker, before and after a crash, with and without its data. A
    // worker restarted without its data catches up before the next one
    // loses its own: two of a replica set that lose their state before
    // either catches up exceed the fault bound, and the register waits.
    for i in 0..3 {
        add_local(take(&c, i, true));
    }
    for (i, keep) in [(0, true), (1, false), (2, true), (0, false)] {
        c.crash(i).await;
        c.restart(i, keep).await;
        add_local(take(&c, i, keep));
        c.until_caught_up(i).await;
    }
    c.until_views(&[0, 1, 2]).await;

    // Dense ids from blocks, taken by three workers at once, with a crash
    // in between: blocks are never handed out twice.
    say("three workers take blocks at once");
    let gens: Vec<_> = (0..3)
        .map(|i| std::sync::Arc::new(BlockIds::new(c.worker(i), 16).unwrap()))
        .collect();
    let mut tasks = Vec::new();
    for g in &gens {
        let g = g.clone();
        tasks.push(tokio::spawn(async move {
            let mut out = Vec::new();
            for _ in 0..100 {
                if let Ok(id) = g.next().await {
                    out.push(id);
                }
            }
            out
        }));
    }
    for t in tasks {
        for id in t.await.unwrap() {
            assert!(dense.insert(id), "{id} handed out twice");
        }
    }
    say(format_args!(
        "the workers took {} ids from blocks",
        dense.len()
    ));
    c.crash(1).await;
    c.restart(1, false).await;
    c.until_views(&[0, 1, 2]).await;
    say("worker 1 takes blocks after its restart");
    let after = BlockIds::new(c.worker(1), 16).unwrap();
    for _ in 0..40 {
        let id = after.next().await.unwrap();
        assert!(dense.insert(id), "{id} handed out twice after a restart");
    }
    assert!(dense.len() >= 300);
}
