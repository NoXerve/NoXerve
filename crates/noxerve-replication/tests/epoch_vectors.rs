//! Checks epoch order and an epoch counter replica's answers
//! (`noxerve-replication`) against `spec/vectors/epoch.json` (see
//! `docs/protocol.md`, section 7.8). Regenerate with:
//!
//! ```sh
//! cargo test -p noxerve-replication --test epoch_vectors -- --ignored generate_vectors
//! ```

use std::path::PathBuf;

use noxerve_replication::epoch::{
    Claim, Epoch, EpochAnswer, EpochDurable, EpochReplica, EpochRequest,
};
use noxerve_replication::register::RequestId;
use serde_json::{Value as Json, json};

fn vectors_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../spec/vectors/epoch.json")
}

fn e(number: u64, maker: u64, incarnation: u64) -> Epoch {
    Epoch {
        number,
        maker,
        incarnation,
        op: 1,
    }
}

fn epoch_json(e: Epoch) -> Json {
    json!([e.number, e.maker, e.incarnation, e.op])
}

fn epoch_of(j: &Json) -> Epoch {
    let a = j.as_array().expect("[number, maker, incarnation, op]");
    let n = |i: usize| a[i].as_u64().unwrap();
    Epoch {
        op: n(3),
        ..e(n(0), n(1), n(2))
    }
}

/// A request from worker `from`; for `recover`, at incarnation
/// `incarnation`.
struct Step {
    from: u64,
    request: EpochRequest,
}

fn id(incarnation: u64) -> RequestId {
    RequestId {
        incarnation,
        op: 1,
        attempt: 0,
    }
}

fn request_json(s: &Step) -> Json {
    let body = match s.request {
        EpochRequest::Query { .. } => json!({ "query": {} }),
        EpochRequest::Recover { id } => json!({ "recover": { "incarnation": id.incarnation } }),
        EpochRequest::Prepare {
            ballot,
            since,
            bids,
            ..
        } => json!({ "prepare": {
            "ballot": epoch_json(ballot), "since": since, "bids": bids
        } }),
        EpochRequest::Store { epoch, ballot, .. } => json!({ "store": {
            "epoch": epoch_json(epoch), "ballot": epoch_json(ballot)
        } }),
    };
    json!({ "from": s.from, "request": body })
}

fn step_of(j: &Json) -> Step {
    let from = j["from"].as_u64().unwrap();
    let r = &j["request"];
    let request = if r.get("query").is_some() {
        EpochRequest::Query { id: id(1) }
    } else if let Some(b) = r.get("recover") {
        EpochRequest::Recover {
            id: id(b["incarnation"].as_u64().unwrap()),
        }
    } else if let Some(b) = r.get("prepare") {
        EpochRequest::Prepare {
            id: id(1),
            ballot: epoch_of(&b["ballot"]),
            since: b["since"].as_u64().unwrap(),
            bids: b["bids"].as_u64().unwrap(),
        }
    } else {
        let b = &r["store"];
        EpochRequest::Store {
            id: id(1),
            epoch: epoch_of(&b["epoch"]),
            ballot: epoch_of(&b["ballot"]),
        }
    };
    Step { from, request }
}

/// A claim, which must be under the ballot `promised`.
fn claim_json(claim: Option<Claim>, promised: Epoch) -> Json {
    claim.map_or(Json::Null, |c| {
        assert_eq!(c.ballot, promised);
        json!({ "since": c.since, "bids": c.bids })
    })
}

fn answer_json(a: EpochAnswer) -> Json {
    match a {
        EpochAnswer::Query {
            epoch,
            accepted,
            adopted,
            promised,
            claim,
        } => json!({ "query": {
            "epoch": epoch_json(epoch), "accepted": epoch_json(accepted),
            "adopted": adopted, "promised": epoch_json(promised),
            "claim": claim_json(claim, promised)
        } }),
        EpochAnswer::Promise {
            epoch,
            accepted,
            adopted,
        } => json!({ "promise": {
            "epoch": epoch_json(epoch), "accepted": epoch_json(accepted), "adopted": adopted
        } }),
        EpochAnswer::Rejected { above, claim } => json!({ "rejected": {
            "above": epoch_json(above), "claim": claim_json(claim, above)
        } }),
        EpochAnswer::Stored => json!("stored"),
        EpochAnswer::Recovering => json!("recovering"),
    }
}

/// How a case's replica starts.
#[derive(Clone, Copy)]
enum Start {
    Fresh,
    LostState,
    /// It lost its state, and recovered what other replicas reported:
    /// this epoch, accepted under this ballot, and this promise.
    Recovered(Epoch, Epoch, Epoch),
}

fn cases() -> Vec<(&'static str, Start, Vec<Step>)> {
    let q = |from| Step {
        from,
        request: EpochRequest::Query { id: id(1) },
    };
    let rec = |from, incarnation| Step {
        from,
        request: EpochRequest::Recover {
            id: id(incarnation),
        },
    };
    let bid = |ballot: Epoch, since, bids| Step {
        from: ballot.maker,
        request: EpochRequest::Prepare {
            id: id(ballot.incarnation),
            ballot,
            since,
            bids,
        },
    };
    let p = |ballot: Epoch| bid(ballot, ballot.number - 1, 1);
    let second = |epoch| Epoch { op: 2, ..epoch };
    let s = |epoch, ballot| Step {
        from: 10,
        request: EpochRequest::Store {
            id: id(1),
            epoch,
            ballot,
        },
    };
    vec![
        (
            "a round: prepare, store, then a query",
            Start::Fresh,
            vec![
                q(10),
                p(e(1, 20, 1)),
                Step {
                    from: 20,
                    request: EpochRequest::Store {
                        id: id(1),
                        epoch: e(1, 20, 1),
                        ballot: e(1, 20, 1),
                    },
                },
                q(10),
            ],
        ),
        (
            "a store promises its ballot: a store under a smaller one is refused",
            Start::Fresh,
            vec![
                s(e(2, 10, 1), e(2, 10, 1)),
                s(e(1, 30, 4), e(1, 30, 4)),
                p(e(2, 10, 1)),
                q(20),
            ],
        ),
        (
            "ballots of one number are ordered by maker, then incarnation, then operation",
            Start::Fresh,
            vec![
                s(e(1, 10, 7), e(1, 10, 7)),
                s(e(1, 10, 3), e(1, 10, 3)),
                q(20),
                s(e(1, 20, 1), e(1, 20, 1)),
                q(20),
                p(second(e(1, 20, 1))),
                s(e(1, 20, 1), e(1, 20, 1)),
                q(20),
            ],
        ),
        (
            "a promise refuses smaller ballots, and stores under them",
            Start::Fresh,
            vec![
                s(e(1, 10, 1), e(1, 10, 1)),
                p(e(3, 20, 1)),
                s(e(2, 10, 1), e(2, 10, 1)),
                p(e(2, 30, 1)),
                p(e(3, 20, 1)),
                q(10),
            ],
        ),
        (
            "a round stores an epoch it found under its own ballot",
            Start::Fresh,
            vec![
                s(e(2, 20, 1), e(2, 20, 1)),
                p(e(3, 30, 1)),
                Step {
                    from: 30,
                    request: EpochRequest::Store {
                        id: id(1),
                        epoch: e(2, 20, 1),
                        ballot: e(3, 30, 1),
                    },
                },
                q(10),
            ],
        ),
        (
            "a read stores an epoch again under the ballot it was accepted under",
            Start::Fresh,
            vec![
                s(e(1, 10, 1), e(3, 30, 1)),
                s(e(1, 10, 1), e(3, 30, 1)),
                q(20),
            ],
        ),
        (
            "a promise names what its round claims, until a larger ballot",
            Start::Fresh,
            vec![
                bid(e(5, 20, 1), 2, 2),
                q(10),
                bid(e(4, 10, 1), 3, 1),
                bid(e(7, 10, 1), 3, 2),
                s(e(5, 20, 1), e(5, 20, 1)),
                s(e(7, 10, 1), e(7, 10, 1)),
                q(20),
                bid(e(8, 20, 1), 2, 3),
                s(e(9, 10, 1), e(9, 10, 1)),
                q(20),
            ],
        ),
        (
            "a round that asks again is promised again, also after it stored",
            Start::Fresh,
            vec![
                p(e(3, 10, 1)),
                p(e(3, 10, 1)),
                s(e(3, 10, 1), e(3, 10, 1)),
                p(e(3, 10, 1)),
                q(20),
            ],
        ),
        (
            "a recovery is recorded, and named in every reply",
            Start::Fresh,
            vec![s(e(1, 10, 1), e(1, 10, 1)), rec(3, 5), rec(3, 4), q(10)],
        ),
        (
            "a recovered replica reports its epoch adopted until it accepts one",
            Start::Recovered(e(1, 10, 1), e(1, 10, 1), e(2, 20, 1)),
            vec![
                q(30),
                s(e(1, 10, 1), e(1, 10, 1)),
                p(e(3, 20, 1)),
                Step {
                    from: 20,
                    request: EpochRequest::Store {
                        id: id(1),
                        epoch: e(1, 10, 1),
                        ballot: e(3, 20, 1),
                    },
                },
                q(30),
            ],
        ),
        (
            "a replica that lost its state answers only recovering",
            Start::LostState,
            vec![
                q(10),
                rec(3, 2),
                p(e(1, 20, 1)),
                s(e(1, 10, 1), e(1, 10, 1)),
            ],
        ),
    ]
}

fn run(start: Start, steps: &[Step]) -> Vec<Json> {
    let mut r = match start {
        Start::Fresh => EpochReplica::new(9),
        Start::LostState => EpochReplica::recovering(9),
        Start::Recovered(epoch, accepted, promised) => {
            let mut r = EpochReplica::recovering(9);
            r.recover(&EpochDurable {
                epoch,
                accepted,
                promised,
                ..Default::default()
            });
            r
        }
    };
    steps
        .iter()
        .map(|s| {
            let reply = r.handle(s.from, s.request);
            let recovered: Vec<Json> = reply
                .recovered
                .iter()
                .map(|&(w, i)| json!([w, i]))
                .collect();
            json!({
                "step": request_json(s),
                "answer": answer_json(reply.answer),
                "recovered": recovered,
            })
        })
        .collect()
}

fn start_json(s: Start) -> Json {
    match s {
        Start::Fresh => json!("fresh"),
        Start::LostState => json!("lost-state"),
        Start::Recovered(epoch, accepted, promised) => json!({ "recovered": {
            "epoch": epoch_json(epoch), "accepted": epoch_json(accepted), "promised": epoch_json(promised)
        } }),
    }
}

fn start_of(j: &Json) -> Start {
    match j.as_str() {
        Some("fresh") => Start::Fresh,
        Some("lost-state") => Start::LostState,
        _ => {
            let r = &j["recovered"];
            Start::Recovered(
                epoch_of(&r["epoch"]),
                epoch_of(&r["accepted"]),
                epoch_of(&r["promised"]),
            )
        }
    }
}

fn order() -> Vec<Json> {
    let mut epochs = vec![
        Epoch::ZERO,
        e(1, 20, 1),
        e(1, 10, 9),
        e(2, 10, 1),
        e(1, 10, 2),
        e(u64::MAX, 1, 1),
        e(1, u64::MAX >> 1, 0),
    ];
    epochs.sort();
    epochs.into_iter().map(epoch_json).collect()
}

#[test]
fn replicas_answer_as_the_vectors_say() {
    let text = std::fs::read_to_string(vectors_path()).expect("spec/vectors/epoch.json");
    let vectors: Json = serde_json::from_str(&text).expect("valid JSON");
    let sorted: Vec<Epoch> = vectors["order"]
        .as_array()
        .unwrap()
        .iter()
        .map(epoch_of)
        .collect();
    assert!(sorted.windows(2).all(|w| w[0] < w[1]), "order");
    assert_eq!(vectors["order"], json!(order()));
    let cases = vectors["replica"].as_array().expect("replica cases");
    assert!(!cases.is_empty());
    for case in cases {
        let start = start_of(&case["start"]);
        let steps = case["steps"].as_array().unwrap();
        let requests: Vec<_> = steps.iter().map(|s| step_of(&s["step"])).collect();
        assert_eq!(&run(start, &requests), steps, "{}", case["name"]);
    }
}

#[test]
#[ignore = "writes spec/vectors/epoch.json"]
fn generate_vectors() {
    let replica: Vec<Json> = cases()
        .into_iter()
        .map(|(name, start, steps)| {
            json!({ "name": name, "start": start_json(start), "steps": run(start, &steps) })
        })
        .collect();
    let vectors = json!({
        "about": "Epoch counters (docs/protocol.md, section 7.8). `order` lists epochs [number, maker, incarnation, operation] from smallest to largest. Each `replica` case starts a replica at incarnation 9, fresh, without its state, or recovered from the epoch, ballot and promise other replicas reported, sends it requests in order, each from worker `from`, and lists the answer to each (`adopted` says the replica took its epoch from others when it recovered, and has not accepted one since) and the recoveries the reply names, as [worker, incarnation]. A `recover` request carries the recovering replica's incarnation. A `prepare` carries the number its operation has contended `since` and its `bids`, and an answer names what the round that `promised` or `above` belongs to claims (`claim`, or null). Request ids are left out, since a reply carries its request's: what the replica answers does not depend on them.",
        "order": order(),
        "replica": replica,
    });
    let text = serde_json::to_string_pretty(&vectors).unwrap() + "\n";
    std::fs::write(vectors_path(), text).unwrap();
}
