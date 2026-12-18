//! Checks `hello` frames, `map` entries and digests, `register` and `epoch`
//! frames, hold frames, between workers and lent to local clients, and
//! the frames of effect records' waits,
//! against `spec/vectors/state.json` (see `spec/vectors/README.md`).
//!
//! `cargo test -p noxerve-runtime --test state_vectors -- --ignored generate_vectors`
//! writes the file again from the current code.

use std::collections::BTreeMap;
use std::path::PathBuf;

use ed25519_dalek::SigningKey;
use noxerve_runtime::replication::Stamp;
use noxerve_runtime::replication::hold::{
    self as machine, Ballot, Holder, Instance, MoveSeal, RoundId, SignedReply, SignedVote, Signer,
};
use noxerve_runtime::replication::map::{Delta, Entry, Map, Tag};
use noxerve_runtime::wire::{
    self, EffectClaim, EffectDone, EffectWait, EpochAnswer, EpochReply, EpochRequest, EpochValue,
    Frame, Hello, HoldBallot, HoldCertificate, HoldFrame, HoldHolder, HoldKey, HoldMessage,
    HoldMoveCertificate, HoldMoveReply, HoldMoveRequest, HoldMoveSeal, HoldPeer, HoldProof,
    HoldRecovery, HoldRecoveryAnswer, HoldRefusal, HoldReply, HoldRequest, HoldRound, HoldSeal,
    HoldToken, HoldVote, LocalHold, LocalHoldAnswer, LocalHoldOp, LocalHoldReply, MapEntry,
    Recovered, RegisterAnswer, RegisterId, RegisterRecord, RegisterReply, RegisterRequest,
    RegisterSeal, RegisterTag, StateFrame, StateMessage,
};
use serde_json::{Value as Json, json};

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

/// Voter `i`'s key: the Ed25519 key of 32 bytes of `i`, as in
/// `spec/vectors/hold.json`.
fn voter(i: u8) -> SigningKey {
    SigningKey::from_bytes(&[i; 32])
}

/// The hold `leader` of the service of `hello` below, at group scope.
fn instance() -> Instance {
    Instance::new("org.noxerve.example.hello", "leader", "group", None)
}

/// The holder of the vectors: worker 10 in its incarnation 7.
const HOLDER: HoldHolder = HoldHolder {
    worker: 10,
    incarnation: 7,
};

fn holder() -> Holder {
    Holder {
        worker: HOLDER.worker,
        incarnation: HOLDER.incarnation,
    }
}

fn seal(key: &SigningKey, signature: [u8; 64]) -> HoldSeal {
    HoldSeal {
        key: key.key().to_vec(),
        trust: 0,
        signature: signature.to_vec(),
    }
}

/// Voter `i`'s signed answer `reply` to worker 10.
fn signed(i: u8, reply: machine::HoldReply) -> HoldSeal {
    let s = SignedReply::sign(reply, HOLDER.worker, &instance(), 0, &voter(i));
    seal(&voter(i), s.signature)
}

/// Voter `i`'s vote for `to` in epoch `epoch`.
fn vote(i: u8, epoch: u64, to: Holder) -> HoldVote {
    let token = Stamp { epoch, sequence: 0 };
    let v = SignedVote::sign(&instance(), 0, token, to, &voter(i));
    HoldVote {
        token: grant(epoch),
        holder: HoldHolder {
            worker: to.worker,
            incarnation: to.incarnation,
        },
        seal: seal(&voter(i), v.seal.signature),
    }
}

/// The certificate of epoch 5 for worker 10: the votes of voters 1 and 2.
fn certificate() -> HoldCertificate {
    HoldCertificate {
        token: grant(5),
        holder: HOLDER,
        votes: [1, 2].map(|i| vote(i, 5, holder()).seal).to_vec(),
        moves: Vec::new(),
    }
}

/// The ballot of the move of the vectors: worker 10's first.
const BALLOT: HoldBallot = HoldBallot {
    round: 1,
    mover: 10,
};

/// Voter `i`'s seal of the move of `[10]` to `[10, 20, 30]` under
/// [`BALLOT`]: its newest epoch 5, kept for worker 10.
fn move_seal(i: u8) -> HoldMoveSeal {
    let s = MoveSeal::sign(
        &instance(),
        0,
        Ballot {
            round: BALLOT.round,
            mover: BALLOT.mover,
        },
        &[10],
        &[10, 20, 30],
        Stamp {
            epoch: 5,
            sequence: 0,
        },
        Some(holder()),
        &voter(i),
    );
    HoldMoveSeal {
        key: voter(i).key().to_vec(),
        trust: 0,
        highest: grant(5),
        holder: Some(HOLDER),
        signature: s.signature.to_vec(),
    }
}

/// The move of `[10]` to `[10, 20, 30]`, sealed by voter 1.
fn hold_move() -> HoldMoveCertificate {
    HoldMoveCertificate {
        ballot: BALLOT,
        from: vec![10],
        to: vec![10, 20, 30],
        seals: vec![move_seal(1)],
    }
}

fn machine_round() -> RoundId {
    RoundId {
        incarnation: ROUND.incarnation,
        seq: ROUND.seq,
    }
}

/// A hold request from a candidate that uses the voters 10, 20 and 30.
fn ask(request: HoldRequest) -> Frame {
    hold(HoldMessage::Request {
        voters: vec![10, 20, 30],
        request,
    })
}

/// A candidate's round: its incarnation and the round's number in it.
const ROUND: HoldRound = HoldRound {
    incarnation: 7,
    seq: 3,
};

/// A grant's token: an epoch, and sequence 0.
fn grant(epoch: u64) -> HoldToken {
    HoldToken { epoch, sequence: 0 }
}

fn epoch(number: u64, maker: u64, incarnation: u64) -> EpochValue {
    EpochValue {
        number,
        maker,
        incarnation,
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
    vec![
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
            "register-request store of a compare-and-set, with its replica set and lineage",
            state(
                "counter",
                StateMessage::RegisterRequest {
                    key: b"k".to_vec(),
                    set: vec![10, 20, 30],
                    request: RegisterRequest::Store {
                        id: ID,
                        epoch: 4,
                        tag: RegisterTag {
                            epoch: 4,
                            sequence: 2,
                            writer: 10,
                            incarnation: 7,
                            op: 3,
                        },
                        value: Some(vec![1, 2]),
                        lineage: vec![
                            RegisterTag {
                                epoch: 4,
                                sequence: 2,
                                writer: 10,
                                incarnation: 7,
                                op: 3,
                            },
                            RegisterTag {
                                epoch: 4,
                                sequence: 1,
                                writer: 20,
                                incarnation: 1,
                                op: 1,
                            },
                        ],
                    },
                },
            ),
        ),
        (
            "register-request recover",
            state(
                "counter",
                StateMessage::RegisterRequest {
                    key: b"k".to_vec(),
                    set: vec![10, 20, 30],
                    request: RegisterRequest::Recover { id: ID },
                },
            ),
        ),
        (
            "register-reply fenced",
            state(
                "counter",
                StateMessage::RegisterReply {
                    key: b"k".to_vec(),
                    reply: RegisterReply {
                        id: ID,
                        incarnation: 2,
                        recovered: Vec::new(),
                        from: Vec::new(),
                        answer: RegisterAnswer::Fenced { epoch: 5 },
                    },
                },
            ),
        ),
        (
            "register-reply pinned to another set, naming a recovery",
            state(
                "counter",
                StateMessage::RegisterReply {
                    key: b"k".to_vec(),
                    reply: RegisterReply {
                        id: ID,
                        incarnation: 2,
                        recovered: vec![Recovered {
                            worker: 30,
                            incarnation: 9,
                        }],
                        from: Vec::new(),
                        answer: RegisterAnswer::Pinned {
                            set: vec![10, 20, 30],
                        },
                    },
                },
            ),
        ),
        (
            "register-request freeze of a growth from one replica to three",
            state(
                "counter",
                StateMessage::RegisterRequest {
                    key: b"k".to_vec(),
                    set: vec![10],
                    request: RegisterRequest::Freeze {
                        id: ID,
                        epoch: 4,
                        ballot: tag(4, 3, 20),
                        to: vec![10, 20, 30],
                    },
                },
            ),
        ),
        (
            "register-request seal of a growth, under the value's own tag",
            state(
                "counter",
                StateMessage::RegisterRequest {
                    key: b"k".to_vec(),
                    set: vec![10],
                    request: RegisterRequest::Seal {
                        id: ID,
                        epoch: 4,
                        ballot: tag(4, 3, 20),
                        to: vec![10, 20, 30],
                        tag: tag(4, 2, 10),
                        value: Some(vec![1, 2]),
                        lineage: vec![tag(4, 2, 10)],
                    },
                },
            ),
        ),
        (
            "register-request install on the grown set",
            state(
                "counter",
                StateMessage::RegisterRequest {
                    key: b"k".to_vec(),
                    set: vec![10, 20, 30],
                    request: RegisterRequest::Install {
                        id: ID,
                        epoch: 4,
                        tag: tag(4, 2, 10),
                        value: Some(vec![1, 2]),
                        lineage: vec![tag(4, 2, 10)],
                        adopted: false,
                        from: vec![10],
                    },
                },
            ),
        ),
        (
            "register-reply query under a promise, in a set that grew",
            state(
                "counter",
                StateMessage::RegisterReply {
                    key: b"k".to_vec(),
                    reply: RegisterReply {
                        id: ID,
                        incarnation: 2,
                        recovered: Vec::new(),
                        from: vec![10, 20],
                        answer: RegisterAnswer::Query {
                            tag: tag(4, 2, 10),
                            value: Some(vec![1, 2]),
                            lineage: vec![tag(4, 2, 10)],
                            adopted: false,
                            promised: tag(4, 3, 20),
                        },
                    },
                },
            ),
        ),
        (
            "register-reply record of a replica that sealed a growth",
            state(
                "counter",
                StateMessage::RegisterReply {
                    key: b"k".to_vec(),
                    reply: RegisterReply {
                        id: ID,
                        incarnation: 2,
                        recovered: vec![Recovered {
                            worker: 20,
                            incarnation: 9,
                        }],
                        from: vec![10],
                        answer: RegisterAnswer::Record {
                            unresolved: false,
                            record: Box::new(RegisterRecord {
                                epoch: 4,
                                promised: tag(4, 3, 20),
                                tag: tag(4, 2, 10),
                                value: Some(vec![1, 2]),
                                lineage: vec![tag(4, 2, 10)],
                                adopted: false,
                                set: vec![10, 20],
                                from: vec![10],
                                awaiting: false,
                                moving: vec![10, 20, 30],
                                sealed: Some(RegisterSeal {
                                    ballot: tag(4, 3, 20),
                                    to: vec![10, 20, 30],
                                    tag: tag(4, 2, 10),
                                    value: Some(vec![1, 2]),
                                    lineage: vec![tag(4, 2, 10)],
                                    adopted: false,
                                }),
                            }),
                        },
                    },
                },
            ),
        ),
        (
            "register-reply record of a replica that recovers itself, and learned a set",
            state(
                "counter",
                StateMessage::RegisterReply {
                    key: b"k".to_vec(),
                    reply: RegisterReply {
                        id: ID,
                        incarnation: 2,
                        recovered: Vec::new(),
                        from: Vec::new(),
                        answer: RegisterAnswer::Record {
                            unresolved: true,
                            record: Box::new(RegisterRecord {
                                set: vec![10, 20],
                                from: vec![10],
                                ..RegisterRecord::default()
                            }),
                        },
                    },
                },
            ),
        ),
        (
            "register-reply moving",
            state(
                "counter",
                StateMessage::RegisterReply {
                    key: b"k".to_vec(),
                    reply: RegisterReply {
                        id: ID,
                        incarnation: 2,
                        recovered: Vec::new(),
                        from: Vec::new(),
                        answer: RegisterAnswer::Moving {
                            to: vec![10, 20, 30],
                        },
                    },
                },
            ),
        ),
        (
            "register-reply sealed, from a replica that copied the seal",
            state(
                "counter",
                StateMessage::RegisterReply {
                    key: b"k".to_vec(),
                    reply: RegisterReply {
                        id: ID,
                        incarnation: 2,
                        recovered: Vec::new(),
                        from: Vec::new(),
                        answer: RegisterAnswer::Sealed {
                            ballot: tag(4, 3, 20),
                            promised: tag(4, 5, 30),
                            to: vec![10, 20, 30],
                            tag: tag(4, 2, 10),
                            value: Some(vec![1, 2]),
                            lineage: vec![tag(4, 2, 10)],
                            adopted: true,
                        },
                    },
                },
            ),
        ),
        (
            "register-reply awaiting",
            state(
                "counter",
                StateMessage::RegisterReply {
                    key: b"k".to_vec(),
                    reply: RegisterReply {
                        id: ID,
                        incarnation: 2,
                        recovered: Vec::new(),
                        from: Vec::new(),
                        answer: RegisterAnswer::Awaiting {},
                    },
                },
            ),
        ),
        (
            "register-reply recovering",
            state(
                "counter",
                StateMessage::RegisterReply {
                    key: b"k".to_vec(),
                    reply: RegisterReply {
                        id: ID,
                        incarnation: 3,
                        recovered: Vec::new(),
                        from: Vec::new(),
                        answer: RegisterAnswer::Recovering {},
                    },
                },
            ),
        ),
        (
            "epoch-request store under a compare-and-set's ballot",
            state(
                "counter",
                StateMessage::EpochRequest {
                    key: b"k".to_vec(),
                    request: EpochRequest::Store {
                        id: ID,
                        epoch: epoch(4, 10, 7),
                        ballot: epoch(5, 20, 1),
                    },
                },
            ),
        ),
        (
            "epoch-request recover",
            state(
                "counter",
                StateMessage::EpochRequest {
                    key: b"k".to_vec(),
                    request: EpochRequest::Recover { id: ID },
                },
            ),
        ),
        (
            "epoch-reply query naming a recovery",
            state(
                "counter",
                StateMessage::EpochReply {
                    key: b"k".to_vec(),
                    reply: EpochReply {
                        id: ID,
                        incarnation: 12,
                        recovered: vec![Recovered {
                            worker: 30,
                            incarnation: 2,
                        }],
                        answer: EpochAnswer::Query {
                            epoch: epoch(4, 10, 7),
                            accepted: epoch(4, 20, 3),
                            adopted: true,
                            promised: epoch(5, 20, 1),
                        },
                    },
                },
            ),
        ),
        (
            "epoch-reply recovering",
            state(
                "counter",
                StateMessage::EpochReply {
                    key: b"k".to_vec(),
                    reply: EpochReply {
                        id: ID,
                        incarnation: 13,
                        recovered: Vec::new(),
                        answer: EpochAnswer::Recovering {},
                    },
                },
            ),
        ),
        (
            "register-keys",
            state("counter", StateMessage::RegisterKeys { id: 7, lost: None }),
        ),
        (
            "register-keys of a worker that lost its state",
            state(
                "counter",
                StateMessage::RegisterKeys {
                    id: 7,
                    lost: Some(9),
                },
            ),
        ),
        (
            "register-keys-answer of a worker that lost its state too",
            state(
                "counter",
                StateMessage::RegisterKeysAnswer {
                    id: 7,
                    pins: vec![],
                    universe: vec![10, 20],
                    view: vec![10, 20],
                    complete: false,
                    lost: true,
                    losses: vec![Recovered {
                        worker: 20,
                        incarnation: 4,
                    }],
                },
            ),
        ),
        (
            "register-keys-answer",
            state(
                "counter",
                StateMessage::RegisterKeysAnswer {
                    id: 7,
                    pins: vec![
                        wire::KeyPin {
                            key: b"k".to_vec(),
                            set: vec![10],
                            from: Vec::new(),
                            sealed: vec![10, 20, 30],
                        },
                        wire::KeyPin {
                            key: b"n".to_vec(),
                            set: vec![10, 20, 30],
                            from: vec![10],
                            sealed: Vec::new(),
                        },
                    ],
                    complete: true,
                    lost: false,
                    losses: vec![],
                    universe: vec![10, 20, 30, 40],
                    view: vec![10, 20, 30],
                },
            ),
        ),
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
                    highest: grant(5),
                    holder: Some(HOLDER),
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
                    seal: move_seal(1),
                },
                recovered: Vec::new(),
            }),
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
                version: 2,
                moving: None,
                voters: vec![10, 20, 30],
                recovered: vec![HoldRecovery {
                    worker: 20,
                    incarnation: 3,
                }],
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
                version: 0,
                moving: None,
                voters: vec![],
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
                message: HoldPeer::Back {
                    rank: 1,
                    version: 2,
                    incarnation: 4,
                    token: grant(5),
                },
            }),
        ),
        (
            "hold peer take-over with the certificate",
            hold(HoldMessage::Peer {
                voters: vec![10, 20, 30],
                message: HoldPeer::TakeOver {
                    token: grant(5),
                    certificate: Some(certificate()),
                    version: 6,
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
            "hold pin-query of a worker that catches up",
            hold(HoldMessage::PinQuery {
                id: 9,
                lost: Some(3),
            }),
        ),
        (
            "hold pin-answer: the voter set the sender uses",
            hold(HoldMessage::PinAnswer {
                id: 9,
                voters: vec![10, 20, 30],
                grew_from: vec![10],
                pinned: true,
                universe: vec![10, 20, 30, 40],
                view: vec![10, 20, 30],
                complete: true,
                lost: false,
                losses: vec![],
            }),
        ),
        (
            "hold pin-answer of a worker that knows no voter set",
            hold(HoldMessage::PinAnswer {
                id: 9,
                voters: Vec::new(),
                grew_from: Vec::new(),
                pinned: false,
                universe: vec![10, 20, 30, 40],
                view: vec![10, 20, 30],
                complete: true,
                lost: false,
                losses: vec![],
            }),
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
    ]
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
        "about": "Frames between workers, and hold frames between a worker and a local client (docs/protocol.md, sections 2.5, 7.5, 9.1, 9.5, 9.5.1 and 9.11). `frames`: frames and their encoding, as sent on a link. `map`: the entries of the `map-delta` frame and the digest of a map that holds them, as the non-zero buckets [index, 128-bit value in hex]. Entry tags are (counter, writer, incarnation); worker ids and incarnations use the full 64-bit range.",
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
