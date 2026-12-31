//! What it costs a group to form, from the start of its first worker until
//! it is quiet: until no worker has news of a member left to pass on. An
//! idle worker of [`super`] is counted only in a quiet group.

use std::collections::BTreeMap;

use noxerve_placement::WorkerId;
use noxerve_replication::tree::Tree;
use serde_json::{Value as Json, json};

use super::*;

/// The cost of a group that forms.
pub(super) const FORMS: &str = "a group forms";

/// The cost of one worker that joins a group that formed.
pub(super) const JOINS: &str = "one joins a formed group";

/// The catch-up's frames for each hundred pairs of a worker that asked and
/// one it asked: of `pins.query`, `pins.answer` and `pins.workers`.
fn per_pairs(kinds: &BTreeMap<String, Sent>, pairs: u64) -> Json {
    let frames = |kind: &str| kinds.get(kind).map_or(0, |s| s.frames) as f64;
    let per = |kind: &str| 100.0 * frames(kind) / pairs.max(1) as f64;
    json!({
        "pairs": pairs as f64,
        "questions per 100 pairs": per("pins.query"),
        "answers per 100 pairs": per("pins.answer"),
        "lists per 100 pairs": per("pins.workers"),
        "list bytes per pair": kinds.get("pins.workers").map_or(0, |s| s.bytes) as f64
            / pairs.max(1) as f64,
    })
}

/// The most rounds that a group may take to become quiet. Every worker
/// probes each other once in `members` rounds, and opens a link to it on
/// the way; twice that, and two minutes more, leaves the news that this
/// causes time to die out.
fn quiet_within(members: u64) -> u64 {
    2 * members + 120
}

impl Counted {
    /// How many rumors each worker still has to pass on.
    fn rumors(&self) -> Vec<usize> {
        let workers = self.workers();
        let pending = |w: &Worker| w.mesh().with_membership(|m| m.pending_rumors());
        (workers.iter())
            .map(|(_, w)| pending(w).unwrap_or(0))
            .collect()
    }

    /// Waits, a round at a time, until no worker has a rumor to pass on.
    /// A group that is not quiet within [`quiet_within`] rounds fails the
    /// run, with the lengths of the rumor queues.
    pub(super) async fn quiet(&self) {
        let members = self.members();
        let most = quiet_within(members);
        for _ in 0..most {
            if self.rumors().iter().all(|&n| n == 0) {
                return;
            }
            self.world.sleep(ROUND).await;
        }
        let mut queues: Vec<usize> = self.rumors().into_iter().filter(|&n| n > 0).collect();
        if queues.is_empty() {
            return;
        }
        queues.sort_unstable_by(|a, b| b.cmp(a));
        let round = self.world.now().as_secs();
        panic!(
            "never quiet: {members} workers, round {round}, after {most} rounds of waiting: \
             {} workers have rumors to pass on, the longest queues {:?}",
            queues.len(),
            &queues[..queues.len().min(20)],
        );
    }

    /// Starts `members` workers, 50 ms apart, and counts what every worker
    /// sends until the group is whole, and until it is quiet. Rumors are
    /// the new records that a worker announced of itself.
    pub(super) async fn forms(&self, members: u64) -> Json {
        let own = |w: &Worker| (w.mesh().with_membership(|m| m.incarnation())).unwrap_or(0);
        self.world.count(Of::ALL);
        let begun = self.world.now();
        let mut first = Vec::new();
        for machine in 1..=members {
            self.start(machine).await;
            first.push(own(&self.workers()[machine as usize - 1].1));
            self.world.sleep(millis(50)).await;
        }
        self.whole().await;
        let whole = self.world.now();
        self.quiet().await;
        let quiet = self.world.now();
        let count = self.world.counted();
        let workers = self.workers();
        let rumors: u64 = (workers.iter().zip(&first))
            .map(|((_, w), first)| own(w) - first)
            .sum();
        let sent: Vec<Sent> = (workers.iter())
            .map(|(home, _)| count.sent.get(&home.id).map(all).unwrap_or_default())
            .collect();
        let n = workers.len() as f64;
        let rounds = |d: Duration| d.as_secs_f64() / ROUND.as_secs_f64();
        let total = count.total();
        // A worker that joins asks every worker it hears of for its pins
        // (machines/pins.rs): the questions of every join, in all.
        let kinds_sent = count.kinds();
        let asked = kinds_sent.get("pins.query").copied().unwrap_or_default();
        // The lists that askers fetch, counted apart from the rest: in a
        // mass join they grow faster than what membership sends.
        let lists = kinds_sent.get("pins.workers").copied().unwrap_or_default();
        // And the questions that no link took, which go again later.
        let unsent: u64 = (workers.iter()).map(|(_, w)| w.mesh().unsent.count()).sum();
        let most = sent.iter().map(|s| s.bytes).max().unwrap_or(0) as f64;
        let pairs: u64 = (workers.iter())
            .map(|(_, w)| w.mesh().pins(|p| p.asked_count()) as u64)
            .sum();
        // What answerers keep of the views their answers named, beside
        // their views now: the most one worker keeps.
        let kept = (workers.iter())
            .map(|(_, w)| {
                w.mesh()
                    .pins(|p| Tree::nodes_beside(p.answered_by(), p.view_tree()))
            })
            .max()
            .unwrap_or(0);
        json!({
            "rumors": rumors as f64 / n,
            "frames": total.frames as f64 / n,
            "bytes": (total.bytes - lists.bytes) as f64 / n,
            "busiest": {"bytes": most},
            "rounds": rounds(quiet - begun),
            "rounds until whole": rounds(whole - begun),
            "rounds after whole": rounds(quiet - whole),
            "catch-up": {
                "questions": asked.frames as f64,
                "bytes": asked.bytes as f64,
                "lists per worker": lists.frames as f64 / n,
                "list bytes per worker": lists.bytes as f64 / n,
                "not sent": unsent as f64,
                "kept views": {
                    "nodes": kept as f64,
                    "bytes": (kept * Tree::<WorkerId>::node_bytes()) as f64,
                },
            },
            "catch-up pairs": per_pairs(&kinds_sent, pairs),
            "kinds": kinds(&count, n),
        })
    }
}

impl Counted {
    /// One worker joins the group that formed: what its catch-up costs for
    /// each worker it asks, and the lists it fetches in all.
    pub(super) async fn joins(&self) -> Json {
        let machine = self.members() + 1;
        self.world.count(Of::ALL);
        self.start(machine).await;
        self.whole().await;
        self.quiet().await;
        let count = self.world.counted();
        let workers = self.workers();
        let joiner = &workers.last().expect("the joiner").1;
        let pairs = joiner.mesh().pins(|p| p.asked_count()) as u64;
        let kinds = count.kinds();
        let lists = kinds.get("pins.workers").copied().unwrap_or_default();
        json!({
            "catch-up pairs": per_pairs(&kinds, pairs),
            "lists": lists.frames as f64,
            "list bytes": lists.bytes as f64,
        })
    }
}
