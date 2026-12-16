//! The replicated key-value store: histories of reads, writes and
//! compare-and-sets stay linearizable while workers crash and restart and
//! links drop.
#![cfg(unix)]

use std::sync::Arc;

use noxerve_example_challenges::cluster::{Cluster, eventually};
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
                let ok = kv.put(key, value).await.is_ok();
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
    eventually("some operations", || history.events().len() >= 10).await;
    c.net.sever();
    eventually("more operations", || history.events().len() >= 20).await;
    c.crash(2).await;
    for task in clients {
        let _ = task.await;
    }

    // It comes back with its data; clients run on all three again.
    c.restart(2, true).await;
    c.until_views(&[0, 1, 2]).await;
    let clients = spawn_clients(&c, &history, 10, 10);
    eventually("operations after the restart", || {
        history.events().len() >= 60
    })
    .await;
    c.net.sever_slot(0);
    for task in clients {
        task.await.unwrap();
    }

    history.check().unwrap();
    assert!(history.events().iter().filter(|e| e.ret.is_some()).count() >= 50);
}

/// On each side of a partition, a client swaps the value it read; at most
/// one side may succeed, and every read must see the swap that did.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs replica sets agreed rather than read from each worker's view (planned)"]
async fn a_minority_cannot_swap() {
    let c = Cluster::start(SERVICE, 3, true, |b, _| kv::declare(b)).await;
    let history = Arc::new(History::new());
    let (w0, w1) = (c.worker(0).clone(), c.worker(1).clone());
    let call = history.now();
    kv::Client { worker: &w0 }.put("k", 1).await.unwrap();
    history.record("k", Op::Write(1), call, true);

    c.net.partition(&[&[0], &[1, 2]]);
    c.until_degraded(0).await;
    c.until_views(&[1, 2]).await;
    for (w, new) in [(&w0, 10), (&w1, 20)] {
        let call = history.now();
        let answer = kv::Client { worker: w }.cas("k", Some(1), new).await;
        let op = Op::Cas {
            expect: Some(1),
            new,
            swapped: answer.as_ref().ok().copied(),
        };
        history.record("k", op, call, answer.is_ok());
    }
    for w in [&w0, &w1] {
        let call = history.now();
        if let Ok(v) = kv::get_local(w, "k").await {
            history.record("k", Op::Read(v), call, true);
        }
    }
    history.check().unwrap();
}

/// A replica that missed a write, and one that restarted without its
/// data, form a majority: a read must still return the write.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "a register replica restarted without its data answers before it recovers (planned)"]
async fn a_replica_restarted_without_data_does_not_bring_back_an_old_value() {
    let mut c = Cluster::start(SERVICE, 3, true, |b, _| kv::declare(b)).await;
    let history = Arc::new(History::new());
    let write = |w: Worker, v: i64, h: Arc<History>| async move {
        let call = h.now();
        let ok = kv::Client { worker: &w }.put("k", v).await.is_ok();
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
    c.crash(2).await;
    c.restart(2, false).await;
    c.until_views(&[0, 1, 2]).await;
    c.net.slow(1, Some(std::time::Duration::from_millis(500)));
    let call = history.now();
    let read = kv::get_local(c.worker(0), "k").await.unwrap();
    history.record("k", Op::Read(read), call, true);
    c.net.slow(1, None);
    history.check().unwrap();
}
