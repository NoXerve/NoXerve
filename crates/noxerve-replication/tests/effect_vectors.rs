//! Checks effect records against `spec/vectors/effects.json` (see
//! `docs/protocol.md`, section 9.11).
//!
//! The vectors come from a second implementation of the section, written
//! from the specification (`reference`); the crate must give the same
//! hashes, slots, request ids and bytes, and decode the bytes back.
//!
//! Regenerate with:
//!
//! ```sh
//! cargo test -p noxerve-replication --test effect_vectors -- --ignored generate_vectors
//! ```

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use noxerve_replication::effect::{self, Claim, Floor, Record, Root, Slot, State};
use serde_json::{Value as Json, json};

/// The specification's functions, written from `docs/protocol.md`.
mod reference {
    pub fn hash(context: &str, parts: &[&[u8]]) -> [u8; 32] {
        let mut h = blake3::Hasher::new_derive_key(context);
        for p in parts {
            h.update(p);
        }
        *h.finalize().as_bytes()
    }

    pub fn named(context: &str, name: &str, rest: &[u8]) -> [u8; 32] {
        hash(
            context,
            &[&(name.len() as u64).to_be_bytes(), name.as_bytes(), rest],
        )
    }

    pub fn slot(key: &[u8; 32]) -> u64 {
        let x = u64::from_be_bytes(key[..8].try_into().unwrap());
        ((u128::from(x) * 1024) >> 64) as u64
    }

    pub fn slot_key(function: &str, slot: u64) -> Vec<u8> {
        let mut k = (function.len() as u64).to_be_bytes().to_vec();
        k.extend_from_slice(function.as_bytes());
        k.extend_from_slice(&slot.to_be_bytes());
        k
    }

    /// A slot's bytes from its parts, in the order given (already sorted).
    #[allow(clippy::type_complexity)]
    pub fn encode(
        records: &[([u8; 32], [u8; 32], Vec<[u64; 3]>, Result<[u64; 3], Vec<u8>>)],
        floors: &[[u64; 3]],
    ) -> Vec<u8> {
        let mut out = vec![1u8];
        out.extend_from_slice(&(records.len() as u32).to_be_bytes());
        for (key, args, users, state) in records {
            out.extend_from_slice(key);
            out.extend_from_slice(args);
            out.extend_from_slice(&(users.len() as u32).to_be_bytes());
            for u in users {
                for n in u {
                    out.extend_from_slice(&n.to_be_bytes());
                }
            }
            match state {
                Ok(c) => {
                    out.push(0);
                    for n in c {
                        out.extend_from_slice(&n.to_be_bytes());
                    }
                }
                Err(outcome) => {
                    out.push(1);
                    out.extend_from_slice(&(outcome.len() as u32).to_be_bytes());
                    out.extend_from_slice(outcome);
                }
            }
        }
        out.extend_from_slice(&(floors.len() as u32).to_be_bytes());
        for f in floors {
            for n in f {
                out.extend_from_slice(&n.to_be_bytes());
            }
        }
        out
    }
}

fn path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../spec/vectors/effects.json")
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

/// Effect keys, as encoded values. The hash takes the bytes as they come,
/// so the first is not one CBOR item but three, the text `write` and two
/// integers. The second is the CBOR of an integer, and the third of a
/// text.
const KEYS: [(&str, &str); 3] = [
    ("kv.put", "6577726974652d31"),
    ("kv.put", "1903e8"),
    ("example:pay/billing@1.0.0.charge", "686f726465722d3432"),
];

/// A key named by a call that presents a credential, with its function,
/// the encoded value, and the account, the issuer's key and the subject.
const ACCOUNT_KEY: (&str, &str, [u8; 32], &str) = ("kv.put", "6577726974652d31", [0x11; 32], "ada");

fn slots() -> Vec<(String, Slot, Vec<u8>)> {
    let k1 = reference::named("noxerve 2026 effect key", "kv.put", &unhex(KEYS[0].1));
    let k2 = reference::named("noxerve 2026 effect key", "kv.put", &unhex(KEYS[1].1));
    let (k1, k2) = if k1 < k2 { (k1, k2) } else { (k2, k1) };
    let a = reference::hash("noxerve 2026 effect arguments", &[b"args"]);
    let mut out = Vec::new();
    out.push((
        "empty".to_string(),
        Slot::default(),
        vec![1, 0, 0, 0, 0, 0, 0, 0, 0],
    ));
    let running = Slot {
        records: BTreeMap::from([(
            k1,
            Record {
                args: a,
                users: BTreeSet::from([Root {
                    worker: 7,
                    incarnation: 2,
                    number: 40,
                }]),
                state: State::Running(Claim {
                    worker: 9,
                    incarnation: 3,
                    run: 5,
                }),
            },
        )]),
        floors: BTreeMap::new(),
    };
    let bytes = reference::encode(&[(k1, a, vec![[7, 2, 40]], Ok([9, 3, 5]))], &[]);
    out.push(("one running record".into(), running, bytes));
    let done = Slot {
        records: BTreeMap::from([
            (
                k1,
                Record {
                    args: a,
                    users: BTreeSet::from([
                        Root {
                            worker: 7,
                            incarnation: 2,
                            number: 40,
                        },
                        Root {
                            worker: 8,
                            incarnation: 1,
                            number: 3,
                        },
                    ]),
                    state: State::Done(b"\xf6".to_vec()),
                },
            ),
            (
                k2,
                Record {
                    args: a,
                    users: BTreeSet::from([Root {
                        worker: 7,
                        incarnation: 2,
                        number: 41,
                    }]),
                    state: State::Running(Claim {
                        worker: 7,
                        incarnation: 2,
                        run: 0,
                    }),
                },
            ),
        ]),
        floors: BTreeMap::from([
            (
                7,
                Floor {
                    incarnation: 2,
                    number: 39,
                },
            ),
            (
                8,
                Floor {
                    incarnation: 1,
                    number: 2,
                },
            ),
        ]),
    };
    let bytes = reference::encode(
        &[
            (k1, a, vec![[7, 2, 40], [8, 1, 3]], Err(b"\xf6".to_vec())),
            (k2, a, vec![[7, 2, 41]], Ok([7, 2, 0])),
        ],
        &[[7, 2, 39], [8, 1, 2]],
    );
    out.push((
        "a replayable record, a running one and floors".into(),
        done,
        bytes,
    ));
    out
}

fn generate() -> Json {
    let keys: Vec<Json> = KEYS
        .iter()
        .map(|(function, value)| {
            let k = reference::named("noxerve 2026 effect key", function, &unhex(value));
            let slot = reference::slot(&k);
            json!({
                "function": function,
                "value": value,
                "key-hash": hex(&k),
                "slot": slot,
                "slot-key": hex(&reference::slot_key(function, slot)),
            })
        })
        .collect();
    let mut keys = keys;
    let (function, value, issuer, subject) = ACCOUNT_KEY;
    let mut rest = unhex(value);
    rest.extend_from_slice(&issuer);
    rest.extend_from_slice(&(subject.len() as u64).to_be_bytes());
    rest.extend_from_slice(subject.as_bytes());
    let k = reference::named("noxerve 2026 effect key", function, &rest);
    let slot = reference::slot(&k);
    keys.push(json!({
        "function": function,
        "value": value,
        "account": { "issuer": hex(&issuer), "subject": subject },
        "key-hash": hex(&k),
        "slot": slot,
        "slot-key": hex(&reference::slot_key(function, slot)),
    }));
    let args = json!({
        "encoded": hex(b"args"),
        "hash": hex(&reference::hash("noxerve 2026 effect arguments", &[b"args"])),
    });
    let root = [7u64, 2, 40];
    let root_request = reference::hash(
        "noxerve 2026 root request",
        &[
            &root[0].to_be_bytes(),
            &root[1].to_be_bytes(),
            &root[2].to_be_bytes(),
        ],
    );
    let mut child_input = root_request[..16].to_vec();
    child_input.extend_from_slice(&(6u64).to_be_bytes());
    child_input.extend_from_slice(b"kv.put");
    child_input.extend_from_slice(b"args");
    let child_request = reference::hash("noxerve 2026 child request", &[&child_input]);
    let slots: Vec<Json> = slots()
        .into_iter()
        .map(|(name, _, bytes)| json!({ "name": name, "bytes": hex(&bytes) }))
        .collect();
    json!({
        "about": "Effect records (docs/protocol.md, section 9.11). keys: the effect key's hash for a function and the encoded value of its key parameter, and for the last the calling account's issuer key and subject, the slot it falls in (0 to 1023) and the register key of that slot. args: the hash of a call's encoded arguments. requests: the request id of root (worker 7, incarnation 2, number 40), and of the call of kv.put with encoded arguments \"args\" that it sends. slots: slot values and their bytes; each decodes to itself and encodes to the same bytes. Hex throughout.",
        "keys": keys,
        "args": args,
        "requests": {
            "root": root,
            "root-request": hex(&root_request[..16]),
            "child-function": "kv.put",
            "child-arguments": hex(b"args"),
            "child-request": hex(&child_request[..16]),
        },
        "slots": slots,
    })
}

#[test]
#[ignore = "writes spec/vectors/effects.json"]
fn generate_vectors() {
    let text = serde_json::to_string_pretty(&generate()).unwrap() + "\n";
    std::fs::write(path(), text).unwrap();
}

#[test]
fn the_crate_matches_the_vectors() {
    let file: Json = serde_json::from_str(&std::fs::read_to_string(path()).unwrap()).unwrap();
    assert_eq!(file, generate(), "the reference no longer gives the file");
    for k in file["keys"].as_array().unwrap() {
        let function = k["function"].as_str().unwrap();
        let value = unhex(k["value"].as_str().unwrap());
        let hash = match k.get("account") {
            None => effect::key_hash(function, &value),
            Some(a) => {
                let issuer: [u8; 32] = unhex(a["issuer"].as_str().unwrap()).try_into().unwrap();
                let subject = a["subject"].as_str().unwrap();
                effect::key_hash_of(Some((&issuer, subject)), function, &value)
            }
        };
        assert_eq!(hex(&hash), k["key-hash"]);
        let slot = effect::slot_of(&hash);
        assert_eq!(slot, k["slot"].as_u64().unwrap());
        assert_eq!(hex(&effect::slot_key(function, slot)), k["slot-key"]);
    }
    let a = &file["args"];
    assert_eq!(
        hex(&effect::args_hash(&unhex(a["encoded"].as_str().unwrap()))),
        a["hash"]
    );
    let r = &file["requests"];
    let root = Root {
        worker: r["root"][0].as_u64().unwrap(),
        incarnation: r["root"][1].as_u64().unwrap(),
        number: r["root"][2].as_u64().unwrap(),
    };
    assert_eq!(hex(&root.request()), r["root-request"]);
    let child = effect::child_request(
        &root.request(),
        r["child-function"].as_str().unwrap(),
        &unhex(r["child-arguments"].as_str().unwrap()),
    );
    assert_eq!(hex(&child), r["child-request"]);
    for ((name, slot, _), v) in slots().into_iter().zip(file["slots"].as_array().unwrap()) {
        let bytes = unhex(v["bytes"].as_str().unwrap());
        assert_eq!(slot.encode(), bytes, "{name}");
        assert_eq!(Slot::decode(&bytes), Ok(slot), "{name}");
    }
}
