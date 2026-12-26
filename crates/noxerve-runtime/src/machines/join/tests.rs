//! Unit tests of the `join` state machine.

use super::model::{config, report, silent, start, step};
use super::*;
use crate::wire::MAX_REPORTS;

/// Runs a join that nobody else asks, over `n` addresses whose workers
/// answer by `answer`: the addresses asked, and the last output. A worker
/// that only waits ends after 100 asks, without one.
fn run(
    n: usize,
    founding: Founding,
    mut answer: impl FnMut(usize) -> Input,
) -> (Vec<usize>, Option<Output>) {
    let mut join = Join::new(config(1, founding), (0..n).collect());
    let mut asked = Vec::new();
    let mut inputs = VecDeque::from([Input::Start]);
    while let Some(input) = inputs.pop_front() {
        for o in step(&mut join, input) {
            match o {
                Output::Ask(i) => {
                    asked.push(i);
                    if asked.len() > 100 {
                        return (asked, None);
                    }
                    inputs.push_back(answer(i));
                }
                Output::Pause(i) => inputs.push_back(Input::Paused(i)),
                end => return (asked, Some(end)),
            }
        }
    }
    (asked, None)
}

#[test]
fn a_join_nobody_answers_ends_after_every_address_had_its_attempts() {
    let (asked, end) = run(2, Founding::Fail, silent);
    assert_eq!(asked, [0, 1, 0, 1, 0, 1]);
    let why = "no answer".to_string();
    assert_eq!(
        end,
        Some(Output::Unreachable(vec![(0, why.clone()), (1, why)]))
    );
    assert_eq!(
        run(2, Founding::Found, silent),
        (vec![0, 1, 0, 1, 0, 1], Some(Output::Found))
    );
    // A worker set to wait keeps asking.
    let (asked, end) = run(2, Founding::Wait, silent);
    assert_eq!((asked.len(), end), (101, None));
    // Without an address, nobody can admit the worker.
    assert_eq!(
        run(0, Founding::Found, silent),
        (vec![], Some(Output::Found))
    );
}

#[test]
fn a_refusal_settles_its_address_and_a_denial_the_join() {
    let answer = |i| match i {
        0 => Input::Refused {
            at: 0,
            denied: false,
        },
        _ => silent(i),
    };
    let (asked, end) = run(2, Founding::Fail, answer);
    assert_eq!(asked, [0, 1, 0, 1, 0, 1]);
    assert_eq!(end, Some(Output::Refused(0)));
    assert_eq!(run(2, Founding::Found, answer).1, Some(Output::Found));
    for founding in [Founding::Fail, Founding::Wait, Founding::Found] {
        let (_, end) = run(2, founding, |at| Input::Refused { at, denied: true });
        assert_eq!(end, Some(Output::Refused(0)));
    }
}

#[test]
fn a_member_that_answers_a_later_attempt_admits() {
    let mut left = 5;
    let (asked, end) = run(3, Founding::Found, |i| {
        left -= 1;
        if left == 0 {
            Input::Admitted(i)
        } else {
            silent(i)
        }
    });
    assert_eq!((asked.len(), end), (6, Some(Output::Joined(1))));
}

#[test]
fn only_a_few_addresses_are_asked_at_once() {
    let mut join = Join::new(config(1, Founding::Found), (0..20).collect());
    let asks = |out: &[Output]| {
        out.iter()
            .filter_map(|o| match o {
                Output::Ask(i) => Some(*i),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        asks(&step(&mut join, Input::Start)),
        (0..ASKS).collect::<Vec<_>>()
    );
    // One that answers that it is joining makes place for the next, and
    // so does one that does not answer.
    let joining = Input::Joining {
        at: 3,
        from: start(4, 1),
        reports: vec![report(4, 1, None)],
    };
    assert_eq!(asks(&step(&mut join, joining)), [ASKS]);
    assert_eq!(asks(&step(&mut join, silent(0))), [ASKS + 1]);
}

#[test]
fn a_worker_tells_those_that_ask_what_it_depends_on() {
    let mut join = Join::new(config(1, Founding::Wait), vec![0, 1]);
    let me = |number, on| report(1, number, on);
    assert_eq!(
        step(&mut join, Input::Asked(7, None)),
        [Output::Answer(7, vec![me(1, None)])]
    );
    step(&mut join, Input::Start);
    step(&mut join, silent(1));
    step(&mut join, Input::Paused(1));
    step(&mut join, silent(1));
    step(&mut join, Input::Paused(1));
    step(&mut join, silent(1));
    // Every address is settled or joining: it passes on what it knows.
    let joining = |reports| Input::Joining {
        at: 0,
        from: start(2, 1),
        reports,
    };
    assert_eq!(
        step(&mut join, joining(vec![report(2, 4, Some(&[3]))])),
        [Output::Answer(
            7,
            vec![me(2, Some(&[2])), report(2, 4, Some(&[3]))]
        )]
    );
    // Only what changed goes out, and an older report changes nothing.
    assert_eq!(
        step(
            &mut join,
            joining(vec![report(2, 3, None), report(3, 1, Some(&[]))])
        ),
        [Output::Answer(7, vec![report(3, 1, Some(&[]))])]
    );
    assert_eq!(step(&mut join, joining(vec![report(2, 4, None)])), []);
    // A link that closed leaves the address open again, and its reports
    // with it.
    assert_eq!(
        step(&mut join, silent(0)),
        [Output::Pause(0), Output::Answer(7, vec![me(3, None)])]
    );
}

#[test]
fn beyond_the_bound_a_worker_reports_that_anyone_may_admit_it() {
    let mut join = Join::new(config(1, Founding::Wait), vec![0, 1]);
    step(&mut join, Input::Asked(7, None));
    step(&mut join, Input::Start);
    // Two workers, each of which depends on many that the other does not.
    let many = |from: u64| -> Vec<Report> {
        let on: Vec<u64> = (1..=MAX_REPORTS as u64 / 2)
            .map(|n| from * 1000 + n)
            .collect();
        on.iter()
            .map(|&w| report(w, 1, Some(&[])))
            .chain([report(from, 1, Some(&on))])
            .collect()
    };
    let joining = |at: usize| Input::Joining {
        at,
        from: start(at as u64 + 2, 1),
        reports: many(at as u64 + 2),
    };
    step(&mut join, joining(0));
    assert_eq!(step(&mut join, joining(1)), []);
    assert_eq!(join.report.on, None);
    // A link that carries more than the bound is closed.
    let mut too_many = many(2);
    too_many.extend(many(3));
    too_many.push(report(2, 2, Some(&[3])));
    let mut on: Vec<u64> = (1..=MAX_REPORTS as u64 / 2).map(|n| 2000 + n).collect();
    on.push(3);
    too_many.push(report(2, 3, Some(&on)));
    let out = step(
        &mut join,
        Input::Joining {
            at: 0,
            from: start(2, 1),
            reports: too_many,
        },
    );
    assert_eq!(out[..2], [Output::Drop(0), Output::Pause(0)]);
}

/// After a raise, an admission counts only once every request made before
/// it has been answered or its link closed: another member may know a
/// still later start, and its refusal raises the start again. A request
/// that is late is waited for; its answer to the start before admits
/// nothing.
#[test]
fn an_admission_after_a_raise_waits_for_the_requests_made_before() {
    let raised = |at, count: u64| Input::Raised {
        at: Some(at),
        incarnation: count << 32,
    };
    let joined = |out: &[Output]| out.iter().any(|o| matches!(o, Output::Joined(_)));
    let mut join = Join::new(config(1, Founding::Fail), vec![0, 1]);
    assert_eq!(
        step(&mut join, Input::Start),
        [Output::Ask(0), Output::Ask(1)]
    );
    // Address 0 knows a later start; address 1 has not answered yet.
    let out = step(&mut join, raised(0, 2));
    assert!(out.contains(&Output::Ask(0)) && !out.contains(&Output::Drop(1)));
    assert!(!joined(&step(&mut join, Input::Admitted(0))));
    assert!(!joined(&step(&mut join, Input::Late(1))));
    // Address 1 knew a still later start: the admission of the start
    // before counts for nothing.
    let out = step(&mut join, raised(1, 3));
    assert!(out.contains(&Output::Ask(0)) && out.contains(&Output::Ask(1)));
    assert!(joined(&step(&mut join, Input::Admitted(1))));

    // An answer to the start before admits nothing; a closed link ends
    // the wait.
    let mut join = Join::new(config(1, Founding::Fail), vec![0, 1]);
    step(&mut join, Input::Start);
    step(&mut join, raised(0, 2));
    let out = step(&mut join, Input::Admitted(1));
    assert!(!joined(&out) && out.contains(&Output::Drop(1)));
    let mut join = Join::new(config(1, Founding::Fail), vec![0, 1]);
    step(&mut join, Input::Start);
    step(&mut join, raised(0, 2));
    step(&mut join, Input::Admitted(0));
    let out = step(&mut join, Input::Unanswered(1, "the link closed".into()));
    assert!(out.contains(&Output::Joined(0)));
}

/// An admission in hand, or a request whose answer it waits for, keeps
/// the join going, however settled their addresses were: B admits while C,
/// asked before a raise, has not answered, and A, which raised the start,
/// went down. The join neither fails nor founds, its report says that it
/// may still be admitted, and it joins through B once C answers.
#[test]
fn a_join_with_an_admission_in_hand_does_not_end_otherwise() {
    let ended = |o: &Output| {
        matches!(
            o,
            Output::Joined(_) | Output::Found | Output::Unreachable(_) | Output::Refused(_)
        )
    };
    for founding in [Founding::Fail, Founding::Found] {
        let (a, b, c) = (0, 1, 2);
        let mut join = Join::new(config(1, founding), vec![a, b, c]);
        let mut out = step(&mut join, Input::Asked(7, None));
        out.extend(step(&mut join, Input::Start));
        // Attempts that get no answer, up to the pause after the last.
        let attempts = |join: &mut Join, at: usize, out: &mut Vec<Output>| {
            out.extend(step(join, silent(at)));
            for _ in 1..ATTEMPTS {
                out.extend(step(join, Input::Paused(at)));
                out.extend(step(join, silent(at)));
            }
        };
        // B and C are down, and settled; C is asked again, and goes silent.
        attempts(&mut join, b, &mut out);
        attempts(&mut join, c, &mut out);
        out.extend(step(&mut join, Input::Paused(c)));
        // A knows a later start, and then goes down.
        let raised = Input::Raised {
            at: Some(a),
            incarnation: 2 << 32,
        };
        out.extend(step(&mut join, raised));
        attempts(&mut join, a, &mut out);
        assert!(!out.iter().any(ended), "{founding:?}: {out:?}");
        // B comes back, is asked as the later start, and admits it.
        out.extend(step(&mut join, Input::Paused(b)));
        assert_eq!(out.last(), Some(&Output::Ask(b)), "{founding:?}");
        out.extend(step(&mut join, Input::Admitted(b)));
        assert!(!out.iter().any(ended), "{founding:?}: {out:?}");
        assert_eq!(join.report.on, None, "{founding:?}");
        let out = step(&mut join, silent(c));
        assert!(out.contains(&Output::Joined(b)), "{founding:?}: {out:?}");
    }
}

/// A current request that is late is given up as an attempt without an
/// answer: its link is closed, and the address is asked again after a
/// pause.
#[test]
fn a_late_current_request_counts_as_an_attempt_without_an_answer() {
    let mut join = Join::new(config(1, Founding::Fail), vec![0, 1]);
    step(&mut join, Input::Start);
    assert_eq!(
        step(&mut join, Input::Late(0)),
        [Output::Drop(0), Output::Pause(0)]
    );
    assert_eq!(join.addresses[0].failed, 1);
    assert_eq!(join.addresses[0].why, "no answer");
    // An answer on the link closed counts for nothing.
    assert_eq!(step(&mut join, Input::Admitted(0)), []);
    assert_eq!(step(&mut join, Input::Paused(0)), [Output::Ask(0)]);
}

#[test]
fn a_worker_whose_admitter_is_gone_joins_again_and_goes_on_telling_those_that_asked() {
    let mut join = Join::new(config(1, Founding::Wait), vec![0, 1]);
    let me = |number, on| report(1, number, on);
    step(&mut join, Input::Asked(7, None));
    assert_eq!(
        step(&mut join, Input::Start),
        [Output::Ask(0), Output::Ask(1)]
    );
    assert_eq!(step(&mut join, Input::Admitted(1)), [Output::Joined(1)]);
    // Admitted, and not in the group yet: nothing comes but its asks.
    assert_eq!(step(&mut join, Input::Paused(0)), []);
    assert_eq!(
        step(&mut join, Input::Again(None)),
        [Output::Ask(0), Output::Ask(1)]
    );
    // Both answer that they are joining: it says what it depends on, past
    // what it said before.
    let joining = |at, worker| Input::Joining {
        at,
        from: start(worker, 1),
        reports: vec![report(worker, 1, Some(&[]))],
    };
    step(&mut join, joining(0, 2));
    assert_eq!(
        step(&mut join, joining(1, 3)),
        [Output::Answer(
            7,
            vec![
                me(2, Some(&[2, 3])),
                report(2, 1, Some(&[])),
                report(3, 1, Some(&[])),
            ]
        )]
    );
    // Admitted again: anyone may admit it, and once more its admitter
    // may be gone.
    assert_eq!(
        step(&mut join, Input::Admitted(0)),
        [Output::Joined(0), Output::Answer(7, vec![me(3, None)])]
    );
    assert_eq!(
        step(&mut join, Input::Again(None)),
        [Output::Ask(0), Output::Ask(1)]
    );
}

/// A worker that a member told that its admitter's start is gone joins
/// again and keeps that start's address: no silence settles it, so it
/// neither fails nor founds by it, and tells those that ask that anyone
/// may still admit it. A refusal there settles it.
#[test]
fn a_worker_that_joins_again_on_a_members_word_keeps_its_admitters_address() {
    let mut join = Join::new(config(1, Founding::Fail), vec![0, 1]);
    step(&mut join, Input::Asked(7, None));
    step(&mut join, Input::Start);
    assert_eq!(step(&mut join, Input::Admitted(0)), [Output::Joined(0)]);
    assert_eq!(
        step(&mut join, Input::Again(Some(0))),
        [Output::Ask(0), Output::Ask(1)]
    );
    let ends = |o: &Output| matches!(o, Output::Refused(_) | Output::Unreachable(_));
    for _ in 0..2 * ATTEMPTS {
        for at in [0, 1] {
            assert!(!step(&mut join, silent(at)).iter().any(ends));
            assert!(!step(&mut join, Input::Paused(at)).iter().any(ends));
        }
    }
    assert!(!join.is_settled(0) && join.is_settled(1));
    assert_eq!(join.report.on, None, "anyone may still admit it");
    assert_eq!(
        step(
            &mut join,
            Input::Refused {
                at: 0,
                denied: false
            }
        ),
        [Output::Pause(0), Output::Refused(0)]
    );
}

/// Worker 1, set to `founding` and holding stored membership of its group
/// if `stored`, joins through one address, whose worker 2 answers that it
/// joins, depends on 1, and resumes if `resumes`: the outputs after it.
fn beside(founding: Founding, stored: bool, resumes: bool) -> Vec<Output> {
    let config = Config {
        stored,
        ..config(1, founding)
    };
    let mut join = Join::new(config, vec![0]);
    step(&mut join, Input::Start);
    let reports = vec![Report {
        resumes,
        ..report(2, 1, Some(&[1]))
    }];
    let joining = Input::Joining {
        at: 0,
        from: start(2, 1),
        reports,
    };
    step(&mut join, joining)
}

fn ends(out: &[Output]) -> Option<&Output> {
    out.iter().find(|o| {
        matches!(
            o,
            Output::Joined(_)
                | Output::Found
                | Output::Resumed
                | Output::Unreachable(_)
                | Output::Refused(_)
        )
    })
}

/// A start that holds stored membership of its group resumes it once its
/// set is closed and a start of it depends on it, whatever its founding;
/// one without fails, waits or founds by its founding, as before.
#[test]
fn a_start_with_stored_membership_resumes_its_group_with_a_start_that_depends_on_it() {
    for founding in [Founding::Fail, Founding::Wait, Founding::Found] {
        let out = beside(founding, true, false);
        assert_eq!(ends(&out), Some(&Output::Resumed), "{founding:?}");
    }
    let out = beside(Founding::Fail, false, false);
    assert!(
        matches!(ends(&out), Some(Output::Unreachable(_))),
        "{out:?}"
    );
    assert_eq!(ends(&beside(Founding::Wait, false, false)), None);
    let out = beside(Founding::Found, false, false);
    assert_eq!(ends(&out), Some(&Output::Found));
}

/// A start set to fail does not fail while a start of its set resumes: it
/// waits to be admitted by it. One set to found gives way to it, though its
/// worker id is the smaller: a resumer ranks before every founder. Of two
/// resumers that depend on each other, the one of the larger worker id
/// gives way, and the other resumes once it hears so.
#[test]
fn a_resumer_ranks_before_founders_and_the_smaller_of_two_resumes() {
    assert_eq!(ends(&beside(Founding::Fail, false, true)), None);
    assert_eq!(ends(&beside(Founding::Found, false, true)), None);
    // Worker 1 waits while worker 2 says that it resumes, and resumes once
    // 2 says that it gave way.
    let stored = |worker| Config {
        stored: true,
        ..config(worker, Founding::Fail)
    };
    let mut join = Join::new(stored(1), vec![0]);
    step(&mut join, Input::Start);
    let joining = |number, resumes| Input::Joining {
        at: 0,
        from: start(2, 1),
        reports: vec![Report {
            resumes,
            ..report(2, number, Some(&[1]))
        }],
    };
    assert_eq!(ends(&step(&mut join, joining(1, true))), None);
    let out = step(&mut join, joining(2, false));
    assert_eq!(ends(&out), Some(&Output::Resumed));
    // Worker 2 hears worker 1 resume, and gives way.
    let mut join = Join::new(stored(2), vec![0]);
    step(&mut join, Input::Start);
    let joining = Input::Joining {
        at: 0,
        from: start(1, 1),
        reports: vec![Report {
            resumes: true,
            ..report(1, 1, Some(&[2]))
        }],
    };
    assert_eq!(ends(&step(&mut join, joining)), None);
    assert_eq!(join.yields.map(|(_, s)| s), Some(start(1, 1)));
}

/// A start that holds stored membership of its group, and whose set holds
/// no start that depends on it, neither resumes nor fails: it waits, until
/// the program forces it.
#[test]
fn a_start_with_stored_membership_and_nobody_that_depends_on_it_waits() {
    let config = Config {
        stored: true,
        ..config(1, Founding::Fail)
    };
    let mut join = Join::new(config, vec![0, 1]);
    let (asked, end) = {
        let mut asked = 0;
        let mut inputs = VecDeque::from([Input::Start]);
        let mut end = None;
        while let Some(input) = inputs.pop_front() {
            for o in step(&mut join, input) {
                match o {
                    Output::Ask(i) if asked < 100 => {
                        asked += 1;
                        inputs.push_back(silent(i));
                    }
                    Output::Pause(i) => inputs.push_back(Input::Paused(i)),
                    Output::Ask(_) | Output::Drop(_) | Output::Answer(..) | Output::Waits(_) => {}
                    o => end = Some(o),
                }
            }
        }
        (asked, end)
    };
    assert_eq!((asked > 0, end), (true, None));
    // Forced, it resumes.
    assert_eq!(ends(&step(&mut join, Input::Force)), Some(&Output::Resumed));
}

/// Of two starts that hold stored membership, the one of the smaller rank
/// ranks first, whatever their worker ids: in the group whose seed is
/// [`model::SEED`], worker 3 ranks before 1, 2 and 0. A give-way to a
/// resumer lapses once a later start of it is known.
#[test]
fn the_smaller_rank_resumes_first_and_a_give_way_to_a_passed_one_lapses() {
    let order: Vec<u64> = {
        let mut workers: Vec<u64> = (0..4).collect();
        workers.sort_by_key(|&w| (resume_rank(model::SEED, w), w));
        workers
    };
    assert_eq!(order, [3, 1, 2, 0]);
    let stored = |worker| Config {
        stored: true,
        ..config(worker, Founding::Fail)
    };
    let joining = |incarnation, number| Input::Joining {
        at: 0,
        from: start(3, incarnation),
        reports: vec![Report {
            of: start(3, incarnation),
            resumes: true,
            holds: true,
            ..report(3, number, Some(&[1]))
        }],
    };
    // 3 ranks first: 1 gives way to it.
    let mut join = Join::new(stored(1), vec![0]);
    step(&mut join, Input::Start);
    assert_eq!(ends(&step(&mut join, joining(1, 1))), None);
    assert_eq!(join.yields.map(|(_, s)| s), Some(start(3, 1)));
    assert!(!join.report.resumes);
    // A later start of 3 answers at that address, and has lost its state:
    // the give-way lapses, and 1 resumes with it.
    let out = step(
        &mut join,
        Input::Joining {
            at: 0,
            from: start(3, 2),
            reports: vec![Report {
                of: start(3, 2),
                ..report(3, 1, Some(&[1]))
            }],
        },
    );
    assert_eq!(ends(&out), Some(&Output::Resumed));
    // 0 ranks after 3: it gives way too, though its worker id is the
    // smaller.
    let mut join = Join::new(stored(0), vec![0]);
    step(&mut join, Input::Start);
    assert_eq!(ends(&step(&mut join, joining(1, 1))), None);
    assert_eq!(join.yields.map(|(_, s)| s), Some(start(3, 1)));
}

/// The census of the record: a start that holds stored membership asks
/// its parent in the heap of its record first, and follows it if it holds
/// the group's state too. The first of the record asks every other member
/// and claims meanwhile; the link of one that holds the state and does not
/// claim is dropped once it answered, and the first resumes once every
/// member answered.
#[test]
fn the_census_follows_the_parent_and_the_first_asks_every_member() {
    let asks = |out: &[Output]| {
        out.iter()
            .filter_map(|o| match o {
                Output::Ask(i) => Some(*i),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let answer = |at, worker, holds| Input::Joining {
        at,
        from: start(worker, 1),
        reports: vec![Report {
            holds,
            ..report(worker, 1, None)
        }],
    };
    // The record of each of workers 0 to 3 holds the other three, at
    // addresses 0, 1 and 2 in the order of their ids: the heap is 3, 1, 2,
    // 0, and the parent of 0 is 1, at its address 0.
    let record = |me: u64| Config {
        stored: true,
        record: (0..4u64).filter(|&w| w != me).enumerate().collect(),
        given: 0,
        ..config(me, Founding::Fail)
    };
    let mut join = Join::new(record(0), vec![0, 1, 2]);
    assert_eq!(asks(&step(&mut join, Input::Start)), [0]);
    assert!(!join.report.resumes);
    step(&mut join, answer(0, 1, true));
    assert!(join.follows());
    // Worker 3 is the first: it asks the whole record, by rank, and claims
    // meanwhile.
    let mut join = Join::new(record(3), vec![0, 1, 2]);
    assert_eq!(asks(&step(&mut join, Input::Start)), [1, 2, 0]);
    assert!(join.report.resumes);
    let out = step(&mut join, answer(0, 0, true));
    assert!(out.contains(&Output::Drop(0)), "{out:?}");
    step(&mut join, answer(1, 1, false));
    let out = step(&mut join, answer(2, 2, true));
    assert_eq!(ends(&out), Some(&Output::Resumed));
}

/// A start that holds stored membership, whose record does not hold a
/// worker that asks it and holds the group's state too, counts that worker
/// in its census from then on, at the address its hello named: one of a
/// smaller rank is followed, not resumed past.
#[test]
fn a_holder_the_record_does_not_hold_is_counted_once_it_asks() {
    let config = Config {
        stored: true,
        given: 0,
        ..config(1, Founding::Fail)
    };
    let mut join = Join::new(config, vec![]);
    step(&mut join, Input::Start);
    assert!(join.report.resumes);
    // 3 ranks first, and asks: 1 asks it at its new address 0.
    let holder = Holder {
        worker: 3,
        at: Some(0),
    };
    let out = step(&mut join, Input::Asked(7, Some(holder)));
    assert!(out.contains(&Output::Ask(0)), "{out:?}");
    assert!(!join.report.resumes);
    let out = step(
        &mut join,
        Input::Joining {
            at: 0,
            from: start(3, 1),
            reports: vec![Report {
                holds: true,
                resumes: true,
                ..report(3, 1, None)
            }],
        },
    );
    assert_eq!(ends(&out), None);
    assert!(join.follows());
}

/// A give-way to a resumer lapses once its address is settled without it,
/// as when it stopped for good: the start resumes with the one that
/// depends on it. Planted, the give-way holds, and it waits for ever.
#[test]
fn a_give_way_to_a_resumer_that_goes_silent_lapses() {
    for (rule, resumes) in [(model::Rule::Closed, true), (model::Rule::Sticky, false)] {
        let config = Config {
            stored: true,
            rule,
            ..config(0, Founding::Fail)
        };
        let mut join = Join::new(config, vec![0, 1]);
        // Worker 1 ranks before 0.
        let first = Report {
            resumes: true,
            ..report(1, 1, Some(&[0]))
        };
        let answers = [
            (start(1, 1), vec![first]),
            (start(2, 1), vec![report(2, 1, Some(&[0]))]),
        ];
        let mut inputs = VecDeque::from([Input::Start]);
        let (mut gave_way, mut end, mut asked, mut stopped) = (false, None, 0, false);
        // Once nothing else comes, the resumer stops for good: the link of
        // its address, 0, drops.
        while let Some(input) = inputs.pop_front().or_else(|| {
            let stops = gave_way && !stopped;
            stopped |= stops;
            stops.then(|| silent(0))
        }) {
            for o in step(&mut join, input) {
                match o {
                    // The first answer of each, and none from address 0 after.
                    Output::Ask(i) if asked < 100 => {
                        asked += 1;
                        inputs.push_back(match (i, stopped) {
                            (0, true) => silent(0),
                            _ => Input::Joining {
                                at: i,
                                from: answers[i].0,
                                reports: answers[i].1.clone(),
                            },
                        });
                    }
                    Output::Pause(i) => inputs.push_back(Input::Paused(i)),
                    Output::Ask(_) | Output::Drop(_) | Output::Answer(..) | Output::Waits(_) => {}
                    o => end = Some(o),
                }
            }
            gave_way |= join.yields.is_some();
        }
        assert!(gave_way, "{rule:?}");
        assert_eq!(end == Some(Output::Resumed), resumes, "{rule:?}: {end:?}");
    }
}
