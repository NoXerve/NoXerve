//! Hello, world, on a group that grows and loses a worker: `host-wasm`
//! processes host the π service, whose `hello` spreads its chunks over the
//! workers of the group by key. It says the same digits on one worker,
//! which runs every chunk itself, on three and on five, and after a worker
//! is killed and the others have dropped it.

use std::path::{Path, PathBuf};
use std::time::Duration;

mod common;

use common::Running;
use noxerve_runtime::Value;
use noxerve_runtime::client::{Client, Connect};

/// The chunks `hello` draws: enough that every worker of five gets some.
const CHUNKS: i64 = 20;

/// How long the others may take to drop a killed worker from their views:
/// `4 + 4 × max(1, log10 n) + 4 × ceil(log10 n)` membership rounds of one
/// second, with `n = 5` (docs/placement.md).
const FAILURE_BOUND: Duration = Duration::from_secs(12);

/// How long a group may take to see a worker that joins.
const JOIN: Duration = Duration::from_secs(30);

/// Packs the π component that the runtime's tests use. Packing reads its
/// laws from the component.
fn package(dir: &Path) -> PathBuf {
    let testdata =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/noxerve-runtime/testdata");
    let src = dir.join("pi");
    std::fs::create_dir(&src).unwrap();
    std::fs::copy(testdata.join("pi.wasm"), src.join("service.wasm")).unwrap();
    std::fs::copy(testdata.join("pi.toml"), src.join("manifest.toml")).unwrap();
    noxerve_pkg::pack(&src, &dir.join("dist")).unwrap()
}

/// What `pi.hello` says, through the worker at `addr`.
async fn hello(addr: &str) -> String {
    let mut c = Client::connect(addr, &Connect::default()).await.unwrap();
    let r = c
        .call_with(
            "pi.hello",
            vec![Value::Int(CHUNKS)],
            &[],
            &Default::default(),
        )
        .await
        .unwrap();
    c.close().await;
    match r.value {
        Value::Map(m) => match m.get("ok") {
            Some(Value::Text(said)) => said.clone(),
            _ => panic!("pi.hello failed: {m:?}"),
        },
        other => panic!("pi.hello returns a result: {other:?}"),
    }
}

/// Waits until every worker of `workers` sees `n` workers in its view.
fn every_view_has(workers: &mut [Running], n: usize, wait: Duration) {
    for w in workers {
        w.forget();
        w.expect(&format!("event: {n} worker(s) in view"), wait);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn pi_says_the_same_digits_on_one_three_and_five_workers() {
    let dir = tempfile::tempdir().unwrap();
    let package = package(dir.path());
    let data = |i: usize| dir.path().join(format!("h{i}"));

    // One worker, alone in its group, runs every chunk itself.
    let mut workers = vec![Running::start(&package, &data(1), None)];
    let first = workers[0].addr.clone();
    let said = hello(&first).await;
    eprintln!("one worker: {said}");
    assert!(
        said.starts_with("Hello, world. π ≈ 3.1") && said.ends_with("from 20 chunks."),
        "{said}"
    );

    // Three, then five: the chunks go to the other workers, by key.
    for n in [3, 5] {
        while workers.len() < n {
            let i = workers.len() + 1;
            let w = Running::start(&package, &data(i), Some(&first));
            workers.push(w);
        }
        every_view_has(&mut workers, n, JOIN);
        for w in &workers {
            assert_eq!(
                hello(&w.addr).await,
                said,
                "{n} workers, through {}",
                w.worker
            );
        }
    }

    // A worker is killed. Once the others have dropped it, π is the same.
    let killed = workers.remove(2);
    let gone = killed.worker;
    killed.kill();
    every_view_has(&mut workers, 4, FAILURE_BOUND);
    for w in &workers {
        assert_eq!(hello(&w.addr).await, said, "after {gone} was killed");
    }
}
