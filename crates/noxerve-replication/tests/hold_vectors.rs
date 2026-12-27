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
    Ballot, Certificate, CertificateError, Faults, Fence, FenceRefusal, HoldReply, Holder,
    Instance, MoveCertificate, MoveOf, MoveSeal, Proof, Refusal, RoundId, Scheme, SealedState,
    SignedReply, SignedVote, Signer, Tenure, VoteSeal, VoterSet, answer_message, move_message,
    vote_message, worker_of_key,
};
use serde_json::{Value as Json, json};

fn vectors_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../spec/vectors/hold.json")
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The incarnation the voters of these vectors vote in.
const VOTER_LIFE: u64 = 1;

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
    json!({
        "key": hex(&s.key),
        "trust": s.trust,
        "incarnation": s.incarnation,
        "signature": hex(&s.signature),
    })
}

fn certificate_json(c: &Certificate) -> Json {
    let mut out = json!({
        "token": token_json(c.token),
        "holder": holder_json(c.holder),
        "votes": c.votes.iter().map(seal_json).collect::<Vec<_>>(),
    });
    if !c.moves.is_empty() {
        out["moves"] = c.moves.iter().map(move_json).collect();
    }
    out
}

fn move_json(m: &MoveCertificate) -> Json {
    let seals = m.seals.iter().map(|s| {
        let open = s.state.open.iter();
        let open =
            open.map(|t| json!({ "token": token_json(t.token), "holder": holder_json(t.holder) }));
        json!({
            "key": hex(&s.key),
            "trust": s.trust,
            "highest": token_json(s.state.highest),
            "holder": s.state.holder.map(holder_json),
            "released": s.state.released,
            "open": open.collect::<Vec<_>>(),
            "signature": hex(&s.signature),
        })
    });
    json!({
        "ballot": { "round": m.ballot.round, "mover": m.ballot.mover },
        "from": m.from,
        "to": m.to,
        "seals": seals.collect::<Vec<_>>(),
    })
}

/// The workers whose keys are `keys`, in ascending order.
fn workers(keys: &[u8]) -> Vec<u64> {
    let mut out: Vec<u64> = keys.iter().map(|&i| worker_of_key(&key(i).key())).collect();
    out.sort_unstable();
    out
}

/// The move of the hold from the workers of `from` to those of `to`, sealed
/// by `seals`: voters, each with what it says of its epochs.
fn moved(from: &[u8], to: &[u8], seals: &[(u8, SealedState)]) -> MoveCertificate {
    let (from, to) = (workers(from), workers(to));
    let ballot = Ballot {
        round: 2,
        mover: from[0],
    };
    let of = MoveOf {
        instance: &instance(),
        ballot,
        from: &from,
        to: &to,
    };
    let seals = (seals.iter())
        .map(|(i, state)| MoveSeal::sign(of, 0, state.clone(), &key(*i)))
        .collect();
    MoveCertificate {
        ballot,
        from,
        to,
        seals,
    }
}

/// What a voter says that granted epoch `epoch` to `to`.
fn granted(epoch: u64, to: Holder) -> SealedState {
    SealedState {
        highest: token(epoch),
        holder: Some(to),
        ..SealedState::default()
    }
}

/// Moves from the voters 1 to 3 to 1 to 3, 8 and 9, each with a name.
fn moves() -> Vec<(&'static str, MoveCertificate)> {
    let (a, b) = (holder(66, 1), holder(77, 2));
    let (old, new) = ([1, 2, 3], [1, 2, 3, 8, 9]);
    let raced = SealedState {
        highest: token(5),
        released: true,
        open: vec![Tenure {
            token: token(4),
            holder: a,
        }],
        ..SealedState::default()
    };
    let let_go = SealedState {
        released: true,
        ..granted(4, a)
    };
    let mut forged = moved(&old, &new, &[(1, granted(4, a)), (2, granted(4, a))]);
    forged.seals[1].state.highest = token(9);
    vec![
        (
            "two of three voters granted epoch 4",
            moved(&old, &new, &[(1, granted(4, a)), (2, granted(4, a))]),
        ),
        (
            "one voter's epoch was released, another granted none and names one that may be held",
            moved(&old, &new, &[(2, let_go), (3, raced)]),
        ),
        (
            "two voters that granted one epoch each, the later one the floor",
            moved(&old, &new, &[(1, granted(4, a)), (3, granted(5, b))]),
        ),
        (
            "one seal: too few",
            moved(&old, &new, &[(1, granted(4, a))]),
        ),
        (
            "a seal by a worker of the new set alone",
            moved(&old, &new, &[(1, granted(4, a)), (8, granted(4, a))]),
        ),
        ("an epoch that the voter did not sign", forged),
    ]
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
            .map(|&i| SignedVote::sign(&instance(), 0, token(epoch), to, VOTER_LIFE, &key(i))),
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
                VOTER_LIFE,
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
            let v = SignedVote::sign(&instance(), 0, token(4), a, VOTER_LIFE, &key(i));
            let message = vote_message(&instance(), 0, v.token, v.holder, VOTER_LIFE);
            json!({
                "voter": i,
                "token": token_json(v.token),
                "holder": holder_json(v.holder),
                "trust": 0,
                "incarnation": VOTER_LIFE,
                "message": hex(&message),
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
            "confirmed, without a vote",
            HoldReply::Confirmed {
                round,
                token: token(4),
                holder: holder(a.worker, round.incarnation),
            },
        ),
        (
            "refused, the certificate is missing",
            HoldReply::Refused {
                round,
                refusal: Refusal::Unproven,
                highest: token(5),
            },
        ),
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
        let signed = SignedReply::sign(reply, to, &instance(), 0, VOTER_LIFE, &key(1));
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
    // Voter 2 lost its state, and voted again in epoch 4 in its next
    // incarnation: without a certificate that counts its earlier vote, that
    // shows no lie.
    let again = SignedVote::sign(
        &instance(),
        0,
        token(4),
        proof.second.holder,
        VOTER_LIFE + 1,
        &key(2),
    );
    let across = Proof {
        second: again,
        ..proof.clone()
    };
    // With the certificate that counts its earlier vote, they do: a vote in a
    // certificate is one that every recovery sees.
    let certified = Proof {
        certificate: Some(a.clone()),
        ..across.clone()
    };
    // A certificate that counts the later vote instead shows nothing: a
    // voter that recovered may vote again in an epoch whose vote it forgot,
    // and a quorum may take that vote.
    let three = SignedVote::sign(
        &instance(),
        0,
        token(4),
        proof.second.holder,
        VOTER_LIFE,
        &key(3),
    );
    let later = Certificate::from_votes(token(4), proof.second.holder, [again, three]);
    let backwards = Proof {
        first: again,
        second: proof.first,
        certificate: Some(later.clone()),
        ..proof.clone()
    };
    let valid = |c: &Certificate| c.verify(&voters(), Scheme::ED25519).is_ok();
    json!([
        {
            "name": "voter 2 voted for two holders in epoch 4",
            "first": vote_json(&proof.first),
            "second": vote_json(&proof.second),
            "valid": proof.verify(Scheme::ED25519, |_| false),
            "liar": hex(&proof.liar()),
        },
        {
            "name": "two votes for one holder prove nothing",
            "first": vote_json(&forged.first),
            "second": vote_json(&forged.second),
            "valid": forged.verify(Scheme::ED25519, |_| true),
            "liar": null,
        },
        {
            "name": "votes of two incarnations of one voter prove nothing",
            "first": vote_json(&across.first),
            "second": vote_json(&across.second),
            "valid": across.verify(Scheme::ED25519, |_| true),
            "liar": null,
        },
        {
            "name": "a vote counted in a certificate and a vote of a later incarnation prove a lie",
            "first": vote_json(&certified.first),
            "second": vote_json(&certified.second),
            "certificate": certificate_json(&a),
            "valid": certified.verify(Scheme::ED25519, valid),
            "liar": hex(&certified.liar()),
        },
        {
            "name": "a vote of a later incarnation counted in a certificate and an earlier vote prove nothing",
            "first": vote_json(&backwards.first),
            "second": vote_json(&backwards.second),
            "certificate": certificate_json(&later),
            "valid": backwards.verify(Scheme::ED25519, valid),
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
    fence_steps(steps)
}

/// A fence over `voters()`, as [`fence`] has it, while the hold moves to the
/// voters 1 to 3, 8 and 9 after epoch 4.
fn moved_fence() -> Json {
    let (a, b) = (holder(66, 1), holder(77, 2));
    let chain = vec![moves().remove(0).1];
    let with = |c: Certificate, moves: &[MoveCertificate]| Certificate {
        moves: moves.to_vec(),
        ..c
    };
    let elsewhere = vec![moved(
        &[8, 9],
        &[1, 8, 9],
        &[(8, granted(4, a)), (9, granted(4, a))],
    )];
    let new = [1, 8, 9];
    fence_steps(vec![
        ("accept", Some("a"), token(3), certificate(3, a, &[1, 2])),
        // The new set's votes mean nothing without the moves, nor with
        // moves of another set.
        ("accept", Some("b"), token(5), certificate(5, b, &new)),
        (
            "accept",
            Some("b"),
            token(5),
            with(certificate(5, b, &new), &elsewhere),
        ),
        // The moves alone raise no epoch: the holder's certificate of the
        // old set, of the epoch before the move, comes after them.
        (
            "accept",
            Some("c"),
            token(6),
            with(certificate(6, b, &[8, 9]), &chain),
        ),
        ("accept", Some("d"), token(4), certificate(4, a, &[2, 3])),
        // The old set granted nothing above the floor.
        ("accept", Some("e"), token(5), certificate(5, b, &[1, 2])),
        (
            "accept",
            Some("e"),
            token(5),
            with(certificate(5, b, &new), &chain),
        ),
        ("accept", Some("f"), token(4), certificate(4, a, &[1, 2])),
    ])
}

fn fence_steps(steps: Vec<(&str, Option<&str>, Stamp, Certificate)>) -> Json {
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
        "about": "Signed statements of a hold, certificates, proofs and a sink's fence (docs/protocol.md, section 7.5). `keys`: Ed25519 keys from fixed seeds, with the worker id each names (section 2.4); voters 1 to 3 are the hold's, 8 and 9 are not. `instances`: the bytes that name a hold's instance in every statement. `statements`: votes and other answers of a voter, with the bytes signed and the signature; every vote and answer here is by the instance `org.example.jobs`/`scheduler`/`group` and trust epoch 0. `certificates`: certificates of that instance, each with its result when checked against the voters 1 to 3 (quorum 2): `ok`, `not-a-voter`, `repeated`, `bad-signature` or `too-few`. `proofs`: pairs of votes, whether each proves its key lied, and the key. `fence`: raises and effects on a sink's fence that pinned the voters 1 to 3, in order, each with its epoch, its certificate and the fence's answer. `moves`: moves of the hold from the voters 1 to 3 to those and 8 and 9, with the bytes each seal signs, the floor and the result when checked. `moved-fence`: as `fence`, while the first of `moves` is made; `moves` of a certificate are those that come with it, absent if none.",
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
        "moves": moves().into_iter().map(|(name, m)| {
            let of = MoveOf {
                instance: &instance(),
                ballot: m.ballot,
                from: &m.from,
                to: &m.to,
            };
            let messages = m.seals.iter().map(|s| hex(&move_message(of, s.trust, &s.state)));
            json!({
                "name": name,
                "move": move_json(&m),
                "messages": messages.collect::<Vec<_>>(),
                "floor": token_json(m.floor()),
                "result": result_json(m.verify(&instance(), Faults::Crash, Scheme::ED25519)),
            })
        }).collect::<Vec<_>>(),
        "moved-fence": moved_fence(),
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
