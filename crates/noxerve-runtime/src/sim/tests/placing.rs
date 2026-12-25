//! A write that waits for the replicas of its blob to answer holds
//! nothing else up.

use super::*;
use crate::blob::Written;

/// Once its items are pinned, a write that waits for a replica it cannot
/// reach lets collections run.
#[test]
fn a_write_waiting_for_its_replicas_lets_collections_run() {
    let world = World::new(1);
    let group = Group::new(1, &world);
    world.run(async move {
        let world = group.world.clone();
        for machine in 1..=2 {
            group.start(machine).await;
        }
        group.whole().await;
        let files = group.worker(1).unwrap().blob("files").unwrap();
        // Worker 2, the other replica, hears nothing from 1 until healed.
        world.cut(1, 2);
        let put = files.put(b"some bytes");
        tokio::pin!(put);
        let mut free = false;
        for _ in 0..100 {
            tokio::select! {
                biased;
                written = &mut put => panic!("the write returned unanswered: {written:?}"),
                () = world.sleep(millis(10)) => {}
            }
            if files.may_collect() {
                free = true;
                break;
            }
        }
        world.heal(1, 2);
        let written = put.await;
        assert!(matches!(written, Ok(Written::Replicated(_))), "{written:?}");
        assert!(free, "the write held collections off while it waited");
    });
}
