//! Checks `hello` frames, `map` entries and digests, and `register` and
//! `epoch` frames against `spec/vectors/state.json` (see
//! `spec/vectors/README.md`).
//!
//! `cargo test -p noxerve-runtime --test state_vectors -- --ignored generate_vectors`
//! writes the file again from the current code.

use std::collections::BTreeMap;
use std::path::PathBuf;

use noxerve_runtime::replication::map::{Delta, Entry, Map, Tag};
use noxerve_runtime::wire::{
    self, EpochAnswer, EpochReply, EpochRequest, EpochValue, Frame, Hello, MapEntry, Recovered,
    RegisterAnswer, RegisterId, RegisterReply, RegisterRequest, RegisterTag, StateFrame,
    StateMessage,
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

const ID: RegisterId = RegisterId {
    incarnation: 7,
    op: 3,
    attempt: 1,
};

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
        "about": "Frames between workers (docs/protocol.md, sections 2.5, 9.1 and 9.5). `frames`: frames and their encoding, as sent on a link. `map`: the entries of the `map-delta` frame and the digest of a map that holds them, as the non-zero buckets [index, 128-bit value in hex]. Entry tags are (counter, writer, incarnation); worker ids and incarnations use the full 64-bit range.",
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
