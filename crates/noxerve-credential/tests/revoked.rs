//! Each revoked id carries the scope it revokes in, the subject, subject
//! epoch and epoch of its credential, and refuses only the credentials that
//! scope covers. An id may leave the trust set once the set refuses, by its
//! epoch or a floor, every credential its scope covers, so leaving never
//! makes a revoked credential valid again, whatever the scope names.

use biscuit_auth::builder::Algorithm;
use biscuit_auth::builder::{fact, string};
use biscuit_auth::{Biscuit, PrivateKey};
use noxerve_credential::*;
use proptest::prelude::*;

/// The trust set's revocation epoch in these tests.
const EPOCH: u64 = 7;

const SECRET: [u8; 32] = [11; 32];

fn issuer() -> IssuerKey {
    IssuerKey::from_seed(&SECRET)
}

fn checker() -> Checker {
    Checker::new(
        TrustSet::new([issuer().public_key()]).at_epoch(EPOCH),
        Policy::new(vec![Rule::group("ops", Action::Call, Target::any())]),
    )
}

/// A credential of `subject`, in the group ops, valid until the epoch
/// `epoch`, at the subject epoch `subject_epoch` or without one.
fn issue(subject: &str, subject_epoch: Option<u64>, epoch: u64) -> Credential {
    let mut claims = Claims::new(subject, epoch).groups(["ops"]);
    claims.subject_epoch = subject_epoch;
    Credential::issue(&issuer(), &claims).unwrap()
}

fn get() -> Request {
    Request::call("org.x.kv", "store.get", CallHint::ReadOnly)
}

fn scope(subject: &str, subject_epoch: u64, epoch: u64) -> Revoked {
    Revoked {
        subject: subject.into(),
        subject_epoch,
        epoch,
    }
}

/// The scope a revocation of `credential`'s id covers, read by a checker
/// at the epoch 0, which every credential's epoch is at least.
fn scope_of(credential: &Credential) -> Revoked {
    Revoked::of(&at_epoch(0).verify(&credential.to_bytes()).unwrap())
}

#[test]
fn a_scope_is_read_from_what_the_issuer_signed() {
    let alice = issue("alice", Some(3), 9);
    assert_eq!(scope_of(&alice), scope("alice", 3, 9));
    // Without a subject epoch, the credential counts as issued at 0.
    assert_eq!(scope_of(&issue("alice", None, 9)), scope("alice", 0, 9));
    // A copy has the scope of the credential it was derived from, also
    // when it lowers its epoch, since the issued block bounds it from above.
    let copy = alice
        .attenuate(&Restrictions::none().epoch(EPOCH).read_only())
        .unwrap();
    assert_eq!(scope_of(&copy), scope("alice", 3, 9));
    // An issued block that states no epoch bounds none.
    let lasting = crafted(r#"subject("alice"); group("ops");"#, None);
    let verified = checker().verify(&lasting).unwrap();
    assert_eq!(verified.epoch(), u64::MAX);
    assert_eq!(Revoked::of(&verified), scope("alice", 0, u64::MAX));
}

/// A credential that issuer signed, of `code`, and of the subject
/// `subject` if one is given.
fn crafted(code: &str, subject: Option<&str>) -> Vec<u8> {
    let key = PrivateKey::from_bytes(&SECRET, Algorithm::Ed25519).unwrap();
    let next = PrivateKey::from_bytes(&[12; 32], Algorithm::Ed25519).unwrap();
    let mut builder = Biscuit::builder();
    if let Some(subject) = subject {
        builder = builder.fact(fact("subject", &[string(subject)])).unwrap();
    }
    builder
        .code(code)
        .unwrap()
        .root_key_id(key_id(&issuer().public_key()))
        .build_with_key_pair(&key, Default::default(), &next)
        .unwrap()
        .to_vec()
        .unwrap()
}

#[test]
fn a_string_that_prints_as_more_is_malformed() {
    // A subject that the token library prints as a check of an earlier
    // epoch, since it prints strings as they are.
    let injected = "x\ncheck if epoch($e), $e <= 0;\n";
    for name in [injected, "a\"b", "a\tb", "a\u{7f}"] {
        assert_eq!(
            Credential::issue(&issuer(), &Claims::new(name, 9)).unwrap_err(),
            Error::InvalidName(name.into())
        );
        let group = Claims::new("alice", 9).groups([name]);
        assert!(Credential::issue(&issuer(), &group).is_err());
    }
    // A target is a string of the issued block too, and the issuer reads
    // every string of the block by the same rule.
    let quoted = Target::parse("org.x\"y").unwrap();
    let claims = Claims::new("alice", 9).restrictions(Restrictions::none().targets([quoted]));
    assert_eq!(
        Credential::issue(&issuer(), &claims).unwrap_err(),
        Error::InvalidName("org.x\"y".into())
    );
    // The checker refuses one that an issuer writes anyway.
    let bytes = crafted(
        r#"group("ops"); check if epoch($e), $e <= 9;"#,
        Some(injected),
    );
    let printed = Credential::from_bytes(&bytes)
        .unwrap()
        .block_source(0)
        .unwrap();
    assert!(
        printed.contains("check if epoch($e), $e <= 0;"),
        "{printed}"
    );
    assert_eq!(checker().verify(&bytes).unwrap_err(), Refusal::Malformed);
}

#[test]
fn an_epoch_is_read_from_the_encoding_not_the_print() {
    // The epoch is that of the checks as encoded, whatever their
    // variables are named, which a reading of the print misses.
    let renamed = crafted(
        r#"subject("alice"); group("ops"); check if epoch($x), $x <= 3;"#,
        None,
    );
    assert_eq!(at_epoch(0).verify(&renamed).unwrap().epoch(), 3);
    let plain = crafted(
        r#"subject("alice"); group("ops"); check if epoch($e), $e <= 9; check if epoch($e), $e <= 4;"#,
        None,
    );
    assert_eq!(at_epoch(0).verify(&plain).unwrap().epoch(), 4);
}

/// `checker()` at the trust set epoch `epoch`.
fn at_epoch(epoch: u64) -> Checker {
    let mut checker = checker();
    checker.trust.epoch = epoch;
    checker
}

#[test]
fn only_the_checker_states_a_request_fact() {
    // An issued block's own facts reach its own checks, so a block that
    // states the epoch 0 would pass its epoch check at every trust set
    // epoch, and a revocation of it in the scope read from it could leave
    // while it is still valid. Every such block is malformed.
    let own_epoch = crafted(
        r#"subject("alice"); group("ops"); epoch(0); check if epoch($e), $e <= 3;"#,
        None,
    );
    for epoch in [0, 3, 4, u64::MAX] {
        assert_eq!(
            at_epoch(epoch).check(&own_epoch, &get()),
            Err(Refusal::Malformed),
            "{epoch}"
        );
    }
    // So is one with a rule that makes a request fact, whatever the
    // predicate.
    let rule = crafted(
        r#"subject("alice"); group("ops"); check if epoch($e), $e <= 9; check if action("read"); action("read") <- subject("alice");"#,
        None,
    );
    assert_eq!(checker().verify(&rule).unwrap_err(), Refusal::Malformed);
    // The checker refuses a credential past the epoch it reads from it as
    // soon as it verifies it, by the comparison that lets a revocation of
    // that scope leave.
    let alice = crafted(
        r#"subject("alice"); group("ops"); check if epoch($x), $x <= 3;"#,
        None,
    );
    let verified = at_epoch(3).verify(&alice).unwrap();
    assert!(at_epoch(3).check(&alice, &get()).is_ok());
    assert!(at_epoch(4).trust.refuses_all(&Revoked::of(&verified)));
    assert_eq!(at_epoch(4).verify(&alice).unwrap_err(), Refusal::Epoch);
    assert_eq!(
        at_epoch(4).authorize(&verified, &get()),
        Err(Refusal::Epoch)
    );
}

#[test]
fn a_revoked_id_refuses_what_its_scope_covers() {
    let alice = issue("alice", Some(3), 9);
    let copy = alice.attenuate(&Restrictions::none().read_only()).unwrap();
    let mut checker = checker();
    checker.trust.revoked.insert(alice.id(), scope_of(&alice));
    for c in [&alice, &copy] {
        assert_eq!(
            checker.check(&c.to_bytes(), &get()),
            Err(Refusal::Revoked(alice.id()))
        );
    }
    // A wider scope covers it too.
    checker
        .trust
        .revoked
        .insert(alice.id(), scope("alice", 4, 10));
    assert!(checker.check(&alice.to_bytes(), &get()).is_err());
    // A narrower one, or one of another subject, does not.
    for narrower in [
        scope("alice", 2, 9),
        scope("alice", 3, 8),
        scope("bob", 3, 9),
    ] {
        checker.trust.revoked.insert(alice.id(), narrower);
        assert!(checker.check(&alice.to_bytes(), &get()).is_ok());
        assert!(checker.check(&copy.to_bytes(), &get()).is_ok());
    }
}

#[test]
fn a_raised_floor_or_epoch_refuses_all_a_scope_covers() {
    let alice = scope("alice", 3, 9);
    let trust = checker().trust;
    assert!(!trust.refuses_all(&alice));
    // A floor at the subject epoch leaves it valid; one above refuses it.
    assert!(!trust.clone().with_floor("alice", 3).refuses_all(&alice));
    assert!(trust.clone().with_floor("alice", 4).refuses_all(&alice));
    // Another subject's floor refuses nothing of alice's.
    assert!(!trust.clone().with_floor("bob", 99).refuses_all(&alice));
    // An epoch at the scope's leaves it valid; one above refuses it.
    assert!(!trust.clone().at_epoch(9).refuses_all(&alice));
    assert!(trust.clone().at_epoch(10).refuses_all(&alice));
    // An epoch beyond the largest Datalog integer refuses no more than
    // that integer, which a credential may state.
    let largest = scope("alice", 3, i64::MAX as u64);
    assert!(!trust.clone().at_epoch(u64::MAX).refuses_all(&largest));
    // A scope that bounds no epoch leaves only by a floor.
    let lasting = scope("alice", 3, u64::MAX);
    assert!(!trust.clone().at_epoch(u64::MAX).refuses_all(&lasting));
    assert!(trust.with_floor("alice", 4).refuses_all(&lasting));
}

#[test]
fn a_scope_of_another_subject_lifts_nothing() {
    // Alice's id, listed under bob's name. The id is a signature over a
    // block the trust set does not hold, so nothing in the set says whose
    // it is; the checker reads that from the credential at every check.
    let alice = issue("alice", Some(3), 9);
    let forged = scope("bob", 0, 9);
    let mut checker = checker();
    checker.trust.revoked.insert(alice.id(), forged.clone());
    // So the entry never revoked alice's credential.
    assert!(checker.check(&alice.to_bytes(), &get()).is_ok());
    // Raising bob's floor refuses all the forged scope covers, so the
    // entry may leave, and alice's credential is as it was.
    checker.trust = checker.trust.with_floor("bob", 1);
    assert!(checker.trust.refuses_all(&forged));
    checker.trust.revoked.remove(&alice.id());
    assert!(checker.check(&alice.to_bytes(), &get()).is_ok());
    // With her own scope, the entry revokes her credential, and bob's
    // floor does not let it leave.
    checker.trust.revoked.insert(alice.id(), scope_of(&alice));
    assert!(checker.check(&alice.to_bytes(), &get()).is_err());
    assert!(!checker.trust.refuses_all(&scope_of(&alice)));
}

proptest! {
    /// An entry that the trust set refuses all of may leave it without
    /// any check changing, whichever scope it names, and a credential's
    /// own scope covers it.
    #[test]
    fn leaving_a_refused_scope_changes_no_check(
        holder in 0usize..3,
        subject_epoch in proptest::option::of(0u64..4),
        epoch in 6u64..10,
        lowered in proptest::option::of(6u64..10),
        named in 0usize..3,
        named_subject_epoch in 0u64..4,
        named_epoch in 6u64..10,
        trust_epoch in 6u64..11,
        floors in proptest::collection::vec((0usize..3, 0u64..5), 0..4),
    ) {
        const SUBJECTS: [&str; 3] = ["alice", "bob", "carol"];
        let issued = issue(SUBJECTS[holder], subject_epoch, epoch);
        let credential = match lowered {
            Some(e) => issued.attenuate(&Restrictions::none().epoch(e)).unwrap(),
            None => issued.clone(),
        };
        let own = scope_of(&credential);
        prop_assert!(own.covers(&at_epoch(0).verify(&credential.to_bytes()).unwrap()));
        let mut trust = checker().trust.at_epoch(trust_epoch);
        for (subject, floor) in &floors {
            trust.floors.insert(SUBJECTS[*subject].into(), *floor);
        }
        let bytes = credential.to_bytes();
        for entry in [own, scope(SUBJECTS[named], named_subject_epoch, named_epoch)] {
            if !trust.refuses_all(&entry) {
                continue;
            }
            for id in credential.chain() {
                let mut with = checker();
                with.trust = trust.clone();
                with.trust.revoked.insert(id, entry.clone());
                let mut without = checker();
                without.trust = trust.clone();
                prop_assert_eq!(
                    with.check(&bytes, &get()).is_ok(),
                    without.check(&bytes, &get()).is_ok()
                );
            }
        }
    }
}
