//! Load-aware call routing in a simulated group: each worker serves one call
//! at a time, in arrival order, and routes the calls its clients send it.
//!
//! Every scenario runs twice with the same arrivals and service times:
//! **without load** (a call with a key goes to its rendezvous first rank, a
//! call without one runs where it arrives) and **with load** (bounded
//! loads for keys, the power of two choices with a peak-EWMA cost
//! otherwise, each worker deciding from its own `Loads`). Time is virtual,
//! in nanoseconds; the run is fully determined by the seed.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, VecDeque};
use std::time::Duration;

use noxerve_placement::balance::{LoadConfig, Loads, Rng, call_pair};
use noxerve_placement::draw::DrawKey;
use noxerve_placement::{GroupSalt, View, WorkerId, place};

/// One way across a link.
const LINK_NS: u64 = 100_000;

/// What a scenario sends.
#[derive(Clone)]
pub struct Workload {
    /// Workers in the group.
    pub workers: usize,
    /// Mean service time of each worker, in nanoseconds.
    pub service_ns: Vec<f64>,
    /// Calls per second, over the whole group.
    pub rate: f64,
    /// Calls to simulate.
    pub calls: usize,
    /// Calls with a key, or without one.
    pub keyed: bool,
    /// The share of keyed calls that use one hot key.
    pub hot_share: f64,
    /// The seed of arrivals, keys and service times.
    pub seed: u64,
}

/// How the calls were routed.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Routing {
    /// First rank for a key, the arrival worker otherwise.
    WithoutLoad,
    /// Bounded loads for a key, two choices otherwise.
    WithLoad,
}

/// What a run measured.
pub struct Outcome {
    /// The busiest worker's calls served, over the mean.
    pub busiest: f64,
    /// The most calls queued at one worker at once, the running one
    /// included.
    pub longest_queue: usize,
    /// Latency from arrival at the entry worker to the reply there, in ms.
    pub p50_ms: f64,
    /// The same, 99th percentile.
    pub p99_ms: f64,
    /// Keyed calls that ran somewhere other than their first rank.
    pub off_first_rank: f64,
}

struct Call {
    entry: usize,
    target: usize,
    arrived: u64,
    sent: u64,
    /// A uniform draw in [0, 1), made into an exponential service time
    /// with the mean of the worker that runs the call.
    draw: f64,
    service: u64,
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Event {
    /// A client's call reaches its entry worker.
    Arrive(usize),
    /// A call reaches the worker that runs it.
    Enqueue(usize),
    /// A worker finishes the call it runs.
    Done(usize),
    /// A reply reaches the entry worker.
    Reply(usize),
}

fn unit(rng: &mut Rng) -> f64 {
    (rng.next_u64() >> 11) as f64 / (1u64 << 53) as f64
}

fn exponential(rng: &mut Rng, mean: f64) -> f64 {
    -mean * (1.0 - unit(rng)).ln()
}

/// Runs `work` routed by `routing`.
pub fn run(work: &Workload, routing: Routing) -> Outcome {
    let n = work.workers;
    let salt = GroupSalt::derive(b"noxerve-sim balance");
    let view = View::new(1, 0..n as WorkerId);
    let mut arrivals = Rng::new(work.seed);
    let draws = DrawKey::derive(&(work.seed ^ 0x5eed).to_be_bytes());
    let mut loads: Vec<Loads> = (0..n).map(|_| Loads::new(LoadConfig::default())).collect();

    // Arrivals, keys, entry workers and service times are drawn up front,
    // so both routings see the same calls.
    let mut calls: Vec<Call> = Vec::with_capacity(work.calls);
    let mut keys: Vec<Option<u32>> = Vec::with_capacity(work.calls);
    let mut events: BinaryHeap<Reverse<(u64, u64, Event)>> = BinaryHeap::new();
    let mut seq = 0u64;
    let mut t = 0.0f64;
    for i in 0..work.calls {
        t += exponential(&mut arrivals, 1e9 / work.rate);
        let entry = arrivals.index(n);
        let key = work.keyed.then(|| {
            if unit(&mut arrivals) < work.hot_share {
                u32::MAX
            } else {
                (arrivals.next_u64() % 1_000_000) as u32
            }
        });
        let draw = unit(&mut arrivals);
        calls.push(Call {
            entry,
            target: entry,
            arrived: t as u64,
            sent: 0,
            draw,
            service: 0,
        });
        keys.push(key);
        events.push(Reverse((t as u64, seq, Event::Arrive(i))));
        seq += 1;
    }

    let mut queues: Vec<VecDeque<usize>> = vec![VecDeque::new(); n];
    let mut served = vec![0u64; n];
    let mut longest = 0usize;
    let mut latencies: Vec<u64> = Vec::with_capacity(work.calls);
    let mut off_rank = 0u64;
    let mut keyed = 0u64;

    let mut push = |events: &mut BinaryHeap<_>, at: u64, e: Event| {
        events.push(Reverse((at, seq, e)));
        seq += 1;
    };

    while let Some(Reverse((now, _, event))) = events.pop() {
        let clock = Duration::from_nanos(now);
        match event {
            Event::Arrive(i) => {
                let entry = calls[i].entry;
                let me = entry as WorkerId;
                let target = match keys[i] {
                    Some(k) => {
                        let ranked = place(&salt, &view, b"sim", &k.to_be_bytes(), n);
                        keyed += 1;
                        let to = match routing {
                            Routing::WithoutLoad => ranked[0],
                            Routing::WithLoad => loads[entry].bounded_order(&ranked)[0],
                        };
                        if to != ranked[0] {
                            off_rank += 1;
                        }
                        to
                    }
                    None => match routing {
                        Routing::WithoutLoad => me,
                        Routing::WithLoad => loads[entry]
                            .choose(
                                view.members(),
                                Some(me),
                                clock,
                                call_pair(&draws, &(i as u64).to_be_bytes(), 0),
                            )
                            .unwrap_or(me),
                    },
                } as usize;
                loads[entry].begin(target as WorkerId);
                let call = &mut calls[i];
                call.target = target;
                call.sent = now;
                call.service = (-work.service_ns[target] * (1.0 - call.draw).ln()).max(1.0) as u64;
                let hop = if target == entry { 0 } else { LINK_NS };
                push(&mut events, now + hop, Event::Enqueue(i));
            }
            Event::Enqueue(i) => {
                let w = calls[i].target;
                queues[w].push_back(i);
                longest = longest.max(queues[w].len());
                if queues[w].len() == 1 {
                    push(&mut events, now + calls[i].service, Event::Done(w));
                }
            }
            Event::Done(w) => {
                let i = queues[w].pop_front().expect("a running call");
                served[w] += 1;
                if let Some(&next) = queues[w].front() {
                    push(&mut events, now + calls[next].service, Event::Done(w));
                }
                let hop = if w == calls[i].entry { 0 } else { LINK_NS };
                push(&mut events, now + hop, Event::Reply(i));
            }
            Event::Reply(i) => {
                let call = &calls[i];
                let took = Duration::from_nanos(now - call.sent);
                loads[call.entry].end(call.target as WorkerId, clock, took, true);
                latencies.push(now - call.arrived);
            }
        }
    }

    latencies.sort_unstable();
    let pct = |p: f64| {
        let i = ((latencies.len() as f64 * p).ceil() as usize).clamp(1, latencies.len()) - 1;
        latencies[i] as f64 / 1e6
    };
    let mean = served.iter().sum::<u64>() as f64 / n as f64;
    Outcome {
        busiest: *served.iter().max().unwrap_or(&0) as f64 / mean,
        longest_queue: longest,
        p50_ms: pct(0.50),
        p99_ms: pct(0.99),
        off_first_rank: if keyed == 0 {
            0.0
        } else {
            off_rank as f64 / keyed as f64
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn work(keyed: bool, hot_share: f64, slow: bool) -> Workload {
        let mut service_ns = vec![1e6; 8];
        if slow {
            service_ns[0] = 1e7;
        }
        Workload {
            workers: 8,
            service_ns,
            rate: 4000.0,
            calls: 20_000,
            keyed,
            hot_share,
            seed: 3,
        }
    }

    #[test]
    fn runs_are_deterministic() {
        let w = work(true, 0.1, false);
        let a = run(&w, Routing::WithLoad);
        let b = run(&w, Routing::WithLoad);
        assert_eq!(a.p99_ms, b.p99_ms);
        assert_eq!(a.busiest, b.busiest);
    }

    #[test]
    fn load_helps_a_hot_key_and_a_slow_worker() {
        for w in [work(true, 0.15, false), work(false, 0.0, true)] {
            let before = run(&w, Routing::WithoutLoad);
            let after = run(&w, Routing::WithLoad);
            assert!(
                after.p99_ms < before.p99_ms,
                "{} vs {}",
                after.p99_ms,
                before.p99_ms
            );
        }
    }
}
