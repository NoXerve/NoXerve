//! Groups whose members have IPv6 addresses, alone and beside members with
//! IPv4 addresses.

// The tests act as programs do: they wait on the clock.
#![allow(clippy::disallowed_methods)]

use std::time::Duration;

use noxerve_runtime::{Value, Worker, WorkerBuilder};

/// Writes `line` to the standard error at once, past the test harness's
/// capture, after the test's name, so that the log of a test that hangs
/// shows what it waits for.
fn say(line: impl std::fmt::Display) {
    use std::io::Write;
    let thread = std::thread::current();
    let name = thread.name().unwrap_or("-");
    let _ = writeln!(std::io::stderr().lock(), "[{name}] {line}");
}

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    say(format_args!("waits until {what}"));
    for _ in 0..400 {
        if done() {
            say(format_args!("saw that {what}"));
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting until {what}");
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
        let count = workers.len();
        until("every worker sees every other", || {
            workers.iter().all(|w| w.peers().len() == count)
        })
        .await;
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
    until("both see each other", || {
        a.peers().len() == 2 && b.peers().len() == 2
    })
    .await;
    b.shutdown().await;
    a.shutdown().await;
}
