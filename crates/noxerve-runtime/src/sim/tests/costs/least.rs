//! The least that an operation of [`super`] can cost, where its laws or its
//! design give a least: the frames of everybody and the longest chain of
//! messages, for the mean caller (docs/benchmarks.md).
//!
//! A caller that is a replica or a voter itself asks itself without a
//! frame, so a small group needs fewer.

use serde_json::{Value, json};

use super::{LOSING_SWAP, MAP_WRITE};

/// The replicas of a key, and the voters of a hold.
const REPLICAS: f64 = 3.0;
const VOTERS: f64 = 5.0;

/// The least frames and the shortest chain of `cost` among `members`.
pub(super) fn least(cost: &str, members: u64) -> Option<Value> {
    let n = members as f64;
    // How likely the caller is a replica, or a voter.
    let is_replica = REPLICAS.min(n) / n;
    let others = REPLICAS.min(n) - is_replica;
    let voters = VOTERS.min(n) * (1.0 - 1.0 / n);
    // A round trip to a majority of three replicas: two, or one and the
    // caller itself.
    let majority = 2.0 * (2.0 - is_replica);
    let (frames, chain) = match cost {
        // A request and its reply.
        "call, any worker" | "call, by key" => (2.0, Some(2)),
        // The call, and a majority each for its claim, before it runs, and
        // for its outcome.
        "call, with an effect key" => (2.0 + 2.0 * majority, Some(6)),
        "register, read" => (majority, Some(2)),
        // Promises tell the value found, and the other replicas are told
        // that the round is over.
        LOSING_SWAP => (majority + others, Some(2)),
        // One round trip learns the newest tag, the other stores.
        "register, write" | "register, first write of a key" | "register, compare-and-set" => {
            (2.0 * majority, Some(4))
        }
        // One copy for each other worker; the caller waits for none.
        MAP_WRITE => (n - 1.0, None),
        // Each voter is asked whether it would grant, then to grant.
        "hold, acquire" => (4.0 * voters, Some(4)),
        "hold, confirm" => (2.0 * voters, Some(2)),
        // Each voter is asked once, and the next holder is told.
        "hold, handover" => (2.0 * voters + 1.0, Some(2)),
        // One copy for each other replica, in pieces of at most 64 KiB.
        "blob, put of 4 KiB" => (others, None),
        "blob, put of 1 MiB" => (16.0 * others, None),
        _ => return None,
    };
    let mut least = json!({"frames": frames});
    if let Some(chain) = chain {
        least["chain"] = json!(chain);
    }
    Some(least)
}
