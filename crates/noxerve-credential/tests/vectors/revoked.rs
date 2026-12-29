//! The checks of `spec/vectors/credentials.json` that the scope of a
//! revoked id decides, the scope the checker reads from each credential,
//! and the lifts, whether a revoked id may leave a trust set.

use biscuit_auth::builder::{fact, string};

use super::*;

/// Credentials of alice that an issuer should not have issued, or whose
/// epoch only a reading of the encoding gets right, made with the token
/// library and signed by issuer-a.
pub(super) fn crafted(next: &dyn Fn(u8) -> PrivateKey) -> Vec<Made> {
    let a_key = PrivateKey::from_bytes(&key32(ISSUER_A), Algorithm::Ed25519).unwrap();
    // Of `subject` if one is given, then of `code`.
    let issued = |subject: Option<&str>, code: &str, i: u8| {
        let mut builder = Biscuit::builder();
        if let Some(subject) = subject {
            builder = builder.fact(fact("subject", &[string(subject)])).unwrap();
        }
        builder
            .code(code)
            .unwrap()
            .root_key_id(key_id(&issuer("issuer-a").public_key()))
            .build_with_key_pair(&a_key, Default::default(), &next(i))
            .unwrap()
            .to_vec()
            .unwrap()
    };
    let made = |name, how: &str, credential| Made {
        name,
        how: json!({ "crafted": how }),
        credential,
    };
    vec![
        made(
            "alice-epoch-fact",
            "subject(\"alice\"), group(\"ops\"), epoch(0) and check if epoch($e), $e <= 3, signed by issuer-a",
            issued(
                None,
                r#"subject("alice"); group("ops"); epoch(0); check if epoch($e), $e <= 3;"#,
                19,
            ),
        ),
        made(
            "alice-request-rule",
            "subject(\"alice\"), group(\"ops\"), the epoch 7, check if action(\"read\") and the rule action(\"read\") <- subject(\"alice\"), signed by issuer-a",
            issued(
                None,
                r#"subject("alice"); group("ops"); check if epoch($e), $e <= 7; check if action("read"); action("read") <- subject("alice");"#,
                20,
            ),
        ),
        made(
            "alice-quoted",
            "the subject alice\" with a quote, group(\"ops\") and the epoch 7, signed by issuer-a",
            issued(
                Some("alice\""),
                r#"group("ops"); check if epoch($e), $e <= 7;"#,
                21,
            ),
        ),
        made(
            "alice-injected",
            "the subject x, a newline, check if epoch($e), $e <= 99; and a newline, group(\"ops\") and the epoch 0, signed by issuer-a",
            issued(
                Some("x\ncheck if epoch($e), $e <= 99;\n"),
                r#"group("ops"); check if epoch($e), $e <= 0;"#,
                22,
            ),
        ),
        made(
            "alice-renamed-epoch",
            "subject(\"alice\"), group(\"ops\") and check if epoch($x), $x <= 3, signed by issuer-a",
            issued(
                None,
                r#"subject("alice"); group("ops"); check if epoch($x), $x <= 3;"#,
                23,
            ),
        ),
        made(
            "alice-two-epochs",
            "subject(\"alice\"), group(\"ops\"), check if epoch($e), $e <= 9 and check if epoch($e), $e <= 4, signed by issuer-a",
            issued(
                None,
                r#"subject("alice"); group("ops"); check if epoch($e), $e <= 9; check if epoch($e), $e <= 4;"#,
                24,
            ),
        ),
        made(
            "alice-lasting",
            "subject(\"alice\") and group(\"ops\") with no epoch check, signed by issuer-a",
            issued(None, r#"subject("alice"); group("ops");"#, 25),
        ),
    ]
}

/// The scope the checker reads from the credential `bytes`, as the file
/// states it, or `None` if a trust set of both issuers at epoch 0 refuses
/// it.
pub(super) fn scope_json(bytes: &[u8]) -> Option<Json> {
    let issuers = ["issuer-a", "issuer-b"].map(|i| issuer(i).public_key());
    let checker = Checker::new(TrustSet::new(issuers), Policy::default());
    let scope = Revoked::of(&checker.verify(bytes).ok()?);
    Some(json!({
        "subject": scope.subject,
        "subject_epoch": scope.subject_epoch,
        "epoch": scope.epoch,
    }))
}

/// A revoked entry of the file, the id with the scope it revokes in.
pub(super) fn entry_from(j: &Json) -> (CredentialId, Revoked) {
    (
        CredentialId(unhex(j["id"].as_str().unwrap())),
        scope_from(j),
    )
}

/// The scope of a revoked entry, or of a lift, of the file.
pub(super) fn scope_from(j: &Json) -> Revoked {
    Revoked {
        subject: j["subject"].as_str().unwrap().into(),
        subject_epoch: j["subject_epoch"].as_u64().unwrap(),
        epoch: j["epoch"].as_u64().unwrap(),
    }
}

fn entry_json(id: &CredentialId, scope: &Revoked) -> Json {
    json!({
        "id": hex(&id.0),
        "subject": scope.subject,
        "subject_epoch": scope.subject_epoch,
        "epoch": scope.epoch,
    })
}

/// The credential of the file named `name`.
fn find(name: &str, credentials: &Json) -> Credential {
    let c = credentials
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == name)
        .unwrap();
    Credential::from_bytes(&unhex(c["bytes"].as_str().unwrap())).unwrap()
}

/// The revoked entry of the id of the credential named `name`, in the
/// scope the checker reads from it.
pub(super) fn entry_of(name: &str, credentials: &Json) -> Json {
    let issuers = ["issuer-a", "issuer-b"].map(|i| issuer(i).public_key());
    let checker = Checker::new(TrustSet::new(issuers), Policy::default());
    let credential = find(name, credentials);
    let verified = checker.verify(&credential.to_bytes()).unwrap();
    entry_json(&credential.id(), &Revoked::of(&verified))
}

fn scope(subject: &str, subject_epoch: u64, epoch: u64) -> Revoked {
    Revoked {
        subject: subject.into(),
        subject_epoch,
        epoch,
    }
}

/// (name, credential presented, credential whose id is revoked, scope or
/// none for the one the checker reads from it, the trust set's epoch)
type Case<'a> = (&'a str, &'a str, Option<(&'a str, Option<Revoked>)>, u64);

/// The checks of scopes, under `policy`, of the credentials of the file.
/// Carol's credential states the subject epoch 3 and the epoch 7.
pub(super) fn checks(policy: &Policy, credentials: &Json) -> Vec<Json> {
    const LARGEST: u64 = i64::MAX as u64;
    let own = |name| Some((name, None));
    let revoked = |name, scope| Some((name, Some(scope)));
    let cases: Vec<Case> = vec![
        (
            "a revoked id in its own scope",
            "carol",
            own("carol"),
            EPOCH,
        ),
        (
            "a copy, by the revoked id of its parent in the parent's scope",
            "carol-read",
            own("carol"),
            EPOCH,
        ),
        (
            "a revoked id in a wider scope",
            "carol",
            revoked("carol", scope("carol", 4, 8)),
            EPOCH,
        ),
        (
            "a revoked id in the scope of another subject",
            "carol",
            revoked("carol", scope("alice", 3, 7)),
            EPOCH,
        ),
        (
            "a revoked id in a scope of a lower subject epoch",
            "carol",
            revoked("carol", scope("carol", 2, 7)),
            EPOCH,
        ),
        (
            "a revoked id in a scope of a lower epoch",
            "carol",
            revoked("carol", scope("carol", 3, 6)),
            EPOCH,
        ),
        (
            "an issued block that states an epoch fact",
            "alice-epoch-fact",
            None,
            4,
        ),
        (
            "an issued block with a rule that makes a request fact",
            "alice-request-rule",
            None,
            EPOCH,
        ),
        (
            "a quote in a string of the issued block",
            "alice-quoted",
            None,
            EPOCH,
        ),
        (
            "a control character in a string of the issued block",
            "alice-injected",
            None,
            0,
        ),
        (
            "an epoch check with another variable, at its epoch",
            "alice-renamed-epoch",
            None,
            3,
        ),
        (
            "an epoch check with another variable, past its epoch",
            "alice-renamed-epoch",
            None,
            4,
        ),
        (
            "an epoch check with another variable, revoked in its own scope",
            "alice-renamed-epoch",
            own("alice-renamed-epoch"),
            3,
        ),
        (
            "an epoch check with another variable, revoked in a scope of a lower epoch",
            "alice-renamed-epoch",
            revoked("alice-renamed-epoch", scope("alice", 0, 2)),
            3,
        ),
        (
            "two epoch checks, at the lower",
            "alice-two-epochs",
            None,
            4,
        ),
        (
            "two epoch checks, past the lower",
            "alice-two-epochs",
            None,
            5,
        ),
        (
            "two epoch checks, revoked in its own scope",
            "alice-two-epochs",
            own("alice-two-epochs"),
            4,
        ),
        (
            "two epoch checks, revoked in a scope below the lower",
            "alice-two-epochs",
            revoked("alice-two-epochs", scope("alice", 0, 3)),
            4,
        ),
        (
            "no epoch check, at the largest epoch",
            "alice-lasting",
            None,
            u64::MAX,
        ),
        (
            "no epoch check, revoked in its own scope, at the largest epoch",
            "alice-lasting",
            own("alice-lasting"),
            u64::MAX,
        ),
        (
            "no epoch check, revoked in a scope of the largest Datalog integer",
            "alice-lasting",
            revoked("alice-lasting", scope("alice", 0, LARGEST)),
            u64::MAX,
        ),
    ];
    let issuers = ["issuer-a", "issuer-b"].map(|i| hex(&issuer(i).public_key()));
    let get = Request::call("org.x.kv", "store.get", CallHint::ReadOnly);
    let mut out = Vec::new();
    for (name, credential, revoked, epoch) in cases {
        let entries: Vec<Json> = revoked
            .into_iter()
            .map(|(revoked, scope)| match scope {
                Some(scope) => entry_json(&find(revoked, credentials).id(), &scope),
                None => entry_of(revoked, credentials),
            })
            .collect();
        let mut case = json!({
            "name": name,
            "credential": credential,
            "trust": {
                "epoch": epoch,
                "issuers": issuers,
                "revoked_issuers": [],
                "revoked": entries,
                "floors": {},
            },
            "policy": policy_json(policy),
            "request": request_json(&get),
        });
        case["expect"] = outcome(&run(&case, credentials));
        out.push(case);
    }
    out
}

/// A trust set of a lift, with its epoch, floors, revoked ids and revoked
/// issuer keys.
pub(super) fn trust_of(j: &Json) -> TrustSet {
    let mut trust = TrustSet::default().at_epoch(j["epoch"].as_u64().unwrap());
    for (subject, floor) in j["floors"].as_object().unwrap() {
        trust = trust.with_floor(subject, floor.as_u64().unwrap());
    }
    trust.revoked = j["revoked"]
        .as_array()
        .unwrap()
        .iter()
        .map(entry_from)
        .collect();
    trust.revoked_issuers = j["revoked_issuers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|k| key32(k.as_str().unwrap()))
        .collect();
    trust
}

/// What a trust set lifts, as the file states it.
pub(super) fn lifted_json(lifted: Option<Lifted>) -> Json {
    match lifted {
        None => Json::Null,
        Some(Lifted::Id(id)) => json!({ "id": hex(&id.0) }),
        Some(Lifted::IssuerKey(key)) => json!({ "issuer_key": hex(&key) }),
    }
}

/// A trust set of a lift, as the file states it.
fn trust_json(trust: &TrustSet) -> Json {
    let floors: serde_json::Map<String, Json> = trust
        .floors
        .iter()
        .map(|(s, f)| (s.clone(), json!(f)))
        .collect();
    json!({
        "epoch": trust.epoch,
        "floors": floors,
        "revoked": trust.revoked.iter().map(|(id, scope)| entry_json(id, scope)).collect::<Vec<_>>(),
        "revoked_issuers": trust.revoked_issuers.iter().map(|k| hex(k.as_slice())).collect::<Vec<_>>(),
    })
}

/// (name, the trust set held, the one offered, what it lifts)
type Lift<'a> = (&'a str, TrustSet, TrustSet, Option<Lifted>);

/// Whether a trust set may replace another so far as revocations go, by
/// hand, as what it lifts while nothing else in it refuses what that
/// refused.
pub(super) fn lifts() -> Json {
    const LARGEST: u64 = i64::MAX as u64;
    let id = CredentialId(vec![0xc0; 64]);
    let key = [0x4b; 32];
    let at = |epoch: u64| TrustSet::default().at_epoch(epoch);
    let revoking = |mut trust: TrustSet, scope: Revoked| {
        trust.revoked.insert(id.clone(), scope);
        trust
    };
    let carol = || scope("carol", 3, 7);
    let held = || revoking(at(7), carol());
    let lifted = || Some(Lifted::Id(id.clone()));
    let mut key_held = at(7);
    key_held.revoked_issuers.insert(key);
    let cases: Vec<Lift> = vec![
        ("the same trust set", held(), held(), None),
        ("nothing refuses it", held(), at(7), lifted()),
        (
            "its subject's floor at its subject epoch",
            held(),
            at(7).with_floor("carol", 3),
            lifted(),
        ),
        (
            "its subject's floor above its subject epoch",
            held(),
            at(7).with_floor("carol", 4),
            None,
        ),
        (
            "another subject's floor above it",
            held(),
            at(7).with_floor("alice", 9),
            lifted(),
        ),
        ("the epoch above its own", held(), at(8), None),
        (
            "another subject named for it, with that subject's floor raised",
            held(),
            revoking(at(7).with_floor("alice", 9), scope("alice", 3, 7)),
            lifted(),
        ),
        (
            "a wider scope of its subject",
            held(),
            revoking(at(7), scope("carol", 4, 8)),
            None,
        ),
        (
            "a scope of its subject with a lower subject epoch",
            held(),
            revoking(at(7), scope("carol", 2, 8)),
            lifted(),
        ),
        (
            "a scope of its subject with a lower epoch",
            held(),
            revoking(at(7), scope("carol", 4, 6)),
            lifted(),
        ),
        (
            "a wider scope of another subject",
            held(),
            revoking(at(7), scope("alice", 4, 8)),
            lifted(),
        ),
        (
            "a scope at the largest Datalog integer, under an epoch beyond it",
            revoking(at(7), scope("carol", 3, LARGEST)),
            at(u64::MAX),
            lifted(),
        ),
        (
            "a scope that bounds no epoch, under the largest epoch",
            revoking(at(7), scope("carol", 3, u64::MAX)),
            at(u64::MAX),
            lifted(),
        ),
        (
            "a scope that bounds no epoch, under its subject's floor above it",
            revoking(at(7), scope("carol", 3, u64::MAX)),
            at(7).with_floor("carol", 4),
            None,
        ),
        (
            "a revoked issuer key kept",
            key_held.clone(),
            key_held.clone().at_epoch(8),
            None,
        ),
        (
            "a revoked issuer key dropped under a higher epoch",
            key_held.clone(),
            at(u64::MAX),
            Some(Lifted::IssuerKey(key)),
        ),
    ];
    Json::Array(
        cases
            .into_iter()
            .map(|(name, held, offered, lifted)| {
                json!({
                    "name": name,
                    "held": trust_json(&held),
                    "offered": trust_json(&offered),
                    "lifted": lifted_json(lifted),
                })
            })
            .collect(),
    )
}
