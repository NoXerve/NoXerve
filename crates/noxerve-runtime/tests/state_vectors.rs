//! Checks `hello` frames and the proof of a shared secret, `map` entries and digests, `register` and `epoch`
//! frames, hold frames, between workers and lent to local clients, the
//! frames of effect records' waits, `invoke` frames and the frames of a
//! worker in limbo's watch, the hellos of links opened to ask, and the
//! echo that gives a replaced link its place back,
//! against `spec/vectors/state.json` (see `spec/vectors/README.md`).
//!
//! `cargo test -p noxerve-runtime --test state_vectors -- --ignored generate_vectors`
//! writes the file again from the current code.

use std::collections::BTreeMap;
use std::path::PathBuf;

use ed25519_dalek::SigningKey;
use noxerve_runtime::replication::Stamp;
use noxerve_runtime::replication::hold::{
    self as machine, Holder, Instance, RoundId, SignedReply, SignedVote, Signer,
};
use noxerve_runtime::replication::map::{Delta, Entry, Map, Tag};
use noxerve_runtime::wire::{
    self, Asks, Drain, Echo, EffectClaim, EffectDone, EffectWait, EpochAnswer, EpochClaim,
    EpochReply, EpochRequest, EpochValue, Frame, Hello, HoldCertificate, HoldFrame, HoldHolder,
    HoldKey, HoldMessage, HoldPeer, HoldProof, HoldRefusal, HoldReply, HoldRequest, HoldRound,
    HoldSeal, HoldToken, HoldVote, Invoke, LocalHold, LocalHoldAnswer, LocalHoldOp, LocalHoldReply,
    MapEntry, Recovered, RegisterAnswer, RegisterId, RegisterReply, RegisterRequest, RegisterTag,
    Root, Start, StartGone, StateFrame, StateMessage, Target, WatchStart,
};
use noxerve_runtime::{PROOF_LABEL, PeerId, SharedSecret, Side, Value};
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
                proof: Vec::new(),
                detail: BTreeMap::new(),
                asks: None,
            }),
        ),
        (
            "a client's hello with the proof of a shared secret",
            Frame::Hello(Hello {
                version: wire::VERSION,
                service: None,
                digest: None,
                listen: None,
                incarnation: None,
                credential: Vec::new(),
                proof: proof().to_vec(),
                detail: BTreeMap::new(),
                asks: None,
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
            "register-request finished: a notice that a round is over, not answered",
            state(
                "counter",
                StateMessage::RegisterRequest {
                    key: b"k".to_vec(),
                    set: vec![10, 20, 30],
                    request: RegisterRequest::Finished {
                        id: ID,
                        ballot: RegisterTag {
                            epoch: 4,
                            sequence: 3,
                            writer: 20,
                            incarnation: 1,
                            op: 2,
                        },
                    },
                },
            ),
        ),
        (
            "register-reply query naming a round said to be over",
            state(
                "counter",
                StateMessage::RegisterReply {
                    key: b"k".to_vec(),
                    reply: RegisterReply {
                        id: ID,
                        incarnation: 2,
                        recovered: Vec::new(),
                        answer: RegisterAnswer::Query {
                            tag: RegisterTag {
                                epoch: 4,
                                sequence: 1,
                                writer: 20,
                                incarnation: 1,
                                op: 1,
                            },
                            value: Some(vec![1]),
                            lineage: Vec::new(),
                            adopted: false,
                            promised: RegisterTag {
                                epoch: 4,
                                sequence: 3,
                                writer: 20,
                                incarnation: 1,
                                op: 2,
                            },
                            finished: RegisterTag {
                                epoch: 4,
                                sequence: 3,
                                writer: 20,
                                incarnation: 1,
                                op: 2,
                            },
                        },
                    },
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
                        answer: RegisterAnswer::Pinned {
                            set: vec![10, 20, 30],
                        },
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
            "epoch-request prepare",
            state(
                "counter",
                StateMessage::EpochRequest {
                    key: b"k".to_vec(),
                    request: EpochRequest::Prepare {
                        id: ID,
                        ballot: epoch(6, 20, 1),
                        since: 4,
                        bids: 2,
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
                            claim: None,
                        },
                    },
                },
            ),
        ),
        (
            "epoch-reply rejected, for a round that claims",
            state(
                "counter",
                StateMessage::EpochReply {
                    key: b"k".to_vec(),
                    reply: EpochReply {
                        id: ID,
                        incarnation: 12,
                        recovered: Vec::new(),
                        answer: EpochAnswer::Rejected {
                            above: epoch(6, 20, 1),
                            claim: Some(EpochClaim { since: 4, bids: 2 }),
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
            state("counter", StateMessage::RegisterKeys { id: 7 }),
        ),
        (
            "register-keys-answer",
            state(
                "counter",
                StateMessage::RegisterKeysAnswer {
                    id: 7,
                    keys: vec![wire::ByteKey(b"k".to_vec()), wire::ByteKey(b"n".to_vec())],
                    complete: true,
                },
            ),
        ),
        (
            "hold pre-vote",
            ask(HoldRequest::PreVote {
                round: ROUND,
                version: 2,
                probe: false,
            }),
        ),
        (
            "hold pre-vote that only asks for the key",
            ask(HoldRequest::PreVote {
                round: ROUND,
                version: 2,
                probe: true,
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
                waits: false,
            }),
        ),
        (
            "hold release of a member that makes way and waits for the hold still",
            ask(HoldRequest::Release {
                round: ROUND,
                token: grant(5),
                successor: None,
                version: 6,
                waits: true,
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
            }),
        ),
        (
            "hold reply refused: no path from the successor of a handover",
            hold(HoldMessage::Reply {
                reply: HoldReply::Refused {
                    round: ROUND,
                    refusal: HoldRefusal::NoPath,
                    highest: grant(6),
                },
                seal: signed(
                    3,
                    machine::HoldReply::Refused {
                        round: machine_round(),
                        refusal: machine::Refusal::NoPath,
                        highest: Stamp {
                            epoch: 6,
                            sequence: 0,
                        },
                    },
                ),
            }),
        ),
        (
            "hold reply refused: the voter named a better-ranked member, 20",
            hold(HoldMessage::Reply {
                reply: HoldReply::Refused {
                    round: ROUND,
                    refusal: HoldRefusal::Named { holder: 20 },
                    highest: grant(6),
                },
                seal: signed(
                    3,
                    machine::HoldReply::Refused {
                        round: machine_round(),
                        refusal: machine::Refusal::Named { holder: 20 },
                        highest: Stamp {
                            epoch: 6,
                            sequence: 0,
                        },
                    },
                ),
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
                    claims: false,
                },
            }),
        ),
        (
            "hold peer back that claims the hold",
            hold(HoldMessage::Peer {
                voters: vec![10, 20, 30],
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
                message: HoldPeer::TakeOver {
                    token: grant(5),
                    certificate: Some(certificate()),
                    version: 6,
                    back: false,
                },
            }),
        ),
        (
            "hold peer take-over that answers a back, without a certificate",
            hold(HoldMessage::Peer {
                voters: vec![10, 20, 30],
                message: HoldPeer::TakeOver {
                    token: grant(5),
                    certificate: None,
                    version: 6,
                    back: true,
                },
            }),
        ),
        (
            "hold peer unreleased: no way took the release of epoch 5 to voter 20",
            hold(HoldMessage::Peer {
                voters: vec![10, 20, 30],
                message: HoldPeer::Unreleased {
                    token: grant(5),
                    voter: 20,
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
            "watch-start of a worker in limbo on the start that admitted it",
            Frame::WatchStart(WatchStart {
                id: 1,
                start: Start {
                    worker: 0xfedc_ba98_7654_3210,
                    incarnation: 0x8000_0000_0000_0001,
                },
            }),
        ),
        (
            "a newcomer's hello on the link it opens to ask to join",
            Frame::Hello(Hello {
                version: wire::VERSION,
                service: Some("org.noxerve.example.hello".into()),
                digest: Some("ab".repeat(32)),
                listen: Some("quic://127.0.0.1:4001".into()),
                incarnation: Some(0x8000_0000_0000_0002),
                credential: Vec::new(),
                proof: Vec::new(),
                detail: BTreeMap::new(),
                asks: Some(Asks::Join),
            }),
        ),
        (
            "the hello of a worker in limbo on the link it opens to watch",
            Frame::Hello(Hello {
                version: wire::VERSION,
                service: Some("org.noxerve.example.hello".into()),
                digest: Some("ab".repeat(32)),
                listen: Some("quic://127.0.0.1:4001".into()),
                incarnation: Some(0x8000_0000_0000_0002),
                credential: Vec::new(),
                proof: Vec::new(),
                detail: BTreeMap::new(),
                asks: Some(Asks::Watch),
            }),
        ),
        (
            "start-gone for that start, passed by a later one",
            Frame::StartGone(StartGone {
                id: 1,
                start: Start {
                    worker: 0xfedc_ba98_7654_3210,
                    incarnation: 0x8000_0000_0000_0001,
                },
                later: Some(0x8000_0000_0000_0002),
            }),
        ),
        (
            "echo on a link that another of the same start replaced",
            Frame::Echo(Echo {
                id: 0xfedc_ba98_7654_3210,
            }),
        ),
        (
            "echoed, its answer",
            Frame::Echoed(Echo {
                id: 0xfedc_ba98_7654_3210,
            }),
        ),
        (
            "drain, on a link that can serve no more, and its answer",
            Frame::Drain(Drain {}),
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

/// The secret, exporter and prover of the proof vector.
const SECRET: [u8; 32] = [0x5a; 32];
const EXPORTER: [u8; 32] = [0x11; 32];
const PROVER: [u8; 32] = [0x22; 32];

/// The proof that `PROVER`, which opened a link that exports `EXPORTER`,
/// holds `SECRET` (docs/protocol.md, section 9.7).
fn proof() -> [u8; 32] {
    SharedSecret::new(SECRET)
        .unwrap()
        .proof(&EXPORTER, Side::Opened, &PeerId(PROVER))
}

/// Frames of a later version, which a worker reads but would not write
/// the same: a hello whose `asks` names a question this version does not
/// know.
fn unknown() -> Vec<Json> {
    let hello = Hello {
        version: wire::VERSION,
        service: Some("org.noxerve.example.hello".into()),
        digest: Some("ab".repeat(32)),
        listen: Some("quic://127.0.0.1:4001".into()),
        incarnation: Some(0x8000_0000_0000_0002),
        credential: Vec::new(),
        proof: Vec::new(),
        detail: BTreeMap::new(),
        asks: Some(Asks::Unknown),
    };
    let mut cbor = wire::encode(&Frame::Hello(hello)).unwrap().to_vec();
    // The text `unknown` (0x67 and 7 bytes) becomes `publish`, of the same
    // length.
    let at = cbor.windows(8).position(|w| w == b"\x67unknown").unwrap();
    cbor[at + 1..at + 8].copy_from_slice(b"publish");
    vec![json!({
        "name": "a hello that asks `publish`, a question this version does not know",
        "cbor": hex(&cbor),
    })]
}

fn generated() -> Json {
    json!({
        "about": "Frames between workers, and hold and `invoke` frames between a worker and a local client (docs/protocol.md, sections 2.5, 7.5, 9.1, 9.4, 9.5, 9.5.1, 9.7 and 9.11). `frames`: frames and their encoding, as sent on a link. `unknown`: frames of a later version, which a worker reads and refuses: a `hello` whose `asks` this version does not know, read as an unknown question. `proof`: the proof of a shared secret in a hello, HMAC-SHA256(secret, exporter || side || prover's peer ID), by the side that opened a link that exports `exporter` under `label`; `side_accepted` is the label of the other side. `map`: the entries of the `map-delta` frame and the digest of a map that holds them, as the non-zero buckets [index, 128-bit value in hex]. Entry tags are (counter, writer, incarnation); worker ids and incarnations use the full 64-bit range.",
        "frames": frames()
            .into_iter()
            .map(|(name, f)| json!({ "name": name, "cbor": hex(&wire::encode(&f).unwrap()) }))
            .collect::<Vec<_>>(),
        "unknown": unknown(),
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
        "proof": {
            "label": hex(PROOF_LABEL),
            "secret": hex(&SECRET),
            "exporter": hex(&EXPORTER),
            "side": hex(Side::Opened.label()),
            "side_accepted": hex(Side::Accepted.label()),
            "prover": hex(&PROVER),
            "proof": hex(&proof()),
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
    for case in file["unknown"].as_array().unwrap() {
        let bytes = unhex(case["cbor"].as_str().unwrap());
        let Frame::Hello(hello) = wire::decode(&bytes).unwrap() else {
            panic!("{} is a hello", case["name"]);
        };
        assert_eq!(hello.asks, Some(Asks::Unknown), "{}", case["name"]);
    }
}

#[test]
#[ignore = "generates spec/vectors/state.json"]
fn generate_vectors() {
    let text = serde_json::to_string_pretty(&generated()).unwrap() + "\n";
    std::fs::write(vectors_path(), text).unwrap();
}
