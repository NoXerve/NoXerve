//! Workers that start together: one group, whoever comes first, and what a
//! worker does that nobody admits (protocol.md, section 9.7).

// The tests act as programs do: they wait on the clock.
#![allow(clippy::disallowed_methods)]

use std::net::UdpSocket;
use std::time::Duration;

use noxerve_runtime::{
    Decision, Founding, Functions, JoinError, RefusedReason, Reply, Value, Worker, WorkerBuilder,
    WorkerError,
    client::{Client, Connect, Options},
};
use tokio::time::timeout;

/// Far longer than anything here takes: a wait that must end.
const LONG: Duration = Duration::from_secs(60);

/// `N` UDP sockets bound to free ports of the loopback address, and their
/// ports. A worker listens on its socket, so its port stays taken from the
/// bind on: one only free a moment ago could be taken meanwhile, as when a
/// worker that dials binds a port of its own.
fn ports<const N: usize>() -> ([UdpSocket; N], [u16; N]) {
    let sockets: [UdpSocket; N] =
        std::array::from_fn(|_| UdpSocket::bind("127.0.0.1:0").expect("a port"));
    let ports = std::array::from_fn(|i| sockets[i].local_addr().expect("an address").port());
    (sockets, ports)
}

fn addr(port: u16) -> String {
    format!("quic://127.0.0.1:{port}")
}

/// A worker that listens on `socket` and joins through the workers at `at`.
fn worker(socket: UdpSocket, at: &[u16], founding: Founding) -> WorkerBuilder {
    let builder = Worker::builder("org.example.joining")
        .listen_socket(socket)
        .founding(founding)
        .admit_any();
    at.iter().fold(builder, |b, &p| b.join(addr(p)))
}

async fn start(builder: WorkerBuilder) -> Result<Worker, WorkerError> {
    timeout(LONG, builder.start())
        .await
        .expect("the start ends")
}

/// Waits until every one of `workers` sees the others.
async fn one_group(workers: &[&Worker]) {
    let mut all: Vec<u64> = workers.iter().map(|w| w.id()).collect();
    all.sort_unstable();
    timeout(LONG, async {
        while !workers.iter().all(|w| w.peers() == all) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("one group");
}

#[tokio::test(flavor = "multi_thread")]
async fn workers_started_together_form_one_group() {
    for founding in [Founding::Fail, Founding::Wait] {
        let ([a, b, c], all) = ports();
        // Every worker names all three, itself included.
        let (x, y, z) = tokio::join!(
            start(worker(a, &all, Founding::Found)),
            start(worker(b, &all, founding)),
            start(worker(c, &all, founding)),
        );
        let (x, y, z) = (x.unwrap(), y.unwrap(), z.unwrap());
        assert!(x.admitted().is_none());
        assert!(y.admitted().is_some() && z.admitted().is_some());
        one_group(&[&x, &y, &z]).await;
        for w in [x, y, z] {
            w.shutdown().await;
        }
    }
}

/// The founder knows one worker alone, which knows the next: it starts no
/// second group next to the member at the end of the chain.
#[tokio::test(flavor = "multi_thread")]
async fn a_founder_joins_a_group_that_others_lead_to() {
    let ([a, b, c, m], [_, pb, pc, pm]) = ports();
    let member = start(worker(m, &[], Founding::Fail)).await.unwrap();
    let (x, y, z) = tokio::join!(
        start(worker(a, &[pb], Founding::Found)),
        start(worker(b, &[pc], Founding::Wait)),
        start(worker(c, &[pm], Founding::Wait)),
    );
    let (x, y, z) = (x.unwrap(), y.unwrap(), z.unwrap());
    assert!(x.admitted().is_some());
    one_group(&[&member, &x, &y, &z]).await;
    for w in [x, y, z, member] {
        w.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn workers_that_only_wait_for_each_other_fail_and_free_their_addresses() {
    let ([a, b], [pa, pb]) = ports();
    let (x, y) = tokio::join!(
        start(worker(a, &[pb], Founding::Fail)),
        start(worker(b, &[pa], Founding::Fail)),
    );
    for failed in [x.unwrap_err(), y.unwrap_err()] {
        assert!(
            matches!(failed, WorkerError::Join(JoinError::Unreachable { .. })),
            "{failed}"
        );
    }
    // A start that failed has released what it listened on.
    for port in [pa, pb] {
        UdpSocket::bind(("127.0.0.1", port)).expect("the address is free");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_start_that_fails_after_its_join_frees_its_address() {
    let ([a, taken], [pa, second]) = ports();
    let failed = start(worker(a, &[], Founding::Fail).listen(addr(second))).await;
    failed.expect_err("the second address is taken");
    UdpSocket::bind(("127.0.0.1", pa)).expect("the first address is free");
    drop(taken);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_worker_set_to_wait_joins_a_group_that_starts_later() {
    let ([a, b], [pa, _]) = ports();
    let waiting = tokio::spawn(start(worker(b, &[pa], Founding::Wait)));
    // Longer than the attempts that settle the address.
    tokio::time::sleep(Duration::from_secs(12)).await;
    assert!(!waiting.is_finished());
    let founder = start(worker(a, &[], Founding::Fail)).await.unwrap();
    let joined = waiting.await.unwrap().unwrap();
    one_group(&[&founder, &joined]).await;
    joined.shutdown().await;
    founder.shutdown().await;
}

/// A worker believes no report of one it does not admit: to the founder,
/// the other's address is silent.
#[tokio::test(flavor = "multi_thread")]
async fn a_founder_does_not_wait_for_a_worker_it_denies() {
    let ([a, b], [pa, pb]) = ports();
    let stranger = worker(b, &[pa], Founding::Wait).detail("name", "stranger");
    let founder = worker(a, &[pb], Founding::Found).admit(|peer| {
        if peer.detail.contains_key("name") {
            Decision::Deny("a stranger".into())
        } else {
            Decision::Allow
        }
    });
    let (x, y) = tokio::join!(start(founder), start(stranger));
    let refused = y.unwrap_err();
    assert!(
        matches!(
            refused,
            WorkerError::Join(JoinError::Refused {
                reason: RefusedReason::Denied,
                ..
            })
        ),
        "{refused}"
    );
    x.unwrap().shutdown().await;
}

/// What a client sends while the worker joins waits for it to run.
#[tokio::test(flavor = "multi_thread")]
async fn a_client_that_comes_while_a_worker_joins_is_answered() {
    // The socket at `silent` stays bound and never answers.
    let ([a, _silent], [pa, silent]) = ports();
    let functions = Functions::new().add("greeter.greet", |_| async {
        Ok(Reply::new(Value::Text("hello".into())))
    });
    let starting = tokio::spawn(start(
        worker(a, &[silent], Founding::Found).functions(functions),
    ));
    let at = addr(pa);
    let answer = timeout(LONG, async {
        loop {
            if let Ok(mut client) = Client::connect(&at, &Connect::default()).await {
                let options = Options {
                    deadline: LONG,
                    ..Options::default()
                };
                let called = client.call_with("greeter.greet", vec![], &[], &options);
                break called.await.unwrap().value;
            }
        }
    })
    .await
    .expect("an answer");
    assert_eq!(answer, Value::Text("hello".into()));
    starting.await.unwrap().unwrap().shutdown().await;
}
