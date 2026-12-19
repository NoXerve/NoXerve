//! Checks membership verdicts (`noxerve-membership`) against
//! `spec/vectors/membership.json` (see `docs/protocol.md`, section 9.2):
//! sequences of observations (messages from other members, with their
//! heartbeats and updates, and rounds of the member's own loop) and the
//! verdicts a member reaches. Regenerate with:
//!
//! ```sh
//! cargo test -p noxerve-membership --test vectors -- --ignored generate_vectors
//! ```

use noxerve_placement::draw::{DrawKey, NodeDraws};
use std::collections::BTreeMap;
use std::path::PathBuf;

use noxerve_membership::{Config, Event, Membership, Message, Meta, Status, Update};
use noxerve_placement::WorkerId;
use serde_json::{Value as Json, json};

fn vectors_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../spec/vectors/membership.json")
}

/// The member every case observes from.
const ME: WorkerId = 1;

fn addr(id: WorkerId) -> String {
    format!("test://{id}")
}

fn status_name(s: Status) -> &'static str {
    match s {
        Status::Alive => "alive",
        Status::Suspect => "suspect",
        Status::Dead => "dead",
        Status::Left => "left",
    }
}

fn status_of(name: &str) -> Status {
    match name {
        "alive" => Status::Alive,
        "suspect" => Status::Suspect,
        "dead" => Status::Dead,
        "left" => Status::Left,
        other => panic!("unknown status {other}"),
    }
}

fn event_json(e: &Event) -> Json {
    let (kind, id) = match *e {
        Event::Joined(id) => ("joined", id),
        Event::Suspected(id) => ("suspected", id),
        Event::Recovered(id) => ("recovered", id),
        Event::Updated(id) => ("updated", id),
        Event::Died(id) => ("died", id),
        Event::Left(id) => ("left", id),
        Event::Refuted { incarnation } => return json!({ "refuted": incarnation }),
        Event::Reach => return json!("reach"),
    };
    json!({ kind: id })
}

/// An update in a vector: `[id, incarnation, status]`, or with a fourth
/// element, the accuser of a suspicion.
fn update_json(u: &Update) -> Json {
    match u.accuser {
        Some(a) => json!([u.id, u.incarnation, status_name(u.status), a]),
        None => json!([u.id, u.incarnation, status_name(u.status)]),
    }
}

fn update_of(j: &Json) -> Update {
    let a = j.as_array().expect("[id, incarnation, status, accuser?]");
    let id = a[0].as_u64().unwrap();
    Update {
        id,
        incarnation: a[1].as_u64().unwrap(),
        status: status_of(a[2].as_str().unwrap()),
        addr: addr(id),
        meta: Meta::new(),
        accuser: a.get(3).map(|x| x.as_u64().unwrap()),
    }
}

/// One observation.
enum Step {
    /// A message from `from` with `heartbeat` and `updates`.
    Message {
        from: WorkerId,
        heartbeat: u64,
        updates: Vec<Update>,
    },
    /// `count` messages from each of `from`, in turn, each with a fresh
    /// heartbeat: one above the largest that member sent before in the
    /// case.
    Beats { from: Vec<WorkerId>, count: u64 },
    /// `count` rounds of the member's own loop, each after one message
    /// from each of `from` with a fresh heartbeat, as in `Beats`.
    BeatRounds { from: Vec<WorkerId>, count: u64 },
    /// `n` rounds of the member's own loop, nobody answering.
    Rounds(u64),
    /// A full list from `from` with `heartbeat` and `members`, which
    /// asks for no list back.
    List {
        from: WorkerId,
        heartbeat: u64,
        members: Vec<Update>,
    },
}

fn step_json(s: &Step) -> Json {
    match s {
        Step::Message {
            from,
            heartbeat,
            updates,
        } => json!({ "message": {
            "from": from,
            "heartbeat": heartbeat,
            "updates": updates.iter().map(update_json).collect::<Vec<_>>(),
        } }),
        Step::Beats { from, count } => json!({ "beats": { "from": from, "count": count } }),
        Step::BeatRounds { from, count } => {
            json!({ "beat_rounds": { "from": from, "count": count } })
        }
        Step::Rounds(n) => json!({ "rounds": n }),
        Step::List {
            from,
            heartbeat,
            members,
        } => json!({ "list": {
            "from": from,
            "heartbeat": heartbeat,
            "members": members.iter().map(update_json).collect::<Vec<_>>(),
        } }),
    }
}

fn step_of(j: &Json) -> Step {
    if let Some(m) = j.get("message") {
        Step::Message {
            from: m["from"].as_u64().unwrap(),
            heartbeat: m["heartbeat"].as_u64().unwrap(),
            updates: m["updates"]
                .as_array()
                .unwrap()
                .iter()
                .map(update_of)
                .collect(),
        }
    } else if let Some(b) = j.get("beats") {
        Step::Beats {
            from: ids_of(&b["from"]),
            count: b["count"].as_u64().unwrap(),
        }
    } else if let Some(b) = j.get("beat_rounds") {
        Step::BeatRounds {
            from: ids_of(&b["from"]),
            count: b["count"].as_u64().unwrap(),
        }
    } else if let Some(l) = j.get("list") {
        Step::List {
            from: l["from"].as_u64().unwrap(),
            heartbeat: l["heartbeat"].as_u64().unwrap(),
            members: l["members"]
                .as_array()
                .unwrap()
                .iter()
                .map(update_of)
                .collect(),
        }
    } else {
        Step::Rounds(j["rounds"].as_u64().unwrap())
    }
}

fn ids_of(j: &Json) -> Vec<WorkerId> {
    j.as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_u64().unwrap())
        .collect()
}

struct Case {
    name: &'static str,
    /// The other members, alive at incarnation 0, known before the steps.
    members: Vec<WorkerId>,
    steps: Vec<Step>,
}

/// What the member reached after each step and at the end.
struct Outcome {
    /// Per step: the events, the progress and whether it is degraded.
    steps: Vec<Json>,
    statuses: BTreeMap<String, Json>,
    progress: u64,
    degraded: bool,
    incarnation: u64,
}

fn run(case: &Case) -> Outcome {
    let mut m = Membership::new(
        ME,
        addr(ME),
        Meta::new(),
        Config::default(),
        NodeDraws::new(DrawKey::derive(b"vectors"), ME, 1),
    );
    m.join([]);
    let all = case
        .members
        .iter()
        .map(|&id| Update {
            id,
            incarnation: 0,
            status: Status::Alive,
            addr: addr(id),
            meta: Meta::new(),
            accuser: None,
        })
        .collect();
    m.receive(
        case.members[0],
        Message::Gossip {
            heartbeat: 0,
            gossip: all,
        },
    );
    let mut sent: BTreeMap<WorkerId, u64> = BTreeMap::new();
    let mut steps = Vec::new();
    for step in &case.steps {
        let mut out = Vec::new();
        match step {
            Step::Message {
                from,
                heartbeat,
                updates,
            } => {
                let top = sent.entry(*from).or_default();
                *top = (*top).max(*heartbeat);
                let o = m.receive(
                    *from,
                    Message::Gossip {
                        heartbeat: *heartbeat,
                        gossip: updates.clone(),
                    },
                );
                out.extend(o.events);
            }
            Step::Beats { from, count } => {
                for _ in 0..*count {
                    for &id in from {
                        let top = sent.entry(id).or_default();
                        *top += 1;
                        let o = m.receive(
                            id,
                            Message::Gossip {
                                heartbeat: *top,
                                gossip: vec![],
                            },
                        );
                        out.extend(o.events);
                    }
                }
            }
            Step::BeatRounds { from, count } => {
                for _ in 0..*count {
                    for &id in from {
                        let top = sent.entry(id).or_default();
                        *top += 1;
                        let o = m.receive(
                            id,
                            Message::Gossip {
                                heartbeat: *top,
                                gossip: vec![],
                            },
                        );
                        out.extend(o.events);
                    }
                    out.extend(m.tick().events);
                }
            }
            Step::Rounds(n) => {
                for _ in 0..*n {
                    out.extend(m.tick().events);
                }
            }
            Step::List {
                from,
                heartbeat,
                members,
            } => {
                let top = sent.entry(*from).or_default();
                *top = (*top).max(*heartbeat);
                let o = m.receive(
                    *from,
                    Message::Sync {
                        heartbeat: *heartbeat,
                        members: members.clone(),
                        reply: false,
                    },
                );
                out.extend(o.events);
            }
        }
        steps.push(json!({
            "events": out.iter().map(event_json).collect::<Vec<_>>(),
            "progress": m.progress(),
            "degraded": m.is_degraded(),
        }));
    }
    let statuses = case
        .members
        .iter()
        .map(|&id| {
            let s = m.status(id).map_or(json!(null), |s| json!(status_name(s)));
            (id.to_string(), s)
        })
        .collect();
    Outcome {
        steps,
        statuses,
        progress: m.progress(),
        degraded: m.is_degraded(),
        incarnation: m.incarnation(),
    }
}

fn msg(from: WorkerId, heartbeat: u64, updates: Vec<Update>) -> Step {
    Step::Message {
        from,
        heartbeat,
        updates,
    }
}

fn beats(from: &[WorkerId], count: u64) -> Step {
    Step::Beats {
        from: from.to_vec(),
        count,
    }
}

fn beat_rounds(from: &[WorkerId], count: u64) -> Step {
    Step::BeatRounds {
        from: from.to_vec(),
        count,
    }
}

fn u(id: WorkerId, incarnation: u64, status: Status) -> Update {
    Update {
        id,
        incarnation,
        status,
        addr: addr(id),
        meta: Meta::new(),
        accuser: None,
    }
}

fn accuse(id: WorkerId, incarnation: u64, accuser: WorkerId) -> Update {
    Update {
        accuser: Some(accuser),
        ..u(id, incarnation, Status::Suspect)
    }
}

fn cases() -> Vec<Case> {
    let eight: Vec<WorkerId> = (2..=8).collect();
    let c = Config::default();
    let confirmed = c.suspicion_rounds(8);
    let alone = c.suspicion_rounds_after(8, 0);
    vec![
        Case {
            name: "a heartbeat is fresh once: repeated and older ones count nothing",
            members: vec![2, 3],
            steps: vec![
                msg(2, 5, vec![]),
                msg(2, 5, vec![]),
                msg(2, 4, vec![]),
                msg(2, 6, vec![]),
                msg(3, 1, vec![]),
            ],
        },
        Case {
            name: "messages from unknown and dead members are no progress",
            members: vec![2, 3],
            steps: vec![
                msg(9, 50, vec![]),
                msg(3, 1, vec![u(2, 0, Status::Dead)]),
                msg(2, 7, vec![]),
            ],
        },
        Case {
            name: "a confirmed suspicion: dead once enough rounds with fresh heartbeats passed, from enough members",
            members: eight.clone(),
            steps: vec![
                msg(3, 0, vec![accuse(2, 0, 3)]),
                msg(4, 0, vec![accuse(2, 0, 4)]),
                msg(5, 0, vec![accuse(2, 0, 5)]),
                Step::Rounds(20),
                beats(&[6], confirmed * 3),
                Step::Rounds(1),
                beat_rounds(&[6], confirmed * 2),
                beat_rounds(&[7, 8], 1),
            ],
        },
        Case {
            name: "the verdict waits for the others, not for rounds",
            members: eight.clone(),
            steps: vec![
                msg(3, 0, vec![accuse(2, 0, 3)]),
                msg(4, 0, vec![accuse(2, 0, 4)]),
                msg(5, 0, vec![accuse(2, 0, 5)]),
                Step::Rounds(200),
            ],
        },
        Case {
            name: "hearing from the suspect starts the count again",
            members: eight.clone(),
            steps: vec![
                msg(3, 0, vec![accuse(2, 0, 3)]),
                msg(4, 0, vec![accuse(2, 0, 4)]),
                msg(5, 0, vec![accuse(2, 0, 5)]),
                beat_rounds(&[6, 7, 8], confirmed - 1),
                msg(2, 9, vec![]),
                Step::Rounds(1),
                beat_rounds(&[6, 7, 8], confirmed - 1),
                beat_rounds(&[6, 7, 8], 1),
            ],
        },
        Case {
            name: "one accuser: the member checks the suspect itself, and gives no verdict while its checks stay inconclusive",
            members: eight.clone(),
            steps: vec![
                msg(3, 1, vec![accuse(2, 0, 3)]),
                beat_rounds(&[6, 7, 8], alone - 1),
                beat_rounds(&[6, 7, 8], 1),
                Step::Rounds(30),
            ],
        },
        Case {
            name: "a refutation with a higher incarnation ends the suspicion",
            members: eight.clone(),
            steps: vec![
                msg(3, 1, vec![accuse(2, 0, 3)]),
                msg(4, 1, vec![u(2, 1, Status::Alive)]),
                beat_rounds(&[6, 7, 8], alone),
            ],
        },
        Case {
            name: "accusations of an older incarnation, and alive news of the same one, change nothing",
            members: vec![2, 3, 4],
            steps: vec![
                msg(3, 1, vec![u(2, 3, Status::Alive)]),
                msg(3, 2, vec![accuse(2, 2, 3)]),
                msg(3, 3, vec![accuse(2, 3, 3)]),
                msg(4, 1, vec![u(2, 3, Status::Alive)]),
            ],
        },
        Case {
            name: "dead is final for its incarnation; a higher one brings the member back",
            members: vec![2, 3],
            steps: vec![
                msg(3, 1, vec![u(2, 0, Status::Dead)]),
                msg(3, 2, vec![u(2, 0, Status::Alive)]),
                msg(3, 3, vec![u(2, 1, Status::Alive)]),
                msg(3, 4, vec![u(2, 1, Status::Left)]),
            ],
        },
        Case {
            name: "a suspicion of this member is refuted with a higher incarnation",
            members: vec![2, 3],
            steps: vec![
                msg(2, 1, vec![accuse(ME, 0, 2)]),
                msg(3, 1, vec![u(ME, 1, Status::Dead)]),
            ],
        },
        Case {
            name: "a group of two: three missed direct probes, then four of the member's own rounds",
            members: vec![2],
            steps: vec![
                Step::Rounds(3),
                Step::Rounds(1),
                Step::Rounds(3),
                Step::Rounds(1),
            ],
        },
        Case {
            name: "two of five are lost at once: the two others that are left are witnesses enough",
            members: vec![2, 3, 4, 5],
            steps: vec![
                msg(
                    3,
                    0,
                    vec![accuse(2, 0, 3), accuse(2, 0, 4), accuse(2, 0, ME)],
                ),
                msg(
                    4,
                    0,
                    vec![accuse(5, 0, 3), accuse(5, 0, 4), accuse(5, 0, ME)],
                ),
                beat_rounds(&[3], c.suspicion_rounds(5)),
                beat_rounds(&[3, 4], 1),
            ],
        },
        Case {
            name: "a member that joins during a suspicion gives no verdict in the place of the first members",
            members: vec![2, 3],
            steps: vec![
                msg(3, 0, vec![accuse(2, 0, 3), accuse(2, 0, ME)]),
                msg(4, 1, vec![u(4, 0, Status::Alive)]),
                beat_rounds(&[4], 40),
            ],
        },
        Case {
            name: "a third accuser is missing in a group of four, until the member that did not accuse leaves",
            members: vec![2, 3, 4],
            steps: vec![
                msg(3, 0, vec![accuse(2, 0, 3), accuse(2, 0, ME)]),
                beat_rounds(&[3, 4], c.suspicion_rounds(4) + 1),
                msg(4, 9, vec![u(4, 0, Status::Left)]),
                Step::Rounds(1),
            ],
        },
        Case {
            name: "a suspect that this member first hears of now is in its view, suspected",
            members: vec![2, 3],
            steps: vec![msg(3, 1, vec![accuse(4, 0, 3)])],
        },
        Case {
            name: "a member whose first three probes nobody answers, neither target nor helper, is degraded, and accuses nobody",
            members: vec![2, 3, 4],
            steps: vec![Step::Rounds(6), Step::Rounds(1), Step::Rounds(40)],
        },
        Case {
            name: "a full list's dead record about a member held alive is a suspicion by its sender; gossip's verdicts are final",
            members: vec![2, 3, 4, 5],
            steps: vec![
                Step::List {
                    from: 3,
                    heartbeat: 1,
                    members: vec![u(2, 0, Status::Dead), u(3, 0, Status::Alive)],
                },
                msg(2, 1, vec![u(2, 1, Status::Alive)]),
                Step::List {
                    from: 3,
                    heartbeat: 2,
                    members: vec![u(2, 0, Status::Dead)],
                },
                msg(4, 1, vec![u(5, 0, Status::Dead)]),
            ],
        },
        Case {
            name: "a dead member's record is kept until the others made enough progress",
            members: vec![2, 3, 4],
            steps: vec![
                msg(3, 1, vec![u(2, 0, Status::Dead)]),
                Step::Rounds(300),
                beats(&[3, 4], c.tombstone_heartbeats / 2),
                Step::Rounds(1),
            ],
        },
    ]
}

fn case_json(case: &Case) -> Json {
    let o = run(case);
    let steps: Vec<Json> = case
        .steps
        .iter()
        .zip(&o.steps)
        .map(|(s, after)| {
            let mut j = step_json(s);
            j["then"] = after.clone();
            j
        })
        .collect();
    json!({
        "name": case.name,
        "members": case.members,
        "steps": steps,
        "after": {
            "statuses": o.statuses,
            "progress": o.progress,
            "degraded": o.degraded,
            "incarnation": o.incarnation,
        },
    })
}

fn generated() -> Json {
    let c = Config::default();
    json!({
        "about": concat!(
            "Membership verdicts (protocol section 9.2). Each case starts member 1 alone, with the default ",
            "configuration, and tells it of `members`, alive at incarnation 0, in one gossip message with ",
            "heartbeat 0. Then come the steps. `message`: a gossip message from `from` carrying `heartbeat` ",
            "and `updates`, each [id, incarnation, status] or, for a suspicion, [id, incarnation, \"suspect\", ",
            "accuser]. `beats`: `count` messages from each member of `from` in turn, each without updates and ",
            "with a fresh heartbeat (one above the largest that member sent before in the case). `beat_rounds`: ",
            "`count` rounds of member 1's own loop, each after one such message from each member of `from`; at ",
            "most one fresh heartbeat per round counts toward a verdict. `rounds`: ",
            "that many rounds of member 1's own loop; nobody answers its probes or requests. `list`: a full ",
            "list from `from` carrying `heartbeat` and `members`, updates as in `message`, that asks for no ",
            "list back; a dead record in it about a member held alive at the same or a lower incarnation ",
            "counts as a suspicion by `from`. Each step's ",
            "`then` gives the events member 1 reported during the step, in order, its count of fresh ",
            "heartbeats observed so far (`progress`) and whether it is degraded. `after` gives member 1's belief about each ",
            "member (null: forgotten), its count of fresh heartbeats (`progress`), whether it is degraded ",
            "and its own incarnation. Probe targets and helpers are chosen at random, so no case depends ",
            "on an answer to a probe."
        ),
        "config": {
            "suspicion_rounds_8": c.suspicion_rounds(8),
            "suspicion_rounds_8_unconfirmed": c.suspicion_rounds_after(8, 0),
            "confirmations": c.confirmations,
            "witnesses": c.witnesses,
            "degraded_probes": c.degraded_probes,
            "alone_misses": c.alone_misses,
            "tombstone_heartbeats": c.tombstone_heartbeats,
        },
        "cases": cases().iter().map(case_json).collect::<Vec<_>>(),
    })
}

#[test]
#[ignore = "writes spec/vectors/membership.json"]
fn generate_vectors() {
    let text = serde_json::to_string_pretty(&generated()).unwrap() + "\n";
    std::fs::write(vectors_path(), text).unwrap();
}

#[test]
fn verdicts_match_the_vectors() {
    let file: Json = serde_json::from_str(
        &std::fs::read_to_string(vectors_path()).expect("spec/vectors/membership.json"),
    )
    .unwrap();
    let cases = file["cases"].as_array().unwrap();
    assert_eq!(cases.len(), self::cases().len());
    for j in cases {
        // Replay the case as the file states it.
        let case = Case {
            name: "",
            members: j["members"]
                .as_array()
                .unwrap()
                .iter()
                .map(|x| x.as_u64().unwrap())
                .collect(),
            steps: j["steps"].as_array().unwrap().iter().map(step_of).collect(),
        };
        let o = run(&case);
        let name = j["name"].as_str().unwrap();
        let steps = j["steps"].as_array().unwrap();
        assert_eq!(steps.len(), o.steps.len(), "{name}");
        for (i, (step, after)) in steps.iter().zip(&o.steps).enumerate() {
            assert_eq!(&step["then"], after, "{name}, step {i}");
        }
        let after = &j["after"];
        assert_eq!(after["statuses"], json!(o.statuses), "{name}");
        assert_eq!(after["progress"], json!(o.progress), "{name}");
        assert_eq!(after["degraded"], json!(o.degraded), "{name}");
        assert_eq!(after["incarnation"], json!(o.incarnation), "{name}");
    }
    // And the file is what the generator writes now.
    assert_eq!(file, generated(), "regenerate spec/vectors/membership.json");
}
