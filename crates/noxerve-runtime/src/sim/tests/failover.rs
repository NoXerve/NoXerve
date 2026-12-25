//! Calls whose worker stops answering.

use super::*;
use crate::Failure;
use crate::host::tests::call_as_component;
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

    /// The runs of `w.where` so far.
    fn runs(&self) -> u64 {
        self.ledger.lock().unwrap().ran.values().sum()
    }

    /// The machine that worker `id` runs on.
    pub(super) fn machine_of(&self, id: WorkerId) -> u64 {
        let up = self.up.lock().unwrap();
        let found = up.iter().find(|(_, (_, w))| w.id() == id);
        *found.expect("a worker that is up").0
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

    /// The rounds from when the last attempt became due until it went out,
    /// of each call of the workers up that made one.
    fn last_tries(&self) -> Vec<u64> {
        let up = self.up.lock().unwrap();
        up.values()
            .flat_map(|(_, w)| w.mesh().last_tries())
            .collect()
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
            let asked = group.runs();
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
            let asked = group.runs() - asked;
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
                    let before = group.runs();
                    let mut doubted = 0;
                    for call in 0..40u64 {
                        let (who, _) = group.ask(&call.to_be_bytes()).await;
                        who.unwrap();
                        doubted += usize::from(!one.mesh().doubted().is_empty());
                    }
                    // Attempts that the calls moved on from run late.
                    group.world.sleep(millis(2 * still)).await;
                    let runs = group.runs() - before;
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

/// How many of `rounds` there are of each number.
fn tally(rounds: &[u64]) -> String {
    let mut counts = BTreeMap::new();
    for &r in rounds {
        *counts.entry(r).or_insert(0) += 1;
    }
    let counts = counts.into_iter().map(|(r, n)| format!("{r}: {n}"));
    counts.collect::<Vec<_>>().join(", ")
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
            let (mut waits, mut last) = (Vec::new(), Vec::new());
            for seed in seeds().0.take(count) {
                let world = World::new(seed);
                let group = Group::new(seed, &world);
                let all = Arc::new(Mutex::new((Vec::new(), Vec::new())));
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
                    *got.lock().unwrap() = (waits, group.last_tries());
                });
                let (mut w, mut l) = std::mem::take(&mut *all.lock().unwrap());
                waits.append(&mut w);
                last.append(&mut l);
            }
            let what = if power { "power" } else { "crash" };
            let times = if second { "two" } else { "one" };
            eprintln!(
                "WAITS {n} workers, {times} by {what}, {} calls, by rounds: {}",
                waits.len(),
                spread(&waits)
            );
            eprintln!(
                "LAST TRIES {n} workers, {times} by {what}, {} calls, by rounds from due: {}",
                last.len(),
                tally(&last)
            );
            // A call waits for a round before its worker is probed, and the
            // probe takes a round, two until its helpers answer, and what
            // the messages take. If the second worker is lost meanwhile and
            // was a helper, the probe starts again.
            let limit = if power && second { 9.0 } else { 6.0 };
            let most = waits.iter().copied().fold(0.0, f64::max);
            assert!(most <= limit, "{n} workers, {times} by {what}: {most}");
        }
    }
}

/// A call of a component moves on from a worker that refuses it, which is
/// no loss. The workers of another site, among them the next for its key,
/// answer other calls of its caller, and then lose their power, the next
/// one first. The last attempt of the call goes to none of them: only news
/// from after its worker came into doubt counts, and the call is answered
/// in time.
#[test]
fn no_call_fails_when_a_site_is_lost_after_a_call_moved_on_for_a_refusal() {
    for seed in seeds().0.take(3) {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(async move {
            group.of(30).await;
            let (callers, others, site) = (1..=10u64, 11..=20u64, 21..=30u64);
            let id = |m| group.worker(m).unwrap().id();
            let first = |m: u64, n: usize| {
                let worker = group.worker(m).unwrap();
                move |key: &Vec<u8>| worker.mesh().key_order(key, true, n)
            };
            let keys = || (0..u64::MAX).map(|n| n.to_be_bytes().to_vec());
            // Its first worker refuses, and its next is of the site.
            let order = first(1, 2);
            let key = keys()
                .find(|k| {
                    let o = order(k);
                    others.clone().any(|m| id(m) == o[0]) && site.clone().any(|m| id(m) == o[1])
                })
                .unwrap();
            let (refuses, next) = (order(&key)[0], order(&key)[1]);
            let refuses = Value::Text(refuses.to_string());
            let answers = Arc::new(Mutex::new(Vec::new()));
            let began = group.world.now();
            for caller in callers.clone() {
                let worker = group.worker(caller).unwrap();
                let (key, refuses) = (key.clone(), refuses.clone());
                let answers = answers.clone();
                group.world.spawn(async move {
                    let args = vec![Value::Int(1_000), refuses];
                    let got = call_as_component(worker.mesh(), Some(key), "w.where", args).await;
                    answers.lock().unwrap().push(got);
                });
            }
            // Meanwhile every other worker of the site answers each caller:
            // the next one has the calls, and comes first for no key.
            let others_answered = Arc::new(Mutex::new(0));
            for caller in callers.clone() {
                let order = first(caller, 1);
                for m in site.clone().filter(|&m| id(m) != next) {
                    let worker = group.worker(caller).unwrap();
                    let key = keys().find(|k| order(k)[0] == id(m)).unwrap();
                    let others_answered = others_answered.clone();
                    group.world.spawn(async move {
                        let got = worker.call_key(&key, "w.where", vec![Value::Int(0)], vec![]);
                        assert!(got.await.is_ok(), "seed {seed}");
                        *others_answered.lock().unwrap() += 1;
                    });
                }
            }
            while *others_answered.lock().unwrap() < 90 {
                group.world.sleep(millis(10)).await;
            }
            // The next one loses its power while the calls are under way, and
            // the rest of the site a round later: they are not in doubt yet
            // when the call is.
            let at = millis(600);
            assert!(group.world.now() - began < at, "seed {seed}");
            group.world.sleep(at - (group.world.now() - began)).await;
            let (lost, rest): (Vec<u64>, Vec<u64>) = site.clone().partition(|&m| id(m) == next);
            group.lose_power(lost[0]);
            group.world.sleep(ROUND).await;
            for m in rest {
                group.lose_power(m);
            }
            while answers.lock().unwrap().len() < callers.clone().count() {
                group.world.sleep(millis(50)).await;
            }
            let answers = answers.lock().unwrap();
            let failed: Vec<_> = answers.iter().filter(|got| got.is_err()).collect();
            assert!(failed.is_empty(), "seed {seed}: {failed:?}");
        });
    }
}

/// Five workers of 30 lose their power together, as when a site does, and
/// they are the first five for the key of the calls that are under way.
/// Calls of programs and of components are all answered.
#[test]
fn no_call_fails_when_a_site_is_lost_that_comes_first_for_its_key() {
    for seed in seeds().0.take(3) {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(async move {
            group.of(30).await;
            let one = group.worker(1).unwrap();
            let key = (0..u64::MAX).map(|n| n.to_be_bytes().to_vec());
            let first = |key: &Vec<u8>| one.mesh().key_order(key, true, 5);
            let key = key
                .into_iter()
                .find(|k| !first(k).contains(&one.id()))
                .unwrap();
            let site = first(&key);
            let answers = Arc::new(Mutex::new(Vec::new()));
            let (calls, callers) = (90, 25);
            let workers: Vec<Worker> = (1..=30)
                .map(|m| group.worker(m).unwrap())
                .filter(|w| !site.contains(&w.id()))
                .collect();
            for call in 0..calls {
                let (world, answers) = (group.world.clone(), answers.clone());
                let (caller, key) = (workers[call % callers].clone(), key.clone());
                let begins = millis(group.world.draw(300));
                let takes = vec![Value::Int(group.world.draw(400) as i64)];
                group.world.spawn(async move {
                    world.sleep(begins).await;
                    let began = world.now();
                    let got = if call % 2 == 0 {
                        let got = caller.call_key(&key, "w.where", takes, vec![]).await;
                        got.map(|r| r.value).map_err(|f| format!("{f:?}"))
                    } else {
                        call_as_component(caller.mesh(), Some(key), "w.where", takes).await
                    };
                    let rounds = (world.now() - began).as_secs_f64() / ROUND.as_secs_f64();
                    answers.lock().unwrap().push((rounds, got));
                });
            }
            group.world.sleep(millis(200)).await;
            for &id in &site {
                group.lose_power(group.machine_of(id));
            }
            while answers.lock().unwrap().len() < calls {
                group.world.sleep(millis(50)).await;
            }
            let answers = answers.lock().unwrap();
            let failed: Vec<_> = answers.iter().filter(|(_, got)| got.is_err()).collect();
            let waits: Vec<f64> = answers.iter().map(|&(rounds, _)| rounds).collect();
            group.befell(&format!(
                "WAITS 5 of 30 by power, by rounds: {}",
                spread(&waits)
            ));
            let last = group.last_tries();
            group.befell(&format!(
                "LAST TRIES 5 of 30 by power, {} calls, by rounds from due: {}",
                last.len(),
                tally(&last)
            ));
            assert_eq!(
                failed,
                Vec::<&(f64, Result<Value, String>)>::new(),
                "seed {seed}"
            );
            // The probe of a lost worker as in the test above, and then the last attempt
            // waits up to two rounds for news of a worker that lives: one
            // heard in a round after the call moved on is told when the
            // next begins.
            let most = waits.iter().copied().fold(0.0, f64::max);
            assert!(most <= 8.0, "seed {seed}: {most}");
        });
    }
}

/// A busy worker loses its power, and all the calls that wait for it move
/// on in the same rounds: the others share them about evenly.
#[test]
fn the_calls_of_a_lost_worker_spread_over_the_others() {
    for seed in seeds().0.take(3) {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(async move {
            group.of(30).await;
            let one = group.worker(1).unwrap();
            let two = group.worker(2).unwrap().id();
            let keys = (0..u64::MAX).map(|n| n.to_be_bytes().to_vec());
            let first = |key: &Vec<u8>| one.mesh().key_order(key, true, 1) == [two];
            let keys: Vec<Vec<u8>> = keys.into_iter().filter(first).take(290).collect();
            group.ledger.lock().unwrap().ran.clear();
            let calls = keys.len();
            let done = Arc::new(Mutex::new(Vec::new()));
            group.lose_power(2);
            for (call, key) in keys.into_iter().enumerate() {
                let caller = [1, 3][usize::from(call % 29 > 0)] + (call % 29) as u64;
                let caller = group.worker(caller.min(30)).unwrap();
                let done = done.clone();
                group.world.spawn(async move {
                    let got = caller.call_key(&key, "w.where", vec![Value::Int(5)], vec![]);
                    let got = got.await;
                    done.lock().unwrap().push(got.err());
                });
            }
            while done.lock().unwrap().len() < calls {
                group.world.sleep(millis(50)).await;
            }
            group.world.sleep(millis(1_000)).await;
            assert!(done.lock().unwrap().iter().all(Option::is_none), "seed {seed}");
            let ledger = group.ledger.lock().unwrap();
            let runs: u64 = ledger.ran.values().sum();
            let (mean, most) = (runs as f64 / 29.0, *ledger.ran.values().max().unwrap());
            group.befell(&format!(
                "SHARE {calls} calls of a lost worker: {runs} runs, {mean:.1} a worker, {most} on the busiest"
            ));
            assert!(most as f64 <= 2.0 * mean, "seed {seed}: {most} of {mean}");
        });
    }
}

/// The worker that a component's call goes to loses its power. By the law
/// of the function, another worker answers, or the component is told that
/// the outcome is not known.
#[test]
fn a_call_of_a_component_moves_on_by_the_law_of_its_function() {
    for seed in seeds().0 {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(async move {
            group.of(3).await;
            let key = group.key_of_two().await;
            let (one, two) = (group.worker(1).unwrap(), group.worker(2).unwrap().id());
            group.lose_power(2);
            let began = group.world.now();
            let may_repeat = call_as_component(one.mesh(), Some(key.clone()), "w.where", vec![]);
            let once = call_as_component(one.mesh(), Some(key), "w.echo", vec![Value::Int(1)]);
            let moved = async {
                let got = may_repeat.await;
                (
                    got,
                    (group.world.now() - began).as_secs_f64() / ROUND.as_secs_f64(),
                )
            };
            let ((answer, rounds), once) = tokio::join!(moved, once);
            let Ok(Value::Text(who)) = answer else {
                panic!("seed {seed}: {answer:?}");
            };
            assert_ne!(who, two.to_string());
            assert!(rounds < 8.0, "seed {seed}: {rounds} rounds");
            let failed = once.unwrap_err();
            assert!(
                failed.contains("whether the call ran is not known"),
                "{failed}"
            );
        });
    }
}

/// Calls that may not repeat, while a link to their worker opens, directly
/// or through a relay, and the worker ends. A call goes on only if none of
/// it left: each that is answered ran once, and none ran twice.
#[test]
fn a_once_call_goes_on_only_if_its_link_broke_before_it_left() {
    let totals = Arc::new(Mutex::new([0; 3]));
    for seed in seeds().0 {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        let totals = totals.clone();
        world.run(async move {
            group.of(5).await;
            let key = group.key_of_two().await;
            let (one, two) = (group.worker(1).unwrap(), group.worker(2).unwrap().id());
            // The link between the two breaks.
            group.world.cut(1, 2);
            group.world.sleep(millis(3_100)).await;
            if group.world.draw(2) == 0 {
                group.world.heal(1, 2);
            }
            group.world.slow_links(millis(40));
            let answers = Arc::new(Mutex::new(Vec::new()));
            let calls = 30;
            for call in 0..calls {
                let (world, answers) = (group.world.clone(), answers.clone());
                let (one, key) = (one.clone(), key.clone());
                let begins = millis(group.world.draw(150));
                group.world.spawn(async move {
                    world.sleep(begins).await;
                    let name = format!("tally {call}");
                    let args = vec![Value::Text(name.clone())];
                    let got = one.call_key(&key, "w.tally", args, vec![]).await;
                    answers.lock().unwrap().push((name, got));
                });
            }
            let ends = millis(group.world.draw(250));
            group.world.sleep(ends).await;
            group.crash(2);
            while answers.lock().unwrap().len() < calls {
                group.world.sleep(millis(50)).await;
            }
            group.world.sleep(millis(500)).await;
            let mut totals = totals.lock().unwrap();
            for (name, got) in answers.lock().unwrap().iter() {
                let ran = group.ledger.lock().unwrap().runs.get(name).copied();
                let ran = ran.unwrap_or(0);
                match got {
                    Ok(reply) => {
                        assert_eq!(ran, 1, "seed {seed}: {name}");
                        let there = reply.value == Value::Text(two.to_string());
                        totals[usize::from(!there)] += 1;
                    }
                    Err(f) => {
                        assert!(ran <= 1, "seed {seed}: {name} ran {ran} times: {f:?}");
                        totals[2] += 1;
                    }
                }
            }
        });
    }
    // Which ends are met depends on the draws: each is checked as it
    // comes, and the one that is rarest by draw, not known, also below.
    let totals = totals.lock().unwrap();
    println!("ONCE there, elsewhere, not known: {totals:?}");
}

/// A call that may not repeat has left on its link when its worker ends:
/// whether it ran is not known, the caller is told so, and the call goes
/// to no other worker.
#[test]
fn a_once_call_that_left_is_not_known_once_its_worker_ends() {
    for seed in seeds().0 {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        let ledger = group.ledger.clone();
        world.run(async move {
            group.of(5).await;
            let key = group.key_of_two().await;
            let one = group.worker(1).unwrap();
            let two = group.worker(2).unwrap().id();
            one.mesh().member_link(two).await.unwrap();
            // The call reaches two, which stands still and then ends.
            group.stall(2, millis(10_000));
            let args = vec![Value::Text("left".into())];
            let call = one.call_key(&key, "w.tally", args, vec![]);
            let ends = async {
                group.world.sleep(millis(1_000)).await;
                group.crash(2);
            };
            let (got, ()) = tokio::join!(call, ends);
            let failed = format!("{:?}", got.unwrap_err());
            assert!(
                failed.contains("whether the call ran is not known"),
                "seed {seed}: {failed}"
            );
        });
        let runs = ledger.lock().unwrap().runs.get("left").copied();
        assert_eq!(runs, None, "seed {seed}");
    }
}

/// A call that may not repeat, whose link to its first worker broke
/// before it left, goes on to the next worker, and runs there once.
#[test]
fn a_once_call_whose_link_broke_before_it_left_goes_on() {
    for seed in seeds().0 {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        let ledger = group.ledger.clone();
        world.run(async move {
            group.of(5).await;
            let key = group.key_of_two().await;
            let one = group.worker(1).unwrap();
            let two = group.worker(2).unwrap().id();
            one.mesh().member_link(two).await.unwrap();
            // Its links break, and nobody listens there: no link opens.
            group.crash(2);
            group.world.sleep(millis(100)).await;
            let args = vec![Value::Text("gone on".into())];
            let got = one.call_key(&key, "w.tally", args, vec![]).await;
            let reply = got.unwrap_or_else(|f| panic!("seed {seed}: {f:?}"));
            assert_ne!(reply.value, Value::Text(two.to_string()), "seed {seed}");
        });
        let runs = ledger.lock().unwrap().runs.get("gone on").copied();
        assert_eq!(runs, Some(1), "seed {seed}");
    }
}

/// One worker, as a front that others call, waits for 290 calls that take
/// two rounds each when five of 30 lose their power. All are answered. The
/// last attempts run on the front itself, which is the surest worker.
#[test]
fn a_front_worker_stands_in_for_a_lost_site() {
    for seed in seeds().0.take(3) {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(async move {
            group.of(30).await;
            let one = group.worker(1).unwrap();
            group.ledger.lock().unwrap().ran.clear();
            let failed = Arc::new(Mutex::new(Vec::new()));
            for call in 0..290u64 {
                let (one, failed) = (one.clone(), failed.clone());
                group.world.spawn(async move {
                    let (key, takes) = (call.to_be_bytes(), vec![Value::Int(2_000)]);
                    let got = match call % 2 {
                        0 => one.call_key(&key, "w.where", takes, vec![]).await,
                        _ => one.call_any("w.where", takes, vec![]).await,
                    };
                    failed.lock().unwrap().push(got.err());
                });
            }
            group.world.sleep(millis(1_000)).await;
            let before = group.ledger.lock().unwrap().ran.clone();
            let lost: Vec<WorkerId> = (2..=6).map(|m| group.worker(m).unwrap().id()).collect();
            let waited: u64 = lost.iter().filter_map(|w| before.get(w)).sum();
            (2..=6).for_each(|m| group.lose_power(m));
            while failed.lock().unwrap().len() < 290 {
                group.world.sleep(millis(50)).await;
            }
            group.world.sleep(millis(2_500)).await;
            let failed: Vec<Failure> = failed.lock().unwrap().iter().flatten().cloned().collect();
            assert_eq!(failed, [], "seed {seed}");
            let ran = group.ledger.lock().unwrap().ran.clone();
            let new = |w: &WorkerId| ran.get(w).unwrap_or(&0) - before.get(w).unwrap_or(&0);
            let all: u64 = ran.keys().map(new).sum();
            let others = ran.keys().filter(|&&w| w != one.id()).map(new).max();
            group.befell(&format!(
                "FRONT {waited} calls waited for the lost: {all} new attempts, {} on the front, {} on the busiest other",
                new(&one.id()),
                others.unwrap_or(0),
            ));
            assert!(all <= 2 * waited, "seed {seed}");
        });
    }
}

/// What it costs to watch a busy worker that is well: 30 others each wait
/// 30 rounds for an answer of it.
#[test]
fn long_calls_to_a_worker_that_is_well_cost_few_probes() {
    let rounds = 30;
    let count = |calls: bool| {
        let world = World::new(1);
        let group = Group::new(1, &world);
        let counted = Arc::new(Mutex::new((0, 0)));
        let got = counted.clone();
        world.run(async move {
            group.of(31).await;
            let two = group.worker(2).unwrap().id();
            group.world.sleep(ROUND * 5).await;
            let before = group.world.traffic(2);
            for machine in (1..=31).filter(|&m| calls && m != 2) {
                let caller = group.worker(machine).unwrap();
                group.world.spawn(async move {
                    let mesh = caller.mesh();
                    let keys = (0..u64::MAX).map(|n| n.to_be_bytes().to_vec());
                    let key = keys
                        .into_iter()
                        .find(|k| mesh.key_order(k, true, 1) == [two]);
                    let takes = vec![Value::Int(rounds * 1_000)];
                    let deadline = mesh.driver.deadline(ROUND * 60);
                    let from = crate::mesh::Origin::default();
                    let got = mesh.route(
                        "w.where".into(),
                        takes,
                        vec![],
                        key.unwrap(),
                        deadline,
                        from,
                    );
                    assert_eq!(got.await.unwrap().0, Value::Text(two.to_string()));
                });
            }
            group.world.sleep(ROUND * (rounds as u32 + 1)).await;
            let after = group.world.traffic(2);
            *got.lock().unwrap() = (after.0 - before.0, after.1 - before.1);
        });
        *counted.lock().unwrap()
    };
    let (idle, busy) = (count(false), count(true));
    println!("PROBES idle {idle:?}, with 30 calls of {rounds} rounds {busy:?} (frames, bytes)");
    // A call and its answer, and a ping and an ack for each of 8 probes.
    assert!(
        busy.0 - idle.0 <= 30 * 2 * 9 + idle.0 / 4,
        "{idle:?} {busy:?}"
    );
}
