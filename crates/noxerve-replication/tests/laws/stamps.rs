//! R3 stamp order: stamps, tags, Lamport clocks, map writes over several
//! writers, and the freshest of several replies.

use std::collections::BTreeSet;

use noxerve_placement::WorkerId;
use noxerve_replication::lamport::Clock;
use noxerve_replication::map::{self, MapReplica};
use noxerve_replication::register::{self};
use noxerve_replication::{Replica, freshest};
use proptest::prelude::*;

use super::generators::{any_stamp, premise, stamp};

/// A read reply as the replica that sent it holds it.
pub(super) fn reply() -> impl Strategy<Value = Replica<u8>> {
    (1u64..4, stamp(), prop::option::of(0u8..3)).prop_map(|(owner, stamp, value)| Replica {
        owner: value.map(|_| owner),
        stamp,
        value,
    })
}

#[derive(Clone, Debug)]
enum ClockOp {
    Tick,
    Observe(u64),
}

/// One step of a run of map replicas: replica `at` writes `key`, naming
/// the premise `after` or none, or the delta of an earlier write is
/// delivered to replica `to`, or replica `at` restarts with nothing, at a
/// new incarnation.
#[derive(Clone, Debug)]
enum MapStep {
    Write {
        at: usize,
        key: u8,
        after: Option<u8>,
    },
    Deliver {
        write: prop::sample::Index,
        to: usize,
    },
    Restart {
        at: usize,
    },
}

fn map_steps() -> impl Strategy<Value = Vec<MapStep>> {
    prop::collection::vec(
        prop_oneof![
            3 => (0usize..3, 0u8..2, prop::option::of(0u8..6))
                .prop_map(|(at, key, after)| MapStep::Write { at, key, after }),
            3 => (any::<prop::sample::Index>(), 0usize..3)
                .prop_map(|(write, to)| MapStep::Deliver { write, to }),
            1 => (0usize..3).prop_map(|at| MapStep::Restart { at }),
        ],
        1..40,
    )
}

/// One write of a map run that took effect: its key, the premise it named
/// (if any), the one its replica held for the key and the one it took, its
/// tag, the writes its replica had merged (or made) before it, and those
/// writes with the writes before each of them: its causal past.
struct Write {
    key: u8,
    named: Option<map::Premise>,
    held: Option<map::Premise>,
    premise: map::Premise,
    tag: map::Tag,
    delta: map::MapMessage,
    merged: BTreeSet<usize>,
    past: BTreeSet<usize>,
}

/// One write of a map run that was superseded: the premise it named, the
/// one its replica held for the key, the one the outcome named, and
/// whether the replica's map changed.
pub(super) struct Superseded {
    named: map::Premise,
    held: Option<map::Premise>,
    by: map::Premise,
    changed: bool,
}

/// What a map run did: the writes that took effect, in the order they were
/// made, those that were superseded, and the replicas at the end.
struct MapRun {
    writes: Vec<Write>,
    superseded: Vec<Superseded>,
    replicas: Vec<MapReplica>,
}

/// Runs `steps` over three map replicas of workers 1, 2 and 3.
fn run_map(steps: &[MapStep]) -> MapRun {
    let mut incarnations = [1u64; 3];
    let mut rs: Vec<MapReplica> = (0..3)
        .map(|i| MapReplica::new(i as WorkerId + 1, 1))
        .collect();
    // The writes each replica has made or merged, and those with their
    // causal pasts.
    let mut merged: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); 3];
    let mut seen: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); 3];
    let mut writes: Vec<Write> = Vec::new();
    let mut superseded = Vec::new();
    for step in steps {
        match step {
            MapStep::Write { at, key, after } => {
                let r = &mut rs[*at];
                let before = r.map().clone();
                let value = vec![writes.len() as u8];
                let named = after.map(premise);
                let delta = match named {
                    None => r.put(vec![*key], value),
                    Some(c) => match r.put_after(vec![*key], value, c) {
                        map::Outcome::Written(d) => d,
                        map::Outcome::Superseded { premise: by } => {
                            superseded.push(Superseded {
                                named: c,
                                held: before.premise(&[*key]),
                                by,
                                changed: r.map() != &before,
                            });
                            continue;
                        }
                    },
                };
                let map::MapMessage::Delta(d) = &delta else {
                    unreachable!()
                };
                writes.push(Write {
                    key: *key,
                    named,
                    held: before.premise(&[*key]),
                    premise: d.premise(&[*key]).unwrap(),
                    tag: d.get(&[*key]).unwrap().tag,
                    delta: delta.clone(),
                    merged: merged[*at].clone(),
                    past: seen[*at].clone(),
                });
                merged[*at].insert(writes.len() - 1);
                seen[*at].insert(writes.len() - 1);
            }
            MapStep::Deliver { write, to } if !writes.is_empty() => {
                let i = write.index(writes.len());
                rs[*to].handle(writes[i].delta.clone());
                let past = writes[i].past.clone();
                merged[*to].insert(i);
                seen[*to].insert(i);
                seen[*to].extend(past);
            }
            MapStep::Deliver { .. } => {}
            MapStep::Restart { at } => {
                incarnations[*at] += 1;
                rs[*at] = MapReplica::new(*at as WorkerId + 1, incarnations[*at]);
                merged[*at].clear();
                seen[*at].clear();
            }
        }
    }
    MapRun {
        writes,
        superseded,
        replicas: rs,
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// R3: the stamp order is a strict total order: exactly one of a < b,
    /// a = b, a > b holds, and < is transitive.
    #[test]
    fn stamp_order_is_a_strict_total_order(a in any_stamp(), b in any_stamp(), c in any_stamp()) {
        let relations = [a < b, a == b, a > b];
        prop_assert_eq!(relations.iter().filter(|&&r| r).count(), 1);
        if a < b && b < c {
            prop_assert!(a < c);
        }
    }

    /// R3: the stamp order is consistent with epochs: a stamp of a later
    /// epoch is newer than every stamp of an earlier one, and so is every
    /// tag that carries it.
    #[test]
    fn stamp_order_is_consistent_with_epochs(
        a in any_stamp(),
        b in any_stamp(),
        wa in any::<(u64, u64, u64)>(),
        wb in any::<(u64, u64, u64)>(),
    ) {
        if a.epoch < b.epoch {
            prop_assert!(a < b);
            let tag = |stamp, (writer, incarnation, op)| register::Tag { stamp, writer, incarnation, op };
            let (ta, tb) = (tag(a, wa), tag(b, wb));
            prop_assert!(ta < tb);
        }
    }

    /// R3: register tags are ordered by stamp first; the writer, its
    /// incarnation and its operation break ties only between equal stamps,
    /// and two tags are equal only if all four are.
    #[test]
    fn register_tags_order_by_stamp_then_writer_incarnation_and_op(
        a in any_stamp(),
        b in any_stamp(),
        wa in (0u64..3, 0u64..3, 0u64..3),
        wb in (0u64..3, 0u64..3, 0u64..3),
    ) {
        let tag = |stamp, (writer, incarnation, op)| register::Tag { stamp, writer, incarnation, op };
        let (ta, tb) = (tag(a, wa), tag(b, wb));
        if a != b {
            prop_assert_eq!(ta.cmp(&tb), a.cmp(&b));
        } else {
            prop_assert_eq!(ta.cmp(&tb), wa.cmp(&wb));
        }
        prop_assert_eq!(ta == tb, a == b && wa == wb);
    }

    /// R3: a Lamport clock is monotone: under any sequence of local events
    /// and observed counters, every tick is larger than everything the
    /// clock issued or observed before, and the clock never goes back.
    #[test]
    fn lamport_counters_grow_strictly(ops in prop::collection::vec(
        prop_oneof![
            Just(ClockOp::Tick),
            (0u64..40).prop_map(ClockOp::Observe),
        ],
        1..30,
    )) {
        let mut clock = Clock::new();
        let mut seen: Option<u64> = None;
        for op in ops {
            let before = clock.last();
            match op {
                ClockOp::Tick => {
                    let t = clock.tick();
                    if let Some(s) = seen {
                        prop_assert!(t > s, "{t} after {s}");
                    }
                    seen = Some(t);
                }
                ClockOp::Observe(t) => {
                    clock.observe(t);
                    seen = seen.max(Some(t));
                }
            }
            prop_assert!(clock.last() >= before);
        }
    }

    /// R3: map tags are unique per writer and incarnation: under any run of
    /// writes, deliveries and restarts that forget everything, no two
    /// writes share a tag, and a writer's tags grow within an incarnation.
    #[test]
    fn map_tags_are_unique_per_writer_and_incarnation(steps in map_steps()) {
        let writes = run_map(&steps).writes;
        let tags: BTreeSet<map::Tag> = writes.iter().map(|w| w.tag).collect();
        prop_assert_eq!(tags.len(), writes.len());
        for (i, a) in writes.iter().enumerate() {
            for b in &writes[i + 1..] {
                if (a.tag.writer, a.tag.incarnation) == (b.tag.writer, b.tag.incarnation) {
                    prop_assert!(a.tag.counter < b.tag.counter);
                }
            }
        }
    }

    /// R3: causally later map writes win, after the register order: a
    /// write made after another has a larger tag, so every replica that
    /// merges both keeps the later one, whatever the order of delivery,
    /// unless the earlier one names a larger premise. A write made after
    /// its replica merged (or made) another write of the same key has a
    /// premise at least as large, so it always wins over it.
    #[test]
    fn map_causally_later_writes_win(steps in map_steps()) {
        let writes = run_map(&steps).writes;
        for w in &writes {
            for &p in &w.merged {
                if writes[p].key == w.key {
                    prop_assert!(writes[p].premise <= w.premise);
                }
            }
            for &p in &w.past {
                prop_assert!(writes[p].tag < w.tag, "{:?} after {:?}", w.tag, writes[p].tag);
                if writes[p].key == w.key && writes[p].premise <= w.premise {
                    let mut r = MapReplica::new(9, 1);
                    r.handle(w.delta.clone());
                    r.handle(writes[p].delta.clone());
                    let map::MapMessage::Delta(d) = &w.delta else { unreachable!() };
                    prop_assert_eq!(r.get(&[w.key]), d.get(&[w.key]).unwrap().value.as_deref());
                }
            }
        }
    }

    /// R3: a map write made from a newer register value wins: of two
    /// writes of one key that name premises, every replica that merges both
    /// keeps the one that names the larger premise, whatever each writer
    /// had merged of the map and whatever the order of delivery.
    #[test]
    fn map_writes_from_newer_register_reads_win(steps in map_steps()) {
        let writes = run_map(&steps).writes;
        let value = |w: &Write| {
            let map::MapMessage::Delta(d) = &w.delta else { unreachable!() };
            d.get(&[w.key]).unwrap().value.clone()
        };
        for older in &writes {
            for newer in &writes {
                let (Some(a), Some(b)) = (older.named, newer.named) else { continue };
                if older.key != newer.key || a >= b {
                    continue;
                }
                for order in [[older, newer], [newer, older]] {
                    let mut r = MapReplica::new(9, 1);
                    for w in order {
                        r.handle(w.delta.clone());
                    }
                    prop_assert_eq!(r.get(&[newer.key]).map(<[u8]>::to_vec), value(newer));
                }
            }
        }
    }

    /// R3: a map write is written in order or superseded, never lost in
    /// silence. A write that names a premise is superseded exactly when its
    /// replica holds a larger premise for the key: it changes nothing, and
    /// its outcome names the premise held. Otherwise it takes the premise
    /// it names; a write that names none takes the premise held, or the
    /// zero premise. Once one replica has merged every write, each key holds
    /// the largest premise any of its writes took.
    #[test]
    fn map_writes_are_written_in_order_or_superseded(steps in map_steps()) {
        let run = run_map(&steps);
        for s in &run.superseded {
            prop_assert_eq!(Some(s.by), s.held);
            prop_assert!(s.by > s.named);
            prop_assert!(!s.changed);
        }
        for w in &run.writes {
            match w.named {
                Some(c) => {
                    prop_assert!(w.held.is_none_or(|h| h <= c));
                    prop_assert_eq!(w.premise, c);
                }
                None => prop_assert_eq!(w.premise, w.held.unwrap_or_default()),
            }
        }
        let mut all = MapReplica::new(9, 1);
        for r in &run.replicas {
            all.handle(map::MapMessage::Delta(r.map().to_delta()));
        }
        for w in &run.writes {
            all.handle(w.delta.clone());
        }
        for key in 0..2u8 {
            let largest = run.writes.iter().filter(|w| w.key == key).map(|w| w.premise).max();
            prop_assert_eq!(all.map().premise(&[key]), largest);
        }
    }

    /// R3: `freshest` picks the reply with the largest stamp among those
    /// that hold a value.
    #[test]
    fn freshest_picks_the_largest_stamp(replies in prop::collection::vec(reply(), 0..6)) {
        let best = replies.iter().filter(|r| r.value.is_some()).map(|r| r.stamp).max();
        prop_assert_eq!(freshest(&replies).map(|r| r.stamp), best);
    }

    /// R3: `freshest` is invariant under permutation of the replies: its
    /// tie-break is a fixed key, not the order replies arrived in.
    #[test]
    fn freshest_is_permutation_invariant(
        (replies, shuffled) in prop::collection::vec(reply(), 0..6)
            .prop_flat_map(|v| (Just(v.clone()), Just(v).prop_shuffle())),
    ) {
        prop_assert_eq!(freshest(&replies), freshest(&shuffled));
    }
}
