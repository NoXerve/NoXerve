//! Founding that waits on a start down for good: the program is told, and
//! may force it.

use super::*;

impl World {
    /// Once nothing else happens, and a worker is down for good, the
    /// program may force the founding of a worker set to found that told
    /// it what its founding waits on. With no worker down for good, nobody
    /// needs to.
    pub(super) fn forcings(&self, s: &Setting, events: &mut Vec<Event>) {
        if !events.is_empty() || !self.workers.contains(&Worker::Dead) {
            return;
        }
        for (i, w) in self.workers.iter().enumerate() {
            if let Worker::Joining(join) = w
                && s.founding(i) == Some(Founding::Found)
                && join.waits.is_some()
            {
                events.push(Event::Force(i));
            }
        }
    }
}

/// Two workers set to found, 0 and 1, and 2 between them: 0 asks 1 and 2,
/// 1 asks 2, 2 asks 0.
fn two_founders(rule: Rule) -> Setting {
    Setting {
        addresses: vec![
            BTreeSet::from([1, 2]),
            BTreeSet::from([2]),
            BTreeSet::from([0]),
        ],
        cut: BTreeSet::new(),
        founding: vec![FOUND, FOUND, WAIT],
        rule,
        attempts: 1,
        crashes: 1,
        raises: 0,
        falls: 0,
        lates: 0,
        limbo: false,
        rising: None,
        amnesia: false,
        frames: false,
        losses: 0,
        downs: 0,
        one: false,
        remembered: Vec::new(),
        lost: None,
        recorded: Vec::new(),
        bound: None,
        whole: false,
    }
}

/// Two workers set to found, 0 and 1, in a ring through 2 and 3, set to
/// wait: 0 asks 1, 1 asks 2, 2 asks 3, 3 asks 0.
fn ring(rule: Rule) -> Setting {
    Setting {
        addresses: vec![
            BTreeSet::from([1]),
            BTreeSet::from([2]),
            BTreeSet::from([3]),
            BTreeSet::from([0]),
        ],
        founding: vec![FOUND, FOUND, WAIT, WAIT],
        ..two_founders(rule)
    }
}

/// Takes `events` in turn, each of which must be there to take: the first
/// law that breaks.
fn replay(s: &Setting, events: &[Event]) -> Option<String> {
    let mut world = s.world();
    for &event in events {
        assert!(world.events(s).contains(&event), "{event:?}");
        if let Err(e) = world.take(s, event).and_then(|()| world.agree(s)) {
            return Some(e);
        }
        world.renumber();
    }
    None
}

/// Settles `s` with no crash that comes back, and one that stays down.
fn down(s: Setting) -> Setting {
    Setting {
        crashes: 0,
        downs: 1,
        ..s
    }
}

/// Worker 0 starts again while 1 joins through 2, which joins through 0:
/// 0's first start crashes before its answer reaches 2, so 2 settles 0's
/// address and says that it depends on nobody. By the rule before giving
/// way, 1 founds by that, and 0's next start founds too, by what 1 said
/// before. Both orders of what 2 hears are kept.
#[test]
fn two_founders_found_one_group_when_one_starts_again() {
    use Event::*;
    let first = [
        Link(0, 1),
        Link(0, 2),
        Link(1, 2),
        Link(2, 0),
        Link(1, 2),
        Crash(0),
        Link(2, 0),
        Restart(0),
        Link(0, 1),
        Link(0, 2),
        Link(1, 2),
        Paused(2, 0),
        Link(2, 0),
        Link(2, 0),
        Link(0, 2),
        Link(0, 1),
    ];
    let second = [
        Link(0, 1),
        Link(0, 2),
        Link(1, 2),
        Link(2, 0),
        Crash(0),
        Restart(0),
        Link(0, 1),
        Link(0, 2),
        Link(1, 2),
        Link(2, 0),
        Paused(2, 0),
        Link(2, 0),
        Link(1, 2),
        Link(2, 0),
        Link(0, 2),
        Link(0, 1),
    ];
    for trace in [&first, &second] {
        assert_eq!(
            replay(&two_founders(Rule::Eager), trace).as_deref(),
            Some("0 founds, and 1 can still admit it")
        );
    }
    holds(&run(&[two_founders(Rule::Closed)], "two founders"));
}

/// Two founders in a ring through two workers set to wait, one of which
/// crashes after it answered and starts again: by the rule before giving
/// way, 1 founds by what 2 said once 3's first start was silent, and 0
/// founds by the ring that 3's next start closes.
#[test]
fn two_founders_in_a_ring_found_one_group_when_a_waiting_worker_starts_again() {
    use Event::*;
    let trace = [
        Link(0, 1),
        Link(1, 2),
        Link(2, 3),
        Link(3, 0),
        Link(3, 0),
        Link(2, 3),
        Crash(3),
        Restart(3),
        Link(3, 0),
        Link(3, 0),
        Link(1, 2),
        Link(2, 3),
        Paused(2, 3),
        Link(2, 3),
        Link(1, 2),
        Link(0, 1),
    ];
    assert_eq!(
        replay(&ring(Rule::Eager), &trace).as_deref(),
        Some("0 founds, and 1 can still admit it")
    );
    holds(&run(&[ring(Rule::Closed)], "a ring of two founders"));
}

/// The planted rules of giving way: a founder that gives way and says
/// still that it founds, and one that gives way to a larger start as well
/// as to a smaller. In both, two founders wait on each other for ever.
#[test]
fn a_founder_that_gives_way_wrongly_is_found() {
    for rule in [Rule::Loud, Rule::Either] {
        for s in [two_founders(rule), ring(rule)] {
            let swept = run(&[s], &format!("{rule:?}"));
            let (_, e) = swept.broken.first().expect("a founder that waits for ever");
            assert!(e.contains("waits for ever"), "{rule:?}: {e}");
        }
    }
}

/// A worker that crashes and stays down: a founder whose founding waits on
/// it tells the program so, and founds once forced; planted, one that does
/// not tell it waits for ever.
#[test]
fn a_founding_that_waits_on_a_worker_down_for_good_is_told_and_forced() {
    for s in [two_founders(Rule::Closed), ring(Rule::Closed)] {
        holds(&run(&[down(s)], "one worker down for good"));
    }
    for s in [two_founders(Rule::Untold), ring(Rule::Untold)] {
        let swept = run(&[down(s)], "untold");
        let (_, e) = swept.broken.first().expect("a founder that waits for ever");
        assert!(e.contains("waits for ever"), "{e}");
    }
}
