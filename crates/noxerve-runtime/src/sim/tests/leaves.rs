//! Groups whose workers leave: what a worker that leaves was told done
//! stays in the group.

use super::*;

/// A worker that leaves right after its program wrote to a map does not
/// take the writes with it: with links still being opened or cut, with
/// another worker that leaves at the same time, and down to the last
/// worker, which says that nobody holds them.
#[test]
fn a_worker_that_leaves_leaves_its_writes_behind() {
    let (seeds, usual) = seeds();
    let seeds = if usual { 0..40 } else { seeds };
    for seed in seeds {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(group.clone().leaves());
    }
}

impl Group {
    async fn leaves(self) {
        let world = &self.world;
        for machine in 1..MACHINES {
            self.start(machine).await;
        }
        if !self.seed.is_multiple_of(4) {
            self.start(MACHINES).await;
            self.whole().await;
        }
        let a = 1 + world.draw(MACHINES);
        let b = 1 + (a + world.draw(MACHINES - 1)) % MACHINES;
        match self.seed % 4 {
            // It has just joined, and its links are still being opened.
            0 => {
                self.start(MACHINES).await;
                self.notes(MACHINES).await;
                let handover = self.stop(MACHINES).await;
                assert_eq!(handover, Some(Handover::Complete), "seed {}", self.seed);
            }
            // One of its links is cut, just now or for a while.
            1 => {
                self.befell(&format!("machines {a} and {b} are cut off"));
                world.cut(a, b);
                world.sleep(millis(world.draw(3_000))).await;
                self.notes(a).await;
                let handover = self.stop(a).await;
                assert_eq!(handover, Some(Handover::Complete), "seed {}", self.seed);
                world.heal(a, b);
            }
            // Two leave at once.
            2 => {
                tokio::join!(self.notes(a), self.notes(b));
                let later = world.draw(40);
                let (one, two) = tokio::join!(self.stop(a), async {
                    world.sleep(millis(later)).await;
                    self.stop(b).await
                });
                let complete = Some(Handover::Complete);
                assert_eq!((one, two), (complete, complete), "seed {}", self.seed);
            }
            // All leave, one after another or the last two at once.
            _ => {
                let mut order: Vec<u64> = (1..=MACHINES).collect();
                for i in (1..order.len()).rev() {
                    order.swap(i, world.draw(i as u64 + 1) as usize);
                }
                for &machine in &order[..2] {
                    self.notes(machine).await;
                    let handover = self.stop(machine).await;
                    assert_eq!(handover, Some(Handover::Complete), "seed {}", self.seed);
                }
                let (c, d) = (order[2], order[3]);
                self.notes(c).await;
                let written = self.ledger.lock().unwrap().written.len();
                if world.draw(2) == 0 {
                    let handover = self.stop(c).await;
                    assert_eq!(handover, Some(Handover::Complete), "seed {}", self.seed);
                    let keys = self.worker(d).unwrap().map("notes").unwrap();
                    let keys = keys.keys(b"", None, 1_000).await.unwrap().keys;
                    assert_eq!(keys.len(), written, "seed {}", self.seed);
                    assert_eq!(self.stop(d).await, Some(Handover::Incomplete));
                } else {
                    // Neither may count the other, whichever is first.
                    let (one, two) = tokio::join!(self.stop(c), self.stop(d));
                    assert!(
                        one == Some(Handover::Incomplete) || two == Some(Handover::Incomplete),
                        "seed {}: both left, each held by the other",
                        self.seed
                    );
                }
            }
        }
    }
}
