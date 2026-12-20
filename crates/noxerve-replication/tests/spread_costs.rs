//! What writes cost until every copy has them, counted over the real state
//! machines: each worker's copy ([`Reconciler`]), and the one that sends
//! writes on along the tree ([`Spreader`]). A link carries one frame per
//! crossing.
//!
//! The targets: at most 2 bytes sent per byte delivered, and at most twice
//! the mean from the busiest worker. The tests hold the counts to what is
//! sure, and print the rest. A byte delivered is one of a write's name and
//! item, at each worker but its writer. Groups of 300 and 3,000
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
    Missed(u64, Vec<spread::Tree>),
}

struct Group {
    trees: RotatedTrees,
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
    /// Messages that told a worker that it missed writes.
    missed: u64,
    /// Workers whose links take no frames of writes for now.
    held: BTreeSet<usize>,
    /// The tree that each write left its writer in.
    tree_of: BTreeMap<u64, spread::Tree>,
    /// The workers that each copy heard to be in the view.
    entered: BTreeSet<(usize, u64)>,
}

impl Group {
    fn of(n: usize) -> Self {
        Self::with_frames(n, Limits::default().piece)
    }

    /// A group whose frames of writes take at most `piece` bytes.
    fn with_frames(n: usize, piece: u64) -> Self {
        let view = View::new(0, 0..n as u64);
        let trees = RotatedTrees::new(&GroupSalt::derive(b"spread"), &view, |_| None);
        let spreader = |me| Spreader::new(me, trees.clone(), piece);
        Self {
            trees: trees.clone(),
            copies: vec![Copy::founded(Limits::default()); n],
            spreaders: (0..n as u64).map(spreader).collect(),
            links: Vec::new(),
            crashed: BTreeSet::new(),
            sent: vec![0; n],
            writes_sent: vec![0; n],
            frames: 0,
            written: 0,
            missed: 0,
            held: BTreeSet::new(),
            tree_of: BTreeMap::new(),
            entered: BTreeSet::new(),
        }
    }

    fn send(&mut self, from: usize, to: u64, carried: Carried) {
        let weight = match &carried {
            Carried::Writes(writes) => {
                self.writes_sent[from] += writes.len() as u64;
                for w in writes.iter().filter(|w| w.writer == from as u64) {
                    self.tree_of.insert(w.name, (w.writer, w.tree));
                }
                spread::weight(writes)
            }
            Carried::Compared(message) => message.weight(),
            Carried::Missed(_, trees) => spread::TREE * trees.len() as u64,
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
                spread::Output::Missed(to, epoch, trees) => {
                    self.missed += 1;
                    self.send(at, to, Carried::Missed(epoch, trees));
                }
                spread::Output::Behind(compare) => {
                    self.copy(at, compare);
                }
            }
        }
    }

    /// Takes a step of a copy. Returns whether what it holds changed.
    fn copy(&mut self, at: usize, input: reconcile::Input<u64, Entry>) -> bool {
        // Every worker is in the view, crashed ones too, as nobody knows
        // yet: each copy hears so before it first deals with one.
        let other = match &input {
            reconcile::Input::Received(w, _) => Some(*w),
            reconcile::Input::Compare { with, .. } => Some(*with),
            _ => None,
        };
        if let Some(w) = other
            && self.entered.insert((at, w))
        {
            self.copies[at].step(reconcile::Input::Entered(w), &mut Vec::new());
        }
        let mut out = Vec::new();
        self.copies[at].step(input, &mut out);
        let mut changed = false;
        for o in out {
            match o {
                reconcile::Output::Send(to, m) => self.send(at, to, Carried::Compared(m)),
                reconcile::Output::Changed(_) => changed = true,
                reconcile::Output::Compared {
                    with,
                    completed: true,
                } => self.spread(at, spread::Input::Caught(with)),
                reconcile::Output::Compared { with, .. } => {
                    self.spread(at, spread::Input::Ended(with));
                }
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
        let mut any = false;
        for (from, to, carried) in links {
            let gone = self.crashed.contains(&to);
            if self.held.contains(&to) && matches!(carried, Carried::Writes(_)) {
                self.links.push((from, to, carried));
                continue;
            }
            any = true;
            match carried {
                Carried::Writes(writes) => {
                    let mut had = BTreeSet::new();
                    for write in writes.into_iter().filter(|_| !gone) {
                        let join = reconcile::Input::Join(write.name, write.item.clone());
                        if self.copy(to, join) {
                            self.spread(to, spread::Input::New(write));
                        } else if self.copies[to].content().get(&write.name) == Some(&write.item) {
                            had.insert((write.writer, write.tree));
                        }
                    }
                    if !had.is_empty() {
                        self.spread(to, spread::Input::Had(had.into_iter().collect()));
                    }
                    self.spread(from, spread::Input::Sent(to as u64));
                }
                Carried::Compared(message) if !gone => {
                    self.copy(to, reconcile::Input::Received(from as u64, message));
                }
                Carried::Compared(_) => {
                    self.copy(from, reconcile::Input::Closed(to as u64));
                }
                Carried::Missed(epoch, trees) if !gone => {
                    self.spread(to, spread::Input::Missed(from as u64, epoch, trees));
                }
                Carried::Missed(..) => {}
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

    /// Rounds in which each live worker compares with one other, drawn,
    /// until none is behind. Returns how many it took.
    fn repair(&mut self, rng: &mut Rng) -> u64 {
        let n = self.copies.len();
        let mut rounds = 0;
        while self.behind() > 0 {
            rounds += 1;
            assert!(rounds < 50);
            let live: Vec<usize> = (0..n).filter(|a| !self.crashed.contains(a)).collect();
            for a in live {
                let b = (a + 1 + rng.index(n - 1)) % n;
                let compare = reconcile::Input::Compare {
                    with: b as u64,
                    range: Range::all(),
                    differs: false,
                };
                self.copy(a, compare);
            }
            self.run();
        }
        rounds
    }

    /// How many workers are below `w` in a tree.
    fn below(&self, (writer, tree): spread::Tree, w: usize) -> usize {
        let mut count = 0;
        let mut next = vec![w as u64];
        while let Some(at) = next.pop() {
            let children = self.trees.children(writer, u64::from(tree), at);
            count += children.len();
            next.extend(children);
        }
        count
    }

    /// Bytes sent per byte delivered, and the busiest worker against the
    /// mean.
    /// Bytes sent per byte delivered to the workers that run, and what the
    /// busiest sends against the mean of those that run: a crashed worker
    /// sends nothing, and would lower the mean.
    fn costs(&self) -> (f64, f64) {
        let all = self.sent.iter().sum::<u64>() as f64;
        let live = (self.sent.len() - self.crashed.len()) as f64;
        let most = *self.sent.iter().max().unwrap() as f64;
        (
            all / (self.written as f64 * (live - 1.0)),
            most * live / all,
        )
    }
}

fn sizes() -> Vec<usize> {
    let full = std::env::var("NOXERVE_SPREAD").is_ok_and(|v| v == "full");
    if full {
        vec![3, 5, 10, 30, 100, 300, 3000]
    } else {
        vec![3, 5, 10, 30, 100]
    }
}

fn report(what: &str, group: &Group, crossings: u64) -> (f64, f64) {
    let (bytes, busiest) = group.costs();
    println!(
        "{what}, {} workers: {crossings} crossings, {} frames, {bytes:.2} bytes per byte delivered, \
         busiest {busiest:.2} times the mean, {} told that they missed writes",
        group.copies.len(),
        group.frames,
        group.missed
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
        for weight in [100, 1024] {
            for (what, one) in [("one writes", true), ("all write", false)] {
                let mut group = Group::of(n);
                let mut crossings = 0;
                for name in 0..count {
                    let at = if one { 0 } else { name as usize % n };
                    group.write(at, name, weight);
                    // Ten writes are made in the time of a crossing.
                    if name % 10 == 9 {
                        crossings += u64::from(group.cross());
                    }
                }
                crossings += group.run();
                let what = format!("{what} {weight} B");
                let (bytes, busiest) = report(&what, &group, crossings);
                assert_eq!(group.behind(), 0);
                // Ten writes of 1 KiB at most arrive at a worker in a
                // crossing, and it has at most 8 children in their trees:
                // far less than FRAMES pieces wait, and nothing comes by an
                // exchange.
                assert_eq!(group.missed, 0);
                assert!(bytes <= 2.0, "{bytes}");
                // A lone writer sends one copy of each write, where the
                // mean is n - 1 copies for n workers.
                let copies = &group.writes_sent;
                let mean = copies.iter().sum::<u64>() as f64 / n as f64;
                let most = *copies.iter().max().unwrap() as f64 / mean;
                if one {
                    assert_eq!(copies[0], count);
                } else {
                    assert!(most <= 1.5, "{most}");
                }
                // In bytes, at worst the busiest sends each write in a frame
                // of its own, and the others as many as a frame holds.
                let alone = (weight + spread::TREE + frame()) as f64 / weight as f64;
                assert!(busiest <= most * alone + 1e-9, "{busiest}");
                println!("  busiest {most:.2} times the mean in copies, {busiest:.2} in bytes");
                // The limit of benchmarks.md: no worker sends more than
                // twice the mean.
                assert!(busiest <= 2.0, "{what}: {busiest}");
            }
        }
    }
}

/// A worker crashes before it sends a write on, and nobody knows yet: then
/// one comparison per worker and round brings the write to all others.
#[test]
fn a_crash_on_the_way_is_repaired_by_comparisons() {
    for n in sizes().into_iter().filter(|n| *n > 3) {
        let mut rng = Rng::new(n as u64);
        let (mut worst, mut dearest, mut busiest) = (0, 0.0f64, 0.0f64);
        let mut by_misses = BTreeMap::new();
        for name in 0..if n == 3000 { 5 } else { 50 } {
            let mut group = Group::of(n);
            group.write(0, name, 1024);
            // The writer's one child: all others are below it.
            let child = group.links[0].1;
            group.crashed.insert(child);
            group.run();
            let missed = group.behind();
            assert_eq!(missed, n - 2);
            let rounds = group.repair(&mut rng);
            let most = by_misses.entry(missed).or_insert(0);
            *most = rounds.max(*most);
            worst = worst.max(rounds);
            dearest = dearest.max(group.costs().0);
            busiest = busiest.max(group.costs().1);
        }
        println!(
            "a crash below the writer, {n} workers: at most {worst} rounds, {dearest:.2} bytes \
             per byte delivered and the busiest {busiest:.2} times the mean in bytes; rounds by \
             how many missed it: {by_misses:?}"
        );
    }
}

/// A worker crashes under a busy writer, and nobody knows yet: in each tree
/// the workers below it miss the write, all others in the trees in which it
/// is the writer's child. Comparisons bring them the rest.
#[test]
fn a_crash_under_a_busy_writer_is_repaired_by_comparisons() {
    for n in sizes().into_iter().filter(|n| *n > 3) {
        let mut rng = Rng::new(n as u64);
        let count = if n == 3000 { 300 } else { 1000 };
        let mut group = Group::of(n);
        group.write(0, 0, 100);
        // A child of the writer in the tree of its first frame.
        let child = group.links[0].1;
        group.crashed.insert(child);
        for name in 1..count {
            group.write(0, name, 100);
            if name % 10 == 9 {
                group.cross();
            }
        }
        group.run();
        let live = (0..n).filter(|w| *w != child);
        let missed = |name| {
            live.clone()
                .filter(|w| group.copies[*w].content().get(&name).is_none())
                .count()
        };
        let most = (0..count).map(missed).max().unwrap();
        let all: usize = (0..count).map(missed).sum();
        // Exactly the workers below it in the tree of each write.
        for name in 0..count {
            let below = group.below(group.tree_of[&name], child);
            assert_eq!(missed(name), below, "write {name}");
        }
        let rounds = group.repair(&mut rng);
        let (bytes, busiest) = group.costs();
        println!(
            "a crash under a busy writer, {n} workers, {count} writes: at most {most} missed one, \
             {:.1} on average; {rounds} rounds of comparisons, {bytes:.2} bytes per byte \
             delivered, the busiest {busiest:.2} times the mean in bytes",
            all as f64 / count as f64
        );
        assert!(
            busiest <= 2.0,
            "{n}: the busiest {busiest:.2} times the mean"
        );
    }
}

/// A worker that takes no frames for a while under a busy writer: what
/// waits for it is dropped, and the whole subtree below it in the trees of
/// the dropped writes catches up, each worker by comparing with its parent
/// once the parent did, with no other comparison. Frames of one write each,
/// so that each of its parents, one in each tree, passes the bound. One
/// write per crossing, as fast as the other links take them: so what is
/// dropped is what waited for the slow link alone, and the costs are those
/// of catching up, not of a writer that overruns every link.
#[test]
fn a_slow_link_is_caught_up_down_its_subtree() {
    for n in sizes().into_iter().filter(|n| *n > 3) {
        let mut group = Group::with_frames(n, 1024);
        group.write(0, 0, 1024);
        // The child of the writer in the tree of its first frame.
        let child = group.links[0].1;
        group.held.insert(child);
        let count = 3000;
        for name in 1..count {
            group.write(0, name, 1024);
            group.cross();
        }
        group.run();
        let missed = group.missed;
        assert!(missed > 0, "the bound was passed");
        group.held.clear();
        let crossings = group.run();
        let (bytes, busiest) = group.costs();
        println!(
            "a slow link below a busy writer, {n} workers: told {missed} times that writes were \
             missed, all equal {crossings} crossings after the link took frames again, {bytes:.2} \
             bytes per byte delivered, the busiest {busiest:.2} times the mean"
        );
        assert_eq!(group.behind(), 0, "{n}: caught up with no other comparison");
        assert!(bytes <= 2.0, "{n}: {bytes:.2} bytes per byte");
        assert!(
            busiest <= 2.0,
            "{n}: the busiest {busiest:.2} times the mean"
        );
    }
}
