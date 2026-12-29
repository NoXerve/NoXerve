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

/// A worker leaves while a link with no member holds a frame that its peer
/// does not take: a client that says hello and then reads nothing, so that
/// the worker's own hello waits to be sent. Nothing will ever pass a
/// verdict on that link, and the worker still ends.
#[test]
fn a_link_with_no_member_that_takes_nothing_holds_no_leave_up() {
    let world = World::new(1);
    let group = Group::new(1, &world);
    world.run(async move {
        let world = group.world.clone();
        group.start(1).await;
        group.start(2).await;
        group.whole().await;
        let client = world.home(4, &World::key(4));
        world.hold_sends(1, 4);
        let addr: LinkAddr = "quic://127.0.0.1:1".parse().unwrap();
        let conn = client.driver().dial(&addr).await.ok().unwrap();
        let hello = crate::wire::Hello {
            version: crate::wire::VERSION,
            service: None,
            digest: None,
            listen: None,
            incarnation: None,
            credential: Vec::new(),
            proof: Vec::new(),
            detail: BTreeMap::new(),
            asks: None,
        };
        let hello = crate::wire::encode(&crate::wire::Frame::Hello(hello)).unwrap();
        conn.send(hello).await.unwrap();
        // The worker answers with its own hello, which waits.
        world.until_held(1, 4).await;
        assert!(group.stop(1).await.is_some());
        drop(conn);
    });
}

/// A worker cut off from every other leaves once its links have broken: its
/// goodbye has no link and no relay to go by, and ends with the dials that
/// fail, so the worker ends.
#[test]
fn a_worker_cut_off_from_every_other_leaves() {
    let world = World::new(1);
    let group = Group::new(1, &world);
    world.run(async move {
        let world = group.world.clone();
        for machine in 1..=3 {
            group.start(machine).await;
        }
        group.whole().await;
        for machine in 2..=3 {
            world.cut(1, machine);
        }
        world.sleep(BREAK + millis(100)).await;
        assert!(group.stop(1).await.is_some());
    });
}

/// A dial for a member ends on the member's goodbye, and so does a second
/// one that waits for its turn at the same address. Nothing answers the
/// first, and the dialer's pacer is held, so that the dial's own deadline
/// cannot end it either. The goodbye is the one event left.
#[test]
fn a_dial_for_a_member_ends_on_its_goodbye() {
    let world = World::new(1);
    let group = Group::new(1, &world);
    world.run(async move {
        let world = group.world.clone();
        for machine in 1..=3 {
            group.start(machine).await;
        }
        group.whole().await;
        let leaver = group.worker(1).unwrap().id();
        let mesh = group.worker(2).unwrap().mesh().clone();
        world.darken(9);
        mesh.driver.hold(true);
        let dial = || {
            let (tell, told) = tokio::sync::oneshot::channel();
            let dialer = mesh.clone();
            world.spawn(async move {
                let dialed = dialer.reach("quic://127.0.0.1:9", Some(leaver)).await;
                let _ = tell.send(dialed.err().map(|u| u.failure));
            });
            told
        };
        let first = dial();
        // The first dial is under way, and the second waits for its turn,
        // before the worker leaves.
        world.sleep(millis(100)).await;
        let second = dial();
        world.sleep(millis(100)).await;
        assert!(group.stop(1).await.is_some());
        for told in [first, second] {
            let failed = told.await.unwrap().expect("the dial opened a link");
            assert_eq!(
                failed.kind,
                crate::wire::FailureKind::NotFound,
                "{failed:?}"
            );
        }
        mesh.driver.hold(false);
    });
}
