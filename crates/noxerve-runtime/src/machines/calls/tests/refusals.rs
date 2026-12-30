//! Refusals and what they say of a call's outcome.

use super::*;

/// A failure that says a worker ran nothing of the call, a refusal among
/// them, is the call's only if no attempt of it may have run. After an
/// attempt that went out and gave no answer, the call's failure is that
/// attempt's unknown outcome.
#[test]
fn a_refusal_is_the_calls_failure_only_if_no_attempt_may_have_run() {
    let refused = refused();
    let mut tried = Tried::default();
    for w in [4, 2] {
        tried.sent(w);
        tried.attempted(w, true, Some(&refused));
    }
    assert_eq!(
        tried.answer::<()>(Err(refused.clone())),
        Err(refused.clone())
    );
    // An attempt that never went out ran nothing either.
    let mut tried = Tried::default();
    tried.attempted(4, false, Some(&unavailable()));
    assert_eq!(
        tried.answer::<()>(Err(refused.clone())),
        Err(refused.clone())
    );
    let mut tried = Tried::default();
    for (w, f) in [(4, unavailable()), (2, refused.clone())] {
        tried.sent(w);
        tried.attempted(w, true, Some(&f));
    }
    assert_eq!(tried.answer::<()>(Err(refused.clone())), Err(unavailable()));
    for kind in [
        FailureKind::NotFound,
        FailureKind::Invalid,
        FailureKind::Denied,
    ] {
        let ran_nothing = Failure::new(kind, "ran nothing here");
        assert_eq!(tried.answer::<()>(Err(ran_nothing)), Err(unavailable()));
    }
    // An answer, the function's failure among them, is the call's as it
    // came.
    assert_eq!(tried.answer(Ok(7)), Ok(7));
    let failed = Failure::new(FailureKind::Failed, "not a number");
    assert_eq!(tried.answer::<()>(Err(failed.clone())), Err(failed));
}

/// The call moves on from 4, in doubt, whose attempt is still under way,
/// and 2 has no such function. The call ends there, but 4 may still run
/// it, so its outcome is not known. The machine's outputs and inputs pass
/// to the call's attempts as routing passes them.
#[test]
fn a_failure_that_ran_nothing_while_another_attempt_runs_is_unknown() {
    let mut c = routed_in(&(1..=9).collect::<Vec<_>>(), &[], false);
    let mut tried = Tried::default();
    tried.sent(4);
    assert_eq!(step(&mut c, Input::Doubted(vec![4])), send(2));
    tried.sent(2);
    let not_found = Failure::new(FailureKind::NotFound, "no such function");
    tried.attempted(2, true, Some(&not_found));
    let out = step(&mut c, ended(2, Some(not_found.clone())));
    assert_eq!(out, [Output::Return(1)]);
    let answer = tried.answer::<()>(Err(not_found.clone())).unwrap_err();
    assert_eq!(answer.kind, FailureKind::Unavailable, "{answer}");
    // Had 4 ended first, with an answer, the failure would be the call's.
    tried.attempted(4, true, None);
    assert_eq!(tried.answer::<()>(Err(not_found.clone())), Err(not_found));
}

/// A refusal is definite, as the worker ran nothing of the call. So it
/// counts as no attempt, and the call goes on to the next worker, a `once`
/// call too, never to one that refused it, until none is left.
#[test]
fn a_refused_attempt_counts_as_none_and_its_worker_is_not_tried_again() {
    let members = [1, 2, 3, 4];
    for repeat in [true, false] {
        let mut c = calls();
        step(&mut c, view(&members, &[]));
        step(&mut c, round(1, &[]));
        let route = Input::Route {
            how: by_key(&[4, 2, 3]),
            own: own(),
            repeat,
            deadline: 100,
            now: 0,
        };
        assert_eq!(step(&mut c, route), send(4), "repeat {repeat}");
        assert_eq!(
            step(&mut c, ended(4, Some(refused()))),
            send(2),
            "repeat {repeat}"
        );
        assert_eq!(
            step(&mut c, ended(2, Some(refused()))),
            send(3),
            "repeat {repeat}"
        );
        let last = step(&mut c, ended(3, Some(refused())));
        assert_eq!(last, [Output::Return(1)], "repeat {repeat}");
    }
    // A `once` call that may have run goes nowhere else after it.
    let mut c = calls();
    step(&mut c, view(&members, &[]));
    step(&mut c, round(1, &[]));
    let once = Input::Route {
        how: by_key(&[4, 2, 3]),
        own: own(),
        repeat: false,
        deadline: 100,
        now: 0,
    };
    assert_eq!(step(&mut c, once), send(4));
    assert_eq!(step(&mut c, ended(4, Some(refused()))), send(2));
    let unknown = step(&mut c, ended(2, Some(unavailable())));
    assert_eq!(unknown, [Output::Return(1)]);
}

/// In a group whose workers all refuse, as all are at their limits, a
/// call chooses [`PICKS`] workers at most, those that refused it among
/// them, and then fails, whatever its law.
#[test]
fn in_a_saturated_group_a_call_chooses_picks_workers_at_most() {
    for repeat in [true, false] {
        let mut c = calls();
        step(&mut c, view(&(1..=20).collect::<Vec<_>>(), &[]));
        step(&mut c, round(1, &[]));
        let route = Input::Route {
            how: by_key(&[4, 2, 3]),
            own: own(),
            repeat,
            deadline: 100,
            now: 0,
        };
        let mut out = step(&mut c, route);
        let mut chosen = Vec::new();
        while let [Output::Send { target, .. }] = out[..] {
            chosen.push(target);
            out = step(&mut c, ended(target, Some(refused())));
        }
        // The last of them waits for a worker heard since.
        assert_eq!(out, [], "repeat {repeat}");
        let news = (5..=20).find(|w| !chosen.contains(w)).expect("a worker");
        assert_eq!(step(&mut c, answered(news)), send(news));
        chosen.push(news);
        let last = step(&mut c, ended(news, Some(refused())));
        assert_eq!(last, [Output::Return(1)], "repeat {repeat}");
        assert_eq!(chosen.len(), PICKS, "repeat {repeat}: {chosen:?}");
        chosen.sort_unstable();
        chosen.dedup();
        assert_eq!(chosen.len(), PICKS, "repeat {repeat}");
    }
}
