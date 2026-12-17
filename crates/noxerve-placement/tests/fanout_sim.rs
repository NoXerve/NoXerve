//! A deterministic simulation of one broadcast to 1,000 members.
//!
//! Every member runs its own [`Relay`]. The network is simulated in virtual
//! time, in one thread, from a seed:
//!
//! - each message takes a random latency of 1 to 20 ms;
//! - 5% of messages are lost;
//! - each member's uplink sends one message at a time: a data message (a
//!   64 KiB payload at 1 Gbit/s) occupies it for 524 µs, a control message
//!   for 1 µs;
//! - 5% of the members crash at random times during the first 40 ms of the
//!   broadcast, while the first copies are in flight. Membership removes them
//!   from the view 11.2 s later (the detection time measured by the
//!   membership simulator at 1,000 members, 11.2 rounds of 1 s);
//! - each member's driver ticks its relay every 25 ms, at a phase of its
//!   own, while the relay has anything to do.
//!
//! The same broadcast is sent along the tree (fan-out 8) and as direct sends
//! from the sender (a fan-out of 999, so the sender's children are all the
//! other members), with the same repair in both cases.

use noxerve_placement::draw::{DrawKey, NodeDraws};
use noxerve_placement::fanout::FanoutPlan;
use noxerve_placement::fanout::relay::{Message, Output, Payload, Relay, RelayConfig};
use noxerve_placement::{GroupSalt, View, WorkerId};
use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::sync::Arc;

const MEMBERS: usize = 1000;
const SENDER: WorkerId = 0;
const DATA_TX_US: u64 = 524;
const CONTROL_TX_US: u64 = 1;
const LATENCY_US: (u64, u64) = (1_000, 20_000);
const CRASH_WINDOW_US: u64 = 40_000;
const DETECTION_US: u64 = 11_200_000;
const LIMIT_US: u64 = 120_000_000;
const TICK_US: u64 = 25_000;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: u64) -> u64 {
        ((self.next() as u128 * n as u128) >> 64) as u64
    }
    fn chance(&mut self, p: f64) -> bool {
        ((self.next() >> 11) as f64 / (1u64 << 53) as f64) < p
    }
}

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

#[derive(Debug, Default, Clone, Copy)]
struct Report {
    /// Time until every live member delivered, in µs.
    all_live_us: u64,
    /// Time until half, 90% and 99% of live members delivered, in µs.
    p50_us: u64,
    p90_us: u64,
    p99_us: u64,
    data: u64,
    sender_data: u64,
    duplicates: u64,
    pulls: u64,
    digests: u64,
    live: usize,
    reached: usize,
}

struct Sim {
    now: u64,
    order: u64,
    queue: BinaryHeap<Reverse<Scheduled>>,
    relays: Vec<Relay>,
    alive: Vec<bool>,
    uplink_free: Vec<u64>,
    tick_at: Vec<Option<u64>>,
    /// Each member's tick phase.
    phase: Vec<u64>,
    delivered_at: Vec<Option<u64>>,
    rng: Rng,
    loss: f64,
    report: Report,
}

impl Sim {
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
                            self.report.data += 1;
                            if who == SENDER {
                                self.report.sender_data += 1;
                            }
                            DATA_TX_US
                        }
                        Message::Pull { .. } => {
                            self.report.pulls += 1;
                            CONTROL_TX_US
                        }
                        Message::Digest { .. } => {
                            self.report.digests += 1;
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
        // The driver's loop ticks the relay while it has work, at the
        // member's own phase.
        if !self.relays[i].is_idle() && self.tick_at[i].is_none() {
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

fn run(seed: u64, fanout: usize, loss: f64, crash_fraction: f64) -> Report {
    let salt = GroupSalt::derive(&seed.to_be_bytes());
    let members: Vec<WorkerId> = (0..MEMBERS as WorkerId).collect();
    let plan = FanoutPlan::new(&salt, &View::new(1, members.iter().copied()));
    let config = RelayConfig {
        fanout,
        ..RelayConfig::default()
    };
    let mut sim = Sim {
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
        alive: vec![true; MEMBERS],
        uplink_free: vec![0; MEMBERS],
        tick_at: vec![None; MEMBERS],
        phase: Vec::new(),
        delivered_at: vec![None; MEMBERS],
        rng: Rng(seed),
        loss,
        report: Report::default(),
    };

    sim.phase = (0..MEMBERS).map(|_| sim.rng.below(TICK_US)).collect();
    // Pick the members that crash, never the sender.
    let crashes = (MEMBERS as f64 * crash_fraction).round() as usize;
    let mut victims: Vec<WorkerId> = Vec::new();
    while victims.len() < crashes {
        let w = 1 + sim.rng.below(MEMBERS as u64 - 1);
        if !victims.contains(&w) {
            victims.push(w);
        }
    }
    for &w in &victims {
        let at = sim.rng.below(CRASH_WINDOW_US);
        sim.push(at, Event::Crash(w));
    }
    if !victims.is_empty() {
        let survivors = members.iter().copied().filter(|w| !victims.contains(w));
        let plan = FanoutPlan::new(&salt, &View::new(2, survivors));
        sim.push(CRASH_WINDOW_US + DETECTION_US, Event::View(plan));
    }

    let payload: Payload = Arc::from(&b"payload"[..]);
    let (_, out) = sim.relays[SENDER as usize].broadcast(payload);
    sim.handle(SENDER, out);

    while let Some(Reverse(Scheduled { at, event, .. })) = sim.queue.pop() {
        if at > LIMIT_US {
            break;
        }
        sim.now = at;
        match event {
            Event::Arrive { to, from, message } => {
                if !sim.alive[to as usize] {
                    continue;
                }
                if let Message::Data { sender, seq, .. } = &message
                    && sim.relays[to as usize].has(*sender, *seq)
                {
                    sim.report.duplicates += 1;
                }
                let out = sim.relays[to as usize].receive(from, message);
                sim.handle(to, out);
            }
            Event::Tick(who) => {
                let i = who as usize;
                if !sim.alive[i] || sim.tick_at[i] != Some(at) {
                    continue;
                }
                sim.tick_at[i] = None;
                let out = sim.relays[i].tick();
                sim.handle(who, out);
            }
            Event::Crash(who) => sim.alive[who as usize] = false,
            Event::View(plan) => {
                for w in 0..MEMBERS {
                    if sim.alive[w] {
                        let out = sim.relays[w].set_view(plan.clone());
                        sim.handle(w as WorkerId, out);
                    }
                }
            }
        }
    }

    let mut times: Vec<u64> = (0..MEMBERS)
        .filter(|&w| sim.alive[w])
        .filter_map(|w| sim.delivered_at[w])
        .collect();
    times.sort_unstable();
    let mut report = sim.report;
    report.live = sim.alive.iter().filter(|&&a| a).count();
    report.reached = times.len();
    report.all_live_us = times.last().copied().unwrap_or(0);
    let pct = |p: usize| times[(times.len() * p / 100).min(times.len() - 1)];
    report.p50_us = pct(50);
    report.p90_us = pct(90);
    report.p99_us = pct(99);
    report
}

fn print(name: &str, r: &Report) {
    println!(
        "{name:<28} p50 {:>6.1} ms  p90 {:>6.1} ms  p99 {:>6.1} ms  all {:>6.1} ms  data {:>5} (sender {:>4}, duplicates {:>3})  pulls {:>4}  digests {:>5}  reached {}/{}",
        r.p50_us as f64 / 1000.0,
        r.p90_us as f64 / 1000.0,
        r.p99_us as f64 / 1000.0,
        r.all_live_us as f64 / 1000.0,
        r.data,
        r.sender_data,
        r.duplicates,
        r.pulls,
        r.digests,
        r.reached,
        r.live,
    );
}

#[test]
fn a_thousand_members_with_loss_and_crashes() {
    for seed in 1..=seeds() {
        let tree = run(seed, 8, 0.05, 0.05);
        let direct = run(seed, MEMBERS, 0.05, 0.05);
        print(&format!("seed {seed}, tree (fan-out 8)"), &tree);
        print(&format!("seed {seed}, direct sends"), &direct);
        for r in [&tree, &direct] {
            assert_eq!(r.reached, r.live, "every live member delivers");
        }
        // The sender pushes 8 copies, plus whatever pulls it answers.
        assert!(tree.sender_data < 50);
        assert!(tree.p99_us < direct.p99_us);
    }
}

#[test]
fn a_thousand_members_without_faults() {
    let tree = run(7, 8, 0.0, 0.0);
    let direct = run(7, MEMBERS, 0.0, 0.0);
    print("no faults, tree (fan-out 8)", &tree);
    print("no faults, direct sends", &direct);
    assert_eq!(tree.reached, MEMBERS);
    assert_eq!(direct.reached, MEMBERS);
    // Along the tree, nothing is repaired: one copy per member.
    assert_eq!(tree.data, MEMBERS as u64 - 1);
    assert_eq!(tree.duplicates, 0);
    assert_eq!(tree.pulls, 0);
    assert_eq!(tree.sender_data, 8);
    // The direct sender's last copies leave its uplink about half a second
    // after the first; by then gossip has told the waiting members, and
    // some pull their copy from members that already have it.
    assert!(tree.all_live_us * 4 < direct.all_live_us);
}

/// Seeds to run: 3, or `FANOUT_SIM_SEEDS` for a longer measurement.
fn seeds() -> u64 {
    std::env::var("FANOUT_SIM_SEEDS").map_or(3, |v| v.parse().expect("a number"))
}
