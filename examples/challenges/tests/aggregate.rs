//! Scatter-gather: the answer is exact, or names what is missing; parts
//! that overlap while views disagree count once.
#![cfg(unix)]

use noxerve_example_challenges::aggregate::{self, Monoid, Part, Stats};
use noxerve_example_challenges::cluster::{Cluster, on_watch, say};
use noxerve_runtime::Value;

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
    // Each worker is a replica of every reading, so its watch is served
    // by its own copy, and tells when that copy holds every reading.
    for i in 0..4 {
        let mut watch = c
            .worker(i)
            .map(aggregate::READINGS)
            .unwrap()
            .watch(b"", None)
            .unwrap();
        on_watch(
            &format!("worker {i}'s copy to hold every reading"),
            &mut watch,
            |seen| seen.entries.len() == N as usize,
        )
        .await;
    }
    let answer = aggregate::query(c.worker(0)).await.unwrap();
    assert!(answer.missing.is_empty());
    assert_eq!(answer.stats, truth());

    // Worker 3 is cut off. The other three declare it dead and share its
    // readings among themselves; worker 3 declares nobody dead (it is the one
    // cut off), so it still takes its own share. The parts overlap; as keyed
    // parts, each reading still counts once. Summed as statistics, the
    // overlap counts twice.
    c.net.partition(&[&[0, 1, 2], &[3]]);
    c.until_views(&[0, 1, 2]).await;
    c.until_degraded(3).await;
    let mut parts = Vec::new();
    for i in 0..4 {
        parts.push(aggregate::part(c.worker(i)).await.unwrap());
    }
    let keyed = aggregate::gather(parts.clone()).stats();
    assert_eq!(keyed, truth());
    let summed = Stats::reduce(parts.iter().map(Part::stats));
    assert!(summed.count > N as u64, "overlapping parts double count");

    // A worker crashes and the others have not noticed yet: its part is
    // missing, and the answer says so.
    c.net.heal();
    c.crash(2).await;
    say("worker 0 asks every worker for its part");
    let answer = aggregate::query(c.worker(0)).await.unwrap();
    say(format_args!(
        "worker 0 has the answer, {:?} missing",
        answer.missing
    ));
    if answer.missing.is_empty() {
        assert_eq!(answer.stats, truth());
    } else {
        assert_eq!(answer.missing, [c.id(2)]);
        assert!(answer.stats.count < N as u64);
    }
}
