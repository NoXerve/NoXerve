//! Checks stamps and quorums (`noxerve-replication`) against
//! `spec/vectors/fencing.json` (see `docs/protocol.md`, section 7).
//!
//! The replication crate depends on this one, so its vectors are checked
//! here, through a dev-dependency. Regenerate with:
//!
//! ```sh
//! cargo test -p noxerve-replication --test fencing_vectors -- --ignored generate_vectors
//! ```

use std::cmp::Ordering;
use std::path::PathBuf;

use noxerve_replication::{Error, Quorum, Replica, Stamp, freshest};
use serde_json::{Value as Json, json};

fn vectors_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../spec/vectors/fencing.json")
}

fn load() -> Json {
    let text = std::fs::read_to_string(vectors_path()).expect("spec/vectors/fencing.json");
    serde_json::from_str(&text).expect("valid JSON")
}

fn stamp(json: &Json) -> Stamp {
    let pair = json.as_array().expect("[epoch, sequence]");
    Stamp {
        epoch: pair[0].as_u64().unwrap(),
        sequence: pair[1].as_u64().unwrap(),
    }
}

fn stamp_json(s: Stamp) -> Json {
    json!([s.epoch, s.sequence])
}

fn ordering_name(o: Ordering) -> &'static str {
    match o {
        Ordering::Less => "less",
        Ordering::Equal => "equal",
        Ordering::Greater => "greater",
    }
}

fn quorum_outcome(n: usize, write: usize, read: usize) -> &'static str {
    match Quorum::new(n, write, read) {
        Ok(_) => "ok",
        Err(Error::NoMajority { .. }) => "no-majority",
        Err(Error::NoOverlap { .. }) => "no-overlap",
        Err(Error::Unattainable { .. }) => "unattainable",
        Err(e) => panic!("unexpected {e}"),
    }
}

fn majority_json(n: usize) -> Json {
    match Quorum::majority(n) {
        Ok(m) => json!({ "n": n, "result": "ok", "write": m.write(), "read": m.read() }),
        Err(Error::NoReplicas) => json!({ "n": n, "result": "no-replicas" }),
        Err(e) => panic!("unexpected {e}"),
    }
}

/// The value of a write: a stamp and an owner name one write
/// (`docs/protocol.md`, section 7.2), so a repeated write has the same value.
type Write = (u64, Stamp);

/// Runs a sequence of writes on an empty replica: each write's outcome, and
/// the replica at the end.
fn run_writes(writes: &[(u64, Stamp)]) -> (Vec<&'static str>, Replica<Write>) {
    let mut replica = Replica::default();
    let outcomes = writes
        .iter()
        .map(|&(owner, s)| match replica.apply(owner, s, (owner, s)) {
            Ok(()) => "accepted",
            Err(Error::Stale { .. }) => "stale",
            Err(e) => panic!("unexpected {e}"),
        })
        .collect();
    (outcomes, replica)
}

#[test]
fn stamp_order_matches() {
    for case in load()["stamp_order"].as_array().unwrap() {
        let (a, b) = (stamp(&case["a"]), stamp(&case["b"]));
        assert_eq!(ordering_name(a.cmp(&b)), case["order"], "{case}");
    }
}

#[test]
fn quorums_match() {
    let vectors = load();
    for case in vectors["quorum"].as_array().unwrap() {
        let n = case["n"].as_u64().unwrap() as usize;
        let w = case["write"].as_u64().unwrap() as usize;
        let r = case["read"].as_u64().unwrap() as usize;
        assert_eq!(quorum_outcome(n, w, r), case["result"], "{case}");
    }
    for case in vectors["majority"].as_array().unwrap() {
        assert_eq!(
            &majority_json(case["n"].as_u64().unwrap() as usize),
            case,
            "{case}"
        );
    }
}

#[test]
fn replica_writes_match() {
    for case in load()["replica_writes"].as_array().unwrap() {
        let writes: Vec<(u64, Stamp)> = case["writes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|w| (w["owner"].as_u64().unwrap(), stamp(&w["stamp"])))
            .collect();
        let (outcomes, replica) = run_writes(&writes);
        let expected: Vec<&str> = case["outcomes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|o| o.as_str().unwrap())
            .collect();
        assert_eq!(outcomes, expected, "{}", case["name"]);
        assert_eq!(
            stamp_json(replica.stamp),
            case["final_stamp"],
            "{}",
            case["name"]
        );
        assert_eq!(
            json!(replica.owner),
            case["final_owner"],
            "{}",
            case["name"]
        );
    }
}

#[test]
fn freshest_matches() {
    for case in load()["freshest"].as_array().unwrap() {
        let replies: Vec<Replica<usize>> = case["replies"]
            .as_array()
            .unwrap()
            .iter()
            .enumerate()
            .map(|(i, r)| Replica {
                owner: r["owner"].as_u64(),
                stamp: stamp(&r["stamp"]),
                value: r["has_value"].as_bool().unwrap().then_some(i),
            })
            .collect();
        let chosen = freshest(&replies).and_then(|r| r.value);
        assert_eq!(json!(chosen), case["chosen"], "{}", case["name"]);
    }
}

/// A read reply: owner, stamp, whether it holds a value.
type Reply = (Option<u64>, Stamp, bool);

/// Writes `spec/vectors/fencing.json` from the current code.
#[test]
#[ignore = "generates spec/vectors/fencing.json"]
fn generate_vectors() {
    let s = |epoch, sequence| Stamp { epoch, sequence };
    let pairs = [
        (s(1, 0), s(1, 0)),
        (s(1, 0), s(1, 1)),
        (s(1, 50), s(2, 0)),
        (s(2, 0), s(1, u64::MAX)),
        (s(0, 0), s(0, 0)),
        (s(u64::MAX, 0), s(u64::MAX - 1, u64::MAX)),
    ];
    let stamp_order: Vec<Json> = pairs
        .iter()
        .map(|(a, b)| json!({ "a": stamp_json(*a), "b": stamp_json(*b), "order": ordering_name(a.cmp(b)) }))
        .collect();

    let quorum_inputs = [
        (3, 2, 2),
        (5, 3, 3),
        (5, 3, 2),
        (4, 2, 3),
        (4, 3, 2),
        (4, 3, 1),
        (1, 1, 1),
        (1, 1, 0),
        (2, 2, 1),
        (2, 1, 2),
        (3, 3, 1),
        (3, 3, 0),
        (5, 5, 1),
        (0, 0, 0),
        (0, 1, 1),
        (3, 5, 5),
        (3, 2, 5),
        (3, 3, 4),
        (0, 1, 0),
    ];
    let quorum: Vec<Json> = quorum_inputs
        .iter()
        .map(|&(n, w, r)| json!({ "n": n, "write": w, "read": r, "result": quorum_outcome(n, w, r) }))
        .collect();
    let majority: Vec<Json> = (0..=8).map(majority_json).collect();

    let sequences: Vec<(&str, Vec<(u64, Stamp)>)> = vec![
        (
            "an old owner is fenced by the epoch",
            vec![(1, s(1, 9)), (2, s(2, 0)), (1, s(1, 50))],
        ),
        (
            "an equal stamp is refused",
            vec![(1, s(1, 1)), (2, s(1, 1))],
        ),
        (
            "the write held, repeated, is accepted again",
            vec![(1, s(1, 1)), (1, s(1, 1))],
        ),
        (
            "a repeat after a newer write is stale",
            vec![(1, s(1, 1)), (2, s(1, 2)), (1, s(1, 1))],
        ),
        (
            "the first write is accepted whatever its stamp",
            vec![(7, s(0, 0))],
        ),
        (
            "sequence increases within an epoch",
            vec![
                (1, s(3, 1)),
                (1, s(3, 2)),
                (1, s(3, 2)),
                (1, s(3, 1)),
                (1, s(3, 3)),
            ],
        ),
    ];
    let replica_writes: Vec<Json> = sequences
        .iter()
        .map(|(name, writes)| {
            let (outcomes, replica) = run_writes(writes);
            json!({
                "name": name,
                "writes": writes.iter().map(|(o, st)| json!({ "owner": o, "stamp": stamp_json(*st) })).collect::<Vec<_>>(),
                "outcomes": outcomes,
                "final_stamp": stamp_json(replica.stamp),
                "final_owner": replica.owner,
            })
        })
        .collect();

    let reply = |owner: Option<u64>, st: Stamp, has_value: bool| (owner, st, has_value);
    let freshest_inputs: Vec<(&str, Vec<Reply>)> = vec![
        (
            "highest stamp wins",
            vec![
                reply(Some(1), s(1, 4), true),
                reply(Some(2), s(2, 0), true),
                reply(None, s(0, 0), false),
            ],
        ),
        (
            "replies without a value are ignored",
            vec![reply(Some(1), s(1, 0), true), reply(None, s(9, 9), false)],
        ),
        (
            "equal stamps: the larger owner wins",
            vec![
                reply(Some(1), s(2, 3), true),
                reply(Some(2), s(2, 3), true),
                reply(Some(3), s(1, 0), true),
            ],
        ),
        (
            "equal stamps: the larger owner wins wherever it is",
            vec![
                reply(Some(2), s(2, 3), true),
                reply(Some(1), s(2, 3), true),
                reply(Some(3), s(1, 0), true),
            ],
        ),
        ("no values", vec![reply(None, s(0, 0), false)]),
        ("no replies", vec![]),
    ];
    let freshest_cases: Vec<Json> = freshest_inputs
        .iter()
        .map(|(name, replies)| {
            let built: Vec<Replica<usize>> = replies
                .iter()
                .enumerate()
                .map(|(i, (owner, st, has))| Replica {
                    owner: *owner,
                    stamp: *st,
                    value: has.then_some(i),
                })
                .collect();
            let chosen = freshest(&built).and_then(|r| r.value);
            json!({
                "name": name,
                "replies": replies.iter().map(|(o, st, has)| json!({ "owner": o, "stamp": stamp_json(*st), "has_value": has })).collect::<Vec<_>>(),
                "chosen": chosen,
            })
        })
        .collect();

    let out = json!({
        "about": "Stamps and quorums (docs/protocol.md, section 7). A stamp is [epoch, sequence]. Quorum results are `ok`, `no-majority`, `no-overlap` or `unattainable`; `majority` is `ok` with its sizes, or `no-replicas`. Replica writes start from an empty replica; each outcome is `accepted` or `stale`. `freshest` gives the index of the chosen reply, or null.",
        "stamp_order": stamp_order,
        "quorum": quorum,
        "majority": majority,
        "replica_writes": replica_writes,
        "freshest": freshest_cases,
    });
    std::fs::write(
        vectors_path(),
        serde_json::to_string_pretty(&out).unwrap() + "\n",
    )
    .unwrap();
}
