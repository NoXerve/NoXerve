//! Runs blob replicas in a deterministic simulated network and checks that
//! every replica ends up with every pinned blob, byte for byte, that no
//! corrupt chunk is ever accepted, and that garbage collection never removes
//! a pinned blob or anything it uses.
//!
//! Writers put blobs and pin them on every replica of the set, resending
//! pins until each replica confirms. Half the pins carry the manifest; the
//! others make the replica pull it first. Some blobs share chunks. During a
//! chaos phase the network loses, duplicates, delays and reorders messages,
//! replicas are cut off for a while, and one replica corrupts some of the
//! chunks it serves. A request or an answer that is lost is reported to
//! the replica that asked, as the closing of a link would be: no time
//! moves a request on. Then the network heals, every replica must complete,
//! and holders unpin half the blobs: after the grace period those, and only
//! those, are gone.

use std::collections::{BTreeMap, BTreeSet};

use noxerve_placement::WorkerId;
use noxerve_replication::blob::{
    BlobConfig, BlobEvent, BlobId, BlobMessage, BlobOutput, BlobStore, Hash, Holder, Manifest,
    MemoryStorage, PinNumber, Storage,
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

    fn bytes(&mut self, len: usize) -> Vec<u8> {
        (0..len).map(|_| self.next() as u8).collect()
    }
}

/// Simulation parameters, in milliseconds.
#[derive(Clone, Copy, Debug)]
struct Params {
    replicas: u64,
    blobs: usize,
    /// Largest blob, in chunks.
    max_chunks: u64,
    chunk: u32,
    /// Message loss and duplication, per mille.
    loss: u64,
    duplicate: u64,
    /// One-way delay.
    delay: (u64, u64),
    /// Share of messages, per mille, delayed up to `slow` instead.
    slow_share: u64,
    slow: u64,
    /// Chance per replica and step, per mille, of being cut off.
    cut: u64,
    /// How long a replica stays cut off.
    cut_for: (u64, u64),
    /// Share of the chunks replica 1 serves, per mille, that it corrupts.
    corrupt: u64,
    /// Length of the chaos phase.
    chaos: u64,
    /// Time step.
    step: u64,
    /// How often an unconfirmed pin or unpin is sent again.
    resend: u64,
}

impl Params {
    fn new(replicas: u64) -> Self {
        Self {
            replicas,
            blobs: 8,
            max_chunks: 12,
            chunk: 4096,
            loss: 150,
            duplicate: 30,
            delay: (1, 20),
            slow_share: 30,
            slow: 400,
            cut: 2,
            cut_for: (200, 3_000),
            corrupt: 300,
            chaos: 20_000,
            step: 10,
            resend: 500,
        }
    }
}

/// Every replica ticks once per step of 10 ms.
fn config() -> BlobConfig {
    BlobConfig {
        overtaken: 4,
        backoff_ticks: 10,
        max_backoff_ticks: 300,
        recheck_fetches: 8,
        recheck_ticks: 50,
        window: 8,
        per_source: 3,
        grace_ticks: 500,
        step: 1_024,
    }
}

struct InFlight {
    at: u64,
    seq: u64,
    from: WorkerId,
    to: WorkerId,
    msg: BlobMessage,
}

/// A pin or unpin a holder keeps sending until every replica confirms.
struct Pending {
    msg: BlobMessage,
    from: WorkerId,
    waiting: BTreeSet<WorkerId>,
    last: u64,
}

struct Sim {
    p: Params,
    rng: Rng,
    now: u64,
    seq: u64,
    stores: BTreeMap<WorkerId, BlobStore<MemoryStorage>>,
    net: Vec<InFlight>,
    cut_until: BTreeMap<WorkerId, u64>,
    healed: bool,
    pending: Vec<Pending>,
    corrupt_events: usize,
    corrupted: usize,
    /// Pairs of (the replica that asked, its source) to report unreachable.
    unreachable: Vec<(WorkerId, WorkerId)>,
}

impl Sim {
    fn new(p: Params, seed: u64) -> Self {
        Self {
            p,
            rng: Rng(seed),
            now: 0,
            seq: 0,
            stores: (1..=p.replicas)
                .map(|id| (id, BlobStore::new(id, config(), MemoryStorage::new())))
                .collect(),
            net: Vec::new(),
            cut_until: BTreeMap::new(),
            healed: false,
            pending: Vec::new(),
            corrupt_events: 0,
            corrupted: 0,
            unreachable: Vec::new(),
        }
    }

    fn ids(&self) -> Vec<WorkerId> {
        (1..=self.p.replicas).collect()
    }

    fn is_cut(&self, id: WorkerId) -> bool {
        self.cut_until.get(&id).is_some_and(|&t| t > self.now)
    }

    /// A request or its answer between `from` and `to` was lost: the
    /// replica that asked hears that its source could not be reached.
    fn lost(&mut self, from: WorkerId, to: WorkerId, msg: &BlobMessage) {
        match msg {
            BlobMessage::Get { .. } => self.unreachable.push((from, to)),
            BlobMessage::Item { .. } | BlobMessage::Missing { .. } => {
                self.unreachable.push((to, from));
            }
            _ => {}
        }
    }

    fn send(&mut self, from: WorkerId, to: WorkerId, mut msg: BlobMessage) {
        // No link opens to a worker that does not exist.
        if !self.stores.contains_key(&to) {
            self.lost(from, to, &msg);
            return;
        }
        let mut corrupt = false;
        if !self.healed {
            if self.is_cut(from) || self.is_cut(to) || self.rng.chance(self.p.loss) {
                self.lost(from, to, &msg);
                return;
            }
            if from == 1
                && let BlobMessage::Item { bytes, .. } = &mut msg
                && !bytes.is_empty()
                && self.rng.chance(self.p.corrupt)
            {
                let i = self.rng.range(0, bytes.len() as u64 - 1) as usize;
                bytes[i] ^= 0x40;
                corrupt = true;
            }
        }
        let copies = if !self.healed && self.rng.chance(self.p.duplicate) {
            2
        } else {
            1
        };
        // Each copy of a corrupted item that arrives is refused once.
        if corrupt {
            self.corrupted += copies;
        }
        for _ in 0..copies {
            let delay = if !self.healed && self.rng.chance(self.p.slow_share) {
                self.rng.range(self.p.delay.0, self.p.slow)
            } else {
                self.rng.range(self.p.delay.0, self.p.delay.1)
            };
            self.seq += 1;
            self.net.push(InFlight {
                at: self.now + delay,
                seq: self.seq,
                from,
                to,
                msg: msg.clone(),
            });
        }
    }

    fn route(&mut self, from: WorkerId, out: Vec<BlobOutput>) {
        for o in out {
            match o {
                BlobOutput::Send(to, msg) => self.send(from, to, msg),
                BlobOutput::Event(BlobEvent::Corrupt { .. }) => self.corrupt_events += 1,
                BlobOutput::Event(BlobEvent::Pinned {
                    by,
                    blob,
                    holder,
                    number,
                }) => self.confirm(
                    from,
                    by,
                    &BlobMessage::Pin {
                        blob,
                        manifest: None,
                        holder,
                        number,
                        sources: vec![],
                    },
                ),
                BlobOutput::Event(BlobEvent::Unpinned {
                    by,
                    blob,
                    holder,
                    number,
                }) => self.confirm(
                    from,
                    by,
                    &BlobMessage::Unpin {
                        blob,
                        holder,
                        number,
                    },
                ),
                BlobOutput::Event(BlobEvent::Complete(_) | BlobEvent::Unavailable(_)) => {}
            }
        }
    }

    fn confirm(&mut self, holder_at: WorkerId, by: WorkerId, what: &BlobMessage) {
        let key = |m: &BlobMessage| match m {
            BlobMessage::Pin { blob, holder, .. } => (0, *blob, holder.clone()),
            BlobMessage::Unpin { blob, holder, .. } => (1, *blob, holder.clone()),
            _ => unreachable!(),
        };
        for p in &mut self.pending {
            if p.from == holder_at && key(&p.msg) == key(what) {
                p.waiting.remove(&by);
            }
        }
        self.pending.retain(|p| !p.waiting.is_empty());
    }

    /// Sends a pin or unpin from `from` to every other replica, until each
    /// confirms. The holder's own replica is changed directly.
    fn broadcast(&mut self, from: WorkerId, msg: BlobMessage) {
        let waiting: BTreeSet<WorkerId> = self.ids().into_iter().filter(|&r| r != from).collect();
        for &to in &waiting {
            self.send(from, to, msg.clone());
        }
        self.pending.push(Pending {
            msg,
            from,
            waiting,
            last: self.now,
        });
    }

    /// Delivers what is due, ticks every replica, resends unconfirmed pins
    /// and, every tenth step, collects garbage, checking that nothing
    /// pinned is lost.
    fn step(&mut self) {
        let now = self.now;
        if !self.healed {
            for id in self.ids() {
                if !self.is_cut(id) && self.rng.chance(self.p.cut) {
                    let d = self.rng.range(self.p.cut_for.0, self.p.cut_for.1);
                    self.cut_until.insert(id, now + d);
                }
            }
        }
        let mut due: Vec<InFlight> = Vec::new();
        let mut i = 0;
        while i < self.net.len() {
            if self.net[i].at <= now {
                due.push(self.net.swap_remove(i));
            } else {
                i += 1;
            }
        }
        due.sort_by_key(|m| (m.at, m.seq));
        for m in due {
            if !self.healed && self.is_cut(m.to) {
                self.lost(m.from, m.to, &m.msg);
                continue;
            }
            let out = self.stores.get_mut(&m.to).unwrap().handle(m.from, m.msg);
            self.route(m.to, out);
        }
        while let Some((asker, source)) = self.unreachable.pop() {
            let out = self.stores.get_mut(&asker).unwrap().unreachable(source);
            self.route(asker, out);
        }
        for id in self.ids() {
            let out = self.stores.get_mut(&id).unwrap().tick();
            self.route(id, out);
        }
        let resend: Vec<(WorkerId, WorkerId, BlobMessage)> = self
            .pending
            .iter_mut()
            .filter(|p| now >= p.last + self.p.resend)
            .flat_map(|p| {
                p.last = now;
                p.waiting
                    .iter()
                    .map(|&to| (p.from, to, p.msg.clone()))
                    .collect::<Vec<_>>()
            })
            .collect();
        for (from, to, msg) in resend {
            self.send(from, to, msg);
        }
        if now.is_multiple_of(10 * self.p.step) {
            for id in self.ids() {
                collect_checked(self.stores.get_mut(&id).unwrap());
            }
        }
        self.now += self.p.step;
    }
}

/// Every item of every pinned blob whose manifest is known, that is stored.
fn pinned_items<S: Storage>(s: &BlobStore<S>) -> BTreeSet<Hash> {
    s.blobs()
        .filter(|&b| s.is_pinned(b))
        .filter_map(|b| Some((b, s.manifest(b)?)))
        .flat_map(|(b, m)| std::iter::once(b.0).chain(m.chunks().iter().copied()))
        .filter(|h| s.storage().contains(h))
        .collect()
}

/// Collects garbage, and checks that no pinned blob, and nothing a pinned
/// blob uses, went.
fn collect_checked<S: Storage>(s: &mut BlobStore<S>) -> Vec<BlobId> {
    let pinned: BTreeSet<BlobId> = s.blobs().filter(|&b| s.is_pinned(b)).collect();
    let before = pinned_items(s);
    let gone = s.collect();
    for b in &gone {
        assert!(!pinned.contains(b), "collected a pinned blob");
    }
    for h in &before {
        assert!(
            s.storage().contains(h),
            "collected an item a pinned blob uses"
        );
    }
    gone
}

struct Outcome {
    corrupt_events: usize,
    corrupted: usize,
    finished_at: u64,
}

fn run(p: Params, seed: u64) -> Outcome {
    let mut sim = Sim::new(p, seed);
    // Blobs; every odd one starts with the chunks of the one before it.
    let mut blobs: Vec<(BlobId, Vec<u8>, WorkerId, Holder)> = Vec::new();
    for i in 0..p.blobs {
        let chunks = sim.rng.range(0, p.max_chunks);
        let tail = sim.rng.range(0, u64::from(p.chunk) - 1);
        let mut data = sim.rng.bytes((chunks * u64::from(p.chunk) + tail) as usize);
        if i % 2 == 1 {
            let prev = &blobs[i - 1].1;
            let whole = prev.len() / p.chunk as usize * p.chunk as usize;
            let mut shared = prev[..whole].to_vec();
            shared.extend(data);
            data = shared;
        }
        let writer = sim.rng.range(1, p.replicas);
        let holder: Holder = format!("holder-{i}").into_bytes();
        let ids = sim.ids();
        let manifest: Manifest = sim
            .stores
            .get_mut(&writer)
            .unwrap()
            .put(&data, p.chunk, &holder, &ids)
            .unwrap();
        let id = manifest.id();
        let with_manifest = sim.rng.chance(500);
        sim.broadcast(
            writer,
            BlobMessage::Pin {
                blob: id,
                manifest: with_manifest.then_some(manifest),
                holder: holder.clone(),
                number: PinNumber::default(),
                sources: ids,
            },
        );
        blobs.push((id, data, writer, holder));
    }
    while sim.now < p.chaos {
        sim.step();
    }
    sim.healed = true;
    let complete = |sim: &Sim| {
        sim.pending.is_empty()
            && sim
                .stores
                .values()
                .all(|s| blobs.iter().all(|(id, ..)| s.is_complete(*id)))
    };
    let limit = sim.now + 60_000;
    while !complete(&sim) {
        assert!(sim.now < limit, "seed {seed}: no convergence after healing");
        sim.step();
    }
    let finished_at = sim.now;
    for s in sim.stores.values() {
        for (id, data, ..) in &blobs {
            assert_eq!(s.read(*id).as_ref(), Some(data), "seed {seed}");
        }
    }
    // Holders drop every blob with an even index; the odd ones share
    // their chunks and stay pinned.
    for (id, _, writer, holder) in blobs.iter().step_by(2) {
        sim.stores.get_mut(writer).unwrap().unpin(*id, holder);
        sim.broadcast(
            *writer,
            BlobMessage::Unpin {
                blob: *id,
                holder: holder.clone(),
                number: PinNumber::default(),
            },
        );
    }
    let end = sim.now + config().grace_ticks * sim.p.step + 5_000;
    while sim.now < end || !sim.pending.is_empty() {
        sim.step();
    }
    for s in sim.stores.values() {
        let kept: BTreeSet<BlobId> = s.blobs().collect();
        let want: BTreeSet<BlobId> = blobs.iter().skip(1).step_by(2).map(|b| b.0).collect();
        assert_eq!(kept, want, "seed {seed}: only the pinned blobs are kept");
        for (id, data, ..) in blobs.iter().skip(1).step_by(2) {
            assert_eq!(s.read(*id).as_ref(), Some(data), "seed {seed}");
        }
        let stored: BTreeSet<Hash> = s.storage().hashes().copied().collect();
        assert_eq!(
            stored,
            pinned_items(s),
            "seed {seed}: nothing else is stored"
        );
    }
    Outcome {
        corrupt_events: sim.corrupt_events,
        corrupted: sim.corrupted,
        finished_at,
    }
}

#[test]
fn replicas_converge_despite_loss_cuts_and_corruption() {
    let mut corrupt_events = 0;
    let mut corrupted = 0;
    let mut slowest = 0;
    for seed in 0..40 {
        let replicas = if seed % 2 == 0 { 3 } else { 5 };
        let o = run(Params::new(replicas), seed);
        corrupt_events += o.corrupt_events;
        corrupted += o.corrupted;
        slowest = slowest.max(o.finished_at);
    }
    assert!(corrupted > 0, "the corrupting replica never corrupted");
    // Every corrupted copy that arrived was refused at most once (and the
    // reads above match); some were lost on the way.
    assert!(
        corrupt_events > 0 && corrupt_events <= corrupted,
        "corrupted {corrupted}, refused {corrupt_events}"
    );
    println!("corrupted {corrupted}, refused {corrupt_events}, slowest {slowest} ms");
}

#[test]
fn a_blob_survives_with_one_source_left() {
    // Only the writer has the blob, and the other sources are gone for
    // good: replicas still complete from it.
    let mut p = Params::new(3);
    p.corrupt = 0;
    let mut sim = Sim::new(p, 7);
    let data = sim.rng.bytes(10 * 4096 + 5);
    let ids = vec![1, 2, 3, 4, 5];
    let m = sim
        .stores
        .get_mut(&1)
        .unwrap()
        .put(&data, p.chunk, b"h", &ids)
        .unwrap();
    for id in [2, 3] {
        let out = sim.stores.get_mut(&id).unwrap().handle(
            1,
            BlobMessage::Pin {
                blob: m.id(),
                manifest: None,
                holder: b"h".to_vec(),
                number: PinNumber::default(),
                sources: ids.clone(),
            },
        );
        sim.route(id, out);
    }
    sim.healed = true;
    // Workers 4 and 5 do not exist: no request to them can be sent.
    while !(2..=3).all(|id| sim.stores[&id].is_complete(m.id())) {
        assert!(sim.now < 30_000, "no convergence");
        sim.step();
    }
    assert_eq!(sim.stores[&3].read(m.id()), Some(data));
}
