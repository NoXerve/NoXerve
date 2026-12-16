//! Work distribution: every job done, its effect taken once, through a
//! crash, a restart without data, and a partition.
#![cfg(unix)]

use std::sync::{Arc, Mutex};

use noxerve_example_challenges::cluster::{Cluster, eventually, eventually_async};
use noxerve_example_challenges::jobs::{self, Sink};

const SERVICE: &str = "org.example.challenges.jobs";

#[tokio::test(flavor = "multi_thread")]
async fn every_job_is_done_once_in_effect() {
    let mut c = Cluster::start(SERVICE, 4, false, |b, _| jobs::declare(b)).await;
    let sink = Arc::new(Mutex::new(Sink::default()));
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
    eventually("the first jobs done", taken(20)).await;

    // A worker crashes with jobs submitted and not yet looked at; the
    // others take its share once the view changes.
    c.net.isolate(3);
    submit(&c, 1, 20..40).await;
    c.crash(3).await;
    eventually("the jobs of the crashed worker done", taken(40)).await;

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
    eventually("jobs done on both sides", taken(60)).await;

    // Every worker comes to know that every job is done.
    let done = |w: noxerve_runtime::Worker| async move {
        let page = w
            .map(jobs::JOBS)
            .unwrap()
            .keys(b"done/", None, 1000)
            .await
            .unwrap();
        (page.keys.len() == 60).then_some(())
    };
    for i in 0..4 {
        let w = c.worker(i).clone();
        eventually_async("every job marked done everywhere", || done(w.clone())).await;
    }
    let sink = sink.lock().unwrap();
    assert_eq!(sink.taken.len(), 60);
    println!("effects offered again and refused: {}", sink.repeats);
}
