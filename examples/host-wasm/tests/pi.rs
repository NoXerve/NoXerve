//! Hello, world, on a group that grows and loses a worker: `host-wasm`
//! processes host the π service, whose `hello` spreads its chunks over the
//! workers of the group by key. It says the same digits on one worker,
//! which runs every chunk itself, on three and on five, where the chunks
//! go to other workers, and after a worker is killed and the others have
//! dropped it. Each worker logs the chunks it counts, and the test counts
//! those lines.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

mod common;

use common::Running;
use noxerve_runtime::Value;
use noxerve_runtime::client::{Client, Connect};

/// The chunks `hello` draws: enough that every worker of five gets some.
const CHUNKS: i64 = 20;

/// How each worker's log line for a chunk it counts begins, after its id.
const CHUNK: &str = ": chunk ";

/// Packs the π component that the runtime's tests use. Packing reads its
/// laws from the component.
fn package(dir: &Path) -> PathBuf {
    let testdata =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/noxerve-runtime/testdata");
    let src = dir.join("pi");
    std::fs::create_dir(&src).unwrap();
    std::fs::copy(pi_wasm(), src.join("service.wasm")).unwrap();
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

/// How many chunks each worker has counted so far, once they have counted
/// `at_least` in all: every chunk of a `hello` is counted at least once,
/// and a worker logs a chunk before it answers for it.
/// Only a line printed ends a wait.
fn counted(workers: &mut [Running], at_least: usize) -> BTreeMap<u64, usize> {
    loop {
        let seen = common::lines_printed();
        let counts: BTreeMap<u64, usize> = workers
            .iter_mut()
            .map(|w| (w.worker, w.count(CHUNK)))
            .collect();
        if counts.values().sum::<usize>() >= at_least {
            return counts;
        }
        common::next_line(seen);
    }
}

/// The workers that counted chunks between `before` and `after`.
fn counters(before: &BTreeMap<u64, usize>, after: &BTreeMap<u64, usize>) -> Vec<u64> {
    after
        .iter()
        .filter(|(w, n)| **n > before.get(w).copied().unwrap_or(0))
        .map(|(w, _)| *w)
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn pi_says_the_same_digits_on_one_three_and_five_workers() {
    if skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let package = package(dir.path());
    let data = |i: usize| dir.path().join(format!("h{i}"));
    let chunks = CHUNKS as usize;

    // One worker, alone in its group, runs every chunk itself.
    let mut workers = vec![Running::start(&package, &data(1), None)];
    let first = workers[0].addr.clone();
    let said = hello(&first).await;
    eprintln!("one worker: {said}");
    assert!(
        said.starts_with("Hello, world. π ≈ 3.1") && said.ends_with("from 20 chunks."),
        "{said}"
    );
    let mut before = counted(&mut workers, chunks);
    assert_eq!(counters(&BTreeMap::new(), &before), [workers[0].worker]);
    let mut total = before.values().sum::<usize>();

    // Three, then five: the chunks go to the other workers, by key.
    for n in [3, 5] {
        while workers.len() < n {
            let i = workers.len() + 1;
            workers.push(Running::start(&package, &data(i), Some(&first)));
        }
        for w in &mut workers {
            w.until_view(n);
        }
        for i in 0..workers.len() {
            let (addr, worker) = (workers[i].addr.clone(), workers[i].worker);
            assert_eq!(hello(&addr).await, said, "{n} workers, through {worker}");
            total += chunks;
            let after = counted(&mut workers, total);
            let by = counters(&before, &after);
            assert!(
                by.iter().any(|w| *w != worker),
                "{n} workers: every chunk of the call through {worker} ran on it: {after:?}"
            );
            total = after.values().sum();
            before = after;
        }
    }

    // A worker is killed. Once the others have dropped it, π is the same.
    let killed = workers.remove(2);
    let gone = killed.worker;
    killed.kill();
    for w in &mut workers {
        w.until_view(4);
    }
    for w in &workers {
        assert_eq!(hello(&w.addr).await, said, "after {gone} was killed");
    }
}

/// The π component, which CI builds from source and names in
/// `NOXERVE_PI_WASM`; `make testdata` builds it for a local run.
fn pi_wasm() -> std::path::PathBuf {
    std::env::var_os("NOXERVE_PI_WASM")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| panic!("NOXERVE_PI_WASM names no component: `make testdata` builds it"))
}

/// Whether a test of the π component is skipped: it was not built,
/// and the test does not run in CI, where a missing component fails it.
fn skip() -> bool {
    if std::env::var_os("NOXERVE_PI_WASM").is_some() {
        return false;
    }
    assert!(
        std::env::var_os("CI").is_none(),
        "NOXERVE_PI_WASM names no component: CI builds it first"
    );
    eprintln!("skipped: NOXERVE_PI_WASM not set; `make testdata` builds the component");
    true
}
