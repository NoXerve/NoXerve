//! Checks a register replica's answers (`noxerve-replication`) against
//! `spec/vectors/register.json` (see `docs/protocol.md`, section 9.5).
//! Regenerate with:
//!
//! ```sh
//! cargo test -p noxerve-replication --test register_vectors -- --ignored generate_vectors
//! ```

use std::path::PathBuf;

use noxerve_replication::Stamp;
use noxerve_replication::register::{Answer, RegisterReplica, Reply, Request, RequestId, Tag};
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
        Request::Recover { id } => json!({ "recover": { "incarnation": id.incarnation } }),
        Request::Prepare { epoch, ballot, .. } => {
            json!({ "prepare": { "epoch": epoch, "ballot": tag_json(*ballot) } })
        }
        Request::Store {
            epoch,
            tag,
            value,
            lineage,
            ..
        } => json!({ "store": {
            "epoch": epoch, "tag": tag_json(*tag), "value": value_json(value.as_ref()),
            "lineage": lineage_json(lineage)
        } }),
        Request::Freeze {
            epoch, ballot, to, ..
        } => json!({ "freeze": { "epoch": epoch, "ballot": tag_json(*ballot), "to": to } }),
        Request::Seal {
            epoch,
            ballot,
            to,
            tag,
            value,
            lineage,
            ..
        } => json!({ "seal": {
            "epoch": epoch, "ballot": tag_json(*ballot), "to": to, "tag": tag_json(*tag),
            "value": value_json(value.as_ref()), "lineage": lineage_json(lineage)
        } }),
        Request::Install {
            epoch,
            from,
            tag,
            value,
            lineage,
            adopted,
            ..
        } => json!({ "install": {
            "epoch": epoch, "from": from, "tag": tag_json(*tag),
            "value": value_json(value.as_ref()), "lineage": lineage_json(lineage),
            "adopted": adopted
        } }),
    }
}

fn set_of(j: &Json) -> Vec<u64> {
    j.as_array()
        .unwrap()
        .iter()
        .map(|w| w.as_u64().unwrap())
        .collect()
}

fn request_of(j: &Json) -> Request<Vec<u8>> {
    let id = RequestId::default();
    let epoch = |b: &Json| b["epoch"].as_u64().unwrap();
    if let Some(b) = j.get("query") {
        Request::Query {
            id,
            epoch: epoch(b),
        }
    } else if let Some(b) = j.get("recover") {
        Request::Recover {
            id: RequestId {
                incarnation: b["incarnation"].as_u64().unwrap(),
                ..id
            },
        }
    } else if let Some(b) = j.get("prepare") {
        Request::Prepare {
            id,
            epoch: epoch(b),
            ballot: tag_of(&b["ballot"]),
        }
    } else if let Some(b) = j.get("freeze") {
        Request::Freeze {
            id,
            epoch: epoch(b),
            ballot: tag_of(&b["ballot"]),
            to: set_of(&b["to"]),
        }
    } else if let Some(b) = j.get("seal") {
        Request::Seal {
            id,
            epoch: epoch(b),
            ballot: tag_of(&b["ballot"]),
            to: set_of(&b["to"]),
            tag: tag_of(&b["tag"]),
            value: b["value"].as_str().map(unhex),
            lineage: b["lineage"]
                .as_array()
                .unwrap()
                .iter()
                .map(tag_of)
                .collect(),
        }
    } else if let Some(b) = j.get("install") {
        Request::Install {
            id,
            epoch: epoch(b),
            from: set_of(&b["from"]),
            tag: tag_of(&b["tag"]),
            value: b["value"].as_str().map(unhex),
            lineage: b["lineage"]
                .as_array()
                .unwrap()
                .iter()
                .map(tag_of)
                .collect(),
            adopted: b["adopted"].as_bool().unwrap(),
        }
    } else {
        let b = &j["store"];
        Request::Store {
            id,
            epoch: epoch(b),
            tag: tag_of(&b["tag"]),
            value: b["value"].as_str().map(unhex),
            lineage: b["lineage"]
                .as_array()
                .unwrap()
                .iter()
                .map(tag_of)
                .collect(),
        }
    }
}

fn lineage_json(lineage: &[Tag]) -> Json {
    lineage.iter().map(|t| tag_json(*t)).collect()
}

fn answer_json(a: &Answer<Vec<u8>>) -> Json {
    match a {
        Answer::Query {
            tag,
            value,
            lineage,
            adopted,
            promised,
            moving,
        } => {
            let mut q = json!({
                "tag": tag_json(*tag), "value": value_json(value.as_ref()), "lineage": lineage_json(lineage),
                "adopted": adopted, "promised": tag_json(*promised)
            });
            if !moving.is_empty() {
                q["moving"] = json!(moving);
            }
            json!({ "query": q })
        }
        Answer::Promise {
            tag,
            value,
            lineage,
            adopted,
        } => json!({ "promise": {
            "tag": tag_json(*tag), "value": value_json(value.as_ref()), "lineage": lineage_json(lineage),
            "adopted": adopted
        } }),
        Answer::Rejected { above } => json!({ "rejected": { "above": tag_json(*above) } }),
        Answer::Stored => json!("stored"),
        Answer::Fenced { epoch } => json!({ "fenced": { "epoch": epoch } }),
        Answer::Pinned { set } => json!({ "pinned": { "set": set } }),
        Answer::Recovering => json!("recovering"),
        Answer::Awaiting => json!("awaiting"),
        Answer::Moving { to } => json!({ "moving": { "to": to } }),
        Answer::Sealed {
            ballot,
            promised,
            to,
            tag,
            value,
            lineage,
        } => json!({ "sealed": {
            "ballot": tag_json(*ballot), "promised": tag_json(*promised), "to": to,
            "tag": tag_json(*tag),
            "value": value_json(value.as_ref()), "lineage": lineage_json(lineage)
        } }),
    }
}

fn reply_json(r: &Reply<Vec<u8>>) -> Json {
    let mut j = json!({
        "incarnation": r.incarnation,
        "recovered": r.recovered,
        "answer": answer_json(&r.answer),
    });
    if !r.sealed_from.is_empty() {
        j["sealed-from"] = json!(r.sealed_from);
    }
    j
}

/// One request of a case: the sender, the replica set it names (empty:
/// none) and the request.
type Step = (u64, Vec<u64>, Request<Vec<u8>>);

/// Each case: whether the replica starts without its state, and requests to
/// it, in order.
fn cases() -> Vec<(&'static str, bool, Vec<Step>)> {
    let id = RequestId::default();
    let set = || vec![1, 2, 3];
    let q = |epoch| (10, set(), Request::Query { id, epoch });
    let p = |epoch, ballot| (10, set(), Request::Prepare { id, epoch, ballot });
    let sp = |epoch, tag, value: Option<&[u8]>, lineage: &[Tag]| {
        (
            10,
            set(),
            Request::Store {
                id,
                epoch,
                tag,
                value: value.map(<[u8]>::to_vec),
                lineage: lineage.to_vec(),
            },
        )
    };
    let s = |epoch, tag, value| sp(epoch, tag, value, &[tag]);
    let store = |tag, value: &[u8]| Request::Store {
        id,
        epoch: 1,
        tag,
        value: Some(value.to_vec()),
        lineage: vec![tag],
    };
    let freeze = |ballot, to: &[u64]| Request::Freeze {
        id,
        epoch: 1,
        ballot,
        to: to.to_vec(),
    };
    let seal = |ballot, to: &[u64], tag, value: &[u8]| Request::Seal {
        id,
        epoch: 1,
        ballot,
        to: to.to_vec(),
        tag,
        value: Some(value.to_vec()),
        lineage: vec![tag],
    };
    let install = |from: &[u64], tag, value: &[u8], adopted| Request::Install {
        id,
        epoch: 1,
        from: from.to_vec(),
        tag,
        value: Some(value.to_vec()),
        lineage: vec![tag],
        adopted,
    };
    let recover = |from, incarnation| {
        (
            from,
            set(),
            Request::Recover {
                id: RequestId { incarnation, ..id },
            },
        )
    };
    vec![
        (
            "a store, then a query",
            false,
            vec![q(1), s(1, tag(1, 1, 10), Some(b"a")), q(1)],
        ),
        (
            "an older store changes nothing and is acknowledged",
            false,
            vec![
                s(1, tag(1, 2, 10), Some(b"b")),
                s(1, tag(1, 1, 20), Some(b"a")),
                q(1),
            ],
        ),
        (
            "a promise refuses older stores and older ballots, and promises its own ballot again",
            false,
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
            false,
            vec![
                s(1, tag(1, 1, 10), Some(b"a")),
                p(1, tag(1, 5, 20)),
                s(1, tag(1, 1, 10), Some(b"a")),
            ],
        ),
        (
            "a store under the ballot is the accept of a compare-and-set, with its lineage",
            false,
            vec![
                s(1, tag(1, 1, 10), Some(b"a")),
                p(1, tag(1, 2, 20)),
                sp(
                    1,
                    tag(1, 2, 20),
                    Some(b"b"),
                    &[tag(1, 2, 20), tag(1, 1, 10)],
                ),
                p(1, tag(1, 2, 30)),
                p(1, tag(1, 2, 20)),
                q(1),
            ],
        ),
        (
            "equal stamps of one writer are ordered by incarnation, then by operation",
            false,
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
            false,
            vec![
                q(3),
                q(2),
                p(2, tag(9, 9, 9)),
                s(2, tag(9, 9, 9), Some(b"z")),
            ],
        ),
        (
            "the first replica set is pinned, and another is refused",
            false,
            vec![
                s(1, tag(1, 1, 10), Some(b"a")),
                (10, vec![1], Request::Query { id, epoch: 1 }),
                (
                    10,
                    vec![1, 2],
                    Request::Prepare {
                        id,
                        epoch: 1,
                        ballot: tag(1, 9, 10),
                    },
                ),
                q(1),
            ],
        ),
        (
            "a recovery is recorded and named in every reply",
            false,
            vec![
                s(1, tag(1, 1, 10), Some(b"a")),
                recover(2, 5),
                recover(3, 4),
                recover(2, 3),
                q(1),
            ],
        ),
        (
            "a replica without its state answers nothing until it recovers",
            true,
            vec![q(1), recover(2, 5), s(1, tag(1, 1, 10), Some(b"a"))],
        ),
        (
            "a growth freezes the old set, seals it and leaves a record",
            false,
            vec![
                (10, vec![1], Request::Query { id, epoch: 1 }),
                (10, vec![1], store(tag(1, 1, 10), b"a")),
                (10, vec![1], freeze(tag(1, 4, 20), &[1, 2, 3])),
                (10, vec![1], store(tag(1, 5, 10), b"b")),
                (
                    10,
                    vec![1],
                    Request::Prepare {
                        id,
                        epoch: 1,
                        ballot: tag(1, 6, 10),
                    },
                ),
                (10, vec![1], Request::Query { id, epoch: 1 }),
                (
                    10,
                    vec![1],
                    seal(tag(1, 4, 20), &[1, 2, 3], tag(1, 1, 10), b"a"),
                ),
                (10, vec![1], Request::Query { id, epoch: 1 }),
                (10, vec![1], freeze(tag(1, 7, 30), &[1, 2, 3])),
                (10, vec![1, 2, 3], Request::Query { id, epoch: 1 }),
            ],
        ),
        (
            "a sealed record is completed as it is, or replaced by a later ballot",
            false,
            vec![
                (
                    10,
                    vec![1],
                    seal(tag(1, 4, 20), &[1, 2], tag(1, 1, 10), b"a"),
                ),
                (10, vec![1], freeze(tag(1, 3, 30), &[1, 2, 3])),
                (
                    10,
                    vec![1],
                    seal(tag(1, 6, 30), &[1, 2], tag(1, 1, 10), b"a"),
                ),
                (10, vec![1], freeze(tag(1, 7, 40), &[1, 3])),
                (
                    10,
                    vec![1],
                    seal(tag(1, 7, 40), &[1, 3], tag(1, 2, 10), b"c"),
                ),
                (10, vec![1, 3], Request::Query { id, epoch: 1 }),
            ],
        ),
        (
            "a growth's look only reads, and a seal sent again is stored",
            false,
            vec![
                (10, vec![1], store(tag(1, 1, 10), b"a")),
                (10, vec![1], freeze(Tag::default(), &[1, 2, 3])),
                (10, vec![1], store(tag(1, 2, 10), b"b")),
                (
                    10,
                    vec![1],
                    seal(tag(1, 4, 20), &[1, 2, 3], tag(1, 2, 10), b"b"),
                ),
                (10, vec![1], freeze(tag(1, 7, 30), &[1, 2, 3])),
                (10, vec![1], freeze(Tag::default(), &[1, 2, 3])),
                (
                    10,
                    vec![1],
                    seal(tag(1, 4, 20), &[1, 2, 3], tag(1, 2, 10), b"b"),
                ),
                (
                    10,
                    vec![1],
                    seal(tag(1, 5, 40), &[1, 2, 3], tag(1, 2, 10), b"b"),
                ),
            ],
        ),
        (
            "an install pins a replica of a smaller set or of none, and no other",
            false,
            vec![
                (10, vec![1], Request::Query { id, epoch: 1 }),
                (10, vec![1, 2, 3], install(&[1], tag(1, 1, 10), b"a", false)),
                (10, vec![1, 2, 3], Request::Query { id, epoch: 1 }),
                (10, vec![1, 2], install(&[1], tag(1, 2, 10), b"z", false)),
                (10, vec![1, 2, 3], install(&[1], tag(1, 3, 10), b"y", true)),
                (10, vec![4, 5], install(&[4], tag(1, 4, 10), b"x", false)),
            ],
        ),
    ]
}

/// Cases whose replica starts awaiting an install: a growth added it to
/// the key's set while it caught up.
fn awaiting_cases() -> Vec<(&'static str, Vec<Step>)> {
    let id = RequestId::default();
    let set = || vec![1, 2, 3];
    let a = tag(1, 1, 10);
    let value = || Some(b"a".to_vec());
    vec![(
        "a replica that awaits an install answers nothing else but a recovery",
        vec![
            (10, set(), Request::Query { id, epoch: 1 }),
            (
                10,
                set(),
                Request::Prepare {
                    id,
                    epoch: 1,
                    ballot: a,
                },
            ),
            (
                10,
                set(),
                Request::Store {
                    id,
                    epoch: 1,
                    tag: a,
                    value: value(),
                    lineage: vec![a],
                },
            ),
            (
                10,
                set(),
                Request::Freeze {
                    id,
                    epoch: 1,
                    ballot: tag(1, 2, 10),
                    to: vec![1, 2, 3, 4],
                },
            ),
            (
                2,
                set(),
                Request::Recover {
                    id: RequestId {
                        incarnation: 5,
                        ..id
                    },
                },
            ),
            (
                10,
                set(),
                Request::Install {
                    id,
                    epoch: 1,
                    from: vec![1],
                    tag: a,
                    value: value(),
                    lineage: vec![a],
                    adopted: false,
                },
            ),
            (10, set(), Request::Query { id, epoch: 1 }),
        ],
    )]
}

/// Starts a replica at incarnation 7: fresh, without its state, or
/// awaiting an install.
fn start(recovering: bool, awaiting: bool) -> RegisterReplica<Vec<u8>> {
    if recovering {
        RegisterReplica::recovering(7)
    } else if awaiting {
        RegisterReplica::awaiting(7)
    } else {
        RegisterReplica::new(7)
    }
}

fn run(mut r: RegisterReplica<Vec<u8>>, steps: &[Step]) -> Vec<Json> {
    steps
        .iter()
        .map(|(from, set, req)| {
            let reply = r.handle(*from, set, req.clone());
            json!({ "from": from, "set": set, "request": request_json(req), "reply": reply_json(&reply) })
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
        let requests: Vec<Step> = steps
            .iter()
            .map(|s| {
                let set = s["set"].as_array().unwrap();
                let set = set.iter().map(|w| w.as_u64().unwrap()).collect();
                (s["from"].as_u64().unwrap(), set, request_of(&s["request"]))
            })
            .collect();
        let recovering = case["recovering"].as_bool().unwrap();
        let awaiting = case["awaiting"].as_bool().unwrap_or(false);
        let replica = start(recovering, awaiting);
        assert_eq!(&run(replica, &requests), steps, "{}", case["name"]);
    }
}

#[test]
#[ignore = "writes spec/vectors/register.json"]
fn generate_vectors() {
    let mut replica: Vec<Json> = cases()
        .into_iter()
        .map(|(name, recovering, steps)| {
            let steps = run(start(recovering, false), &steps);
            json!({ "name": name, "recovering": recovering, "steps": steps })
        })
        .collect();
    replica.extend(awaiting_cases().into_iter().map(|(name, steps)| {
        let steps = run(start(false, true), &steps);
        json!({ "name": name, "recovering": false, "awaiting": true, "steps": steps })
    }));
    let vectors = json!({
        "about": "Register replicas (docs/protocol.md, section 9.5). Each case sends requests, in order, to one fresh replica at incarnation 7, which starts without its state when `recovering` is true, or awaiting an install, holding nothing, when `awaiting` is true, and lists the reply to each: the replica's incarnation, the recoveries it recorded as [worker, incarnation] pairs, and its answer. `from` is the sender and `set` the replica set the request names. A tag or ballot is [epoch, sequence, writer, incarnation, op], and a lineage a list of tags, newest first; a value is hex bytes, or null for a register never written. Request ids are left out, except the incarnation of a recover request: a reply carries its request's.",
        "replica": replica,
    });
    let text = serde_json::to_string_pretty(&vectors).unwrap() + "\n";
    std::fs::write(vectors_path(), text).unwrap();
}
