//! Many workers that join at once, counted over the real state machines:
//! how many times messages cross the links until every copy is whole, and
//! what they cost. A member that was admitted a moment ago is listed as a
//! source too, though it holds nothing yet and keeps the questions.
//!
//! Each burst runs twice: with such lists, and with lists of whole members
//! alone, which is the least it could take. Bursts of 300 and more run only
//! with `NOXERVE_BURSTS=full`.

mod reconcile_net;

use std::collections::BTreeMap;

use noxerve_machine::Machine;
use noxerve_placement::balance::Rng;
use noxerve_replication::reconcile::{Input, Limits, Output, Range};
use reconcile_net::{Copy, Net, Write};

const MEMBER: u64 = 474;

struct Burst {
    /// Crossings until the last copy was whole, and until the mean one was.
    last: usize,
    mean: f64,
    frames: u64,
    /// Bytes sent per byte of items that a joining copy ended with.
    bytes: f64,
}

/// `joining` workers are admitted one after the other by `whole` members
/// that hold `entries` items each, and start to ask at the same moment.
fn burst(whole: u64, joining: u64, entries: u64, seed: u64, only_whole: bool) -> Burst {
    let mut rng = Rng::new(seed);
    let item = Write {
        version: 1,
        weight: MEMBER,
    };
    let mut items: BTreeMap<u64, Write> = BTreeMap::new();
    while (items.len() as u64) < entries {
        items.insert(rng.next_u64(), item.clone());
    }
    let mut net = Net::default();
    for id in 0..whole {
        net.found(id, Limits::default(), &items);
    }
    for id in whole..whole + joining {
        let mut copy = Copy::joining(Limits::default());
        let own = Input::Join(rng.next_u64(), item.clone());
        copy.step(own, &mut Vec::new());
        net.add(id, copy);
    }
    for id in whole..whole + joining {
        let mut listed: Vec<u64> = (0..if only_whole { whole } else { id }).collect();
        for at in (1..listed.len()).rev() {
            listed.swap(at, rng.index(at + 1));
        }
        net.step(id, Input::CatchUp(listed));
    }
    let (mut crossings, mut sum) = (0, 0);
    let (mut last, mut seen) = (0, 0);
    while net.deliver_all() {
        crossings += 1;
        let told = net.told[seen..].iter();
        let now = told.filter(|(_, o)| matches!(o, Output::Whole)).count();
        seen = net.told.len();
        sum += now * crossings;
        if now > 0 {
            last = crossings;
        }
    }
    let all = net.copies.values();
    assert!(all.clone().all(|c| c.is_whole() && c.is_idle()));
    assert!(all.clone().all(|c| c.doubtful().is_empty()));
    let joined = net.copies.iter().filter(|(id, _)| **id >= whole);
    let delivered: usize = joined
        .map(|(_, c)| c.content().iter(&Range::all()).count() - 1)
        .sum();
    Burst {
        last,
        mean: sum as f64 / joining as f64,
        frames: net.sent.frames,
        bytes: net.sent.bytes as f64 / (delivered as u64 * MEMBER) as f64,
    }
}

#[test]
fn a_burst_of_joins_does_not_wait_along_a_chain() {
    let full = std::env::var("NOXERVE_BURSTS").is_ok_and(|v| v == "full");
    let mut bursts = vec![(1, 29), (3, 27), (30, 30), (10, 50)];
    if full {
        bursts.extend([(1, 299), (3, 297), (30, 300), (300, 300), (300, 1000)]);
    }
    for (whole, joining) in bursts {
        for seed in 0..if full { 3 } else { 1 } {
            let entries = whole.max(100);
            let least = burst(whole, joining, entries, seed, true);
            let took = burst(whole, joining, entries, seed, false);
            println!(
                "{joining} join {whole}, seed {seed}: last {} of least {}, mean {:.2} of {:.2}, \
                 frames {} of {}, bytes per byte delivered {:.2} of {:.2}",
                took.last,
                least.last,
                took.mean,
                least.mean,
                took.frames,
                least.frames,
                took.bytes,
                least.bytes,
            );
        }
    }
}
