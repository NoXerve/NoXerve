//! The searches over [`World`]: every state, or random walks.

use std::collections::BTreeSet;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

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
struct Way(Option<(Step, Rc<Way>)>);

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
    let share = Share {
        index: 0,
        of: 1,
        part: 0,
        parts: 1,
    };
    search_share(rank, rules, limit, share)
}

/// One of `of` shares of a search, the `index`-th, counted from 0: the
/// worlds in which no worker lost its state yet, which every share sees,
/// and those in which worker `id` lost it, starting again through worker
/// `by`, where `id + 4 × by` leaves `index` divided by `of`. With `of` up
/// to 4 that is the worker that lost its state alone; 8 and 16 split the
/// losses of one worker by the worker it starts again through. Shares of
/// different `of` can be put together: `1/16`, `9/16` and `13/16` are the
/// losses of worker 1, through worker 4, 2 and 3.
/// A share can be split again into `parts`: part `part` takes the losses
/// from the worlds whose fingerprint leaves `part` divided by `parts`, so a
/// share of one worker through one other, as `13/16`, too large for one
/// runner, is searched in parts.
/// A run has one loss at most, and each loss is in one share alone, so the
/// shares together see every world, and only the worlds before a loss
/// twice. Shares of the worlds some steps away instead would each reach
/// most worlds again: steps taken in another order lead to one world.
#[derive(Clone, Copy, Debug)]
pub(super) struct Share {
    pub(super) index: u8,
    pub(super) of: u8,
    pub(super) part: u8,
    pub(super) parts: u8,
}

impl Share {
    /// Whether the share takes `step` from the world of fingerprint `from`.
    fn takes(self, from: u64, step: &Step) -> bool {
        match step {
            Step::Lose(id, by) => {
                (id + 4 * by) % WorkerId::from(self.of) == WorkerId::from(self.index)
                    && from % u64::from(self.parts) == u64::from(self.part)
            }
            _ => true,
        }
    }
}

/// The worlds of one share of a search, up to `limit` of them.
pub(super) fn search_share(rank: &[WorkerId], rules: Rules, limit: usize, share: Share) -> Found {
    assert!(
        share.of == 1 || rules.losses <= 1,
        "one loss at most, in one share"
    );
    assert!(rules.workers <= 4, "workers 1 to 4, for the shares");
    let first = World::new(rules);
    let fingerprint = print(&first);
    let mut seen = BTreeSet::from([fingerprint]);
    let mut left = vec![(first, fingerprint, Rc::new(Way(None)))];
    let mut found = Found::default();
    while let Some((w, from, way)) = left.pop() {
        found.states += 1;
        if found.states % 5_000_000 == 0 {
            eprintln!("{} states, {} to go on from", found.states, left.len());
        }
        if w.is_wrong() {
            found.wrong = Some(way.steps());
            return found;
        }
        if found.states >= limit {
            found.cut = true;
            return found;
        }
        found.ended += usize::from(w.ended(rules));
        for step in w
            .steps(rank, rules)
            .into_iter()
            .filter(|s| share.takes(from, s))
        {
            let next = w.take_step(&step, rank, rules).reduced();
            let fingerprint = print(&next);
            if seen.insert(fingerprint) {
                left.push((next, fingerprint, Rc::new(Way(Some((step, way.clone()))))));
            }
        }
    }
    found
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
