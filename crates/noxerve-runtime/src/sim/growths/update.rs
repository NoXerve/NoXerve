//! A new version of a service that declares more replicas.

use super::*;
use crate::mesh::post::REGISTER_MOST;

/// Three workers of a version that declares three replicas write the largest
/// entry there is. The next version declares five: the same workers, with
/// their data directories, and two more. The key grows to all five, and one
/// of the first three that loses its state recovers it.
async fn declare_more(world: World) {
    let mut group = Group::new(0, 3, &world);
    for machine in 1..=3 {
        group.start(machine).await;
        group.whole(machine).await;
    }
    let largest = |byte| Value::Bytes(vec![byte; REGISTER_MOST - 100]);
    let sums = |m: usize, g: &Group| g.workers()[m - 1].1.register("sums").unwrap();
    let written = sums(1, &group).put(b"k", &largest(1), vec![]).await;
    written.unwrap();
    for machine in 1..=3 {
        group.crash(machine);
    }
    group.replicas = 5;
    for machine in 1..=5 {
        group.start(machine).await;
        group.whole(machine).await;
    }
    let found = sums(5, &group).get(b"k").await.unwrap();
    assert!(found.expect("the entry").value == largest(1));
    let written = sums(4, &group).put(b"k", &largest(2), vec![]).await;
    written.unwrap();
    let sizes = |g: &Group| -> Vec<usize> {
        let of = |w: &Worker| w.mesh().state.replica_of("sums", b"k");
        let found = g.workers().into_iter().filter_map(|(_, w)| of(&w));
        found.map(|r| r.set().len()).collect()
    };
    world.sleep(millis(2_000)).await;
    assert_eq!(sizes(&group), [5; 5]);
    group.crash(2);
    group.start_from(2, "other").await;
    group.whole(5).await;
    let two = group.workers()[1].1.clone();
    for _ in 0..100 {
        let held = two.mesh().state.replica_of("sums", b"k");
        if held.is_some_and(|r| !r.is_recovering() && r.set().len() == 5) {
            let found = sums(2, &group).get(b"k").await.unwrap();
            assert!(found.expect("the entry").value == largest(2));
            return;
        }
        world.sleep(millis(100)).await;
    }
    panic!("the replica that lost its state never recovers");
}

#[test]
fn a_version_that_declares_more_replicas_keeps_the_largest_entry() {
    let world = World::new(0);
    world.run(declare_more(world.clone()));
}
