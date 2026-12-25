//! A worker cut off from every other, which then shuts down, as a crash in
//! the challenge tests begins. Its leave ends, whoever it cannot reach.

use super::*;

/// A bound on the world's time for one shutdown, not a wait. The world's
/// clock moves only as the workers' timers fire, so this is many rounds of
/// membership, and a shutdown that ends on what it hears ends well within
/// it. One that waits for something it can never hear runs into it.
const SHUTDOWN: Duration = Duration::from_secs(120);

/// The three workers add to the sum at once while every link may drop, as
/// in the challenge tests' counter. Then one, which may still be adding, is
/// cut off from both others, its links broken at once, and is shut down.
/// Its shutdown ends, whatever it cannot reach.
#[test]
fn a_worker_cut_off_from_every_other_shuts_down() {
    let (seeds, usual) = seeds();
    let seeds = if usual { 0..40 } else { seeds };
    for seed in seeds {
        let world = World::new(seed);
        // As the challenge tests' network, where a proxy in front of each
        // worker refuses a link across a cut at once.
        world.refuse_across_cuts();
        let group = Group::new(seed, &world);
        let w = world.clone();
        world.run(async move {
            for machine in 1..=3 {
                group.start(machine).await;
            }
            group.whole().await;
            let adds = |machine: u64| {
                let (group, worker) = (group.clone(), group.worker(machine).unwrap());
                async move {
                    for _ in 0..3 {
                        group.add(&worker).await;
                    }
                }
            };
            // The links drop as the adds begin. Each add ends, done or
            // failed on its deadline, before one worker is cut off, as the
            // counter test's do before its crash.
            let severs = w.draw(2) == 1;
            let sever = async {
                if severs {
                    w.sever();
                }
            };
            tokio::join!(adds(1), adds(2), adds(3), sever);
            let machine = 1 + w.draw(3);
            if w.draw(2) == 1 {
                w.spawn(adds(machine));
            }
            for other in (1..=3).filter(|&m| m != machine) {
                w.cut(machine, other);
                w.break_way(machine, other);
                w.break_way(other, machine);
            }
            let ended = tokio::select! {
                handover = group.stop(machine) => Some(handover),
                () = w.sleep(SHUTDOWN) => None,
            };
            assert!(
                ended.is_some(),
                "seed {seed}: machine {machine}, cut off, did not end its shutdown within \
                 {SHUTDOWN:?} of the world's time"
            );
        });
    }
}
