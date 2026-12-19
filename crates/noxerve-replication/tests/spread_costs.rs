//! What writes cost until every copy has them, counted over the real state
//! machines: each worker's copy ([`Reconciler`]), and the one that sends
//! writes on along the tree ([`Spreader`]). A link carries one frame per
//! crossing.
//!
//! The limits: at most 2 bytes sent per byte delivered, and at most twice
//! the mean from the busiest worker. A byte delivered is one of a write's
//! name and item, at each worker but its writer. Groups of 300 and 3,000
//! run only with `NOXERVE_SPREAD=full`; `--nocapture` prints the counts.
//!
//! [`Reconciler`]: noxerve_replication::reconcile::Reconciler
//! [`Spreader`]: noxerve_replication::spread::Spreader

mod reconcile_net;

use std::collections::{BTreeMap, BTreeSet};

use noxerve_machine::Machine;
use noxerve_placement::balance::Rng;
use noxerve_placement::fanout::rotated::RotatedTrees;
use noxerve_placement::{GroupSalt, View};
use noxerve_replication::reconcile::{self, Item, Limits, Message, Range};
use noxerve_replication::spread::{self, Spreader};
use reconcile_net::{Copy, Write as Entry};

/// The bytes around the writes of one frame, as today's envelope has them
/// (protocol.md, sections 3.1 and 9.1) for a map named "orders": the length,
/// then `{"state": {"name": "orders", "message": {"map-spread": [...]}}}`.
fn frame() -> u64 {
    use ciborium::Value::{Array, Map, Text};
    let message = Map(vec![(Text("map-spread".into()), Array(vec![]))]);
    let state = Map(vec![
        (Text("name".into()), Text("orders".into())),
        (Text("message".into()), message),
    ]);
    encoded(Map(vec![(Text("state".into()), state)])) + 4
}

/// The same with small integers for the kinds and fields, the declared
/// state object by its index, and a length of one or two bytes.
fn compact_frame() -> u64 {
    use ciborium::Value::{Array, Integer, Map};
    let message = Map(vec![(Integer(7.into()), Array(vec![]))]);
    let state = Map(vec![
        (Integer(1.into()), Integer(0.into())),
        (Integer(2.into()), message),
    ]);
    encoded(Map(vec![(Integer(12.into()), state)])) + 2
}

fn encoded(value: ciborium::Value) -> u64 {
    let mut bytes = Vec::new();
    ciborium::into_writer(&value, &mut bytes).expect("it encodes");
    bytes.len() as u64
}

type Spread = spread::Write<u64, Entry>;

enum Carried {
    Writes(Vec<Spread>),
    Compared(Message<u64, Entry>),
}

struct Group {
    copies: Vec<Copy>,
    spreaders: Vec<Spreader<u64, Entry>>,
    links: Vec<(usize, usize, Carried)>,
    crashed: BTreeSet<usize>,
    sent: Vec<u64>,
    /// Per worker, the writes it sent.
    writes_sent: Vec<u64>,
    frames: u64,
    /// Bytes of writes that their writers made, for one copy each.
    written: u64,
    behind: u64,
}

impl Group {
    fn of(n: usize) -> Self {
        let view = View::new(0, 0..n as u64);
        let trees = RotatedTrees::new(&GroupSalt::derive(b"spread"), &view, |_| None);
        let piece = Limits::default().piece;
        let spreader = |me| Spreader::new(me, trees.clone(), piece);
        Self {
            copies: vec![Copy::founded(Limits::default()); n],
            spreaders: (0..n as u64).map(spreader).collect(),
            links: Vec::new(),
            crashed: BTreeSet::new(),
            sent: vec![0; n],
            writes_sent: vec![0; n],
            frames: 0,
            written: 0,
            behind: 0,
        }
    }

    fn send(&mut self, from: usize, to: u64, carried: Carried) {
        let weight = match &carried {
            Carried::Writes(writes) => {
                self.writes_sent[from] += writes.len() as u64;
                spread::weight(writes)
            }
            Carried::Compared(message) => message.weight(),
        };
        self.frames += 1;
        self.sent[from] += frame() + weight;
        self.links.push((from, to as usize, carried));
    }

    fn spread(&mut self, at: usize, input: spread::Input<u64, Entry>) {
        let mut out = Vec::new();
        self.spreaders[at].step(input, &mut out);
        for o in out {
            match o {
                spread::Output::Send(to, writes) => self.send(at, to, Carried::Writes(writes)),
                spread::Output::Behind(_) => self.behind += 1,
            }
        }
    }

    /// Takes a step of a copy. Returns whether what it holds changed.
    fn copy(&mut self, at: usize, input: reconcile::Input<u64, Entry>) -> bool {
        let mut out = Vec::new();
        self.copies[at].step(input, &mut out);
        let mut changed = false;
        for o in out {
            match o {
                reconcile::Output::Send(to, m) => self.send(at, to, Carried::Compared(m)),
                reconcile::Output::Changed(_) => changed = true,
                o => panic!("{o:?}"),
            }
        }
        changed
    }

    fn write(&mut self, at: usize, name: u64, weight: u64) {
        let item = Entry { version: 1, weight };
        self.written += Item::<u64>::weight(&item, &name);
        self.copy(at, reconcile::Input::Join(name, item.clone()));
        self.spread(at, spread::Input::Own(name, item));
    }

    /// Delivers all that is under way. Returns whether there was anything.
    fn cross(&mut self) -> bool {
        let links = std::mem::take(&mut self.links);
        let any = !links.is_empty();
        for (from, to, carried) in links {
            let gone = self.crashed.contains(&to);
            match carried {
                Carried::Writes(writes) => {
                    for write in writes.into_iter().filter(|_| !gone) {
                        let join = reconcile::Input::Join(write.name, write.item.clone());
                        if self.copy(to, join) {
                            self.spread(to, spread::Input::New(write));
                        }
                    }
                    self.spread(from, spread::Input::Sent(to as u64));
                }
                Carried::Compared(message) if !gone => {
                    self.copy(to, reconcile::Input::Received(from as u64, message));
                }
                Carried::Compared(_) => {
                    self.copy(from, reconcile::Input::Closed(to as u64));
                }
            }
        }
        any
    }

    fn run(&mut self) -> u64 {
        let mut crossings = 0;
        while self.cross() {
            crossings += 1;
        }
        crossings
    }

    /// The workers that live and lack something that another one holds.
    fn behind(&self) -> usize {
        let live = || (0..self.copies.len()).filter(|w| !self.crashed.contains(w));
        let digest = |w: usize| self.copies[w].content().digest(&Range::all());
        let most = live().map(digest).max_by_key(|d| d.count).unwrap();
        live().filter(|w| digest(*w) != most).count()
    }

    /// Bytes sent per byte delivered, and the busiest worker against the
    /// mean.
    fn costs(&self) -> (f64, f64) {
        let all = self.sent.iter().sum::<u64>() as f64;
        let n = self.sent.len() as f64;
        let most = *self.sent.iter().max().unwrap() as f64;
        (all / (self.written as f64 * (n - 1.0)), most * n / all)
    }
}

fn sizes() -> Vec<usize> {
    let full = std::env::var("NOXERVE_SPREAD").is_ok_and(|v| v == "full");
    if full {
        vec![3, 30, 300, 3000]
    } else {
        vec![3, 30]
    }
}

fn report(what: &str, group: &Group, crossings: u64) -> (f64, f64) {
    let (bytes, busiest) = group.costs();
    println!(
        "{what}, {} workers: {crossings} crossings, {} frames, {bytes:.2} bytes per byte delivered, \
         busiest {busiest:.2} times the mean, {} queues dropped",
        group.copies.len(),
        group.frames,
        group.behind
    );
    (bytes, busiest)
}

/// A write alone in a frame costs `(w + T + H) / w` bytes per byte
/// delivered, for a write of `w` bytes, `T` bytes that name its tree, and
/// `H` bytes of frame. So it meets 2 if `w ≥ T + H`, and no smaller write
/// does.
#[test]
fn one_write_reaches_every_copy_once() {
    let (tree, h, compact) = (spread::TREE, frame(), compact_frame());
    println!(
        "a lone write: T = {tree} B, H = {h} B today and {compact} B compact, so 2 bytes per byte \
         delivered from {} B on, or {} B",
        tree + h,
        tree + compact
    );
    for n in sizes() {
        for weight in [8, 30, tree + h - 1, tree + h, 1024] {
            let mut group = Group::of(n);
            group.write(n / 2, 7, weight);
            let crossings = group.run();
            let (bytes, _) = report(&format!("one write of {weight} B"), &group, crossings);
            assert_eq!(group.behind(), 0);
            assert_eq!(group.frames, n as u64 - 1);
            let formula = (weight + tree + h) as f64 / weight as f64;
            assert!((bytes - formula).abs() < 1e-9, "{bytes} against {formula}");
            assert_eq!(bytes <= 2.0, weight >= tree + h);
        }
    }
}

#[test]
fn a_busy_writer_and_busy_groups_spread_evenly() {
    for n in sizes() {
        let count = if n == 3000 { 1000 } else { 3000 };
        for (what, one) in [("one writes", true), ("all write", false)] {
            let mut group = Group::of(n);
            let mut crossings = 0;
            for name in 0..count {
                let at = if one { 0 } else { name as usize % n };
                group.write(at, name, 100);
                // Ten writes are made in the time of a crossing.
                if name % 10 == 9 {
                    crossings += u64::from(group.cross());
                }
            }
            crossings += group.run();
            let (bytes, busiest) = report(what, &group, crossings);
            assert_eq!(group.behind(), 0);
            assert!(bytes <= 2.0, "{bytes}");
            // A lone writer sends two copies of each write, where the mean is
            // n - 1 copies for n workers, and no tree but a chain asks less.
            // In bytes it is more: each of its writes takes another tree, so
            // its frames hold one write each, and others' hold more.
            let copies = &group.writes_sent;
            let mean = copies.iter().sum::<u64>() as f64 / n as f64;
            let most = *copies.iter().max().unwrap() as f64 / mean;
            println!("  busiest {most:.2} times the mean in copies");
            let limit = if one {
                2.0 * n as f64 / (n - 1) as f64
            } else {
                1.5
            };
            assert!(most <= limit + 1e-9, "{most}");
            // Its frames hold a write of 109 bytes and 30 bytes around it.
            assert!(busiest <= 1.15 * limit, "{busiest}");
        }
    }
}

/// A worker crashes before it sends a write on, and nobody knows yet: then
/// one comparison per worker and round brings the write to all others.
#[test]
fn a_crash_on_the_way_is_repaired_by_comparisons() {
    for n in sizes().into_iter().filter(|n| *n > 3) {
        let mut rng = Rng::new(n as u64);
        let (mut worst, mut dearest) = (0, 0.0f64);
        let mut by_misses = BTreeMap::new();
        for name in 0..if n == 3000 { 5 } else { 50 } {
            let mut group = Group::of(n);
            group.write(0, name, 1024);
            // The worst place: a child of the writer, with half of them
            // below it.
            let child = group.links[0].1;
            group.crashed.insert(child);
            group.run();
            let missed = group.behind();
            assert!(missed <= n / 2, "{missed} of {n}");
            let mut rounds = 0;
            while group.behind() > 0 {
                rounds += 1;
                assert!(rounds < 50);
                for a in (0..n).filter(|a| *a != child) {
                    let b = (a + 1 + rng.index(n - 1)) % n;
                    group.copy(a, reconcile::Input::Round);
                    let compare = reconcile::Input::Compare {
                        with: b as u64,
                        range: Range::all(),
                        differs: false,
                    };
                    group.copy(a, compare);
                }
                group.run();
            }
            let most = by_misses.entry(missed).or_insert(0);
            *most = rounds.max(*most);
            worst = worst.max(rounds);
            dearest = dearest.max(group.costs().0);
        }
        println!(
            "a crash below the writer, {n} workers: at most {worst} rounds and {dearest:.2} bytes \
             per byte delivered; rounds by how many missed it: {by_misses:?}"
        );
        assert!(worst <= 10, "{worst}");
    }
}
