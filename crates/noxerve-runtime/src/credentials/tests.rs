//! Tests of the credentials a worker checks, and of what a change of the
//! trust set touches.

use super::*;
use noxerve_credential::{
    Action, Claims, Credential, IssuerKey, MAX_SUBJECT_EPOCH, Restrictions, Rule, Target,
};

fn issuer() -> IssuerKey {
    IssuerKey::from_seed(&[3; 32])
}

fn credentials() -> Credentials {
    Credentials::new(
        TrustSet::new([issuer().public_key()]).at_epoch(4),
        Policy::new(vec![Rule::group(
            "ops",
            Action::Call,
            Target::parse("org.x.kv.store.*").unwrap(),
        )]),
    )
    .unwrap()
}

fn issue(subject: &str, groups: &[&str]) -> Vec<u8> {
    Credential::issue(&issuer(), &Claims::new(subject, 4).groups(groups))
        .unwrap()
        .to_bytes()
}

fn ask<'a>(function: &'a str, held: Option<Arc<Held>>, from_group: bool) -> Asked<'a> {
    Asked {
        service: "org.x.kv",
        function,
        law: Law::ReadOnly,
        held,
        peer: PeerId([9; 32]),
        from_group,
    }
}

fn access() -> Access {
    Access::new(
        [
            ("store.get".into(), "store.get".into(), vec![Who::Anyone]),
            (
                "example:kv/store@1.0.0.get".into(),
                "store.get".into(),
                vec![Who::Anyone],
            ),
            (
                "store.who".into(),
                "store.who".into(),
                vec![Who::Authenticated],
            ),
            (
                "store.admin".into(),
                "store.admin".into(),
                vec![Who::Subject("root".into())],
            ),
        ],
        vec![],
    )
}

#[test]
fn calls_are_admitted_by_access_or_policy() {
    let creds = credentials();
    let access = access();
    let held = |bytes: Vec<u8>| Some(Arc::new(Held::new(bytes)));
    // Open to anyone, with or without a credential.
    assert_eq!(
        admit_call(Some(&creds), &access, ask("store.get", None, false)).unwrap(),
        None
    );
    let alice = issue("alice", &["ops"]);
    let caller = admit_call(
        Some(&creds),
        &access,
        ask("example:kv/store@1.0.0.get", held(alice.clone()), false),
    )
    .unwrap()
    .unwrap();
    assert_eq!(caller.subject, "alice");
    assert!(caller.in_group("ops"));
    assert_eq!(caller.credential(), &alice[..]);
    assert_eq!(caller.peer, Some(PeerId([9; 32])));
    // A credential is needed.
    let denied = admit_call(Some(&creds), &access, ask("store.who", None, false));
    assert_eq!(denied.unwrap_err().kind, FailureKind::Denied);
    let bob = issue("bob", &[]);
    assert!(
        admit_call(
            Some(&creds),
            &access,
            ask("store.who", held(bob.clone()), false)
        )
        .is_ok()
    );
    // Only root, or the deployment's policy.
    assert!(
        admit_call(
            Some(&creds),
            &access,
            ask("store.admin", held(bob.clone()), false)
        )
        .is_err()
    );
    assert!(
        admit_call(
            Some(&creds),
            &access,
            ask("store.admin", held(alice.clone()), false)
        )
        .is_ok()
    );
    // Not listed: the default, empty here, so the policy only.
    assert!(
        admit_call(
            Some(&creds),
            &access,
            ask("store.put", held(alice.clone()), false)
        )
        .is_ok()
    );
    assert!(
        admit_call(
            Some(&creds),
            &access,
            ask("store.put", held(bob.clone()), false)
        )
        .is_err()
    );
    // A worker of the group checked who may call; the credential still
    // has to be valid.
    assert!(admit_call(Some(&creds), &access, ask("store.put", held(bob), true)).is_ok());
    let revoked = Credentials::new(
        TrustSet::new([issuer().public_key()]).at_epoch(5),
        Policy::default(),
    )
    .unwrap();
    let refused = admit_call(
        Some(&revoked),
        &access,
        ask("store.get", held(alice.clone()), true),
    );
    assert!(refused.unwrap_err().message.contains("epoch"));
    // Without credentials, a credential counts for nothing.
    assert_eq!(
        admit_call(None, &access, ask("store.get", held(alice.clone()), false)).unwrap(),
        None
    );
    assert!(admit_call(None, &access, ask("store.who", held(alice), false)).is_err());
}

#[test]
fn a_credential_is_checked_once_until_the_trust_set_changes() {
    let creds = credentials();
    let access = access();
    let alice = Credential::issue(&issuer(), &Claims::new("alice", 4).groups(["ops"])).unwrap();
    let read = alice.attenuate(&Restrictions::none().read_only()).unwrap();
    let held = Arc::new(Held::new(read.to_bytes()));
    for _ in 0..3 {
        let asked = ask("store.get", Some(held.clone()), false);
        assert!(admit_call(Some(&creds), &access, asked).is_ok());
    }
    assert_eq!(held.checked.lock().unwrap().results.len(), 1);
    // Attenuated to reads only: a `once` function is refused.
    let mut put = ask("store.put", Some(held.clone()), false);
    put.law = Law::Once;
    assert!(admit_call(Some(&creds), &access, put).is_err());
    // Revoking the parent revokes the copy, at once.
    let mut trust = creds.trust();
    trust.revoked.insert(alice.id());
    creds.set_trust(trust).unwrap();
    let again = admit_call(Some(&creds), &access, ask("store.get", Some(held), false));
    assert!(again.unwrap_err().message.contains("revoked"));
    // The epoch only grows.
    assert_eq!(
        creds.set_trust(TrustSet::new([issuer().public_key()])),
        Err(RefusedTrust::Epoch {
            held: 4,
            offered: 0,
        })
    );
}

#[test]
fn a_raised_floor_revokes_its_subject_at_the_next_use() {
    let creds = credentials();
    let access = access();
    let claims = |subject: &str| Claims::new(subject, 4).groups(["ops"]).subject_epoch(2);
    let alice = Credential::issue(&issuer(), &claims("alice")).unwrap();
    let bob = Credential::issue(&issuer(), &claims("bob")).unwrap();
    let held = |c: &Credential| Some(Arc::new(Held::new(c.to_bytes())));
    let (alice, bob) = (held(&alice), held(&bob));
    let call = |held: &Option<Arc<Held>>| {
        admit_call(Some(&creds), &access, ask("store.put", held.clone(), false))
    };
    assert!(call(&alice).is_ok());
    assert!(call(&bob).is_ok());
    // At the floor, still valid; past it, revoked at the next use,
    // although the result was kept. Bob's floor is his own.
    creds
        .set_trust(creds.trust().with_floor("alice", 2))
        .unwrap();
    assert!(call(&alice).is_ok());
    creds
        .set_trust(creds.trust().with_floor("alice", 3))
        .unwrap();
    let refused = call(&alice).unwrap_err();
    assert_eq!(refused.kind, FailureKind::Denied);
    assert!(refused.message.contains("(revoked)"), "{}", refused.message);
    assert!(call(&bob).is_ok());
    // A policy change keeps it revoked.
    creds.set_policy(creds.policy());
    assert!(call(&alice).is_err());
    // A floor only grows. A trust set that lowers one, or drops one
    // above 0, is refused, and nothing changes.
    let older = creds.set_trust(creds.trust().with_floor("alice", 1));
    assert_eq!(
        older,
        Err(RefusedTrust::Floor {
            subject: "alice".into(),
            held: 3,
            offered: 1,
        })
    );
    let mut dropped = creds.trust();
    dropped.floors.clear();
    assert!(matches!(
        creds.set_trust(dropped),
        Err(RefusedTrust::Floor { offered: 0, .. })
    ));
    assert_eq!(creds.trust().floor("alice"), 3);
    assert!(call(&alice).is_err());
    // A floor of 0 is no floor, and may be dropped.
    creds
        .set_trust(creds.trust().with_floor("carol", 0))
        .unwrap();
    let mut without = creds.trust();
    without.floors.remove("carol");
    creds.set_trust(without).unwrap();
    // Floors stay within the subject epochs a credential states.
    let too_high = creds.set_trust(creds.trust().with_floor("bob", MAX_SUBJECT_EPOCH + 1));
    assert_eq!(
        too_high,
        Err(RefusedTrust::TooHigh {
            subject: "bob".into(),
            floor: MAX_SUBJECT_EPOCH + 1,
        })
    );
    creds
        .set_trust(creds.trust().with_floor("bob", MAX_SUBJECT_EPOCH))
        .unwrap();
    assert!(call(&bob).is_err());
}

#[test]
fn a_change_rechecks_only_the_credentials_it_touches() {
    let creds = credentials();
    let access = access();
    let claims = |subject: &str| Claims::new(subject, 4).groups(["ops"]).subject_epoch(2);
    let alice = Credential::issue(&issuer(), &claims("alice")).unwrap();
    let bob = Credential::issue(&issuer(), &claims("bob")).unwrap();
    let held = |c: &Credential| Arc::new(Held::new(c.to_bytes()));
    let (a, b) = (held(&alice), held(&bob));
    let call = |held: &Arc<Held>| {
        admit_call(
            Some(&creds),
            &access,
            ask("store.get", Some(held.clone()), false),
        )
    };
    let kept = |held: &Arc<Held>| held.checked.lock().unwrap().results.len();
    assert!(call(&a).is_ok() && call(&b).is_ok());
    let (since, _) = creds.changes();

    // Alice's floor rises. Bob's result stays, alice's is checked again.
    creds.raise_floor("alice", 3).unwrap();
    let checks = |held: &Arc<Held>| {
        let state = creds.read();
        let checked = held.checked.lock().unwrap();
        match &checked.verified {
            Some(Ok(v)) => state.stamps.touches(v, checked.version),
            _ => false,
        }
    };
    assert!(checks(&a) && !checks(&b));
    assert!(call(&a).is_err());
    assert!(call(&b).is_ok());
    assert_eq!(kept(&b), 1);
    let (touched, now) = creds.touched_since(since);
    assert_eq!(touched, Touched::Keys(vec![Key::Subject("alice".into())]));

    // Revoking bob's id touches bob's credential, and what derives
    // from it.
    creds.revoke(bob.id());
    assert!(checks(&b) && !checks(&a));
    assert!(call(&b).is_err());
    let (touched, then) = creds.touched_since(now);
    assert_eq!(touched, Touched::Keys(vec![Key::Id(bob.id())]));
    // What a change touches is read once per key, by the latest change of
    // it. Raising alice's floor again moves her key, and a whole trust set
    // with the same change touches the same.
    creds.raise_floor("alice", 4).unwrap();
    assert_eq!(
        creds.touched_since(since).0,
        Touched::Keys(vec![Key::Id(bob.id()), Key::Subject("alice".into())])
    );
    assert_eq!(
        creds.touched_since(then).0,
        Touched::Keys(vec![Key::Subject("alice".into())])
    );
    let (whole, _) = creds.changes();
    creds
        .set_trust(creds.trust().with_floor("dave", 1))
        .unwrap();
    assert_eq!(
        creds.touched_since(whole).0,
        Touched::Keys(vec![Key::Subject("dave".into())])
    );
    // A change that changes nothing tells no one.
    let (same, _) = creds.changes();
    creds.raise_floor("dave", 1).unwrap();
    creds.revoke(bob.id());
    assert_eq!(creds.version(), same);
    assert!(matches!(
        creds.raise_floor("dave", 0),
        Err(RefusedTrust::Floor { .. })
    ));
    assert!(matches!(
        creds.raise_floor("dave", MAX_SUBJECT_EPOCH + 1),
        Err(RefusedTrust::TooHigh { .. })
    ));

    // A raised epoch, or a policy change, touches every credential.
    creds.set_trust(creds.trust().at_epoch(5)).unwrap();
    assert_eq!(creds.touched_since(now).0, Touched::Every);
    let (later, _) = creds.changes();
    creds.set_policy(creds.policy());
    assert_eq!(creds.touched_since(later).0, Touched::Every);

    // An admission credential says what touches it.
    let carol = Credential::issue(&issuer(), &Claims::new("carol", 5)).unwrap();
    let admitted = creds.admission(&carol.to_bytes(), &Request::admit("org.x.kv"));
    assert_eq!(admitted.version, creds.version());
    assert_eq!(
        admitted.keys,
        vec![Key::Subject("carol".into()), Key::Id(carol.id())]
    );
    // One whose check fails before its subject is known says nothing.
    let refused = creds.admission(&bob.to_bytes(), &Request::admit("org.x.kv"));
    assert!(refused.result.is_err() && refused.keys.is_empty());
}

#[test]
fn numbers_are_reused_oldest_first() {
    let mut sent = Sent::default();
    let creds: Vec<Arc<[u8]>> = (0..=MAX_PRESENTED as u8)
        .map(|i| Arc::from(vec![i; 4]))
        .collect();
    for (i, c) in creds.iter().take(MAX_PRESENTED as usize).enumerate() {
        assert_eq!(sent.assign(c), (i as u64 + 1, true));
    }
    assert_eq!(sent.assign(&creds[3]), (4, false));
    assert_eq!(sent.assign(&creds[MAX_PRESENTED as usize]), (1, true));
    assert_eq!(sent.assign(&creds[0]), (2, true));
    sent.forget(2);
    assert_eq!(sent.assign(&creds[5]), (6, false));

    let mut presented = Presented::default();
    assert!(presented.resolve(None, None).unwrap().is_none());
    assert!(presented.resolve(None, Some(1)).is_err());
    assert!(presented.resolve(Some(vec![1]), Some(0)).is_err());
    assert!(
        presented
            .resolve(Some(vec![1]), Some(MAX_PRESENTED + 1))
            .is_err()
    );
    let first = presented.resolve(Some(vec![1]), Some(1)).unwrap().unwrap();
    let again = presented.resolve(None, Some(1)).unwrap().unwrap();
    assert!(Arc::ptr_eq(&first, &again));
    let same = presented.resolve(Some(vec![1]), Some(1)).unwrap().unwrap();
    assert!(Arc::ptr_eq(&first, &same));
    let replaced = presented.resolve(Some(vec![2]), Some(1)).unwrap().unwrap();
    assert_eq!(&*replaced.bytes, &[2]);
}

#[test]
fn revocations_are_lifted_only_with_a_higher_epoch() {
    let creds = credentials();
    let access = access();
    let alice = Credential::issue(&issuer(), &Claims::new("alice", 5).groups(["ops"])).unwrap();
    let held = Some(Arc::new(Held::new(alice.to_bytes())));
    let stale = creds.trust();
    creds.revoke(alice.id());
    let mut revoked_key = creds.trust();
    revoked_key.revoked_issuers.insert([7; 32]);
    creds.set_trust(revoked_key).unwrap();
    // A trust set given again after a newer one replaced it, at the same
    // epoch, would lift both revocations, so it is refused.
    assert_eq!(
        creds.set_trust(stale.clone()),
        Err(RefusedTrust::Unrevokes { epoch: 4 })
    );
    let mut keeps_the_id = stale.clone();
    keeps_the_id.revoked.insert(alice.id());
    assert_eq!(
        creds.set_trust(keeps_the_id),
        Err(RefusedTrust::Unrevokes { epoch: 4 })
    );
    let again = admit_call(Some(&creds), &access, ask("store.get", held.clone(), false));
    assert!(again.unwrap_err().message.contains("revoked"));
    // A higher epoch may drop them.
    creds.set_trust(stale.at_epoch(5)).unwrap();
    assert!(creds.trust().revoked.is_empty());
    assert!(admit_call(Some(&creds), &access, ask("store.get", held, false)).is_ok());
    // A trust set with a floor beyond the bound is refused from the start.
    assert!(
        Credentials::new(
            TrustSet::new([issuer().public_key()]).with_floor("bob", MAX_SUBJECT_EPOCH + 1),
            Policy::default(),
        )
        .is_err()
    );
}
