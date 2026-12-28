//! Work distribution: every job done, its effect taken once, through a
//! crash, a restart without data, and a partition.
#![cfg(unix)]

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use noxerve_example_challenges::cluster::{Cluster, PATIENCE, on_news, say};
use noxerve_example_challenges::jobs::{self, Sink};
use noxerve_runtime::watch::Change;

const SERVICE: &str = "org.example.challenges.jobs";

#[tokio::test(flavor = "multi_thread")]
async fn every_job_is_done_once_in_effect() {
    let mut c = Cluster::start(SERVICE, 4, false, |b, _| jobs::declare(b)).await;
    let sink = Arc::new(Mutex::new(Sink::default()));
    let news = sink.lock().unwrap().news.clone();
    for i in 0..4 {
        jobs::run(c.worker(i).clone(), sink.clone()).unwrap();
    }
    let submit = |c: &Cluster, from: usize, range: std::ops::Range<u32>| {
        let w = c.worker(from).clone();
        async move {
            for n in range {
                jobs::submit(&w, &format!("{n:04}")).await.unwrap();
            }
        }
    };
    let taken = |n: usize| {
        let sink = sink.clone();
        move || sink.lock().unwrap().taken.len() >= n
    };

    submit(&c, 0, 0..20).await;
    on_news("the first jobs done", &news, taken(20)).await;

    // A worker crashes with jobs submitted and not yet looked at; the
    // others take its share once the view changes.
    c.net.isolate(3);
    submit(&c, 1, 20..40).await;
    c.crash(3).await;
    on_news("the jobs of the crashed worker done", &news, taken(40)).await;

    // It comes back without data. A partition splits the group while jobs
    // are submitted on both sides: each side does the jobs it is
    // responsible for, the rest are done once the partition heals, and the
    // sink takes each effect once.
    c.net.heal();
    c.restart(3, false).await;
    jobs::run(c.worker(3).clone(), sink.clone()).unwrap();
    c.until_views(&[0, 1, 2, 3]).await;
    c.net.partition(&[&[0, 1], &[2, 3]]);
    submit(&c, 0, 40..50).await;
    submit(&c, 2, 50..60).await;
    c.net.heal();
    on_news("jobs done on both sides", &news, taken(60)).await;

    // Every worker comes to know that every job is done, as its runner
    // does, through its watch of the map. PATIENCE only keeps a broken
    // test from hanging.
    for i in 0..4 {
        let mut watch = c
            .worker(i)
            .map(jobs::JOBS)
            .unwrap()
            .watch(b"done/", None)
            .unwrap();
        let give_up = tokio::time::Instant::now() + PATIENCE;
        let mut done = BTreeSet::new();
        say(format_args!("waits until worker {i} sees every job done"));
        while done.len() < 60 {
            let batch = tokio::time::timeout_at(give_up, watch.next())
                .await
                .unwrap_or_else(|_| panic!("gave up waiting until worker {i} sees every job done"))
                .expect("the worker is up");
            for change in batch.changes {
                if let Change::Put { key, .. } = change {
                    done.insert(key);
                }
            }
        }
        say(format_args!("worker {i} sees every job done"));
    }
    let sink = sink.lock().unwrap();
    assert_eq!(sink.taken.len(), 60);
    println!("effects offered again and refused: {}", sink.repeats);
}
