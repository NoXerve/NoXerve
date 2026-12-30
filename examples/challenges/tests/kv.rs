//! The replicated key-value store: histories of reads, writes and
//! compare-and-sets stay linearizable while workers crash and restart and
//! links drop.
#![cfg(unix)]

use std::sync::Arc;

use noxerve_example_challenges::cluster::{Cluster, on_news, say};
use noxerve_example_challenges::history::{History, Op};
use noxerve_example_challenges::kv::{self, Client};
use noxerve_runtime::Worker;

const SERVICE: &str = "org.example.challenges.kv";

/// A small seeded generator, so a run can be repeated.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }
}

/// One client: `ops` random operations on keys `a` and `b` through
/// `worker`, recorded in `history`. Values are unique per client and op.
async fn client(worker: Worker, history: Arc<History>, id: i64, ops: i64) {
    let kv = Client { worker: &worker };
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15 ^ id as u64);
    let mut last = None;
    for n in 0..ops {
        let key = if rng.below(2) == 0 { "a" } else { "b" };
        let value = id * 1000 + n;
        let call = history.now();
        match rng.below(3) {
            0 => match kv.get(key).await {
                Ok(v) => {
                    last = v;
                    history.record(key, Op::Read(v), call, true);
                }
                Err(_) => history.record(key, Op::Read(None), call, false),
            },
            1 => {
                let ok = kv.put(key, value, &format!("c{id}-{n}")).await.is_ok();
                history.record(key, Op::Write(value), call, ok);
            }
            _ => {
                let answer = kv.cas(key, last, value).await;
                let op = Op::Cas {
                    expect: last,
                    new: value,
                    swapped: answer.as_ref().ok().copied(),
                };
                history.record(key, op, call, answer.is_ok());
            }
        }
    }
}

fn spawn_clients(
    c: &Cluster,
    history: &Arc<History>,
    first: i64,
    ops: i64,
) -> Vec<tokio::task::JoinHandle<()>> {
    c.live()
        .into_iter()
        .enumerate()
        .map(|(n, i)| {
            let (w, h) = (c.worker(i).clone(), history.clone());
            tokio::spawn(client(w, h, first + n as i64, ops))
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn linearizable_through_crashes_restarts_and_lost_links() {
    let mut c = Cluster::start(SERVICE, 3, true, |b, _| kv::declare(b)).await;
    let history = Arc::new(History::new());

    // Clients run while links drop and a worker crashes.
    let clients = spawn_clients(&c, &history, 1, 15);
    let recorded = |n: usize| {
        let history = history.clone();
        move || history.events().len() >= n
    };
    on_news("some operations", &history.news, recorded(10)).await;
    c.net.sever();
    on_news("more operations", &history.news, recorded(20)).await;
    c.crash(2).await;
    for task in clients {
        let _ = task.await;
    }

    // It comes back with its data; clients run on all three again.
    c.restart(2, true).await;
    c.until_views(&[0, 1, 2]).await;
    let clients = spawn_clients(&c, &history, 10, 10);
    on_news("operations after the restart", &history.news, recorded(60)).await;
    c.net.sever_slot(0);
    for task in clients {
        task.await.unwrap();
    }

    history.check().unwrap();
    assert!(history.events().iter().filter(|e| e.ret.is_some()).count() >= 50);
}

/// Compares-and-sets `key` through `worker`'s own register handle, and
/// records it.
async fn cas_local(worker: &Worker, history: &History, key: &str, expect: i64, new: i64) -> bool {
    let call = history.now();
    let register = worker.register(kv::KV).unwrap();
    let (expected, value) = (
        noxerve_runtime::Value::Int(expect),
        noxerve_runtime::Value::Int(new),
    );
    let answer = register
        .compare_and_set(key.as_bytes(), Some(&expected), Some(&value), vec![])
        .await
        .map(|swap| matches!(swap, noxerve_runtime::Swap::Done));
    let op = Op::Cas {
        expect: Some(expect),
        new,
        swapped: answer.as_ref().ok().copied(),
    };
    history.record(key, op, call, answer.is_ok());
    answer == Ok(true)
}

/// Writes `value` to `key` through `worker`, and records it.
async fn put_local(worker: &Worker, history: &History, key: &str, value: i64) {
    let call = history.now();
    let ok = worker
        .register(kv::KV)
        .unwrap()
        .put(key.as_bytes(), &noxerve_runtime::Value::Int(value), vec![])
        .await
        .is_ok();
    history.record(key, Op::Write(value), call, ok);
    assert!(ok, "write {key} = {value}");
}

/// A worker cut off alone keeps its view, so the replica set it computes
/// still has all three workers: it cannot swap. The other two, whose views
/// drop it, swap; every read afterwards sees their swap.
#[tokio::test(flavor = "multi_thread")]
async fn a_minority_cannot_swap() {
    let c = Cluster::start(SERVICE, 3, true, |b, _| kv::declare(b)).await;
    let history = Arc::new(History::new());
    let (w0, w1) = (c.worker(0).clone(), c.worker(1).clone());
    put_local(&w0, &history, "k", 1).await;

    c.net.partition(&[&[0], &[1, 2]]);
    c.until_degraded(0).await;
    c.until_views(&[1, 2]).await;
    let (alone, pair) = tokio::join!(
        cas_local(&w0, &history, "k", 1, 10),
        cas_local(&w1, &history, "k", 1, 20),
    );
    assert!(!alone, "the worker cut off alone swapped");
    assert!(
        pair,
        "the pair, a majority of the key's replicas, did not swap"
    );

    c.net.heal();
    c.until_views(&[0, 1, 2]).await;
    for w in [&w0, &w1] {
        let call = history.now();
        let read = kv::get_local(w, "k").await.unwrap();
        history.record("k", Op::Read(read), call, true);
        assert_eq!(read, Some(20));
    }
    history.check().unwrap();
}

/// Five workers, three replicas per key, split 2 | 3. Whatever either
/// side's view becomes, for each key exactly the side that holds a
/// majority of the key's replica set, pinned when the key was first
/// written, swaps: the side of three, a majority of the workers, never
/// swaps a key whose set has two replicas on the other side, and the side
/// of two swaps those.
#[tokio::test(flavor = "multi_thread")]
async fn only_a_majority_of_the_agreed_replica_set_swaps() {
    const KEYS: i64 = 24;
    let c = Cluster::start(SERVICE, 5, true, |b, _| kv::declare(b)).await;
    let history = Arc::new(History::new());
    let keys: Vec<String> = (0..KEYS).map(|k| format!("k{k}")).collect();
    let (two, three) = (c.worker(0).clone(), c.worker(2).clone());
    for key in &keys {
        put_local(&three, &history, key, 1).await;
    }

    c.net.partition(&[&[0, 1], &[2, 3, 4]]);
    let tasks: Vec<_> = keys
        .iter()
        .map(|key| {
            let (two, three) = (two.clone(), three.clone());
            let (history, key) = (history.clone(), key.clone());
            tokio::spawn(async move {
                tokio::join!(
                    cas_local(&two, &history, &key, 1, 2),
                    cas_local(&three, &history, &key, 1, 3),
                )
            })
        })
        .collect();
    let mut swaps = Vec::new();
    for task in tasks {
        swaps.push(task.await.unwrap());
    }
    for (key, (by_two, by_three)) in keys.iter().zip(&swaps) {
        assert!(!(*by_two && *by_three), "{key}: both sides swapped");
        assert!(*by_two || *by_three, "{key}: neither side swapped");
    }
    let won_by_two = swaps.iter().filter(|(by_two, _)| *by_two).count();
    assert!(
        won_by_two > 0 && won_by_two < keys.len(),
        "the side of two swapped {won_by_two} of {} keys",
        keys.len()
    );

    c.net.heal();
    c.until_views(&[0, 1, 2, 3, 4]).await;
    for (key, (by_two, _)) in keys.iter().zip(&swaps) {
        let call = history.now();
        let read = kv::get_local(&two, key).await.unwrap();
        history.record(key, Op::Read(read), call, true);
        assert_eq!(read, Some(if *by_two { 2 } else { 3 }), "{key}");
    }
    history.check().unwrap();
}

/// A replica that missed a write, and one that restarted without its
/// data, form a majority: a read must still return the write.
#[tokio::test(flavor = "multi_thread")]
async fn a_replica_restarted_without_data_does_not_bring_back_an_old_value() {
    let mut c = Cluster::start(SERVICE, 3, true, |b, _| kv::declare(b)).await;
    let history = Arc::new(History::new());
    let write = |w: Worker, v: i64, h: Arc<History>| async move {
        let call = h.now();
        let ok = kv::Client { worker: &w }
            .put("k", v, &format!("w{v}"))
            .await
            .is_ok();
        h.record("k", Op::Write(v), call, ok);
    };
    write(c.worker(0).clone(), 1, history.clone()).await;
    // Worker 0 misses the second write.
    c.net.isolate(0);
    let w1 = c.worker(1).register(kv::KV).unwrap();
    let call = history.now();
    w1.put(b"k", &noxerve_runtime::Value::Int(2), vec![])
        .await
        .unwrap();
    history.record("k", Op::Write(2), call, true);
    c.net.heal();
    // Worker 2 loses its disk; worker 1 is slow, so 0 and 2 answer first.
    // A worker that starts without state learns every key's pin before
    // its replicas answer, and it is slowed once that is done and its
    // links are open: the read is about who answers first, not about
    // catching up or opening links to a slow worker.
    c.crash(2).await;
    c.restart(2, false).await;
    c.until_views(&[0, 1, 2]).await;
    eventually("worker 2 learned the pins", || {
        !c.worker(2).is_catching_up()
    })
    .await;
    c.net.until_linked(1, 0).await;
    c.net.until_linked(1, 2).await;
    c.net.slow(1, Some(std::time::Duration::from_millis(500)));
    let call = history.now();
    let read = kv::get_local(c.worker(0), "k").await.unwrap();
    history.record("k", Op::Read(read), call, true);
    c.net.slow(1, None);
    history.check().unwrap();
}

/// A write's id is taken once across workers, crashes and retries: a copy
/// of an earlier write that arrives after a later write, on another
/// worker, answers with the earlier write's outcome instead of running
/// again, so it does not bring the earlier value back; and so does a copy
/// sent after the worker that ran the write crashed and restarted.
#[tokio::test(flavor = "multi_thread")]
async fn a_write_id_is_taken_once_across_workers_and_restarts() {
    let mut c = Cluster::start(SERVICE, 3, true, |b, _| kv::declare(b)).await;
    let put = |c: &Cluster, i: usize, v: i64, write: &'static str| {
        let w = c.worker(i).clone();
        async move {
            say(format_args!("{write} of {v} through worker {i}"));
            kv::Client { worker: &w }
                .put("k", v, write)
                .await
                .unwrap_or_else(|f| panic!("{write} through {i}: {f}"));
            say(format_args!("{write} through worker {i} returned"));
        }
    };
    let read = |c: &Cluster, i: usize| {
        let w = c.worker(i).clone();
        async move {
            say(format_args!("a read through worker {i}"));
            let v = kv::Client { worker: &w }.get("k").await.unwrap();
            say(format_args!("the read through worker {i} returned {v:?}"));
            v
        }
    };
    put(&c, 0, 1, "write-1").await;
    put(&c, 1, 2, "write-2").await;
    // A copy of write 1, through another worker: answered, not run.
    put(&c, 2, 1, "write-1").await;
    assert_eq!(read(&c, 0).await, Some(2));
    // The worker that wrote first crashes and comes back; another copy of
    // write 1 still does not run.
    c.crash(0).await;
    c.restart(0, true).await;
    c.until_views(&[0, 1, 2]).await;
    put(&c, 1, 1, "write-1").await;
    assert_eq!(read(&c, 2).await, Some(2));
    // A new write id is a new write.
    put(&c, 0, 3, "write-3").await;
    assert_eq!(read(&c, 1).await, Some(3));
}
