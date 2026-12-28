//! The set an epoch request names, which chooses the losses that a replica
//! that does not know the key's set names, and nothing else.

use super::*;

/// Two requests alike but for the set they name leave the replicas of two
/// keys alike, neither of which takes a set, and each reply names the
/// losses of the members of its set alone.
#[tokio::test(flavor = "multi_thread")]
async fn the_set_an_epoch_request_names_changes_no_replica() {
    let worker = crate::Worker::builder("org.example.epoch-set")
        .admit_any()
        .register("r")
        .start()
        .await
        .unwrap();
    let mesh = worker.mesh();
    let this = &mesh.state;
    let lost = |worker, incarnation| Recovered {
        worker,
        incarnation,
    };
    assert!(this.record_losses(mesh, &[lost(8, 3), lost(42, 5)]).await);
    let request = || epoch::EpochRequest::Prepare {
        id: RequestId {
            incarnation: 1,
            op: 1,
            attempt: 0,
        },
        ballot: Epoch {
            number: 2,
            maker: 99,
            incarnation: 1,
            op: 1,
        },
        since: 0,
        bids: 1,
    };
    let (a, b) = (b"a".to_vec(), b"b".to_vec());
    let named_a = this.serve_epoch(mesh, "r", &a, &[7, 8, 9], 99, request());
    let named_a = named_a.await.expect("an answer");
    let named_b = this.serve_epoch(mesh, "r", &b, &[40, 41, 42], 99, request());
    let named_b = named_b.await.expect("an answer");
    assert_eq!(named_a.recovered, [(8, 3)]);
    assert_eq!(named_b.recovered, [(42, 5)]);
    assert_eq!(named_a.answer, named_b.answer);
    let of = |key: &[u8]| this.key_replicas(&("r".to_string(), key.to_vec()));
    let (a, b) = (of(&a), of(&b));
    assert_eq!(a.counter.durable(), b.counter.durable());
    assert!(a.register.set().is_empty() && b.register.set().is_empty());
}
