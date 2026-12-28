//! The checks of `spec/vectors/credentials.json` that the scope of a
//! revoked id decides, and the lifts, whether a revoked id may leave a
//! trust set.

use super::*;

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
/// none for the one the checker reads from it)
type Case<'a> = (&'a str, &'a str, &'a str, Option<Revoked>);

/// The checks of scopes, under `policy`, of the credentials of the file.
/// Carol's credential states the subject epoch 3 and the epoch 7.
pub(super) fn checks(policy: &Policy, credentials: &Json) -> Vec<Json> {
    let cases: Vec<Case> = vec![
        ("a revoked id in its own scope", "carol", "carol", None),
        (
            "a copy, by the revoked id of its parent in the parent's scope",
            "carol-read",
            "carol",
            None,
        ),
        (
            "a revoked id in a wider scope",
            "carol",
            "carol",
            Some(scope("carol", 4, 8)),
        ),
        (
            "a revoked id in the scope of another subject",
            "carol",
            "carol",
            Some(scope("alice", 3, 7)),
        ),
        (
            "a revoked id in a scope of a lower subject epoch",
            "carol",
            "carol",
            Some(scope("carol", 2, 7)),
        ),
        (
            "a revoked id in a scope of a lower epoch",
            "carol",
            "carol",
            Some(scope("carol", 3, 6)),
        ),
    ];
    let issuers = ["issuer-a", "issuer-b"].map(|i| hex(&issuer(i).public_key()));
    let get = Request::call("org.x.kv", "store.get", CallHint::ReadOnly);
    let mut out = Vec::new();
    for (name, credential, revoked, scope) in cases {
        let entry = match scope {
            Some(scope) => entry_json(&find(revoked, credentials).id(), &scope),
            None => entry_of(revoked, credentials),
        };
        let mut case = json!({
            "name": name,
            "credential": credential,
            "trust": {
                "epoch": EPOCH,
                "issuers": issuers,
                "revoked_issuers": [],
                "revoked": [entry],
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

/// A trust set of a lift: its epoch, floors, revoked ids and revoked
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
/// hand: what it lifts while nothing else in it refuses what that refused.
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
            "a wider scope, which nothing refuses",
            held(),
            revoking(at(7), scope("carol", 4, 8)),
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
