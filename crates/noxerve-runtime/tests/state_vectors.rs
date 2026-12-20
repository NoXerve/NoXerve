//! Checks `hello` frames, `map` entries and digests, `register` and `epoch`
//! frames, hold frames, between workers and lent to local clients, the
//! frames of effect records' waits and `invoke` frames,
//! against `spec/vectors/state.json` (see `spec/vectors/README.md`).
//!
//! `cargo test -p noxerve-runtime --test state_vectors -- --ignored generate_vectors`
//! writes the file again from the current code.

use std::collections::BTreeMap;
use std::path::PathBuf;

use ed25519_dalek::SigningKey;
use noxerve_runtime::Value;
use noxerve_runtime::replication::Stamp;
use noxerve_runtime::replication::hold::{
    self as machine, Ballot, Holder, Instance, MoveOf, MoveSeal, RoundId, SealedState, SignedReply,
    SignedVote, Signer, Tenure,
};
use noxerve_runtime::replication::map::{Delta, Entry, Map, Tag};
use noxerve_runtime::wire::{
    self, EffectClaim, EffectDone, EffectWait, EpochAnswer, EpochClaim, EpochReply, EpochRequest,
    EpochValue, Frame, Hello, HoldBallot, HoldCertificate, HoldFrame, HoldHolder, HoldKey,
    HoldMessage, HoldMoveCertificate, HoldMoveReply, HoldMoveRequest, HoldMoveSeal, HoldPeer,
    HoldProof, HoldRecovery, HoldRecoveryAnswer, HoldRefusal, HoldReply, HoldRequest, HoldRound,
    HoldSeal, HoldTenure, HoldToken, HoldVote, Invoke, LocalHold, LocalHoldAnswer, LocalHoldOp,
    LocalHoldReply, MapEntry, Recovered, RegisterAnswer, RegisterId, RegisterRecord, RegisterReply,
    RegisterRequest, RegisterSeal, RegisterTag, Root, StateFrame, StateMessage, Target,
};
use serde_json::{Value as Json, json};

#[path = "state_vectors/pins.rs"]
mod pins;
#[path = "state_vectors/registers.rs"]
mod registers;
#[path = "state_vectors/signed.rs"]
mod signed;

use signed::*;

fn vectors_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../spec/vectors/state.json")
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
        .collect()
}

fn state(name: &str, message: StateMessage) -> Frame {
    Frame::State(StateFrame {
        name: name.to_string(),
        message,
    })
}

/// A tag of writer `writer` (incarnation 7, op 3).
fn tag(epoch: u64, sequence: u64, writer: u64) -> RegisterTag {
    RegisterTag {
        epoch,
        sequence,
        writer,
        incarnation: 7,
        op: 3,
    }
}

const ID: RegisterId = RegisterId {
    incarnation: 7,
    op: 3,
    attempt: 1,
};

fn hold(message: HoldMessage) -> Frame {
    Frame::Hold(HoldFrame {
        name: "leader".to_string(),
        key: None,
        message,
    })
}

/// A grant's token: an epoch, and sequence 0.
const fn grant(epoch: u64) -> HoldToken {
    HoldToken { epoch, sequence: 0 }
}

fn epoch(number: u64, maker: u64, incarnation: u64) -> EpochValue {
    EpochValue {
        number,
        maker,
        incarnation,
        op: 9,
    }
}

/// The map entries of the vectors: two values and a tombstone.
fn entries() -> Vec<MapEntry> {
    vec![
        MapEntry {
            key: b"a".to_vec(),
            counter: 1,
            writer: 10,
            incarnation: 2,
            value: Some(vec![0x61]),
        },
        MapEntry {
            key: b"room/7".to_vec(),
            counter: 5,
            writer: 0x6c31041268f47160,
            incarnation: 18_446_744_073_709_551_615,
            value: Some(b"seven".to_vec()),
        },
        MapEntry {
            key: b"gone".to_vec(),
            counter: 9,
            writer: 10,
            incarnation: 3,
            value: None,
        },
    ]
}

fn frames() -> Vec<(&'static str, Frame)> {
    let mut frames = vec![
        (
            "a worker's hello with its incarnation",
            Frame::Hello(Hello {
                version: wire::VERSION,
                service: Some("org.noxerve.example.hello".into()),
                digest: Some("ab".repeat(32)),
                listen: Some("quic://127.0.0.1:4000".into()),
                incarnation: Some(42),
                credential: Vec::new(),
                detail: BTreeMap::new(),
            }),
        ),
        (
            "map-delta with Lamport tags and a tombstone",
            state("visitors", StateMessage::MapDelta(entries())),
        ),
        (
            "map-hand-over from a worker that leaves",
            state("visitors", StateMessage::MapHandOver { id: 3 }),
        ),
        (
            "map-held with the digest of an empty copy",
            state(
                "visitors",
                StateMessage::MapHeld {
                    id: 3,
                    digest: vec![0; 1024],
                },
            ),
        ),
        (
            "map-leaving from a worker that leaves too",
            state("visitors", StateMessage::MapLeaving { id: 3 }),
        ),
    ];
    frames.extend(registers::frames());
    frames.extend([
        (
            "hold pre-vote",
            ask(HoldRequest::PreVote {
                round: ROUND,
                version: 2,
            }),
        ),
        (
            "hold grant under the next epoch",
            ask(HoldRequest::Grant {
                round: ROUND,
                token: grant(5),
                version: 2,
            }),
        ),
        (
            "hold confirm",
            ask(HoldRequest::Confirm {
                round: ROUND,
                token: grant(5),
                version: 2,
                certificate: None,
            }),
        ),
        (
            "hold confirm showing the certificate, to a voter that asked for it",
            ask(HoldRequest::Confirm {
                round: ROUND,
                token: grant(5),
                version: 2,
                certificate: Some(certificate()),
            }),
        ),
        (
            "hold reply confirmed: yes without a vote, signed by voter 2",
            hold(HoldMessage::Reply {
                reply: HoldReply::Confirmed {
                    round: ROUND,
                    token: grant(5),
                    holder: HOLDER,
                },
                seal: signed(
                    2,
                    machine::HoldReply::Confirmed {
                        round: machine_round(),
                        token: Stamp {
                            epoch: 5,
                            sequence: 0,
                        },
                        holder: holder(),
                    },
                ),
                recovered: Vec::new(),
            }),
        ),
        (
            "hold reply refused: the voter asks for the certificate",
            hold(HoldMessage::Reply {
                reply: HoldReply::Refused {
                    round: ROUND,
                    refusal: HoldRefusal::Unproven,
                    highest: grant(5),
                },
                seal: signed(
                    2,
                    machine::HoldReply::Refused {
                        round: machine_round(),
                        refusal: machine::Refusal::Unproven,
                        highest: Stamp {
                            epoch: 5,
                            sequence: 0,
                        },
                    },
                ),
                recovered: Vec::new(),
            }),
        ),
        (
            "hold release handing over to a successor",
            ask(HoldRequest::Release {
                round: ROUND,
                token: grant(5),
                successor: Some(HoldHolder {
                    worker: 20,
                    incarnation: 3,
                }),
                version: 6,
            }),
        ),
        (
            "hold reply granted, signed by voter 1",
            hold(HoldMessage::Reply {
                reply: HoldReply::Granted {
                    round: ROUND,
                    token: grant(5),
                    holder: HOLDER,
                },
                seal: vote(1, 5, holder()).seal,
                recovered: Vec::new(),
            }),
        ),
        (
            "hold reply refused: recovering",
            hold(HoldMessage::Reply {
                reply: HoldReply::Refused {
                    round: ROUND,
                    refusal: HoldRefusal::Recovering,
                    highest: HoldToken::default(),
                },
                seal: signed(
                    1,
                    machine::HoldReply::Refused {
                        round: machine_round(),
                        refusal: machine::Refusal::Recovering,
                        highest: Stamp::default(),
                    },
                ),
                recovered: Vec::new(),
            }),
        ),
        (
            "hold reply refused: held by a holder whose lifetime is not over",
            hold(HoldMessage::Reply {
                reply: HoldReply::Refused {
                    round: ROUND,
                    refusal: HoldRefusal::Held { holder: 30 },
                    highest: grant(5),
                },
                seal: signed(
                    2,
                    machine::HoldReply::Refused {
                        round: machine_round(),
                        refusal: machine::Refusal::Held { holder: 30 },
                        highest: Stamp {
                            epoch: 5,
                            sequence: 0,
                        },
                    },
                ),
                recovered: Vec::new(),
            }),
        ),
        (
            "hold reply refused: superseded",
            hold(HoldMessage::Reply {
                reply: HoldReply::Refused {
                    round: ROUND,
                    refusal: HoldRefusal::Superseded,
                    highest: grant(6),
                },
                seal: signed(
                    3,
                    machine::HoldReply::Refused {
                        round: machine_round(),
                        refusal: machine::Refusal::Superseded,
                        highest: Stamp {
                            epoch: 6,
                            sequence: 0,
                        },
                    },
                ),
                recovered: Vec::new(),
            }),
        ),
        (
            "hold reply refused: the voter set is moving",
            hold(HoldMessage::Reply {
                reply: HoldReply::Refused {
                    round: ROUND,
                    refusal: HoldRefusal::Moving,
                    highest: grant(5),
                },
                seal: signed(
                    1,
                    machine::HoldReply::Refused {
                        round: machine_round(),
                        refusal: machine::Refusal::Moving,
                        highest: Stamp {
                            epoch: 5,
                            sequence: 0,
                        },
                    },
                ),
                recovered: Vec::new(),
            }),
        ),
        (
            "hold move look: whether a voter of the new set can vote",
            hold(HoldMessage::Move(HoldMoveRequest::Look { from: vec![10] })),
        ),
        (
            "hold move-reply ready",
            hold(HoldMessage::MoveReply {
                reply: HoldMoveReply::Ready,
                recovered: Vec::new(),
            }),
        ),
        (
            "hold move freeze",
            hold(HoldMessage::Move(HoldMoveRequest::Freeze {
                ballot: BALLOT,
                from: vec![10],
            })),
        ),
        (
            "hold move-reply promised",
            hold(HoldMessage::MoveReply {
                reply: HoldMoveReply::Promised {
                    ballot: BALLOT,
                    sealed: None,
                    moves: Vec::new(),
                },
                recovered: Vec::new(),
            }),
        ),
        (
            "hold move seal",
            hold(HoldMessage::Move(HoldMoveRequest::Seal {
                ballot: BALLOT,
                from: vec![10],
                to: vec![10, 20, 30],
            })),
        ),
        (
            "hold move-reply sealed",
            hold(HoldMessage::MoveReply {
                reply: HoldMoveReply::Sealed {
                    ballot: BALLOT,
                    seal: move_seal(1, false, &[]),
                },
                recovered: Vec::new(),
            }),
        ),
        (
            "hold move-reply sealed: released, with an epoch that may be held",
            hold(HoldMessage::MoveReply {
                reply: HoldMoveReply::Sealed {
                    ballot: BALLOT,
                    seal: move_seal(1, true, &[OPEN]),
                },
                recovered: Vec::new(),
            }),
        ),
        (
            "hold move install without moves: which do you know?",
            hold(HoldMessage::Move(HoldMoveRequest::Install {
                chain: Vec::new(),
            })),
        ),
        (
            "hold move install",
            hold(HoldMessage::Move(HoldMoveRequest::Install {
                chain: vec![hold_move()],
            })),
        ),
        (
            "hold move-reply installed",
            hold(HoldMessage::MoveReply {
                reply: HoldMoveReply::Installed,
                recovered: Vec::new(),
            }),
        ),
        (
            "hold move-reply refused: a larger ballot",
            hold(HoldMessage::MoveReply {
                reply: HoldMoveReply::Refused {
                    promised: HoldBallot {
                        round: 2,
                        mover: 20,
                    },
                },
                recovered: Vec::new(),
            }),
        ),
        (
            "hold move-reply installed, naming a recovery",
            hold(HoldMessage::MoveReply {
                reply: HoldMoveReply::Installed,
                recovered: vec![HoldRecovery {
                    worker: 20,
                    incarnation: 3,
                }],
            }),
        ),
        (
            "hold recover: a voter that lost its state reads another",
            hold(HoldMessage::Recover {
                voters: vec![10, 20, 30],
            }),
        ),
        (
            "hold recovery: the answer, once the recovery is recorded",
            hold(HoldMessage::Recovery(HoldRecoveryAnswer {
                asked: vec![10, 20, 30],
                lost: false,
                highest: grant(5),
                holder: Some(HOLDER),
                released: false,
                open: vec![OPEN],
                version: 2,
                moving: None,
                voters: vec![10, 20, 30],
                awaits: Vec::new(),
                recovered: vec![HoldRecovery {
                    worker: 20,
                    incarnation: 3,
                }],
            })),
        ),
        (
            "hold recovery from a voter that awaits the moves to its set",
            hold(HoldMessage::Recovery(HoldRecoveryAnswer {
                asked: vec![10, 20, 30],
                lost: false,
                highest: HoldToken::default(),
                holder: None,
                released: false,
                open: Vec::new(),
                version: 0,
                moving: None,
                voters: vec![10, 20, 30],
                awaits: vec![10],
                recovered: Vec::new(),
            })),
        ),
        (
            "hold recovery: a voter that recovers itself",
            hold(HoldMessage::Recovery(HoldRecoveryAnswer {
                asked: vec![10, 20, 30],
                lost: true,
                highest: grant(0),
                holder: None,
                released: false,
                open: vec![],
                version: 0,
                moving: None,
                voters: vec![],
                awaits: vec![],
                recovered: vec![],
            })),
        ),
        (
            "hold moved: the moves from the set the request named",
            hold(HoldMessage::Moved(vec![hold_move()])),
        ),
        (
            "holder of the hold after a move, with the moves",
            hold(HoldMessage::Holder {
                token: grant(5),
                holding: true,
                certificate: Some(HoldCertificate {
                    moves: vec![hold_move()],
                    ..certificate()
                }),
            }),
        ),
        (
            "holder of the hold with its epoch and certificate",
            hold(HoldMessage::Holder {
                token: grant(5),
                holding: true,
                certificate: Some(certificate()),
            }),
        ),
        (
            "hold peer back",
            hold(HoldMessage::Peer {
                voters: vec![10, 20, 30],
                from: Vec::new(),
                message: HoldPeer::Back {
                    rank: 1,
                    version: 2,
                    incarnation: 4,
                    token: grant(5),
                    claims: false,
                },
            }),
        ),
        (
            "hold peer back that claims the hold",
            hold(HoldMessage::Peer {
                voters: vec![10, 20, 30],
                from: Vec::new(),
                message: HoldPeer::Back {
                    rank: 1,
                    version: 2,
                    incarnation: 4,
                    token: grant(5),
                    claims: true,
                },
            }),
        ),
        (
            "hold peer take-over with the certificate",
            hold(HoldMessage::Peer {
                voters: vec![10, 20, 30],
                from: Vec::new(),
                message: HoldPeer::TakeOver {
                    token: grant(5),
                    certificate: Some(certificate()),
                    version: 6,
                    back: false,
                },
            }),
        ),
        (
            "hold peer back, naming a set that a move made",
            hold(HoldMessage::Peer {
                voters: vec![10, 20, 30],
                from: vec![10],
                message: HoldPeer::Back {
                    rank: 1,
                    version: 2,
                    incarnation: 4,
                    token: grant(5),
                    claims: false,
                },
            }),
        ),
        (
            "hold peer take-over that answers a back, without a certificate",
            hold(HoldMessage::Peer {
                voters: vec![10, 20, 30],
                from: Vec::new(),
                message: HoldPeer::TakeOver {
                    token: grant(5),
                    certificate: None,
                    version: 6,
                    back: true,
                },
            }),
        ),
        (
            "hold proof: voter 2 voted for two holders in epoch 5",
            hold(HoldMessage::Proof(HoldProof {
                first: vote(2, 5, holder()),
                second: vote(
                    2,
                    5,
                    Holder {
                        worker: 30,
                        incarnation: 1,
                    },
                ),
            })),
        ),
        (
            "local-hold confirm",
            Frame::LocalHold(LocalHold {
                id: 4,
                name: "leader".to_string(),
                op: LocalHoldOp::Confirm,
            }),
        ),
        (
            "local-hold-reply held",
            Frame::LocalHoldReply(LocalHoldReply {
                id: 4,
                result: Ok(LocalHoldAnswer::Held {
                    token: grant(5),
                    certificate: certificate(),
                }),
            }),
        ),
        (
            "local-hold voters",
            Frame::LocalHold(LocalHold {
                id: 5,
                name: "leader".to_string(),
                op: LocalHoldOp::Voters,
            }),
        ),
        (
            "local-hold-reply voters",
            Frame::LocalHoldReply(LocalHoldReply {
                id: 5,
                result: Ok(LocalHoldAnswer::Voters {
                    instance: instance().as_bytes().to_vec(),
                    keys: [1, 2, 3].map(|i| HoldKey(voter(i).key().to_vec())).to_vec(),
                }),
            }),
        ),
        (
            "effect-wait for a claim with 64-bit worker and incarnation",
            Frame::EffectWait(EffectWait {
                key: (0..32).collect(),
                claim: EffectClaim {
                    worker: 0xfedc_ba98_7654_3210,
                    incarnation: 0x8000_0000_0000_0001,
                    run: 7,
                },
            }),
        ),
        (
            "effect-done for the same claim",
            Frame::EffectDone(EffectDone {
                key: (0..32).collect(),
                claim: EffectClaim {
                    worker: 0xfedc_ba98_7654_3210,
                    incarnation: 0x8000_0000_0000_0001,
                    run: 7,
                },
            }),
        ),
        (
            "invoke between two workers of a group, by the callable's local id",
            Frame::Invoke(Invoke {
                id: 7,
                target: Target::Named(3),
                args: Value::Text("hello".to_string()),
                callables: vec![],
                deadline_ms: 5000,
                request: Some((0..16).collect()),
                root: Some(Root {
                    worker: 0xfedc_ba98_7654_3210,
                    incarnation: 0x8000_0000_0000_0001,
                    number: 12,
                }),
                mark: Some(9),
            }),
        ),
        (
            "invoke from a client, by the export id",
            Frame::Invoke(Invoke {
                id: 7,
                target: Target::Export(3),
                args: Value::Text("hello".to_string()),
                callables: vec![],
                deadline_ms: 5000,
                request: None,
                root: None,
                mark: None,
            }),
        ),
    ]);
    frames.extend(pins::frames());
    frames
}

/// The digest buckets of a map holding `entries()` that are not zero.
fn digest() -> Vec<Json> {
    let mut delta = Delta::default();
    for e in entries() {
        delta.insert(
            e.key,
            Entry {
                tag: Tag {
                    counter: e.counter,
                    writer: e.writer,
                    incarnation: e.incarnation,
                },
                value: e.value,
            },
        );
    }
    let mut map = Map::new();
    map.merge(&delta);
    map.digest()
        .buckets()
        .iter()
        .enumerate()
        .filter(|(_, b)| **b != 0)
        .map(|(i, b)| json!([i, format!("{b:032x}")]))
        .collect()
}

fn generated() -> Json {
    json!({
        "about": "Frames between workers, and hold and `invoke` frames between a worker and a local client (docs/protocol.md, sections 2.5, 7.5, 9.1, 9.4, 9.5, 9.5.1 and 9.11). `frames`: frames and their encoding, as sent on a link. `map`: the entries of the `map-delta` frame and the digest of a map that holds them, as the non-zero buckets [index, 128-bit value in hex]. Entry tags are (counter, writer, incarnation); worker ids and incarnations use the full 64-bit range.",
        "frames": frames()
            .into_iter()
            .map(|(name, f)| json!({ "name": name, "cbor": hex(&wire::encode(&f).unwrap()) }))
            .collect::<Vec<_>>(),
        "map": {
            "entries": entries().iter().map(|e| json!({
                "key": hex(&e.key),
                "counter": e.counter,
                "writer": e.writer,
                "incarnation": e.incarnation,
                "value": e.value.as_deref().map(hex),
            })).collect::<Vec<_>>(),
            "digest": digest(),
        },
    })
}

#[test]
fn vectors_match() {
    let text = std::fs::read_to_string(vectors_path()).expect("spec/vectors/state.json");
    let file: Json = serde_json::from_str(&text).unwrap();
    assert_eq!(file, generated(), "regenerate spec/vectors/state.json");
    for case in file["frames"].as_array().unwrap() {
        let bytes = unhex(case["cbor"].as_str().unwrap());
        let frame = wire::decode(&bytes).unwrap();
        assert_eq!(wire::encode(&frame).unwrap().as_ref(), bytes.as_slice());
    }
}

#[test]
#[ignore = "generates spec/vectors/state.json"]
fn generate_vectors() {
    let text = serde_json::to_string_pretty(&generated()).unwrap() + "\n";
    std::fs::write(vectors_path(), text).unwrap();
}
