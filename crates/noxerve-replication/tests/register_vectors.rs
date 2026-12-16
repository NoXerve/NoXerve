//! Checks a register replica's answers (`noxerve-replication`) against
//! `spec/vectors/register.json` (see `docs/protocol.md`, section 9.5).
//! Regenerate with:
//!
//! ```sh
//! cargo test -p noxerve-replication --test register_vectors -- --ignored generate_vectors
//! ```

use std::path::PathBuf;

use noxerve_replication::Stamp;
use noxerve_replication::register::{RegisterReplica, Reply, Request, RequestId, Tag};
use serde_json::{Value as Json, json};

fn vectors_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../spec/vectors/register.json")
}

/// A tag of writer `writer`'s first operation in its incarnation 1.
fn tag(epoch: u64, sequence: u64, writer: u64) -> Tag {
    full_tag(epoch, sequence, writer, 1, 1)
}

fn full_tag(epoch: u64, sequence: u64, writer: u64, incarnation: u64, op: u64) -> Tag {
    Tag {
        stamp: Stamp { epoch, sequence },
        writer,
        incarnation,
        op,
    }
}

fn tag_json(t: Tag) -> Json {
    json!([
        t.stamp.epoch,
        t.stamp.sequence,
        t.writer,
        t.incarnation,
        t.op
    ])
}

fn tag_of(j: &Json) -> Tag {
    let a = j
        .as_array()
        .expect("[epoch, sequence, writer, incarnation, op]");
    let n = |i: usize| a[i].as_u64().unwrap();
    full_tag(n(0), n(1), n(2), n(3), n(4))
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

fn value_json(v: Option<&Vec<u8>>) -> Json {
    v.map_or(Json::Null, |b| json!(hex(b)))
}

fn request_json(r: &Request<Vec<u8>>) -> Json {
    match r {
        Request::Query { epoch, .. } => json!({ "query": { "epoch": epoch } }),
        Request::Prepare { epoch, ballot, .. } => {
            json!({ "prepare": { "epoch": epoch, "ballot": tag_json(*ballot) } })
        }
        Request::Store {
            epoch, tag, value, ..
        } => json!({ "store": {
            "epoch": epoch, "tag": tag_json(*tag), "value": value_json(value.as_ref())
        } }),
    }
}

fn request_of(j: &Json) -> Request<Vec<u8>> {
    let id = RequestId::default();
    let epoch = |b: &Json| b["epoch"].as_u64().unwrap();
    if let Some(b) = j.get("query") {
        Request::Query {
            id,
            epoch: epoch(b),
        }
    } else if let Some(b) = j.get("prepare") {
        Request::Prepare {
            id,
            epoch: epoch(b),
            ballot: tag_of(&b["ballot"]),
        }
    } else {
        let b = &j["store"];
        Request::Store {
            id,
            epoch: epoch(b),
            tag: tag_of(&b["tag"]),
            value: b["value"].as_str().map(unhex),
        }
    }
}

fn reply_json(r: &Reply<Vec<u8>>) -> Json {
    match r {
        Reply::Query {
            tag,
            value,
            promised,
            ..
        } => json!({ "query": {
            "tag": tag_json(*tag), "value": value_json(value.as_ref()), "promised": tag_json(*promised)
        } }),
        Reply::Promise { tag, value, .. } => json!({ "promise": {
            "tag": tag_json(*tag), "value": value_json(value.as_ref())
        } }),
        Reply::Rejected { above, .. } => json!({ "rejected": { "above": tag_json(*above) } }),
        Reply::Stored { .. } => json!("stored"),
        Reply::Fenced { epoch, .. } => json!({ "fenced": { "epoch": epoch } }),
    }
}

/// Each case: requests to one fresh replica, in order.
fn cases() -> Vec<(&'static str, Vec<Request<Vec<u8>>>)> {
    let id = RequestId::default();
    let q = |epoch| Request::Query { id, epoch };
    let p = |epoch, ballot| Request::Prepare { id, epoch, ballot };
    let s = |epoch, tag, value: Option<&[u8]>| Request::Store {
        id,
        epoch,
        tag,
        value: value.map(<[u8]>::to_vec),
    };
    vec![
        (
            "a store, then a query",
            vec![q(1), s(1, tag(1, 1, 10), Some(b"a")), q(1)],
        ),
        (
            "an older store changes nothing and is acknowledged",
            vec![
                s(1, tag(1, 2, 10), Some(b"b")),
                s(1, tag(1, 1, 20), Some(b"a")),
                q(1),
            ],
        ),
        (
            "a promise refuses older stores and older ballots",
            vec![
                s(1, tag(1, 1, 10), Some(b"a")),
                p(1, tag(1, 5, 20)),
                s(1, tag(1, 3, 10), Some(b"c")),
                p(1, tag(1, 4, 30)),
                p(1, tag(1, 5, 20)),
                q(1),
            ],
        ),
        (
            "the tag held is acknowledged again under a promise",
            vec![
                s(1, tag(1, 1, 10), Some(b"a")),
                p(1, tag(1, 5, 20)),
                s(1, tag(1, 1, 10), Some(b"a")),
            ],
        ),
        (
            "a store under the ballot is the accept of a compare-and-set",
            vec![
                s(1, tag(1, 1, 10), Some(b"a")),
                p(1, tag(1, 2, 20)),
                s(1, tag(1, 2, 20), Some(b"b")),
                p(1, tag(1, 2, 30)),
                q(1),
            ],
        ),
        (
            "equal stamps of one writer are ordered by incarnation, then by operation",
            vec![
                s(1, full_tag(1, 1, 10, 7, 1), Some(b"a")),
                s(1, full_tag(1, 1, 10, 3, 9), Some(b"b")),
                q(1),
                s(1, full_tag(1, 1, 10, 7, 2), Some(b"c")),
                q(1),
            ],
        ),
        (
            "an older epoch is fenced, whatever the request",
            vec![
                q(3),
                q(2),
                p(2, tag(9, 9, 9)),
                s(2, tag(9, 9, 9), Some(b"z")),
            ],
        ),
    ]
}

fn run(requests: &[Request<Vec<u8>>]) -> Vec<Json> {
    let mut r = RegisterReplica::new();
    requests
        .iter()
        .map(|req| {
            json!({ "request": request_json(req), "reply": reply_json(&r.handle(req.clone())) })
        })
        .collect()
}

#[test]
fn replicas_answer_as_the_vectors_say() {
    let text = std::fs::read_to_string(vectors_path()).expect("spec/vectors/register.json");
    let vectors: Json = serde_json::from_str(&text).expect("valid JSON");
    let cases = vectors["replica"].as_array().expect("replica cases");
    assert!(!cases.is_empty());
    for case in cases {
        let steps = case["steps"].as_array().unwrap();
        let requests: Vec<_> = steps.iter().map(|s| request_of(&s["request"])).collect();
        assert_eq!(&run(&requests), steps, "{}", case["name"]);
    }
}

#[test]
#[ignore = "writes spec/vectors/register.json"]
fn generate_vectors() {
    let replica: Vec<Json> = cases()
        .into_iter()
        .map(|(name, requests)| json!({ "name": name, "steps": run(&requests) }))
        .collect();
    let vectors = json!({
        "about": "Register replicas (docs/protocol.md, section 9.5). Each case sends requests, in order, to one fresh replica, and lists the reply to each. A tag or ballot is [epoch, sequence, writer, incarnation, op]; a value is hex bytes, or null for a register never written. Request ids are left out: a reply carries its request's.",
        "replica": replica,
    });
    let text = serde_json::to_string_pretty(&vectors).unwrap() + "\n";
    std::fs::write(vectors_path(), text).unwrap();
}
