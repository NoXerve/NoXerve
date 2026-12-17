//! Checks threshold keys against `spec/vectors/threshold.json` (see
//! `docs/protocol.md`, section 8.10): key records, the signing rounds byte
//! for byte, distributed key generation, the refusals of each step, and
//! the trust checks of packages, revocation lists and credentials signed
//! by threshold keys.
//!
//! Signing is randomized, so the file fixes each holder's nonces: from
//! them, the commitments, the request, every signature share and the
//! signature follow, as RFC 9591 computes them.
//!
//! Regenerate with:
//!
//! ```sh
//! cargo test -p noxerve-pkg --test threshold_vectors -- --ignored generate_vectors
//! ```

use std::path::PathBuf;

use noxerve_credential::threshold::{
    self, Commitment, DkgRound1, DkgRound2, Holder, KeyRecord, KeyShare, Nonces, SignatureShare,
    SigningRequest, Threshold, ThresholdError, TrustRoot,
};
use noxerve_credential::{
    Checker, Claims, Policy, SigningKey, TrustSet, UnsignedCredential, verify_signature,
};
use noxerve_pkg::signing::{
    Accepted, PackageTrust, Revocations, SIGNATURE_SIZE, Signature, SignedRevocations, from_hex,
    hex,
};
use rand_chacha::ChaCha20Rng;
use rand_chacha::rand_core::SeedableRng;
use serde_json::{Value as Json, json};

fn vectors_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../spec/vectors/threshold.json")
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

fn bytes(j: &Json) -> Vec<u8> {
    unhex(j.as_str().expect("a hex string"))
}

fn load() -> Json {
    let text = std::fs::read_to_string(vectors_path()).expect("spec/vectors/threshold.json");
    serde_json::from_str(&text).expect("valid JSON")
}

fn rng(seed: u8) -> ChaCha20Rng {
    ChaCha20Rng::from_seed([seed; 32])
}

/// The RFC 8032 test 1 key: split into shares, it keeps its public key.
const SPLIT_SEED: &str = "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60";

/// The tiny package of pkg.json.
fn tiny_digest() -> [u8; 32] {
    let pkg: Json = serde_json::from_str(
        &std::fs::read_to_string(vectors_path().with_file_name("pkg.json")).unwrap(),
    )
    .unwrap();
    key32(pkg["package"]["digest"].as_str().unwrap())
}

fn outcome<T>(result: Result<T, ThresholdError>) -> Json {
    match result {
        Ok(_) => json!("ok"),
        Err(e) => json!({ "refused": e.name() }),
    }
}

/// A key in the file: its record and its holders' shares.
struct Key {
    record: KeyRecord,
    shares: Vec<KeyShare>,
}

fn key_json(key: &Key) -> Json {
    json!({
        "key": hex(&key.record.key()),
        "k": key.record.threshold().k(),
        "n": key.record.threshold().n(),
        "record": hex(&key.record.to_bytes()),
        "shares": key.shares.iter().map(|s| json!({
            "holder": s.holder(),
            "verifying_share": hex(&s.verifying_share()),
            "file": hex(&s.to_bytes()),
        })).collect::<Vec<_>>(),
    })
}

fn key_from(j: &Json) -> Key {
    let record = KeyRecord::from_bytes(&bytes(&j["record"])).expect("a valid record");
    let shares = j["shares"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| KeyShare::from_bytes(&bytes(&s["file"])).expect("a valid share"))
        .collect();
    Key { record, shares }
}

/// One signing by `signers`, with fresh nonces from `rng`: every value of
/// both rounds.
fn signing_json(key: &Key, signers: &[Holder], message: &[u8], rng: &mut ChaCha20Rng) -> Json {
    let mut nonces = Vec::new();
    let mut commitments = Vec::new();
    for &h in signers {
        let (n, c) = threshold::commit(&key.shares[usize::from(h) - 1], rng).unwrap();
        nonces.push(n);
        commitments.push(c);
    }
    let nonce_bytes: Vec<String> = nonces.iter().map(|n| hex(&n.to_bytes())).collect();
    let request = SigningRequest::new(&key.record, message.to_vec(), commitments.clone()).unwrap();
    let shares: Vec<SignatureShare> = signers
        .iter()
        .zip(nonces)
        .map(|(h, n)| threshold::sign_share(&key.shares[usize::from(*h) - 1], n, &request).unwrap())
        .collect();
    let signature = threshold::aggregate(&key.record, &request, &shares).unwrap();
    json!({
        "signers": signers,
        "message": hex(message),
        "nonces": nonce_bytes,
        "commitments": commitments.iter().map(|c| hex(&c.to_bytes())).collect::<Vec<_>>(),
        "request": hex(&request.to_bytes()),
        "signature_shares": shares.iter().map(|s| hex(&s.to_bytes())).collect::<Vec<_>>(),
        "signature": hex(&signature),
    })
}

/// Checks a signing of the file: every value follows from the shares, the
/// nonces and the message. Returns the signature.
fn check_signing(key: &Key, j: &Json) -> [u8; 64] {
    let signers: Vec<Holder> = j["signers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h.as_u64().unwrap() as Holder)
        .collect();
    let message = bytes(&j["message"]);
    let mut commitments = Vec::new();
    let mut nonces = Vec::new();
    for (i, h) in signers.iter().enumerate() {
        let n = Nonces::from_bytes(&bytes(&j["nonces"][i])).unwrap();
        assert_eq!(n.holder(), *h);
        let c = n.commitment().unwrap();
        assert_eq!(hex(&c.to_bytes()), j["commitments"][i].as_str().unwrap());
        assert_eq!(Commitment::from_bytes(&c.to_bytes()), Ok(c));
        commitments.push(c);
        nonces.push(n);
    }
    let request = SigningRequest::new(&key.record, message.clone(), commitments).unwrap();
    assert_eq!(hex(&request.to_bytes()), j["request"].as_str().unwrap());
    assert_eq!(
        SigningRequest::from_bytes(&request.to_bytes()),
        Ok(request.clone())
    );
    let mut shares = Vec::new();
    for ((i, h), n) in signers.iter().enumerate().zip(nonces) {
        let s = threshold::sign_share(&key.shares[usize::from(*h) - 1], n, &request).unwrap();
        assert_eq!(
            hex(&s.to_bytes()),
            j["signature_shares"][i].as_str().unwrap()
        );
        assert_eq!(SignatureShare::from_bytes(&s.to_bytes()), Ok(s));
        shares.push(s);
    }
    let signature = threshold::aggregate(&key.record, &request, &shares).unwrap();
    assert_eq!(hex(&signature), j["signature"].as_str().unwrap());
    // An ordinary Ed25519 signature by the key.
    assert!(verify_signature(&key.record.key(), &message, &signature));
    signature
}

/// A record whose shares lie on a polynomial of lower degree than its `k`
/// claims: made from a 2-of-3 record by claiming 3 of 3.
fn overstated(record: &KeyRecord) -> Vec<u8> {
    let mut b = record.to_bytes();
    b[5] = 3;
    b
}

fn records_json(dealt: &Key) -> Json {
    let good = dealt.record.to_bytes();
    let mut cases: Vec<(&str, Vec<u8>)> = vec![("valid, 2 of 3", good.clone())];
    let mut magic = good.clone();
    magic[3] = b'2';
    cases.push(("another magic", magic));
    cases.push(("one share short", good[..good.len() - 32].to_vec()));
    let mut k1 = good.clone();
    k1[5] = 1;
    cases.push(("k of 1", k1));
    let mut k_over_n = good.clone();
    k_over_n[5] = 4;
    cases.push(("k above n", k_over_n));
    cases.push((
        "k overstated: shares of degree 1 claiming 3 of 3",
        overstated(&dealt.record),
    ));
    let mut off = good.clone();
    let (a, b) = (40, 40 + 2 * 32);
    let third: Vec<u8> = off[b..b + 32].to_vec();
    off[b..b + 32].copy_from_slice(&good[a..a + 32]);
    off[a..a + 32].copy_from_slice(&third);
    cases.push(("holders 1 and 3 swapped", off));
    let mut key = good.clone();
    key[8..40].copy_from_slice(&good[40..72]);
    cases.push(("the key replaced by holder 1's share", key));
    let mut small = good.clone();
    // A point of order 2: (0, -1).
    let mut order2 = [0xff; 32];
    order2[0] = 0xec;
    order2[31] = 0x7f;
    small[72..104].copy_from_slice(&order2);
    cases.push(("a share of small order", small));
    json!(
        cases
            .into_iter()
            .map(|(name, b)| json!({
                "name": name,
                "bytes": hex(&b),
                "result": match KeyRecord::from_bytes(&b) {
                    Ok(_) => json!("valid"),
                    Err(e) => json!({ "refused": e.name() }),
                },
            }))
            .collect::<Vec<_>>()
    )
}

/// The refusals of the signing rounds, each by name with its result.
fn refusals(dealt: &Key, other: &Key, rng: &mut ChaCha20Rng) -> Json {
    let record = &dealt.record;
    let share = |h: usize| &dealt.shares[h - 1];
    let mut commit = |h: usize| threshold::commit(share(h), rng).unwrap();
    let (n1, c1) = commit(1);
    let (n2, c2) = commit(2);
    let (n3, c3) = commit(3);
    let m = b"m".to_vec();
    let mut out = Vec::new();
    let mut case = |name: &str, result: Json| out.push(json!({ "name": name, "result": result }));
    case(
        "a request with k - 1 commitments",
        outcome(SigningRequest::new(record, m.clone(), vec![c1])),
    );
    case(
        "a request with one holder twice",
        outcome(SigningRequest::new(record, m.clone(), vec![c1, c1])),
    );
    let (_, foreign) = threshold::commit(&other.shares[1], &mut rng_for_refusals()).unwrap();
    case(
        "a request with a commitment for another key",
        outcome(SigningRequest::new(record, m.clone(), vec![c1, foreign])),
    );
    let request = SigningRequest::new(record, m.clone(), vec![c1, c2]).unwrap();
    let s1 = threshold::sign_share(share(1), n1, &request).unwrap();
    let s2 = threshold::sign_share(share(2), n2, &request).unwrap();
    case(
        "holder 3 signs a request without its commitment",
        outcome(threshold::sign_share(share(3), n3, &request)),
    );
    let (n1b, _) = threshold::commit(share(1), &mut rng_for_refusals()).unwrap();
    case(
        "holder 1 signs with nonces other than those it committed to",
        outcome(threshold::sign_share(share(1), n1b, &request)),
    );
    let request13 = SigningRequest::new(record, m.clone(), vec![c1, c3]).unwrap();
    let (n3b, c3b) = threshold::commit(share(3), &mut rng_for_refusals()).unwrap();
    let request13b = SigningRequest::new(record, m.clone(), vec![c1, c3b]).unwrap();
    let s3 = threshold::sign_share(share(3), n3b, &request13b).unwrap();
    case(
        "a share from holder 3, outside the request of holders 1 and 2",
        outcome(threshold::aggregate(record, &request, &[s1, s2, s3])),
    );
    case(
        "k - 1 shares: holder 2's is missing",
        outcome(threshold::aggregate(record, &request, &[s1])),
    );
    let mut swapped = s2.to_bytes();
    swapped[38..].copy_from_slice(&s1.to_bytes()[38..]);
    let swapped = SignatureShare::from_bytes(&swapped).unwrap();
    case(
        "holder 2 sends holder 1's share",
        threshold::aggregate(record, &request, &[s1, swapped])
            .map(|_| json!("ok"))
            .unwrap_or_else(|e| match e {
                ThresholdError::BadShares(h) => json!({ "refused": "bad-shares", "holders": h }),
                e => json!({ "refused": e.name() }),
            }),
    );
    case(
        "shares of another request",
        threshold::aggregate(record, &request13, &[s1, s3])
            .map(|_| json!("ok"))
            .unwrap_or_else(|e| match e {
                ThresholdError::BadShares(h) => json!({ "refused": "bad-shares", "holders": h }),
                e => json!({ "refused": e.name() }),
            }),
    );
    case(
        "the shares aggregated under another key's record",
        outcome(threshold::aggregate(&other.record, &request, &[s1, s2])),
    );
    json!(out)
}

fn rng_for_refusals() -> ChaCha20Rng {
    rng(99)
}

/// Distributed key generation by three holders, each from its own seed.
fn dkg(seeds: &[u8; 3]) -> (Json, Key) {
    let t = Threshold::new(2, 3).unwrap();
    let mut states = Vec::new();
    let mut round1 = Vec::new();
    for (h, seed) in (1..).zip(seeds) {
        let (s, p) = threshold::dkg_start(h, t, &mut rng(*seed)).unwrap();
        states.push(s);
        round1.push(p);
    }
    let mut next = Vec::new();
    let mut round2 = Vec::new();
    for s in &states {
        let (n, out) = threshold::dkg_shares(s, &round1).unwrap();
        next.push(n);
        round2.extend(out);
    }
    let mut record = None;
    let mut shares = Vec::new();
    for s in &next {
        let mine: Vec<DkgRound2> = round2
            .iter()
            .filter(|p| p.to() == s.holder())
            .cloned()
            .collect();
        let (r, share) = threshold::dkg_finish(s, &round1, &mine).unwrap();
        assert!(record.as_ref().is_none_or(|known| *known == r));
        record = Some(r);
        shares.push(share);
    }
    let key = Key {
        record: record.unwrap(),
        shares,
    };
    let j = json!({
        "seeds": seeds.iter().map(|s| hex(&[*s; 32])).collect::<Vec<_>>(),
        "round1": round1.iter().map(|p| hex(&p.to_bytes())).collect::<Vec<_>>(),
        "round2": round2.iter().map(|p| json!({
            "from": p.from(),
            "to": p.to(),
            "bytes": hex(&p.to_bytes()),
        })).collect::<Vec<_>>(),
        "result": key_json(&key),
    });
    (j, key)
}

/// The keys of the file: dealt, split and generated, and a stranger.
fn keys() -> (Key, Key, Key, Key) {
    let t = Threshold::new(2, 3).unwrap();
    let (record, shares) = threshold::deal(t, &mut rng(1)).unwrap();
    let dealt = Key { record, shares };
    let split_key = SigningKey::from_seed(&key32(SPLIT_SEED));
    let (record, shares) = threshold::split(&split_key, t, &mut rng(2)).unwrap();
    let split = Key { record, shares };
    let (_, generated) = dkg(&[11, 12, 13]);
    let (record, shares) = threshold::deal(t, &mut rng(3)).unwrap();
    let stranger = Key { record, shares };
    (dealt, split, generated, stranger)
}

#[test]
#[ignore = "generates spec/vectors/threshold.json"]
fn generate_vectors() {
    let (dealt, split, _, stranger) = keys();
    let (dkg_json, generated) = dkg(&[11, 12, 13]);
    let digest = tiny_digest();
    let mut signing_rng = rng(50);

    // The tiny package, signed by holders 1 and 3 of the dealt publisher key.
    let package = signing_json(
        &dealt,
        &[1, 3],
        &Signature::message(&digest),
        &mut signing_rng,
    );
    let signature: [u8; 64] = bytes(&package["signature"]).try_into().unwrap();
    let signature_file = Signature::from_parts(dealt.record.key(), &digest, signature)
        .unwrap()
        .to_bytes();

    // A revocation list of the package, by holders 2 and 3 of the split
    // revocation key; and the same list by all three.
    let list = Revocations::new(1).digests([digest]);
    let revoker = split.record.key();
    let revocations = signing_json(&split, &[2, 3], &list.message(&revoker), &mut signing_rng);
    let all_three = signing_json(
        &split,
        &[1, 2, 3],
        &list.message(&revoker),
        &mut signing_rng,
    );
    let list_bytes = list
        .clone()
        .with_signature(
            revoker,
            bytes(&revocations["signature"]).try_into().unwrap(),
        )
        .unwrap();

    // A credential for alice by holders 1 and 2 of the generated issuer key.
    let claims = Claims::new("alice", 4).groups(["ops"]);
    let unsigned = noxerve_credential::Credential::prepare_with_next_key(
        &generated.record.key(),
        &claims,
        &[8; 32],
    )
    .unwrap();
    let credential = signing_json(&generated, &[1, 2], unsigned.message(), &mut signing_rng);
    let credential_bytes = unsigned
        .complete(&bytes(&credential["signature"]).try_into().unwrap())
        .unwrap()
        .to_bytes();

    let out = json!({
        "about": "Threshold keys (docs/protocol.md, section 8.10): FROST(Ed25519, SHA-512), RFC 9591, whose signatures are ordinary Ed25519 signatures. Byte strings are hex. `dealt` is a 2-of-3 key a trusted dealer made, `split` the RFC 8032 test 1 key split 2 of 3 (its key is that key's public key), `dkg` a 2-of-3 key made by distributed key generation from each holder's random seed, with every package of both rounds; the seeds only reproduce the reference implementation's choices. Each key lists its record and each holder's share file. `records`: key records with `valid` or the refusal. `signings`: a signing by the holders `signers` of a message, with each holder's nonces file, the commitments, the request, the signature shares and the signature, which follow from the nonces, the shares and the message. `package` is the tiny package of pkg.json signed by the dealt key as publisher, with its signature file; `revocations` and `revocations_by_all` a list revoking it at epoch 1, signed by the split key, with the list's bytes; `credential` an unsigned credential (its next key's secret is 32 bytes of 0x08) completed by the dkg key as issuer, and the credential. `refusals`: the steps of the signing rounds that must be refused, with the refusal's name and, for `bad-shares`, the holders named. `trust`: the checks of a host whose trust set lists the dealt key as publisher, the split key as revocation key and the dkg key as issuer, each by its record.",
        "dealt": key_json(&dealt),
        "split": key_json(&split),
        "split_seed": SPLIT_SEED,
        "dkg": dkg_json,
        "records": records_json(&dealt),
        "signings": {
            "package": package,
            "revocations": revocations,
            "revocations_by_all": all_three,
            "credential": credential,
        },
        "package": {
            "digest": hex(&digest),
            "signature_file": hex(&signature_file),
        },
        "revocations": hex(list_bytes.to_bytes()),
        "credential": {
            "unsigned": hex(&unsigned.to_bytes()),
            "bytes": hex(&credential_bytes),
        },
        "refusals": refusals(&dealt, &stranger, &mut rng(60)),
        "trust": {
            "package": "admitted, signed by the dealt key",
            "revocations": "accepted; the package is then refused as package-revoked",
            "credential": "verified, issued by the dkg key to alice",
        },
    });
    std::fs::write(
        vectors_path(),
        serde_json::to_string_pretty(&out).unwrap() + "\n",
    )
    .unwrap();
}

#[test]
fn records_match() {
    let v = load();
    for case in v["records"].as_array().unwrap() {
        let result = match KeyRecord::from_bytes(&bytes(&case["bytes"])) {
            Ok(r) => {
                assert_eq!(r.to_bytes(), bytes(&case["bytes"]));
                json!("valid")
            }
            Err(e) => json!({ "refused": e.name() }),
        };
        assert_eq!(result, case["result"], "{}", case["name"]);
    }
    for name in ["dealt", "split"] {
        let key = key_from(&v[name]);
        assert_eq!(hex(&key.record.key()), v[name]["key"].as_str().unwrap());
        for (share, j) in key.shares.iter().zip(v[name]["shares"].as_array().unwrap()) {
            share.check(&key.record).unwrap();
            assert_eq!(
                hex(&share.verifying_share()),
                j["verifying_share"].as_str().unwrap()
            );
        }
    }
    let split = SigningKey::from_seed(&key32(v["split_seed"].as_str().unwrap()));
    assert_eq!(
        hex(&split.public_key()),
        v["split"]["key"].as_str().unwrap()
    );
}

#[test]
fn signings_match() {
    let v = load();
    let dealt = key_from(&v["dealt"]);
    let split = key_from(&v["split"]);
    let generated = key_from(&v["dkg"]["result"]);
    let s = &v["signings"];
    check_signing(&dealt, &s["package"]);
    let by_two = check_signing(&split, &s["revocations"]);
    let by_three = check_signing(&split, &s["revocations_by_all"]);
    // Two signings of one message by different holders: both verify, and
    // they differ, since every signing draws fresh nonces.
    assert_ne!(by_two, by_three);
    check_signing(&generated, &s["credential"]);
}

#[test]
fn distributed_generation_matches() {
    let v = load();
    let d = &v["dkg"];
    for p in d["round1"].as_array().unwrap() {
        let b = bytes(p);
        assert_eq!(DkgRound1::from_bytes(&b).unwrap().to_bytes(), b);
    }
    for p in d["round2"].as_array().unwrap() {
        let b = bytes(&p["bytes"]);
        let read = DkgRound2::from_bytes(&b).unwrap();
        assert_eq!(
            (read.from(), read.to()),
            (
                p["from"].as_u64().unwrap() as Holder,
                p["to"].as_u64().unwrap() as Holder
            )
        );
        assert_eq!(&*read.to_bytes(), &b[..]);
    }
    let seeds: Vec<u8> = d["seeds"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| bytes(s)[0])
        .collect();
    let (again, _) = dkg(&seeds.try_into().unwrap());
    assert_eq!(&again, d);
}

#[test]
fn refusals_match() {
    let v = load();
    let (dealt, _, _, stranger) = keys();
    assert_eq!(key_json(&dealt), v["dealt"]);
    assert_eq!(refusals(&dealt, &stranger, &mut rng(60)), v["refusals"]);
}

#[test]
fn trust_checks_match() {
    let v = load();
    let dealt = key_from(&v["dealt"]);
    let split = key_from(&v["split"]);
    let generated = key_from(&v["dkg"]["result"]);
    let trust = PackageTrust::from_roots(
        [TrustRoot::from(&dealt.record)],
        [TrustRoot::from(&split.record)],
    );
    assert_eq!(
        trust.threshold_of(&dealt.record.key()),
        Threshold::new(2, 3).unwrap()
    );

    let digest = key32(v["package"]["digest"].as_str().unwrap());
    let file = bytes(&v["package"]["signature_file"]);
    assert_eq!(file.len(), SIGNATURE_SIZE);
    assert_eq!(
        trust.check(None, &digest, Some(&file)),
        Ok(dealt.record.key())
    );

    let list = bytes(&v["revocations"]);
    let Ok(Accepted::Newer(list)) = trust.accept(None, &list) else {
        panic!("the list is accepted")
    };
    assert_eq!(
        SignedRevocations::from_bytes(list.to_bytes()),
        Ok(list.clone())
    );
    assert_eq!(
        trust
            .check(Some(&list.list), &digest, Some(&file))
            .map_err(|r| r.name()),
        Err("package-revoked")
    );

    let unsigned = UnsignedCredential::from_bytes(&bytes(&v["credential"]["unsigned"])).unwrap();
    assert_eq!(
        hex(unsigned.message()),
        v["signings"]["credential"]["message"].as_str().unwrap()
    );
    let checker = Checker::new(
        TrustSet::from_roots([TrustRoot::from(&generated.record)]).at_epoch(4),
        Policy::default(),
    );
    let verified = checker.verify(&bytes(&v["credential"]["bytes"])).unwrap();
    assert_eq!(verified.issuer(), generated.record.key());
    let signature: [u8; 64] = bytes(&v["signings"]["credential"]["signature"])
        .try_into()
        .unwrap();
    assert_eq!(
        unsigned.complete(&signature).unwrap().to_bytes(),
        bytes(&v["credential"]["bytes"])
    );
}
