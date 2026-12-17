//! Checks `map` entries with premises (`noxerve-replication`) against
//! `spec/vectors/map.json` (see `docs/protocol.md`, section 9.5): entry
//! hashes and digests, the order of entries, and the outcomes of writes
//! that name a premise. The entry hash is also computed a second time here,
//! from the text of section 9.5. Regenerate with:
//!
//! ```sh
//! cargo test -p noxerve-replication --test map_vectors -- --ignored generate_vectors
//! ```

use std::path::PathBuf;

use noxerve_replication::Stamp;
use noxerve_replication::map::{
    BUCKETS, Delta, Entry, Map, MapMessage, MapReplica, Outcome, Premise, Tag,
};
use serde_json::{Value as Json, json};

fn vectors_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../spec/vectors/map.json")
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A register tag, as a premise.
fn tag(epoch: u64, sequence: u64, writer: u64, incarnation: u64, op: u64) -> Premise {
    Premise {
        stamp: Stamp { epoch, sequence },
        writer,
        incarnation,
        op,
    }
}

/// A premise in the form of section 9.5: a map of five integers, or null
/// for the zero tag, which a frame leaves out.
fn premise_json(c: Premise) -> Json {
    if c == Premise::default() {
        return Json::Null;
    }
    json!({
        "epoch": c.stamp.epoch,
        "sequence": c.stamp.sequence,
        "writer": c.writer,
        "incarnation": c.incarnation,
        "op": c.op,
    })
}

/// One entry of the vectors: key, premise, tag and value.
type Item = (&'static [u8], Premise, Tag, Option<&'static [u8]>);

fn map_tag(counter: u64, writer: u64, incarnation: u64) -> Tag {
    Tag {
        counter,
        writer,
        incarnation,
    }
}

/// Entries under distinct keys: without a premise (they hash as the
/// entries of `state.json` do), with small premises, with a premise in the
/// full 64-bit range, and a tombstone with a premise.
fn entries() -> Vec<Item> {
    vec![
        (b"a", Premise::default(), map_tag(1, 10, 2), Some(b"a")),
        (b"version", tag(1, 7, 3, 1, 4), map_tag(2, 1, 1), Some(b"7")),
        (
            b"room/7",
            tag(u64::MAX, 1, 0x6c31041268f47160, u64::MAX, 9),
            map_tag(5, 0x6c31041268f47160, u64::MAX),
            Some(b"seven"),
        ),
        (b"gone", tag(2, 1, 2, 5, 1), map_tag(9, 10, 3), None),
    ]
}

fn item_json((key, premise, tag, value): &Item) -> Json {
    json!({
        "key": hex(key),
        "premise": premise_json(*premise),
        "counter": tag.counter,
        "writer": tag.writer,
        "incarnation": tag.incarnation,
        "value": value.map(hex),
    })
}

fn map_of(items: &[Item]) -> Map {
    let mut delta = Delta::default();
    for (key, premise, tag, value) in items {
        delta.insert_with(
            key.to_vec(),
            *premise,
            Entry {
                tag: *tag,
                value: value.map(<[u8]>::to_vec),
            },
        );
    }
    Map::from(delta)
}

/// The non-zero buckets of a digest, as [index, 128-bit value in hex].
fn buckets(map: &Map) -> Vec<Json> {
    map.digest()
        .buckets()
        .iter()
        .enumerate()
        .filter(|(_, b)| **b != 0)
        .map(|(i, b)| json!([i, format!("{b:032x}")]))
        .collect()
}

/// The entry hash of section 9.5, written from its text.
fn entry_hash((key, premise, tag, value): &Item) -> u128 {
    let mut bytes = Vec::new();
    bytes.extend((key.len() as u64).to_be_bytes());
    bytes.extend(*key);
    for n in [tag.counter, tag.writer, tag.incarnation] {
        bytes.extend(n.to_be_bytes());
    }
    match value {
        None => bytes.push(0),
        Some(v) => {
            bytes.push(1);
            bytes.extend((v.len() as u64).to_be_bytes());
            bytes.extend(*v);
        }
    }
    if *premise != Premise::default() {
        let c = premise;
        for n in [
            c.stamp.epoch,
            c.stamp.sequence,
            c.writer,
            c.incarnation,
            c.op,
        ] {
            bytes.extend(n.to_be_bytes());
        }
    }
    let h = blake3::Hasher::new_derive_key("noxerve 2026 map entry")
        .update(&bytes)
        .finalize();
    u128::from_be_bytes(h.as_bytes()[..16].try_into().unwrap())
}

fn bucket_of(key: &[u8]) -> usize {
    let h = blake3::Hasher::new_derive_key("noxerve 2026 map bucket")
        .update(key)
        .finalize();
    h.as_bytes()[0] as usize % BUCKETS
}

/// Pairs of entries of one key, and which one a merge keeps.
fn orders() -> Vec<(&'static str, Item, Item)> {
    let k: &[u8] = b"k";
    vec![
        (
            "the larger premise wins over a larger counter",
            (k, tag(1, 6, 1, 1, 6), map_tag(40, 1, 1), Some(b"6")),
            (k, tag(1, 7, 2, 1, 7), map_tag(2, 2, 1), Some(b"7")),
        ),
        (
            "any premise wins over none",
            (k, tag(0, 0, 0, 0, 1), map_tag(1, 1, 1), Some(b"some")),
            (k, Premise::default(), map_tag(40, 1, 1), Some(b"none")),
        ),
        (
            "premises are ordered by stamp, then writer, incarnation and op",
            (k, tag(1, 7, 2, 9, 9), map_tag(1, 1, 1), Some(b"a")),
            (k, tag(1, 7, 3, 0, 0), map_tag(1, 2, 1), Some(b"b")),
        ),
        (
            "equal premises: the larger tag wins",
            (k, tag(1, 7, 2, 1, 7), map_tag(3, 2, 1), Some(b"a")),
            (k, tag(1, 7, 2, 1, 7), map_tag(3, 3, 1), Some(b"b")),
        ),
        (
            "a tombstone with the larger premise wins",
            (k, tag(1, 8, 2, 1, 8), map_tag(1, 1, 1), None),
            (k, tag(1, 7, 2, 1, 7), map_tag(9, 1, 1), Some(b"v")),
        ),
    ]
}

/// What the merge of `a` and `b` keeps: "a" or "b".
fn winner(a: &Item, b: &Item) -> &'static str {
    let joined = {
        let mut m = map_of(std::slice::from_ref(a));
        m.merge(&map_of(std::slice::from_ref(b)).to_delta());
        m
    };
    let mut other = map_of(std::slice::from_ref(b));
    other.merge(&map_of(std::slice::from_ref(a)).to_delta());
    assert_eq!(joined, other, "merge commutes");
    if joined.entry(a.0).unwrap().tag == a.2 && joined.premise(a.0) == Some(a.1) {
        "a"
    } else {
        "b"
    }
}

/// A step of a write sequence on worker 1's replica, at incarnation 1.
enum Step {
    /// Merges an entry from elsewhere.
    Merge(Item),
    /// A `put` that names no premise.
    Put(&'static [u8], &'static [u8]),
    /// A `put` that names a premise.
    PutAfter(&'static [u8], &'static [u8], Premise),
    /// A `remove` that names a premise.
    RemoveAfter(&'static [u8], Premise),
}

fn step_json(step: &Step) -> Json {
    match step {
        Step::Merge(item) => json!({ "merge": item_json(item) }),
        Step::Put(k, v) => json!({ "put": { "key": hex(k), "value": hex(v) } }),
        Step::PutAfter(k, v, c) => {
            json!({ "put": { "key": hex(k), "value": hex(v), "after": premise_json(*c) } })
        }
        Step::RemoveAfter(k, c) => {
            json!({ "remove": { "key": hex(k), "after": premise_json(*c) } })
        }
    }
}

fn sequences() -> Vec<(&'static str, Vec<Step>)> {
    let k: &[u8] = b"version";
    vec![
        (
            "news of a newer version is written over the news held",
            vec![
                Step::Merge((k, tag(1, 6, 1, 1, 6), map_tag(40, 2, 1), Some(b"6"))),
                Step::PutAfter(k, b"7", tag(1, 7, 1, 1, 7)),
            ],
        ),
        (
            "news of an older version is superseded and changes nothing",
            vec![
                Step::Merge((k, tag(1, 7, 2, 1, 7), map_tag(3, 2, 1), Some(b"7"))),
                Step::PutAfter(k, b"6", tag(1, 6, 1, 1, 6)),
                Step::RemoveAfter(k, tag(1, 6, 1, 1, 6)),
            ],
        ),
        (
            "a write that names the premise held is written",
            vec![
                Step::Merge((k, tag(1, 7, 2, 1, 7), map_tag(3, 2, 1), Some(b"7"))),
                Step::PutAfter(k, b"7 again", tag(1, 7, 2, 1, 7)),
            ],
        ),
        (
            "a write that names no premise takes the premise held",
            vec![
                Step::Merge((k, tag(1, 7, 2, 1, 7), map_tag(3, 2, 1), Some(b"7"))),
                Step::Put(k, b"edited"),
                Step::Put(b"other", b"x"),
            ],
        ),
    ]
}

/// Runs a sequence: each step's outcome, and the replica's entries at the
/// end.
fn run(steps: &[Step]) -> (Vec<Json>, Vec<Json>) {
    let mut r = MapReplica::new(1, 1);
    let written = |key: &[u8], m: MapMessage| {
        let MapMessage::Delta(d) = m else {
            unreachable!("a write sends a delta")
        };
        let e = d.get(key).unwrap();
        json!({ "written": {
            "premise": premise_json(d.premise(key).unwrap()),
            "counter": e.tag.counter,
        } })
    };
    let outcome = |key: &[u8], o: Outcome| match o {
        Outcome::Written(m) => written(key, m),
        Outcome::Superseded { premise } => json!({ "superseded": premise_json(premise) }),
    };
    let outcomes = steps
        .iter()
        .map(|step| match step {
            Step::Merge(item) => {
                let changed = r.merge(&map_of(std::slice::from_ref(item)).to_delta());
                json!({ "merged": !changed.is_empty() })
            }
            Step::Put(k, v) => written(k, r.put(k.to_vec(), v.to_vec())),
            Step::PutAfter(k, v, c) => outcome(k, r.put_after(k.to_vec(), v.to_vec(), *c)),
            Step::RemoveAfter(k, c) => outcome(k, r.remove_after(k.to_vec(), *c)),
        })
        .collect();
    let end = r
        .map()
        .with_premises()
        .map(|(k, c, e)| {
            json!({
                "key": hex(k),
                "premise": premise_json(c),
                "counter": e.tag.counter,
                "writer": e.tag.writer,
                "incarnation": e.tag.incarnation,
                "value": e.value.as_deref().map(hex),
            })
        })
        .collect();
    (outcomes, end)
}

fn generated() -> Json {
    let items = entries();
    json!({
        "about": "Map entries that name a premise (docs/protocol.md, section 9.5). A premise is a register tag (epoch, sequence, writer, incarnation, op), or null for the zero tag, which a frame leaves out. `entries`: entries under distinct keys, each with its bucket and its hash (the 128-bit value in hex); `digest`: the non-zero buckets [index, value in hex] of a map that holds them all. `order`: pairs of entries of one key, and the one a merge keeps. `writes`: sequences of steps on the replica of worker 1 at incarnation 1, which starts empty: `merge` an entry from elsewhere, `put` or `remove` with `after`, the premise the write names, or without it; each step's outcome (`merged`: whether it changed the map; `written` with the premise and counter the write took; `superseded` with the premise held), and the entries at the end.",
        "entries": items.iter().map(|item| {
            let mut j = item_json(item);
            j["bucket"] = json!(bucket_of(item.0));
            j["hash"] = json!(format!("{:032x}", entry_hash(item)));
            j
        }).collect::<Vec<_>>(),
        "digest": buckets(&map_of(&items)),
        "order": orders().iter().map(|(name, a, b)| json!({
            "name": name,
            "a": item_json(a),
            "b": item_json(b),
            "kept": winner(a, b),
        })).collect::<Vec<_>>(),
        "writes": sequences().iter().map(|(name, steps)| {
            let (outcomes, end) = run(steps);
            json!({
                "name": name,
                "steps": steps.iter().map(step_json).collect::<Vec<_>>(),
                "outcomes": outcomes,
                "entries": end,
            })
        }).collect::<Vec<_>>(),
    })
}

#[test]
fn vectors_match() {
    let text = std::fs::read_to_string(vectors_path()).expect("spec/vectors/map.json");
    let file: Json = serde_json::from_str(&text).unwrap();
    assert_eq!(file, generated(), "regenerate spec/vectors/map.json");
}

/// The hash of section 9.5, computed from its text, is the one the map
/// uses: a map that holds one entry has that hash in that entry's bucket.
#[test]
fn entry_hashes_follow_the_text() {
    for item in entries() {
        let mut expected = vec![0u128; BUCKETS];
        expected[bucket_of(item.0)] = entry_hash(&item);
        assert_eq!(
            map_of(std::slice::from_ref(&item)).digest().buckets(),
            &expected[..]
        );
    }
}

#[test]
#[ignore = "generates spec/vectors/map.json"]
fn generate_vectors() {
    let text = serde_json::to_string_pretty(&generated()).unwrap() + "\n";
    std::fs::write(vectors_path(), text).unwrap();
}
