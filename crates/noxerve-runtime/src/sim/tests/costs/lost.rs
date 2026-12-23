//! What it costs to replace the worker that has a hold, while every worker
//! waits for it: its process crashes, its machine loses power, or it hands
//! the hold over by plan.
//!
//! Counted are the messages and files of holds, from the loss until the next
//! worker has the hold. The announcement of the new holder to the group
//! stands apart from what is asked of the voters. Membership's own messages
//! are not in it: they are in what an idle worker sends.

use noxerve_replication::hold::succession;

use super::*;

/// How the holder is replaced.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Loss {
    /// Its process ends, and its links close.
    Crash,
    /// Its machine stops, and no link says so.
    Power,
    /// It hands the hold over to the next in order, and goes on.
    Plan,
}

impl Loss {
    pub(super) const ALL: [Loss; 3] = [Loss::Crash, Loss::Power, Loss::Plan];

    pub(super) const fn cost(self) -> &'static str {
        match self {
            Loss::Crash => "hold, replaced after a crash",
            Loss::Power => "hold, replaced after a power loss",
            Loss::Plan => "hold, replaced by plan",
        }
    }
}

/// The announcement of a holder to the group.
const ANNOUNCEMENT: &str = "hold.holder";

/// How often the state of the group is read.
const LOOK: u64 = 10;

impl Counted {
    /// Loses the holder in each way, and puts the group back together after
    /// each.
    pub(super) async fn losses(&self) -> Vec<(String, Json)> {
        self.contend().await;
        let mut costs = Vec::new();
        for loss in Loss::ALL {
            self.settled().await;
            costs.push((loss.cost().to_string(), self.replaced(loss).await));
        }
        self.settled().await;
        self.stop_contending().await;
        costs
    }

    /// The workers in the order in which they succeed one another.
    fn order(&self) -> Vec<WorkerId> {
        let (_, w) = self.workers().swap_remove(0);
        succession(w.mesh().salt(), &w.view(), b"lead")
    }

    fn worker_of(&self, id: WorkerId) -> (Home, Worker) {
        let mut workers = self.workers().into_iter();
        workers.find(|(_, w)| w.id() == id).expect("a worker")
    }

    /// Waits until the group is whole and the first in order has the hold,
    /// and then until no news is under way.
    async fn settled(&self) {
        self.whole().await;
        let (_, first) = self.worker_of(self.order()[0]);
        self.until(|| has(&first)).await;
        self.world.sleep(30 * ROUND).await;
        assert!(has(&first), "the first in order keeps the hold");
    }

    /// Waits for `what`, and returns how long that took, in rounds.
    pub(super) async fn until(&self, what: impl Fn() -> bool) -> f64 {
        let begun = self.world.now();
        while !what() {
            let waited = self.world.now() - begun;
            assert!(waited < 1_000 * ROUND, "nothing came of it");
            self.world.sleep(millis(LOOK)).await;
        }
        (self.world.now() - begun).as_secs_f64() / ROUND.as_secs_f64()
    }

    /// The holder is lost, until another worker has the hold.
    async fn replaced(&self, loss: Loss) -> Json {
        let order = self.order();
        let (home, holder) = self.worker_of(order[0]);
        let voters = holder.hold("lead").unwrap().voters().expect("voters");
        let others: Vec<Worker> = (self.workers().into_iter())
            .map(|(_, w)| w)
            .filter(|w| w.id() != order[0])
            .collect();
        self.world.count(HOLD);
        match loss {
            Loss::Crash => self.world.crash(&home),
            Loss::Power => self.world.lose_power(&home),
            Loss::Plan => {
                let next = order[1];
                let holder = holder.clone();
                self.world.add(
                    home.id,
                    Box::pin(async move {
                        let handed = holder.hold("lead").unwrap().handover(next).await;
                        handed.unwrap();
                    }),
                );
            }
        }
        // The voters grant the hold to another worker only once they know
        // that the holder is lost.
        let known = || {
            let votes = others.iter().filter(|w| voters.contains(&w.id()));
            let know = votes.filter(|w| !w.view().members().contains(&order[0]));
            loss == Loss::Plan || know.count() > voters.len() / 2
        };
        let known = self.until(known).await;
        let (waited, announced_until) = self.world.so_far_without(&home, ANNOUNCEMENT);
        let held = self.until(|| others.iter().any(has)).await;
        let next = others.iter().find(|w| has(w)).expect("a holder").id();
        // Until the announcement is sent.
        self.world.sleep(millis(100)).await;
        let count = self.world.counted();
        self.restore(loss, &home, &holder).await;

        let (all, disk) = (count.total(), count.disk());
        let announced = count.kinds().get(ANNOUNCEMENT).copied();
        let announced = announced.unwrap_or_default();
        let mut cost = json!({
            "frames": all.frames,
            "bytes": all.bytes,
            "asked": {
                "frames": all.frames - announced.frames,
                "bytes": all.bytes - announced.bytes,
            },
            "announced": {"frames": announced.frames, "bytes": announced.bytes},
            "syncs": disk.syncs,
            "syncs at one worker": count.stored.values().map(|s| s.syncs).max(),
            "rounds": {"held": held},
            "share": {"out of order": u64::from(next != order[1])},
            "kinds": kinds(&count, 1.0),
        });
        if loss != Loss::Plan {
            cost["rounds"]["known"] = json!(known);
            // Asked before anybody could be granted the hold, and after.
            let (frames, bytes) = (waited.frames, waited.bytes);
            cost["asked until known"] = json!({"frames": frames, "bytes": bytes});
            // The hold may be granted, and announced, in the very step the
            // loss is known: only announcements sent after it are left out.
            let after = |all: u64, announced: u64, until: u64, announced_until: u64| {
                asked_after(all, announced, until, announced_until).unwrap_or_else(|| {
                    panic!(
                        "{}: {until} sent until the loss was known, {announced_until} \
                         of them announcements, of {all} in all, {announced} of them \
                         announcements; held after {held} rounds once known: {cost}",
                        loss.cost()
                    )
                })
            };
            let (a, u) = (announced, announced_until);
            let after = json!({
                "frames": after(all.frames, a.frames, frames, u.frames),
                "bytes": after(all.bytes, a.bytes, bytes, u.bytes),
            });
            cost["asked after"] = after;
        }
        cost
    }

    /// The lost worker starts again with its files, and waits for the hold
    /// with the others.
    async fn restore(&self, loss: Loss, home: &Home, lost: &Worker) {
        let mut back = (home.clone(), lost.clone());
        if loss != Loss::Plan {
            // Until every worker has dropped it, so that the next count
            // does not begin amid the news of this one.
            let others = |(h, _): &&(Home, Worker)| h.id != home.id;
            let dropped = || {
                let workers = self.workers();
                let mut others = workers.iter().filter(others);
                others.all(|(_, w)| !w.view().members().contains(&lost.id()))
            };
            self.until(dropped).await;
            self.world.sleep(SILENCE).await;
            self.up.lock().unwrap().retain(|(h, _)| h.id != home.id);
            self.start(home.machine).await;
            back = self.worker_of(lost.id());
        }
        self.wait_for_the_hold(&back.0, &back.1);
    }
}

/// What was asked once the loss was known: all that was sent, less what was
/// sent until then and the announcements sent after it. None where the
/// counts contradict each other, as where a frame is counted twice.
fn asked_after(all: u64, announced: u64, until: u64, announced_until: u64) -> Option<u64> {
    let announced_after = announced.checked_sub(announced_until)?;
    all.checked_sub(until)?.checked_sub(announced_after)
}

/// Whether `w` has the hold.
fn has(w: &Worker) -> bool {
    w.hold("lead").unwrap().held().is_some()
}

/// In the smallest group, whichever way the holder is lost, the next in
/// order replaces it.
#[test]
fn the_next_in_order_replaces_a_lost_holder() {
    let world = World::new(1);
    let group = Counted {
        world: world.clone(),
        up: Arc::default(),
        costs: Arc::default(),
    };
    let costs = world.run(async move {
        for machine in 1..=3 {
            group.start(machine).await;
        }
        // Each worker contends once it sees the others, so that the first
        // to contend does not pin a set of voters of its own view alone.
        group.whole().await;
        group.losses().await
    });
    for (name, cost) in costs {
        assert_eq!(cost["share"]["out of order"], 0, "{name}: {cost}");
        let known = cost["rounds"]["known"].as_f64();
        assert_eq!(known.is_none(), name == Loss::Plan.cost());
    }
}

/// A holder granted and announced in the step the loss is known, held
/// after 0 rounds once known, sent its announcements before the loss was
/// known, and they count among what was sent until then, once.
#[test]
fn what_was_asked_after_the_loss_counts_each_announcement_once() {
    // The counts of a power loss whose new holder was announced at once.
    assert_eq!(asked_after(8387, 897, 8349, 897), Some(38));
    // Announced after the loss was known, some rounds later.
    assert_eq!(asked_after(8387, 897, 7000, 0), Some(490));
    // Some announcements on either side.
    assert_eq!(asked_after(8387, 897, 7400, 400), Some(490));
    // Counts that contradict each other are not hidden.
    assert_eq!(asked_after(8387, 897, 8349, 0), None);
    assert_eq!(asked_after(100, 10, 50, 20), None);
}
