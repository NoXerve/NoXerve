//! The searches over [`World`]: every state, or random walks.

use std::collections::BTreeSet;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use noxerve_placement::WorkerId;

use super::super::sim::Rng;
use super::{Rules, Step, World};

#[derive(Debug, Default)]
pub(super) struct Found {
    pub(super) states: usize,
    /// The steps to a wrong world.
    pub(super) wrong: Option<Vec<Step>>,
    /// In how many worlds everything ended.
    pub(super) ended: usize,
    /// The search stopped at its limit.
    pub(super) cut: bool,
}

/// The steps that led to a world, the last one first.
struct Way(Option<(Step, Arc<Way>)>);

impl Way {
    fn steps(&self) -> Vec<Step> {
        let mut steps = Vec::new();
        let mut at = self;
        while let Some((step, before)) = &at.0 {
            steps.push(step.clone());
            at = before;
        }
        steps.reverse();
        steps
    }
}

fn print(w: &World) -> u64 {
    let mut h = Fx::default();
    w.hash(&mut h);
    h.finish()
}

/// The fingerprint of a world, as FxHash takes it, with a last mix of its
/// bits: fast, and no defence against chosen input, which a search does not
/// need. Like the hasher of the standard library, it gives 64 bits. Worlds
/// are told apart by it alone, not compared in full: two that share it are
/// taken for one, which a share of 100 million worlds does about once in
/// 3,000. That chance is accepted, not ruled out.
#[derive(Default)]
struct Fx(u64);

impl Fx {
    fn add(&mut self, word: u64) {
        self.0 = (self.0.rotate_left(5) ^ word).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}

impl Hasher for Fx {
    fn write(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks(8) {
            let mut word = [0; 8];
            word[..chunk.len()].copy_from_slice(chunk);
            self.add(u64::from_le_bytes(word));
        }
    }

    fn write_u8(&mut self, n: u8) {
        self.add(n.into());
    }

    fn write_u16(&mut self, n: u16) {
        self.add(n.into());
    }

    fn write_u32(&mut self, n: u32) {
        self.add(n.into());
    }

    fn write_u64(&mut self, n: u64) {
        self.add(n);
    }

    fn write_usize(&mut self, n: usize) {
        self.add(n as u64);
    }

    fn finish(&self) -> u64 {
        // The last mix of splitmix64.
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
}

/// Every world, deep first, up to `limit` of them.
pub(super) fn search(rank: &[WorkerId], rules: Rules, limit: usize) -> Found {
    search_share(rank, rules, limit, Share { index: 0, of: 1 })
}

/// One of `of` shares of a search, the `index`-th, counted from 0: the
/// worlds in which no worker lost its state yet, which every share sees,
/// and those in which worker `id` lost it, starting again through worker
/// `by`, where `id + 4 × by` leaves `index` divided by `of`. With `of` up
/// to 4 that is the worker that lost its state alone, which is told apart
/// in every world after by its incarnation, so those shares see only the
/// worlds before a loss twice. 8 and 16 split the losses of one worker by
/// the worker it starts again through, for a worker whose losses are more
/// worlds than one search may take, so `1/16`, `9/16` and `13/16` are the
/// losses of worker 1, through worker 4, 2 and 3. Those shares reach most
/// worlds after the loss again, as steps taken in another order lead to
/// one world, and each is about as large as their whole; a run has one loss
/// at most, so they too see every world together.
#[derive(Clone, Copy, Debug)]
pub(super) struct Share {
    pub(super) index: u8,
    pub(super) of: u8,
}

impl Share {
    /// Whether the share takes `step`.
    fn takes(self, step: &Step) -> bool {
        match step {
            Step::Lose(id, by) => {
                (id + 4 * by) % WorkerId::from(self.of) == WorkerId::from(self.index)
            }
            _ => true,
        }
    }
}

/// A world to search, and the way to it.
type Item = (World, Arc<Way>);

/// The worlds of one share of a search, up to `limit` of them, on every
/// core of the machine. Each thread searches deep first from a stack of
/// its own, and passes worlds to a common pool while another thread has
/// none. A world's fingerprint goes in one set that every thread shares,
/// so each world is searched once, by the first thread to reach it, and
/// the worlds searched, and their count, are those of a search on one core.
/// Which wrong world is shown, if several are, may differ.
pub(super) fn search_share(rank: &[WorkerId], rules: Rules, limit: usize, share: Share) -> Found {
    assert!(
        share.of == 1 || rules.losses <= 1,
        "one loss at most, in one share"
    );
    assert!(rules.workers <= 4, "workers 1 to 4, for the shares");
    let first = World::new(rules);
    let shared = Shared {
        seen: (0..SEEN_SHARDS).map(|_| Mutex::default()).collect(),
        pool: Mutex::new(Pool::default()),
        wake: Condvar::new(),
        hungry: AtomicUsize::new(0),
        states: AtomicUsize::new(0),
        ended: AtomicUsize::new(0),
        stop: AtomicBool::new(false),
        wrong: Mutex::new(None),
        cut: AtomicBool::new(false),
    };
    shared.first_time(print(&first));
    shared
        .pool
        .lock()
        .expect("the pool")
        .items
        .push((first, Arc::new(Way(None))));
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| shared.search(rank, rules, limit, share, threads));
        }
    });
    Found {
        states: shared.states.into_inner(),
        wrong: shared.wrong.into_inner().expect("the wrong way"),
        ended: shared.ended.into_inner(),
        cut: shared.cut.into_inner(),
    }
}

/// Shards of the set of fingerprints seen, each under a lock of its own.
const SEEN_SHARDS: usize = 256;

/// The worlds no thread has taken yet, and how many threads wait for one.
#[derive(Default)]
struct Pool {
    items: Vec<Item>,
    waiting: usize,
    done: bool,
}

/// What the threads of a search share.
struct Shared {
    seen: Vec<Mutex<BTreeSet<u64>>>,
    pool: Mutex<Pool>,
    wake: Condvar,
    /// How many threads wait for worlds, read without the pool's lock.
    hungry: AtomicUsize,
    states: AtomicUsize,
    ended: AtomicUsize,
    stop: AtomicBool,
    wrong: Mutex<Option<Vec<Step>>>,
    cut: AtomicBool,
}

impl Shared {
    /// Whether the world of fingerprint `print` is seen for the first time.
    fn first_time(&self, print: u64) -> bool {
        let shard = (print >> 56) as usize % SEEN_SHARDS;
        self.seen[shard].lock().expect("a shard").insert(print)
    }

    /// One thread's search, until no thread has a world left or the
    /// search stops.
    fn search(&self, rank: &[WorkerId], rules: Rules, limit: usize, share: Share, threads: usize) {
        let mut left: Vec<Item> = Vec::new();
        while let Some((w, way)) = left.pop().or_else(|| self.take(threads)) {
            if self.stop.load(Ordering::Relaxed) {
                return;
            }
            let states = self.states.fetch_add(1, Ordering::Relaxed) + 1;
            if states % 5_000_000 == 0 {
                eprintln!("{states} states");
            }
            if w.is_wrong() {
                *self.wrong.lock().expect("the wrong way") = Some(way.steps());
                return self.end();
            }
            if states >= limit {
                self.cut.store(true, Ordering::Relaxed);
                return self.end();
            }
            if w.ended(rules) {
                self.ended.fetch_add(1, Ordering::Relaxed);
            }
            for step in w.steps(rank, rules).into_iter().filter(|s| share.takes(s)) {
                let next = w.take_step(&step, rank, rules).reduced();
                if self.first_time(print(&next)) {
                    left.push((next, Arc::new(Way(Some((step, way.clone()))))));
                }
            }
            if left.len() > 1 && self.hungry.load(Ordering::Relaxed) > 0 {
                self.give(&mut left);
            }
        }
    }

    /// A world from the pool, waiting while another thread may still give
    /// one; none once every thread waits, or the search stopped.
    fn take(&self, threads: usize) -> Option<Item> {
        let mut pool = self.pool.lock().expect("the pool");
        loop {
            if pool.done {
                return None;
            }
            if let Some(item) = pool.items.pop() {
                return Some(item);
            }
            pool.waiting += 1;
            if pool.waiting == threads {
                pool.done = true;
                self.wake.notify_all();
                return None;
            }
            self.hungry.fetch_add(1, Ordering::Relaxed);
            pool = self.wake.wait(pool).expect("the pool");
            self.hungry.fetch_sub(1, Ordering::Relaxed);
            pool.waiting -= 1;
        }
    }

    /// Passes the older half of `left` to the pool.
    fn give(&self, left: &mut Vec<Item>) {
        let rest = left.split_off(left.len() / 2);
        let given = std::mem::replace(left, rest);
        self.pool.lock().expect("the pool").items.extend(given);
        self.wake.notify_all();
    }

    /// Stops every thread.
    fn end(&self) {
        self.stop.store(true, Ordering::Relaxed);
        self.pool.lock().expect("the pool").done = true;
        self.wake.notify_all();
    }
}

/// Random walks of at most `length` steps, until they have seen `states`
/// states or found a wrong one. One `seed` gives one set of walks.
pub(super) fn walks(
    rank: &[WorkerId],
    rules: Rules,
    seed: u64,
    length: usize,
    states: usize,
) -> Found {
    let mut rng = Rng(seed);
    let mut found = Found::default();
    while found.states < states {
        let mut w = World::new(rules);
        let mut way = Vec::new();
        for _ in 0..length {
            found.states += 1;
            if w.is_wrong() {
                found.wrong = Some(way);
                return found;
            }
            if w.ended(rules) {
                found.ended += 1;
                break;
            }
            let mut steps = w.steps(rank, rules);
            if steps.is_empty() {
                break;
            }
            let step = steps.swap_remove(rng.below(steps.len() as u64) as usize);
            w = w.take_step(&step, rank, rules).reduced();
            way.push(step);
        }
    }
    found
}
