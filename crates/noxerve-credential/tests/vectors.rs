//! Checks credentials against `spec/vectors/credentials.json` (see
//! `docs/protocol.md`, section 14). Regenerate with:
//!
//! ```sh
//! cargo test -p noxerve-credential --test vectors -- --ignored generate_vectors
//! ```

use std::collections::BTreeSet;
use std::path::PathBuf;

use biscuit_auth::builder::Algorithm;
use biscuit_auth::{Biscuit, BlockBuilder, PrivateKey, UnverifiedBiscuit};
use noxerve_credential::*;
use serde_json::{Value as Json, json};

#[path = "vectors/floors.rs"]
mod floors;
#[path = "vectors/revoked.rs"]
mod revoked;

/// The trust set's revocation epoch in most checks.
const EPOCH: u64 = 7;
/// The date of issue some credentials state, for people:
/// 2027-01-15T08:00:00Z.
const ISSUED: u64 = 1_800_000_000;

/// RFC 8032, section 7.1, tests 1 and 2: the secret keys.
const ISSUER_A: &str = "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60";
const ISSUER_B: &str = "4ccd089b28ff96da9db6c346ec114e0f5b8a319f35aba624da8cf6ed4fb8a6fb";
const WORKER_PEER: [u8; 32] = [0x42; 32];

fn vectors_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../spec/vectors/credentials.json")
}

fn load() -> Json {
    let text = std::fs::read_to_string(vectors_path()).expect("spec/vectors/credentials.json");
    serde_json::from_str(&text).expect("valid JSON")
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(text: &str) -> Vec<u8> {
    let pairs = text.as_bytes().as_chunks::<2>().0;
    pairs
        .iter()
        .map(|p| u8::from_str_radix(std::str::from_utf8(p).unwrap(), 16).unwrap())
        .collect()
}

fn key32(text: &str) -> [u8; 32] {
    unhex(text).try_into().unwrap()
}

fn issuer(name: &str) -> IssuerKey {
    IssuerKey::from_seed(&key32(match name {
        "issuer-a" => ISSUER_A,
        "issuer-b" => ISSUER_B,
        _ => panic!("no issuer {name}"),
    }))
}

fn next_key(i: u8) -> [u8; 32] {
    [0x10 + i; 32]
}

fn t(p: &str) -> Target {
    Target::parse(p).unwrap()
}

fn restrictions_json(r: &Restrictions) -> Json {
    let mut out = serde_json::Map::new();
    if let Some(e) = r.epoch {
        out.insert("epoch".into(), json!(e));
    }
    if let Some(p) = &r.peers {
        out.insert(
            "peers".into(),
            json!(p.iter().map(|p| hex(p)).collect::<Vec<_>>()),
        );
    }
    if let Some(a) = &r.actions {
        out.insert(
            "actions".into(),
            json!(a.iter().map(|a| a.as_str()).collect::<Vec<_>>()),
        );
    }
    if let Some(ts) = &r.targets {
        out.insert(
            "targets".into(),
            json!(ts.iter().map(Target::as_str).collect::<Vec<_>>()),
        );
    }
    if let Some(h) = &r.hints {
        out.insert(
            "hints".into(),
            json!(h.iter().map(|h| h.as_str()).collect::<Vec<_>>()),
        );
    }
    Json::Object(out)
}

/// One credential of the file, made again.
struct Made {
    name: &'static str,
    how: Json,
    credential: Vec<u8>,
}

/// Every credential in the file, in order, made from fixed keys.
fn make_all() -> Vec<Made> {
    let mut out: Vec<Made> = Vec::new();
    let find = |out: &[Made], name: &str| {
        Credential::from_bytes(&out.iter().find(|m| m.name == name).unwrap().credential).unwrap()
    };

    let issue = |out: &mut Vec<Made>, name, by: &str, claims: Claims, next: u8| {
        let c = Credential::issue_with_next_key(&issuer(by), &claims, &next_key(next)).unwrap();
        out.push(Made {
            name,
            how: json!({ "issue": {
                "issuer": by,
                "subject": claims.subject,
                "groups": claims.groups,
                "epoch": claims.epoch,
                "subject_epoch": claims.subject_epoch,
                "issued": claims.issued,
                "restrictions": restrictions_json(&claims.restrictions),
                "next_key": hex(&next_key(next)),
            }}),
            credential: c.to_bytes(),
        });
    };
    issue(
        &mut out,
        "alice",
        "issuer-a",
        Claims::new("alice", EPOCH + 1)
            .groups(["ops", "staff"])
            .issued(ISSUED),
        1,
    );
    issue(
        &mut out,
        "bob",
        "issuer-b",
        Claims::new("bob", EPOCH).restrictions(
            Restrictions::none()
                .targets([t("org.x.kv")])
                .hints([CallHint::ReadOnly, CallHint::Idempotent]),
        ),
        2,
    );
    issue(
        &mut out,
        "worker",
        "issuer-a",
        Claims::new("worker-42", EPOCH)
            .groups(["workers"])
            .restrictions(
                Restrictions::none()
                    .actions([Action::Admit])
                    .targets([t("org.x.kv")])
                    .peers([WORKER_PEER]),
            ),
        3,
    );
    issue(
        &mut out,
        "carol",
        "issuer-a",
        Claims::new("carol", EPOCH).groups(["ops"]).subject_epoch(3),
        12,
    );

    let attenuate = |out: &mut Vec<Made>, name, parent: &str, r: Restrictions, next: u8| {
        let c = find(out, parent)
            .attenuate_with_next_key(&r, &next_key(next))
            .unwrap();
        out.push(Made {
            name,
            how: json!({ "attenuate": {
                "parent": parent,
                "restrictions": restrictions_json(&r),
                "next_key": hex(&next_key(next)),
            }}),
            credential: c.to_bytes(),
        });
    };
    attenuate(
        &mut out,
        "alice-read",
        "alice",
        Restrictions::none().read_only().epoch(EPOCH),
        4,
    );
    attenuate(
        &mut out,
        "alice-read-kv",
        "alice-read",
        Restrictions::none().targets([t("org.x.kv.*")]),
        5,
    );
    attenuate(
        &mut out,
        "alice-none",
        "alice",
        Restrictions::none().targets([]),
        6,
    );
    attenuate(
        &mut out,
        "carol-read",
        "carol",
        Restrictions::none().read_only(),
        13,
    );

    // Made with the token library directly, as a holder or an attacker could.
    let alice = UnverifiedBiscuit::from(find(&out, "alice").to_bytes()).unwrap();
    let next = |i| PrivateKey::from_bytes(&next_key(i), Algorithm::Ed25519).unwrap();
    let crafted = |out: &mut Vec<Made>, name, how: &str, credential: Vec<u8>| {
        out.push(Made {
            name,
            how: json!({ "crafted": how }),
            credential,
        });
    };
    let block = BlockBuilder::new()
        .code(r#"subject("root"); group("root");"#)
        .unwrap();
    crafted(
        &mut out,
        "alice-forged-facts",
        "alice, with an attenuation block that states subject(\"root\") and group(\"root\")",
        alice
            .append_with_key(&next(7), block)
            .unwrap()
            .to_vec()
            .unwrap(),
    );
    let block = BlockBuilder::new().code("epoch(0);").unwrap();
    crafted(
        &mut out,
        "alice-appended-epoch",
        "alice, with an attenuation block that states epoch(0)",
        alice
            .append_with_key(&next(26), block)
            .unwrap()
            .to_vec()
            .unwrap(),
    );
    let block = BlockBuilder::new()
        .code(r#"action("read") <- action("call");"#)
        .unwrap();
    crafted(
        &mut out,
        "alice-appended-rule",
        "alice, with an attenuation block that holds the rule action(\"read\") <- action(\"call\")",
        alice
            .append_with_key(&next(27), block)
            .unwrap()
            .to_vec()
            .unwrap(),
    );
    // A third-party block, signed by the key whose secret is next key 28.
    let block = BlockBuilder::new().code("epoch(0);").unwrap();
    let third_party = alice
        .third_party_request()
        .unwrap()
        .create_block(&next(28), block)
        .unwrap()
        .serialize()
        .unwrap();
    crafted(
        &mut out,
        "alice-third-party-epoch",
        "alice, with a third-party block that states epoch(0), signed by the key of next key 28",
        alice
            .append_third_party_with_key(&third_party, next(29))
            .unwrap()
            .to_vec()
            .unwrap(),
    );
    let carol = UnverifiedBiscuit::from(find(&out, "carol").to_bytes()).unwrap();
    let block = BlockBuilder::new().code("subject_epoch(99);").unwrap();
    crafted(
        &mut out,
        "carol-forged-floor",
        "carol, with an attenuation block that states subject_epoch(99)",
        carol
            .append_with_key(&next(14), block)
            .unwrap()
            .to_vec()
            .unwrap(),
    );
    out.extend(floors::crafted(&next));
    out.extend(revoked::crafted(&next));
    let block = BlockBuilder::new().code(r#"check if right("x");"#).unwrap();
    crafted(
        &mut out,
        "alice-foreign-check",
        "alice, with an attenuation block holding check if right(\"x\")",
        alice
            .append_with_key(&next(8), block)
            .unwrap()
            .to_vec()
            .unwrap(),
    );
    let block = BlockBuilder::new()
        .code("check if time($t), $t < 2100-01-01T00:00:00Z;")
        .unwrap();
    crafted(
        &mut out,
        "alice-timed",
        "alice, with an attenuation block holding check if time($t), $t < 2100-01-01T00:00:00Z",
        alice
            .append_with_key(&next(11), block)
            .unwrap()
            .to_vec()
            .unwrap(),
    );
    let b_key = PrivateKey::from_bytes(&key32(ISSUER_B), Algorithm::Ed25519).unwrap();
    let wrong = Biscuit::builder()
        .code(r#"subject("alice"); group("ops");"#)
        .unwrap()
        .root_key_id(key_id(&issuer("issuer-a").public_key()))
        .build_with_key_pair(&b_key, Default::default(), &next(9))
        .unwrap();
    crafted(
        &mut out,
        "wrong-key",
        "subject(\"alice\") and group(\"ops\"), signed by issuer-b with issuer-a's root key id",
        wrong.to_vec().unwrap(),
    );
    let a_key = PrivateKey::from_bytes(&key32(ISSUER_A), Algorithm::Ed25519).unwrap();
    let no_id = Biscuit::builder()
        .code(r#"subject("alice");"#)
        .unwrap()
        .build_with_key_pair(&a_key, Default::default(), &next(10))
        .unwrap();
    crafted(
        &mut out,
        "no-key-id",
        "subject(\"alice\"), signed by issuer-a without a root key id",
        no_id.to_vec().unwrap(),
    );
    let mut tampered = find(&out, "alice").to_bytes();
    let at = tampered.windows(5).position(|w| w == b"alice").unwrap();
    tampered[at] = b'm';
    crafted(
        &mut out,
        "alice-tampered",
        "alice, with the subject's first byte changed to \"m\"",
        tampered,
    );
    crafted(
        &mut out,
        "garbage",
        "bytes that are not a credential",
        b"not a credential".to_vec(),
    );
    out
}

fn request_json(r: &Request) -> Json {
    json!({
        "action": r.action().as_str(),
        "service": r.service(),
        "function": r.function(),
        "hint": r.hint().map(CallHint::as_str),
        "peer": r.peer().map(|p| hex(p)),
    })
}

fn request_from(j: &Json) -> Request {
    let service = j["service"].as_str().unwrap();
    let function = j["function"].as_str();
    let r = match j["action"].as_str().unwrap() {
        "call" => Request::call(
            service,
            function.unwrap(),
            j["hint"].as_str().unwrap().parse().unwrap(),
        ),
        "manage" => Request::manage(service),
        "grant" => Request::grant(service, function),
        "admit" => Request::admit(service),
        other => panic!("no action {other}"),
    };
    match j["peer"].as_str() {
        Some(p) => r.with_peer(key32(p)),
        None => r,
    }
}

fn policy_json(p: &Policy) -> Json {
    json!(
        p.rules
            .iter()
            .map(|r| {
                let (kind, name) = match &r.principal {
                    Principal::Subject(s) => ("subject", s),
                    Principal::Group(g) => ("group", g),
                };
                json!({ kind: name, "action": r.action.as_str(), "target": r.target.as_str() })
            })
            .collect::<Vec<_>>()
    )
}

fn policy_from(j: &Json) -> Policy {
    Policy::new(
        j.as_array()
            .unwrap()
            .iter()
            .map(|r| {
                let action = r["action"].as_str().unwrap().parse().unwrap();
                let target = t(r["target"].as_str().unwrap());
                match (r["subject"].as_str(), r["group"].as_str()) {
                    (Some(s), None) => Rule::subject(s, action, target),
                    (None, Some(g)) => Rule::group(g, action, target),
                    _ => panic!("a rule names a subject or a group: {r}"),
                }
            })
            .collect(),
    )
}

fn trust_from(j: &Json) -> TrustSet {
    let keys = |k: &str| -> BTreeSet<[u8; 32]> {
        j[k].as_array()
            .unwrap()
            .iter()
            .map(|h| key32(h.as_str().unwrap()))
            .collect()
    };
    TrustSet {
        epoch: j["epoch"].as_u64().unwrap(),
        issuers: keys("issuers"),
        revoked_issuers: keys("revoked_issuers"),
        revoked: j["revoked"]
            .as_array()
            .unwrap()
            .iter()
            .map(revoked::entry_from)
            .collect(),
        floors: j["floors"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(subject, floor)| (subject.clone(), floor.as_u64().unwrap()))
            .collect(),
        ..TrustSet::default()
    }
}

fn outcome(result: &Result<Allowed, Refusal>) -> Json {
    match result {
        Ok(a) => {
            json!({ "result": "allow", "subject": a.subject, "groups": a.groups, "id": hex(&a.id.0) })
        }
        Err(Refusal::Revoked(id)) => json!({ "result": "revoked", "id": hex(&id.0) }),
        Err(r) => json!({ "result": r.name() }),
    }
}

/// Runs one check case of the file.
fn run(case: &Json, credentials: &Json) -> Result<Allowed, Refusal> {
    let bytes = match case["credential"].as_str() {
        Some(name) => {
            let c = credentials
                .as_array()
                .unwrap()
                .iter()
                .find(|c| c["name"] == name)
                .unwrap();
            unhex(c["bytes"].as_str().unwrap())
        }
        None => vec![0; case["zeros"].as_u64().unwrap() as usize],
    };
    let checker = Checker::new(trust_from(&case["trust"]), policy_from(&case["policy"]));
    checker.check(&bytes, &request_from(&case["request"]))
}

#[test]
fn credentials_match() {
    let file = load();
    let made = make_all();
    let listed = file["credentials"].as_array().unwrap();
    assert_eq!(listed.len(), made.len());
    for (m, c) in made.iter().zip(listed) {
        assert_eq!(c["name"], m.name);
        assert_eq!(c["made"], m.how, "{}", m.name);
        assert_eq!(c["bytes"], hex(&m.credential), "{}", m.name);
        if let Ok(parsed) = Credential::from_bytes(&m.credential) {
            let chain: Vec<String> = parsed.chain().iter().map(|id| hex(&id.0)).collect();
            assert_eq!(c["chain"], json!(chain), "{}", m.name);
        }
    }
}

#[test]
fn scopes_match() {
    let file = load();
    for c in file["credentials"].as_array().unwrap() {
        let scope = revoked::scope_json(&unhex(c["bytes"].as_str().unwrap()));
        assert_eq!(c.get("scope"), scope.as_ref(), "{}", c["name"]);
    }
}

#[test]
fn checks_match() {
    let file = load();
    for case in file["checks"].as_array().unwrap() {
        let got = outcome(&run(case, &file["credentials"]));
        assert_eq!(case["expect"], got, "{}", case["name"]);
    }
}

#[test]
fn lifts_match() {
    let file = load();
    assert_eq!(file["lifts"], revoked::lifts());
    for case in file["lifts"].as_array().unwrap() {
        let held = revoked::trust_of(&case["held"]);
        let lifted = held.lifted_by(&revoked::trust_of(&case["offered"]));
        assert_eq!(
            case["lifted"],
            revoked::lifted_json(lifted),
            "{}",
            case["name"]
        );
    }
}

#[test]
fn targets_match() {
    let file = load();
    for case in file["targets"].as_array().unwrap() {
        let target = t(case["pattern"].as_str().unwrap());
        let got = target.matches(
            case["service"].as_str().unwrap(),
            case["full_name"].as_str().unwrap(),
        );
        assert_eq!(case["matches"].as_bool().unwrap(), got, "{case}");
    }
    for bad in file["invalid_targets"].as_array().unwrap() {
        assert!(Target::parse(bad.as_str().unwrap()).is_err(), "{bad}");
    }
}

#[test]
fn issuer_keys_match() {
    let file = load();
    for k in file["issuers"].as_array().unwrap() {
        let key = issuer(k["name"].as_str().unwrap());
        assert_eq!(
            k["secret"].as_str().unwrap(),
            match k["name"].as_str().unwrap() {
                "issuer-a" => ISSUER_A,
                _ => ISSUER_B,
            }
        );
        assert_eq!(k["public_key"], hex(&key.public_key()));
        assert_eq!(k["key_id"], key_id(&key.public_key()));
    }
}

#[test]
#[ignore = "generates spec/vectors/credentials.json"]
fn generate_vectors() {
    let made = make_all();
    let credentials: Vec<Json> = made
        .iter()
        .map(|m| {
            let mut entry = json!({ "name": m.name, "made": m.how, "bytes": hex(&m.credential), "size": m.credential.len() });
            if let Ok(c) = Credential::from_bytes(&m.credential) {
                entry["key_id"] = json!(c.key_id());
                entry["chain"] = json!(c.chain().iter().map(|id| hex(&id.0)).collect::<Vec<_>>());
                entry["blocks"] = json!((0..c.blocks()).map(|i| c.block_source(i).unwrap()).collect::<Vec<_>>());
            }
            if let Some(scope) = revoked::scope_json(&m.credential) {
                entry["scope"] = scope;
            }
            entry
        })
        .collect();
    let file_credentials = Json::Array(credentials.clone());
    let pk = |name: &str| hex(&issuer(name).public_key());

    let policy = Policy::new(vec![
        Rule::group("ops", Action::Call, t("org.x.*")),
        Rule::group("staff", Action::Read, Target::any()),
        Rule::subject("alice", Action::Manage, t("org.x.kv")),
        Rule::subject("bob", Action::Call, Target::any()),
        Rule::subject("bob", Action::Manage, Target::any()),
        Rule::group("workers", Action::Admit, Target::any()),
        Rule::group("root", Action::Manage, Target::any()),
    ]);
    let get = Request::call("org.x.kv", "store.get", CallHint::ReadOnly);
    let put = Request::call("org.x.kv", "store.put", CallHint::Idempotent);
    let drop = Request::call("org.x.kv", "store.drop", CallHint::Destructive);
    let other_get = Request::call("org.x.other", "store.get", CallHint::ReadOnly);
    let admit = Request::admit("org.x.kv");

    // (name, credential, issuers, revoked issuers, revoked credentials, request, epoch)
    type Case<'a> = (
        &'a str,
        &'a str,
        Vec<&'a str>,
        Vec<&'a str>,
        Vec<&'a str>,
        Request,
        u64,
    );
    let a = || vec!["issuer-a", "issuer-b"];
    let cases: Vec<Case> = vec![
        (
            "an issued credential",
            "alice",
            a(),
            vec![],
            vec![],
            put.clone(),
            EPOCH,
        ),
        (
            "a policy rule for the subject",
            "alice",
            a(),
            vec![],
            vec![],
            Request::manage("org.x.kv"),
            EPOCH,
        ),
        (
            "no rule allows it",
            "alice",
            a(),
            vec![],
            vec![],
            Request::manage("org.y.db"),
            EPOCH,
        ),
        (
            "read covers read-only calls anywhere",
            "alice",
            a(),
            vec![],
            vec![],
            Request::call("org.y.db", "q.get", CallHint::ReadOnly),
            EPOCH,
        ),
        (
            "read does not cover other calls",
            "alice",
            a(),
            vec![],
            vec![],
            Request::call("org.y.db", "q.put", CallHint::Plain),
            EPOCH,
        ),
        (
            "an earlier epoch",
            "alice",
            a(),
            vec![],
            vec![],
            put.clone(),
            0,
        ),
        (
            "the credential's own epoch",
            "alice",
            a(),
            vec![],
            vec![],
            put.clone(),
            EPOCH + 1,
        ),
        (
            "its epoch revoked",
            "alice",
            a(),
            vec![],
            vec![],
            put.clone(),
            EPOCH + 2,
        ),
        (
            "unknown issuer",
            "alice",
            vec!["issuer-b"],
            vec![],
            vec![],
            put.clone(),
            EPOCH,
        ),
        (
            "issuer revoked",
            "alice",
            a(),
            vec!["issuer-a"],
            vec![],
            put.clone(),
            EPOCH,
        ),
        (
            "revoking a child leaves the parent",
            "alice",
            a(),
            vec![],
            vec!["alice-read"],
            put.clone(),
            EPOCH,
        ),
        (
            "read-only attenuation allows a read",
            "alice-read",
            a(),
            vec![],
            vec![],
            get.clone(),
            EPOCH,
        ),
        (
            "read-only attenuation refuses a write",
            "alice-read",
            a(),
            vec![],
            vec![],
            put.clone(),
            EPOCH,
        ),
        (
            "an attenuated epoch",
            "alice-read",
            a(),
            vec![],
            vec![],
            get.clone(),
            EPOCH + 1,
        ),
        (
            "revoking the parent revokes the child",
            "alice-read",
            a(),
            vec![],
            vec!["alice"],
            get.clone(),
            EPOCH,
        ),
        (
            "second attenuation, inside",
            "alice-read-kv",
            a(),
            vec![],
            vec![],
            get.clone(),
            EPOCH,
        ),
        (
            "second attenuation, outside",
            "alice-read-kv",
            a(),
            vec![],
            vec![],
            other_get.clone(),
            EPOCH,
        ),
        (
            "an empty target set allows nothing",
            "alice-none",
            a(),
            vec![],
            vec![],
            get.clone(),
            EPOCH,
        ),
        (
            "hint restriction allows",
            "bob",
            a(),
            vec![],
            vec![],
            put.clone(),
            EPOCH,
        ),
        (
            "hint restriction refuses",
            "bob",
            a(),
            vec![],
            vec![],
            drop.clone(),
            EPOCH,
        ),
        (
            "hint restriction refuses requests without a hint",
            "bob",
            a(),
            vec![],
            vec![],
            Request::manage("org.x.kv"),
            EPOCH,
        ),
        (
            "target restriction",
            "bob",
            a(),
            vec![],
            vec![],
            other_get.clone(),
            EPOCH,
        ),
        (
            "admission from the bound peer",
            "worker",
            a(),
            vec![],
            vec![],
            admit.clone().with_peer(WORKER_PEER),
            EPOCH,
        ),
        (
            "admission from another peer",
            "worker",
            a(),
            vec![],
            vec![],
            admit.clone().with_peer([0x43; 32]),
            EPOCH,
        ),
        (
            "admission without a peer",
            "worker",
            a(),
            vec![],
            vec![],
            admit.clone(),
            EPOCH,
        ),
        (
            "admission credential used for a call",
            "worker",
            a(),
            vec![],
            vec![],
            get.clone().with_peer(WORKER_PEER),
            EPOCH,
        ),
        (
            "facts in attenuation blocks are not trusted",
            "alice-forged-facts",
            a(),
            vec![],
            vec![],
            Request::manage("org.y.db"),
            EPOCH,
        ),
        (
            "facts in attenuation blocks do not undo a raise",
            "alice-forged-facts",
            a(),
            vec![],
            vec![],
            put.clone(),
            EPOCH + 2,
        ),
        (
            "an attenuation block that states an epoch fact",
            "alice-appended-epoch",
            a(),
            vec![],
            vec![],
            put.clone(),
            EPOCH + 2,
        ),
        (
            "an attenuation block with a rule that makes a request fact",
            "alice-appended-rule",
            a(),
            vec![],
            vec![],
            put.clone(),
            EPOCH,
        ),
        (
            "a third-party block that states an epoch fact",
            "alice-third-party-epoch",
            a(),
            vec![],
            vec![],
            put.clone(),
            EPOCH + 2,
        ),
        (
            "no checker states a time",
            "alice-timed",
            a(),
            vec![],
            vec![],
            put.clone(),
            EPOCH,
        ),
        (
            "a foreign check",
            "alice-foreign-check",
            a(),
            vec![],
            vec![],
            put.clone(),
            EPOCH,
        ),
        (
            "signed by another key",
            "wrong-key",
            a(),
            vec![],
            vec![],
            put.clone(),
            EPOCH,
        ),
        (
            "no root key id",
            "no-key-id",
            a(),
            vec![],
            vec![],
            put.clone(),
            EPOCH,
        ),
        (
            "tampered",
            "alice-tampered",
            a(),
            vec![],
            vec![],
            put.clone(),
            EPOCH,
        ),
        (
            "not a credential",
            "garbage",
            a(),
            vec![],
            vec![],
            put.clone(),
            EPOCH,
        ),
    ];
    let mut checks: Vec<Json> = cases
        .into_iter()
        .map(|(name, credential, issuers, revoked_issuers, revoked, request, epoch)| {
            let mut case = json!({
                "name": name,
                "credential": credential,
                "trust": {
                    "epoch": epoch,
                    "issuers": issuers.iter().map(|i| pk(i)).collect::<Vec<_>>(),
                    "revoked_issuers": revoked_issuers.iter().map(|i| pk(i)).collect::<Vec<_>>(),
                    "revoked": revoked.iter().map(|c| revoked::entry_of(c, &file_credentials)).collect::<Vec<_>>(),
                    "floors": {},
                },
                "policy": policy_json(&policy),
                "request": request_json(&request),
            });
            case["expect"] = outcome(&run(&case, &file_credentials));
            case
        })
        .collect();
    checks.extend(floors::checks(&policy, &file_credentials));
    checks.extend(revoked::checks(&policy, &file_credentials));
    let mut too_large = json!({
        "name": "too large",
        "credential": null,
        "zeros": MAX_CREDENTIAL_SIZE + 1,
        "trust": { "epoch": EPOCH, "issuers": [pk("issuer-a")], "revoked_issuers": [], "revoked": [], "floors": {} },
        "policy": policy_json(&policy),
        "request": request_json(&put),
    });
    too_large["expect"] = outcome(&run(&too_large, &file_credentials));
    checks.push(too_large);

    let target_cases = [
        ("*", "org.x.kv", "org.x.kv.store.get"),
        ("org.x.kv", "org.x.kv", "org.x.kv.store.get"),
        ("org.x.kv", "org.x.kv", "org.x.kv"),
        ("org.x.kv.store.get", "org.x.kv", "org.x.kv.store.get"),
        ("org.x.kv.store.get", "org.x.kv", "org.x.kv"),
        ("org.x.kv.store", "org.x.kv", "org.x.kv.store.get"),
        ("org.x.kv.store.*", "org.x.kv", "org.x.kv.store.get"),
        ("org.x.kv.*", "org.x.kv", "org.x.kv.store.get"),
        ("org.x.kv.*", "org.x.kv", "org.x.kv"),
        ("org.x.*", "org.x.kv", "org.x.kv"),
        ("org.x.k.*", "org.x.kv", "org.x.kv.store.get"),
        ("org.x", "org.x.kv", "org.x.kv.store.get"),
    ];
    let targets: Vec<Json> = target_cases
        .iter()
        .map(|(p, s, n)| json!({ "pattern": p, "service": s, "full_name": n, "matches": t(p).matches(s, n) }))
        .collect();
    let invalid_targets = [
        "", ".", "a.", ".a", "a..b", "a*", "a.*.b", "*.a", ".*", "a b", "a.**",
    ];

    let issuers: Vec<Json> = [("issuer-a", ISSUER_A), ("issuer-b", ISSUER_B)]
        .iter()
        .map(|(name, secret)| {
            let key = issuer(name);
            json!({ "name": name, "secret": secret, "public_key": hex(&key.public_key()), "key_id": key_id(&key.public_key()) })
        })
        .collect();

    let file = json!({
        "about": "Caller credentials (docs/protocol.md, section 14). Issuer secrets are RFC 8032 test keys. Each credential is made by `issue` or `attenuate` with the given next key (an Ed25519 secret), or crafted with the token library; `bytes` is the Biscuit token, `chain` the revocation ids of its blocks (the last is the credential's id), `blocks` each block's Datalog as the reference library prints it, and `scope`, for a credential that a trust set of both issuers at epoch 0 accepts, the `subject`, `subject_epoch` and `epoch` the checker reads from its issued block's encoding, which a revocation of any id of its chain covers. No check reads a clock: `issued` is a date for people (seconds since the Unix epoch), and a credential is valid while the trust set's `epoch` is at most its own, and while its `subject_epoch` (0 without one) is at least its subject's floor. Each check gives a trust set (its revocation epoch, public keys, revoked credential ids each with the scope it revokes in, its `subject`, `subject_epoch` and `epoch`, and the floor of each subject that has one), a policy, a request, and the expected result: `allow` with the subject, groups and credential id, or the refusal's name, with the id it names for `revoked`. A check without `credential` presents `zeros` zero bytes. Each lift gives a trust set held and one offered, each with its epoch, floors, revoked ids with their scopes and revoked issuer keys, and the revocation the one offered lifts while nothing else in it refuses what that refused, or null. A revoked id may leave once the set refuses, by its epoch or a floor, every credential its scope covers, its scope may change only to one of the same subject with a subject epoch and an epoch at least its own unless the set refuses all the scope held covered, and a revoked issuer key never leaves.",
        "issuers": issuers,
        "credentials": credentials,
        "checks": checks,
        "targets": targets,
        "invalid_targets": invalid_targets,
        "lifts": revoked::lifts(),
    });
    let text = serde_json::to_string_pretty(&file).unwrap() + "\n";
    std::fs::write(vectors_path(), text).unwrap();
}
