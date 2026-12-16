//! Issuing, attenuating and checking credentials, and the property that
//! attenuation never widens what a credential allows.

use std::collections::BTreeSet;

use biscuit_auth::builder::Algorithm;
use biscuit_auth::{Biscuit, BlockBuilder, PrivateKey, UnverifiedBiscuit};
use noxerve_credential::*;
use proptest::prelude::*;

const NOW: u64 = 1_800_000_000;
const HOUR: u64 = 3600;

fn t(p: &str) -> Target {
    Target::parse(p).unwrap()
}

fn issuer() -> IssuerKey {
    IssuerKey::from_seed(&[7; 32])
}

fn alice() -> Credential {
    Credential::issue(
        &issuer(),
        &Claims::new("alice", NOW + 8 * HOUR).groups(["ops", "staff"]),
    )
    .unwrap()
}

fn open_policy() -> Policy {
    Policy::new(
        Action::ALL
            .into_iter()
            .map(|a| Rule::group("ops", a, Target::any()))
            .collect(),
    )
}

fn checker() -> Checker {
    Checker::new(TrustSet::new([issuer().public_key()]), open_policy())
}

fn get() -> Request {
    Request::call("org.x.kv", "store.get", CallHint::ReadOnly)
}

fn put() -> Request {
    Request::call("org.x.kv", "store.put", CallHint::Idempotent)
}

#[test]
fn issued_credential_is_allowed() {
    let c = alice();
    let allowed = checker().check(&c.to_bytes(), &put(), NOW).unwrap();
    assert_eq!(allowed.subject, "alice");
    assert_eq!(allowed.groups, ["ops", "staff"]);
    assert_eq!(allowed.issuer, issuer().public_key());
    assert_eq!(allowed.id, c.id());
    assert_eq!(c.blocks(), 1);
    assert_eq!(c.key_id(), Some(key_id(&issuer().public_key())));
}

#[test]
fn expiry_allows_for_skew() {
    let c = alice().to_bytes();
    let mut checker = checker();
    checker.skew = 30;
    let expires = NOW + 8 * HOUR;
    assert!(checker.check(&c, &put(), expires + 29).is_ok());
    assert_eq!(
        checker.check(&c, &put(), expires + 30),
        Err(Refusal::Expired)
    );
    let short = alice()
        .attenuate(&Restrictions::none().expires(NOW + 600))
        .unwrap();
    assert!(checker.check(&short.to_bytes(), &put(), NOW + 629).is_ok());
    assert_eq!(
        checker.check(&short.to_bytes(), &put(), NOW + 630),
        Err(Refusal::Expired)
    );
}

#[test]
fn issuers_and_revocation() {
    let c = alice();
    let other = IssuerKey::from_seed(&[8; 32]);
    let unknown = Checker::new(TrustSet::new([other.public_key()]), open_policy());
    assert_eq!(
        unknown.check(&c.to_bytes(), &put(), NOW),
        Err(Refusal::UnknownIssuer)
    );

    let mut checker = checker();
    checker.trust.revoked_issuers.insert(issuer().public_key());
    assert_eq!(
        checker.check(&c.to_bytes(), &put(), NOW),
        Err(Refusal::IssuerRevoked)
    );
    // A revoked key need not be among the issuers any more.
    checker.trust.issuers.clear();
    assert_eq!(
        checker.check(&c.to_bytes(), &put(), NOW),
        Err(Refusal::IssuerRevoked)
    );

    let child = c.attenuate(&Restrictions::none().read_only()).unwrap();
    assert_eq!(child.chain()[0], c.id());
    assert_ne!(child.id(), c.id());

    let mut revoke_child = self::checker();
    revoke_child.trust.revoked.insert(child.id());
    assert!(revoke_child.check(&c.to_bytes(), &get(), NOW).is_ok());
    assert_eq!(
        revoke_child.check(&child.to_bytes(), &get(), NOW),
        Err(Refusal::Revoked(child.id()))
    );

    let mut revoke_parent = self::checker();
    revoke_parent.trust.revoked.insert(c.id());
    assert_eq!(
        revoke_parent.check(&child.to_bytes(), &get(), NOW),
        Err(Refusal::Revoked(c.id()))
    );
}

#[test]
fn tampering_breaks_the_signature() {
    let mut bytes = alice().to_bytes();
    let at = bytes.windows(5).position(|w| w == b"alice").unwrap();
    bytes[at] = b'm';
    assert_eq!(
        checker().check(&bytes, &put(), NOW),
        Err(Refusal::BadSignature)
    );
}

#[test]
fn signed_by_another_key_under_a_trusted_id() {
    // Same root key id as the trusted issuer, signed with another key.
    let other = PrivateKey::from_bytes(&[9; 32], Algorithm::Ed25519).unwrap();
    let token = Biscuit::builder()
        .code(r#"subject("mallory"); group("ops");"#)
        .unwrap()
        .root_key_id(key_id(&issuer().public_key()))
        .build(&other)
        .unwrap();
    assert_eq!(
        checker().check(&token.to_vec().unwrap(), &put(), NOW),
        Err(Refusal::BadSignature)
    );
}

#[test]
fn malformed_and_oversized() {
    let checker = checker();
    assert_eq!(
        checker.check(b"not a credential", &put(), NOW),
        Err(Refusal::Malformed)
    );
    assert_eq!(
        checker.check(&[0; MAX_CREDENTIAL_SIZE + 1], &put(), NOW),
        Err(Refusal::TooLarge)
    );

    // No root key id.
    let root = PrivateKey::from_bytes(&[7; 32], Algorithm::Ed25519).unwrap();
    let token = Biscuit::builder()
        .code(r#"subject("alice");"#)
        .unwrap()
        .build(&root)
        .unwrap();
    assert_eq!(
        checker.check(&token.to_vec().unwrap(), &put(), NOW),
        Err(Refusal::Malformed)
    );

    // Two subjects.
    let token = Biscuit::builder()
        .code(r#"subject("alice"); subject("root");"#)
        .unwrap()
        .root_key_id(key_id(&issuer().public_key()))
        .build(&root)
        .unwrap();
    assert_eq!(
        checker.check(&token.to_vec().unwrap(), &put(), NOW),
        Err(Refusal::Malformed)
    );

    // Too many blocks.
    let mut c = alice();
    for _ in 0..MAX_BLOCKS {
        c = c.attenuate(&Restrictions::none()).unwrap();
    }
    assert_eq!(
        checker.check(&c.to_bytes(), &put(), NOW),
        Err(Refusal::TooLarge)
    );
}

#[test]
fn restrictions_refuse_with_their_reason() {
    let checker = checker();
    let peer = [5; 32];
    let check = |r: Restrictions, request: &Request| {
        let c = alice().attenuate(&r).unwrap();
        checker.check(&c.to_bytes(), request, NOW)
    };
    assert_eq!(
        check(Restrictions::none().read_only(), &put()),
        Err(Refusal::Action)
    );
    assert!(check(Restrictions::none().read_only(), &get()).is_ok());
    assert_eq!(
        check(
            Restrictions::none().read_only(),
            &Request::manage("org.x.kv")
        ),
        Err(Refusal::Action)
    );
    assert_eq!(
        check(Restrictions::none().targets([t("org.y.*")]), &put()),
        Err(Refusal::Target)
    );
    assert!(
        check(
            Restrictions::none().targets([t("org.x.kv.store.*")]),
            &put()
        )
        .is_ok()
    );
    assert!(
        check(
            Restrictions::none().targets([t("org.x.kv")]),
            &Request::manage("org.x.kv")
        )
        .is_ok()
    );
    assert_eq!(
        check(
            Restrictions::none().targets([t("org.x.kv.*")]),
            &Request::manage("org.x.kv")
        ),
        Err(Refusal::Target)
    );
    assert_eq!(
        check(
            Restrictions::none().hints([CallHint::ReadOnly, CallHint::Idempotent]),
            &Request::call("org.x.kv", "store.drop", CallHint::Destructive)
        ),
        Err(Refusal::Hint)
    );
    assert_eq!(
        check(Restrictions::none().peers([peer]), &put()),
        Err(Refusal::Peer)
    );
    assert_eq!(
        check(
            Restrictions::none().peers([peer]),
            &put().with_peer([6; 32])
        ),
        Err(Refusal::Peer)
    );
    assert!(check(Restrictions::none().peers([peer]), &put().with_peer(peer)).is_ok());
    // Empty sets allow nothing.
    assert_eq!(
        check(Restrictions::none().targets([]), &get()),
        Err(Refusal::Target)
    );
    assert_eq!(
        check(Restrictions::none().actions([]), &get()),
        Err(Refusal::Action)
    );
    // Several failures: the earliest reason in the documented order.
    assert_eq!(
        check(
            Restrictions::none()
                .expires(NOW - 100)
                .targets([t("org.y")]),
            &put()
        ),
        Err(Refusal::Expired)
    );
}

#[test]
fn attenuation_cannot_widen() {
    let checker = checker();
    let narrow = alice()
        .attenuate(&Restrictions::none().targets([t("org.y.*")]))
        .unwrap();
    let wide = narrow
        .attenuate(
            &Restrictions::none()
                .targets([Target::any()])
                .expires(NOW + 1000 * HOUR),
        )
        .unwrap();
    assert_eq!(
        checker.check(&wide.to_bytes(), &put(), NOW),
        Err(Refusal::Target)
    );
    assert_eq!(
        checker.check(&wide.to_bytes(), &put(), NOW + 9 * HOUR),
        Err(Refusal::Expired)
    );
}

#[test]
fn holders_cannot_add_facts() {
    // A holder appends a block that claims a group and a time of its own.
    let restricted = Checker::new(
        TrustSet::new([issuer().public_key()]),
        Policy::new(vec![Rule::group("root", Action::Manage, Target::any())]),
    );
    let token = UnverifiedBiscuit::from(alice().to_bytes()).unwrap();
    let block = BlockBuilder::new()
        .code(r#"group("root"); subject("root"); time(2000-01-01T00:00:00Z);"#)
        .unwrap();
    let forged = token.append(block).unwrap().to_vec().unwrap();
    let manage = Request::manage("org.x.kv");
    assert_eq!(
        restricted.check(&forged, &manage, NOW),
        Err(Refusal::NotPermitted)
    );
    assert_eq!(
        restricted.check(&forged, &manage, NOW + 9 * HOUR),
        Err(Refusal::Expired)
    );
}

#[test]
fn foreign_checks_still_apply() {
    let token = UnverifiedBiscuit::from(alice().to_bytes()).unwrap();
    let block = BlockBuilder::new().code(r#"check if right("x");"#).unwrap();
    let narrowed = token.append(block).unwrap().to_vec().unwrap();
    assert_eq!(
        checker().check(&narrowed, &put(), NOW),
        Err(Refusal::Restricted)
    );
}

#[test]
fn policy_decides_after_checks() {
    let policy = Policy::new(vec![
        Rule::group("ops", Action::Read, t("org.x.*")),
        Rule::subject("alice", Action::Call, t("org.x.kv.store.put")),
    ]);
    let checker = Checker::new(TrustSet::new([issuer().public_key()]), policy);
    let c = alice().to_bytes();
    assert!(checker.check(&c, &get(), NOW).is_ok());
    assert!(checker.check(&c, &put(), NOW).is_ok());
    let drop = Request::call("org.x.kv", "store.drop", CallHint::Destructive);
    assert_eq!(checker.check(&c, &drop, NOW), Err(Refusal::NotPermitted));
    assert_eq!(
        checker.check(&c, &Request::manage("org.x.kv"), NOW),
        Err(Refusal::NotPermitted)
    );
    let empty = Checker::new(TrustSet::new([issuer().public_key()]), Policy::default());
    assert_eq!(empty.check(&c, &get(), NOW), Err(Refusal::NotPermitted));
}

#[test]
fn admission_credentials() {
    let peer = [0x42; 32];
    let admission = Credential::issue(
        &issuer(),
        &Claims::new("worker-42", NOW + HOUR)
            .groups(["workers"])
            .restrictions(
                Restrictions::none()
                    .actions([Action::Admit])
                    .targets([t("org.x.kv")])
                    .peers([peer]),
            ),
    )
    .unwrap();
    let checker = Checker::new(
        TrustSet::new([issuer().public_key()]),
        Policy::new(vec![Rule::group("workers", Action::Admit, Target::any())]),
    );
    let c = admission.to_bytes();
    let join = Request::admit("org.x.kv");
    assert_eq!(
        checker
            .check(&c, &join.clone().with_peer(peer), NOW)
            .unwrap()
            .subject,
        "worker-42"
    );
    assert_eq!(checker.check(&c, &join, NOW), Err(Refusal::Peer));
    assert_eq!(
        checker.check(&c, &Request::admit("org.x.other").with_peer(peer), NOW),
        Err(Refusal::Target)
    );
    assert_eq!(
        checker.check(&c, &put().with_peer(peer), NOW),
        Err(Refusal::Action)
    );
}

#[test]
fn several_issuers() {
    let keys: Vec<IssuerKey> = (1..=3).map(|i| IssuerKey::from_seed(&[i; 32])).collect();
    let checker = Checker::new(
        TrustSet::new(keys.iter().map(IssuerKey::public_key)),
        open_policy(),
    );
    for key in &keys {
        let c = Credential::issue(key, &Claims::new("bob", NOW + HOUR).groups(["ops"])).unwrap();
        assert_eq!(
            checker.check(&c.to_bytes(), &put(), NOW).unwrap().issuer,
            key.public_key()
        );
    }
}

#[test]
fn credentials_are_small() {
    let c = alice();
    let a = c
        .attenuate(&Restrictions::none().read_only().expires(NOW + 600))
        .unwrap();
    assert!(c.to_bytes().len() < 400, "{}", c.to_bytes().len());
    assert!(a.to_bytes().len() - c.to_bytes().len() < 300);
}

// Property tests.

const SERVICES: [&str; 3] = ["org.a.svc", "org.a.other", "org.b.svc"];
const FUNCTIONS: [&str; 3] = ["f.get", "f.put", "g.del"];
const TARGETS: [&str; 8] = [
    "*",
    "org.a.svc",
    "org.a.*",
    "org.a.svc.f.*",
    "org.a.svc.f.get",
    "org.b.*",
    "org.b.svc.g.del",
    "org.a.other",
];
const PEERS: [[u8; 32]; 2] = [[1; 32], [2; 32]];

fn subset<T: Copy + Ord + std::fmt::Debug + 'static>(
    all: &'static [T],
) -> impl Strategy<Value = Option<BTreeSet<T>>> {
    prop::option::of(
        prop::sample::subsequence(all, 0..=all.len()).prop_map(|v| v.into_iter().collect()),
    )
}

fn restrictions() -> impl Strategy<Value = Restrictions> {
    (
        prop::option::of(0..20u64),
        subset(&PEERS),
        subset(&Action::ALL),
        prop::option::of(prop::sample::subsequence(&TARGETS[..], 0..=3)),
        subset(&CallHint::ALL),
    )
        .prop_map(|(expires, peers, actions, targets, hints)| Restrictions {
            expires: expires.map(|e| NOW + e),
            peers,
            actions,
            targets: targets.map(|ts| ts.iter().map(|p| t(p)).collect()),
            hints,
        })
}

fn request() -> impl Strategy<Value = Request> {
    (
        0..4usize,
        prop::sample::select(&SERVICES[..]),
        prop::sample::select(&FUNCTIONS[..]),
        prop::sample::select(&CallHint::ALL[..]),
        prop::option::of(prop::sample::select(&PEERS[..])),
    )
        .prop_map(|(kind, service, function, hint, peer)| {
            let r = match kind {
                0 => Request::call(service, function, hint),
                1 => Request::manage(service),
                2 => Request::grant(service, Some(function)),
                _ => Request::admit(service),
            };
            match peer {
                Some(p) => r.with_peer(p),
                None => r,
            }
        })
}

fn policy() -> impl Strategy<Value = Policy> {
    prop::collection::vec(
        (
            prop::bool::ANY,
            prop::sample::select(&Action::ALL[..]),
            prop::sample::select(&TARGETS[..]),
        )
            .prop_map(|(by_group, action, target)| {
                if by_group {
                    Rule::group("ops", action, t(target))
                } else {
                    Rule::subject("alice", action, t(target))
                }
            }),
        0..4,
    )
    .prop_map(Policy::new)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(96))]

    /// Whatever the restrictions, the policy, the request and the time, an
    /// attenuated credential is allowed only if its parent is, and the
    /// checker's answer is the plain reading of the restrictions.
    #[test]
    fn attenuation_never_widens(
        issued in restrictions(),
        added in restrictions(),
        policy in policy(),
        requests in prop::collection::vec((request(), 0..25u64), 6),
    ) {
        let key = issuer();
        let claims = Claims::new("alice", NOW + 10).groups(["ops"]).restrictions(issued.clone());
        let parent = Credential::issue(&key, &claims).unwrap();
        let child = parent.attenuate(&added).unwrap();
        let mut checker = Checker::new(TrustSet::new([key.public_key()]), policy.clone());
        checker.skew = 0;
        for (request, offset) in requests {
            let now = NOW + offset;
            let p = checker.check(&parent.to_bytes(), &request, now);
            let c = checker.check(&child.to_bytes(), &request, now);
            if c.is_ok() {
                prop_assert!(p.is_ok(), "{request:?} at {now}: child {c:?}, parent {p:?}");
            }
            let groups = ["ops".to_owned()];
            let model = now < NOW + 10
                && issued.permits(&request, now)
                && policy.allows("alice", &groups, &request);
            prop_assert_eq!(p.is_ok(), model, "parent {:?} {:?}", request, p);
            prop_assert_eq!(c.is_ok(), model && added.permits(&request, now), "child {:?} {:?}", request, c);
        }
    }
}
