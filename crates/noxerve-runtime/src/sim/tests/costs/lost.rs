//! What it costs to replace the worker that has a hold, while every worker
//! waits for it: its process crashes, its machine loses power, it is cut
//! off from every other worker, or it hands the hold over by plan.
//!
//! A holder that is cut off goes on running, and stops once membership
//! tells it that too few voters are in reach. How long it and the next
//! holder both believed that they held is counted too, in rounds.
//!
//! Counted are the messages and files of holds, from the loss until the next
//! worker has the hold. The announcement of the new holder to the group
//! stands apart from what is asked of the voters. Membership's own messages
//! are not in it: they are in what an idle worker sends.

use std::sync::atomic::Ordering;

use noxerve_replication::hold::succession;

use super::*;

/// How the holder is replaced.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Loss {
    /// Its process ends, and its links close.
    Crash,
    /// Its machine stops, and no link says so.
    Power,
    /// Every link between it and the others breaks, and it goes on.
    Cut,
    /// It hands the hold over to the next in order, and goes on.
    Plan,
}

impl Loss {
    pub(super) const ALL: [Loss; 4] = [Loss::Crash, Loss::Power, Loss::Cut, Loss::Plan];

    pub(super) const fn cost(self) -> &'static str {
        match self {
            Loss::Crash => "hold, replaced after a crash",
            Loss::Power => "hold, replaced after a power loss",
            Loss::Cut => "hold, replaced after a cut",
            Loss::Plan => "hold, replaced by plan",
        }
    }
}

/// The announcement of a holder to the group.
const ANNOUNCEMENT: &str = "hold.holder";

/// The largest group in which a cut-off holder is counted.
const CUT_UP_TO: u64 = 300;

/// How often each loss is counted up to 300 workers: the frames asked
/// after a loss differ from draw to draw, and their mean is what is
/// promised. Larger groups take one draw, for the time a count takes.
const DRAWS: u64 = 4;

/// How often the state of the group is read.
const LOOK: u64 = 10;

impl Counted {
    /// Loses the holder in each way, and puts the group back together after
    /// each. Tells what each draw asked after the voters knew.
    pub(super) async fn losses(&self, told: &(dyn Fn(&str) + Sync)) -> Vec<(String, Json)> {
        self.contend().await;
        let mut costs = Vec::new();
        for loss in Loss::ALL {
            // A cut-off holder is not counted at 1,000 workers yet.
            if loss == Loss::Cut && self.members() > CUT_UP_TO {
                continue;
            }
            let draws = if self.members() > CUT_UP_TO { 1 } else { DRAWS };
            let mut drawn = Vec::new();
            for draw in 1..=draws {
                self.settled().await;
                let (cost, after_by) = self.replaced(loss).await;
                let after = cost["asked after"]["frames"].as_u64();
                let after = after.map_or_else(String::new, |a| format!(", asked after {a} frames"));
                told(&format!(
                    "{}, draw {draw}{after}; sent after the voters knew: {after_by}",
                    loss.cost()
                ));
                drawn.push(cost);
            }
            costs.push((loss.cost().to_string(), mean_of(&drawn)));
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

    /// How many frames each worker sent that no link took, so far.
    fn undelivered(&self) -> BTreeMap<WorkerId, usize> {
        (self.workers().into_iter())
            .map(|(_, w)| (w.id(), w.mesh().undelivered.lock().unwrap().len()))
            .collect()
    }

    /// The frames that no link took since `before`, of all workers, in all
    /// and by kind. A count of frames sent that falls cannot hide them.
    fn undelivered_since(&self, before: &BTreeMap<WorkerId, usize>) -> Json {
        let mut kinds: BTreeMap<String, u64> = BTreeMap::new();
        for (_, w) in self.workers() {
            let from = before.get(&w.id()).copied().unwrap_or(0);
            let undelivered = w.mesh().undelivered.lock().unwrap();
            for frame in undelivered.iter().skip(from) {
                *kinds.entry(crate::sim::meter::kind_of(frame)).or_default() += 1;
            }
        }
        let kinds: Map<String, Json> = (kinds.iter())
            .map(|(kind, &frames)| (kind.clone(), json!({ "frames": frames })))
            .collect();
        let frames: u64 = kinds.values().filter_map(|k| k["frames"].as_u64()).sum();
        json!({"frames": frames, "kinds": kinds})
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

    /// The holder is lost, until another worker has the hold. Also tells
    /// who sent what after the voters knew, by kind: the voters, the next
    /// holder, and the others.
    async fn replaced(&self, loss: Loss) -> (Json, String) {
        let order = self.order();
        let (home, holder) = self.worker_of(order[0]);
        let voters = holder.hold("lead").unwrap().voters().expect("voters");
        let others: Vec<Worker> = (self.workers().into_iter())
            .map(|(_, w)| w)
            .filter(|w| w.id() != order[0])
            .collect();
        let undelivered_before = self.undelivered();
        self.world.count(HOLD);
        match loss {
            Loss::Crash => self.world.crash(&home),
            Loss::Power => self.world.lose_power(&home),
            Loss::Cut => {
                for (other, _) in self.workers() {
                    if other.id != home.id {
                        self.world.cut(home.machine, other.machine);
                    }
                }
            }
            Loss::Plan => {
                let next = order[1];
                let holder = holder.clone();
                self.world.add(
                    home.id,
                    Box::pin(async move {
                        // A planned handover ends with a certificate, never
                        // as a plain release: the run fails otherwise.
                        let handed = holder.hold("lead").unwrap().handover(next).await;
                        if let Err(e) = handed {
                            panic!("a planned handover ended {e:?}, not with a certificate");
                        }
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
        let begun = self.world.now();
        // When the lost holder stopped believing that it held.
        let stopped = Mutex::new(None);
        let stops = || {
            let mut stopped = stopped.lock().unwrap();
            if stopped.is_none() && !has(&holder) {
                *stopped = Some(self.world.now() - begun);
            }
        };
        let known = self.until(|| (stops(), known()).1).await;
        // The announcement may go out before every voter that has to know
        // knows: it is counted apart all the same.
        let (waited, announced_until) = self.world.so_far_without(&home, ANNOUNCEMENT);
        let before_by = self.world.so_far_by_home();
        // The most that one worker other than the next and the voters asked
        // until then: a candidate makes way and asks again at most once.
        let other_most = (self.workers().into_iter())
            .filter(|(h, w)| h.id != home.id && w.id() != order[1] && !voters.contains(&w.id()))
            .filter_map(|(h, _)| before_by.get(&h.id))
            .map(|kinds| {
                let asked = kinds.iter().filter(|(k, _)| *k != ANNOUNCEMENT);
                asked.map(|(_, sent)| sent.frames).sum::<u64>()
            })
            .max()
            .unwrap_or(0);
        let held = self.until(|| (stops(), others.iter().any(has)).1).await;
        // Rounds in which both believed that they held: none if it had
        // stopped before.
        let mut both = None;
        if loss == Loss::Cut {
            self.until(|| (stops(), stopped.lock().unwrap().is_some()).1)
                .await;
            let stopped = stopped.lock().unwrap().expect("it stopped").as_secs_f64();
            let stopped = stopped / ROUND.as_secs_f64();
            both = Some((stopped, (stopped - known - held).max(0.0)));
        }
        let next = others.iter().find(|w| has(w)).expect("a holder").id();
        // Until the announcement is sent.
        self.world.sleep(millis(100)).await;
        let count = self.world.counted();
        let undelivered = self.undelivered_since(&undelivered_before);
        let opened = || holder.mesh().voter_links.load(Ordering::Relaxed);
        let before = opened();
        self.restore(loss, &home, &holder).await;
        // Back from a cut, the lost holder links directly to its voters
        // again, once to each.
        let relinked = if loss == Loss::Cut {
            let linked = || {
                let others = voters.iter().filter(|&&v| v != holder.id());
                others
                    .into_iter()
                    .all(|&v| holder.mesh().holds_direct_link(v))
            };
            self.until(linked).await;
            Some(opened() - before)
        } else {
            None
        };

        let homes: BTreeMap<u64, WorkerId> = (self.workers().into_iter())
            .map(|(h, w)| (h.id, w.id()))
            .collect();
        let mut after_by: BTreeMap<(&str, String), u64> = BTreeMap::new();
        for (id, kinds) in &count.sent {
            let worker = homes.get(id).copied();
            let role = match worker {
                Some(w) if w == next => "next",
                Some(w) if voters.contains(&w) => "voter",
                _ => "other",
            };
            for (kind, sent) in kinds.iter().filter(|(k, _)| *k != ANNOUNCEMENT) {
                let before = before_by.get(id).and_then(|k| k.get(kind));
                let frames = sent.frames - before.map_or(0, |b| b.frames);
                if frames > 0 {
                    *after_by.entry((role, kind.clone())).or_default() += frames;
                }
            }
        }
        let mut after_by = (after_by.iter())
            .map(|((role, kind), frames)| format!("{role} {kind} {frames}"))
            .collect::<Vec<_>>()
            .join(", ");
        if next != order[1] {
            // Who got it instead, and what the voters knew of the next.
            let place = order.iter().position(|&w| w == next);
            let knew = (others.iter())
                .filter(|w| voters.contains(&w.id()))
                .filter(|w| w.view().members().contains(&order[1]))
                .count();
            after_by += &format!(
                "; out of order: {next} got it, at place {place:?}, and {knew} voters have the next, {}, in their views",
                order[1]
            );
            // Where each voter places the next and the one that got it,
            // in its own view; whether the next is a voter, and holds now.
            let places = (others.iter())
                .filter(|w| voters.contains(&w.id()))
                .map(|w| {
                    let own = succession(w.mesh().salt(), &w.view(), b"lead");
                    let at = |id| own.iter().position(|&o| o == id);
                    format!("{}: {:?} {:?}", w.id(), at(order[1]), at(next))
                })
                .collect::<Vec<_>>()
                .join(", ");
            let (_, first) = self.worker_of(order[1]);
            after_by += &format!(
                "; voters place the next and it at: {places}; the next is a voter: {}, holds now: {}, holds: {:?}",
                voters.contains(&order[1]),
                has(&first),
                others
                    .iter()
                    .filter(|w| has(w))
                    .map(Worker::id)
                    .collect::<Vec<_>>()
            );
        }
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
            "undelivered": undelivered,
        });
        if let Some(relinked) = relinked {
            cost["links to voters once back"] = json!(relinked);
        }
        if let Some((stopped, both)) = both {
            cost["rounds"]["stopped"] = json!(stopped);
            cost["rounds"]["both"] = json!(both);
        }
        if loss != Loss::Plan {
            cost["rounds"]["known"] = json!(known);
            // Asked before anybody could be granted the hold, and after. A
            // next that holds in the very step the loss is known has its
            // announcement counted with the announcements, as any other.
            let frames = waited.frames - announced_until.frames;
            let bytes = waited.bytes - announced_until.bytes;
            cost["asked until known"] = json!({"frames": frames, "bytes": bytes});
            cost["asked until known by one other"] = json!({"frames": other_most});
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
                "frames": after(all.frames, a.frames, waited.frames, u.frames),
                "bytes": after(all.bytes, a.bytes, waited.bytes, u.bytes),
            });
            cost["asked after"] = after;
        }
        (cost, after_by)
    }

    /// The lost worker starts again with its files, and waits for the hold
    /// with the others.
    async fn restore(&self, loss: Loss, home: &Home, lost: &Worker) {
        let mut back = (home.clone(), lost.clone());
        if loss == Loss::Cut {
            // It still waits for the hold, and asks again once in reach.
            for (other, _) in self.workers() {
                if other.id != home.id {
                    self.world.heal(home.machine, other.machine);
                }
            }
            return;
        }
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

/// The mean of the numbers of `drawn`, which have one shape, key by key: a
/// number one of them lacks, as a kind of frame it did not send, counts
/// as zero.
fn mean_of(drawn: &[Json]) -> Json {
    let objects: Vec<&Map<String, Json>> = drawn.iter().filter_map(Json::as_object).collect();
    if objects.is_empty() {
        let numbers = drawn.iter().filter_map(Json::as_f64);
        let sum: f64 = numbers.clone().sum();
        return match numbers.count() {
            0 => drawn.first().cloned().unwrap_or(Json::Null),
            _ => json!(sum / drawn.len() as f64),
        };
    }
    let keys: BTreeSet<&String> = objects.iter().flat_map(|o| o.keys()).collect();
    let mean = keys.into_iter().map(|k| {
        let values: Vec<Json> = (objects.iter())
            .map(|o| o.get(k).cloned().unwrap_or(json!(0)))
            .collect();
        (k.clone(), mean_of(&values))
    });
    Json::Object(mean.collect())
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
        group.losses(&|_| {}).await
    });
    for (name, cost) in costs {
        let out_of_order = cost["share"]["out of order"].as_f64();
        assert_eq!(out_of_order, Some(0.0), "{name}: {cost}");
        // A cut-off holder is told, and stops.
        let stopped = cost["rounds"]["stopped"].as_f64();
        assert_eq!(
            stopped.is_some(),
            name == Loss::Cut.cost(),
            "{name}: {cost}"
        );
        println!("LOST {name}: {}", cost["rounds"]);
        let known = cost["rounds"]["known"].as_f64();
        assert_eq!(known.is_none(), name == Loss::Plan.cost());
    }
}

/// In a larger group, whichever way the holder is lost, the next in order
/// replaces it the first time: the voters name the best-ranked of those
/// that wait, and the others wait on.
#[test]
fn in_a_larger_group_the_next_in_order_replaces_a_lost_holder() {
    for seed in 1..=2 {
        let world = World::new(seed);
        world.lean();
        let group = Counted {
            world: world.clone(),
            up: Arc::default(),
            costs: Arc::default(),
        };
        let costs = world.run(async move {
            for machine in 1..=12 {
                group.start(machine).await;
            }
            group.whole().await;
            group.losses(&|_| {}).await
        });
        for (name, cost) in costs {
            let out_of_order = cost["share"]["out of order"].as_f64();
            assert_eq!(out_of_order, Some(0.0), "seed {seed}, {name}: {cost}");
        }
    }
}

/// Until the voters know that a holder crashed, a worker other than the
/// next and the voters makes way and asks again at most once: a candidate
/// whose rank changes as the loss reaches its view tells a member it named
/// its new rank only if the rank it told before did not rank before that
/// member, not at each view that changes. The frames tell that rule's
/// absence apart only where views change the ranks while the loss spreads:
/// over seeds 1 to 8, the worker asks the same with and without it on
/// seven, and 36 frames instead of 12 under seed 7. So this test bounds the
/// cost, and the rule's own test is `told::tests`.
#[test]
fn a_crashed_holder_costs_little_until_the_voters_know() {
    let world = World::new(1);
    world.lean();
    let group = Counted {
        world: world.clone(),
        up: Arc::default(),
        costs: Arc::default(),
    };
    let (cost, _) = world.run(async move {
        group.forms(30).await;
        group.holds().await;
        group.contend().await;
        group.settled().await;
        group.replaced(Loss::Crash).await
    });
    // Withdrawn and released at each of five voters, and asked of each
    // again: once.
    let other = cost["asked until known by one other"]["frames"].as_u64();
    assert!(other.is_some_and(|f| f <= 3 * 5), "{cost}");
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
