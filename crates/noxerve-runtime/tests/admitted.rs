//! A client that asks waits for the worker's answer to its hello, over
//! real QUIC links. The wait ends on an event, never on a clock. It ends
//! with the worker's hello for a client it admits, with the refusal and
//! its reason for one it refuses, and with the end of the link when the
//! link ends before either.

use noxerve_runtime::client::{Client, ClientError, Connect};
use noxerve_runtime::net::{Link, QuicLink};
use noxerve_runtime::wire::{self, Frame};
use noxerve_runtime::{Decision, Functions, PeerKey, RefusedReason, Reply, Value, Worker};

const SERVICE: &str = "org.example.admitted";
const PING: &str = "p.ping";

fn ping() -> Functions {
    Functions::new().add(PING, |_| async { Ok(Reply::new(Value::Null)) })
}

async fn connect(worker: &Worker) -> Client {
    Client::connect(&worker.addrs()[0], &Connect::default())
        .await
        .unwrap()
}

/// An admitted client learns so before it calls: the wait ends with the
/// worker's hello, which names its service, and a second wait ends at
/// once with the same answer.
#[tokio::test(flavor = "multi_thread")]
async fn an_admitted_client_is_told_before_it_calls() {
    let worker = Worker::builder(SERVICE)
        .admit_any()
        .listen("quic://127.0.0.1:0")
        .functions(ping())
        .start()
        .await
        .unwrap();
    let mut client = connect(&worker).await;
    // Connecting does not wait, so nothing is read yet.
    assert_eq!(client.service(), None);
    client.admitted().await.unwrap();
    assert_eq!(client.service(), Some(SERVICE));
    client.admitted().await.unwrap();
    client.call(PING, vec![]).await.unwrap();
    client.close().await;
    worker.shutdown().await;
}

/// A refused client learns the refusal and the worker's reason before it
/// calls, and the refusal stays the answer, to a second wait and to a
/// call, after the worker has closed the link.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_client_is_told_why() {
    let worker = Worker::builder(SERVICE)
        .admit(|_| Decision::Deny("not on the list".into()))
        .listen("quic://127.0.0.1:0")
        .functions(ping())
        .start()
        .await
        .unwrap();
    let mut client = connect(&worker).await;
    match client.admitted().await {
        Err(ClientError::Refused { reason, message }) => {
            assert_eq!(reason, RefusedReason::Denied);
            assert!(message.contains("not on the list"), "{message}");
        }
        other => panic!("{other:?}"),
    }
    for again in [
        client.admitted().await,
        client.call(PING, vec![]).await.map(|_| ()),
    ] {
        assert!(
            matches!(
                again,
                Err(ClientError::Refused {
                    reason: RefusedReason::Denied,
                    ..
                })
            ),
            "{again:?}"
        );
    }
    client.close().await;
    worker.shutdown().await;
}

/// A link that ends before any answer ends the wait with that end. The
/// peer here is no worker: it takes the hello and closes the link.
#[tokio::test(flavor = "multi_thread")]
async fn a_link_that_ends_before_an_answer_ends_the_wait() {
    let link = QuicLink::new(&PeerKey::generate().unwrap()).unwrap();
    let listener = link
        .listen(&"quic://127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let addr = listener.local_addr().to_string();
    let options = Connect::default();
    let (accepted, client) = tokio::join!(listener.accept(), Client::connect(&addr, &options));
    let (peer, mut client) = (accepted.unwrap(), client.unwrap());
    let hello = peer.recv().await.unwrap().expect("the client's hello");
    assert!(matches!(wire::decode(&hello), Ok(Frame::Hello(_))));
    peer.close().await;
    match client.admitted().await {
        Err(ClientError::Closed) => {}
        other => panic!("{other:?}"),
    }
    assert_eq!(client.service(), None);
}
