//! The checks of `spec/vectors/credentials.json` that floors decide.

use super::*;

/// Credentials of carol that an issuer should not have issued, made with the
/// token library and signed by issuer-a.
pub(super) fn crafted(next: &dyn Fn(u8) -> PrivateKey) -> Vec<Made> {
    let a_key = PrivateKey::from_bytes(&key32(ISSUER_A), Algorithm::Ed25519).unwrap();
    let issued = |code: &str, i: u8| {
        Biscuit::builder()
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
            "carol-negative-epoch",
            "subject(\"carol\"), group(\"ops\"), subject_epoch(-1) and the floor check, signed by issuer-a",
            issued(
                r#"subject("carol"); group("ops"); subject_epoch(-1); check if floor($f), subject_epoch($e), $f <= $e;"#,
                15,
            ),
        ),
        made(
            "carol-checked-twice",
            "subject(\"carol\"), group(\"ops\"), subject_epoch(3) and the floor check twice, signed by issuer-a",
            issued(
                r#"subject("carol"); group("ops"); subject_epoch(3); check if floor($f), subject_epoch($e), $f <= $e; check if floor($f), subject_epoch($e), $f <= $e;"#,
                17,
            ),
        ),
        made(
            "carol-check-without-epoch",
            "subject(\"carol\"), group(\"ops\") and the floor check without a subject epoch, signed by issuer-a",
            issued(
                r#"subject("carol"); group("ops"); check if floor($f), subject_epoch($e), $f <= $e;"#,
                18,
            ),
        ),
        made(
            "carol-unchecked-epoch",
            "subject(\"carol\"), group(\"ops\") and subject_epoch(3) without the floor check, signed by issuer-a",
            issued(r#"subject("carol"); group("ops"); subject_epoch(3);"#, 16),
        ),
    ]
}

fn put() -> Request {
    Request::call("org.x.kv", "store.put", CallHint::Idempotent)
}

fn get() -> Request {
    Request::call("org.x.kv", "store.get", CallHint::ReadOnly)
}

/// (name, credential, floors, request), at the epoch, with every issuer
/// trusted and nothing revoked.
type Case<'a> = (&'a str, &'a str, Vec<(&'a str, u64)>, Request);

/// The checks of subjects' floors, under `policy`, of the credentials of
/// the file.
pub(super) fn checks(policy: &Policy, credentials: &Json) -> Vec<Json> {
    let mut out = Vec::new();
    let floor_cases: Vec<Case> = vec![
        (
            "the subject's floor below its subject epoch",
            "carol",
            vec![("carol", 2)],
            put(),
        ),
        (
            "the subject's floor at its subject epoch",
            "carol",
            vec![("carol", 3)],
            put(),
        ),
        (
            "the subject's floor above its subject epoch",
            "carol",
            vec![("carol", 4)],
            put(),
        ),
        (
            "another subject's floor",
            "carol",
            vec![("alice", 9)],
            put(),
        ),
        (
            "without a subject epoch, a credential counts as issued at 0",
            "alice",
            vec![("alice", 0)],
            put(),
        ),
        (
            "a floor above 0 revokes a credential without a subject epoch",
            "alice",
            vec![("alice", 1)],
            put(),
        ),
        (
            "a floor revokes the copies",
            "carol-read",
            vec![("carol", 4)],
            get(),
        ),
        (
            "facts in attenuation blocks do not lift a floor",
            "carol-forged-floor",
            vec![("carol", 4)],
            put(),
        ),
        (
            "a negative subject epoch",
            "carol-negative-epoch",
            vec![],
            put(),
        ),
        (
            "a subject epoch without the floor check",
            "carol-unchecked-epoch",
            vec![],
            put(),
        ),
        (
            "the floor check twice",
            "carol-checked-twice",
            vec![],
            put(),
        ),
        (
            "the floor check without a subject epoch",
            "carol-check-without-epoch",
            vec![],
            put(),
        ),
    ];
    let issuers = ["issuer-a", "issuer-b"].map(|i| hex(&issuer(i).public_key()));
    for (name, credential, floors, request) in floor_cases {
        let floors: serde_json::Map<String, Json> = floors
            .into_iter()
            .map(|(subject, floor)| (subject.to_owned(), json!(floor)))
            .collect();
        let mut case = json!({
            "name": name,
            "credential": credential,
            "trust": {
                "epoch": EPOCH,
                "issuers": issuers,
                "revoked_issuers": [],
                "revoked": [],
                "floors": floors,
            },
            "policy": policy_json(policy),
            "request": request_json(&request),
        });
        case["expect"] = outcome(&run(&case, credentials));
        out.push(case);
    }
    out
}
