//! A contender holds direct links to the voters of its hold, so that each
//! voter sees a path from it, as a handover to it needs.

use noxerve_replication::hold::succession;

use super::*;
use crate::hold::Hold;

/// The workers of the group.
const WORKERS: u64 = 12;

/// Every worker contends. The second in order is cut off from all others
/// until their links to it close, and tries for the hold meanwhile, so
/// that its dials to the voters fail. Back, it would reach them through
/// relays, along links that in a large group no `via` record lists, and no
/// voter would see a path from it; it links to them directly instead. Then
/// the first hands it the hold, and the handover gets its certificate. In
/// a group this small the `via` records would show a path all the same:
/// the direct links are what the test asks for. The costs count the same
/// at 300 workers ("hold, replaced by plan" after the cuts).
#[test]
fn a_worker_cut_off_and_back_is_handed_the_hold() {
    for seed in seeds().0 {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        let handed = world.run(async move {
            for machine in 1..=WORKERS {
                group.start(machine).await;
            }
            group.whole().await;
            let workers: Vec<Worker> = (1..=WORKERS).map(|m| group.worker(m).unwrap()).collect();
            let order = succession(workers[0].mesh().salt(), &workers[0].view(), b"lead");
            let at = |rank: usize| workers.iter().position(|w| w.id() == order[rank]).unwrap();
            let (first, second) = (at(0), at(1));
            let holds: Vec<Hold> = workers.iter().map(|w| w.hold("lead").unwrap()).collect();
            for hold in &holds {
                let hold = hold.clone();
                group.world.spawn(async move {
                    let _ = hold.acquire().await;
                });
            }
            let has = || holds[first].held().is_some();
            group.until("the first in order has the hold", has).await;

            let cut: Vec<(u64, u64)> = (0..WORKERS)
                .filter(|&o| o != second as u64)
                .map(|o| (second as u64 + 1, o + 1))
                .collect();
            for &(a, b) in &cut {
                group.world.cut(a, b);
            }
            // It tries for the hold meanwhile: its dials to the voters fail,
            // and it reaches them through relays from then on.
            let tries = holds[second].clone();
            group.world.spawn(async move {
                let _ = tries.try_acquire().await;
            });
            group.world.sleep(Duration::from_secs(5)).await;
            let id = workers[second].id();
            let closed = || {
                let others = workers.iter().filter(|w| w.id() != id);
                others.into_iter().all(|w| !w.mesh().holds_direct_link(id))
            };
            group.until("no link to the second is open", closed).await;
            for (a, b) in cut {
                group.world.heal(a, b);
            }
            group.whole().await;
            let voters = holds[first].voters().expect("voters");
            let linked = || {
                let voting = workers
                    .iter()
                    .filter(|w| w.id() != id && voters.contains(&w.id()));
                voting.into_iter().all(|w| w.mesh().holds_direct_link(id))
            };
            group
                .until("every voter links to the second directly", linked)
                .await;
            let knows = || holds[first].knows(id);
            group.until("the first knows the second", knows).await;
            holds[first].handover(id).await
        });
        assert_eq!(handed, Ok(()), "seed {seed}");
    }
}
