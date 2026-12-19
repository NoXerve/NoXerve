//! Calls whose worker stops answering.

use super::*;
use crate::Failure;
use crate::machines::view::ROUND;

/// What became of a call: the worker that answered, or the failure, and
/// the rounds of membership that the caller waited.
type Came = (Result<WorkerId, Failure>, f64);

impl Group {
    /// Starts `n` workers, which all see each other.
    async fn of(&self, n: u64) {
        for machine in 1..=n {
            self.start(machine).await;
        }
        self.whole().await;
    }

    /// The machine of `machine` loses its power: no link says so.
    fn lose_power(&self, machine: u64) {
        let (home, worker) = self.up.lock().unwrap().remove(&machine).unwrap();
        self.befell(&format!("machine {machine} loses its power"));
        self.world.lose_power(&home);
        drop(worker);
    }

    /// The process of `machine` stands still for `how_long`.
    fn stall(&self, machine: u64, how_long: Duration) {
        self.befell(&format!("machine {machine} stalls for {how_long:?}"));
        self.world
            .stall(&self.up.lock().unwrap()[&machine].0, how_long);
    }

    /// From now on, `machine` stands still for up to `most` ms at a time,
    /// about half of the time.
    fn overload(&self, machine: u64, most: u64) {
        if most == 0 {
            return;
        }
        let group = self.clone();
        self.world.spawn(async move {
            loop {
                let still = millis(1 + group.world.draw(most));
                let Some((home, _)) = group.up.lock().unwrap().get(&machine).cloned() else {
                    return;
                };
                group.world.stall(&home, still);
                group.world.sleep(still).await;
                let goes = millis(1 + group.world.draw(most));
                group.world.sleep(goes).await;
            }
        });
    }

    /// `machine` ends: its process crashes, so that its links close, or it
    /// loses its power, and no link says so.
    fn lose(&self, machine: u64, power: bool) {
        match power {
            true => self.lose_power(machine),
            false => self.crash(machine),
        }
    }

    /// Makes 120 calls that may repeat from the machines that are not to be
    /// `lost`. Half of them have a key, whose first workers are those of
    /// machines 2 and 3. They begin in the first 300 ms and take up to
    /// 400 ms to run. Returns the rounds that each waited, and the failures.
    async fn many_calls(&self, lost: &[u64]) -> (Vec<f64>, Vec<Failure>) {
        let callers: Vec<u64> = {
            let up = self.up.lock().unwrap();
            up.keys().copied().filter(|m| !lost.contains(m)).collect()
        };
        let order: Vec<WorkerId> = [2, 3]
            .iter()
            .filter_map(|&m| Some(self.worker(m)?.id()))
            .collect();
        let one = self.worker(1).unwrap();
        let keys: Vec<Vec<u8>> = (0..u64::MAX)
            .map(|n| n.to_be_bytes().to_vec())
            .filter(|key| one.mesh().key_order(key, true, order.len()) == order)
            .take(4)
            .collect();
        let came = Arc::new(Mutex::new((Vec::new(), Vec::new())));
        for call in 0..120u64 {
            let caller = callers[call as usize % callers.len()];
            let worker = self.worker(caller).unwrap();
            let begins = millis(self.world.draw(300));
            let runs = vec![Value::Int(self.world.draw(400) as i64)];
            let (world, came) = (self.world.clone(), came.clone());
            let key = keys[call as usize / 2 % keys.len()].clone();
            self.world.spawn(async move {
                world.sleep(begins).await;
                let began = world.now();
                let got = if call % 2 == 0 {
                    worker.call_key(&key, "w.where", runs, vec![]).await
                } else {
                    worker.call_any("w.where", runs, vec![]).await
                };
                let rounds = (world.now() - began).as_secs_f64() / ROUND.as_secs_f64();
                let mut came = came.lock().unwrap();
                came.0.push(rounds);
                came.1.extend(got.err());
            });
        }
        while came.lock().unwrap().0.len() < 120 {
            self.world.sleep(millis(50)).await;
        }
        std::mem::take(&mut *came.lock().unwrap())
    }

    /// Waits until machine 1 has doubts about `workers` and no others.
    async fn doubts(&self, workers: &[WorkerId]) {
        let one = self.worker(1).unwrap();
        for _ in 0..3_000 {
            if one.mesh().doubted() == workers {
                return;
            }
            self.world.sleep(millis(10)).await;
        }
        panic!("seed {}: not {workers:?}", self.seed);
    }

    /// A key whose calls from machine 1 go to the worker of machine 2
    /// first, and an open link to it.
    async fn key_of_two(&self) -> Vec<u8> {
        let (one, two) = (self.worker(1).unwrap(), self.worker(2).unwrap().id());
        let first = |key: &Vec<u8>| one.mesh().key_order(key, true, 1) == [two];
        let key = (0..u64::MAX).map(|n| n.to_be_bytes().to_vec());
        let key = key.into_iter().find(first).unwrap();
        assert_eq!(self.ask(&key).await.0.unwrap(), two);
        key
    }

    /// Calls the worker of `key` from machine 1.
    async fn ask(&self, key: &[u8]) -> Came {
        let began = self.world.now();
        let one = self.worker(1).unwrap();
        let got = one.call_key(key, "w.where", vec![], vec![]).await;
        let rounds = (self.world.now() - began).as_secs_f64() / ROUND.as_secs_f64();
        let who = got.map(|r| match r.value {
            Value::Text(id) => id.parse().unwrap(),
            v => panic!("{v:?}"),
        });
        (who, rounds)
    }
}

/// The first worker of a key loses its power, and a call that may repeat is
/// on its way to it: another worker answers it before the group has decided
/// that the first one is dead, and the calls after it lose no time.
#[test]
fn a_call_that_may_repeat_moves_on_when_its_worker_loses_its_power() {
    for (n, count) in [(3, 6), (30, 2)] {
        for seed in seeds().0.take(count) {
            let world = World::new(seed);
            let group = Group::new(seed, &world);
            world.run(async move {
                group.of(n).await;
                let key = group.key_of_two().await;
                let two = group.worker(2).unwrap().id();
                group.lose_power(2);
                let (who, rounds) = group.ask(&key).await;
                group.befell(&format!("{n} workers: {who:?} after {rounds} rounds"));
                assert_ne!(who.unwrap(), two);
                assert!(rounds < 8.0, "{n} workers, seed {seed}: {rounds} rounds");
                assert!(group.worker(1).unwrap().view().contains(two));
                let (who, rounds) = group.ask(&key).await;
                assert_ne!(who.unwrap(), two);
                assert!(rounds < 0.2, "{n} workers, seed {seed}: {rounds} rounds");
            });
        }
    }
}

/// The first worker of a key stands still for a while, and goes on. Calls
/// go elsewhere only while it is suspected; its link stays the same, and
/// the attempt that it still runs changes nothing.
#[test]
fn calls_go_back_to_a_worker_once_its_suspicion_is_refuted() {
    for seed in seeds().0 {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(async move {
            group.of(3).await;
            let key = group.key_of_two().await;
            let (one, two) = (group.worker(1).unwrap(), group.worker(2).unwrap().id());
            let link = one.mesh().member_link(two).await.unwrap().id;
            let asked = group.ledger.lock().unwrap().asked;
            group.stall(2, millis(6_500));
            let (who, rounds) = group.ask(&key).await;
            assert_ne!(who.unwrap(), two);
            assert!(rounds < 8.0, "seed {seed}: {rounds} rounds");
            group.doubts(&[two]).await;
            let (who, rounds) = group.ask(&key).await;
            assert_ne!(who.unwrap(), two, "a suspect goes last");
            assert!(rounds < 0.2, "seed {seed}: {rounds} rounds");
            group.doubts(&[]).await;
            // Its answer to the first call is on its way; until it is there,
            // that call counts as one under way on it.
            group.world.sleep(millis(100)).await;
            let (who, rounds) = group.ask(&key).await;
            assert_eq!(who.unwrap(), two);
            assert!(rounds < 0.2, "seed {seed}: {rounds} rounds");
            assert_eq!(one.mesh().member_link(two).await.unwrap().id, link);
            let asked = group.ledger.lock().unwrap().asked - asked;
            // The first call ran on two workers or on all three.
            assert!((4..=5).contains(&asked), "seed {seed}: {asked} runs");
        });
    }
}

/// The worker that runs a call with an effect key stands still, before the
/// call reaches it or while it runs, and the call moves on: the function
/// runs once for the key.
#[test]
fn a_call_with_an_effect_key_that_moves_on_runs_once() {
    for seed in seeds().0 {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        let ledger = group.ledger.clone();
        world.run(async move {
            group.of(3).await;
            let key = group.key_of_two().await;
            let one = group.worker(1).unwrap();
            let order = vec![Value::Text("order".into())];
            let call = one.call_key(&key, "w.once", order, vec![]);
            let stall = async {
                let after = Duration::from_micros(group.world.draw(60_000));
                group.world.sleep(after).await;
                group.stall(2, millis(6_000));
            };
            let (got, ()) = tokio::join!(call, stall);
            assert_eq!(got.unwrap().value, Value::Int(1), "seed {seed}");
            group.world.sleep(millis(8_000)).await;
            group.doubts(&[]).await;
        });
        assert_eq!(ledger.lock().unwrap().runs["order"], 1, "seed {seed}");
    }
}

/// When every worker has more to do than it can, frames are slow and
/// workers stand still for seconds now and then, so that suspicions which
/// are not true come and go. They don't multiply the work: a call makes
/// three attempts at most, and few calls make more than one.
#[test]
fn calls_do_not_wander_when_every_worker_is_overloaded() {
    for (n, count) in [(3, 6), (30, 1)] {
        for (most, still) in [(300, 6_000), (1_000, 8_000)] {
            for seed in seeds().0.take(count) {
                let world = World::new(seed);
                let group = Group::new(seed, &world);
                world.run(async move {
                    group.of(n).await;
                    group.world.slow_links(millis(most));
                    for machine in 2..=n {
                        group.overload(machine, still);
                    }
                    group.world.sleep(millis(10_000)).await;
                    let one = group.worker(1).unwrap();
                    let before = group.ledger.lock().unwrap().asked;
                    let mut doubted = 0;
                    for call in 0..40u64 {
                        let (who, _) = group.ask(&call.to_be_bytes()).await;
                        who.unwrap();
                        doubted += usize::from(!one.mesh().doubted().is_empty());
                    }
                    // Attempts that the calls moved on from run late.
                    group.world.sleep(millis(2 * still)).await;
                    let runs = group.ledger.lock().unwrap().asked - before;
                    group.befell(&format!(
                        "WORK {n} workers, frames {most} ms, still {still} ms: {runs} attempts \
                         of 40 calls, workers in doubt after {doubted} of them"
                    ));
                    assert!(runs <= 50, "{n} workers, seed {seed}: {runs} attempts");
                });
            }
        }
    }
}

/// A call that may run only once stays with its worker. If that worker
/// falls silent or crashes, the error says that the outcome is not known.
#[test]
fn a_call_that_may_not_repeat_says_that_its_outcome_is_not_known() {
    for (seed, crashes) in [(0, false), (1, true)] {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(async move {
            group.of(3).await;
            let key = group.key_of_two().await;
            let one = group.worker(1).unwrap();
            let call = one.call_key(&key, "w.echo", vec![Value::Int(1)], vec![]);
            let falls = async {
                if crashes {
                    group.crash(2);
                } else {
                    group.lose_power(2);
                }
            };
            let (got, ()) = tokio::join!(call, falls);
            let failure = got.unwrap_err();
            let says = "whether the call ran is not known";
            assert!(failure.message.contains(says), "{failure:?}");
        });
    }
}

/// How many of `waits` ended within each number of rounds.
fn spread(waits: &[f64]) -> String {
    let most = waits.iter().fold(0.0f64, |a, &b| a.max(b)).ceil() as usize;
    (1..=most)
        .map(|r| {
            let within = |w: &&f64| **w < r as f64 && **w >= (r - 1) as f64;
            format!("{}-{r}: {}", r - 1, waits.iter().filter(within).count())
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Many calls are under way when a worker crashes or loses its power, and
/// in half of the runs a second one goes while they move on. Every call that
/// another worker can answer is answered.
#[test]
fn no_call_fails_when_workers_are_lost_that_others_can_stand_in_for() {
    for (n, count) in [(2, 6), (3, 6), (30, 2)] {
        for (power, second) in [(false, false), (false, true), (true, false), (true, true)] {
            if n == 2 && second {
                continue;
            }
            let mut waits = Vec::new();
            for seed in seeds().0.take(count) {
                let world = World::new(seed);
                let group = Group::new(seed, &world);
                let all = Arc::new(Mutex::new(Vec::new()));
                let got = all.clone();
                world.run(async move {
                    group.of(n).await;
                    let losses = async {
                        group.world.sleep(millis(200)).await;
                        group.lose(2, power);
                        if second {
                            let most = if power { 5_000 } else { 100 };
                            let after = millis(group.world.draw(most));
                            group.world.sleep(after).await;
                            group.lose(3, power);
                        }
                    };
                    let lost: &[u64] = if second { &[2, 3] } else { &[2] };
                    let ((waits, failures), ()) = tokio::join!(group.many_calls(lost), losses);
                    assert_eq!(failures, [], "{n} workers, seed {seed}");
                    *got.lock().unwrap() = waits;
                });
                waits.append(&mut all.lock().unwrap());
            }
            let what = if power { "power" } else { "crash" };
            let times = if second { "two" } else { "one" };
            eprintln!(
                "WAITS {n} workers, {times} by {what}, {} calls, by rounds: {}",
                waits.len(),
                spread(&waits)
            );
        }
    }
}
