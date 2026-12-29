//! What each cost of [`super`] promises: how it may grow with the size of
//! the group, or the most that it may be at any size (docs/benchmarks.md).
//!
//! A promise says what the cost should be, not what it is. One that does
//! not hold yet names what has to change: CI expects it to be broken, and
//! fails once it holds, so that the name is taken off.

use serde_json::{Value, json};

use super::forms::{FORMS, JOINS};
use super::lost::Loss;
use super::{CONTESTED, EFFECT_KEPT, IDLE, KEYS_LEARNT, LOSING_SWAP, MAP_WRITE};
use crate::hold::default_voters;

/// What a cost promises.
enum Bound {
    Grows(&'static str),
    /// Bytes that grow so, one item of them the bytes of one of a count of
    /// the same cost, of which one is so many items ([`bytes`]).
    BytesGrow(&'static str, &'static str, f64),
    AtMost(u32),
    /// At most this in groups of at least so many workers.
    AtMostFrom(u32, u64),
    /// At most this in groups of at most so many workers.
    AtMostUpTo(u32, u64),
}
use Bound::{AtMost, AtMostFrom, AtMostUpTo, BytesGrow, Grows};

/// Bytes that grow as `growth`, each item of them the bytes of one of
/// `count`, as the bytes of a call measure its frames. The judge reads one
/// item of the bytes from it (docs/benchmarks.md).
const fn bytes(growth: Bound, count: &'static str) -> Bound {
    scaled(growth, count, 1.0)
}

/// As [`bytes`], with one of `count` `scale` items, as one of `lists per
/// 100 pairs` is a hundredth of a list.
const fn scaled(growth: Bound, count: &'static str, scale: f64) -> Bound {
    match growth {
        Grows(how) => BytesGrow(how, count, scale),
        _ => panic!("only a growth measures items"),
    }
}

const CONSTANT: Bound = Grows("constant");
const LOG: Bound = Grows("log n");
/// Of what begins at three copies and doubles.
const COPIES: Bound = Grows("log (n ÷ 3)");
const LINEAR: Bound = Grows("n");
const SQUARE: Bound = Grows("n²");
const LEAVES: Bound = Grows("log (n ÷ 16)");

const CRASH: &str = Loss::Crash.cost();
const POWER: &str = Loss::Power.cost();
const CUT: &str = Loss::Cut.cost();
const PLAN: &str = Loss::Plan.cost();

/// What has to change before a promise holds.
const LISTS: &str = "workers exchange whole member lists";
const LINKS: &str = "a worker links to every other, and closes no link";
const BUCKETS: &str =
    "a repair of a `map` sends every entry of a bucket that differs, with a digest of all buckets";
/// The most frames a replacement asks once the voters know that the holder
/// is lost, in a group of `n` workers with its default voters ([`AFTER`]).
const fn asked_after(n: usize) -> u32 {
    let v = default_voters(n) as u32;
    3 * v + v / 2
}
/// The most frames that one worker other than the next and the voters
/// asks until the voters know that the holder is lost, in a group of `n`
/// workers with its default voters ([`ONE_OTHER`]).
const fn one_other(n: usize) -> u32 {
    3 * default_voters(n) as u32
}
/// The most frames of the hold until the voters know that the holder is
/// lost, in a group of `n` workers with its default voters ([`UNTIL`]).
const fn until_known(n: usize) -> u32 {
    5 * default_voters(n) as u32
}
/// The direct links a contender back from a cut opens to its voters in a
/// group of `n` workers: one to each voter but itself.
const fn relinks(n: usize) -> u32 {
    default_voters(n) as u32
}
const RELINKS: &str = "back from a cut, a contender links directly to each of its v voters once, so that each sees a path from it; it waits for none of these links: v";
const ONE_OTHER: &str = "a candidate that ranks after the next makes way at most once as the loss reaches the views: it withdraws from the v voters, releases there the epoch they keep for it, and asks them again, 3v frames; one whose rank changes tells it its new rank only if the last back it took ranked after it";
const UNTIL: &str = "until the voters know that the holder is lost, the next worker's pre-vote waits at the v voters; as the loss reaches them one at a time, they answer it, a grant round of it may fail at those not yet told, and it withdraws and asks again: at most 5v frames, the next's announcement apart";
const AFTER: &str = "once the voters know that the holder is lost, each of the v voters answers the next worker's waiting pre-vote, takes its grant and votes, 3v frames, and it withdraws from those that did not vote, at most ⌊v/2⌋: 3v + ⌊v/2⌋, with v = 3 in a group of three and 5 from five workers";
const SYNCS: &str = "each write is a file of its own, synced with its directory";
const ASKED: &str = "a worker that catches up asks each other once, and again only after a link to it closed, as an answerer keeps the view its answer named, so a view that changed after is no reason to ask again";
const ANSWERED: &str = "one answer to each question, and one push more where the answerer was catching up itself, which the asker cannot tell apart from a stall without the first";
const FETCHED: &str = "in a mass join views do not converge while the answers come, so about one answer in each pair names a view the asker fetches, and a fetch takes about log₂(n ÷ 16) + 1 exchanges over a tree that names a range of at most 16 workers whole";
const JOINED: &str = "the workers of a formed group give one digest of each list, which the joiner fetches once if at all; its list differs from the view in a few workers, and reaching them takes an exchange for each level of a tree that names a range of at most 16 workers whole";
const FETCHED_BYTES: &str = "a fetch names the d workers by which the answerer's view and the asker's list differ, and in a mass join, views in flux, d is about 0.44 n (13 at 30 workers, 131 at 300), nearly all of them workers the answerer has not yet heard of, at about 34 bytes each";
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
    ("call, by key", "bytes", bytes(CONSTANT, "frames"), "the same", None),
    ("call, with an effect key", "frames", CONSTANT, "its record has three replicas", None),
    ("call, with an effect key", "bytes", bytes(CONSTANT, "frames"), "the same", None),
    ("call, with an effect key", "chain", AtMost(6), "the call, one round trip to claim its key and one to record its outcome", Some(RECORDS)),
    ("register, read", "frames", CONSTANT, "a key has three replicas", None),
    ("register, read", "bytes", bytes(CONSTANT, "frames"), "the same", None),
    ("register, write", "frames", CONSTANT, "the same", None),
    ("register, write", "bytes", bytes(CONSTANT, "frames"), "the same", None),
    ("register, write", "syncs at one worker", AtMost(1), "one sync makes one batch of writes durable", Some(SYNCS)),
    ("register, compare-and-set", "frames", CONSTANT, "a key has three replicas", None),
    ("register, compare-and-set", "bytes", bytes(CONSTANT, "frames"), "the same", None),
    (LOSING_SWAP, "frames", CONSTANT, "a key has three replicas", None),
    (LOSING_SWAP, "writes", AtMost(3), "only the three promises are stored: a round that ends on a value a write quorum holds tells the replicas so, and stores nothing", None),
    (MAP_WRITE, "rounds", COPIES, "three replicas get it at once; from then on those that have it double", None),
    (MAP_WRITE, "bytes for each byte delivered", AtMost(2), "a repair sends what is missing and little else", Some(BUCKETS)),
    (KEYS_LEARNT, "frames", LINEAR, "every worker asks each of five voters once", None),
    ("hold, acquire", "frames", LINEAR, "five voters, and every worker hears once who holds it", None),
    ("hold, acquire", "syncs at one worker", AtMost(1), "one sync makes one batch of votes durable", Some(SYNCS)),
    ("hold, confirm", "frames", CONSTANT, "only the five voters are asked", None),
    ("hold, handover", "frames", LINEAR, "five voters, and every worker hears once who holds it", None),
    (CRASH, "rounds/known", LOG, "a probe, the wait for others' progress, then gossip", None),
    (CRASH, "asked/frames", CONSTANT, "only the hold's voters are asked", None),
    (CRASH, "asked until known/frames", AtMostUpTo(until_known(3), 4), UNTIL, None),
    (CRASH, "asked until known/frames", AtMostFrom(until_known(5), 5), UNTIL, None),
    (CRASH, "asked after/frames", AtMostUpTo(asked_after(3), 4), AFTER, None),
    (CRASH, "asked after/frames", AtMostFrom(asked_after(5), 5), AFTER, None),
    (CRASH, "asked until known by one other/frames", AtMostUpTo(one_other(3), 4), ONE_OTHER, None),
    (CRASH, "asked until known by one other/frames", AtMostFrom(one_other(5), 5), ONE_OTHER, None),
    (CRASH, "share/out of order", AtMost(0), "every worker computes the same order", None),
    (POWER, "rounds/known", LOG, "a probe, the wait for others' progress, then gossip", None),
    (POWER, "asked/frames", CONSTANT, "only the hold's voters are asked", None),
    (POWER, "asked until known/frames", AtMostUpTo(until_known(3), 4), UNTIL, None),
    (POWER, "asked until known/frames", AtMostFrom(until_known(5), 5), UNTIL, None),
    (POWER, "asked after/frames", AtMostUpTo(asked_after(3), 4), AFTER, None),
    (POWER, "asked after/frames", AtMostFrom(asked_after(5), 5), AFTER, None),
    (POWER, "asked until known by one other/frames", AtMostUpTo(one_other(3), 4), ONE_OTHER, None),
    (POWER, "asked until known by one other/frames", AtMostFrom(one_other(5), 5), ONE_OTHER, None),
    (POWER, "share/out of order", AtMost(0), "every worker computes the same order", None),
    (CUT, "asked until known/frames", AtMostUpTo(until_known(3), 4), UNTIL, None),
    (CUT, "asked until known/frames", AtMostFrom(until_known(5), 5), UNTIL, None),
    (CUT, "links to voters once back", AtMostUpTo(relinks(3), 4), RELINKS, None),
    (CUT, "links to voters once back", AtMostFrom(relinks(5), 5), RELINKS, None),
    (CUT, "rounds/both", AtMostFrom(0, 30), "the holder stops on membership's word that it reaches too few voters, before the voters can give its hold to another; in a group of three it learns it later than the two others convict it. 1,000: not counted", None),
    (PLAN, "asked/frames", CONSTANT, "only the hold's voters are asked", None),
    (PLAN, "share/out of order", AtMost(0), "every worker computes the same order", None),
    ("blob, put of 4 KiB", "frames", CONSTANT, "a blob has three replicas", None),
    ("blob, put of 4 KiB", "frames", AtMost(12), "each of three replicas is pinned, says so, asks once for the item and gets it", Some(ASKS)),
    ("blob, put of 1 MiB", "bytes", bytes(CONSTANT, "frames"), "the same", None),
    (FORMS, "rumors", CONSTANT, "a worker announces its own record when it joins, and again only when what it says changes", Some(VIA)),
    (FORMS, "rounds after whole", LOG, "the last news of a member reaches every worker in about log n rounds", Some(VIA)),
    (FORMS, "catch-up pairs/questions per 100 pairs", CONSTANT, ASKED, None),
    (FORMS, "catch-up pairs/questions per 100 pairs", AtMost(102), ASKED, None),
    (FORMS, "catch-up pairs/answers per 100 pairs", CONSTANT, ANSWERED, None),
    (FORMS, "catch-up pairs/answers per 100 pairs", AtMost(201), ANSWERED, None),
    (FORMS, "catch-up pairs/lists per 100 pairs", LEAVES, FETCHED, None),
    (FORMS, "catch-up pairs/list bytes per pair", scaled(LINEAR, "catch-up pairs/lists per 100 pairs", 0.01), FETCHED_BYTES, None),
    (FORMS, "catch-up/list bytes per worker", bytes(SQUARE, "catch-up/lists per worker"), "a worker that joins with all the others fetches a list once in each of its n pairs, and each names about 0.44 n workers, as views are in flux while the answers come", None),
    (JOINS, "catch-up pairs/questions per 100 pairs", AtMost(100), "the joiner asks each worker once", None),
    (JOINS, "catch-up pairs/answers per 100 pairs", AtMost(100), "every worker of a formed group answers in full, so none pushes", None),
    (JOINS, "lists", LEAVES, JOINED, None),
    (JOINS, "list bytes", bytes(LEAVES, "lists"), JOINED, None),
    (FORMS, "bytes", bytes(Grows("n log n"), "frames"), "every worker learns the record of each other, passed on about log n times; the lists that catch-ups fetch are counted apart", None),
    (EFFECT_KEPT, "frames", CONSTANT, "only the worker that wrote it looks after it", None),
    (IDLE, "frames", AtMost(4), "one probe, one answer, half a digest, and at most one link opening in a round", None),
    (IDLE, "kinds/link.hello/frames", AtMost(1), "links are bounded, so a probe may go to a worker it has no link to: at most one link opens in a round", None),
    (IDLE, "bytes", bytes(LOG, "frames"), "news of members, each passed on about log n times", None),
    (IDLE, "links", LOG, "links to the workers that it has work with", Some(LINKS)),
    (IDLE, "balance/frames", AtMost(2), "no worker has a special part", None),
    (IDLE, "balance/bytes", AtMost(2), "the same", Some(LISTS)),
    (CONTESTED, "frames", CONSTANT, "a worker that waits asks nobody", None),
    (CONTESTED, "bytes", bytes(LOG, "frames"), "as without a hold", None),
    (CONTESTED, "busiest/frames", CONSTANT, "the holder asks five voters", None),
    (CONTESTED, "balance/frames", AtMost(2), "the holder does little more than the others", None),
    (CONTESTED, "balance/bytes", AtMost(2), "the same", Some(LISTS)),
];

/// The promises, as they stand in the file of the runs.
pub(super) fn promises() -> Vec<Value> {
    let promises = PROMISES.iter().map(|(cost, metric, bound, why, known)| {
        let mut promise = json!({"cost": cost, "metric": metric, "why": why});
        match bound {
            Grows(how) => promise["grows"] = json!(how),
            BytesGrow(how, count, scale) => {
                promise["grows"] = json!(how);
                promise["item"] = json!(count);
                if *scale != 1.0 {
                    promise["item scale"] = json!(scale);
                }
            }
            AtMost(most) => promise["at most"] = json!(most),
            AtMostFrom(most, from) => {
                promise["at most"] = json!(most);
                promise["from"] = json!(from);
            }
            AtMostUpTo(most, to) => {
                promise["at most"] = json!(most);
                promise["to"] = json!(to);
            }
        }
        if let Some(known) = known {
            promise["known"] = json!(known);
        }
        promise
    });
    promises.collect()
}
