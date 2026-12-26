//! What each operation costs a group of whole workers, and what a worker
//! costs that has nothing to do: frames, bytes, messages that follow one
//! another, and syncs, counted by the links and the storage of the world.
//!
//! [`count_costs`] counts for the sizes and seeds that its environment
//! names, and writes what it found as JSON:
//!
//! ```text
//! NOXERVE_COUNT_MEMBERS=3,30 NOXERVE_COUNT_SEEDS=1,2 NOXERVE_COUNT_TO=counts.json \
//!     cargo test --release -p noxerve-runtime --lib count_costs -- --ignored --nocapture
//! ```
//!
//! `NOXERVE_COUNT_PARTS=operations,maps` counts only those parts ([`Part`]),
//! so that CI counts each part in a job of its own and merges the runs.
//!
//! An operation is run by workers drawn from the seed, one after the other,
//! on keys of its own. Counted are the messages of its own mechanism from
//! its start until the last one that it causes, so neither membership nor
//! the messages that open a link are in it; those are in what an idle
//! worker sends, and the count of open links goes with them. What it costs
//! to replace a lost holder is in [`lost`], what it costs a group to form,
//! until it is quiet, in [`forms`], and what it costs a whole group to come
//! back from a restart in [`restarts`].
//!
//! Each part of the count runs in a world of its own, built from the same
//! seed ([`Part`]), so a change to one mechanism moves only the counts of
//! the parts that use it.

use serde_json::{Map, Value as Json, json};

use super::*;

mod forms;
mod least;
mod lost;
mod promises;
mod restarts;

use crate::sim::meter::{Count, Of, Sent, all};

/// How often each operation runs.
const TIMES: u64 = 48;

/// How often the hold is acquired, confirmed, handed over and released:
/// often enough that the mean time to acquire, which depends on where in
/// its round the worker drawn asks, stays the same from seed to seed.
const HOLDERS: u64 = 24;

/// The costs of a worker that does nothing, and of one while every worker
/// waits for one hold.
const IDLE: &str = "idle worker, each round";
const CONTESTED: &str = "idle worker, hold contested, each round";

/// A write to a map until every worker has it, and what a kept record of a
/// call with an effect key costs the group.
const MAP_WRITE: &str = "map, write until every worker has it";
const EFFECT_KEPT: &str = "effect key, kept, each round";

/// A compare-and-set that finds another value than it expects.
const LOSING_SWAP: &str = "register, compare-and-set that finds another value";

/// The first use of a hold, until every worker knows its voters' keys.
const KEYS_LEARNT: &str = "hold, first use until every worker knows the voters";

/// The messages and files of each mechanism. A state object's directory is
/// its name in hexadecimal.
const CALL: Of = Of {
    kinds: &["call"],
    files: &[],
};
const EFFECTS: Of = Of {
    kinds: &["call", "effects."],
    files: &["6e6f78657276653a65666665637473"],
};
const REGISTER: Of = Of {
    kinds: &["register"],
    files: &["73756d"],
};
const MAP: Of = Of {
    kinds: &["map.delta", "map.repair"],
    files: &[],
};
const KEYS: Of = Of {
    kinds: &["hold.ask", "hold.vote"],
    files: &[],
};
const HOLD: Of = Of {
    kinds: &["hold"],
    files: &["holds"],
};
const BLOB: Of = Of {
    kinds: &["blob"],
    files: &["blobs"],
};

/// One protocol round.
const ROUND: Duration = Duration::from_secs(1);

/// How many rounds idle workers are watched: one exchange of member lists
/// for each worker, or two.
fn rounds(members: u64) -> u64 {
    let lists = noxerve_membership::Config::default().sync_rounds_for(members as usize);
    u64::from(lists).max(60)
}

/// What one run of an operation cost.
struct Cost {
    /// How long until the operation returned.
    took: Duration,
    /// Until the operation returned.
    before: Sent,
    /// With what followed.
    sent: Sent,
    kinds: BTreeMap<String, Sent>,
    chain: u32,
    writes: u64,
    syncs: u64,
    /// The most syncs at one worker.
    syncs_at_one: u64,
    stored: u64,
}

/// A group whose workers have full member records: a package digest, a node
/// name, the voters of a hold, and the workers that link to them.
#[derive(Clone)]
struct Counted {
    world: World,
    up: Arc<Mutex<Vec<(Home, Worker)>>>,
    /// The costs of each operation, in the order they were counted.
    costs: Arc<Mutex<BTreeMap<&'static str, Vec<Cost>>>>,
}

impl Counted {
    async fn start(&self, machine: u64) {
        // Through up to three others, spread over the group.
        let there: Vec<u64> = (self.workers().iter()).map(|(h, _)| h.machine).collect();
        let before = there.len() as u64;
        let through: BTreeSet<u64> = (0..before.min(3))
            .map(|i| there[((machine * 7 + i * 13) % before) as usize])
            .collect();
        self.start_through(machine, through).await;
    }

    /// Starts the worker of `machine`, given the addresses of `through`.
    async fn start_through(&self, machine: u64, through: BTreeSet<u64>) {
        let key = World::key(machine);
        let home = self.world.home(machine, &key);
        let functions = Functions::new()
            .add("w.echo", |req| async move {
                Ok(Reply::new(req.arg(0)?.clone()))
            })
            .add_keyed(
                "w.once",
                0,
                |_| async move { Ok(Reply::new(Value::Int(1))) },
            );
        let mut builder = Worker::builder(SERVICE)
            .key(key)
            .admit_any()
            .digest("5a".repeat(32))
            .node(format!("node-{machine:04}.rack-07.example"))
            .listen(format!("quic://127.0.0.1:{machine}"))
            .data_dir("data")
            .register("sum")
            .map("notes")
            .blob("files")
            .hold("lead")
            .functions(functions)
            .driver(home.driver());
        for other in through {
            builder = builder.join(format!("quic://127.0.0.1:{other}"));
        }
        let worker = builder.start().await;
        let worker = worker.unwrap_or_else(|e| panic!("worker {machine} did not start: {e}"));
        self.up.lock().unwrap().push((home, worker));
    }

    fn workers(&self) -> Vec<(Home, Worker)> {
        self.up.lock().unwrap().clone()
    }

    fn members(&self) -> u64 {
        self.up.lock().unwrap().len() as u64
    }

    /// A worker drawn from the seed.
    fn any(&self) -> (Home, Worker) {
        let up = self.up.lock().unwrap();
        let nth = self.world.draw(up.len() as u64) as usize;
        up[nth].clone()
    }

    /// Waits until every worker sees every other.
    async fn whole(&self) {
        let workers = self.workers();
        for _ in 0..2_400 {
            if workers
                .iter()
                .all(|(_, w)| w.peers().len() == workers.len() && !w.is_catching_up())
            {
                return;
            }
            self.world.sleep(millis(250)).await;
        }
        panic!("the group is not whole after ten minutes");
    }

    /// Runs `operation` on `home`, and counts what `of` names until
    /// `settle` after it returned.
    async fn cost<T>(
        &self,
        name: &'static str,
        of: Of,
        settle: u64,
        home: &Home,
        operation: impl Future<Output = T>,
    ) -> T {
        let begun = self.world.now();
        self.world.count(of);
        let result = operation.await;
        let took = self.world.now() - begun;
        let (before, chain) = self.world.so_far(home);
        self.world.sleep(millis(settle)).await;
        let count = self.world.counted();
        let disk = count.disk();
        let cost = Cost {
            took,
            before,
            sent: count.total(),
            kinds: count.kinds(),
            chain,
            writes: disk.writes,
            syncs: disk.syncs,
            syncs_at_one: count.stored.values().map(|s| s.syncs).max().unwrap_or(0),
            stored: disk.bytes,
        };
        let mut costs = self.costs.lock().unwrap();
        costs.entry(name).or_default().push(cost);
        result
    }

    /// Calls, and the state kinds.
    async fn operations(&self) {
        for n in 0..TIMES {
            let key = format!("key {n}").into_bytes();
            let text = Value::Text(String::from_utf8(key.clone()).unwrap());
            let args = || vec![text.clone()];

            let (home, w) = self.any();
            let call = w.call_any("w.echo", args(), vec![]);
            let reply = self.cost("call, any worker", CALL, 100, &home, call);
            assert_eq!(reply.await.unwrap().value, text);

            let (home, w) = self.any();
            let call = w.call_key(&key, "w.echo", args(), vec![]);
            let reply = self.cost("call, by key", CALL, 100, &home, call);
            assert_eq!(reply.await.unwrap().value, text);

            let (home, w) = self.any();
            let call = w.call_key(&key, "w.once", args(), vec![]);
            let reply = self.cost("call, with an effect key", EFFECTS, 400, &home, call);
            assert_eq!(reply.await.unwrap().value, Value::Int(1));

            let sum = |w: &Worker| w.register("sum").unwrap();
            let (home, w) = self.any();
            let (first, second) = (Value::Int(1), Value::Int(2));
            let sums = sum(&w);
            let put = sums.put(&key, &first, vec![]);
            let put = self.cost("register, first write of a key", REGISTER, 200, &home, put);
            put.await.unwrap();

            let (home, w) = self.any();
            let sums = sum(&w);
            let get = self.cost("register, read", REGISTER, 200, &home, sums.get(&key));
            assert_eq!(get.await.unwrap().unwrap().value, first);

            let (home, w) = self.any();
            let sums = sum(&w);
            let put = sums.put(&key, &second, vec![]);
            let put = self.cost("register, write", REGISTER, 200, &home, put);
            put.await.unwrap();

            let (home, w) = self.any();
            let sums = sum(&w);
            let swap = sums.compare_and_set(&key, Some(&second), Some(&first), vec![]);
            let swap = self.cost("register, compare-and-set", REGISTER, 200, &home, swap);
            assert!(matches!(swap.await.unwrap(), Swap::Done));

            // The same again: the register holds the other value now.
            let (home, w) = self.any();
            let sums = sum(&w);
            let swap = sums.compare_and_set(&key, Some(&second), Some(&first), vec![]);
            let swap = self.cost(LOSING_SWAP, REGISTER, 200, &home, swap);
            assert!(matches!(swap.await.unwrap(), Swap::Found(_)));
        }
    }

    /// Writes to a map of some hundred entries, each until every worker has
    /// it, while the workers exchange their digests.
    async fn maps(&self) -> Json {
        const ENTRIES: u64 = 200;
        const VALUE: usize = 1 << 10;
        const WRITES: u64 = 3;
        let notes = |w: &Worker| w.map("notes").unwrap();
        let value = |n: u64| Value::Bytes(vec![n as u8; VALUE]);
        let (_, w) = self.any();
        for n in 0..ENTRIES {
            let key = format!("entry {n:03}");
            let put = notes(&w).put(key.as_bytes(), &value(n), vec![]).await;
            put.unwrap();
        }
        for n in 0..ENTRIES {
            self.spread(format!("entry {n:03}").as_bytes()).await;
        }
        self.world.sleep(10 * ROUND).await;
        let begun = self.world.now();
        self.world.count(MAP);
        let mut first = Sent::default();
        for n in 0..WRITES {
            let (home, w) = self.any();
            let key = format!("entry {n:03}, new");
            let (before, _) = self.world.so_far(&home);
            let put = notes(&w).put(key.as_bytes(), &value(n), vec![]).await;
            put.unwrap();
            // The copies for the replicas are sent at once.
            self.world.sleep(millis(20)).await;
            let (after, _) = self.world.so_far(&home);
            first.frames += after.frames - before.frames;
            first.bytes += after.bytes - before.bytes;
            self.spread(key.as_bytes()).await;
        }
        let rounds = (self.world.now() - begun).as_secs_f64() / WRITES as f64;
        let count = self.world.counted();
        let (sent, writes) = (count.total(), WRITES as f64);
        let copies = writes * (self.members() - 1) as f64;
        json!({
            "before": {
                "frames": first.frames as f64 / writes,
                "bytes": first.bytes as f64 / writes,
            },
            "frames": sent.frames as f64 / writes,
            "bytes": sent.bytes as f64 / writes,
            "rounds": rounds,
            "bytes for each byte delivered": sent.bytes as f64 / copies / VALUE as f64,
            "kinds": kinds(&count, writes),
        })
    }

    /// Waits until every worker has the entry `key`.
    async fn spread(&self, key: &[u8]) {
        let workers = self.workers();
        let has = |w: &Worker| w.mesh().state.holds_entry("notes", key);
        for _ in 0..6_000 {
            if workers.iter().all(|(_, w)| has(w)) {
                return;
            }
            self.world.sleep(millis(100)).await;
        }
        panic!("not every worker has the entry after ten minutes");
    }

    /// What the records of the calls with an effect key cost, while nobody
    /// calls: each of them in a round.
    async fn kept(&self) -> Json {
        self.world.count(EFFECTS);
        self.world.sleep(60 * ROUND).await;
        let count = self.world.counted();
        let one = 60.0 * TIMES as f64;
        let sent = count.total();
        json!({
            "frames": sent.frames as f64 / one,
            "bytes": sent.bytes as f64 / one,
            "kinds": kinds(&count, one),
        })
    }

    async fn blobs(&self) {
        // Who asks whom for a blob's chunks varies from one put to the
        // next, so the small one runs as often as the other operations.
        for (name, size, times) in [
            ("blob, put of 4 KiB", 4 << 10, TIMES),
            ("blob, put of 1 MiB", 1 << 20, 3),
        ] {
            for n in 0..times {
                let (home, w) = self.any();
                let bytes: Vec<u8> = (0..size as u64)
                    .map(|i| (i * 31 + i / 251 + n) as u8)
                    .collect();
                let files = w.blob("files").unwrap();
                let put = self.cost(name, BLOB, 3_000, &home, files.put(&bytes));
                let _ = put.await.unwrap();
            }
        }
    }

    /// The first use of the hold settles who votes, and every worker then
    /// asks the voters for their keys, once.
    async fn first_use(&self) {
        let lead = |w: &Worker| w.hold("lead").unwrap();
        let (home, w) = self.any();
        let workers = self.workers();
        let first = async {
            lead(&w).acquire().await.unwrap();
            let known = || workers.iter().all(|(_, w)| lead(w).voter_set().is_some());
            self.until(known).await;
        };
        self.cost(KEYS_LEARNT, KEYS, 0, &home, first).await;
        self.world.sleep(Duration::from_secs(10)).await;
        lead(&w).release().await.unwrap();
        self.world.sleep(Duration::from_secs(5)).await;
    }

    async fn holds(&self) {
        let lead = |w: &Worker| w.hold("lead").unwrap();
        self.first_use().await;
        for _ in 0..HOLDERS {
            let (home, w) = self.any();
            let next = loop {
                let (_, next) = self.any();
                if next.id() != w.id() {
                    break next;
                }
            };
            // A confirm round of its own follows a grant after half a
            // second, so each part is over before.
            let part = async |name, operation| {
                let operation: BoxFuture<'_, ()> = operation;
                self.cost(name, HOLD, 120, &home, operation).await;
            };
            let hold = lead(&w);
            let acquire = async { _ = hold.acquire().await.unwrap() };
            part("hold, acquire", Box::pin(acquire)).await;
            let confirm = async { _ = hold.confirm().await.unwrap() };
            part("hold, confirm", Box::pin(confirm)).await;
            let handover = async { hold.handover(next.id()).await.unwrap() };
            part("hold, handover", Box::pin(handover)).await;
            lead(&next).release().await.unwrap();
            self.world.sleep(Duration::from_secs(2)).await;
        }
    }

    /// What every worker sends in a round while no program does anything.
    async fn idle(&self) -> Json {
        let workers = self.workers();
        let rounds = rounds(self.members());
        self.world.count(Of::ALL);
        self.world.sleep(rounds as u32 * ROUND).await;
        let count = self.world.counted();
        let links: Vec<u64> = (workers.iter())
            .map(|(_, w)| w.table_sizes().0 as u64)
            .collect();
        let sent: Vec<Sent> = (workers.iter())
            .map(|(home, _)| count.sent.get(&home.id).map(all).unwrap_or_default())
            .collect();
        let rounds = rounds as f64;
        let one = rounds * workers.len() as f64;
        let most = |of: fn(&Sent) -> u64| sent.iter().map(of).max().unwrap_or(0) as f64 / rounds;
        let total = count.total();
        let (frames, bytes) = (total.frames as f64 / one, total.bytes as f64 / one);
        let (most_frames, most_bytes) = (most(|s| s.frames), most(|s| s.bytes));
        json!({
            "frames": frames,
            "bytes": bytes,
            "links": links.iter().sum::<u64>() as f64 / links.len() as f64,
            "syncs": count.disk().syncs as f64 / one,
            "busiest": {"frames": most_frames, "bytes": most_bytes, "links": links.iter().max()},
            // The busiest worker ÷ the mean.
            "balance": {"frames": most_frames / frames, "bytes": most_bytes / bytes},
            "kinds": kinds(&count, one),
        })
    }

    /// Every worker waits for the hold, and the one that has it keeps it.
    async fn contend(&self) {
        for (home, w) in self.workers() {
            self.wait_for_the_hold(&home, &w);
        }
    }

    /// `w` waits for the hold, and keeps it once it has it.
    fn wait_for_the_hold(&self, home: &Home, w: &Worker) {
        let hold = w.hold("lead").unwrap();
        let contends = async move {
            let _token = hold.acquire().await;
            std::future::pending::<()>().await;
        };
        self.world.add(home.id, Box::pin(contends));
    }

    /// Nobody waits for the hold any more.
    async fn stop_contending(&self) {
        for (_, w) in self.workers() {
            // All but one do not have it.
            let _ = w.hold("lead").unwrap().release().await;
        }
    }

    /// The mean cost of each operation. A call that its own worker serves
    /// sends nothing: how many did stands apart, and the costs are those of
    /// a call that travelled.
    fn means(&self) -> Map<String, Json> {
        let members = self.members();
        let costs = self.costs.lock().unwrap();
        let means = costs.iter().map(|(name, costs)| {
            let is_call = name.starts_with("call, ");
            let travelled = |c: &&Cost| !is_call || c.sent.frames > 0;
            let all = costs.len() as f64;
            let costs: Vec<&Cost> = costs.iter().filter(travelled).collect();
            let stayed = 1.0 - costs.len() as f64 / all;
            let mean = |of: &dyn Fn(&Cost) -> u64| {
                costs.iter().map(|c| of(c)).sum::<u64>() as f64 / costs.len() as f64
            };
            let named: BTreeSet<&String> = costs.iter().flat_map(|c| c.kinds.keys()).collect();
            let of = |kind: &str, c: &Cost| c.kinds.get(kind).copied().unwrap_or_default();
            let kinds: Map<String, Json> = named
                .into_iter()
                .map(|k| {
                    let frames = mean(&|c| of(k, c).frames);
                    let bytes = mean(&|c| of(k, c).bytes);
                    (k.clone(), json!({"frames": frames, "bytes": bytes}))
                })
                .collect();
            if costs.is_empty() {
                return (name.to_string(), json!({"stayed": stayed}));
            }
            let mut cost = json!({
                "before": {
                    "frames": mean(&|c| c.before.frames),
                    "bytes": mean(&|c| c.before.bytes),
                },
                "frames": mean(&|c| c.sent.frames),
                "bytes": mean(&|c| c.sent.bytes),
                "chain": mean(&|c| c.chain.into()),
                "rounds": mean(&|c| c.took.as_micros() as u64) / ROUND.as_micros() as f64,
                "writes": mean(&|c| c.writes),
                "syncs": mean(&|c| c.syncs),
                "syncs at one worker": mean(&|c| c.syncs_at_one),
                "stored": mean(&|c| c.stored),
                "kinds": kinds,
            });
            if is_call {
                cost["stayed"] = json!(stayed);
            }
            if let Some(least) = least::least(name, members) {
                cost["least"] = least;
            }
            (name.to_string(), cost)
        });
        means.collect()
    }
}

/// The frames and bytes of each kind, for each of `one`.
fn kinds(count: &Count, one: f64) -> Map<String, Json> {
    let kinds = count.kinds().into_iter().map(|(kind, sent)| {
        let (frames, bytes) = (sent.frames as f64 / one, sent.bytes as f64 / one);
        (kind, json!({"frames": frames, "bytes": bytes}))
    });
    kinds.collect()
}

/// The parts of a count. Each is counted in a world of its own, built from
/// the same seed. Every world forms the group and uses the hold once, so a
/// change to either moves every part; a change to anything else moves only
/// the parts that use it: a change to calls, say, leaves the counts of a
/// hold's replacement as they were.
#[derive(Clone, Copy, Debug)]
enum Part {
    /// The group forms, and then uses its hold.
    Forms,
    Idle,
    Contested,
    /// Calls, the state kinds, and what kept effect keys cost.
    Operations,
    Maps,
    Losses,
    /// Every worker crashes at once, and starts again with its data.
    Restarts,
}

impl Part {
    const ALL: [(Part, &'static str); 7] = [
        (Part::Forms, "forms"),
        (Part::Idle, "idle"),
        (Part::Contested, "contested"),
        (Part::Operations, "operations"),
        (Part::Maps, "maps"),
        (Part::Losses, "losses"),
        (Part::Restarts, "restarts"),
    ];

    /// The parts that `NOXERVE_COUNT_PARTS` names, by the names of
    /// [`Part::ALL`], or every part.
    fn named() -> Vec<Part> {
        let Ok(text) = std::env::var("NOXERVE_COUNT_PARTS") else {
            return Part::ALL.map(|(part, _)| part).to_vec();
        };
        let part = |name: &str| {
            let found = Part::ALL.iter().find(|(_, n)| *n == name.trim());
            found
                .unwrap_or_else(|| panic!("NOXERVE_COUNT_PARTS: no part is named {name:?}"))
                .0
        };
        text.split(',').map(part).collect()
    }
}

/// The costs that `parts` count in a group of `members` workers, in the
/// runs of `seed`.
fn costs_of(members: u64, seed: u64, parts: &[Part]) -> Json {
    let mut costs = Map::new();
    for &part in parts {
        costs.extend(counted_in(members, seed, part));
    }
    json!({"members": members, "seed": seed, "costs": costs})
}

/// The costs that `part` counts, in a world of its own built from `seed`.
/// Every world forms the same group of `members` workers. All but the
/// first then use the hold once, as the first does before it counts the
/// hold, so that every member record names the voters, and wait until the
/// group is quiet; what that cost is not counted.
fn counted_in(members: u64, seed: u64, part: Part) -> Map<String, Json> {
    let world = World::new(seed);
    world.lean();
    let group = Counted {
        world: world.clone(),
        up: Arc::default(),
        costs: Arc::default(),
    };
    world.run(async move {
        let told = || {
            let now = group.world.now();
            eprintln!("{members} members, seed {seed}, {now:?}: counted {part:?}");
        };
        let mut costs = Map::new();
        let forms = group.forms(members).await;
        if let Part::Forms = part {
            costs.insert(forms::FORMS.into(), forms);
            group.holds().await;
            costs.extend(group.means());
            told();
            return costs;
        }
        group.first_use().await;
        group.costs.lock().unwrap().clear();
        // At least a minute, then until no news is left to pass on.
        group.world.sleep(60 * ROUND).await;
        group.quiet().await;
        match part {
            Part::Forms => unreachable!("counted above"),
            Part::Idle => {
                costs.insert(IDLE.into(), group.idle().await);
            }
            Part::Contested => {
                group.contend().await;
                // Until the hold is with the worker that ranks first.
                let rest = (60 + members / 4) as u32 * ROUND;
                group.world.sleep(rest).await;
                costs.insert(CONTESTED.into(), group.idle().await);
            }
            Part::Operations => {
                group.operations().await;
                group.blobs().await;
                let kept = group.kept().await;
                costs.extend(group.means());
                costs.insert(EFFECT_KEPT.into(), kept);
            }
            Part::Maps => {
                let mut map = group.maps().await;
                map["least"] = json!(least::least(MAP_WRITE, members));
                costs.insert(MAP_WRITE.into(), map);
            }
            Part::Losses => {
                let said = |what: &str| eprintln!("{members} members, seed {seed}: {what}");
                costs.extend(group.losses(&said).await);
            }
            Part::Restarts => {
                costs.insert(restarts::RESTARTS.into(), group.restarts().await);
            }
        }
        told();
        costs
    })
}

/// The numbers that the environment variable `name` lists.
fn listed(name: &str, or: &str) -> Vec<u64> {
    let text = std::env::var(name).unwrap_or(or.into());
    (text.split(','))
        .map(|n| n.trim().parse().unwrap_or_else(|e| panic!("{name}: {e}")))
        .collect()
}

#[test]
#[ignore = "counts for the sizes and seeds that the environment names"]
fn count_costs() {
    let sizes = listed("NOXERVE_COUNT_MEMBERS", "3");
    let seeds = listed("NOXERVE_COUNT_SEEDS", "1");
    let parts = Part::named();
    let parts = &parts;
    let mut runs = Vec::new();
    for members in sizes {
        let of_size = std::thread::scope(|s| {
            let runs: Vec<_> = (seeds.iter())
                .map(|&seed| s.spawn(move || costs_of(members, seed, parts)))
                .collect();
            let ended = runs.into_iter().map(|r| r.join().expect("a run"));
            ended.collect::<Vec<_>>()
        });
        runs.extend(of_size);
    }
    let text =
        serde_json::to_string_pretty(&json!({ "runs": runs, "declared": promises::promises() }))
            .unwrap();
    match std::env::var("NOXERVE_COUNT_TO") {
        Ok(path) => std::fs::write(path, text).unwrap(),
        Err(_) => println!("{text}"),
    }
}
