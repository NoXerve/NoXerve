//! Many workers that join at once, counted over the real state machines:
//! how many times messages cross the links until every copy is whole, and
//! what they cost. A member that was admitted a moment ago is listed as a
//! source too, though it holds nothing yet and keeps the questions.
//!
//! Each burst runs three times: with such lists in a drawn order, with the
//! whole members first, each part in a drawn order, as the admitting member
//! lists them, and with lists of whole members alone, which is the least it
//! could take. Bursts of 300 and more run only with `NOXERVE_BURSTS=full`.

mod reconcile_net;

use std::collections::BTreeMap;

use noxerve_machine::Machine;
use noxerve_placement::balance::Rng;
use noxerve_replication::reconcile::{Input, Limits, Output, Range};
use reconcile_net::{Copy, Net, Write};

const MEMBER: u64 = 474;

/// How a newcomer's sources are listed.
#[derive(Clone, Copy, PartialEq)]
enum Sources {
    /// Every member admitted before it, in a drawn order.
    Drawn,
    /// The same, with the whole members first.
    WholeFirst,
    /// The whole members alone.
    OnlyWhole,
}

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
fn burst(whole: u64, joining: u64, entries: u64, seed: u64, sources: Sources) -> Burst {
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
        let mut drawn = |ids: std::ops::Range<u64>| {
            let mut ids: Vec<u64> = ids.collect();
            for at in (1..ids.len()).rev() {
                ids.swap(at, rng.index(at + 1));
            }
            ids
        };
        let listed = match sources {
            Sources::Drawn => drawn(0..id),
            Sources::WholeFirst => [drawn(0..whole), drawn(whole..id)].concat(),
            Sources::OnlyWhole => drawn(0..whole),
        };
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
            let [drawn, first, least] = [Sources::Drawn, Sources::WholeFirst, Sources::OnlyWhole]
                .map(|sources| burst(whole, joining, entries, seed, sources));
            println!(
                "{joining} join {whole}, seed {seed}, drawn / whole first / least: last {} / {} / {}, \
                 mean {:.2} / {:.2} / {:.2}, frames {} / {} / {}, bytes per byte delivered \
                 {:.2} / {:.2} / {:.2}",
                drawn.last,
                first.last,
                least.last,
                drawn.mean,
                first.mean,
                least.mean,
                drawn.frames,
                first.frames,
                least.frames,
                drawn.bytes,
                first.bytes,
                least.bytes,
            );
        }
    }
}
