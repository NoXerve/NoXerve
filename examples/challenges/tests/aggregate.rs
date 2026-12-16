//! Scatter-gather: the answer is exact, or names what is missing; parts
//! that overlap while views disagree count once.
#![cfg(unix)]

use noxerve_example_challenges::aggregate::{self, Monoid, Part, Stats};
use noxerve_example_challenges::cluster::{Cluster, eventually_async};
use noxerve_runtime::{Value, Worker};

const SERVICE: &str = "org.example.challenges.aggregate";
const N: i64 = 200;

fn truth() -> Stats {
    Stats::reduce((0..N).map(|v| Stats {
        count: 1,
        sum: v,
        min: v,
        max: v,
    }))
}

async fn copy_holds_all(w: Worker) -> Option<()> {
    let page = w
        .map(aggregate::READINGS)
        .ok()?
        .keys(b"", None, 1000)
        .await
        .ok()?;
    (page.keys.len() == N as usize).then_some(())
}

#[tokio::test(flavor = "multi_thread")]
async fn answers_are_exact_or_say_what_is_missing() {
    // Every worker a replica of every reading, so that each reads its own
    // copy, also when cut off.
    let mut c = Cluster::start(SERVICE, 4, false, |b, _| aggregate::declare(b).replicas(4)).await;
    let readings = c.worker(0).map(aggregate::READINGS).unwrap();
    for v in 0..N {
        readings
            .put(format!("r{v:04}").as_bytes(), &Value::Int(v), vec![])
            .await
            .unwrap();
    }
    for i in 0..4 {
        let w = c.worker(i).clone();
        eventually_async("every copy holds every reading", || {
            copy_holds_all(w.clone())
        })
        .await;
    }
    let answer = aggregate::query(c.worker(0)).await.unwrap();
    assert!(answer.missing.is_empty());
    assert_eq!(answer.stats, truth());

    // Worker 3 is cut off. The others drop it and share every reading
    // among themselves; worker 3, alone, is degraded and accuses nobody, so
    // it keeps its view and still takes the readings it ranks first for.
    // Its part overlaps the others'; as keyed parts, each reading still
    // counts once. Summed as statistics, its readings would count twice.
    c.net.partition(&[&[0, 1, 2], &[3]]);
    c.until_views(&[0, 1, 2]).await;
    let mut parts = Vec::new();
    for i in 0..4 {
        parts.push(aggregate::part(c.worker(i)).await.unwrap());
    }
    let keyed = aggregate::gather(parts.clone()).stats();
    assert_eq!(keyed, truth());
    let summed = Stats::reduce(parts.iter().map(Part::stats));
    assert_eq!(
        summed.count,
        N as u64 + parts[3].stats().count,
        "overlapping parts double count"
    );
    assert!(
        parts[3].stats().count > 0,
        "worker 3 takes a part of its own"
    );

    // A worker crashes and the others have not noticed yet: its part is
    // missing, and the answer says so.
    c.net.heal();
    c.crash(2).await;
    let answer = aggregate::query(c.worker(0)).await.unwrap();
    if answer.missing.is_empty() {
        assert_eq!(answer.stats, truth());
    } else {
        assert_eq!(answer.missing, [c.id(2)]);
        assert!(answer.stats.count < N as u64);
    }
}
