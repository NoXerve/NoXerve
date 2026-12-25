//! Checks the signed statements of a hold, its certificates, proofs and a
//! sink's fence (`noxerve-replication`) against `spec/vectors/hold.json`
//! (see `docs/protocol.md`, section 7.5). Regenerate with:
//!
//! ```sh
//! cargo test -p noxerve-replication --test hold_vectors -- --ignored generate_vectors
//! ```

use std::path::PathBuf;

use ed25519_dalek::SigningKey;
use noxerve_replication::Stamp;
use noxerve_replication::hold::{
    Certificate, CertificateError, Fence, FenceRefusal, HoldReply, Holder, Instance, Proof,
    Refusal, RoundId, Scheme, SignedReply, SignedVote, Signer, VoteSeal, VoterSet, answer_message,
    vote_message, worker_of_key,
};
use serde_json::{Value as Json, json};

fn vectors_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../spec/vectors/hold.json")
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The fixed seed of voter `i`: 32 bytes of `i`.
fn seed(i: u8) -> [u8; 32] {
    [i; 32]
}

fn key(i: u8) -> SigningKey {
    SigningKey::from_bytes(&seed(i))
}

fn instance() -> Instance {
    Instance::new("org.example.jobs", "scheduler", "group", None)
}

fn token(epoch: u64) -> Stamp {
    Stamp { epoch, sequence: 0 }
}

fn holder(worker: u64, incarnation: u64) -> Holder {
    Holder {
        worker,
        incarnation,
    }
}

fn token_json(t: Stamp) -> Json {
    json!({ "epoch": t.epoch, "sequence": t.sequence })
}

fn holder_json(h: Holder) -> Json {
    json!({ "worker": h.worker, "incarnation": h.incarnation })
}

fn seal_json(s: &VoteSeal) -> Json {
    json!({ "key": hex(&s.key), "trust": s.trust, "signature": hex(&s.signature) })
}

fn certificate_json(c: &Certificate) -> Json {
    json!({
        "token": token_json(c.token),
        "holder": holder_json(c.holder),
        "votes": c.votes.iter().map(seal_json).collect::<Vec<_>>(),
    })
}

fn vote_json(v: &SignedVote) -> Json {
    json!({
        "token": token_json(v.token),
        "holder": holder_json(v.holder),
        "seal": seal_json(&v.seal),
    })
}

fn certificate(epoch: u64, to: Holder, voters: &[u8]) -> Certificate {
    Certificate::from_votes(
        token(epoch),
        to,
        voters
            .iter()
            .map(|&i| SignedVote::sign(&instance(), 0, token(epoch), to, &key(i))),
    )
}

/// The pinned voters: keys 1, 2 and 3.
fn voters() -> VoterSet {
    VoterSet::new(instance(), [1, 2, 3].map(|i| key(i).key()))
}

fn result_json(r: Result<(), CertificateError>) -> Json {
    match r {
        Ok(()) => json!("ok"),
        Err(CertificateError::NotAVoter) => json!("not-a-voter"),
        Err(CertificateError::Repeated) => json!("repeated"),
        Err(CertificateError::BadSignature) => json!("bad-signature"),
        Err(CertificateError::TooFew { .. }) => json!("too-few"),
        Err(CertificateError::OtherEpoch) => json!("other-epoch"),
    }
}

/// Certificates a sink checks against `voters()`, each with a name.
fn certificates() -> Vec<(&'static str, Certificate)> {
    let a = holder(0x7d3a_0000_0000_0001, 1);
    let mut repeated = certificate(4, a, &[1]);
    repeated.votes.push(repeated.votes[0]);
    let mut forged = certificate(4, a, &[1, 2]);
    forged.votes[1].signature[0] ^= 1;
    let mut other_holder = certificate(4, a, &[1, 2]);
    other_holder.holder = holder(0x7d3a_0000_0000_0002, 1);
    let other_instance = Certificate::from_votes(
        token(4),
        a,
        [1, 2].map(|i| {
            SignedVote::sign(
                &Instance::new("org.example.jobs", "scheduler", "machine/a", None),
                0,
                token(4),
                a,
                &key(i),
            )
        }),
    );
    vec![
        (
            "a quorum of two of three voters",
            certificate(4, a, &[1, 2]),
        ),
        ("all three voters", certificate(4, a, &[1, 2, 3])),
        ("one vote: too few", certificate(4, a, &[1])),
        (
            "a vote by a key that is not a voter's",
            certificate(4, a, &[1, 9]),
        ),
        ("one voter's vote twice", repeated),
        ("a signature changed in one bit", forged),
        ("votes for another holder", other_holder),
        ("votes about another instance", other_instance),
    ]
}

/// The statements: votes and other answers, with the bytes signed.
fn statements() -> Json {
    let a = holder(0x7d3a_0000_0000_0001, 1);
    let votes: Vec<Json> = [1u8, 2, 3]
        .iter()
        .map(|&i| {
            let v = SignedVote::sign(&instance(), 0, token(4), a, &key(i));
            json!({
                "voter": i,
                "token": token_json(v.token),
                "holder": holder_json(v.holder),
                "trust": 0,
                "message": hex(&vote_message(&instance(), 0, v.token, v.holder)),
                "signature": hex(&v.seal.signature),
            })
        })
        .collect();
    let round = RoundId {
        incarnation: 7,
        seq: 3,
    };
    let to = a.worker;
    let answers: Vec<Json> = [
        (
            "pre-vote, would grant",
            HoldReply::PreVote {
                round,
                refusal: None,
                highest: token(3),
            },
        ),
        (
            "pre-vote, held",
            HoldReply::PreVote {
                round,
                refusal: Some(Refusal::Held { holder: 20 }),
                highest: token(3),
            },
        ),
        ("released", HoldReply::Released { round }),
        (
            "refused, behind",
            HoldReply::Refused {
                round,
                refusal: Refusal::Behind { version: 9 },
                highest: token(3),
            },
        ),
        (
            "refused, superseded",
            HoldReply::Refused {
                round,
                refusal: Refusal::Superseded,
                highest: token(5),
            },
        ),
        (
            "refused, no path from the successor of a handover",
            HoldReply::Refused {
                round,
                refusal: Refusal::NoPath,
                highest: token(5),
            },
        ),
        (
            "refused, a better-ranked member named",
            HoldReply::Refused {
                round,
                refusal: Refusal::Named { holder: 20 },
                highest: token(5),
            },
        ),
        (
            "pre-vote, the candidate's lifetime taken for dead",
            HoldReply::PreVote {
                round,
                refusal: Some(Refusal::Dead),
                highest: token(3),
            },
        ),
        (
            "refused, the candidate's lifetime taken for dead",
            HoldReply::Refused {
                round,
                refusal: Refusal::Dead,
                highest: token(5),
            },
        ),
    ]
    .into_iter()
    .map(|(name, reply)| {
        let signed = SignedReply::sign(reply, to, &instance(), 0, &key(1));
        json!({
            "name": name,
            "voter": 1,
            "to": to,
            "trust": 0,
            "message": hex(&answer_message(&instance(), 0, to, &reply).unwrap()),
            "signature": hex(&signed.signature),
        })
    })
    .collect();
    json!({ "votes": votes, "answers": answers })
}

fn proofs() -> Json {
    let a = certificate(4, holder(0x7d3a_0000_0000_0001, 1), &[1, 2]);
    let b = certificate(4, holder(0x7d3a_0000_0000_0002, 1), &[2, 3]);
    let proof = &Proof::between(&instance(), &a, &b)[0];
    let mut forged = proof.clone();
    forged.second.holder = proof.first.holder;
    json!([
        {
            "name": "voter 2 voted for two holders in epoch 4",
            "first": vote_json(&proof.first),
            "second": vote_json(&proof.second),
            "valid": proof.verify(Scheme::ED25519),
            "liar": hex(&proof.liar()),
        },
        {
            "name": "two votes for one holder prove nothing",
            "first": vote_json(&forged.first),
            "second": vote_json(&forged.second),
            "valid": forged.verify(Scheme::ED25519),
            "liar": null,
        },
    ])
}

/// A sink's fence over `voters()`: raises and effects in order, with the
/// certificate each one comes with (an index into `certificates`, or a
/// certificate of its own) and the fence's answer.
fn fence() -> Json {
    let a = holder(0x7d3a_0000_0000_0001, 1);
    let b = holder(0x7d3a_0000_0000_0002, 1);
    let steps: Vec<(&str, Option<&str>, Stamp, Certificate)> = vec![
        (
            "raise",
            None,
            token(9),
            certificate(9, holder(66, 1), &[9, 8]),
        ),
        ("raise", None, token(4), certificate(4, a, &[1, 2])),
        ("accept", Some("x"), token(4), certificate(4, a, &[1, 2])),
        ("accept", Some("x"), token(4), certificate(4, a, &[1, 2])),
        ("accept", Some("y"), token(5), certificate(4, a, &[1, 2])),
        ("accept", Some("y"), token(4), certificate(4, b, &[2, 3])),
        ("accept", Some("z"), token(5), certificate(5, b, &[1, 3])),
        ("accept", Some("w"), token(4), certificate(4, a, &[1, 2])),
    ];
    let mut fence: Fence<String> = Fence::new(voters());
    let out: Vec<Json> = steps
        .into_iter()
        .map(|(op, id, epoch, c)| {
            let r = match id {
                None => fence.raise(epoch, &c),
                Some(id) => fence.accept(epoch, &c, id.to_string()),
            };
            let result = match r {
                Ok(()) => json!("ok"),
                Err(FenceRefusal::Stale { newest }) => json!({ "stale": token_json(newest) }),
                Err(FenceRefusal::Duplicate) => json!("duplicate"),
                Err(FenceRefusal::Uncertified(e)) => json!({ "uncertified": result_json(Err(e)) }),
                Err(FenceRefusal::Equivocation(proofs)) => json!({
                    "equivocation": proofs.iter().map(|p| hex(&p.liar())).collect::<Vec<_>>()
                }),
            };
            json!({
                "op": op,
                "id": id,
                "epoch": token_json(epoch),
                "certificate": certificate_json(&c),
                "result": result,
            })
        })
        .collect();
    json!(out)
}

fn generated() -> Json {
    let voters_json: Vec<Json> = (1u8..=3)
        .chain([8, 9])
        .map(|i| {
            let k = key(i).key();
            json!({ "seed": hex(&seed(i)), "key": hex(&k), "worker": worker_of_key(&k) })
        })
        .collect();
    let instances = [
        ("org.example.jobs", "scheduler", "group", None),
        ("org.example.jobs", "scheduler", "machine/a", None),
        ("org.example.jobs", "orders", "group", Some(&b"order-7"[..])),
    ]
    .map(|(service, name, scope, k)| {
        json!({
            "service": service,
            "name": name,
            "scope": scope,
            "key": k.map(hex),
            "bytes": hex(Instance::new(service, name, scope, k).as_bytes()),
        })
    });
    let pinned = voters();
    json!({
        "about": "Signed statements of a hold, certificates, proofs and a sink's fence (docs/protocol.md, section 7.5). `keys`: Ed25519 keys from fixed seeds, with the worker id each names (section 2.4); voters 1 to 3 are the hold's, 8 and 9 are not. `instances`: the bytes that name a hold's instance in every statement. `statements`: votes and other answers of a voter, with the bytes signed and the signature; every vote and answer here is by the instance `org.example.jobs`/`scheduler`/`group` and trust epoch 0. `certificates`: certificates of that instance, each with its result when checked against the voters 1 to 3 (quorum 2): `ok`, `not-a-voter`, `repeated`, `bad-signature` or `too-few`. `proofs`: pairs of votes, whether each proves its key lied, and the key. `fence`: raises and effects on a sink's fence that pinned the voters 1 to 3, in order, each with its epoch, its certificate and the fence's answer.",
        "keys": voters_json,
        "instances": instances,
        "voters": {
            "instance": hex(pinned.instance().as_bytes()),
            "keys": pinned.keys().iter().map(|k| hex(k)).collect::<Vec<_>>(),
            "quorum": pinned.quorum(),
        },
        "statements": statements(),
        "certificates": certificates().into_iter().map(|(name, c)| json!({
            "name": name,
            "certificate": certificate_json(&c),
            "result": result_json(c.verify(&pinned, Scheme::ED25519)),
        })).collect::<Vec<_>>(),
        "proofs": proofs(),
        "fence": fence(),
    })
}

#[test]
fn the_vectors_match_the_code() {
    let text = std::fs::read_to_string(vectors_path()).expect("spec/vectors/hold.json");
    let vectors: Json = serde_json::from_str(&text).expect("valid JSON");
    assert_eq!(
        vectors,
        generated(),
        "spec/vectors/hold.json is out of date"
    );
    // Every vote and answer verifies under its voter's key alone.
    for v in vectors["statements"]["votes"]
        .as_array()
        .unwrap()
        .iter()
        .chain(vectors["statements"]["answers"].as_array().unwrap())
    {
        let i = v["voter"].as_u64().unwrap() as u8;
        let unhex = |s: &str| -> Vec<u8> {
            (0..s.len())
                .step_by(2)
                .map(|j| u8::from_str_radix(&s[j..j + 2], 16).unwrap())
                .collect()
        };
        let message = unhex(v["message"].as_str().unwrap());
        let signature: [u8; 64] = unhex(v["signature"].as_str().unwrap()).try_into().unwrap();
        assert!(Scheme::ED25519.verify(&key(i).key(), &message, &signature));
    }
    // A valid certificate and an invalid one, as the file says.
    let results: Vec<&str> = vectors["certificates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["result"].as_str().unwrap())
        .collect();
    assert!(results.contains(&"ok") && results.contains(&"bad-signature"));
}

#[test]
#[ignore = "writes spec/vectors/hold.json"]
fn generate_vectors() {
    let text = serde_json::to_string_pretty(&generated()).unwrap() + "\n";
    std::fs::write(vectors_path(), text).expect("write spec/vectors/hold.json");
}
