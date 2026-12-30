//! Issuing, attenuating and checking credentials, and the property that
//! attenuation never widens what a credential allows.

use std::collections::BTreeSet;

use biscuit_auth::builder::Algorithm;
use biscuit_auth::{Biscuit, BlockBuilder, PrivateKey, UnverifiedBiscuit};
use noxerve_credential::*;
use proptest::prelude::*;

/// The trust set's revocation epoch in these tests.
const EPOCH: u64 = 7;

fn t(p: &str) -> Target {
    Target::parse(p).unwrap()
}

fn issuer() -> IssuerKey {
    IssuerKey::from_seed(&[7; 32])
}

fn alice() -> Credential {
    Credential::issue(
        &issuer(),
        &Claims::new("alice", EPOCH).groups(["ops", "staff"]),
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

fn trust() -> TrustSet {
    TrustSet::new([issuer().public_key()]).at_epoch(EPOCH)
}

fn checker() -> Checker {
    Checker::new(trust(), open_policy())
}

/// The scope a revocation of `credential`'s id covers.
fn scope(credential: &Credential) -> Revoked {
    Revoked::of(&checker().verify(&credential.to_bytes()).unwrap())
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
    let allowed = checker().check(&c.to_bytes(), &put()).unwrap();
    assert_eq!(allowed.subject, "alice");
    assert_eq!(allowed.groups, ["ops", "staff"]);
    assert_eq!(allowed.issuer, issuer().public_key());
    assert_eq!(allowed.id, c.id());
    assert_eq!(c.blocks(), 1);
    assert_eq!(c.key_id(), Some(key_id(&issuer().public_key())));
}

#[test]
fn raising_the_epoch_revokes() {
    let c = alice().to_bytes();
    let mut checker = checker();
    // Valid in its own epoch, and in an earlier one.
    assert!(checker.check(&c, &put()).is_ok());
    checker.trust.epoch = 0;
    assert!(checker.check(&c, &put()).is_ok());
    checker.trust.epoch = EPOCH + 1;
    assert_eq!(checker.check(&c, &put()), Err(Refusal::Epoch));

    // An issuer may give a later epoch; a holder may give an earlier one.
    let long =
        Credential::issue(&issuer(), &Claims::new("alice", EPOCH + 2).groups(["ops"])).unwrap();
    let short = long.attenuate(&Restrictions::none().epoch(EPOCH)).unwrap();
    checker.trust.epoch = EPOCH;
    assert!(checker.check(&short.to_bytes(), &put()).is_ok());
    checker.trust.epoch = EPOCH + 1;
    assert!(checker.check(&long.to_bytes(), &put()).is_ok());
    assert_eq!(
        checker.check(&short.to_bytes(), &put()),
        Err(Refusal::Epoch)
    );
    checker.trust.epoch = EPOCH + 3;
    assert_eq!(checker.check(&long.to_bytes(), &put()), Err(Refusal::Epoch));
}

#[test]
fn no_clock_is_read() {
    // A date of issue is for people only.
    let dated = Credential::issue(
        &issuer(),
        &Claims::new("alice", EPOCH)
            .groups(["ops"])
            .issued(1_800_000_000),
    )
    .unwrap();
    assert!(
        dated
            .block_source(0)
            .unwrap()
            .contains("issued(2027-01-15T08:00:00Z)")
    );
    assert!(checker().check(&dated.to_bytes(), &put()).is_ok());

    // No checker states a time, so a check on one never passes.
    let token = UnverifiedBiscuit::from(alice().to_bytes()).unwrap();
    let block = BlockBuilder::new()
        .code("check if time($t), $t < 2100-01-01T00:00:00Z;")
        .unwrap();
    let timed = token.append(block).unwrap().to_vec().unwrap();
    assert_eq!(checker().check(&timed, &put()), Err(Refusal::Restricted));
}

#[test]
fn verify_once_authorize_per_request() {
    let checker = checker();
    let parent = alice();
    let c = parent.attenuate(&Restrictions::none().read_only()).unwrap();
    let verified = checker.verify(&c.to_bytes()).unwrap();
    assert_eq!(verified.id(), &c.id());
    assert_eq!(verified.chain(), c.chain());
    assert_eq!(verified.issuer(), issuer().public_key());
    assert_eq!(
        checker.authorize(&verified, &get()).unwrap().subject,
        "alice"
    );
    assert_eq!(checker.authorize(&verified, &put()), Err(Refusal::Action));
    // Authorizing reads the trust set as it is now.
    let mut later = checker.clone();
    later.trust.revoked.insert(parent.id(), scope(&parent));
    assert_eq!(
        later.authorize(&verified, &get()),
        Err(Refusal::Revoked(parent.id()))
    );
    later.trust = trust();
    later.trust.issuers.clear();
    assert_eq!(
        later.authorize(&verified, &get()),
        Err(Refusal::UnknownIssuer)
    );
    // Authenticating leaves out the policy.
    let none = Checker::new(trust(), Policy::default());
    assert_eq!(
        none.check(&c.to_bytes(), &get()),
        Err(Refusal::NotPermitted)
    );
    let allowed = none.authenticate(&c.to_bytes(), &get()).unwrap();
    assert_eq!(allowed.groups, ["ops", "staff"]);
    assert!(!none.permits(&allowed, &get()));
}

/// A grant holds its action to its own targets. A worker that may join the
/// group of org.a.svc and only connect to org.b.svc joins no group of
/// org.b.svc, as the product of the same actions and targets would let it.
#[test]
fn a_grant_holds_its_action_to_its_own_targets() {
    let paired = Restrictions::none()
        .grant(Action::Admit, [t("org.a.svc")])
        .grant(Action::Connect, [t("org.b.svc")]);
    let product = Restrictions::none()
        .actions([Action::Admit, Action::Connect])
        .targets([t("org.a.svc"), t("org.b.svc")]);
    let issue = |r: &Restrictions| {
        let claims = Claims::new("w", EPOCH).groups(["ops"]);
        Credential::issue(&issuer(), &claims.restrictions(r.clone())).unwrap()
    };
    let checker = checker();
    let check = |c: &Credential, r: &Request| {
        let checked = checker.check(&c.to_bytes(), r);
        checked.map(|_| ()).map_err(|e| e.name())
    };
    let (admit_a, connect_b) = (Request::admit("org.a.svc"), Request::connect("org.b.svc"));
    let (admit_b, connect_a) = (Request::admit("org.b.svc"), Request::connect("org.a.svc"));
    let c = issue(&paired);
    assert_eq!(check(&c, &admit_a), Ok(()));
    assert_eq!(check(&c, &connect_b), Ok(()));
    assert_eq!(check(&c, &admit_b), Err("restricted"));
    assert_eq!(check(&c, &connect_a), Err("restricted"));
    for r in [&admit_a, &connect_b, &admit_b, &connect_a] {
        assert_eq!(paired.permits(r, EPOCH), check(&c, r).is_ok(), "{r:?}");
    }
    // The product widens each action to the other's targets, and grants
    // added by attenuation narrow it to them again.
    let wide = issue(&product);
    assert_eq!(check(&wide, &admit_b), Ok(()));
    let narrowed = wide.attenuate(&paired).unwrap();
    assert_eq!(check(&narrowed, &admit_b), Err("restricted"));
    assert_eq!(check(&narrowed, &connect_b), Ok(()));
}

#[test]
fn issuers_and_revocation() {
    let c = alice();
    let other = IssuerKey::from_seed(&[8; 32]);
    let unknown = Checker::new(
        TrustSet::new([other.public_key()]).at_epoch(EPOCH),
        open_policy(),
    );
    assert_eq!(
        unknown.check(&c.to_bytes(), &put()),
        Err(Refusal::UnknownIssuer)
    );

    let mut checker = checker();
    checker.trust.revoked_issuers.insert(issuer().public_key());
    assert_eq!(
        checker.check(&c.to_bytes(), &put()),
        Err(Refusal::IssuerRevoked)
    );
    // A revoked key need not be among the issuers any more.
    checker.trust.issuers.clear();
    assert_eq!(
        checker.check(&c.to_bytes(), &put()),
        Err(Refusal::IssuerRevoked)
    );

    let child = c.attenuate(&Restrictions::none().read_only()).unwrap();
    assert_eq!(child.chain()[0], c.id());
    assert_ne!(child.id(), c.id());

    let mut revoke_child = self::checker();
    revoke_child.trust.revoked.insert(child.id(), scope(&child));
    assert!(revoke_child.check(&c.to_bytes(), &get()).is_ok());
    assert_eq!(
        revoke_child.check(&child.to_bytes(), &get()),
        Err(Refusal::Revoked(child.id()))
    );

    let mut revoke_parent = self::checker();
    revoke_parent.trust.revoked.insert(c.id(), scope(&c));
    assert_eq!(
        revoke_parent.check(&child.to_bytes(), &get()),
        Err(Refusal::Revoked(c.id()))
    );
}

#[test]
fn tampering_breaks_the_signature() {
    let mut bytes = alice().to_bytes();
    let at = bytes.windows(5).position(|w| w == b"alice").unwrap();
    bytes[at] = b'm';
    assert_eq!(checker().check(&bytes, &put()), Err(Refusal::BadSignature));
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
        checker().check(&token.to_vec().unwrap(), &put()),
        Err(Refusal::BadSignature)
    );
}

#[test]
fn malformed_and_oversized() {
    let checker = checker();
    assert_eq!(
        checker.check(b"not a credential", &put()),
        Err(Refusal::Malformed)
    );
    assert_eq!(
        checker.check(&[0; MAX_CREDENTIAL_SIZE + 1], &put()),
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
        checker.check(&token.to_vec().unwrap(), &put()),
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
        checker.check(&token.to_vec().unwrap(), &put()),
        Err(Refusal::Malformed)
    );

    // Too many blocks.
    let mut c = alice();
    for _ in 0..MAX_BLOCKS {
        c = c.attenuate(&Restrictions::none()).unwrap();
    }
    assert_eq!(checker.check(&c.to_bytes(), &put()), Err(Refusal::TooLarge));
}

#[test]
fn restrictions_refuse_with_their_reason() {
    let checker = checker();
    let peer = [5; 32];
    let check = |r: Restrictions, request: &Request| {
        let c = alice().attenuate(&r).unwrap();
        checker.check(&c.to_bytes(), request)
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
            Restrictions::none().epoch(EPOCH - 1).targets([t("org.y")]),
            &put()
        ),
        Err(Refusal::Epoch)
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
                .epoch(EPOCH + 1000),
        )
        .unwrap();
    assert_eq!(
        checker.check(&wide.to_bytes(), &put()),
        Err(Refusal::Target)
    );
    let mut later = checker.clone();
    later.trust.epoch = EPOCH + 1;
    assert_eq!(later.check(&wide.to_bytes(), &put()), Err(Refusal::Epoch));
}

#[test]
fn holders_cannot_add_facts() {
    // A holder appends a block that claims a subject and a group of its
    // own.
    let restricted = Checker::new(
        trust(),
        Policy::new(vec![Rule::group("root", Action::Manage, Target::any())]),
    );
    let appended = |code: &str| {
        let token = UnverifiedBiscuit::from(alice().to_bytes()).unwrap();
        let block = BlockBuilder::new().code(code).unwrap();
        token.append(block).unwrap().to_vec().unwrap()
    };
    let forged = appended(r#"group("root"); subject("root");"#);
    let manage = Request::manage("org.x.kv");
    assert_eq!(
        restricted.check(&forged, &manage),
        Err(Refusal::NotPermitted)
    );
    let mut later = restricted.clone();
    later.trust.epoch = EPOCH + 1;
    assert_eq!(later.check(&forged, &manage), Err(Refusal::Epoch));
    // Only the checker states the request, its epoch among it, so a block
    // that states a request fact, or a rule that makes one, is malformed.
    for code in [
        "epoch(0);",
        r#"action("manage");"#,
        "floor($f) <- epoch($f);",
    ] {
        assert_eq!(
            later.check(&appended(code), &manage),
            Err(Refusal::Malformed),
            "{code}"
        );
    }
}

#[test]
fn foreign_checks_still_apply() {
    let token = UnverifiedBiscuit::from(alice().to_bytes()).unwrap();
    let block = BlockBuilder::new().code(r#"check if right("x");"#).unwrap();
    let narrowed = token.append(block).unwrap().to_vec().unwrap();
    assert_eq!(checker().check(&narrowed, &put()), Err(Refusal::Restricted));
}

#[test]
fn policy_decides_after_checks() {
    let policy = Policy::new(vec![
        Rule::group("ops", Action::Read, t("org.x.*")),
        Rule::subject("alice", Action::Call, t("org.x.kv.store.put")),
    ]);
    let checker = Checker::new(trust(), policy);
    let c = alice().to_bytes();
    assert!(checker.check(&c, &get()).is_ok());
    assert!(checker.check(&c, &put()).is_ok());
    let drop = Request::call("org.x.kv", "store.drop", CallHint::Destructive);
    assert_eq!(checker.check(&c, &drop), Err(Refusal::NotPermitted));
    assert_eq!(
        checker.check(&c, &Request::manage("org.x.kv")),
        Err(Refusal::NotPermitted)
    );
    let empty = Checker::new(trust(), Policy::default());
    assert_eq!(empty.check(&c, &get()), Err(Refusal::NotPermitted));
}

#[test]
fn admission_credentials() {
    let peer = [0x42; 32];
    let admission = Credential::issue(
        &issuer(),
        &Claims::new("worker-42", EPOCH)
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
        trust(),
        Policy::new(vec![Rule::group("workers", Action::Admit, Target::any())]),
    );
    let c = admission.to_bytes();
    let join = Request::admit("org.x.kv");
    assert_eq!(
        checker
            .check(&c, &join.clone().with_peer(peer))
            .unwrap()
            .subject,
        "worker-42"
    );
    assert_eq!(checker.check(&c, &join), Err(Refusal::Peer));
    assert_eq!(
        checker.check(&c, &Request::admit("org.x.other").with_peer(peer)),
        Err(Refusal::Target)
    );
    assert_eq!(
        checker.check(&c, &put().with_peer(peer)),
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
        let c = Credential::issue(key, &Claims::new("bob", EPOCH).groups(["ops"])).unwrap();
        assert_eq!(
            checker.check(&c.to_bytes(), &put()).unwrap().issuer,
            key.public_key()
        );
    }
}

#[test]
fn credentials_are_small() {
    let c = alice();
    let a = c
        .attenuate(&Restrictions::none().read_only().epoch(EPOCH))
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

/// Grants, each an action with its own targets.
fn grants() -> impl Strategy<Value = Option<BTreeSet<Grant>>> {
    let grant = (
        prop::sample::select(&Action::ALL[..]),
        prop::sample::subsequence(&TARGETS[..], 0..=2),
    )
        .prop_map(|(action, ts)| Grant {
            action,
            targets: ts.iter().map(|p| t(p)).collect(),
        });
    prop::option::of(prop::collection::btree_set(grant, 0..=3))
}

fn restrictions() -> impl Strategy<Value = Restrictions> {
    (
        prop::option::of(0..20u64),
        subset(&PEERS),
        subset(&Action::ALL),
        prop::option::of(prop::sample::subsequence(&TARGETS[..], 0..=3)),
        grants(),
        subset(&CallHint::ALL),
    )
        .prop_map(
            |(epoch, peers, actions, targets, grants, hints)| Restrictions {
                epoch,
                peers,
                actions,
                targets: targets.map(|ts| ts.iter().map(|p| t(p)).collect()),
                grants,
                hints,
            },
        )
}

fn request() -> impl Strategy<Value = Request> {
    (
        0..5usize,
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
                3 => Request::admit(service),
                _ => Request::connect(service),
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

    /// Whatever the restrictions, the policy, the request and the trust
    /// set's epoch, an attenuated credential is allowed only if its parent
    /// is, and the checker's answer is the plain reading of the
    /// restrictions.
    #[test]
    fn attenuation_never_widens(
        issued in restrictions(),
        added in restrictions(),
        policy in policy(),
        requests in prop::collection::vec((request(), 0..25u64), 6),
    ) {
        let key = issuer();
        let claims = Claims::new("alice", 10).groups(["ops"]).restrictions(issued.clone());
        let parent = Credential::issue(&key, &claims).unwrap();
        let child = parent.attenuate(&added).unwrap();
        let mut checker = Checker::new(TrustSet::new([key.public_key()]), policy.clone());
        for (request, epoch) in requests {
            checker.trust.epoch = epoch;
            let p = checker.check(&parent.to_bytes(), &request);
            let c = checker.check(&child.to_bytes(), &request);
            if c.is_ok() {
                prop_assert!(p.is_ok(), "{request:?} at epoch {epoch}: child {c:?}, parent {p:?}");
            }
            let groups = ["ops".to_owned()];
            let model = epoch <= 10
                && issued.permits(&request, epoch)
                && policy.allows("alice", &groups, &request);
            prop_assert_eq!(p.is_ok(), model, "parent {:?} {:?}", request, p);
            prop_assert_eq!(c.is_ok(), model && added.permits(&request, epoch), "child {:?} {:?}", request, c);
        }
    }
}

/// Alice's credential with `block` appended as its second block.
fn with_block(block: BlockBuilder) -> Credential {
    let token = UnverifiedBiscuit::from(alice().to_bytes()).unwrap();
    Credential::from_bytes(&token.append(block).unwrap().to_vec().unwrap()).unwrap()
}

/// Alice's credential with a third-party block appended, signed by the key
/// with secret `[9; 32]`.
fn with_third_party_block(block: BlockBuilder) -> Credential {
    let token = UnverifiedBiscuit::from(alice().to_bytes()).unwrap();
    let external = PrivateKey::from_bytes(&[9; 32], Algorithm::Ed25519).unwrap();
    let signed = token
        .third_party_request()
        .unwrap()
        .create_block(&external, block)
        .unwrap();
    let bytes = token
        .append_third_party(&signed.serialize().unwrap())
        .unwrap()
        .to_vec()
        .unwrap();
    Credential::from_bytes(&bytes).unwrap()
}

/// `ed25519/` and the hex of a public key, as Datalog names a key.
fn datalog_key(seed: u8) -> String {
    let key = SigningKey::from_seed(&[seed; 32]).public_key();
    format!("ed25519/{}", noxerve_machine::Hex(&key))
}

const SCOPES: BlockFeatures = BlockFeatures {
    trust_scopes: true,
    public_keys: false,
    external_signature: false,
};

#[test]
fn issued_and_attenuated_blocks_are_plain() {
    let c = alice()
        .attenuate(&Restrictions::none().read_only().epoch(EPOCH))
        .unwrap();
    assert_eq!(c.block_features(0), Some(BlockFeatures::default()));
    assert_eq!(c.block_features(1), Some(BlockFeatures::default()));
    assert_eq!(c.block_features(2), None);
    assert!(!BlockFeatures::default().any());

    // Facts, rules and checks with no scope are plain too.
    let block = BlockBuilder::new()
        .code(r#"right("x"); allowed($x) <- right($x); check if right("x");"#)
        .unwrap();
    let c = with_block(block);
    assert_eq!(c.block_features(1), Some(BlockFeatures::default()));
}

#[test]
fn block_features_find_scopes_without_keys() {
    for block in [
        BlockBuilder::new()
            .code(r#"check if right("x") trusting previous;"#)
            .unwrap(),
        BlockBuilder::new()
            .code(r#"allowed($x) <- right($x) trusting authority;"#)
            .unwrap(),
        BlockBuilder::new()
            .code(r#"check if right("x");"#)
            .unwrap()
            .scope(biscuit_auth::builder::Scope::Previous),
    ] {
        let c = with_block(block);
        assert_eq!(c.block_features(0), Some(BlockFeatures::default()));
        assert_eq!(c.block_features(1), Some(SCOPES));
        assert!(SCOPES.any());
    }
}

#[test]
fn block_features_find_trusted_keys() {
    let code = format!(r#"check if right("x") trusting {};"#, datalog_key(9));
    let c = with_block(BlockBuilder::new().code(&code).unwrap());
    let keys = BlockFeatures {
        public_keys: true,
        ..SCOPES
    };
    assert_eq!(c.block_features(0), Some(BlockFeatures::default()));
    assert_eq!(c.block_features(1), Some(keys));
}

#[test]
fn a_third_party_block_states_no_request_fact() {
    // Only the checker states the request, whoever signs the block.
    for code in ["epoch(0);", r#"action("manage") <- right("x");"#] {
        let c = with_third_party_block(BlockBuilder::new().code(code).unwrap());
        assert_eq!(
            checker().check(&c.to_bytes(), &put()),
            Err(Refusal::Malformed),
            "{code}"
        );
    }
    // Facts of other predicates are its own, and checked as Biscuit has it.
    let c = with_third_party_block(BlockBuilder::new().code(r#"right("x");"#).unwrap());
    assert!(checker().check(&c.to_bytes(), &put()).is_ok());
}

#[test]
fn block_features_find_external_signatures() {
    let signed = BlockFeatures {
        external_signature: true,
        ..BlockFeatures::default()
    };
    let c = with_third_party_block(BlockBuilder::new().code(r#"right("x");"#).unwrap());
    assert_eq!(c.block_features(0), Some(BlockFeatures::default()));
    assert_eq!(c.block_features(1), Some(signed));
    assert!(signed.any());

    // A third-party block can trust keys as well.
    let code = format!(r#"check if right("y") trusting {};"#, datalog_key(10));
    let c = with_third_party_block(BlockBuilder::new().code(&code).unwrap());
    assert_eq!(
        c.block_features(1),
        Some(BlockFeatures {
            trust_scopes: true,
            public_keys: true,
            external_signature: true,
        })
    );

    // Later blocks are read on their own.
    let c = c.attenuate(&Restrictions::none().read_only()).unwrap();
    assert_eq!(c.block_features(2), Some(BlockFeatures::default()));
}

/// Read-only calls, until the epoch passes `EPOCH`, which the credentials
/// of the tests of `narrowed_to` are narrowed to.
fn reader() -> Restrictions {
    Restrictions::none().epoch(EPOCH).read_only()
}

/// The Datalog source of the block that `attenuate` adds with `r`.
fn source_of(r: &Restrictions) -> String {
    alice().attenuate(r).unwrap().block_source(1).unwrap()
}

#[test]
fn a_credential_is_narrowed_by_a_block_of_its_restrictions() {
    let issued = alice();
    assert!(!issued.narrowed_to(&reader()));
    // The issuer's restrictions are in the issued block, which counts for
    // none.
    let claims = Claims::new("alice", EPOCH).restrictions(reader());
    let restricted = Credential::issue(&issuer(), &claims).unwrap();
    assert!(!restricted.narrowed_to(&reader()));

    let narrowed = issued.attenuate(&reader()).unwrap();
    assert!(narrowed.narrowed_to(&reader()));
    let hinted = Restrictions::none().hints([CallHint::ReadOnly]);
    for other in [
        Restrictions::none().read_only(),
        Restrictions::none().epoch(EPOCH),
        Restrictions::none().epoch(EPOCH + 1).read_only(),
        reader().hints([CallHint::ReadOnly]),
        hinted.clone(),
    ] {
        assert!(!narrowed.narrowed_to(&other), "{other:?}");
    }

    // More blocks, before it or after it, leave it narrowed.
    let further = narrowed.attenuate(&hinted).unwrap();
    assert!(further.narrowed_to(&reader()) && further.narrowed_to(&hinted));
    let later = issued
        .attenuate(&hinted)
        .unwrap()
        .attenuate(&reader())
        .unwrap();
    assert!(later.narrowed_to(&reader()) && later.narrowed_to(&hinted));
    let unread = Credential::from_bytes(&later.to_bytes()).unwrap();
    assert!(unread.narrowed_to(&reader()));

    // The same checks are the same block, whoever wrote it.
    let block = BlockBuilder::new().code(source_of(&reader())).unwrap();
    assert!(with_block(block).narrowed_to(&reader()));
}

#[test]
fn a_block_that_trusts_more_narrows_nothing() {
    let source = source_of(&reader());
    // The same checks in a block that trusts the blocks before it.
    let block = BlockBuilder::new()
        .code(&source)
        .unwrap()
        .scope(biscuit_auth::builder::Scope::Previous);
    let c = with_block(block);
    assert_eq!(c.block_features(1), Some(SCOPES));
    assert!(!c.narrowed_to(&reader()));
    // Checks that trust more, a key or the blocks before them, are other
    // checks.
    for trusting in [datalog_key(9), "previous".to_owned()] {
        let code = source.replace("7;", &format!("7 trusting {trusting};"));
        assert_ne!(code, source);
        let c = with_block(BlockBuilder::new().code(&code).unwrap());
        assert!(c.block_features(1).unwrap().trust_scopes, "{code}");
        assert!(!c.narrowed_to(&reader()), "{code}");
    }
    // So are facts and rules beside them.
    for more in [r#"right("x");"#, r#"allowed($x) <- right($x);"#] {
        let c = with_block(
            BlockBuilder::new()
                .code(format!("{more}\n{source}"))
                .unwrap(),
        );
        assert_eq!(c.block_features(1), Some(BlockFeatures::default()));
        assert!(!c.narrowed_to(&reader()), "{more}");
    }
}

#[test]
fn a_third_party_block_narrows_nothing() {
    let block = BlockBuilder::new().code(source_of(&reader())).unwrap();
    let c = with_third_party_block(block);
    let signed = BlockFeatures {
        external_signature: true,
        ..BlockFeatures::default()
    };
    assert_eq!(c.block_features(1), Some(signed));
    assert!(!c.narrowed_to(&reader()));
    // A block of its own after it narrows it.
    let c = c.attenuate(&reader()).unwrap();
    assert_eq!(c.block_features(2), Some(BlockFeatures::default()));
    assert!(c.narrowed_to(&reader()));
}

#[test]
fn a_block_is_read_from_its_encoding_not_its_print() {
    // One check whose string the token library prints as the two checks
    // of the block, since it prints strings as they are.
    let r = Restrictions::none().read_only().hints([CallHint::ReadOnly]);
    let source = source_of(&r);
    let string = source
        .strip_prefix("check if action(\"")
        .and_then(|s| s.strip_suffix("\");\n"))
        .unwrap();
    let params = std::collections::HashMap::from([(
        "p".to_owned(),
        biscuit_auth::builder::Term::Str(string.to_owned()),
    )]);
    let block = BlockBuilder::new()
        .code_with_params("check if action({p})", params, Default::default())
        .unwrap();
    let forged = with_block(block);
    assert_eq!(forged.block_source(1).unwrap(), source);
    assert_eq!(forged.block_features(1), Some(BlockFeatures::default()));
    assert!(!forged.narrowed_to(&r));
}

#[test]
fn each_restriction_is_written_in_one_form() {
    // The checks of section 14.3 of the protocol, which `narrowed_to`
    // compares a block's checks with, so that the form cannot drift.
    let none = Restrictions::none;
    let peer = format!("hex:{}", "01".repeat(32));
    let admit = r#"action("admit"), service("org.x.kv") or action("admit"), name("org.x.kv")"#;
    let empty_grants = Restrictions {
        grants: Some(BTreeSet::new()),
        ..none()
    };
    for (r, source) in [
        (none(), String::new()),
        (none().epoch(3), "check if epoch($e), $e <= 3".into()),
        (none().peers([[1; 32]]), format!("check if peer({peer})")),
        (none().peers([]), "check if peer($x), false".into()),
        (
            none().actions([Action::Read, Action::Call]),
            r#"check if action("call") or action("read")"#.into(),
        ),
        (none().actions([]), "check if action($x), false".into()),
        (
            none().targets([t("org.x.kv")]),
            r#"check if service("org.x.kv") or name("org.x.kv")"#.into(),
        ),
        (
            none().targets([t("org.x.*")]),
            r#"check if name($n), $n.starts_with("org.x.")"#.into(),
        ),
        (none().targets([Target::any()]), String::new()),
        (none().targets([]), "check if name($x), false".into()),
        (
            none()
                .grant(Action::Admit, [t("org.x.kv")])
                .grant(Action::Connect, [Target::any()]),
            format!(r#"check if {admit} or action("connect")"#),
        ),
        (empty_grants, "check if action($x), false".into()),
        (
            none().hints([CallHint::ReadOnly]),
            r#"check if hint("read-only")"#.into(),
        ),
        (none().hints([]), "check if hint($x), false".into()),
    ] {
        let source = if source.is_empty() {
            source
        } else {
            source + ";\n"
        };
        assert_eq!(source_of(&r), source, "{r:?}");
        let narrowed = alice().attenuate(&r).unwrap();
        assert!(narrowed.narrowed_to(&r), "{r:?}");
    }
}
