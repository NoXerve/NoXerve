//! Each subject's floor in the trust set revokes, at once, every credential
//! of that subject whose subject epoch is below it, and no other subject's,
//! and a checker that predates floors refuses a credential that carries a
//! subject epoch instead of accepting it below a floor.

use biscuit_auth::builder::Algorithm;
use biscuit_auth::error::{Logic, Token};
use biscuit_auth::{AuthorizerBuilder, Biscuit, BlockBuilder, PrivateKey, PublicKey};
use biscuit_auth::{UnverifiedBiscuit, error::FailedCheck};
use noxerve_credential::*;
use proptest::prelude::*;

/// The trust set's revocation epoch in these tests.
const EPOCH: u64 = 7;

fn issuer() -> IssuerKey {
    IssuerKey::from_seed(&[9; 32])
}

fn checker() -> Checker {
    Checker::new(
        TrustSet::new([issuer().public_key()]).at_epoch(EPOCH),
        Policy::new(vec![Rule::group("ops", Action::Call, Target::any())]),
    )
}

/// A credential of `subject`, in the group ops, at the subject epoch
/// `epoch`, or without one.
fn issue(subject: &str, epoch: Option<u64>) -> Credential {
    let mut claims = Claims::new(subject, EPOCH).groups(["ops"]);
    claims.subject_epoch = epoch;
    Credential::issue(&issuer(), &claims).unwrap()
}

fn get() -> Request {
    Request::call("org.x.kv", "store.get", CallHint::ReadOnly)
}

/// `checker` with the floor of `subject` at `floor`.
fn floored(checker: &Checker, subject: &str, floor: u64) -> Checker {
    let mut out = checker.clone();
    out.trust = out.trust.with_floor(subject, floor);
    out
}

#[test]
fn a_credential_below_its_subjects_floor_is_revoked() {
    let checker = checker();
    let alice = issue("alice", Some(3));
    let bytes = alice.to_bytes();
    // Without an entry the floor is 0.
    assert_eq!(checker.trust.floor("alice"), 0);
    assert!(checker.check(&bytes, &get()).is_ok());
    // A floor below the subject epoch, and one at it, leave it valid.
    assert!(floored(&checker, "alice", 2).check(&bytes, &get()).is_ok());
    assert!(floored(&checker, "alice", 3).check(&bytes, &get()).is_ok());
    // A floor above it revokes it, naming the issued credential.
    assert_eq!(
        floored(&checker, "alice", 4).check(&bytes, &get()),
        Err(Refusal::Revoked(alice.id()))
    );
    assert_eq!(
        floored(&checker, "alice", u64::MAX).check(&bytes, &get()),
        Err(Refusal::Revoked(alice.id()))
    );
    assert_eq!(Refusal::Revoked(alice.id()).name(), "revoked");

    // Without a subject epoch, a credential counts as issued at 0.
    let old = issue("alice", None);
    assert!(
        floored(&checker, "alice", 0)
            .check(&old.to_bytes(), &get())
            .is_ok()
    );
    assert_eq!(
        floored(&checker, "alice", 1).check(&old.to_bytes(), &get()),
        Err(Refusal::Revoked(old.id()))
    );

    // Every credential derived from a revoked one is revoked with it.
    let copy = alice.attenuate(&Restrictions::none().read_only()).unwrap();
    assert_eq!(
        floored(&checker, "alice", 4).check(&copy.to_bytes(), &get()),
        Err(Refusal::Revoked(alice.id()))
    );
}

#[test]
fn a_floor_revokes_its_subject_only() {
    let bob = issue("bob", Some(1));
    let carol = issue("carol", None);
    // Floors of other subjects, high ones among them.
    let checker = floored(&floored(&checker(), "alice", 9), "dave", u64::MAX);
    assert_eq!(
        checker.check(&bob.to_bytes(), &get()).unwrap().subject,
        "bob"
    );
    assert_eq!(
        checker.check(&carol.to_bytes(), &get()).unwrap().subject,
        "carol"
    );
    // A floor is per subject, not per group, and bob shares carol's group.
    let checker = floored(&checker, "bob", 2);
    assert!(checker.check(&bob.to_bytes(), &get()).is_err());
    assert!(checker.check(&carol.to_bytes(), &get()).is_ok());
}

#[test]
fn a_floor_raised_after_verifying_is_read_when_authorizing() {
    let checker = checker();
    let alice = issue("alice", Some(3));
    let verified = checker.verify(&alice.to_bytes()).unwrap();
    assert_eq!(verified.subject(), "alice");
    assert_eq!(verified.subject_epoch(), 3);
    assert!(checker.authorize(&verified, &get()).is_ok());
    let later = floored(&checker, "alice", 4);
    assert_eq!(
        later.authorize(&verified, &get()),
        Err(Refusal::Revoked(alice.id()))
    );
    assert_eq!(
        later.verify(&alice.to_bytes()).unwrap_err(),
        Refusal::Revoked(alice.id())
    );
    assert_eq!(
        checker
            .verify(&issue("bob", None).to_bytes())
            .unwrap()
            .subject_epoch(),
        0
    );
}

#[test]
fn the_issued_block_states_the_subject_epoch_and_its_check() {
    let block = issue("alice", Some(3)).block_source(0).unwrap();
    assert!(block.contains("subject_epoch(3);"), "{block}");
    assert!(
        block.contains("check if floor($f), subject_epoch($e), $f <= $e;"),
        "{block}"
    );
    let block = issue("alice", None).block_source(0).unwrap();
    assert!(!block.contains("subject_epoch"), "{block}");
    assert!(!block.contains("floor"), "{block}");
}

/// Authorizes `credential` for a read-only call of `org.x.kv.store.get` as
/// a checker that predates floors did, with the request facts of the
/// protocol's section 14.6 at that time, which state no `floor`, and the
/// single policy `allow if true`, within the bounds of the real checker,
/// whose time bound never decides.
fn checked_before_floors(credential: &Credential) -> Result<usize, Token> {
    let root = PublicKey::from_bytes(&issuer().public_key(), Algorithm::Ed25519).unwrap();
    let token: Biscuit = UnverifiedBiscuit::from(credential.to_bytes())
        .unwrap()
        .verify(root)
        .unwrap();
    AuthorizerBuilder::new()
        .code(
            r#"epoch(7); action("call"); action("read"); service("org.x.kv");
               name("org.x.kv.store.get"); hint("read-only");"#,
        )?
        .policy("allow if true")?
        .set_limits(checker_limits())
        .build(&token)?
        .authorize()
}

#[test]
fn a_checker_that_predates_floors_refuses_a_subject_epoch() {
    // Without a subject epoch, the old check passes, as it did.
    assert!(checked_before_floors(&issue("alice", None)).is_ok());
    // With one, the issued block's check fails there, so the old checker
    // refuses it, with `restricted`, since the check reads no predicate it
    // knows. It never accepts the credential, whatever the floor.
    let refused = checked_before_floors(&issue("alice", Some(3))).unwrap_err();
    let Token::FailedLogic(Logic::Unauthorized { checks, .. }) = refused else {
        panic!("{refused:?}")
    };
    let [FailedCheck::Block(failed)] = &checks[..] else {
        panic!("{checks:?}")
    };
    assert_eq!(failed.block_id, 0);
    assert_eq!(
        failed.rule,
        "check if floor($f), subject_epoch($e), $f <= $e"
    );
    // Copies made from it carry the check too.
    let copy = issue("alice", Some(3))
        .attenuate(&Restrictions::none().read_only())
        .unwrap();
    assert!(checked_before_floors(&copy).is_err());
}

/// `alice`, at the subject epoch 3, with an attenuation block of its
/// holder's that holds `code`.
fn with_block(code: &str) -> Vec<u8> {
    let alice = UnverifiedBiscuit::from(issue("alice", Some(3)).to_bytes()).unwrap();
    let next = PrivateKey::from_bytes(&[0x21; 32], Algorithm::Ed25519).unwrap();
    alice
        .append_with_key(&next, BlockBuilder::new().code(code).unwrap())
        .unwrap()
        .to_vec()
        .unwrap()
}

#[test]
fn holders_cannot_lift_a_floor() {
    let checker = floored(&checker(), "alice", 4);
    // Facts of an attenuation block are not trusted, neither a higher
    // subject epoch nor another subject, and a block that states a floor
    // is malformed, since only the checker states one.
    let forged = with_block(r#"subject_epoch(99); subject("bob");"#);
    assert!(matches!(
        checker.check(&forged, &get()),
        Err(Refusal::Revoked(_))
    ));
    let forged = with_block(r#"subject_epoch(99); floor(0);"#);
    assert_eq!(checker.check(&forged, &get()), Err(Refusal::Malformed));
    // A holder may narrow by the floor, never widen.
    let checker = floored(&self::checker(), "alice", 2);
    let narrowed = with_block("check if floor($f), $f <= 1;");
    assert_eq!(checker.check(&narrowed, &get()), Err(Refusal::Restricted));
    let narrowed = with_block("check if floor($f), $f <= 2;");
    assert!(checker.check(&narrowed, &get()).is_ok());
}

#[test]
fn a_subject_epoch_is_one_integer_that_is_not_negative() {
    let checker = checker();
    let root = PrivateKey::from_bytes(&[9; 32], Algorithm::Ed25519).unwrap();
    let crafted = |code: &str| {
        Biscuit::builder()
            .code(code)
            .unwrap()
            .root_key_id(key_id(&issuer().public_key()))
            .build(&root)
            .unwrap()
            .to_vec()
            .unwrap()
    };
    const CHECK: &str = "check if floor($f), subject_epoch($e), $f <= $e;";
    for epochs in [
        "subject_epoch(1); subject_epoch(2);",
        "subject_epoch(-1);",
        r#"subject_epoch("1");"#,
    ] {
        let code = format!(r#"subject("alice"); group("ops"); {epochs} {CHECK}"#);
        assert_eq!(
            checker.check(&crafted(&code), &get()),
            Err(Refusal::Malformed),
            "{code}"
        );
    }
    let one = crafted(&format!(
        r#"subject("alice"); group("ops"); subject_epoch(5); {CHECK}"#
    ));
    assert!(checker.check(&one, &get()).is_ok());
    assert_eq!(checker.verify(&one).unwrap().subject_epoch(), 5);
}

#[test]
fn an_issued_block_that_states_a_subject_epoch_holds_the_floor_check() {
    let checker = checker();
    let root = PrivateKey::from_bytes(&[9; 32], Algorithm::Ed25519).unwrap();
    let crafted = |code: &str| {
        Biscuit::builder()
            .code(code)
            .unwrap()
            .root_key_id(key_id(&issuer().public_key()))
            .build(&root)
            .unwrap()
            .to_vec()
            .unwrap()
    };
    // Without the check, checkers that predate floors would accept it below
    // a floor, so every checker refuses it. So does it refuse the check
    // twice, or without a subject epoch.
    const CHECK: &str = "check if floor($f), subject_epoch($e), $f <= $e;";
    let twice = format!(r#"subject("alice"); group("ops"); subject_epoch(5); {CHECK} {CHECK}"#);
    let alone = format!(r#"subject("alice"); group("ops"); {CHECK}"#);
    for code in [
        r#"subject("alice"); group("ops"); subject_epoch(5);"#,
        r#"subject("alice"); group("ops"); subject_epoch(5); check if floor($f);"#,
        r#"subject("alice"); group("ops"); subject_epoch(5); check if floor($f), $f <= 5;"#,
        &twice,
        &alone,
    ] {
        assert_eq!(
            checker.check(&crafted(code), &get()),
            Err(Refusal::Malformed),
            "{code}"
        );
    }
    // The check in a holder's block does not count.
    let unchecked = UnverifiedBiscuit::from(crafted(
        r#"subject("alice"); group("ops"); subject_epoch(5);"#,
    ))
    .unwrap();
    let next = PrivateKey::from_bytes(&[0x22; 32], Algorithm::Ed25519).unwrap();
    let block = BlockBuilder::new()
        .code("check if floor($f), subject_epoch($e), $f <= $e;")
        .unwrap();
    let appended = unchecked.append_with_key(&next, block).unwrap();
    assert_eq!(
        checker.check(&appended.to_vec().unwrap(), &get()),
        Err(Refusal::Malformed)
    );
}

#[test]
fn subject_epochs_stay_within_a_datalog_integer() {
    let claims = |epoch| {
        Claims::new("alice", EPOCH)
            .groups(["ops"])
            .subject_epoch(epoch)
    };
    for epoch in [MAX_SUBJECT_EPOCH + 1, u64::MAX] {
        assert_eq!(
            Credential::issue(&issuer(), &claims(epoch)).unwrap_err(),
            Error::SubjectEpoch(epoch)
        );
    }
    let largest = Credential::issue(&issuer(), &claims(MAX_SUBJECT_EPOCH)).unwrap();
    let bytes = largest.to_bytes();
    let checker = checker();
    assert_eq!(
        checker.verify(&bytes).unwrap().subject_epoch(),
        MAX_SUBJECT_EPOCH
    );
    let at = floored(&checker, "alice", MAX_SUBJECT_EPOCH);
    assert!(at.check(&bytes, &get()).is_ok());
    // A floor beyond it, which a runtime refuses to hold, still revokes.
    let above = floored(&checker, "alice", MAX_SUBJECT_EPOCH + 1);
    assert_eq!(
        above.check(&bytes, &get()),
        Err(Refusal::Revoked(largest.id()))
    );
}

proptest! {
    /// A floor refuses exactly the credentials of its own subject whose
    /// subject epoch, 0 without one, is below it.
    #[test]
    fn a_floor_refuses_exactly_its_subjects_credentials_below_it(
        epoch in proptest::option::of(0u64..6),
        floors in proptest::collection::vec((0usize..3, 0u64..6), 0..4),
        holder in 0usize..3,
    ) {
        const SUBJECTS: [&str; 3] = ["alice", "bob", "carol"];
        let mut checker = checker();
        for (subject, floor) in &floors {
            checker.trust.floors.insert(SUBJECTS[*subject].into(), *floor);
        }
        let credential = issue(SUBJECTS[holder], epoch);
        let floor = checker.trust.floor(SUBJECTS[holder]);
        let got = checker.check(&credential.to_bytes(), &get());
        if floor > epoch.unwrap_or(0) {
            prop_assert_eq!(got, Err(Refusal::Revoked(credential.id())));
        } else {
            prop_assert!(got.is_ok(), "{:?}", got);
        }
    }
}
