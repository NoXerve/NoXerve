//! Checks the decisions of a join against `spec/vectors/join.json` (see
//! `spec/vectors/README.md`): what a start does once the reports of the
//! starts it reaches are known, with stored membership of its group and
//! without (protocol.md, sections 2.5 and 9.7).
//!
//! `cargo test -p noxerve-runtime --lib -- --ignored machines::join::vectors::generate_vectors`
//! writes the file again from the current code.

use std::path::PathBuf;

use serde_json::{Value as Json, json};

use super::model::{config, report, start};
use super::*;

fn vectors_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../spec/vectors/join.json")
}

/// What one address answers each time it is asked.
#[derive(Clone)]
enum Answer {
    /// Nothing: the link closes, or nobody listens.
    Silent,
    /// That the worker there joins itself, with these reports, its own
    /// first.
    Joining(Vec<Report>),
}

/// One case: the start, its founding, whether it holds stored membership
/// of its group, and what each of its addresses answers.
struct Case {
    name: &'static str,
    worker: u64,
    founding: Founding,
    stored: bool,
    /// The members of its record that it was not given, by worker id: the
    /// last of its addresses, which the census alone asks.
    record: Vec<u64>,
    answers: Vec<Answer>,
}

/// The report of worker `worker`'s first start, number 1, that depends on
/// `on` and says that it resumes if `resumes`.
fn of(worker: u64, on: &[u64], resumes: bool) -> Report {
    Report {
        resumes,
        ..report(worker, 1, Some(on))
    }
}

fn cases() -> Vec<Case> {
    use Answer::{Joining, Silent};
    use Founding::{Fail, Found, Wait};
    let case = |name, worker, founding, stored, answers| Case {
        name,
        worker,
        founding,
        stored,
        record: Vec::new(),
        answers,
    };
    let depends = || Joining(vec![of(2, &[1], false)]);
    let resumer = || Joining(vec![of(2, &[1], true)]);
    vec![
        case(
            "with stored membership, set to fail: a start that depends on it is its only address, and it resumes",
            1,
            Fail,
            true,
            vec![depends()],
        ),
        case(
            "with stored membership, set to wait: it resumes",
            1,
            Wait,
            true,
            vec![depends()],
        ),
        case(
            "with stored membership, set to found: it resumes",
            1,
            Found,
            true,
            vec![depends()],
        ),
        case(
            "without stored membership, set to fail: it fails",
            1,
            Fail,
            false,
            vec![depends()],
        ),
        case(
            "without stored membership, set to fail, and the start it reaches resumes: it waits",
            1,
            Fail,
            false,
            vec![resumer()],
        ),
        case(
            "set to found, and a start of a larger worker id resumes: it gives way",
            1,
            Found,
            false,
            vec![resumer()],
        ),
        case(
            "with stored membership, and the start of a larger worker id resumes as well: the smaller waits for it to give way",
            1,
            Fail,
            true,
            vec![resumer()],
        ),
        case(
            "with stored membership, and the start of a smaller worker id resumes as well: it gives way",
            3,
            Fail,
            true,
            vec![Joining(vec![of(2, &[3], true)])],
        ),
        case(
            "with stored membership, and a start of its set that does not depend on it: it waits",
            1,
            Fail,
            true,
            vec![Joining(vec![of(2, &[], false)])],
        ),
        case(
            "with stored membership, and nobody answers: it waits, and does not fail",
            1,
            Fail,
            true,
            vec![Silent],
        ),
        case(
            "with stored membership, set to found, and nobody depends on it: it founds, with the seed of its record",
            1,
            Found,
            true,
            vec![Silent],
        ),
        Case {
            record: vec![2],
            ..case(
                "with stored membership, and its record holds worker 2, which holds it too, ranks after it and does not claim: its census asks 2, and it resumes",
                1,
                Fail,
                true,
                vec![Joining(vec![Report {
                    holds: true,
                    ..of(2, &[1], false)
                }])],
            )
        },
        Case {
            record: vec![1],
            ..case(
                "with stored membership, and its record holds worker 1, which holds it too, ranks first and resumes: it follows 1, and waits for it",
                2,
                Fail,
                true,
                vec![Joining(vec![Report {
                    holds: true,
                    on: None,
                    ..of(1, &[], true)
                }])],
            )
        },
    ]
}

/// The most times the start asks before a case stops: one that waits asks
/// for ever.
const ASKS: usize = 100;

/// Runs `case`: the output that ends the join, if one does, and the
/// start's own report then.
fn decide(case: &Case) -> (Option<Output>, Report) {
    let given = case.answers.len() - case.record.len();
    let config = Config {
        stored: case.stored,
        record: (case.record.iter().enumerate())
            .map(|(i, &w)| (given + i, w))
            .collect(),
        given,
        ..config(case.worker, case.founding)
    };
    let mut join = Join::new(config, (0..case.answers.len()).collect());
    let (mut asked, mut inputs) = (0, VecDeque::from([Input::Start]));
    while let Some(input) = inputs.pop_front() {
        let mut out = Vec::new();
        join.step(input, &mut out);
        for o in out {
            match o {
                Output::Ask(at) if asked < ASKS => {
                    asked += 1;
                    inputs.push_back(match &case.answers[at] {
                        Answer::Silent => Input::Unanswered(at, "no answer".into()),
                        Answer::Joining(reports) => Input::Joining {
                            at,
                            from: reports[0].of,
                            reports: reports.clone(),
                        },
                    });
                }
                Output::Pause(at) => inputs.push_back(Input::Paused(at)),
                Output::Ask(_) | Output::Drop(_) | Output::Answer(..) | Output::Waits(_) => {}
                end => return (Some(end), join.report.clone()),
            }
        }
    }
    (None, join.report.clone())
}

fn founding(founding: Founding) -> &'static str {
    match founding {
        Founding::Fail => "fail",
        Founding::Wait => "wait",
        Founding::Found => "found",
    }
}

fn end(output: Option<Output>) -> Json {
    match output {
        None => Json::Null,
        Some(Output::Resumed) => "resumed".into(),
        Some(Output::Found) => "found".into(),
        Some(Output::Joined(at)) => json!({ "joined": at }),
        Some(Output::Unreachable(_)) => "unreachable".into(),
        Some(Output::Refused(at)) => json!({ "refused": at }),
        Some(o) => panic!("{o:?} ends no join"),
    }
}

fn generated() -> Json {
    let cases = cases();
    let cases = cases.iter().map(|case| {
        let (output, own) = decide(case);
        let answers = case.answers.iter().map(|a| match a {
            Answer::Silent => Json::Null,
            Answer::Joining(reports) => serde_json::to_value(reports).unwrap(),
        });
        json!({
            "name": case.name,
            "start": start(case.worker, 1),
            "founding": founding(case.founding),
            "stored": case.stored,
            "record": case.record,
            "answers": answers.collect::<Vec<_>>(),
            "end": end(output),
            "founds": own.founds,
            "resumes": own.resumes,
        })
    });
    json!({
        "about": "The decisions of a start that joins (docs/protocol.md, sections 2.5 and 9.7). Each case is a start, its founding (`fail`, `wait` or `found`), whether its data directory holds stored membership of its group (`stored`), the members of its record it was not given (`record`, by worker id: its last addresses, which its census alone asks), and what each of its addresses answers each time it is asked: nothing (null), or `joining` with these reports, the answering start's own first, in the fields of the `joining` frame. `end` is what the start does once nothing more comes: `resumed` its group, `found` a group, `unreachable` (its join fails), `joined` or `refused` at an address, or null, when it waits. `founds` and `resumes` are what its own report says then. A report names the starts that can still admit its start (`on`); a set of starts is closed once each one's report is known and names only starts of the set; `holds` says that a start holds stored membership of its group. The group's seed is `model` (hex 6d6f64656c). `heaps`: the starts of a group that resume, ordered by rank, the draw `resume-rank` at the worker id (docs/protocol.md, section 6.10), then by worker id, each with its parent, the start at (place - 1) / 2.",
        "cases": cases.collect::<Vec<_>>(),
        "heaps": [heap(b"lab", &(1..=9).collect::<Vec<_>>())],
    })
}

/// The heap of the starts of `workers` that resume the group whose seed is
/// `seed`: by rank, then worker id, each with its parent.
fn heap(seed: &[u8], workers: &[u64]) -> Json {
    let mut heap: Vec<(u64, u64)> = (workers.iter())
        .map(|&w| (resume_rank(seed, w), w))
        .collect();
    heap.sort_unstable();
    let entries = heap.iter().enumerate().map(|(p, &(rank, worker))| {
        json!({
            "worker": worker,
            "rank": format!("{rank:016x}"),
            "parent": (p > 0).then(|| heap[(p - 1) / 2].1),
        })
    });
    json!({
        "seed": seed.iter().map(|b| format!("{b:02x}")).collect::<String>(),
        "heap": entries.collect::<Vec<_>>(),
    })
}

#[test]
fn vectors_match() {
    let text = std::fs::read_to_string(vectors_path()).expect("spec/vectors/join.json");
    let file: Json = serde_json::from_str(&text).unwrap();
    let generated = generated();
    assert!(
        file == generated,
        "regenerate spec/vectors/join.json; the code gives:\n{}",
        serde_json::to_string_pretty(&generated).unwrap()
    );
}

#[test]
#[ignore = "generates spec/vectors/join.json"]
fn generate_vectors() {
    let text = serde_json::to_string_pretty(&generated()).unwrap() + "\n";
    std::fs::write(vectors_path(), text).unwrap();
}
