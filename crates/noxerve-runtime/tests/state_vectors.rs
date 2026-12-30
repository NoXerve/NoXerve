//! Checks `hello` frames and the proof of a shared secret, `map` entries
//! and digests, `register` and `epoch` frames, hold frames, between workers
//! and lent to local clients, the frames of a catch-up, the frames of
//! effect records' waits, `invoke` frames and the frames of a worker in
//! limbo's watch, the hellos of links opened to ask, the echo that gives a
//! replaced link its place back, the hold of a relayed open, and a client's
//! calls, the replies that refuse one or give an unknown outcome, and the
//! refusal of a hello, against `spec/vectors/state.json` (see
//! `spec/vectors/README.md`).
//!
//! `cargo test -p noxerve-runtime --test state_vectors -- --ignored generate_vectors`
//! writes the file again from the current code.

use std::collections::BTreeMap;
use std::path::PathBuf;

use ed25519_dalek::SigningKey;
use noxerve_runtime::datatype::CallableIndex;
use noxerve_runtime::replication::Stamp;
use noxerve_runtime::replication::hold::{
    self as machine, Ballot, Holder, Instance, MoveOf, MoveSeal, RoundId, SealedState, SignedReply,
    SignedVote, Signer, Tenure,
};
use noxerve_runtime::replication::map::{Delta, Entry, Map, Tag};
use noxerve_runtime::wire::{
    self, Asks, Call, Desc, Drain, Echo, EffectClaim, EffectDone, EffectWait, EpochAnswer,
    EpochClaim, EpochReply, EpochRequest, EpochValue, Frame, Hello, HoldBallot, HoldCertificate,
    HoldFrame, HoldHolder, HoldKey, HoldMessage, HoldMoveCertificate, HoldMoveReply,
    HoldMoveRequest, HoldMoveSeal, HoldPeer, HoldProof, HoldRecovery, HoldRecoveryAnswer,
    HoldRefusal, HoldReply, HoldRequest, HoldRound, HoldSeal, HoldTenure, HoldToken, HoldVote,
    Invoke, LocalHold, LocalHoldAnswer, LocalHoldEvent, LocalHoldNews, LocalHoldOp, LocalHoldReply,
    MapEntry, Recovered, Refused, RegisterAnswer, RegisterAnswered, RegisterBatched, RegisterId,
    RegisterRecord, RegisterReply, RegisterRequest, RegisterSeal, RegisterTag, RelayHeld, Root,
    Start, StartGone, StateFrame, StateMessage, Target, WatchStart,
};
use noxerve_runtime::{PROOF_LABEL, PeerId, RefusedReason, SharedSecret, Side, Value};
use serde_json::{Value as Json, json};

#[path = "state_vectors/hold.rs"]
mod hold_frames;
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
    ];
    frames.extend(registers::frames());
    frames.extend(hold_frames::frames());
    frames.extend([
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
            "relay-held, from a hop that holds the open until its view holds both ends",
            Frame::RelayHeld(RelayHeld { stream: 3 }),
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
                reads: false,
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
                reads: false,
            }),
        ),
        (
            "call from a client by key, presenting a credential under its number, with a request id and a callable given back",
            Frame::Call(Call {
                id: 8,
                function: "greet.greeter".to_string(),
                args: vec![
                    Value::Text("ada".to_string()),
                    Value::Callable(CallableIndex(0)),
                ],
                callables: vec![Desc::Returned { export: 3 }],
                key: Some(b"ada".to_vec()),
                deadline_ms: 5000,
                idempotent: true,
                any: false,
                credential: Some(vec![0xc5; 8]),
                credential_ref: Some(1),
                caller_peer: None,
                request: Some((16..32).collect()),
                root: None,
                mark: None,
            }),
        ),
        (
            "call from a client to any worker, naming the credential presented before",
            Frame::Call(Call {
                id: 9,
                function: "greet.hello".to_string(),
                args: vec![],
                callables: vec![],
                key: None,
                deadline_ms: 5000,
                idempotent: false,
                any: true,
                credential: None,
                credential_ref: Some(1),
                caller_peer: None,
                request: None,
                root: None,
                mark: None,
            }),
        ),
        (
            "reply refused by a worker at its limit, which did not start the call",
            Frame::Reply(wire::Reply {
                id: 9,
                result: Err(wire::Failure::new(
                    wire::FailureKind::Refused,
                    "worker at its limit",
                )),
            }),
        ),
        (
            "reply unavailable and settled, an outcome that is not known",
            Frame::Reply(wire::Reply {
                id: 8,
                result: Err({
                    let mut unknown = wire::Failure::new(
                        wire::FailureKind::Unavailable,
                        "an attempt took this effect key and stopped before it finished: its effect may or may not have taken place",
                    );
                    unknown.settled = true;
                    unknown
                }),
            }),
        ),
        (
            "refused, the answer to a hello that the worker does not admit",
            Frame::Refused(Refused {
                id: 0,
                reason: RefusedReason::Denied,
                message: "not admitted".to_string(),
                incarnation: None,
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
        "about": "Frames between workers, and hold, `invoke`, `call`, `reply` and `refused` frames between a worker and a local client (docs/protocol.md, sections 2.5, 7.5, 9.1, 9.3, 9.4, 9.5, 9.5.1, 9.7, 9.8 and 9.11). `frames`: frames and their encoding, as sent on a link. `unknown`: frames of a later version, which a worker reads and refuses: a `hello` whose `asks` this version does not know, read as an unknown question. `proof`: the proof of a shared secret in a hello, HMAC-SHA256(secret, exporter || side || prover's peer ID), by the side that opened a link that exports `exporter` under `label`; `side_accepted` is the label of the other side. `map`: the entries of the `map-delta` frame and the digest of a map that holds them, as the non-zero buckets [index, 128-bit value in hex]. Entry tags are (counter, writer, incarnation); worker ids and incarnations use the full 64-bit range.",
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
