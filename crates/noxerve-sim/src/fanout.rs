//! Broadcast trees over a whole group: their depth, how evenly they spread
//! the forwarding, and delivery by the [`Relay`] state machine under loss
//! and crashes.
//!
//! The delivery run simulates one broadcast in virtual time, as
//! `noxerve-placement`'s `fanout_sim` test does at 1,000 members: each
//! message takes 1 to 20 ms, 5% are lost, each member's uplink sends one
//! message at a time (a 64 KiB copy takes 524 µs, a control message 1 µs),
//! and 5% of the members crash during the first 40 ms; membership removes
//! them from the view 25 rounds of 1 s later. Each member ticks its relay
//! every 25 ms, at a phase of its own, while the relay has anything to do.
//! Times are reported in relay rounds (the relay's digest interval, 4 ticks
//! or 100 ms), and hops are counted by depth.

use crate::report::{Limit, Report};
use crate::{Args, salt};
use noxerve_placement::draw::{DrawKey, NodeDraws};
use noxerve_placement::fanout::relay::{Message, Output, Payload, Relay, RelayConfig};
use noxerve_placement::fanout::{FanoutPlan, FanoutTree};
use noxerve_placement::{View, WorkerId};
use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::sync::Arc;

const FANOUT: usize = 8;

pub fn run(args: &Args, r: &mut Report) {
    trees(args, r);
    delivery(args, r);
}

/// Trees for many messages from random senders, without and with clusters.
fn trees(args: &Args, r: &mut Report) {
    const S: &str = "fan-out tree";
    let n = args.members() as usize;
    let view = View::new(1, 0..n as WorkerId);
    let plan = FanoutPlan::new(&salt(), &view);
    let clusters = ["a", "b", "c"];
    let cluster_of = |w: WorkerId| Some(clusters[w as usize % 3].to_string());
    let clustered = FanoutPlan::with_clusters(&salt(), &view, cluster_of);
    let messages = 10_000u64;
    let mut rng = noxerve_placement::balance::Rng::new(args.seed);
    let mut forwarded = vec![0u64; n];
    let (mut depth, mut clustered_depth, mut extra_crossings) = (0, 0, 0u64);
    for seq in 0..messages {
        let sender = rng.index(n) as WorkerId;
        let tree = plan.tree(sender, &seq.to_be_bytes(), FANOUT);
        depth = depth.max(tree.depth());
        count_forwards(&tree, &mut forwarded);
        let tree = clustered.tree(sender, &seq.to_be_bytes(), FANOUT);
        clustered_depth = clustered_depth.max(tree.depth());
        extra_crossings += (tree.cross_cluster_edges() as u64).abs_diff(clusters.len() as u64 - 1);
    }
    let bound = FanoutTree::heap_depth(n, FANOUT);
    let clustered_bound =
        FanoutTree::depth_bound(clusters.len(), n.div_ceil(clusters.len()), FANOUT);
    let mean = forwarded.iter().sum::<u64>() as f64 / n as f64;
    let max = *forwarded.iter().max().unwrap_or(&0) as f64 / mean;
    let min = *forwarded.iter().min().unwrap_or(&0) as f64 / mean;
    r.add(
        S,
        format!("{messages} trees over {n} workers, fan-out {FANOUT}: deepest"),
        depth as f64,
        "hops",
        Limit::AtMost(bound as f64),
    );
    r.add(
        S,
        "copies forwarded: busiest worker / mean",
        max,
        "×",
        Limit::AtMost(1.2),
    );
    r.add(
        S,
        "copies forwarded: idlest worker / mean",
        min,
        "×",
        Limit::AtLeast(0.8),
    );
    r.add(
        S,
        "three clusters: deepest",
        clustered_depth as f64,
        "hops",
        Limit::AtMost(clustered_bound as f64),
    );
    r.add(
        S,
        "three clusters: crossings beyond one per other cluster",
        extra_crossings as f64,
        "",
        Limit::AtMost(0.0),
    );
}

fn count_forwards(tree: &FanoutTree, forwarded: &mut [u64]) {
    for &w in tree.members() {
        forwarded[w as usize] += tree.children(w).len() as u64;
    }
}

fn delivery(args: &Args, r: &mut Report) {
    const S: &str = "fan-out delivery";
    let n = args.members() as usize;
    let round = (u64::from(RelayConfig::default().digest_ticks) * TICK_US) as f64;
    let rounds = |us: u64| us as f64 / round;
    let tree = deliver(args.seed, n, FANOUT, 0.05, 0.05);
    let direct = deliver(args.seed, n, n, 0.05, 0.05);
    let clean = deliver(args.seed, n, FANOUT, 0.0, 0.0);
    r.add(
        S,
        format!("5% loss, 5% crash: live workers reached, of {}", tree.live),
        tree.reached as f64,
        "",
        Limit::AtLeast(tree.live as f64),
    );
    r.add(
        S,
        "half the live workers have it after",
        rounds(tree.p50_us),
        "rounds",
        Limit::Report,
    );
    r.add(
        S,
        "99% have it after",
        rounds(tree.p99_us),
        "rounds",
        Limit::AtMost(rounds(direct.p99_us)),
    );
    r.add(
        S,
        "every live worker has it after",
        rounds(tree.all_live_us),
        "rounds",
        Limit::Report,
    );
    r.add(
        S,
        "direct sends: 99% have it after",
        rounds(direct.p99_us),
        "rounds",
        Limit::Report,
    );
    r.add(
        S,
        "direct sends: every live worker has it after",
        rounds(direct.all_live_us),
        "rounds",
        Limit::Report,
    );
    r.add(
        S,
        "copies of the payload per worker",
        tree.data as f64 / n as f64,
        "",
        Limit::AtMost(1.5),
    );
    r.add(
        S,
        "copies sent by the sender",
        tree.sender_data as f64,
        "",
        Limit::AtMost(50.0),
    );
    r.add(S, "pulls", tree.pulls as f64, "", Limit::Report);
    r.add(
        S,
        "digests per worker",
        tree.digests as f64 / n as f64,
        "",
        Limit::Report,
    );
    r.add(
        S,
        "no faults: copies of the payload",
        clean.data as f64,
        "",
        Limit::AtMost((n - 1) as f64),
    );
    r.add(
        S,
        "no faults: every worker has it after",
        rounds(clean.all_live_us),
        "rounds",
        Limit::Report,
    );
}

const DATA_TX_US: u64 = 524;
const CONTROL_TX_US: u64 = 1;
const LATENCY_US: (u64, u64) = (1_000, 20_000);
const CRASH_WINDOW_US: u64 = 40_000;
/// When membership drops the crashed members: 25 rounds of 1 s.
const DETECTION_US: u64 = 25_000_000;
/// The pace of every member's relay loop.
const TICK_US: u64 = 25_000;
const LIMIT_US: u64 = 120_000_000;
const SENDER: WorkerId = 0;

enum Event {
    Arrive {
        to: WorkerId,
        from: WorkerId,
        message: Message,
    },
    Tick(WorkerId),
    Crash(WorkerId),
    View(FanoutPlan),
}

struct Scheduled {
    at: u64,
    order: u64,
    event: Event,
}

impl PartialEq for Scheduled {
    fn eq(&self, other: &Self) -> bool {
        (self.at, self.order) == (other.at, other.order)
    }
}
impl Eq for Scheduled {}
impl PartialOrd for Scheduled {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Scheduled {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        (self.at, self.order).cmp(&(other.at, other.order))
    }
}

#[derive(Default)]
struct Delivery {
    all_live_us: u64,
    p50_us: u64,
    p99_us: u64,
    data: u64,
    sender_data: u64,
    pulls: u64,
    digests: u64,
    live: usize,
    reached: usize,
}

struct Net {
    now: u64,
    order: u64,
    queue: BinaryHeap<Reverse<Scheduled>>,
    relays: Vec<Relay>,
    alive: Vec<bool>,
    uplink_free: Vec<u64>,
    tick_at: Vec<Option<u64>>,
    /// Each member's ticks come at this offset into every `TICK_US`.
    phase: Vec<u64>,
    delivered_at: Vec<Option<u64>>,
    rng: noxerve_membership::Rng,
    loss: f64,
    out: Delivery,
}

impl Net {
    fn push(&mut self, at: u64, event: Event) {
        self.order += 1;
        self.queue.push(Reverse(Scheduled {
            at,
            order: self.order,
            event,
        }));
    }

    fn handle(&mut self, who: WorkerId, outputs: Vec<Output>) {
        let i = who as usize;
        for output in outputs {
            match output {
                Output::Deliver { .. } => {
                    self.delivered_at[i].get_or_insert(self.now);
                }
                Output::Lost { .. } => {}
                Output::Send { to, message } => {
                    let tx = match &message {
                        Message::Data { .. } => {
                            self.out.data += 1;
                            if who == SENDER {
                                self.out.sender_data += 1;
                            }
                            DATA_TX_US
                        }
                        Message::Pull { .. } => {
                            self.out.pulls += 1;
                            CONTROL_TX_US
                        }
                        Message::Digest { .. } => {
                            self.out.digests += 1;
                            CONTROL_TX_US
                        }
                    };
                    let depart = self.uplink_free[i].max(self.now) + tx;
                    self.uplink_free[i] = depart;
                    if !self.rng.chance(self.loss) {
                        let latency =
                            LATENCY_US.0 + self.rng.below(LATENCY_US.1 - LATENCY_US.0 + 1);
                        self.push(
                            depart + latency,
                            Event::Arrive {
                                to,
                                from: who,
                                message,
                            },
                        );
                    }
                }
            }
        }
        // A relay with nothing to do needs no tick until its next input.
        if self.tick_at[i].is_none() && !self.relays[i].is_idle() {
            let phase = self.phase[i];
            let next = if self.now < phase {
                phase
            } else {
                phase + ((self.now - phase) / TICK_US + 1) * TICK_US
            };
            self.tick_at[i] = Some(next);
            self.push(next, Event::Tick(who));
        }
    }
}

/// One broadcast from member 0 to `n` members, with `fanout` (n: direct
/// sends), a share `loss` of messages lost and a share `crashes` of the
/// members crashing.
fn deliver(seed: u64, n: usize, fanout: usize, loss: f64, crashes: f64) -> Delivery {
    let members: Vec<WorkerId> = (0..n as WorkerId).collect();
    let plan = FanoutPlan::new(&salt(), &View::new(1, members.iter().copied()));
    let config = RelayConfig {
        fanout,
        ..RelayConfig::default()
    };
    let mut net = Net {
        now: 0,
        order: 0,
        queue: BinaryHeap::new(),
        relays: members
            .iter()
            .map(|&w| {
                let key = DrawKey::derive(&seed.to_be_bytes());
                Relay::new(w, plan.clone(), config.clone(), NodeDraws::new(key, w, 1))
            })
            .collect(),
        alive: vec![true; n],
        uplink_free: vec![0; n],
        tick_at: vec![None; n],
        phase: Vec::new(),
        delivered_at: vec![None; n],
        rng: noxerve_membership::Rng::new(seed),
        loss,
        out: Delivery::default(),
    };

    net.phase = (0..n).map(|_| net.rng.below(TICK_US)).collect();
    // The members that crash, never the sender.
    let count = (n as f64 * crashes).round() as usize;
    let mut victims = std::collections::BTreeSet::new();
    while victims.len() < count {
        victims.insert(1 + net.rng.below(n as u64 - 1));
    }
    for &w in &victims {
        let at = net.rng.below(CRASH_WINDOW_US);
        net.push(at, Event::Crash(w));
    }
    if !victims.is_empty() {
        let survivors = members.iter().copied().filter(|w| !victims.contains(w));
        let plan = FanoutPlan::new(&salt(), &View::new(2, survivors));
        net.push(CRASH_WINDOW_US + DETECTION_US, Event::View(plan));
    }

    let payload: Payload = Arc::from(&b"payload"[..]);
    let (_, out) = net.relays[SENDER as usize].broadcast(payload);
    net.handle(SENDER, out);

    while let Some(Reverse(Scheduled { at, event, .. })) = net.queue.pop() {
        if at > LIMIT_US {
            break;
        }
        net.now = at;
        match event {
            Event::Arrive { to, from, message } => {
                if !net.alive[to as usize] {
                    continue;
                }
                let out = net.relays[to as usize].receive(from, message);
                net.handle(to, out);
            }
            Event::Tick(who) => {
                let i = who as usize;
                if !net.alive[i] || net.tick_at[i] != Some(at) {
                    continue;
                }
                net.tick_at[i] = None;
                let out = net.relays[i].tick();
                net.handle(who, out);
            }
            Event::Crash(who) => net.alive[who as usize] = false,
            Event::View(plan) => {
                for w in 0..n {
                    if net.alive[w] {
                        let out = net.relays[w].set_view(plan.clone());
                        net.handle(w as WorkerId, out);
                    }
                }
            }
        }
    }

    let mut times: Vec<u64> = (0..n)
        .filter(|&w| net.alive[w])
        .filter_map(|w| net.delivered_at[w])
        .collect();
    times.sort_unstable();
    let mut out = net.out;
    out.live = net.alive.iter().filter(|&&a| a).count();
    out.reached = times.len();
    if let Some(&last) = times.last() {
        out.all_live_us = last;
        let pct = |p: usize| times[(times.len() * p / 100).min(times.len() - 1)];
        out.p50_us = pct(50);
        out.p99_us = pct(99);
    }
    out
}
