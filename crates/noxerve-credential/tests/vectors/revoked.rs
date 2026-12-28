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

/// A trust set of a lift, of its epoch and floors only.
pub(super) fn trust_of(j: &Json) -> TrustSet {
    let mut trust = TrustSet::default().at_epoch(j["epoch"].as_u64().unwrap());
    for (subject, floor) in j["floors"].as_object().unwrap() {
        trust = trust.with_floor(subject, floor.as_u64().unwrap());
    }
    trust
}

/// (name, the set's epoch, its floors, the scope, whether it may leave)
type Lift<'a> = (&'a str, u64, Vec<(&'a str, u64)>, Revoked, bool);

/// Whether a revoked id may leave a trust set, by hand, as (name, the set's
/// epoch, its floors, the scope, whether it may leave).
pub(super) fn lifts() -> Json {
    const LARGEST: u64 = i64::MAX as u64;
    let carol = || scope("carol", 3, 7);
    let cases: Vec<Lift> = vec![
        ("nothing refuses it", 7, vec![], carol(), false),
        (
            "its subject's floor at its subject epoch",
            7,
            vec![("carol", 3)],
            carol(),
            false,
        ),
        (
            "its subject's floor above its subject epoch",
            7,
            vec![("carol", 4)],
            carol(),
            true,
        ),
        (
            "another subject's floor above it",
            7,
            vec![("alice", 9)],
            carol(),
            false,
        ),
        ("the epoch at its own", 7, vec![], carol(), false),
        ("the epoch above its own", 8, vec![], carol(), true),
        (
            "an epoch beyond the largest Datalog integer, for a scope at it",
            u64::MAX,
            vec![],
            scope("carol", 3, LARGEST),
            false,
        ),
        (
            "the largest epoch, for a scope that bounds no epoch",
            u64::MAX,
            vec![],
            scope("carol", 3, u64::MAX),
            false,
        ),
        (
            "its subject's floor above it, for a scope that bounds no epoch",
            7,
            vec![("carol", 4)],
            scope("carol", 3, u64::MAX),
            true,
        ),
    ];
    Json::Array(
        cases
            .into_iter()
            .map(|(name, epoch, floors, scope, leaves)| {
                let floors: serde_json::Map<String, Json> = floors
                    .into_iter()
                    .map(|(s, f)| (s.to_owned(), json!(f)))
                    .collect();
                json!({
                    "name": name,
                    "trust": { "epoch": epoch, "floors": floors },
                    "scope": { "subject": scope.subject, "subject_epoch": scope.subject_epoch, "epoch": scope.epoch },
                    "leaves": leaves,
                })
            })
            .collect(),
    )
}
