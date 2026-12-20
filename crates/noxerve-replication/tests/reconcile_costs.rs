//! What reconciliation sends, counted over the real state machines at 3,
//! 30, 300 and 3,000 members and for maps of up to 100,000 entries: idle,
//! after one change, for a worker that joins, and after a cut. Sizes are
//! those of [`Message::weight`], which a frame's encoding follows closely.
//!
//! The limits are ratios between sizes: a cost that grows with the content
//! fails, whatever its amount. `cargo test --test reconcile_costs --
//! --nocapture` prints the counts.
//!
//! [`Message::weight`]: noxerve_replication::reconcile::Message::weight

mod reconcile_net;

use std::collections::BTreeMap;

use noxerve_placement::balance::Rng;
use noxerve_replication::reconcile::{Input, Limits};
use reconcile_net::{Copy, Net, Sent, Write};

const MEMBER: u64 = 474;
const ENTRY: u64 = 900;

type Items = BTreeMap<u64, Write>;

/// `k` items of `weight` bytes, under names drawn at random.
fn items(k: u64, weight: u64) -> Items {
    let mut rng = Rng::new(k);
    let item = Write { version: 1, weight };
    let mut items = Items::new();
    while (items.len() as u64) < k {
        items.insert(rng.next_u64(), item.clone());
    }
    items
}

/// Every `each`th item from `from` on, written once more.
fn written(x: &Items, from: usize, each: usize, version: u64) -> Items {
    let mut y = x.clone();
    for i in y.values_mut().skip(from).step_by(each) {
        i.version = version;
    }
    y
}

/// Two copies compare, and end with the same.
fn compare(x: &Items, y: &Items, differs: bool) -> Sent {
    let mut net = Net::default();
    net.found(1, Limits::default(), x);
    net.found(2, Limits::default(), y);
    net.compare(1, 2, differs);
    net.run(&mut Rng::new(1));
    assert!(net.copies[&1].content() == net.copies[&2].content());
    net.sent
}

/// A worker joins and takes `x` from `sources` whole copies.
fn joins(x: &Items, sources: u64) -> Sent {
    let mut net = Net::default();
    for id in 1..=sources {
        net.found(id, Limits::default(), x);
    }
    net.add(0, Copy::joining(Limits::default()));
    net.step(0, Input::CatchUp((1..=sources).collect()));
    net.run(&mut Rng::new(1));
    assert!(net.copies[&0].is_whole());
    assert!(net.copies[&0].content() == net.copies[&1].content());
    net.sent
}

fn busiest(sent: &Sent) -> u64 {
    let served = sent.by.iter().filter(|(id, _)| **id != 0);
    served.map(|(_, bytes)| *bytes).max().unwrap_or(0)
}

#[test]
fn idle_copies_send_one_digest_and_its_answer_whatever_they_hold() {
    for k in [3, 30, 300, 3000, 100_000] {
        let x = items(k, ENTRY);
        let sent = compare(&x, &x, false);
        println!(
            "idle, {k} entries: {} frame, {} bytes",
            sent.frames, sent.bytes
        );
        assert_eq!((sent.frames, sent.bytes), (2, 36));
    }
}

#[test]
fn one_difference_costs_the_logarithm_of_the_size() {
    let mut cost = BTreeMap::new();
    for (what, weight, sizes) in [
        ("members", MEMBER, [3, 30, 300, 3000]),
        ("entries", ENTRY, [30, 1000, 10_000, 100_000]),
    ] {
        for k in sizes {
            let x = items(k, weight);
            let y = written(&x, k as usize / 2, usize::MAX, 2);
            // Members learn from their probes that they differ.
            let differs = what == "members";
            let (behind, ahead) = (compare(&x, &y, differs), compare(&y, &x, differs));
            for (who, sent) in [("asker", &behind), ("answerer", &ahead)] {
                let (f, b, q) = (sent.frames, sent.bytes, sent.questions);
                println!(
                    "one change, {k} {what}, the {who} lacks it: {f} frames, {b} bytes, {q} questions"
                );
            }
            cost.insert((what, k), behind.bytes.max(ahead.bytes));
        }
    }
    let ratio = |a, b| cost[&a] as f64 / cost[&b] as f64;
    assert!(ratio(("entries", 100_000), ("entries", 1000)) <= 2.0);
    assert!(ratio(("members", 3000), ("members", 30)) <= 2.5);
    // The whole list both ways, as three members send today.
    assert!(cost[&("members", 3)] <= 2 * 3 * MEMBER);
}

#[test]
fn a_joining_worker_gets_each_item_once_from_many() {
    for (what, weight, sizes) in [
        ("members", MEMBER, [3, 30, 300, 3000]),
        ("entries", ENTRY, [30, 1000, 10_000, 100_000]),
    ] {
        for k in sizes {
            let x = items(k, weight);
            let sources = if k == 100_000 { 3 } else { 8.min(k) };
            let sent = joins(&x, sources);
            let (most, f, b, h) = (busiest(&sent), sent.frames, sent.bytes, sent.heaviest);
            println!(
                "join, {k} {what}: {f} frames, {b} bytes, {most} from the busiest of {sources}, heaviest {h}"
            );
            assert!(b as f64 <= 1.1 * (k * weight) as f64 + 100.0, "{b}");
            assert!(h <= Limits::default().piece);
            // Three pieces or twice the mean, whichever is more.
            assert!(
                most <= (2 * b / sources).max(3 * Limits::default().piece),
                "{most}"
            );
        }
    }
}

#[test]
fn a_cut_costs_what_changed() {
    for (k, changed) in [(1000, 100), (10_000, 100), (100_000, 1000)] {
        let x = items(k, ENTRY);
        let each = (k / changed) as usize;
        let sent = compare(
            &written(&x, 0, each, 2),
            &written(&x, each / 2, each, 3),
            false,
        );
        let (f, b, q) = (sent.frames, sent.bytes, sent.questions);
        let news = 2 * changed * ENTRY;
        println!(
            "cut, {k} entries, {changed} changed on each side: {f} frames, {b} bytes, {q} questions; the changes are {news}"
        );
        assert!(b <= 4 * news, "{b}");
        assert!(sent.heaviest <= Limits::default().piece);
    }
}
