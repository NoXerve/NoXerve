//! The deadline a component gives its calls to other workers: the host
//! ends each call by it, short or long, and by its own only when the
//! component gives none.

use super::*;
use crate::CALL_DEADLINE;
use crate::host::MAX_WITHIN;
use crate::host::tests::{Component, Peer};
use crate::machines::pacer::PACE;

/// `w.where` takes as many milliseconds as its first argument says: a
/// minute, longer than any deadline here, is a worker that never answers.
fn never() -> Vec<Value> {
    vec![Value::Int(60_000)]
}

fn nanos(d: Duration) -> u64 {
    d.as_nanos() as u64
}

/// A group of three workers, whole, and a component on worker 1 with the
/// id of worker 2.
async fn three(group: &Group) -> (Component, WorkerId) {
    for machine in 1..=3 {
        group.start(machine).await;
    }
    group.whole().await;
    let me = group.worker(1).unwrap();
    (Component::on(me.mesh(), &[]), group.worker(2).unwrap().id())
}

/// Whether a call that `took` this long ended by a deadline `within`
/// away. The host counts it in ticks of the pacer from the last tick it
/// gave, which may lag the clock, so it may end a few ticks early or late.
fn ended_at(took: Duration, within: Duration) -> bool {
    took + 3 * PACE >= within && took <= within + 5 * PACE
}

/// A call to a worker that does not answer ends at the deadline the
/// component gave it, two seconds, not at the host's own; so does each
/// copy of a broadcast. A call without a deadline ends at the host's own.
#[test]
fn a_component_call_ends_by_the_deadline_the_component_gives() {
    let within = millis(2_000);
    for seed in seeds().0 {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(async move {
            let (mut c, other) = three(&group).await;
            for to in [Peer::One(other), Peer::Any, Peer::Key(b"k")] {
                let began = group.world.now();
                let got = c.call_within(to, "w.where", never(), nanos(within)).await;
                let took = group.world.now() - began;
                let failed = got.unwrap_err();
                assert!(failed.contains("Timeout"), "seed {seed}, {to:?}: {failed}");
                assert!(ended_at(took, within), "seed {seed}, {to:?}: {took:?}");
            }
            let began = group.world.now();
            let all = c.broadcast_within("w.where", never(), nanos(within)).await;
            let took = group.world.now() - began;
            assert_eq!(all.len(), 2, "seed {seed}");
            for (w, got) in all {
                let failed = got.unwrap_err();
                assert!(failed.contains("Timeout"), "seed {seed}, {w}: {failed}");
            }
            assert!(ended_at(took, within), "seed {seed}, broadcast: {took:?}");
            let began = group.world.now();
            let failed = c.call(other, "w.where", never()).await.unwrap_err();
            let took = group.world.now() - began;
            assert!(failed.contains("Timeout"), "seed {seed}: {failed}");
            assert!(ended_at(took, CALL_DEADLINE), "seed {seed}: {took:?}");
        });
    }
}

/// A call given 30 seconds to a worker that takes 15 is answered: the
/// host does not end it at its own deadline of 10 seconds.
#[test]
fn a_long_deadline_is_not_cut_at_the_hosts_own() {
    let (within, takes) = (millis(30_000), millis(15_000));
    assert!(takes > CALL_DEADLINE);
    for seed in seeds().0 {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(async move {
            let (mut c, other) = three(&group).await;
            let slow = || vec![Value::Int(takes.as_millis() as i64)];
            for to in [Peer::One(other), Peer::Key(b"k")] {
                let began = group.world.now();
                let got = c.call_within(to, "w.where", slow(), nanos(within)).await;
                let took = group.world.now() - began;
                assert!(got.is_ok(), "seed {seed}, {to:?}: {got:?}");
                assert!(
                    took >= takes && took < within,
                    "seed {seed}, {to:?}: {took:?}"
                );
            }
            let all = c.broadcast_within("w.where", slow(), nanos(within)).await;
            assert!(
                all.iter().all(|(_, got)| got.is_ok()),
                "seed {seed}: {all:?}"
            );
        });
    }
}

/// A deadline longer than the host takes is refused, and names the limit;
/// one that has passed already ends the call at once.
#[test]
fn a_deadline_past_the_hosts_limit_is_refused_and_a_passed_one_ends_at_once() {
    let world = World::new(1);
    let group = Group::new(1, &world);
    world.run(async move {
        let (mut c, other) = three(&group).await;
        let began = group.world.now();
        let longer = nanos(MAX_WITHIN) + 1;
        let refused = c.call_within(Peer::One(other), "w.where", vec![], longer);
        let refused = refused.await.unwrap_err();
        assert!(refused.contains("Invalid"), "{refused}");
        assert!(refused.contains(&format!("{MAX_WITHIN:?}")), "{refused}");
        let all = c.broadcast_within("w.where", vec![], longer).await;
        assert!(
            all.iter()
                .all(|(_, got)| got.as_ref().is_err_and(|e| e.contains("Invalid")))
        );
        let passed = c.call_within(Peer::One(other), "w.where", never(), 0).await;
        assert!(passed.unwrap_err().contains("Timeout"));
        assert!(group.world.now() - began <= millis(20));
    });
}
