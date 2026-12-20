//! Placement in the drops model: workers join one by one, in a group that
//! starts with worker 0, and a voter grants only the first set that it
//! places over its universe and the set asked (voter set, rule 1), as the
//! runtime does. A newcomer asks every member, each of which takes it into
//! its universe, and takes the set that their pins give (rule 5); it joins
//! only once every member answers, as one waits for every worker it asked.

use std::collections::{BTreeMap, BTreeSet};

use super::{Set, Worker, World, choose};

impl World {
    /// A world of `n` workers with placement: worker 0 starts the group,
    /// and the others join later.
    pub(super) fn with_placement(seed: u64, n: u8, plant: super::Plant) -> Self {
        let mut world = Self::new(seed, n, plant);
        let mut order: Vec<u8> = (0..n).collect();
        for i in (1..order.len()).rev() {
            let j = world.rng.below(i as u64 + 1) as usize;
            order.swap(i, j);
        }
        world.order = order;
        for (m, x) in world.workers.iter_mut().enumerate() {
            x.joined = m == 0;
            x.up = m == 0;
            x.universe = BTreeSet::from([0]);
        }
        world
    }

    /// The set most workers that are up advertise: a pin a holder showed
    /// a certificate of, or a move made.
    pub(super) fn advertised(&self) -> Option<Set> {
        let mut count: BTreeMap<&Set, usize> = BTreeMap::new();
        for x in self.workers.iter().filter(|x| x.up) {
            if let Some((set, from)) = &x.pin
                && (from.is_some() || x.shown.contains(set))
            {
                *count.entry(set).or_default() += 1;
            }
        }
        count
            .into_iter()
            .max_by_key(|(_, c)| *c)
            .map(|(s, _)| s.clone())
    }

    /// The workers that joined the group.
    pub(super) fn joined(&self) -> BTreeSet<u8> {
        let n = self.workers.len() as u8;
        (0..n)
            .filter(|&m| self.workers[usize::from(m)].joined)
            .collect()
    }

    /// The set that worker `w` places over its universe and `with`: the
    /// first `k` of the succession order, `k` being `min(5, n)` made odd.
    pub(super) fn placed(&self, w: u8, with: &[u8]) -> Option<Set> {
        let x = &self.workers[usize::from(w)];
        let base: BTreeSet<u8> = x.universe.iter().chain(with).copied().collect();
        let k = base.len().clamp(1, 5);
        let k = if k.is_multiple_of(2) { k - 1 } else { k };
        let order = self.order.iter().filter(|m| base.contains(m));
        let mut set: Set = order.take(k).copied().collect();
        set.sort_unstable();
        (!set.is_empty()).then_some(set)
    }

    /// The next worker joins, if every member is up: each takes it into its
    /// universe, and it takes the set their pins give. A member that lost
    /// its state and has not recovered counts as one not heard.
    pub(super) fn join(&mut self) {
        let Some(j) = (0..self.workers.len() as u8).find(|&m| !self.workers[usize::from(m)].joined)
        else {
            return;
        };
        let members = self.joined();
        if members.iter().any(|&m| !self.workers[usize::from(m)].up) {
            return;
        }
        let mut heard = BTreeMap::new();
        for &m in &members {
            let y = &mut self.workers[usize::from(m)];
            y.universe.insert(j);
            if y.catching_up.is_none() && y.recovering.is_none() {
                heard.insert(m, y.pin.clone());
            }
        }
        let pin = choose(j, &heard, false);
        let mut universe = members;
        universe.insert(j);
        self.workers[usize::from(j)] = Worker {
            up: true,
            joined: true,
            learned: pin.as_ref().map(|p| p.0.clone()),
            pin,
            universe,
            ..Worker::default()
        };
    }
}
