//! Checks draws by pedigree against `spec/vectors/draw.json` (see
//! `docs/protocol.md`, section 6.10).
//!
//! The vectors come from a second implementation of the section, written
//! from the specification (`reference`), and the crate must give the same
//! values, indices and choices.
//!
//! Regenerate with:
//!
//! ```sh
//! cargo test -p noxerve-placement --test draw_vectors -- --ignored generate_vectors
//! ```

use std::path::PathBuf;

use noxerve_placement::balance::{call_pair, two_choices};
use noxerve_placement::draw::{
    DrawKey, NodeDraws, Purpose, draw, index, message_pedigree, node_pedigree, round_counter,
};
use serde_json::{Value as Json, json};

/// The specification's functions, written from `docs/protocol.md`.
mod reference {
    pub fn key(seed: &[u8]) -> [u8; 32] {
        blake3::derive_key("noxerve 2026 draw key", seed)
    }

    pub fn draw(key: &[u8; 32], pedigree: &[u8], purpose: &str, counter: u64) -> u64 {
        let mut input = Vec::new();
        input.extend_from_slice(&(pedigree.len() as u64).to_be_bytes());
        input.extend_from_slice(pedigree);
        input.extend_from_slice(&(purpose.len() as u64).to_be_bytes());
        input.extend_from_slice(purpose.as_bytes());
        input.extend_from_slice(&counter.to_be_bytes());
        let h = blake3::keyed_hash(key, &input);
        u64::from_le_bytes(h.as_bytes()[..8].try_into().unwrap())
    }

    pub fn index(x: u64, n: u64) -> u64 {
        ((u128::from(x) * u128::from(n)) >> 64) as u64
    }
}

fn path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../spec/vectors/draw.json")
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

fn purpose(label: &str) -> Purpose {
    *Purpose::ALL
        .iter()
        .find(|p| p.label() == label)
        .unwrap_or_else(|| panic!("unknown purpose {label}"))
}

/// The positions the vectors cover: a call's request id with each purpose
/// a call draws for, a worker's loop, and a broadcast message.
fn positions() -> Vec<(String, Vec<u8>, &'static str, u64)> {
    let request: Vec<u8> = (0u8..16).collect();
    let node = node_pedigree(0x0102_0304_0506_0708, 3).to_vec();
    let message = message_pedigree(42, 7).to_vec();
    let worker = 0x0102_0304_0506_0708u64.to_be_bytes().to_vec();
    let mut out = Vec::new();
    for seed in ["lab", "org.example.greeter"] {
        for c in [0, 1, 2, 5] {
            out.push((
                seed.to_string(),
                request.clone(),
                Purpose::TwoChoices.label(),
                c,
            ));
        }
        out.push((
            seed.to_string(),
            request.clone(),
            Purpose::RetryOrder.label(),
            0,
        ));
        for p in [
            Purpose::JoinOrder,
            Purpose::AntiEntropy,
            Purpose::SyncPhase,
            Purpose::ProbeRing,
            Purpose::ProbeInsert,
            Purpose::ProbeHelpers,
            Purpose::Peers,
            Purpose::FanoutDigest,
        ] {
            out.push((
                seed.to_string(),
                node.clone(),
                p.label(),
                round_counter(9, 0),
            ));
        }
        out.push((
            seed.to_string(),
            node.clone(),
            Purpose::Peers.label(),
            round_counter(9, 1),
        ));
        out.push((
            seed.to_string(),
            message.clone(),
            Purpose::FanoutPull.label(),
            0,
        ));
        out.push((
            seed.to_string(),
            worker.clone(),
            Purpose::ResumeRank.label(),
            0,
        ));
    }
    out.push(("".into(), Vec::new(), Purpose::TwoChoices.label(), u64::MAX));
    out
}

fn generate() -> Json {
    let keys: Vec<Json> = ["lab", "org.example.greeter", ""]
        .iter()
        .map(|s| json!({ "seed": hex(s.as_bytes()), "key": hex(&reference::key(s.as_bytes())) }))
        .collect();
    let draws: Vec<Json> = positions()
        .into_iter()
        .map(|(seed, pedigree, purpose, counter)| {
            let x = reference::draw(
                &reference::key(seed.as_bytes()),
                &pedigree,
                purpose,
                counter,
            );
            let indices: Vec<u64> = (2..=16).map(|n| reference::index(x, n)).collect();
            json!({
                "seed": hex(seed.as_bytes()),
                "pedigree": hex(&pedigree),
                "purpose": purpose,
                "counter": counter.to_string(),
                "value": format!("{x:016x}"),
                "index-2-to-16": indices,
            })
        })
        .collect();
    // Two choices: the members other than the caller's own, in ascending
    // order, indexed by the attempt's two draws.
    let mut choices = Vec::new();
    let members: Vec<u64> = vec![11, 3, 7, 19, 5];
    let request: Vec<u8> = (100u8..116).collect();
    for local in [None, Some(7u64)] {
        for attempt in 0u32..3 {
            let key = reference::key(b"lab");
            let c = 2 * u64::from(attempt);
            let (d0, d1) = (
                reference::draw(&key, &request, "two-choices", c),
                reference::draw(&key, &request, "two-choices", c + 1),
            );
            let mut others: Vec<u64> = members
                .iter()
                .copied()
                .filter(|&m| Some(m) != local)
                .collect();
            others.sort_unstable();
            let n = others.len() as u64;
            let a = reference::index(d0, n);
            let b = (a + 1 + reference::index(d1, n - 1)) % n;
            // Every candidate costs the same, so the first drawn wins
            // unless the caller's own is a candidate.
            let chosen = local.unwrap_or(others[a as usize]);
            choices.push(json!({
                "seed": hex(b"lab"),
                "request": hex(&request),
                "attempt": attempt,
                "members": members,
                "local": local,
                "candidates": [others[a as usize], others[b as usize]],
                "chosen-at-equal-cost": chosen,
            }));
        }
    }
    json!({
        "about": "Draws by pedigree (docs/protocol.md, section 6.10). keys: a group's placement seed (hex) and the draw key derived from it. draws: the seed, the pedigree (hex), the purpose label, the counter (decimal text, since it may pass 2^53), the draw as a 64-bit value in hex, and the index (value × n) >> 64 for n = 2 to 16. Pedigrees: a request id of 16 bytes; a worker's loop, u64be(worker id) || u64be(incarnation) of worker 0x0102030405060708 at incarnation 3, with the counter round × 65536 + n for round 9; a broadcast message, u64be(sender) || u64be(seq) of sender 42 and seq 7; a worker's rank among the starts that resume its group, u64be(worker id) of that worker, counter 0. two-choices: for attempt a of a call, the draws at counters 2a and 2a + 1 pick two members other than the caller's own (local), sorted by worker id; candidates are the two picked, and chosen-at-equal-cost the winner when every cost is equal, which is the caller's own worker if it is a candidate, else the first picked.",
        "keys": keys,
        "draws": draws,
        "two-choices": choices,
    })
}

#[test]
#[ignore = "writes spec/vectors/draw.json"]
fn generate_vectors() {
    let text = serde_json::to_string_pretty(&generate()).unwrap() + "\n";
    std::fs::write(path(), text).unwrap();
}

#[test]
fn the_crate_matches_the_vectors() {
    let file: Json = serde_json::from_str(&std::fs::read_to_string(path()).unwrap()).unwrap();
    assert_eq!(file, generate(), "the reference no longer gives the file");
    for k in file["keys"].as_array().unwrap() {
        let seed = unhex(k["seed"].as_str().unwrap());
        assert_eq!(hex(DrawKey::derive(&seed).as_bytes()), k["key"]);
    }
    for d in file["draws"].as_array().unwrap() {
        let key = DrawKey::derive(&unhex(d["seed"].as_str().unwrap()));
        let pedigree = unhex(d["pedigree"].as_str().unwrap());
        let counter: u64 = d["counter"].as_str().unwrap().parse().unwrap();
        let x = draw(
            &key,
            &pedigree,
            purpose(d["purpose"].as_str().unwrap()),
            counter,
        );
        assert_eq!(format!("{x:016x}"), d["value"], "{d}");
        for (i, n) in (2..=16).enumerate() {
            assert_eq!(index(x, n) as u64, d["index-2-to-16"][i], "{d}");
        }
    }
    for c in file["two-choices"].as_array().unwrap() {
        let key = DrawKey::derive(&unhex(c["seed"].as_str().unwrap()));
        let request = unhex(c["request"].as_str().unwrap());
        let attempt = c["attempt"].as_u64().unwrap() as u32;
        let members: Vec<u64> = serde_json::from_value(c["members"].clone()).unwrap();
        let local: Option<u64> = serde_json::from_value(c["local"].clone()).unwrap();
        let pair = call_pair(&key, &request, attempt);
        let chosen = two_choices(&members, local, |_| 1.0, pair);
        assert_eq!(chosen, c["chosen-at-equal-cost"].as_u64(), "{c}");
        // The cheaper candidate wins; the caller's own costs most here.
        for i in 0..2 {
            let pick = c["candidates"][i].as_u64().unwrap();
            let cost = |w: u64| {
                if w == pick {
                    1.0
                } else {
                    2.0 + f64::from(Some(w) == local)
                }
            };
            assert_eq!(two_choices(&members, local, cost, pair), Some(pick));
        }
    }
    // The node loop's first stream of a round is seeded by the draw at that
    // round's counter.
    let mut node = NodeDraws::new(DrawKey::derive(b"lab"), 0x0102_0304_0506_0708, 3);
    node.set_round(9);
    let peers = file["draws"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| {
            d["purpose"] == "peers"
                && d["seed"] == hex(b"lab")
                && d["counter"].as_str() == Some(round_counter(9, 0).to_string().as_str())
        })
        .unwrap();
    let seeded = u64::from_str_radix(peers["value"].as_str().unwrap(), 16).unwrap();
    assert_eq!(
        node.stream(Purpose::Peers).next_u64(),
        noxerve_placement::balance::Rng::new(seeded).next_u64()
    );
}
