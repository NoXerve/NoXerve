//! What it costs a group to form, from the start of its first worker until
//! it is quiet: until no worker has news of a member left to pass on. An
//! idle worker of [`super`] is counted only in a quiet group.

use serde_json::{Value as Json, json};

use super::*;

/// The cost of a group that forms.
pub(super) const FORMS: &str = "a group forms";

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
    /// the new records that a worker announced of itself. What each worker
    /// writes to its record of the group ([`crate::stored`]) is counted as
    /// well, in all and for each worker that joins, as each changes the
    /// members of every view once.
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
        let most = sent.iter().map(|s| s.bytes).max().unwrap_or(0) as f64;
        let record = count
            .files
            .get(crate::stored::FILE)
            .copied()
            .unwrap_or_default();
        json!({
            "rumors": rumors as f64 / n,
            "frames": total.frames as f64 / n,
            "bytes": total.bytes as f64 / n,
            "busiest": {"bytes": most},
            "rounds": rounds(quiet - begun),
            "rounds until whole": rounds(whole - begun),
            "rounds after whole": rounds(quiet - whole),
            "kinds": kinds(&count, n),
            "group record": {
                "writes": record.writes as f64 / n,
                "syncs": record.syncs as f64 / n,
                "bytes": record.bytes as f64 / n,
                "syncs each join": record.syncs as f64 / n / n,
                "bytes each join": record.bytes as f64 / n / n,
            },
        })
    }
}
