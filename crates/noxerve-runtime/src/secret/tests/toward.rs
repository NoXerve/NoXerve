//! Links toward another service by shared secrets, over real QUIC links.
//! The worker that opens a link proves the secret set for the service it
//! opens it toward, and admits the answer only if it proves that same
//! secret, and only as the callee it dialed. Neither service holds the
//! other's group secret.

use std::sync::Arc;

use noxerve_net::{Link, PeerKey, QuicLink};

use crate::secret::{Grants, PROOF_LABEL, SharedSecret, Side};
use crate::wire::{self, Call, FailureKind, Frame, Hello, LocalHold, LocalHoldOp, RelayOpen};
use crate::{Asked, Decision, Functions, Reply, Value, Worker, WorkerBuilder};

const X: &str = "org.example.x";
const Y: &str = "org.example.y";
const X_GROUP: &[u8] = b"the secret the workers of x share";
const Y_GROUP: &[u8] = b"the secret the workers of y share";
/// The secret y gives the workers of other services, which grants
/// `connect` alone.
const Y_CONNECT: &[u8] = b"the secret y gives those that call it";
/// The secret x gives its clients, which grants `connect` alone.
const X_CLIENTS: &[u8] = b"the secret x gives its clients";

fn secret(bytes: &[u8]) -> SharedSecret {
    SharedSecret::new(bytes).unwrap()
}

/// A worker of y, which admits its group by its own secret and others by
/// the one it gives them.
async fn y() -> Worker {
    Worker::builder(Y)
        .listen("quic://127.0.0.1:0")
        .shared_secret(secret(Y_GROUP), Grants::ADMIT)
        .shared_secret(secret(Y_CONNECT), Grants::CONNECT)
        .admit_shared_secret()
        .functions(Functions::new().add("y.ping", |_| async { Ok(Reply::new(Value::Null)) }))
        .start()
        .await
        .unwrap()
}

/// A worker of x, which admits its group by its own secret and its
/// clients by theirs.
fn x() -> WorkerBuilder {
    Worker::builder(X)
        .listen("quic://127.0.0.1:0")
        .shared_secret(secret(X_GROUP), Grants::ADMIT)
        .shared_secret(secret(X_CLIENTS), Grants::CONNECT)
        .admit_shared_secret()
        .functions(Functions::new().add("x.ping", |_| async { Ok(Reply::new(Value::Null)) }))
}

/// A worker of x given y's connect secret reaches a worker of y and calls
/// it; one without it proves nothing toward y and is refused.
#[tokio::test(flavor = "multi_thread")]
async fn a_worker_reaches_another_service_by_its_connect_secret() {
    let b = y().await;
    let a = x().connect_secret(Y, secret(Y_CONNECT)).start().await;
    let a = a.unwrap();
    let link = a.mesh().dial_service(&b.addrs()[0], Y).await.unwrap();
    let deadline = a.mesh().driver.deadline(crate::mesh::CALL_DEADLINE);
    let answer = link.call_any("y.ping", Vec::new(), Vec::new(), None, deadline, None);
    let answer = answer.await;
    assert!(matches!(answer, Ok((Value::Null, _))), "{:?}", answer.err());

    let c = x().start().await.unwrap();
    let refused = c.mesh().dial_service(&b.addrs()[0], Y).await;
    assert!(refused.is_err(), "a worker that proved nothing reached y");
    for w in [a, b, c] {
        w.shutdown().await;
    }
}

/// A link toward one service is lent to no dial toward another, also at
/// the same address, so that a stale address listed for one service never
/// leads a call to a worker of another over the link.
#[tokio::test(flavor = "multi_thread")]
async fn a_link_toward_one_service_is_lent_to_no_other() {
    let b = y().await;
    let a = x().connect_secret(Y, secret(Y_CONNECT)).start().await;
    let a = a.unwrap();
    let at = &b.addrs()[0];
    let link = a.mesh().dial_service(at, Y).await.unwrap();
    let again = a.mesh().dial_service(at, Y).await.unwrap();
    assert!(
        Arc::ptr_eq(&link, &again),
        "a second dial toward y opened another link"
    );
    let other = a.mesh().dial_service(at, "org.example.w").await;
    assert!(
        other.is_err(),
        "a dial toward w took the link to a worker of y"
    );
    a.shutdown().await;
    b.shutdown().await;
}

/// The worker that dialed admits an answer only if it proves the secret
/// the worker proved there and names the service it dialed, and then
/// only as the callee. An answer that proves y's group secret, or the
/// secret x gives its clients, or that names another service, is
/// refused. The right answer is admitted, and the callee's call to the
/// worker is refused, since it is no caller of x.
#[tokio::test(flavor = "multi_thread")]
async fn an_answer_admits_only_the_callee_that_proves_the_secret() {
    let key = PeerKey::generate().unwrap();
    let quic = QuicLink::new(&key).unwrap();
    let listener = quic.listen(&"quic://127.0.0.1:0".parse().unwrap()).await;
    let listener = listener.unwrap();
    let at = listener.local_addr().to_string();
    let cases = [
        (Y_GROUP, Y, false),
        (X_CLIENTS, Y, false),
        (Y_CONNECT, "org.example.w", false),
        (Y_CONNECT, Y, true),
    ];
    for (answers, names, admitted) in cases {
        // A worker of its own for each answer, since one that was refused
        // at an address does not dial it again at once.
        let a = x().connect_secret(Y, secret(Y_CONNECT)).start().await;
        let a = a.unwrap();
        // It poses as a worker of `names`, and answers with a proof of
        // `answers`.
        let pose = async {
            let conn = listener.accept().await.unwrap();
            let first = wire::decode(&conn.recv().await.unwrap().unwrap()).unwrap();
            let Frame::Hello(theirs) = &first else {
                panic!("the worker's first frame is {first:?}");
            };
            let exported = conn.export(PROOF_LABEL).unwrap();
            let proved = secret(Y_CONNECT).proof(&exported, Side::Opened, &conn.peer_id());
            assert_eq!(theirs.proof, proved, "it proved another secret toward y");
            let proof = secret(answers).proof(&exported, Side::Accepted, &key.peer_id());
            let answer = Hello {
                service: Some(names.into()),
                digest: Some(String::new()),
                listen: Some(at.clone()),
                incarnation: Some(1),
                proof: proof.to_vec(),
                ..Hello::client()
            };
            let bytes = wire::encode(&Frame::Hello(answer)).unwrap();
            conn.send(bytes).await.unwrap();
            conn
        };
        let (dialed, conn) = tokio::join!(a.mesh().dial_service(&at, Y), pose);
        let shown = String::from_utf8_lossy(answers);
        assert_eq!(
            dialed.is_ok(),
            admitted,
            "an answer of {names} that proves {shown:?}"
        );
        if admitted {
            let call = Call {
                id: 1,
                function: "x.ping".into(),
                args: Vec::new(),
                callables: Vec::new(),
                key: None,
                deadline_ms: 10_000,
                idempotent: false,
                any: false,
                credential: None,
                credential_ref: None,
                caller_peer: None,
                request: None,
                root: None,
                mark: None,
            };
            conn.send(wire::encode(&Frame::Call(call)).unwrap())
                .await
                .unwrap();
            let reply = loop {
                let bytes = conn.recv().await.unwrap().expect("the link closed");
                if let Frame::Reply(reply) = wire::decode(&bytes).unwrap() {
                    break reply;
                }
            };
            assert!(
                matches!(&reply.result, Err(f) if f.kind == FailureKind::Denied),
                "the callee's call was answered {:?}",
                reply.result
            );
            // Nor does it ask for a hold or a relayed stream. Nothing
            // answers either, up to the end of the link.
            let hold = LocalHold {
                id: 2,
                name: "h".into(),
                op: LocalHoldOp::Try,
            };
            let open = RelayOpen {
                stream: 1,
                to: vec![7; 32],
                from: key.peer_id().0.to_vec(),
                hops: 1,
            };
            for frame in [Frame::LocalHold(hold), Frame::RelayOpen(open)] {
                conn.send(wire::encode(&frame).unwrap()).await.unwrap();
            }
            let rest = async {
                let mut answered = Vec::new();
                while let Ok(Some(bytes)) = conn.recv().await {
                    let frame = wire::decode(&bytes).unwrap();
                    let answers = matches!(
                        frame,
                        Frame::LocalHoldReply(_) | Frame::RelayOpened(_) | Frame::RelayRefused(_)
                    );
                    if answers {
                        answered.push(frame);
                    }
                }
                answered
            };
            let (_, answered) = tokio::join!(a.shutdown(), rest);
            assert!(answered.is_empty(), "the callee was answered {answered:?}");
            continue;
        }
        a.shutdown().await;
    }
}

/// A worker that proves no secret toward a service sees `None` for the
/// answer's secret, not a refusal, so that its decision can admit the
/// callee by other means, such as an admission credential.
#[tokio::test(flavor = "multi_thread")]
async fn a_callee_of_a_worker_that_proved_nothing_is_decided_by_other_means() {
    let b = Worker::builder(Y).listen("quic://127.0.0.1:0").admit_any();
    let b = b.start().await.unwrap();
    let a = Worker::builder(X)
        .listen("quic://127.0.0.1:0")
        .shared_secret(secret(X_GROUP), Grants::ADMIT)
        .admit(|p| match (p.asked, p.shared_secret) {
            (Asked::Callee, None) => Decision::Allow,
            (Asked::Callee, proved) => Decision::Deny(format!("the callee proved {proved:?}")),
            (_, Some(true)) => Decision::Allow,
            _ => Decision::Deny("not admitted".into()),
        })
        .start()
        .await
        .unwrap();
    let dialed = a.mesh().dial_service(&b.addrs()[0], Y).await;
    assert!(dialed.is_ok(), "{:?}", dialed.err());
    a.shutdown().await;
    b.shutdown().await;
}

/// A link opened toward a named service is admitted only from a worker
/// whose hello names that service, whatever it proves or presents, here an
/// admission credential the worker that dialed admits by. A link opened
/// toward no named service, as to a service manager known by its address
/// alone, is decided by the credential.
#[tokio::test(flavor = "multi_thread")]
async fn an_answer_of_another_service_than_the_one_dialed_is_refused() {
    use crate::Credentials;
    use crate::credential::{
        Action, Claims, Credential, IssuerKey, Policy, Restrictions, Rule, Target, TrustSet,
    };

    let issuer = IssuerKey::from_seed(&[21; 32]);
    let rules = vec![Rule::group("callers", Action::Connect, Target::any())];
    let trust = TrustSet::new([issuer.public_key()]).at_epoch(7);
    let credentials = Credentials::new(trust, Policy::new(rules)).unwrap();
    let key = PeerKey::generate().unwrap();
    let restrictions = (Restrictions::none().actions([Action::Connect])).peers([key.peer_id().0]);
    let claims = Claims::new("callee", 8)
        .groups(["callers"])
        .restrictions(restrictions);
    let credential = Credential::issue(&issuer, &claims).unwrap().to_bytes();
    let quic = QuicLink::new(&key).unwrap();
    let listener = quic.listen(&"quic://127.0.0.1:0".parse().unwrap()).await;
    let listener = listener.unwrap();
    let at = listener.local_addr().to_string();
    let w = "org.example.w";
    for (toward, names, admitted) in [(Some(Y), w, false), (Some(Y), Y, true), (None, w, true)] {
        let a = Worker::builder(X)
            .listen("quic://127.0.0.1:0")
            .credentials(credentials.clone())
            .admit_credentials();
        let a = a.start().await.unwrap();
        // It poses as a worker of `names`, with the credential.
        let pose = async {
            let conn = listener.accept().await.unwrap();
            conn.recv().await.unwrap().unwrap();
            let answer = Hello {
                service: Some(names.into()),
                digest: Some(String::new()),
                listen: Some(at.clone()),
                incarnation: Some(1),
                credential: credential.clone(),
                ..Hello::client()
            };
            let bytes = wire::encode(&Frame::Hello(answer)).unwrap();
            conn.send(bytes).await.unwrap();
            conn
        };
        let dial = async {
            match toward {
                Some(service) => a.mesh().dial_service(&at, service).await,
                None => a.mesh().dial(&at).await,
            }
        };
        let (dialed, _conn) = tokio::join!(dial, pose);
        let shown = format!("{:?}", dialed.as_ref().err());
        assert_eq!(
            dialed.is_ok(),
            admitted,
            "toward {toward:?}, of {names}: {shown}"
        );
        a.shutdown().await;
    }
}
