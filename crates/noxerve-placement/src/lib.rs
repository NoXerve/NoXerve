//! Deterministic, coordinator-free placement.
//!
//! Every runtime that holds the same [`ClusterSalt`] and the same [`View`]
//! computes the same answer to "which workers are responsible for this key?"
//! without sending a single message. This is the successor of the Node.js
//! agent's *Global Deterministic Random* (GDR).
//!
//! GDR drew `k` numbers from `1..=N` with a generator seeded by the task id.
//! That remapped almost every key whenever `N` changed and could pick the same
//! worker twice. This crate uses rendezvous (highest-random-weight) hashing
//! instead: each worker gets a pseudo-random score per key and the top `k`
//! win. Adding or removing one worker only moves the keys that worker wins or
//! loses, and the result never contains duplicates.
//!
//! Placement assumes everyone agrees on the membership. That agreement is the
//! [`View`]: an epoch number plus the member list. Producing and agreeing on
//! views is the job of the rotating master group (see [`MasterSchedule`]),
//! not of this crate.

#![forbid(unsafe_code)]

/// Identifies a worker across a deployment.
pub type WorkerId = u64;

/// A per-deployment secret salt shared by every runtime.
///
/// It plays the role of the old 4096-byte "static global random seed": two
/// deployments with different salts place the same keys differently. It is
/// not a security boundary.
#[derive(Clone, PartialEq, Eq)]
pub struct ClusterSalt([u8; 32]);

impl ClusterSalt {
    /// Derives a salt from arbitrary seed material (e.g. the legacy 4096-byte
    /// seed).
    pub fn derive(seed_material: &[u8]) -> Self {
        Self(blake3::derive_key(
            "noxerve 2026 cluster salt",
            seed_material,
        ))
    }

    /// Uses 32 bytes directly.
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    fn score(&self, domain: &[u8], key: &[u8], worker: WorkerId) -> [u8; 32] {
        let mut hasher = blake3::Hasher::new_keyed(&self.0);
        hasher.update(&(domain.len() as u64).to_be_bytes());
        hasher.update(domain);
        hasher.update(&(key.len() as u64).to_be_bytes());
        hasher.update(key);
        hasher.update(&worker.to_be_bytes());
        *hasher.finalize().as_bytes()
    }
}

impl std::fmt::Debug for ClusterSalt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ClusterSalt(..)")
    }
}

/// An agreed membership: which workers exist, as of which epoch.
///
/// Every deterministic computation takes a view as input, so two runtimes
/// that disagree can at least tell that they disagree (different epochs).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct View {
    epoch: u64,
    members: Vec<WorkerId>,
}

impl View {
    /// Creates a view. Members are sorted and deduplicated.
    pub fn new(epoch: u64, members: impl IntoIterator<Item = WorkerId>) -> Self {
        let mut members: Vec<_> = members.into_iter().collect();
        members.sort_unstable();
        members.dedup();
        Self { epoch, members }
    }

    /// The epoch number. Strictly increases with every membership change.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// The members, sorted.
    pub fn members(&self) -> &[WorkerId] {
        &self.members
    }

    /// Whether `worker` is a member.
    pub fn contains(&self, worker: WorkerId) -> bool {
        self.members.binary_search(&worker).is_ok()
    }
}

/// Returns the `k` distinct members of `view` responsible for `key`, best
/// first. Returns fewer than `k` if the view is smaller than `k`.
///
/// `domain` separates independent uses (task placement, replica sets,
/// variable homes...) so they do not all land on the same workers.
pub fn place(
    salt: &ClusterSalt,
    view: &View,
    domain: &[u8],
    key: &[u8],
    k: usize,
) -> Vec<WorkerId> {
    let mut scored: Vec<([u8; 32], WorkerId)> = view
        .members
        .iter()
        .map(|&w| (salt.score(domain, key, w), w))
        .collect();
    // Highest score wins; ties are impossible in practice but broken by id.
    scored.sort_unstable_by(|a, b| b.cmp(a));
    scored.into_iter().take(k).map(|(_, w)| w).collect()
}

/// The rotating master group (the design formerly called *Random Dynamic
/// Master Group*, RDMG).
///
/// A master group of `size` workers coordinates membership changes for one
/// view. It rotates every *generation*. Generation `g` of view epoch `e`
/// is chosen with [`place`] in its own domain, so every worker knows the
/// current and future masters without messages.
///
/// This is a crash-fault design: the schedule is predictable by anyone who
/// knows the salt. It is not safe against malicious workers.
#[derive(Clone, Debug)]
pub struct MasterSchedule {
    size: usize,
}

impl MasterSchedule {
    /// A schedule with `size` masters per generation (the old `MGMC`).
    pub fn new(size: usize) -> Self {
        Self { size: size.max(1) }
    }

    /// The masters of `generation` under `view`, in slot order. Slot `i` of
    /// one generation hands its state to slot `i` of the next.
    pub fn masters(&self, salt: &ClusterSalt, view: &View, generation: u64) -> Vec<WorkerId> {
        let key = [view.epoch.to_be_bytes(), generation.to_be_bytes()].concat();
        place(salt, view, b"noxerve/master-group", &key, self.size)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn salt() -> ClusterSalt {
        ClusterSalt::derive(b"test deployment")
    }

    #[test]
    fn deterministic_and_distinct() {
        let view = View::new(1, 1..=10);
        let a = place(&salt(), &view, b"task", b"13100", 4);
        let b = place(&salt(), &view, b"task", b"13100", 4);
        assert_eq!(a, b);
        assert_eq!(a.len(), 4);
        let mut sorted = a.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), 4, "no duplicates");
    }

    #[test]
    fn small_view_returns_everyone() {
        let view = View::new(1, [7, 3]);
        assert_eq!(place(&salt(), &view, b"d", b"k", 5).len(), 2);
    }

    #[test]
    fn removing_a_worker_only_moves_its_keys() {
        let before = View::new(1, 1..=20);
        let after = View::new(2, (1..=20).filter(|&w| w != 7));
        for i in 0..2000u32 {
            let key = i.to_be_bytes();
            let old = place(&salt(), &before, b"task", &key, 1)[0];
            let new = place(&salt(), &after, b"task", &key, 1)[0];
            if old != 7 {
                assert_eq!(old, new, "key {i} moved although its owner stayed");
            }
        }
    }

    #[test]
    fn load_is_roughly_even() {
        let view = View::new(1, 1..=8);
        let mut counts = [0usize; 9];
        for i in 0..8000u32 {
            counts[place(&salt(), &view, b"task", &i.to_be_bytes(), 1)[0] as usize] += 1;
        }
        for &c in &counts[1..] {
            assert!((700..1300).contains(&c), "uneven load: {counts:?}");
        }
    }

    #[test]
    fn master_groups_rotate() {
        let view = View::new(3, 1..=50);
        let schedule = MasterSchedule::new(4);
        let g0 = schedule.masters(&salt(), &view, 0);
        let g1 = schedule.masters(&salt(), &view, 1);
        assert_eq!(g0.len(), 4);
        assert_ne!(g0, g1);
        assert_eq!(g0, schedule.masters(&salt(), &view, 0));
    }
}
