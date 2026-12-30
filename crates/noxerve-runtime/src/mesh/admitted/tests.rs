//! Links admitted by an admission credential, of a worker of the
//! receiver's own group by `admit` and of any other peer by `connect`,
//! decided about again when the trust set or the
//! policy changes, and closed when refused. Every wait is on an event,
//! never on the clock.

use noxerve_credential::{Action, Claims, Credential, IssuerKey, Policy, Restrictions, Rule};
use noxerve_credential::{Target, TrustSet};

use super::*;
use crate::mesh::pool::tests::{closes, on};
use crate::mesh::tests::{Fed, alone_checking, alone_checking_by, hello_of, link_adopted};
use crate::worker::{Admit, Asked, Presented};

const SERVICE: &str = "org.example.starts";
/// The trust set's revocation epoch.
const EPOCH: u64 = 7;
/// A worker's credential, restricted to joining.
const ADMIT: Option<&[Action]> = Some(&[Action::Admit]);
/// A client's credential, restricted to connecting.
const CONNECT: Option<&[Action]> = Some(&[Action::Connect]);

fn issuer() -> IssuerKey {
    IssuerKey::from_seed(&[31; 32])
}

/// Workers join, and users connect when `users`.
fn policy(users: bool) -> Policy {
    let mut rules = vec![Rule::group(
        "workers",
        Action::Admit,
        Target::parse(SERVICE).unwrap(),
    )];
    if users {
        rules.push(Rule::group("users", Action::Connect, Target::any()));
    }
    Policy::new(rules)
}

fn credentials() -> Credentials {
    Credentials::new(
        TrustSet::new([issuer().public_key()]).at_epoch(EPOCH),
        policy(true),
    )
    .unwrap()
}

/// A peer that said hello with an admission credential of `subject`, in
/// `group`, bound to its peer ID, restricted to `actions` if any, valid to
/// the epoch `epoch`, at the subject epoch 1, in `hello`.
struct Peer {
    fed: Arc<Fed>,
    link: Arc<Link>,
    /// Kept, since the link ends when it goes.
    _tx: mpsc::UnboundedSender<Bytes>,
}

fn peer(
    mesh: &Arc<Mesh>,
    (subject, group): (&str, &str),
    epoch: u64,
    mut hello: Hello,
    actions: Option<&[Action]>,
) -> Peer {
    let id = PeerKey::generate().unwrap().peer_id();
    let mut restrictions = Restrictions::none().peers([id.0]);
    if let Some(actions) = actions {
        restrictions = restrictions.actions(actions.iter().copied());
    }
    let claims = Claims::new(subject, epoch)
        .groups([group])
        .subject_epoch(1)
        .restrictions(restrictions);
    hello.credential = Credential::issue(&issuer(), &claims).unwrap().to_bytes();
    // A refused hello may take the link out of the mesh's links at once.
    let (fed, tx, link) = link_adopted(mesh, id, hello, (true, None));
    Peer { fed, link, _tx: tx }
}

/// The hello of a worker of another service, listening or not.
fn other(listens: bool) -> Hello {
    let mut hello = hello_of(1);
    hello.service = Some("org.example.other".into());
    if !listens {
        hello.listen = None;
    }
    hello
}

/// Waits until the hello of `peer` is decided, and says whether it was
/// admitted.
async fn greeted(peer: &Peer) -> bool {
    let mut greeted = peer.link.greeted.subscribe();
    let decided = greeted.wait_for(Option::is_some).await.unwrap();
    *decided == Some(true)
}

/// Whether `peer` is admitted now, and its link open.
fn admitted(peer: &Peer) -> bool {
    peer.link.is_admitted() && !peer.fed.closed.load(Ordering::Relaxed)
}

/// Waits until `peer` was refused with `denied` for `why`, and its link
/// closed.
async fn refused(peer: &Peer, why: &str) {
    on(&peer.fed, || {
        let sent = peer.fed.sent.lock().unwrap();
        sent.iter().any(|f| matches!(f, Frame::Refused(_)))
    })
    .await;
    closes(&peer.fed).await;
    let sent = peer.fed.sent.lock().unwrap();
    assert!(
        sent.iter().any(|f| matches!(f, Frame::Refused(r)
            if r.reason == RefusedReason::Denied && r.message.contains(why))),
        "{why}: {sent:?}"
    );
}

/// Waits until `mesh` has decided about every link by the latest change.
async fn decided(mesh: &Mesh, credentials: &Credentials) {
    let latest = credentials.version();
    let mut decided = mesh.decided.subscribe();
    decided.wait_for(|v| *v >= latest).await.unwrap();
}

/// A mesh that runs, and decides again on each change.
async fn started(credentials: &Credentials) -> (Arc<Mesh>, mpsc::UnboundedReceiver<Job>) {
    let (mesh, jobs) = alone_checking(Arc::new(PeerKey::generate().unwrap()), credentials.clone());
    run(mesh, jobs).await
}

/// `mesh`, run.
async fn run(
    mesh: Arc<Mesh>,
    jobs: mpsc::UnboundedReceiver<Job>,
) -> (Arc<Mesh>, mpsc::UnboundedReceiver<Job>) {
    let any = "quic://127.0.0.1:0".parse().unwrap();
    let listener = crate::serve::listen(Arc::new(PeerKey::generate().unwrap()), &any)
        .await
        .unwrap();
    let at = listener.local_addr().to_string();
    mesh.start(vec![listener], at, (vec![], None), None, Default::default());
    (mesh, jobs)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_raised_floor_closes_the_links_its_subject_admitted() {
    let creds = credentials();
    let (mesh, _jobs) = started(&creds).await;
    let carol = peer(&mesh, ("carol", "users"), EPOCH, Hello::client(), CONNECT);
    let dave = peer(&mesh, ("dave", "users"), EPOCH, Hello::client(), CONNECT);
    assert!(greeted(&carol).await && greeted(&dave).await);
    creds.raise_floor("carol", 2).unwrap();
    refused(&carol, "revoked").await;
    decided(&mesh, &creds).await;
    assert!(admitted(&dave));
    mesh.leave().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_raised_epoch_closes_the_member_links_it_revokes() {
    let creds = credentials();
    let (mesh, _jobs) = started(&creds).await;
    let old = peer(&mesh, ("worker-old", "workers"), EPOCH, hello_of(1), ADMIT);
    let new = peer(
        &mesh,
        ("worker-new", "workers"),
        EPOCH + 1,
        hello_of(1),
        ADMIT,
    );
    assert!(greeted(&old).await && greeted(&new).await);
    assert!(old.link.is_member());
    creds.set_trust(creds.trust().at_epoch(EPOCH + 1)).unwrap();
    refused(&old, "epoch").await;
    decided(&mesh, &creds).await;
    assert!(admitted(&new));
    mesh.leave().await;
}

/// A member is a caller. A member that a change leaves no longer a caller
/// is refused and its link closed, also where the program still takes it
/// as the callee of the link this worker opened.
#[tokio::test(flavor = "multi_thread")]
async fn a_member_that_is_no_longer_a_caller_is_closed() {
    let creds = credentials();
    let admit: Admit = Arc::new(|p: &Presented<'_>| match p.asked {
        Asked::Callee => crate::Decision::Allow,
        _ => crate::admit_by_credential(p),
    });
    let key = Arc::new(PeerKey::generate().unwrap());
    let (mesh, jobs) = alone_checking_by(key, creds.clone(), admit);
    let (mesh, _jobs) = run(mesh, jobs).await;
    let old = peer(&mesh, ("worker-old", "workers"), EPOCH, hello_of(1), ADMIT);
    assert!(greeted(&old).await);
    assert!(old.link.is_member());
    creds.set_trust(creds.trust().at_epoch(EPOCH + 1)).unwrap();
    refused(&old, "no longer admits it as a caller").await;
    mesh.leave().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_policy_change_closes_the_links_it_no_longer_admits() {
    let creds = credentials();
    let (mesh, _jobs) = started(&creds).await;
    let carol = peer(&mesh, ("carol", "users"), EPOCH, Hello::client(), CONNECT);
    let worker = peer(&mesh, ("worker", "workers"), EPOCH, hello_of(1), ADMIT);
    assert!(greeted(&carol).await && greeted(&worker).await);
    creds.set_policy(policy(false));
    refused(&carol, "not permitted").await;
    decided(&mesh, &creds).await;
    assert!(admitted(&worker));
    mesh.leave().await;
}

/// A client's credential never joins. A hello as a worker of the group is
/// checked for `admit`, which neither a credential restricted to `connect`
/// nor a rule for `connect` covers, and the same credentials connect.
#[tokio::test(flavor = "multi_thread")]
async fn a_client_credential_cannot_join_as_a_worker() {
    let creds = credentials();
    let (mesh, _jobs) = started(&creds).await;
    let restricted = peer(&mesh, ("carol", "users"), EPOCH, hello_of(1), CONNECT);
    let open = peer(&mesh, ("dave", "users"), EPOCH, hello_of(1), None);
    assert!(!greeted(&restricted).await && !greeted(&open).await);
    refused(&restricted, "restricted to other actions").await;
    refused(&open, "not permitted").await;
    let carol = peer(&mesh, ("carol", "users"), EPOCH, Hello::client(), CONNECT);
    let dave = peer(&mesh, ("dave", "users"), EPOCH, Hello::client(), None);
    assert!(greeted(&carol).await && greeted(&dave).await);
    mesh.leave().await;
}

/// A worker's credential connects as a client only where a rule grants
/// `connect` too. A client's hello is checked for `connect`, never for
/// `admit`, so a credential restricted to `admit` connects nowhere.
#[tokio::test(flavor = "multi_thread")]
async fn an_admit_credential_connects_only_where_the_policy_grants_connect() {
    let creds = credentials();
    let (mesh, _jobs) = started(&creds).await;
    let open = peer(&mesh, ("worker-1", "workers"), EPOCH, Hello::client(), None);
    let restricted = peer(
        &mesh,
        ("worker-2", "workers"),
        EPOCH,
        Hello::client(),
        ADMIT,
    );
    assert!(!greeted(&open).await && !greeted(&restricted).await);
    refused(&open, "not permitted").await;
    refused(&restricted, "restricted to other actions").await;
    let mut rules = policy(true).rules;
    let target = Target::parse(SERVICE).unwrap();
    rules.push(Rule::group("workers", Action::Connect, target));
    creds.set_policy(Policy::new(rules));
    let open = peer(&mesh, ("worker-1", "workers"), EPOCH, Hello::client(), None);
    let restricted = peer(
        &mesh,
        ("worker-2", "workers"),
        EPOCH,
        Hello::client(),
        ADMIT,
    );
    assert!(greeted(&open).await);
    assert!(!greeted(&restricted).await);
    mesh.leave().await;
}

/// A policy that no longer grants `connect` closes the client links it
/// admitted, also one whose credential a rule for `admit` now covers,
/// since a link is decided about again for the action of its hello.
#[tokio::test(flavor = "multi_thread")]
async fn a_change_that_removes_connect_closes_a_clients_link() {
    let creds = credentials();
    let (mesh, _jobs) = started(&creds).await;
    let carol = peer(&mesh, ("carol", "users"), EPOCH, Hello::client(), None);
    let worker = peer(&mesh, ("worker", "workers"), EPOCH, hello_of(1), ADMIT);
    assert!(greeted(&carol).await && greeted(&worker).await);
    let mut rules = policy(false).rules;
    rules.push(Rule::group("users", Action::Admit, Target::any()));
    creds.set_policy(Policy::new(rules));
    refused(&carol, "not permitted").await;
    decided(&mesh, &creds).await;
    assert!(admitted(&worker));
    mesh.leave().await;
}

/// A worker of another service, listening or not, is asked `connect` as a
/// client is. Its credential for `connect` admits it, never as a member,
/// and one for `admit` talks to no other service, even where a rule grants
/// `admit` everywhere.
#[tokio::test(flavor = "multi_thread")]
async fn a_worker_of_another_service_connects_and_never_joins() {
    let creds = credentials();
    let mut rules = policy(true).rules;
    rules.push(Rule::group("workers", Action::Admit, Target::any()));
    creds.set_policy(Policy::new(rules));
    let (mesh, _jobs) = started(&creds).await;
    for listens in [true, false] {
        let connects = peer(&mesh, ("worker-c", "users"), EPOCH, other(listens), CONNECT);
        let admits = peer(&mesh, ("worker-a", "workers"), EPOCH, other(listens), ADMIT);
        assert!(greeted(&connects).await, "listening {listens}");
        assert!(!connects.link.is_member(), "listening {listens}");
        assert!(!greeted(&admits).await, "listening {listens}");
        refused(&admits, "restricted to other actions").await;
    }
    mesh.leave().await;
}

/// What a hello is asked follows the service it names, not its address.
/// A worker of the group that does not listen yet is asked `admit`, which
/// a credential for `connect` does not cover, and a worker of another
/// service is asked `connect`, which a rule for `admit` everywhere does not
/// grant.
#[tokio::test(flavor = "multi_thread")]
async fn a_hello_is_asked_by_the_service_it_names() {
    let creds = credentials();
    let mut rules = policy(true).rules;
    rules.push(Rule::group("workers", Action::Admit, Target::any()));
    creds.set_policy(Policy::new(rules));
    let (mesh, _jobs) = started(&creds).await;
    let mut unlisted = hello_of(1);
    unlisted.listen = None;
    let early = peer(&mesh, ("carol", "users"), EPOCH, unlisted, CONNECT);
    let open = peer(&mesh, ("worker-o", "workers"), EPOCH, other(true), None);
    assert!(!greeted(&early).await && !greeted(&open).await);
    refused(&early, "restricted to other actions").await;
    refused(&open, "not permitted").await;
    mesh.leave().await;
}

/// A hello checked by a trust set that changed before its link was
/// recorded is decided about again at once, since the task that decides
/// on each change may have looked before the link was there.
#[tokio::test(flavor = "multi_thread")]
async fn a_hello_checked_by_an_older_trust_set_is_decided_again_at_once() {
    let creds = credentials();
    // Not started, so no task decides on changes.
    let (mesh, _jobs) = alone_checking(Arc::new(PeerKey::generate().unwrap()), creds.clone());
    let carol = peer(&mesh, ("carol", "users"), EPOCH, Hello::client(), CONNECT);
    let dave = peer(&mesh, ("dave", "users"), EPOCH, Hello::client(), CONNECT);
    assert!(greeted(&carol).await && greeted(&dave).await);
    let checked_at = creds.version();
    creds.raise_floor("carol", 2).unwrap();
    assert!(admitted(&carol), "no task decides");
    let keys = |subject: &str| vec![Key::Subject(subject.into())];
    mesh.admitted_by(&dave.link, keys("dave"), creds.version());
    mesh.admitted_by(&carol.link, keys("carol"), checked_at);
    refused(&carol, "revoked").await;
    assert!(admitted(&dave));
}
