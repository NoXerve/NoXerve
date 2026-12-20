//! Keys first used while a member is down, and the controls of the stray
//! sets: the same losses and leaves with no first use cut short. Every key
//! written is read everywhere, and every new key can be written.

use super::*;

/// The keys of a run.
const KEYS: u8 = 40;

impl Group {
    /// The machines of the workers in `set`.
    fn machines(&self, set: &[WorkerId]) -> Vec<u64> {
        let id = |m: &u64| crate::serve::worker_id(&World::key(*m).peer_id());
        (1..=8).filter(|m| set.contains(&id(m))).collect()
    }

    /// The machines key `k` is pinned to on each of `machines`.
    fn pins_of(&self, machines: std::ops::RangeInclusive<u64>, k: u8) -> Vec<Vec<u64>> {
        let set = |m| {
            let replica = self.one(m).mesh().state.replica_of("sums", &[k]);
            replica.map_or_else(Vec::new, |r| r.set().to_vec())
        };
        machines.map(|m| self.machines(&set(m))).collect()
    }

    /// Waits until the `size` workers see each other and are restored, as
    /// the runbook asks before the next joins.
    async fn restored(&self, size: u64) {
        self.whole(size).await;
        for _ in 0..1_200 {
            if self.workers().iter().all(|(_, w)| w.is_restored()) {
                return;
            }
            self.world.sleep(millis(100)).await;
        }
        panic!("seed {}: not restored within two minutes", self.seed);
    }

    /// Whether worker `m` is told that it wrote key `k` first.
    async fn puts(&self, m: u64, k: u8) -> bool {
        let sums = self.one(m).register("sums").unwrap();
        let seven = Value::Int(7);
        let put = sums.compare_and_set(&[k], None, Some(&seven), vec![]).await;
        matches!(put, Ok(Swap::Done))
    }

    /// What worker `m` reads of key `k`, `Some(Int(7))` if it reads the
    /// write.
    async fn reads(&self, m: u64, k: u8) -> String {
        match self.one(m).register("sums").unwrap().get(&[k]).await {
            Ok(v) => format!("{:?}", v.map(|r| r.value)),
            Err(f) => format!("failed: {f}"),
        }
    }

    /// Whether each of `machines` reads the write of key `k`; what they
    /// read if not.
    async fn all_read(&self, machines: &[u64], k: u8) -> Result<(), Vec<String>> {
        let mut found = Vec::new();
        for &m in machines {
            found.push(self.reads(m, k).await);
        }
        match found.iter().all(|f| f == "Some(Int(7))") {
            true => Ok(()),
            false => Err(found),
        }
    }
}

/// Workers 1 and 2, then four. With `alone`, worker 2 is down while worker
/// 1 reads every key for the first time, which pins worker 1's replica to a
/// set that no quorum holds. Worker 3 writes each key once all four are
/// restored, and all read it. Gives what went wrong.
async fn first_used_while_down(g: Group, alone: bool) -> Vec<String> {
    for m in 1..=2 {
        g.start(m).await;
        g.restored(m).await;
    }
    if alone {
        g.crash(2);
        for k in 0..KEYS {
            let _ = g.reads(1, k).await;
        }
        g.start(2).await;
        g.restored(2).await;
    }
    for m in 3..=4 {
        g.start(m).await;
        g.restored(m).await;
    }
    let mut wrong = Vec::new();
    for k in 0..KEYS {
        let done = g.puts(3, k).await;
        let read = g.all_read(&[1, 2, 3, 4], k).await;
        if !done || read.is_err() {
            let pins = g.pins_of(1..=4, k);
            wrong.push(format!(
                "key {k}: done {done}, read {read:?}, pins {pins:?}"
            ));
        }
    }
    wrong
}

/// A key first read while a member of its set is down is written and read
/// once the group has grown.
#[test]
fn a_key_first_used_while_a_member_is_down_is_written_after_joins() {
    for seed in 1..=3 {
        let world = World::new(seed);
        let group = Group::new(seed, 3, &world);
        let wrong = world.run(first_used_while_down(group, true));
        assert!(wrong.is_empty(), "seed {seed}: {wrong:#?}");
    }
}

/// The same, without the first reads: the control of the last.
#[test]
fn keys_first_used_after_joins_are_written_and_read() {
    let world = World::new(1);
    let group = Group::new(1, 3, &world);
    let wrong = world.run(first_used_while_down(group, false));
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Five workers; worker 2 loses its state, and later worker 4 is down.
/// Every key written is read by all, before and after: the losses of the
/// stray-set tests, with no first use cut short.
#[test]
fn keys_are_read_after_a_loss_and_with_a_worker_down() {
    let world = World::new(1);
    let g = Group::new(1, 3, &world);
    let wrong = world.run(async move {
        for m in 1..=5 {
            g.start(m).await;
            g.restored(m).await;
        }
        g.crash(2);
        g.start_from(2, "empty").await;
        g.restored(5).await;
        let mut wrong = Vec::new();
        for k in 0..KEYS {
            let done = g.puts(4, k).await;
            let read = g.all_read(&[1, 2, 3, 4, 5], k).await;
            if !done || read.is_err() {
                wrong.push(format!("key {k}: done {done}, read {read:?}"));
            }
        }
        g.world.sleep(millis(10_000)).await;
        g.crash(4);
        g.world.sleep(millis(10_000)).await;
        for k in 0..KEYS {
            if let Err(read) = g.all_read(&[1, 2, 3, 5], k).await {
                wrong.push(format!("key {k}, worker 4 down: read {read:?}"));
            }
        }
        wrong
    });
    assert!(wrong.is_empty(), "{wrong:#?}");
}
