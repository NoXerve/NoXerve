//! Credentials end to end: workers that admit their group's workers by an
//! admission credential for `admit` and clients by one for `connect`,
//! check the caller credential of every call against the trust set, the
//! functions' access lists and the deployment's policy, pass it on when
//! they forward a call, and refuse what is revoked, for another service,
//! or narrowed away. No clock is read anywhere.

// The tests act as programs do: they wait on the clock.
#![allow(clippy::disallowed_methods)]

use std::sync::Arc;
use std::time::Duration;

use noxerve_runtime::client::{Client, ClientError, Connect, Options};
use noxerve_runtime::credential::{
    Action, Checker, Claims, Credential, IssuerKey, Policy, Restrictions, Revoked, Rule, Target,
    TrustSet,
};
use noxerve_runtime::{
    Credentials, FailureKind, Functions, JoinError, Law, PeerKey, RefusedReason, Reply, Value, Who,
    Worker, WorkerError,
};

const SERVICE: &str = "org.example.ledger";
/// The trust set's revocation epoch. A credential is valid while the epoch
/// stays at or below its own.
const EPOCH: u64 = 7;

fn issuer() -> IssuerKey {
    IssuerKey::from_seed(&[21; 32])
}

fn credentials() -> Credentials {
    Credentials::new(
        TrustSet::new([issuer().public_key()]).at_epoch(EPOCH),
        Policy::new(vec![
            // Workers join; operators connect and call anything.
            Rule::group("workers", Action::Admit, Target::parse(SERVICE).unwrap()),
            Rule::group("ops", Action::Connect, Target::any()),
            Rule::group("ops", Action::Call, Target::any()),
            // Anyone known may connect, and no user may join.
            Rule::group("users", Action::Connect, Target::any()),
        ]),
    )
    .unwrap()
}

fn issue(claims: &Claims) -> Credential {
    Credential::issue(&issuer(), claims).unwrap()
}

/// An admission credential for the worker with `key`, valid one epoch past
/// the trust set's, so that the group stays when the epoch is raised once.
fn admission(key: &PeerKey) -> Vec<u8> {
    let restrictions = Restrictions::none()
        .actions([Action::Admit])
        .targets([Target::parse(SERVICE).unwrap()])
        .peers([key.peer_id().0]);
    issue(
        &Claims::new("worker", EPOCH + 1)
            .groups(["workers"])
            .restrictions(restrictions),
    )
    .to_bytes()
}

/// Each function answers who called it, and where it ran.
fn functions() -> Functions {
    let who = |req: noxerve_runtime::Request| async move {
        let subject = req
            .caller()
            .map_or("nobody".to_string(), |c| c.subject.clone());
        Ok(Reply::new(Value::List(vec![
            Value::Text(subject),
            Value::Int(req.worker.id() as i64),
        ])))
    };
    Functions::new()
        .add_with("ledger.open", Law::ReadOnly, who)
        .add_with("ledger.read", Law::ReadOnly, who)
        .add_with("ledger.post", Law::Once, who)
        .add_with("ledger.audit", Law::ReadOnly, who)
        .access("*", [Who::Authenticated])
        .access("ledger.open", [Who::Anyone])
        .access("ledger.audit", [Who::Subject("auditor".into())])
        // Not listed for anyone: the policy only.
        .access("ledger.post", [])
}

async fn worker(
    credentials: &Credentials,
    credential: Option<Vec<u8>>,
    join: Option<&str>,
) -> Result<Worker, WorkerError> {
    let key = PeerKey::generate().unwrap();
    let credential = credential.unwrap_or_else(|| admission(&key));
    let mut b = Worker::builder(SERVICE)
        .key(key)
        .credential(credential)
        .credentials(credentials.clone())
        .admit_credentials()
        .functions(functions());
    if let Some(at) = join {
        b = b.join(at);
    }
    b.start().await
}

async fn client(at: &str, admission: Vec<u8>) -> Result<Client, ClientError> {
    client_keyed(at, Arc::new(PeerKey::generate().unwrap()), admission).await
}

/// [`client`], with the peer key `key`.
async fn client_keyed(
    at: &str,
    key: Arc<PeerKey>,
    admission: Vec<u8>,
) -> Result<Client, ClientError> {
    let mut c = Client::connect(
        at,
        &Connect {
            key: Some(key),
            credential: admission,
            ..Connect::default()
        },
    )
    .await?;
    // The worker answers once it admitted the hello.
    c.call("ledger.open", vec![]).await?;
    Ok(c)
}

/// Who a call ran for, and on which worker.
async fn who(
    c: &mut Client,
    function: &str,
    options: &Options,
) -> Result<(String, u64), ClientError> {
    let got = c.call_with(function, vec![], &[], options).await?.value;
    let Value::List(items) = got else {
        panic!("a list")
    };
    match &items[..] {
        [Value::Text(s), Value::Int(w)] => Ok((s.clone(), *w as u64)),
        other => panic!("{other:?}"),
    }
}

fn denied(r: Result<(String, u64), ClientError>, why: &str) {
    match r {
        Err(ClientError::Failed(f)) => {
            assert_eq!(f.kind, FailureKind::Denied, "{f}");
            assert!(f.message.contains(why), "{why}: {}", f.message);
        }
        other => panic!("expected denied ({why}), got {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn workers_admit_by_credential_and_check_every_call() {
    let creds = credentials();
    let a = worker(&creds, None, None).await.unwrap();
    let at = a.addrs()[0].clone();

    // Admission: a worker's own admission credential lets it join; a copy
    // bound to another peer, or none, does not.
    let b = worker(&creds, None, Some(&at)).await.unwrap();
    let stolen = admission(&PeerKey::generate().unwrap());
    for (credential, why) in [(stolen, "peer"), (Vec::new(), "admission credential only")] {
        let refused = worker(&creds, Some(credential), Some(&at))
            .await
            .unwrap_err();
        assert!(
            matches!(
                &refused,
                WorkerError::Join(JoinError::Refused { reason: RefusedReason::Denied, message, .. })
                    if message.contains(why)
            ),
            "{why}: {refused}"
        );
    }
    for _ in 0..200 {
        if a.peers().len() == 2 && b.peers().len() == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(a.peers().len(), 2);

    // A user's credential connects, and never joins, since a worker's
    // hello is checked for `admit`, which no rule grants users.
    let user = issue(&Claims::new("erin", EPOCH + 1).groups(["users"])).to_bytes();
    let refused = worker(&creds, Some(user), Some(&at)).await.unwrap_err();
    assert!(
        matches!(
            &refused,
            WorkerError::Join(JoinError::Refused { reason: RefusedReason::Denied, message, .. })
                if message.contains("not permitted")
        ),
        "{refused}"
    );

    // Clients too. A worker's admission credential is for joining, and a
    // client's hello is checked for `connect`, even bound to the client.
    let alice = issue(&Claims::new("alice", EPOCH + 1).groups(["ops"]));
    let bob = issue(&Claims::new("bob", EPOCH).groups(["users"]));
    let key = Arc::new(PeerKey::generate().unwrap());
    let refused = client_keyed(&at, key.clone(), admission(&key)).await;
    assert!(
        matches!(
            &refused,
            Err(ClientError::Refused {
                reason: RefusedReason::Denied,
                message,
            }) if message.contains("restricted to other actions")
        ),
        "{:?}",
        refused.err()
    );
    // Admitted by a credential of its own, which no revocation below
    // touches, since a revoked admission credential would close the
    // connection.
    let carrier = issue(&Claims::new("carrier", EPOCH + 1).groups(["users"]));
    let mut c = client(&at, carrier.to_bytes()).await.unwrap();
    let here = Options::default();

    // Without a caller credential: only what is open to anyone.
    assert_eq!(who(&mut c, "ledger.open", &here).await.unwrap().0, "nobody");
    denied(
        who(&mut c, "ledger.read", &here).await,
        "without a credential",
    );

    // Bob: authenticated, but neither the auditor nor allowed to post.
    c.present(Some(bob.to_bytes()));
    assert_eq!(who(&mut c, "ledger.read", &here).await.unwrap().0, "bob");
    assert_eq!(who(&mut c, "ledger.open", &here).await.unwrap().0, "bob");
    denied(who(&mut c, "ledger.post", &here).await, "subject bob");
    denied(who(&mut c, "ledger.audit", &here).await, "subject bob");

    // Alice: the deployment's policy lets ops call anything.
    c.present(Some(alice.to_bytes()));
    assert_eq!(who(&mut c, "ledger.post", &here).await.unwrap().0, "alice");
    assert_eq!(who(&mut c, "ledger.audit", &here).await.unwrap().0, "alice");

    // A call that another worker runs carries the credential there, which
    // checks it again and sees the same caller.
    let key = (0u32..)
        .map(|i| i.to_be_bytes().to_vec())
        .find(|k| a.place(k, 1) == [b.id()])
        .unwrap();
    let there = Options {
        key: Some(key),
        ..Options::default()
    };
    for _ in 0..3 {
        assert_eq!(
            who(&mut c, "ledger.read", &there).await.unwrap(),
            ("alice".to_string(), b.id())
        );
    }

    // Narrowed by its holder: to reads, or to another service.
    let reads = alice.attenuate(&Restrictions::none().read_only()).unwrap();
    c.present(Some(reads.to_bytes()));
    assert_eq!(who(&mut c, "ledger.read", &here).await.unwrap().0, "alice");
    denied(who(&mut c, "ledger.post", &here).await, "restricted");
    let elsewhere = alice
        .attenuate(&Restrictions::none().targets([Target::parse("org.example.other").unwrap()]))
        .unwrap();
    c.present(Some(elsewhere.to_bytes()));
    denied(who(&mut c, "ledger.read", &here).await, "restricted");
    denied(who(&mut c, "ledger.read", &there).await, "restricted");

    // Revoked by id: the copies with it, at once, on every worker.
    c.present(Some(reads.to_bytes()));
    let mut trust = creds.trust();
    let checker = Checker::new(trust.clone(), Policy::default());
    let scope = Revoked::of(&checker.verify(&alice.to_bytes()).unwrap());
    trust.revoked.insert(alice.id(), scope);
    creds.set_trust(trust.clone()).unwrap();
    denied(who(&mut c, "ledger.read", &here).await, "revoked");
    denied(who(&mut c, "ledger.read", &there).await, "revoked");

    // Revoked by epoch: raising it past bob's own ends bob's credential;
    // the trust set's epoch never goes back.
    c.present(Some(bob.to_bytes()));
    assert_eq!(who(&mut c, "ledger.read", &there).await.unwrap().0, "bob");
    creds.set_trust(trust.clone().at_epoch(EPOCH + 1)).unwrap();
    denied(who(&mut c, "ledger.read", &here).await, "epoch");
    denied(who(&mut c, "ledger.read", &there).await, "epoch");
    assert!(creds.set_trust(trust.at_epoch(EPOCH)).is_err());

    // Forged bytes are refused before anything runs.
    c.present(Some(b"not a credential".to_vec()));
    denied(who(&mut c, "ledger.open", &here).await, "refused");

    c.close().await;
    b.shutdown().await;
    a.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn admission_is_refused_once_the_subjects_floor_passes_its_credential() {
    let creds = credentials();
    let a = worker(&creds, None, None).await.unwrap();
    let at = a.addrs()[0].clone();
    let user = |subject: &str| {
        let claims = Claims::new(subject, EPOCH)
            .groups(["users"])
            .subject_epoch(1);
        issue(&claims).to_bytes()
    };
    let (carol, dave) = (user("carol"), user("dave"));
    let mut c = client(&at, carol.clone()).await.unwrap();
    c.present(Some(carol.clone()));
    let here = Options::default();
    assert_eq!(who(&mut c, "ledger.read", &here).await.unwrap().0, "carol");
    let mut d = client(&at, dave.clone()).await.unwrap();
    d.present(Some(dave));
    assert_eq!(who(&mut d, "ledger.read", &here).await.unwrap().0, "dave");

    // Carol's account changes, and her floor passes her credential's
    // subject epoch. The connection her credential admitted is refused as
    // a hello is, and closes. Until the refusal comes, her calls on it are
    // denied as revoked.
    creds
        .set_trust(creds.trust().with_floor("carol", 2))
        .unwrap();
    // A call answered before the refusal comes is denied as revoked, and
    // the refusal comes after it, with nothing asked.
    let refusal = match who(&mut c, "ledger.read", &here).await {
        Err(ClientError::Failed(f)) => {
            denied(Err(ClientError::Failed(f)), "revoked");
            c.hold_event().await.err()
        }
        other => other.err(),
    };
    match refusal {
        Some(ClientError::Refused {
            reason: RefusedReason::Denied,
            message,
        }) => assert!(message.contains("revoked"), "{message}"),
        // A call sent after the link closed may find it closed first.
        Some(ClientError::Closed | ClientError::Link(_)) => {}
        other => panic!("expected the refusal of the link, got {other:?}"),
    }
    // A new connection with it is refused.
    let refused = client(&at, carol.clone()).await;
    assert!(
        matches!(
            &refused,
            Err(ClientError::Refused {
                reason: RefusedReason::Denied,
                message,
                ..
            }) if message.contains("revoked")
        ),
        "{:?}",
        refused.err()
    );
    // Dave's connection and credential are his own.
    assert_eq!(who(&mut d, "ledger.read", &here).await.unwrap().0, "dave");

    d.close().await;
    a.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn admitting_by_credential_needs_credentials() {
    let refused = Worker::builder(SERVICE)
        .admit_credentials()
        .functions(functions())
        .start()
        .await
        .unwrap_err();
    assert!(refused.to_string().contains("credentials"), "{refused}");
}
