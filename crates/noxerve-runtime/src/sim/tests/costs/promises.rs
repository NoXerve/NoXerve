//! What each cost of [`super`] promises: how it may grow with the size of
//! the group, or the most that it may be at any size (docs/benchmarks.md).
//!
//! A promise says what the cost should be, not what it is. One that does
//! not hold yet names what has to change: CI expects it to be broken, and
//! fails once it holds, so that the name is taken off.

use serde_json::{Value, json};

use super::forms::FORMS;
use super::lost::Loss;
use super::{CONTESTED, EFFECT_KEPT, IDLE, KEYS_LEARNT, LOSING_SWAP, MAP_WRITE};

/// What a cost promises.
enum Bound {
    Grows(&'static str),
    AtMost(u32),
}
use Bound::{AtMost, Grows};

const CONSTANT: Bound = Grows("constant");
const LOG: Bound = Grows("log n");
/// Of what begins at three copies and doubles.
const COPIES: Bound = Grows("log (n ÷ 3)");
const LINEAR: Bound = Grows("n");
/// Of news that gossip spreads.
const GOSSIP: Bound = Grows("log n, in steps");

const CRASH: &str = Loss::Crash.cost();
const POWER: &str = Loss::Power.cost();
const PLAN: &str = Loss::Plan.cost();

/// What has to change before a promise holds.
const ANNOUNCED: &str = "the holder tells every worker of each confirm itself";
const LISTS: &str = "workers exchange whole member lists";
const LINKS: &str = "a worker links to every other, and closes no link";
const BUCKETS: &str =
    "a repair of a `map` sends every entry of a bucket that differs, with a digest of all buckets";
const WAITING: &str = "a worker that waits for a hold asks the voters again and again, also while nothing has changed";
const ORDER: &str = "once a holder is lost, the voters grant the hold to the waiting worker that asks first, not to the next in order";
const SYNCS: &str = "each write is a file of its own, synced with its directory";
const VIA: &str = "a worker announces a new record of itself each time a new link ranks above one of the workers that it lists as links to it";
const ASKS: &str = "a replica asks the other replicas for a blob's items as well as the writer, and each that has none yet answers that it misses them";
const RECORDS: &str =
    "each change of an effect record reads its slot first, then writes it with a compare-and-set";

type Promise = (
    &'static str,
    &'static str,
    Bound,
    &'static str,
    Option<&'static str>,
);

#[rustfmt::skip]
const PROMISES: &[Promise] = &[
    ("call, by key", "frames", CONSTANT, "one request and one reply", None),
    ("call, by key", "bytes", CONSTANT, "the same", None),
    ("call, with an effect key", "frames", CONSTANT, "its record has three replicas", None),
    ("call, with an effect key", "bytes", CONSTANT, "the same", None),
    ("call, with an effect key", "chain", AtMost(6), "the call, one round trip to claim its key and one to record its outcome", Some(RECORDS)),
    ("register, read", "frames", CONSTANT, "a key has three replicas", None),
    ("register, read", "bytes", CONSTANT, "the same", None),
    ("register, write", "frames", CONSTANT, "the same", None),
    ("register, write", "bytes", CONSTANT, "the same", None),
    ("register, write", "syncs at one worker", AtMost(1), "one sync makes one batch of writes durable", Some(SYNCS)),
    ("register, compare-and-set", "frames", CONSTANT, "a key has three replicas", None),
    ("register, compare-and-set", "bytes", CONSTANT, "the same", None),
    (LOSING_SWAP, "frames", CONSTANT, "a key has three replicas", None),
    (LOSING_SWAP, "writes", AtMost(3), "only the three promises are stored: a round that ends on a value a write quorum holds tells the replicas so, and stores nothing", None),
    (MAP_WRITE, "rounds", COPIES, "three replicas get it at once; from then on those that have it double", None),
    (MAP_WRITE, "bytes for each byte delivered", AtMost(2), "a repair sends what is missing and little else", Some(BUCKETS)),
    (KEYS_LEARNT, "frames", LINEAR, "every worker asks each of five voters once", None),
    ("hold, acquire", "frames", LINEAR, "five voters, and every worker hears once who holds it", None),
    ("hold, acquire", "syncs at one worker", AtMost(1), "one sync makes one batch of votes durable", Some(SYNCS)),
    ("hold, confirm", "frames", CONSTANT, "only the five voters are asked", Some(ANNOUNCED)),
    ("hold, handover", "frames", LINEAR, "five voters, and every worker hears once who holds it", None),
    (CRASH, "rounds/known", GOSSIP, "a probe, the wait for others' progress, then gossip", None),
    (CRASH, "asked/frames", CONSTANT, "only the hold's voters are asked", Some(WAITING)),
    // Known: the hold may pass through several holders while the waiting
    // workers ask again and again, so a single run asks 10 to 88 frames at
    // 30 or 300 workers, and whether the counted run keeps the promise turns
    // on the draws of its seed (docs/benchmarks.md, "Replacing a lost
    // holder"). Known until a successor waits for a handover in flight and
    // contention ends by events; then hold it again.
    (CRASH, "asked after/frames", CONSTANT, "the same", Some(WAITING)),
    // Known: with each part of the count in a world of its own, seeds 2 and
    // 3 at 300 workers grant out of order after a crash and hand the hold on
    // (1,490 and 894 announcements), as seeds 1, 3, 4 and 5 do at 30.
    (CRASH, "share/out of order", AtMost(0), "every worker computes the same order", Some(ORDER)),
    (POWER, "rounds/known", GOSSIP, "a probe, the wait for others' progress, then gossip", None),
    (POWER, "asked/frames", CONSTANT, "only the hold's voters are asked", Some(WAITING)),
    // The same count after a power loss holds on these draws; when they
    // break it, it is a known excess again, as the one above.
    (POWER, "asked after/frames", CONSTANT, "the same", None),
    (POWER, "share/out of order", AtMost(0), "every worker computes the same order", Some(ORDER)),
    (PLAN, "asked/frames", CONSTANT, "only the hold's voters are asked", Some(WAITING)),
    (PLAN, "share/out of order", AtMost(0), "every worker computes the same order", None),
    ("blob, put of 4 KiB", "frames", CONSTANT, "a blob has three replicas", None),
    ("blob, put of 4 KiB", "frames", AtMost(12), "each of three replicas is pinned, says so, asks once for the item and gets it", Some(ASKS)),
    ("blob, put of 1 MiB", "bytes", CONSTANT, "the same", None),
    (FORMS, "rumors", CONSTANT, "a worker announces its own record when it joins, and again only when what it says changes", Some(VIA)),
    (FORMS, "rounds after whole", GOSSIP, "the last news of a member reaches every worker in about log n rounds", Some(VIA)),
    (FORMS, "bytes", Grows("n log n"), "every worker learns the record of each other, passed on about log n times", Some(VIA)),
    (EFFECT_KEPT, "frames", CONSTANT, "only the worker that wrote it looks after it", None),
    (IDLE, "frames", CONSTANT, "one probe, one answer and half a digest in a round", None),
    (IDLE, "bytes", LOG, "news of members, each passed on about log n times", Some(LISTS)),
    (IDLE, "links", LOG, "links to the workers that it has work with", Some(LINKS)),
    (IDLE, "balance/frames", AtMost(2), "no worker has a special part", None),
    (IDLE, "balance/bytes", AtMost(2), "the same", Some(LISTS)),
    (CONTESTED, "frames", CONSTANT, "a worker that waits asks nobody", None),
    (CONTESTED, "bytes", LOG, "as without a hold", Some(LISTS)),
    (CONTESTED, "busiest/frames", CONSTANT, "the holder asks five voters", Some(ANNOUNCED)),
    (CONTESTED, "balance/frames", AtMost(2), "the holder does little more than the others", Some(ANNOUNCED)),
    (CONTESTED, "balance/bytes", AtMost(2), "the same", Some(ANNOUNCED)),
];

/// The promises, as they stand in the file of the runs.
pub(super) fn promises() -> Vec<Value> {
    let promises = PROMISES.iter().map(|(cost, metric, bound, why, known)| {
        let mut promise = json!({"cost": cost, "metric": metric, "why": why});
        match bound {
            Grows(how) => promise["grows"] = json!(how),
            AtMost(most) => promise["at most"] = json!(most),
        }
        if let Some(known) = known {
            promise["known"] = json!(known);
        }
        promise
    });
    promises.collect()
}
