//! Tests of the bus that drives the cores.

use super::*;

#[test]
fn one_seed_gives_one_trace_of_every_step_of_every_core() {
    for seed in 0..6 {
        let run = || {
            let mut bus = Bus::new(seed, 5, 20_000);
            bus.run(25_000);
            bus.trace()
        };
        let (a, b) = (run(), run());
        assert!(a.len() > 10_000, "seed {seed}: {} lines", a.len());
        if let Some(i) = (0..a.len().min(b.len())).find(|&i| a[i] != b[i]) {
            panic!("seed {seed}: line {i} differs:\n{}\n{}", a[i], b[i]);
        }
        assert_eq!(a.len(), b.len(), "seed {seed}");
    }
}

#[test]
fn after_the_faults_every_view_holds_every_worker() {
    for seed in 0..6 {
        let mut bus = Bus::new(seed, 5, 20_000);
        // Fifty membership rounds of calm, at the slowest pace.
        bus.run(20_000 + 3 * 50 * view::ROUND_TICKS);
        for (id, members) in bus.views() {
            assert_eq!(members, [1, 2, 3, 4, 5], "seed {seed}: worker {id}");
        }
    }
}

#[test]
fn an_effect_runs_once_while_its_callers_need_it_and_every_answer_agrees() {
    for seed in 0..6 {
        let calm = 20_000;
        let mut bus = Bus::new(seed, 5, calm);
        // The calls end 2,000 after the faults; let the last ones finish.
        bus.run(calm + 6_000);
        assert_eq!(bus.broken, Vec::<String>::new(), "seed {seed}");
        let mut answered = 0;
        let mut ran = 0;
        for (key, answers) in &bus.answers {
            let runs = bus.ran.get(key).map_or(&[][..], Vec::as_slice);
            ran += runs.len();
            let mut roots: Vec<Root> = runs.iter().map(|&(_, r)| r).collect();
            roots.sort();
            roots.dedup();
            assert_eq!(
                roots.len(),
                runs.len(),
                "seed {seed}: key {key} ran {runs:?}"
            );
            let outcomes: Vec<Vec<u8>> = runs
                .iter()
                .map(|(c, _)| format!("{}/{}/{}", c.worker, c.incarnation, c.run).into_bytes())
                .collect();
            for (began, answer) in answers {
                match answer {
                    Ok(o) => assert!(outcomes.contains(o), "seed {seed}: key {key}"),
                    // Once the faults are over and every worker runs, a
                    // call answers with the outcome, or with the record of a run that stopped.
                    Err(f) => assert!(
                        *began < calm || f.message == "uncertain",
                        "seed {seed}: key {key} at {began}: {f:?}"
                    ),
                }
                if *began >= calm {
                    answered += 1;
                }
            }
        }
        assert!(ran > 10, "seed {seed}: {ran} runs");
        assert_eq!(
            answered, bus.calm_calls,
            "seed {seed}: calls left unanswered"
        );
    }
}

/// A call whose last attempt waits, with no attempt under way and no news
/// of a worker it may go to, ends at its deadline: the bus schedules
/// deadlines for attempts only.
#[test]
fn a_call_that_waits_for_news_that_never_comes_ends_at_its_deadline() {
    let mut bus = Bus::new(0, 4, 0);
    // The workers' own calls are over, and every view holds every worker.
    bus.run(3 * 50 * view::ROUND_TICKS);
    for (id, members) in bus.views() {
        assert_eq!(members, [1, 2, 3, 4], "worker {id}");
    }
    // Worker 4 is lost, and its last frames arrive.
    bus.workers.get_mut(&4).expect("a worker").up = false;
    bus.run(bus.now + 100);
    // Worker 1 calls 2, then 3, and both refuse.
    let key = 200;
    let now = bus.workers[&1].ticks;
    let deadline = now + CALL_TICKS;
    bus.routing = Some(Calling {
        key,
        began: bus.now,
        deadline,
        attempts: Vec::new(),
        last: None,
    });
    let route = calls::Input::Route {
        how: How {
            order: Some(vec![2, 3, 4]),
            here: false,
            request: [key; 16],
            first: 0,
        },
        own: Bus::own(1),
        repeat: true,
        deadline,
        now,
    };
    bus.input(1, Input::Calls(route));
    bus.routing = None;
    let call = (bus.workers[&1].calls.iter())
        .find(|(_, c)| c.key == key)
        .map(|(&call, _)| call)
        .expect("the call");
    let refused = || -> Answer { Err(Failure::new(FailureKind::Unavailable, "it refuses")) };
    for attempt in 1..=2 {
        bus.attempted(bus.start(1), call, attempt, refused());
    }
    let tried: Vec<WorkerId> = bus.workers[&1].calls[&call]
        .attempts
        .iter()
        .map(|&(w, _)| w)
        .collect();
    assert_eq!(tried, [2, 3]);
    // Its last attempt waits for news of 4, which never comes.
    let pace = bus.workers[&1].pace;
    bus.run(bus.now + (CALL_TICKS - 20) * pace);
    assert!(bus.workers[&1].ticks < deadline);
    assert!(!bus.answers.contains_key(&key), "it ended early");
    bus.run(bus.now + 2 * view::ROUND_TICKS * pace);
    assert!(bus.workers[&1].ticks >= deadline);
    let answers = bus.answers.get(&key).map_or(&[][..], Vec::as_slice);
    let answers: Vec<&Answer> = answers.iter().map(|(_, a)| a).collect();
    assert_eq!(answers, [&refused()], "the call never ended");
}
