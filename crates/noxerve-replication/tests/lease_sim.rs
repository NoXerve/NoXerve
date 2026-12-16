//! Runs the lease in a deterministic simulated network and checks that no
//! two members ever hold it at overlapping times, and that fencing tokens
//! only grow.
//!
//! The network loses, duplicates, delays and reorders messages, and cuts
//! members off for a while. Voters and candidates crash and restart: a
//! restart is a new boot with a new clock, and a voter keeps only its
//! durable state. Every clock runs at its own rate, within `±RHO` of real
//! time, and the rate changes at every restart. Holders bump the state
//! version, hand the lease over and release it at random.
//!
//! The checker works in real time, which no member can read. Each tenure
//! starts when the holder learns it acquired the lease and ends when the
//! holder stops, crashes, or its clock reaches its deadline. Tenures must not
//! overlap, and their tokens must grow in the order they start. Every
//! moment a candidate reports that it holds the lease must also fall in one
//! of its tenures.

use std::collections::{BTreeMap, BTreeSet};

use noxerve_placement::WorkerId;
use noxerve_replication::Stamp;
use noxerve_replication::lease::{
    BootId, Instant, LeaseCandidate, LeaseConfig, LeaseEvent, LeaseReply, LeaseRequest, LeaseVoter,
    Output, PeerMessage, VoterDurable,
};

/// SplitMix64: small, deterministic, good enough for a simulation.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// Uniform in `lo..=hi`.
    fn range(&mut self, lo: u64, hi: u64) -> u64 {
        lo + self.next() % (hi - lo + 1)
    }

    /// True with probability `per_mille / 1000`.
    fn chance(&mut self, per_mille: u64) -> bool {
        self.next() % 1000 < per_mille
    }
}

/// Simulation parameters. Times are in microseconds of real time.
#[derive(Clone, Copy, Debug)]
struct Params {
    voters: usize,
    candidates: usize,
    /// Length of the run.
    duration: u64,
    lease: u64,
    margin: u64,
    /// Clock-rate error bound, parts per million.
    rho: u64,
    /// Message loss, per mille.
    loss: u64,
    /// Message duplication, per mille.
    duplicate: u64,
    /// Base one-way delay of a fast link, and of a slow one.
    fast_link: (u64, u64),
    slow_link: (u64, u64),
    /// Share of links, per mille, that are slow.
    slow_links: u64,
    /// Share of messages, per mille, delayed up to `slow` instead.
    slow_share: u64,
    slow: u64,
    /// Mean time between crashes of one member.
    crash_every: u64,
    /// Downtime range after a crash.
    down: (u64, u64),
    /// Mean time between cutting one member off the network.
    cut_every: u64,
    /// How long a member stays cut off.
    cut: (u64, u64),
    /// Mean time between cutting one link between two members.
    link_cut_every: u64,
    /// Wait before a new attempt after a failed one.
    retry: u64,
    /// Wait per rank.
    step: u64,
}

const SAFE: Params = Params {
    voters: 3,
    candidates: 4,
    duration: 120_000_000,
    lease: 1_000_000,
    margin: 50_000,
    rho: 20_000,
    loss: 100,
    duplicate: 30,
    fast_link: (200, 5_000),
    slow_link: (20_000, 150_000),
    slow_links: 300,
    slow_share: 30,
    slow: 400_000,
    crash_every: 15_000_000,
    down: (1_000, 3_000_000),
    cut_every: 4_000_000,
    cut: (300_000, 3_000_000),
    link_cut_every: 1_000_000,
    retry: 30_000,
    step: 20_000,
};

/// A clock of one boot: `local = offset + (real − start) × rate / 10⁶`.
#[derive(Clone, Copy, Debug)]
struct Clock {
    boot: BootId,
    start: u64,
    offset: u64,
    rate: u64,
}

impl Clock {
    fn local(&self, real: u64) -> Instant {
        let elapsed = u128::from(real - self.start) * u128::from(self.rate) / 1_000_000;
        Instant::new(self.boot, self.offset + elapsed as u64)
    }

    /// The first real time at which the clock reads `at` or more.
    fn real(&self, at: u64) -> u64 {
        let d = u128::from(at.saturating_sub(self.offset)) * 1_000_000;
        self.start + d.div_ceil(u128::from(self.rate)) as u64
    }
}

#[derive(Clone, Debug)]
enum Msg {
    Request(LeaseRequest),
    Reply(LeaseReply),
    Peer(PeerMessage),
}

#[derive(Clone, Debug)]
enum Ev {
    Deliver {
        to: WorkerId,
        from: WorkerId,
        msg: Msg,
    },
    Tick(WorkerId),
    Crash(WorkerId),
    Restart(WorkerId),
    Cut(WorkerId),
    Heal(WorkerId),
    CutLink(WorkerId, WorkerId),
    HealLink(WorkerId, WorkerId),
}

enum Role {
    Voter(LeaseVoter),
    Candidate(LeaseCandidate),
}

struct Node {
    clock: Clock,
    /// `None` while crashed.
    role: Option<Role>,
    /// The voter's durable state, kept across crashes.
    durable: Option<VoterDurable>,
    cut: bool,
}

#[derive(Clone, Debug)]
struct Tenure {
    holder: WorkerId,
    token: Stamp,
    start: u64,
    /// The holder's deadline, on its clock.
    clock: Clock,
    deadline: u64,
    /// When the holder stopped or crashed, if it did.
    stopped: Option<u64>,
}

impl Tenure {
    fn end(&self) -> u64 {
        let by_deadline = self.clock.real(self.deadline);
        self.stopped.map_or(by_deadline, |s| s.min(by_deadline))
    }
}

#[derive(Debug, Default)]
struct Stats {
    tenures: usize,
    held: u64,
    handovers: usize,
    crashes: usize,
    restarts_while_holding: usize,
    messages: u64,
}

struct Sim {
    p: Params,
    rng: Rng,
    now: u64,
    seq: u64,
    queue: BTreeMap<(u64, u64), Ev>,
    nodes: BTreeMap<WorkerId, Node>,
    config: LeaseConfig,
    next_boot: BootId,
    /// The newest state version written by any holder.
    version: u64,
    tenures: Vec<Tenure>,
    /// Open tenure per holder: an index into `tenures`.
    open: BTreeMap<WorkerId, usize>,
    /// Base delay of each link, as (smaller id, larger id).
    link_delays: BTreeMap<(WorkerId, WorkerId), u64>,
    /// Links that are cut, as (smaller id, larger id).
    cut_links: BTreeSet<(WorkerId, WorkerId)>,
    /// (real time, holder, token) whenever a candidate said it holds.
    acts: Vec<(u64, WorkerId, Stamp)>,
    stats: Stats,
}

fn rank_of(id: WorkerId) -> u32 {
    (id - 100) as u32
}

impl Sim {
    fn new(p: Params, seed: u64) -> Self {
        let voters: Vec<WorkerId> = (1..=p.voters as u64).collect();
        let config = LeaseConfig::new(voters.clone(), p.lease, p.margin)
            .unwrap()
            .with_step(p.step)
            .with_renew_every(p.lease / 4)
            .unwrap()
            .with_retry(p.retry)
            .with_resend(p.lease / 20);
        let mut sim = Self {
            p,
            rng: Rng(seed),
            now: 0,
            seq: 0,
            queue: BTreeMap::new(),
            nodes: BTreeMap::new(),
            config,
            next_boot: 1,
            version: 0,
            tenures: Vec::new(),
            open: BTreeMap::new(),
            cut_links: BTreeSet::new(),
            link_delays: BTreeMap::new(),
            acts: Vec::new(),
            stats: Stats::default(),
        };
        let candidates = (0..p.candidates as u64).map(|i| 100 + i);
        for id in voters.into_iter().chain(candidates) {
            let clock = sim.new_clock();
            sim.nodes.insert(
                id,
                Node {
                    clock,
                    role: None,
                    durable: None,
                    cut: false,
                },
            );
            sim.start(id);
            let t = sim.rng.range(0, 10_000);
            sim.at(t, Ev::Tick(id));
            let t = sim.rng.range(0, 2 * p.crash_every);
            sim.at(t, Ev::Crash(id));
        }
        let t = sim.rng.range(0, 2 * p.cut_every);
        let who = sim.random_node();
        sim.at(t, Ev::Cut(who));
        for _ in 0..3 {
            sim.schedule_link_cut();
        }
        sim
    }

    fn schedule_link_cut(&mut self) {
        let t = self.now + self.rng.range(1, 2 * self.p.link_cut_every);
        let (a, b) = (self.random_node(), self.random_node());
        if a != b {
            self.at(t, Ev::CutLink(a.min(b), a.max(b)));
        } else {
            self.at(t, Ev::HealLink(0, 0));
        }
    }

    fn new_clock(&mut self) -> Clock {
        let boot = self.next_boot;
        self.next_boot += 1;
        Clock {
            boot,
            start: self.now,
            offset: self.rng.range(0, 1 << 40),
            rate: self
                .rng
                .range(1_000_000 - self.p.rho, 1_000_000 + self.p.rho),
        }
    }

    fn random_node(&mut self) -> WorkerId {
        let ids: Vec<_> = self.nodes.keys().copied().collect();
        ids[self.rng.next() as usize % ids.len()]
    }

    fn at(&mut self, t: u64, ev: Ev) {
        self.seq += 1;
        self.queue.insert((t, self.seq), ev);
    }

    fn local(&self, id: WorkerId) -> Instant {
        self.nodes[&id].clock.local(self.now)
    }

    /// Starts (or restarts) a node's process on its current clock.
    fn start(&mut self, id: WorkerId) {
        let now = self.local(id);
        let lease = self.p.lease;
        let config = self.config.clone();
        let node = self.nodes.get_mut(&id).unwrap();
        node.role = Some(if id < 100 {
            Role::Voter(match node.durable {
                None => LeaseVoter::new(lease, now),
                Some(d) => LeaseVoter::recover(lease, d, now),
            })
        } else {
            Role::Candidate(LeaseCandidate::new(id, config, rank_of(id), 1, now))
        });
    }

    /// Each link's base delay, chosen when it is first used.
    fn link_delay(&mut self, a: WorkerId, b: WorkerId) -> u64 {
        let key = (a.min(b), a.max(b));
        if let Some(&d) = self.link_delays.get(&key) {
            return d;
        }
        let (lo, hi) = if self.rng.chance(self.p.slow_links) {
            self.p.slow_link
        } else {
            self.p.fast_link
        };
        let d = self.rng.range(lo, hi);
        self.link_delays.insert(key, d);
        d
    }

    fn send(&mut self, from: WorkerId, to: WorkerId, msg: Msg) {
        self.stats.messages += 1;
        if self.nodes[&from].cut
            || self.nodes[&to].cut
            || self.cut_links.contains(&(from.min(to), from.max(to)))
            || self.rng.chance(self.p.loss)
        {
            return;
        }
        let copies = if self.rng.chance(self.p.duplicate) {
            2
        } else {
            1
        };
        for _ in 0..copies {
            let base = self.link_delay(from, to);
            let delay = if self.rng.chance(self.p.slow_share) {
                self.rng.range(base, self.p.slow)
            } else {
                base + self.rng.range(0, base / 2 + 1_000)
            };
            let t = self.now + delay;
            self.at(
                t,
                Ev::Deliver {
                    to,
                    from,
                    msg: msg.clone(),
                },
            );
        }
    }

    /// Carries out a candidate's outputs.
    fn outputs(&mut self, id: WorkerId, out: Vec<Output>) {
        for o in out {
            match o {
                Output::Request(v, r) => self.send(id, v, Msg::Request(r)),
                Output::Peer(to, m) => self.send(id, to, Msg::Peer(m)),
                Output::Event(e) => self.event(id, e),
            }
        }
    }

    fn event(&mut self, id: WorkerId, e: LeaseEvent) {
        match e {
            LeaseEvent::Acquired { token, deadline } => {
                assert!(!self.open.contains_key(&id), "{id} acquired while holding");
                let clock = self.nodes[&id].clock;
                assert_eq!(deadline.boot, clock.boot);
                self.open.insert(id, self.tenures.len());
                self.tenures.push(Tenure {
                    holder: id,
                    token,
                    start: self.now,
                    clock,
                    deadline: deadline.at,
                    stopped: None,
                });
                self.stats.tenures += 1;
            }
            LeaseEvent::Renewed { token, deadline } => {
                let i = self.open[&id];
                assert_eq!(self.tenures[i].token, token);
                assert!(deadline.at >= self.tenures[i].deadline);
                self.tenures[i].deadline = deadline.at;
            }
            LeaseEvent::Stopped { token, .. } => {
                if let Some(i) = self.open.remove(&id) {
                    assert_eq!(self.tenures[i].token, token);
                    self.tenures[i].stopped = Some(self.now);
                }
            }
            LeaseEvent::HandedOver { .. } => self.stats.handovers += 1,
        }
    }

    fn step(&mut self, ev: Ev) {
        match ev {
            Ev::Deliver { to, from, msg } => {
                let now = self.local(to);
                let Some(role) = self.nodes.get_mut(&to).unwrap().role.as_mut() else {
                    return;
                };
                match (role, msg) {
                    (Role::Voter(v), Msg::Request(r)) => {
                        let reply = v.handle(from, r, now);
                        let durable = v.durable();
                        self.nodes.get_mut(&to).unwrap().durable = Some(durable);
                        self.send(to, from, Msg::Reply(reply));
                    }
                    (Role::Candidate(c), Msg::Reply(r)) => {
                        let out = c.handle(from, r, now);
                        self.outputs(to, out);
                    }
                    (Role::Candidate(c), Msg::Peer(m)) => {
                        let out = c.handle_peer(from, m, now);
                        self.outputs(to, out);
                    }
                    _ => unreachable!("message to the wrong role"),
                }
            }
            Ev::Tick(id) => {
                let next = self.now + self.rng.range(2_000, 12_000);
                self.at(next, Ev::Tick(id));
                self.tick(id);
            }
            Ev::Crash(id) => {
                let node = self.nodes.get_mut(&id).unwrap();
                if node.role.take().is_some() {
                    self.stats.crashes += 1;
                    if let Some(i) = self.open.remove(&id) {
                        self.tenures[i].stopped = Some(self.now);
                        self.stats.restarts_while_holding += 1;
                    }
                    let t = self.now + self.rng.range(self.p.down.0, self.p.down.1);
                    self.at(t, Ev::Restart(id));
                }
            }
            Ev::Restart(id) => {
                let clock = self.new_clock();
                self.nodes.get_mut(&id).unwrap().clock = clock;
                self.start(id);
                let t = self.now + self.rng.range(1, 2 * self.p.crash_every);
                self.at(t, Ev::Crash(id));
            }
            Ev::Cut(id) => {
                self.nodes.get_mut(&id).unwrap().cut = true;
                let t = self.now + self.rng.range(self.p.cut.0, self.p.cut.1);
                self.at(t, Ev::Heal(id));
            }
            Ev::CutLink(a, b) => {
                self.cut_links.insert((a, b));
                let t = self.now + self.rng.range(self.p.cut.0, self.p.cut.1);
                self.at(t, Ev::HealLink(a, b));
            }
            Ev::HealLink(a, b) => {
                self.cut_links.remove(&(a, b));
                self.schedule_link_cut();
            }
            Ev::Heal(id) => {
                self.nodes.get_mut(&id).unwrap().cut = false;
                let t = self.now + self.rng.range(1, 2 * self.p.cut_every);
                let who = self.random_node();
                self.at(t, Ev::Cut(who));
            }
        }
    }

    fn tick(&mut self, id: WorkerId) {
        let now = self.local(id);
        let version = self.version;
        let candidates = self.p.candidates as u64;
        let chance = self.rng.next() % 10_000;
        let pick = 100 + self.rng.next() % candidates;
        let Some(Role::Candidate(c)) = self.nodes.get_mut(&id).unwrap().role.as_mut() else {
            return;
        };
        let mut out = c.tick(now);
        let mut new_version = None;
        if let Some(token) = c.holding(now) {
            // The holder acts (here: writes state now and then), and
            // sometimes hands the lease over or releases it instead.
            if chance < 5 && pick != id {
                out.extend(c.hand_over(pick, now));
            } else if chance < 7 {
                out.extend(c.release(now));
            } else {
                self.acts.push((self.now, id, token));
                if chance < 200 {
                    c.set_version(version + 1);
                    new_version = Some(version + 1);
                }
            }
        } else if chance < 500 {
            // Others catch up with the state now and then.
            c.set_version(version);
        }
        if let Some(v) = new_version {
            self.version = v;
        }
        self.outputs(id, out);
    }

    fn run(mut self) -> Result<Stats, String> {
        while let Some(((t, _), ev)) = self.queue.pop_first() {
            if t > self.p.duration {
                break;
            }
            self.now = t;
            self.step(ev);
        }
        self.now = self.p.duration;
        for &i in self.open.values() {
            self.tenures[i].stopped = Some(self.p.duration);
        }
        self.check()?;
        Ok(self.stats)
    }

    fn check(&mut self) -> Result<(), String> {
        let mut tenures: Vec<&Tenure> = self.tenures.iter().filter(|t| t.start < t.end()).collect();
        tenures.sort_by_key(|t| t.start);
        for pair in tenures.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            if a.end() > b.start {
                return Err(format!(
                    "overlap: {} held {:?} until {}, {} holds {:?} from {}",
                    a.holder,
                    a.token,
                    a.end(),
                    b.holder,
                    b.token,
                    b.start
                ));
            }
            if a.token >= b.token {
                return Err(format!(
                    "token went from {:?} ({}) to {:?} ({})",
                    a.token, a.holder, b.token, b.holder
                ));
            }
        }
        self.stats.held = tenures.iter().map(|t| t.end() - t.start).sum();
        // Every reported holding lies in a tenure of that holder and token.
        for &(t, who, token) in &self.acts {
            let inside = self.tenures.iter().any(|x| {
                // An act and a stop at the same instant: the act came first.
                let end = x.end();
                x.holder == who
                    && x.token == token
                    && x.start <= t
                    && (t < end || x.stopped == Some(t))
            });
            if !inside {
                return Err(format!(
                    "{who} acted under {token:?} at {t}, outside its tenure"
                ));
            }
        }
        Ok(())
    }
}

#[test]
fn clocks_invert() {
    let c = Clock {
        boot: 1,
        start: 1_000,
        offset: 77,
        rate: 980_000,
    };
    for at in [77, 78, 1_000, 123_456_789] {
        let real = c.real(at);
        assert!(c.local(real).at >= at);
        assert!(real == c.start || c.local(real - 1).at < at);
    }
}

#[test]
fn the_margin_covers_the_drift_bound() {
    let p = SAFE;
    let config = LeaseConfig::new([1], p.lease, p.margin).unwrap();
    assert!(
        config.max_drift_ppm() >= p.rho,
        "{}",
        config.max_drift_ppm()
    );
}

#[test]
fn no_two_holders_overlap_and_tokens_grow() {
    let mut total = Stats::default();
    let mut runs = 0;
    for (voters, candidates) in [(3, 4), (5, 4), (3, 2)] {
        for seed in 0..20 {
            let p = Params {
                voters,
                candidates,
                ..SAFE
            };
            let stats = Sim::new(p, seed * 1_000 + voters as u64)
                .run()
                .unwrap_or_else(|e| panic!("seed {seed}, {voters} voters: {e}"));
            // Not vacuous: the lease was held a good part of the time.
            assert!(
                stats.held * 4 >= p.duration,
                "seed {seed}, {voters} voters: held only {} of {} µs",
                stats.held,
                p.duration
            );
            total.tenures += stats.tenures;
            total.held += stats.held;
            total.handovers += stats.handovers;
            total.crashes += stats.crashes;
            total.restarts_while_holding += stats.restarts_while_holding;
            total.messages += stats.messages;
            runs += 1;
        }
    }
    assert!(total.handovers > 0 && total.restarts_while_holding > 0);
    eprintln!(
        "{runs} runs of {} s: {} tenures, held {:.1}% of the time, {} handovers, \
         {} crashes ({} of a holder), {} messages",
        SAFE.duration / 1_000_000,
        total.tenures,
        total.held as f64 * 100.0 / (runs as f64 * SAFE.duration as f64),
        total.handovers,
        total.crashes,
        total.restarts_while_holding,
        total.messages
    );
}

#[test]
fn a_margin_below_the_drift_bound_is_caught() {
    // Clocks drift by up to 8%, but the margin covers 0.5%: the checker
    // must find two holders at once in some run.
    let p = Params {
        margin: 10_000,
        rho: 80_000,
        duration: 60_000_000,
        ..SAFE
    };
    let found = (0..40).any(|seed| Sim::new(p, seed).run().is_err());
    assert!(found, "no overlap found with an unsafe margin");
}

#[test]
fn runs_are_deterministic() {
    let p = Params {
        duration: 20_000_000,
        ..SAFE
    };
    let a = Sim::new(p, 42).run().unwrap();
    let b = Sim::new(p, 42).run().unwrap();
    assert_eq!(
        (a.tenures, a.held, a.messages),
        (b.tenures, b.held, b.messages)
    );
}
