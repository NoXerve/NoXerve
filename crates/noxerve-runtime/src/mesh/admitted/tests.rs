//! Links admitted by an admission credential, decided about again when the
//! trust set or the policy changes, and closed when refused. Every wait is
//! on an event, never on the clock.

use noxerve_credential::{Action, Claims, Credential, IssuerKey, Policy, Restrictions, Rule};
use noxerve_credential::{Target, TrustSet};

use super::*;
use crate::mesh::pool::tests::{closes, on};
use crate::mesh::tests::{Fed, alone_checking, hello_of, link_with};

const SERVICE: &str = "org.example.starts";
/// The trust set's revocation epoch.
const EPOCH: u64 = 7;

fn issuer() -> IssuerKey {
    IssuerKey::from_seed(&[31; 32])
}

fn policy(users: bool) -> Policy {
    let mut rules = vec![Rule::group(
        "workers",
        Action::Admit,
        Target::parse(SERVICE).unwrap(),
    )];
    if users {
        rules.push(Rule::group("users", Action::Admit, Target::any()));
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
/// `group`, bound to its peer ID, valid to the epoch `epoch`, at the
/// subject epoch 1. A worker of the group when `member`, else a client.
struct Peer {
    fed: Arc<Fed>,
    link: Arc<Link>,
    /// Kept, since the link ends when it goes.
    _tx: mpsc::UnboundedSender<Bytes>,
}

fn peer(mesh: &Arc<Mesh>, subject: &str, group: &str, epoch: u64, member: bool) -> Peer {
    let id = PeerKey::generate().unwrap().peer_id();
    let restrictions = Restrictions::none().actions([Action::Admit]).peers([id.0]);
    let claims = Claims::new(subject, epoch)
        .groups([group])
        .subject_epoch(1)
        .restrictions(restrictions);
    let mut hello = if member { hello_of(1) } else { Hello::client() };
    hello.credential = Credential::issue(&issuer(), &claims).unwrap().to_bytes();
    let (fed, tx) = link_with(mesh, id, hello);
    let link = (mesh.links.lock().unwrap().values())
        .find(|l| l.peer == id)
        .cloned()
        .expect("the link is adopted at once");
    Peer { fed, link, _tx: tx }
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
    let carol = peer(&mesh, "carol", "users", EPOCH, false);
    let dave = peer(&mesh, "dave", "users", EPOCH, false);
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
    let old = peer(&mesh, "worker-old", "workers", EPOCH, true);
    let new = peer(&mesh, "worker-new", "workers", EPOCH + 1, true);
    assert!(greeted(&old).await && greeted(&new).await);
    assert!(old.link.is_member());
    creds.set_trust(creds.trust().at_epoch(EPOCH + 1)).unwrap();
    refused(&old, "epoch").await;
    decided(&mesh, &creds).await;
    assert!(admitted(&new));
    mesh.leave().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_policy_change_closes_the_links_it_no_longer_admits() {
    let creds = credentials();
    let (mesh, _jobs) = started(&creds).await;
    let carol = peer(&mesh, "carol", "users", EPOCH, false);
    let worker = peer(&mesh, "worker", "workers", EPOCH, true);
    assert!(greeted(&carol).await && greeted(&worker).await);
    creds.set_policy(policy(false));
    refused(&carol, "not permitted").await;
    decided(&mesh, &creds).await;
    assert!(admitted(&worker));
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
    let carol = peer(&mesh, "carol", "users", EPOCH, false);
    let dave = peer(&mesh, "dave", "users", EPOCH, false);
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
