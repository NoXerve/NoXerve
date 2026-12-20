//! Load-aware choice of a worker, made by each caller from what it knows.
//!
//! There is no balancer: every caller balances its own calls, from load it
//! observes itself, without a message. Two rules cover the two kinds of
//! call.
//!
//! - **A call with a key: rendezvous hashing with bounded loads**
//!   (Mirrokni, Thorup and Zadimoghaddam). The caller walks the key's
//!   ranking ([`crate::place`]) and takes the first member whose load is
//!   below the capacity ⌈c × (L + 1) / n⌉, where L is the total load the
//!   caller sees over the n ranked members, the new call included, and c is
//!   the [`LoadBound`] (1.25 by default). With equal loads the capacity is
//!   above every load, so the choice is the ranking's first member: key
//!   affinity holds whenever no member is overloaded ([`bounded`]).
//! - **A call without a key: power of two choices.** The caller draws two
//!   members of the view and takes the one with the lower cost,
//!   (calls in flight + 1) × latency, where latency is a peak EWMA
//!   ([`two_choices`], [`Loads::choose`]). When the call can also run on the
//!   caller's own worker, that worker is a third candidate; its latency is
//!   its own service time, since no link is involved.
//!
//! [`Loads`] keeps what one caller knows of each worker: the calls it has
//! in flight there, and the latency estimate. Everything here is a pure
//! function of its inputs, with time passed in by the caller, so choices are
//! reproducible. The two members a call compares come from two draws at the
//! call's own pedigree ([`crate::draw`]): `draw(key, request, two-choices,
//! 2a)` and `2a + 1` for attempt `a` ([`call_pair`]), so a call's choice
//! does not depend on the choices of other calls.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use crate::draw::{DrawKey, Purpose, draw, index};
use crate::{View, WorkerId};

/// A small, seeded pseudo-random generator (SplitMix64, Steele, Lea and
/// Flood), for a choice that needs many numbers at one position: seed it
/// from one draw ([`crate::draw`]), so that the stream is that position's
/// own. Choices never read the operating system's randomness.
#[derive(Clone, Debug)]
pub struct Rng(u64);

impl Rng {
    /// A generator from `seed`. Every seed, zero included, is fine.
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }

    /// The next 64 random bits.
    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// An index in `0..len`. `len` must be above 0.
    pub fn index(&mut self, len: usize) -> usize {
        ((self.next_u64() as u128 * len as u128) >> 64) as usize
    }
}

/// The factor c of bounded loads: no member takes a call while its load is
/// at least ⌈c × mean⌉, the new call counted in the mean. Kept in
/// thousandths, so the capacity is computed in integers and every caller
/// computes the same one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct LoadBound {
    permille: u64,
}

impl LoadBound {
    /// c = 1.25.
    pub const DEFAULT: LoadBound = LoadBound { permille: 1250 };

    /// c, rounded to thousandths. A value below 1, or one that is not a
    /// number, is taken as 1: with c below 1 every member could be full.
    pub fn new(c: f64) -> Self {
        let permille = if c.is_finite() && c > 1.0 {
            (c * 1000.0).round().min(u64::MAX as f64 / 2.0) as u64
        } else {
            1000
        };
        LoadBound { permille }
    }

    /// c.
    pub fn c(self) -> f64 {
        self.permille as f64 / 1000.0
    }

    /// ⌈c × total / members⌉: the most load a member may hold once a call
    /// is placed, where `total` counts that call. At least 1 for a call.
    pub fn capacity(self, total: u64, members: usize) -> u64 {
        if members == 0 {
            return 0;
        }
        let num = self.permille as u128 * total as u128;
        let den = 1000u128 * members as u128;
        num.div_ceil(den).min(u64::MAX as u128) as u64
    }
}

impl Default for LoadBound {
    fn default() -> Self {
        LoadBound::DEFAULT
    }
}

/// Bounded loads: the first member of `ranked` whose load is below the
/// capacity ⌈c × (L + 1) / n⌉, where L is the sum of the loads of the n
/// members of `ranked` and the 1 is the call being placed. `ranked` is a
/// key's full ranking, best first; `None` only when it is empty.
///
/// With c ≥ 1 some member is always below the capacity, so the call is
/// never refused. When every load is equal, the first member is chosen.
pub fn bounded(
    ranked: &[WorkerId],
    load: impl Fn(WorkerId) -> u64,
    bound: LoadBound,
) -> Option<WorkerId> {
    let loads: Vec<u64> = ranked.iter().map(|&w| load(w)).collect();
    pick_bounded(ranked, &loads, bound).map(|i| ranked[i])
}

/// [`bounded`]'s choice first, then the rest of `ranked` in rank order:
/// where a call with a key goes, and where its retries go.
pub fn bounded_order(
    ranked: &[WorkerId],
    load: impl Fn(WorkerId) -> u64,
    bound: LoadBound,
) -> Vec<WorkerId> {
    let loads: Vec<u64> = ranked.iter().map(|&w| load(w)).collect();
    let Some(first) = pick_bounded(ranked, &loads, bound) else {
        return Vec::new();
    };
    let mut order = Vec::with_capacity(ranked.len());
    order.push(ranked[first]);
    order.extend(
        ranked
            .iter()
            .enumerate()
            .filter(|&(i, _)| i != first)
            .map(|(_, &w)| w),
    );
    order
}

fn pick_bounded(ranked: &[WorkerId], loads: &[u64], bound: LoadBound) -> Option<usize> {
    if ranked.is_empty() {
        return None;
    }
    let total = loads.iter().fold(0u64, |a, &l| a.saturating_add(l));
    let capacity = bound.capacity(total.saturating_add(1), ranked.len());
    Some(loads.iter().position(|&l| l < capacity).unwrap_or(0))
}

/// The two draws of attempt `attempt` of the call `request` for
/// [`two_choices`]: `draw(key, request, two-choices, 2 × attempt)` and the
/// next counter.
pub fn call_pair(key: &DrawKey, request: &[u8], attempt: u32) -> (u64, u64) {
    let c = 2 * u64::from(attempt);
    (
        draw(key, request, Purpose::TwoChoices, c),
        draw(key, request, Purpose::TwoChoices, c + 1),
    )
}

/// Power of two choices: two distinct members of `members` chosen by the
/// draws `pair`, plus `local` when it is one of `members`, and the one with
/// the lowest `cost` wins. Ties go to `local`, then to the member drawn
/// first.
///
/// The members other than `local` are taken in ascending order of worker
/// id, whatever order `members` lists them in; with `n` of them, the first
/// is at index `index(pair.0, n)` and the second at `(first + 1 +
/// index(pair.1, n − 1)) mod n`. With one, it is the only one.
///
/// `local` is the caller's own worker when the call may run there; it is
/// always a candidate, because running a call where it is costs no link.
/// The choice is always a member of `members`; `None` only when `members`
/// is empty.
pub fn two_choices(
    members: &[WorkerId],
    local: Option<WorkerId>,
    cost: impl Fn(WorkerId) -> f64,
    pair: (u64, u64),
) -> Option<WorkerId> {
    let local = local.filter(|l| members.contains(l));
    let mut others: Vec<WorkerId> = members
        .iter()
        .copied()
        .filter(|&w| Some(w) != local)
        .collect();
    others.sort_unstable();
    others.dedup();
    cheapest(local, others.len(), |i| others[i], cost, pair)
}

/// [`two_choices`] over the members of `view` without those in `except`,
/// which it does not list: the two drawn are found by their index, past the
/// few left out. Costs the logarithm of the view for each of those, whatever
/// the size of the view.
pub fn two_choices_in(
    view: &View,
    except: &[WorkerId],
    local: Option<WorkerId>,
    cost: impl Fn(WorkerId) -> f64,
    pair: (u64, u64),
) -> Option<WorkerId> {
    let members = view.members();
    let local = local.filter(|l| view.contains(*l) && !except.contains(l));
    // The places in the view that are left out, in ascending order.
    let mut out: Vec<usize> = except
        .iter()
        .chain(&local)
        .filter_map(|w| members.binary_search(w).ok())
        .collect();
    out.sort_unstable();
    out.dedup();
    let at = |i: usize| {
        let place = out.iter().fold(i, |i, &o| if o <= i { i + 1 } else { i });
        members[place]
    };
    cheapest(local, members.len() - out.len(), at, cost, pair)
}

/// The cheapest of `local` and the two that `pair` draws among `n` others,
/// where `at` gives each by its index; the first of the cheapest.
fn cheapest(
    local: Option<WorkerId>,
    n: usize,
    at: impl Fn(usize) -> WorkerId,
    cost: impl Fn(WorkerId) -> f64,
    pair: (u64, u64),
) -> Option<WorkerId> {
    let drawn = match n {
        0 => [None, None],
        1 => [Some(at(0)), None],
        n => {
            let a = index(pair.0, n);
            // A second index, distinct from the first.
            let b = (a + 1 + index(pair.1, n - 1)) % n;
            [Some(at(a)), Some(at(b))]
        }
    };
    let mut best: Option<(WorkerId, f64)> = None;
    for w in local.into_iter().chain(drawn.into_iter().flatten()) {
        let c = cost(w);
        if best.is_none_or(|(_, b)| c < b) {
            best = Some((w, c));
        }
    }
    best.map(|(w, _)| w)
}

/// How a caller weighs what it observes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LoadConfig {
    /// The time constant τ of the latency estimate. A sample below the
    /// estimate pulls it down by the share 1 − e^(−d/τ) of the gap, where d
    /// is how long the sample's call took, and with no samples the estimate
    /// decays toward zero by e^(−t/τ), so a worker not heard from for a
    /// while is tried again. Default 10 s.
    pub decay: Duration,
    /// A call that fails with `unavailable` or `timeout` counts as a
    /// sample of at least this much, so callers turn away from the worker
    /// at once. A worker with calls in flight and no answer yet costs this
    /// much per call in flight. Default 1 s.
    pub penalty: Duration,
    /// c of bounded loads. Default 1.25.
    pub bound: LoadBound,
}

impl Default for LoadConfig {
    fn default() -> Self {
        LoadConfig {
            decay: Duration::from_secs(10),
            penalty: Duration::from_secs(1),
            bound: LoadBound::DEFAULT,
        }
    }
}

/// What one caller knows about one worker.
#[derive(Clone, Debug, Default)]
struct Peer {
    in_flight: u64,
    /// The latency estimate at `stamp`, in nanoseconds; `None` before the
    /// first sample.
    latency: Option<f64>,
    stamp: Duration,
}

/// What one caller knows about the load of each worker: its own calls in
/// flight there, and a peak EWMA of their latency. Local knowledge only:
/// nothing here is sent to anyone.
///
/// The estimate jumps to a sample above it at once, and comes down slowly:
/// see [`LoadConfig::decay`]. Time is passed in as a [`Duration`] since any
/// fixed start, so the estimate is a pure function of the calls observed.
#[derive(Clone, Debug, Default)]
pub struct Loads {
    config: LoadConfig,
    peers: BTreeMap<WorkerId, Peer>,
    /// The workers with a call in flight.
    busy: BTreeSet<WorkerId>,
}

impl Loads {
    /// Nothing known yet.
    pub fn new(config: LoadConfig) -> Self {
        Loads {
            config,
            peers: BTreeMap::new(),
            busy: BTreeSet::new(),
        }
    }

    /// The configuration.
    pub fn config(&self) -> &LoadConfig {
        &self.config
    }

    /// A call to `worker` starts.
    pub fn begin(&mut self, worker: WorkerId) {
        self.peers.entry(worker).or_default().in_flight += 1;
        self.busy.insert(worker);
    }

    /// A call to `worker` that started at `now - took` ended at `now`.
    /// `ok` is false when it failed with `unavailable` or `timeout`; it
    /// then counts as a sample of at least [`LoadConfig::penalty`].
    pub fn end(&mut self, worker: WorkerId, now: Duration, took: Duration, ok: bool) {
        let tau = self.config.decay.as_nanos().max(1) as f64;
        let penalty = self.config.penalty;
        self.abandon(worker);
        let peer = self.peers.entry(worker).or_default();
        let sample = if ok { took } else { took.max(penalty) }.as_nanos() as f64;
        let current = decayed(peer, now, tau);
        peer.latency = Some(match current {
            Some(c) if sample < c => {
                let w = (-(took.as_nanos() as f64) / tau).exp();
                c * w + sample * (1.0 - w)
            }
            _ => sample,
        });
        peer.stamp = peer.stamp.max(now);
    }

    /// Nobody waits any more for a call to `worker` that started: it is no
    /// longer in flight, and gives no sample.
    pub fn abandon(&mut self, worker: WorkerId) {
        let peer = self.peers.entry(worker).or_default();
        peer.in_flight = peer.in_flight.saturating_sub(1);
        if peer.in_flight == 0 {
            self.busy.remove(&worker);
        }
    }

    /// The calls in flight to `worker`.
    pub fn in_flight(&self, worker: WorkerId) -> u64 {
        self.peers.get(&worker).map_or(0, |p| p.in_flight)
    }

    /// The latency estimate of `worker` at `now`; `None` before its first
    /// sample.
    pub fn latency(&self, worker: WorkerId, now: Duration) -> Option<Duration> {
        let tau = self.config.decay.as_nanos().max(1) as f64;
        let peer = self.peers.get(&worker)?;
        decayed(peer, now, tau).map(|ns| Duration::from_nanos(ns as u64))
    }

    /// The cost of sending one more call to `worker` at `now`:
    /// (in flight + 1) × latency, in nanoseconds. A worker never measured
    /// costs nothing while idle, so it gets tried, and the penalty per call
    /// in flight while its first answer is awaited.
    pub fn cost(&self, worker: WorkerId, now: Duration) -> f64 {
        let tau = self.config.decay.as_nanos().max(1) as f64;
        let Some(peer) = self.peers.get(&worker) else {
            return 0.0;
        };
        let in_flight = peer.in_flight as f64;
        match decayed(peer, now, tau) {
            Some(latency) => (in_flight + 1.0) * latency.max(1.0),
            None => in_flight * self.config.penalty.as_nanos() as f64,
        }
    }

    /// Forgets every worker for which `keep` is false and that has no call
    /// in flight: workers that left the view.
    pub fn retain(&mut self, keep: impl Fn(WorkerId) -> bool) {
        self.peers.retain(|&w, p| keep(w) || p.in_flight > 0);
    }

    /// Where a call with a key goes, and its retries: [`bounded_order`]
    /// over the key's full `ranked` list, by calls in flight.
    pub fn bounded_order(&self, ranked: &[WorkerId]) -> Vec<WorkerId> {
        bounded_order(ranked, |w| self.in_flight(w), self.config.bound)
    }

    /// The first `few` workers that a call with a key tries, from the
    /// beginning of its ranking alone: those of [`bounded_order`] over the
    /// whole ranking, the workers of a lower `class` first.
    ///
    /// The ranking is of the members of `view` but `without`, and `top` is
    /// its beginning, or all of it. Only the workers with a call in flight
    /// are looked at besides. The default class must be the lowest. `None`
    /// if the answer depends on workers further down: give more of the
    /// ranking, at last all of it.
    pub fn first_few<C: Ord + Default>(
        &self,
        view: &View,
        without: Option<WorkerId>,
        top: &[WorkerId],
        few: usize,
        class: impl Fn(WorkerId) -> C,
    ) -> Option<Vec<WorkerId>> {
        let without = without.filter(|&w| view.contains(w));
        let n = view.members().len() - usize::from(without.is_some());
        let whole = top.len() >= n;
        let total = (self.busy.iter())
            .filter(|&&w| view.contains(w) && Some(w) != without)
            .fold(0u64, |sum, &w| sum.saturating_add(self.in_flight(w)));
        let capacity = self.config.bound.capacity(total.saturating_add(1), n);
        let chosen = top.iter().position(|&w| self.in_flight(w) < capacity);
        if chosen.is_none() && !whole {
            return None;
        }
        let chosen = chosen.unwrap_or(0);
        let mut order: Vec<(C, bool, usize)> = (top.iter().enumerate())
            .map(|(i, &w)| (class(w), i != chosen, i))
            .collect();
        order.sort_unstable();
        // Nobody further down comes before a worker of the lowest class.
        let best = |o: &(C, bool, usize)| o.0 == C::default();
        if !whole && !order.get(few.max(1) - 1).is_some_and(best) {
            return None;
        }
        Some(order.iter().take(few).map(|o| top[o.2]).collect())
    }

    /// Where a call without a key goes: [`two_choices_in`] the view, by
    /// [`Loads::cost`] at `now`, without the workers in `except`.
    pub fn choose_in(
        &self,
        view: &View,
        except: &[WorkerId],
        local: Option<WorkerId>,
        now: Duration,
        pair: (u64, u64),
    ) -> Option<WorkerId> {
        two_choices_in(view, except, local, |w| self.cost(w, now), pair)
    }

    /// Where a call without a key goes: [`two_choices`] among `members` at
    /// `now`, by [`Loads::cost`], with `local` as the third candidate when
    /// the call may run on the caller's own worker, and `pair` the call's
    /// draws for this attempt ([`call_pair`]).
    pub fn choose(
        &self,
        members: &[WorkerId],
        local: Option<WorkerId>,
        now: Duration,
        pair: (u64, u64),
    ) -> Option<WorkerId> {
        two_choices(members, local, |w| self.cost(w, now), pair)
    }
}

/// The estimate at `now`: the last value, decayed toward zero since it was
/// set.
fn decayed(peer: &Peer, now: Duration, tau: f64) -> Option<f64> {
    let latency = peer.latency?;
    let idle = now.saturating_sub(peer.stamp).as_nanos() as f64;
    Some(latency * (-idle / tau).exp())
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    #[test]
    fn capacity_is_the_ceiling() {
        let c = LoadBound::DEFAULT;
        assert_eq!(c.capacity(1, 10), 1);
        assert_eq!(c.capacity(8, 10), 1);
        assert_eq!(c.capacity(9, 10), 2);
        assert_eq!(c.capacity(100, 10), 13);
        assert_eq!(LoadBound::new(0.5), LoadBound::new(1.0));
        assert_eq!(LoadBound::new(f64::NAN).c(), 1.0);
        assert_eq!(LoadBound::new(2.0).capacity(10, 4), 5);
    }

    #[test]
    fn bounded_skips_an_overloaded_first_rank() {
        let ranked = [7, 3, 9];
        assert_eq!(bounded(&ranked, |_| 0, LoadBound::DEFAULT), Some(7));
        assert_eq!(bounded(&ranked, |_| 4, LoadBound::DEFAULT), Some(7));
        // Load 7 at worker 7: mean with the new call is 8/3, capacity 4.
        let load = |w| if w == 7 { 7 } else { 0 };
        assert_eq!(bounded(&ranked, load, LoadBound::DEFAULT), Some(3));
        assert_eq!(
            bounded_order(&ranked, load, LoadBound::DEFAULT),
            vec![3, 7, 9]
        );
        assert_eq!(bounded(&[], |_| 0, LoadBound::DEFAULT), None);
    }

    #[test]
    fn the_estimate_jumps_up_and_comes_down_slowly() {
        let mut loads = Loads::default();
        let t = Duration::from_secs(1);
        loads.begin(1);
        loads.end(1, t, 10 * MS, true);
        assert_eq!(loads.latency(1, t), Some(10 * MS));
        // A slow sample replaces the estimate at once.
        loads.begin(1);
        loads.end(1, t, 500 * MS, true);
        assert_eq!(loads.latency(1, t), Some(500 * MS));
        // A fast one moves it only a little.
        loads.begin(1);
        loads.end(1, t, 10 * MS, true);
        let after = loads.latency(1, t).unwrap();
        assert!(after > 490 * MS && after < 500 * MS, "{after:?}");
        // With no samples it decays toward zero: e^-1 after τ.
        let later = loads.latency(1, t + Duration::from_secs(10)).unwrap();
        assert!(later > 170 * MS && later < 190 * MS, "{later:?}");
        // A failure counts as at least the penalty.
        loads.begin(2);
        loads.end(2, t, MS, false);
        assert_eq!(loads.latency(2, t), Some(Duration::from_secs(1)));
    }

    #[test]
    fn cost_counts_calls_in_flight() {
        let mut loads = Loads::default();
        let t = Duration::ZERO;
        assert_eq!(loads.cost(1, t), 0.0);
        loads.begin(1);
        assert_eq!(loads.cost(1, t), 1e9, "unmeasured, one call open");
        loads.end(1, t, 2 * MS, true);
        assert_eq!(loads.cost(1, t), 2e6);
        loads.begin(1);
        loads.begin(1);
        assert_eq!(loads.cost(1, t), 6e6);
        loads.retain(|_| false);
        assert_eq!(loads.in_flight(1), 2, "kept while calls are open");
    }

    #[test]
    fn two_choices_prefers_the_cheaper_and_the_local() {
        let key = DrawKey::derive(b"test");
        let members = [1, 2];
        let cost = |w| if w == 1 { 5.0 } else { 1.0 };
        for attempt in 0..20 {
            let pair = call_pair(&key, b"call", attempt);
            assert_eq!(two_choices(&members, None, cost, pair), Some(2));
            assert_eq!(two_choices(&members, Some(1), |_| 1.0, pair), Some(1));
        }
        let pair = call_pair(&key, b"call", 0);
        assert_eq!(two_choices(&[], Some(1), cost, pair), None);
        assert_eq!(two_choices(&[4], Some(9), cost, pair), Some(4));
    }

    #[test]
    fn two_choices_ignores_the_order_of_the_members() {
        let key = DrawKey::derive(b"test");
        let pair = call_pair(&key, b"call", 3);
        let cost = |w: WorkerId| w as f64;
        let a = two_choices(&[5, 1, 9, 3], None, cost, pair);
        let b = two_choices(&[9, 3, 5, 1], None, cost, pair);
        assert_eq!(a, b);
    }
}
