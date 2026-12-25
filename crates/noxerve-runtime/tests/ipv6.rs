//! Groups whose members have IPv6 addresses, alone and beside members with
//! IPv4 addresses.

use noxerve_runtime::{Event, Value, Worker, WorkerBuilder};
use tokio::sync::broadcast::error::RecvError;

/// Writes `line` to the standard error at once, past the test harness's
/// capture, after the test's name, so that the log of a test that hangs
/// shows what it waits for.
fn say(line: impl std::fmt::Display) {
    use std::io::Write;
    let thread = std::thread::current();
    let name = thread.name().unwrap_or("-");
    let _ = writeln!(std::io::stderr().lock(), "[{name}] {line}");
}

/// Waits until each of `workers` sees `count` workers in its view, all at
/// once: it looks at a worker's view again each time that changes, and
/// says each view it sees.
async fn until_all_see(workers: &[&Worker], count: usize) {
    say(format_args!("waits until each worker sees {count}"));
    while let Some(w) = workers.iter().find(|w| w.peers().len() != count) {
        let mut events = w.events();
        let mut seen = w.peers();
        while seen.len() != count {
            say(format_args!("worker {} sees {seen:?}", w.id()));
            seen = match events.recv().await {
                Ok(Event::ViewChanged(view) | Event::ViewComplete(view)) => view.members().to_vec(),
                Ok(_) | Err(RecvError::Lagged(_)) => w.peers(),
                Err(RecvError::Closed) => panic!("worker {} stopped", w.id()),
            };
        }
    }
    say(format_args!("each worker sees {count}"));
}

fn worker() -> WorkerBuilder {
    Worker::builder("org.example.ipv6")
        .admit_any()
        .replicas(3)
        .register("r")
}

/// Starts a worker on each address, each joining through the one before.
async fn group(listen: [&str; 3]) -> Vec<Worker> {
    let mut workers: Vec<Worker> = Vec::new();
    for addr in listen {
        let mut builder = worker().listen(addr);
        if let Some(last) = workers.last() {
            builder = builder.join(last.addrs()[0].clone());
        }
        say(format_args!("a worker starts on {addr}"));
        let started = builder.start().await.unwrap();
        say(format_args!("a worker started at {:?}", started.addrs()));
        let host = addr.trim_end_matches('0');
        assert!(
            started.addrs()[0].starts_with(host),
            "{:?}",
            started.addrs()
        );
        workers.push(started);
        let all: Vec<&Worker> = workers.iter().collect();
        until_all_see(&all, workers.len()).await;
    }
    workers
}

/// What each member writes, every member reads: each write and read needs a
/// majority, so links between the members in both directions.
async fn each_writes_and_all_read(workers: Vec<Worker>) {
    for (n, writer) in (1..).zip(&workers) {
        let value = Value::Int(n);
        let r = writer.register("r").unwrap();
        say(format_args!("worker {} writes {n}", writer.id()));
        r.put(b"k", &value, vec![]).await.unwrap();
        for reader in &workers {
            say(format_args!("worker {} reads", reader.id()));
            let read = reader.register("r").unwrap().get(b"k").await.unwrap();
            assert_eq!(read.expect("a value").value, value);
        }
    }
    for w in workers {
        say(format_args!("worker {} shuts down", w.id()));
        w.shutdown().await;
    }
    say("every worker shut down");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_group_runs_over_ipv6() {
    each_writes_and_all_read(group(["quic://[::1]:0"; 3]).await).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn members_with_ipv4_and_ipv6_addresses_form_one_group() {
    let listen = ["quic://127.0.0.1:0", "quic://[::1]:0", "quic://127.0.0.1:0"];
    each_writes_and_all_read(group(listen).await).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_worker_on_every_ipv6_address_advertises_a_reachable_one() {
    let any = worker().listen("quic://[::]:0");
    let refused = any.start().await.unwrap_err();
    assert!(refused.to_string().contains("advertise"), "{refused}");

    let any = worker().listen("quic://[::]:0").advertise("quic://[::1]:0");
    let a = any.start().await.unwrap();
    let member = a.addrs()[0].clone();
    assert!(member.starts_with("quic://[::1]:"), "{member}");
    assert!(!member.ends_with(":0"), "{member}");

    let b = worker().join(&member).start().await.unwrap();
    until_all_see(&[&a, &b], 2).await;
    b.shutdown().await;
    a.shutdown().await;
}
