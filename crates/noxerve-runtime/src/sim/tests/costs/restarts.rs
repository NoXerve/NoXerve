//! What it costs a whole group to come back: every worker crashes at once
//! and starts again with its data directory, given the addresses of three
//! others, as when it first started. Each resumes the group or joins it
//! (protocol.md, section 2.5): its census asks the members of its record,
//! and the first of them that holds the group's state resumes it.
//!
//! Counted are the join requests each worker sends, the answers the
//! busiest worker gives, the rounds until the first worker resumed the
//! group, which the census of the first takes, and the rounds until every
//! worker sees every other.

use super::*;

/// The cost.
pub(super) const RESTARTS: &str = "group, every worker restarts at once";

/// How often the group is looked at, in milliseconds.
const LOOK: u64 = 50;

/// The most rounds a restart may take before the run fails.
const MOST: u64 = 3_000;

impl Counted {
    pub(super) async fn restarts(&self) -> Json {
        let homes: Vec<Home> = (self.workers().into_iter()).map(|(h, _)| h).collect();
        let machines: Vec<u64> = homes.iter().map(|h| h.machine).collect();
        let n = machines.len() as u64;
        for home in &homes {
            self.world.crash(home);
        }
        self.up.lock().unwrap().clear();
        self.world.count(Of::ALL);
        let begun = self.world.now();
        let first: Arc<Mutex<Option<Duration>>> = Arc::default();
        for &machine in &machines {
            let others: Vec<u64> = machines.iter().copied().filter(|&m| m != machine).collect();
            let through: BTreeSet<u64> = (0..3.min(others.len() as u64))
                .map(|i| others[((machine * 7 + i * 13) % others.len() as u64) as usize])
                .collect();
            let (group, first) = (self.clone(), first.clone());
            self.world.spawn(async move {
                group.start_through(machine, through).await;
                let now = group.world.now();
                first.lock().unwrap().get_or_insert(now);
            });
        }
        let mut looked = 0;
        while self.members() < n {
            looked += 1;
            assert!(
                looked * LOOK < MOST * 1_000,
                "{} of {n} workers are back after {MOST} rounds",
                self.members()
            );
            self.world.sleep(millis(LOOK)).await;
        }
        self.whole().await;
        let whole = self.world.now();
        let count = self.world.counted();
        let rounds = |d: Duration| d.as_secs_f64() / ROUND.as_secs_f64();
        let first = first.lock().unwrap().expect("a worker is back");
        let of = |home: u64, kinds: &[&str]| -> u64 {
            let sent = count.sent.get(&home);
            let frames = |kind: &&str| sent.and_then(|s| s.get(*kind)).map_or(0, |s| s.frames);
            kinds.iter().map(frames).sum()
        };
        let ids: Vec<u64> = (self.workers().iter()).map(|(h, _)| h.id).collect();
        let asked: u64 = ids.iter().map(|&h| of(h, &["link.join"])).sum();
        let answers = ["link.joining", "link.admitted", "link.refused"];
        let busiest = ids.iter().map(|&h| of(h, &answers)).max().unwrap_or(0);
        json!({
            "joins asked": asked as f64 / n as f64,
            "busiest": {"join answers": busiest},
            "rounds until the first resumes": rounds(first - begun),
            "rounds until whole": rounds(whole - begun),
        })
    }
}
