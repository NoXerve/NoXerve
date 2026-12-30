//! Whether credentials of `spec/vectors/credentials.json` are narrowed to
//! some restrictions (docs/protocol.md, section 14.4).

use super::*;

/// Each case, a credential of the file, restrictions, and whether the
/// credential is narrowed to them, of the credentials `credentials`.
pub(super) fn cases(credentials: &Json) -> Json {
    let read = || Restrictions::none().read_only().epoch(EPOCH);
    let worker = Restrictions::none()
        .actions([Action::Admit])
        .targets([t("org.x.kv")])
        .peers([WORKER_PEER]);
    let cases = [
        ("alice-read", read()),
        ("alice-read", Restrictions::none().read_only()),
        ("alice-read", read().epoch(EPOCH + 1)),
        ("alice-read-kv", read()),
        (
            "alice-read-kv",
            Restrictions::none().targets([t("org.x.kv.*")]),
        ),
        ("alice-none", Restrictions::none().targets([])),
        ("carol-read", Restrictions::none().read_only()),
        ("alice", Restrictions::none()),
        ("worker", worker),
        ("alice-appended-epoch", Restrictions::none()),
        ("alice-foreign-check", Restrictions::none()),
        ("alice-third-party-epoch", Restrictions::none()),
    ];
    let bytes = |name: &str| {
        let listed = credentials.as_array().unwrap();
        let made = listed.iter().find(|c| c["name"] == name).unwrap();
        unhex(made["bytes"].as_str().unwrap())
    };
    cases
        .into_iter()
        .map(|(name, r)| {
            let credential = Credential::from_bytes(&bytes(name)).unwrap();
            json!({
                "credential": name,
                "restrictions": restrictions_json(&r),
                "narrowed": credential.narrowed_to(&r),
            })
        })
        .collect()
}
