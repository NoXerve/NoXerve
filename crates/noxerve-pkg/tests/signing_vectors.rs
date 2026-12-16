//! Checks package signatures, the package trust set and revocation lists
//! against `spec/vectors/signing.json` (see `docs/protocol.md`, sections 8.7
//! to 8.9).
//!
//! Regenerate with:
//!
//! ```sh
//! cargo test -p noxerve-pkg --test signing_vectors -- --ignored generate_vectors
//! ```

use std::collections::BTreeMap;
use std::path::PathBuf;

use noxerve_pkg::signing::{
    Accepted, PackageTrust, REVOCATIONS_LABEL, Refusal, Revocations, SIGNATURE_LABEL, Signature,
    SignedRevocations, SigningKey, from_hex, hex,
};
use serde_json::{Value as Json, json};

fn vectors_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../spec/vectors/signing.json")
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("hex"))
        .collect()
}

fn key32(s: &str) -> [u8; 32] {
    from_hex(s).expect("32 bytes of hex")
}

/// The RFC 8032 test keys 1 to 3: a publisher, a revocation key and a
/// stranger that the trust set does not name.
const SEEDS: [(&str, &str); 3] = [
    (
        "publisher",
        "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60",
    ),
    (
        "revoker",
        "4ccd089b28ff96da9db6c346ec114e0f5b8a319f35aba624da8cf6ed4fb8a6fb",
    ),
    (
        "stranger",
        "c5aa8df43f9f837bedb7442f31dcb7b166d38535076f094b85ce3a2e0b4458f7",
    ),
];

fn load() -> Json {
    let text = std::fs::read_to_string(vectors_path()).expect("spec/vectors/signing.json");
    serde_json::from_str(&text).expect("valid JSON")
}

fn result_of_check(result: Result<[u8; 32], Refusal>) -> Json {
    match result {
        Ok(publisher) => json!({ "publisher": hex(&publisher) }),
        Err(refusal) => json!({ "refused": refusal.name() }),
    }
}

fn result_of_accept(result: Result<Accepted, Refusal>) -> Json {
    match result {
        Ok(Accepted::Newer(_)) => json!("newer"),
        Ok(Accepted::Same) => json!("same"),
        Err(refusal) => json!({ "refused": refusal.name() }),
    }
}

/// The lists of the file, by name.
fn lists(vectors: &Json) -> BTreeMap<String, SignedRevocations> {
    vectors["lists"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| {
            let bytes = unhex(l["bytes"].as_str().unwrap());
            (
                l["name"].as_str().unwrap().to_string(),
                SignedRevocations::from_bytes(&bytes).unwrap(),
            )
        })
        .collect()
}

fn trust(vectors: &Json) -> PackageTrust {
    let t = &vectors["trust"];
    let keys = |field: &str| -> Vec<[u8; 32]> {
        t[field]
            .as_array()
            .unwrap()
            .iter()
            .map(|k| key32(k.as_str().unwrap()))
            .collect()
    };
    PackageTrust::new(keys("publishers"), keys("revokers"))
}

#[test]
fn keys_and_signatures_match() {
    let vectors = load();
    let mut keys = BTreeMap::new();
    for k in vectors["keys"].as_array().unwrap() {
        let seed = key32(k["seed"].as_str().unwrap());
        let key = SigningKey::from_seed(&seed);
        assert_eq!(hex(&key.public_key()), k["public"].as_str().unwrap());
        keys.insert(k["name"].as_str().unwrap().to_string(), key);
    }
    assert_eq!(
        hex(SIGNATURE_LABEL),
        vectors["labels"]["signature"].as_str().unwrap()
    );
    assert_eq!(
        hex(REVOCATIONS_LABEL),
        vectors["labels"]["revocations"].as_str().unwrap()
    );

    let p = &vectors["package"];
    let digest = key32(p["digest"].as_str().unwrap());
    assert_eq!(
        hex(&Signature::message(&digest)),
        p["message"].as_str().unwrap()
    );
    let signature = Signature::sign(&keys["publisher"], &digest);
    assert_eq!(
        hex(&signature.to_bytes()),
        p["signature_file"].as_str().unwrap()
    );

    // Each list is the one its fields give, signed by its signer.
    for l in vectors["lists"].as_array().unwrap() {
        let name = l["name"].as_str().unwrap();
        let set = |field: &str| -> Vec<[u8; 32]> {
            l[field]
                .as_array()
                .unwrap()
                .iter()
                .map(|k| key32(k.as_str().unwrap()))
                .collect()
        };
        let list = Revocations::new(l["epoch"].as_u64().unwrap())
            .keys(set("keys"))
            .digests(set("digests"))
            .sign(&keys[l["signer"].as_str().unwrap()]);
        assert_eq!(hex(list.to_bytes()), l["bytes"].as_str().unwrap(), "{name}");
        let read = SignedRevocations::from_bytes(list.to_bytes()).unwrap();
        assert_eq!(read, list, "{name}");
        assert!(read.verifies(), "{name}");
    }
}

#[test]
fn checks_match() {
    let vectors = load();
    let trust = trust(&vectors);
    let lists = lists(&vectors);
    for case in vectors["checks"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let digest = key32(case["digest"].as_str().unwrap());
        let signature = case["signature_file"].as_str().map(unhex);
        let list = case["list"].as_str().map(|l| &lists[l].list);
        let got = result_of_check(trust.check(list, &digest, signature.as_deref()));
        assert_eq!(got, case["result"], "{name}");
    }
}

#[test]
fn acceptance_matches() {
    let vectors = load();
    let trust = trust(&vectors);
    let lists = lists(&vectors);
    for case in vectors["accepts"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let current = case["current"].as_str().map(|l| &lists[l]);
        let bytes = unhex(case["bytes"].as_str().unwrap());
        let got = result_of_accept(trust.accept(current, &bytes));
        assert_eq!(got, case["result"], "{name}");
    }
}

/// Writes `spec/vectors/signing.json` from the current code.
#[test]
#[ignore = "generates spec/vectors/signing.json"]
fn generate_vectors() {
    let keys: BTreeMap<&str, SigningKey> = SEEDS
        .iter()
        .map(|(name, seed)| (*name, SigningKey::from_seed(&key32(seed))))
        .collect();
    let public = |name: &str| keys[name].public_key();
    let trust = PackageTrust::new([public("publisher")], [public("revoker")]);

    // The tiny package of pkg.json.
    let pkg: Json = serde_json::from_str(
        &std::fs::read_to_string(vectors_path().with_file_name("pkg.json")).unwrap(),
    )
    .unwrap();
    let digest = key32(pkg["package"]["digest"].as_str().unwrap());
    let other_digest = *blake3::hash(b"another package").as_bytes();
    let signature = Signature::sign(&keys["publisher"], &digest).to_bytes();

    // Lists, by name: (epoch, signer, keys, digests).
    type ListSpec<'a> = (&'a str, u64, &'a str, Vec<[u8; 32]>, Vec<[u8; 32]>);
    let specs: Vec<ListSpec> = vec![
        ("empty, epoch 1", 1, "revoker", vec![], vec![]),
        (
            "the package, epoch 2",
            2,
            "revoker",
            vec![],
            vec![other_digest, digest],
        ),
        (
            "the publisher, epoch 3",
            3,
            "revoker",
            vec![public("publisher")],
            vec![],
        ),
        ("another epoch 3", 3, "revoker", vec![], vec![other_digest]),
        (
            "the revocation key itself, epoch 4",
            4,
            "revoker",
            vec![public("revoker")],
            vec![],
        ),
        ("by the stranger, epoch 5", 5, "stranger", vec![], vec![]),
        ("by the publisher, epoch 5", 5, "publisher", vec![], vec![]),
        ("epoch 0", 0, "revoker", vec![], vec![]),
        ("epoch 5", 5, "revoker", vec![], vec![]),
    ];
    let signed: BTreeMap<&str, SignedRevocations> = specs
        .iter()
        .map(|(name, epoch, signer, revoked_keys, digests)| {
            let list = Revocations::new(*epoch)
                .keys(revoked_keys.iter().copied())
                .digests(digests.iter().copied())
                .sign(&keys[signer]);
            (*name, list)
        })
        .collect();
    let lists_json: Vec<Json> = specs
        .iter()
        .map(|(name, epoch, signer, _, _)| {
            let list = &signed[name];
            json!({
                "name": name,
                "epoch": epoch,
                "signer": signer,
                "keys": list.list.keys.iter().map(|k| hex(k)).collect::<Vec<_>>(),
                "digests": list.list.digests.iter().map(|d| hex(d)).collect::<Vec<_>>(),
                "bytes": hex(list.to_bytes()),
            })
        })
        .collect();

    // Checks of a package's signature.
    let mut changed = signature;
    changed[100] ^= 0x01;
    let mut wrong_magic = signature;
    wrong_magic[3] = b'2';
    let stranger_signature = Signature::sign(&keys["stranger"], &digest).to_bytes();
    let other_signature = Signature::sign(&keys["publisher"], &other_digest).to_bytes();
    // (name, digest, signature file, the host's newest list)
    type CheckCase<'a> = (&'a str, [u8; 32], Option<Vec<u8>>, Option<&'a str>);
    let check_cases: Vec<CheckCase> = vec![
        ("trusted", digest, Some(signature.to_vec()), None),
        (
            "trusted, with a list that revokes nothing",
            digest,
            Some(signature.to_vec()),
            Some("empty, epoch 1"),
        ),
        ("unsigned", digest, None, None),
        (
            "a signature file one byte short",
            digest,
            Some(signature[..131].to_vec()),
            None,
        ),
        ("another magic", digest, Some(wrong_magic.to_vec()), None),
        (
            "the signature of another package",
            digest,
            Some(other_signature.to_vec()),
            None,
        ),
        (
            "signed by a key outside the trust set",
            digest,
            Some(stranger_signature.to_vec()),
            None,
        ),
        ("a changed signature", digest, Some(changed.to_vec()), None),
        (
            "the publisher is revoked",
            digest,
            Some(signature.to_vec()),
            Some("the publisher, epoch 3"),
        ),
        (
            "the package is revoked",
            digest,
            Some(signature.to_vec()),
            Some("the package, epoch 2"),
        ),
    ];
    let checks: Vec<Json> = check_cases
        .into_iter()
        .map(|(name, d, sig, list)| {
            let result = trust.check(list.map(|l| &signed[l].list), &d, sig.as_deref());
            json!({
                "name": name,
                "digest": hex(&d),
                "signature_file": sig.map(|s| hex(&s)),
                "list": list,
                "result": result_of_check(result),
            })
        })
        .collect();

    // Lists a host receives, given its newest list.
    let bytes = |name: &str| signed[name].to_bytes().to_vec();
    let mut truncated = bytes("the package, epoch 2");
    truncated.pop();
    let mut unsorted = bytes("the package, epoch 2");
    let at = 4 + 8 + 32 + 4 + 4;
    let (first, second) = (
        unsorted[at..at + 32].to_vec(),
        unsorted[at + 32..at + 64].to_vec(),
    );
    unsorted[at..at + 32].copy_from_slice(&second);
    unsorted[at + 32..at + 64].copy_from_slice(&first);
    let mut duplicate = bytes("the package, epoch 2");
    let copy = duplicate[at..at + 32].to_vec();
    duplicate[at + 32..at + 64].copy_from_slice(&copy);
    let mut bad = bytes("epoch 5");
    let last = bad.len() - 1;
    bad[last] ^= 0x01;
    let accept_cases: Vec<(&str, Option<&str>, Vec<u8>)> = vec![
        ("a first list", None, bytes("empty, epoch 1")),
        (
            "a newer list",
            Some("empty, epoch 1"),
            bytes("the package, epoch 2"),
        ),
        (
            "the newest list again",
            Some("the package, epoch 2"),
            bytes("the package, epoch 2"),
        ),
        (
            "an older list",
            Some("the package, epoch 2"),
            bytes("empty, epoch 1"),
        ),
        (
            "another list with the same epoch",
            Some("the publisher, epoch 3"),
            bytes("another epoch 3"),
        ),
        ("epoch 0 with no list", None, bytes("epoch 0")),
        (
            "signed by a key outside the trust set",
            Some("empty, epoch 1"),
            bytes("by the stranger, epoch 5"),
        ),
        (
            "signed by a publisher that is not a revocation key",
            Some("empty, epoch 1"),
            bytes("by the publisher, epoch 5"),
        ),
        ("a changed signature", Some("empty, epoch 1"), bad),
        (
            "a list that revokes its own signer",
            Some("the publisher, epoch 3"),
            bytes("the revocation key itself, epoch 4"),
        ),
        (
            "a list by a revoked revocation key",
            Some("the revocation key itself, epoch 4"),
            bytes("epoch 5"),
        ),
        ("one byte short", None, truncated),
        ("digests out of order", None, unsorted),
        ("a digest twice", None, duplicate),
        ("another magic", None, {
            let mut b = bytes("empty, epoch 1");
            b[3] = b'2';
            b
        }),
    ];
    let accepts: Vec<Json> = accept_cases
        .into_iter()
        .map(|(name, current, list)| {
            let result = trust.accept(current.map(|c| &signed[c]), &list);
            json!({
                "name": name,
                "current": current,
                "bytes": hex(&list),
                "result": result_of_accept(result),
            })
        })
        .collect();

    let out = json!({
        "about": "Package signatures, the package trust set and revocation lists (docs/protocol.md, sections 8.7 to 8.9). Keys are the RFC 8032 test keys 1 to 3, by seed and public key. `package.digest` is the digest of the tiny package of pkg.json; `message` is what its signature signs, and `signature_file` the publisher's signature file. `trust` is the package trust set of every case. `lists` are signed revocation lists with their fields and bytes. `checks`: a package digest, its signature file (null: unsigned) and the host's newest list (null: none), with the publisher the check admits or the refusal. `accepts`: the host's newest list (null: none) and the bytes of a list it receives, with `newer` (the list replaces the host's), `same` (nothing changes) or the refusal.",
        "labels": { "signature": hex(SIGNATURE_LABEL), "revocations": hex(REVOCATIONS_LABEL) },
        "keys": SEEDS.iter().map(|(name, seed)| json!({
            "name": name,
            "seed": seed,
            "public": hex(&public(name)),
        })).collect::<Vec<_>>(),
        "trust": {
            "publishers": [hex(&public("publisher"))],
            "revokers": [hex(&public("revoker"))],
        },
        "package": {
            "digest": hex(&digest),
            "message": hex(&Signature::message(&digest)),
            "signature_file": hex(&signature),
        },
        "lists": lists_json,
        "checks": checks,
        "accepts": accepts,
    });
    std::fs::write(
        vectors_path(),
        serde_json::to_string_pretty(&out).unwrap() + "\n",
    )
    .unwrap();
}
