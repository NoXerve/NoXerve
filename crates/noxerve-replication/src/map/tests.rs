//! Tests of the map: tags, premises, deltas, digests and waiting writes.

use super::*;
use proptest::prelude::*;

fn deliver(to: &mut MapReplica, msg: &MapMessage) {
    assert_eq!(to.handle(msg.clone()), None);
}

/// Full anti-entropy between two replicas.
fn sync(a: &mut MapReplica, b: &mut MapReplica) {
    if let Some(repair) = b.handle(a.sync())
        && let Some(back) = a.handle(repair)
    {
        deliver(b, &back);
    }
}

#[test]
fn keys_are_listed_by_prefix_in_pages() {
    let mut a = MapReplica::new(1, 1);
    for k in ["user/3", "user/1", "other", "user/2", "user/4", "usera"] {
        a.put(k.as_bytes().to_vec(), b"v".to_vec());
    }
    a.remove(b"user/2".to_vec());
    let m = a.map();
    let keys = |v: Vec<Vec<u8>>| -> Vec<String> {
        v.into_iter()
            .map(|k| String::from_utf8(k).unwrap())
            .collect()
    };
    let (page, more) = m.keys(b"user/", None, 2);
    assert_eq!(keys(page), ["user/1", "user/3"]);
    assert!(more);
    let (page, more) = m.keys(b"user/", Some(b"user/3"), 2);
    assert_eq!(keys(page), ["user/4"]);
    assert!(!more);
    // A cursor before the prefix starts at the prefix.
    let (page, _) = m.keys(b"user/", Some(b"a"), 10);
    assert_eq!(keys(page), ["user/1", "user/3", "user/4"]);
    let (page, more) = m.keys(b"", None, 10);
    assert_eq!(keys(page), ["other", "user/1", "user/3", "user/4", "usera"]);
    assert!(!more);
}

#[test]
fn last_writer_wins_per_key() {
    let mut a = MapReplica::new(1, 1);
    let mut b = MapReplica::new(2, 1);
    let da = a.put(b"k".to_vec(), b"from a".to_vec());
    let db = b.put(b"k".to_vec(), b"from b".to_vec());
    deliver(&mut a, &db);
    deliver(&mut b, &da);
    // Concurrent writes with equal counters: the larger writer id wins,
    // on both replicas.
    assert_eq!(a.get(b"k"), Some(&b"from b"[..]));
    assert_eq!(a.map(), b.map());
}

#[test]
fn a_write_after_a_merge_wins_whatever_the_counts() {
    let mut a = MapReplica::new(1, 1);
    let mut b = MapReplica::new(2, 1);
    // b wrote far more than a.
    for i in 0..50u8 {
        b.put(vec![i], vec![i]);
    }
    let db = b.put(b"k".to_vec(), b"b".to_vec());
    deliver(&mut a, &db);
    // a has written nothing yet, but it has seen b's write.
    let da = a.put(b"k".to_vec(), b"a".to_vec());
    deliver(&mut b, &da);
    assert_eq!(b.get(b"k"), Some(&b"a"[..]));
}

#[test]
fn a_restarted_writer_never_reuses_a_tag() {
    let mut before = MapReplica::new(1, 1);
    let mut other = MapReplica::new(2, 1);
    let d1 = before.put(b"k".to_vec(), b"first".to_vec());
    // The writer restarts with nothing, and writes again before it
    // hears of its first write: the same counter, another incarnation.
    let mut after = MapReplica::new(1, 2);
    let d2 = after.put(b"k".to_vec(), b"second".to_vec());
    let tag = |d: &MapMessage| match d {
        MapMessage::Delta(d) => d.get(b"k").unwrap().tag,
        _ => unreachable!(),
    };
    assert_eq!(tag(&d1).counter, tag(&d2).counter);
    assert_ne!(tag(&d1), tag(&d2));
    deliver(&mut other, &d2);
    deliver(&mut other, &d1);
    assert_eq!(other.get(b"k"), Some(&b"second"[..]));
}

/// The tag of register value `n` in a run of compare-and-sets.
fn version(n: u64) -> Premise {
    Premise {
        stamp: crate::Stamp {
            epoch: 1,
            sequence: n,
        },
        writer: n % 3 + 1,
        incarnation: 1,
        op: n,
    }
}

fn written(o: Outcome) -> MapMessage {
    match o {
        Outcome::Written(m) => m,
        Outcome::Superseded { premise } => panic!("superseded by {premise:?}"),
    }
}

#[test]
fn a_write_after_a_newer_register_read_wins_though_its_writer_merged_less() {
    let mut a = MapReplica::new(1, 1);
    let mut b = MapReplica::new(2, 1);
    // b writes the news of versions 1 to 5, each after reading it from
    // the register; a hears of none of them.
    let mut news = Vec::new();
    for n in 1..=5u8 {
        news.push(written(b.put_after(
            b"news".to_vec(),
            vec![n],
            version(n.into()),
        )));
    }
    // a reads version 6 and writes its news, with a far smaller counter.
    let mine = written(a.put_after(b"news".to_vec(), vec![6], version(6)));
    assert!(a.counter() < b.counter());
    deliver(&mut b, &mine);
    for d in &news {
        deliver(&mut a, d);
    }
    assert_eq!(a.get(b"news"), Some(&[6][..]));
    assert_eq!(a.map(), b.map());
    assert_eq!(a.map().premise(b"news"), Some(version(6)));
}

#[test]
fn a_write_that_names_no_register_read_loses_to_more_merged_writes() {
    // The same writes without premises: the map orders them by what
    // each writer merged, and the news of version 6 loses. This is why a
    // write fed by a register read names the read's tag.
    let mut a = MapReplica::new(1, 1);
    let mut b = MapReplica::new(2, 1);
    let news: Vec<_> = (1..=5u8)
        .map(|n| b.put(b"news".to_vec(), vec![n]))
        .collect();
    let mine = a.put(b"news".to_vec(), vec![6]);
    deliver(&mut b, &mine);
    for d in &news {
        deliver(&mut a, d);
    }
    assert_eq!(a.get(b"news"), Some(&[5][..]));
    assert_eq!(b.get(b"news"), Some(&[5][..]));
}

#[test]
fn a_write_after_an_older_register_read_is_superseded() {
    let mut a = MapReplica::new(1, 1);
    let mut b = MapReplica::new(2, 1);
    let newer = written(b.put_after(b"news".to_vec(), vec![7], version(7)));
    deliver(&mut a, &newer);
    let before = a.map().clone();
    // a read version 6 before b's write reached it: its write is made
    // from an older register value than the entry it holds.
    assert_eq!(
        a.put_after(b"news".to_vec(), vec![6], version(6)),
        Outcome::Superseded {
            premise: version(7)
        }
    );
    assert_eq!(
        a.remove_after(b"news".to_vec(), version(6)),
        Outcome::Superseded {
            premise: version(7)
        }
    );
    assert_eq!(a.map(), &before);
    // A write from the same register value goes ahead, and wins as a
    // write made after merging does.
    let again = written(a.put_after(b"news".to_vec(), vec![8], version(7)));
    deliver(&mut b, &again);
    assert_eq!(b.get(b"news"), Some(&[8][..]));
    assert_eq!(a.map(), b.map());
}

#[test]
fn a_write_that_names_no_premise_takes_the_premise_held() {
    let mut a = MapReplica::new(1, 1);
    let mut b = MapReplica::new(2, 1);
    let news = written(b.put_after(b"k".to_vec(), vec![1], version(3)));
    deliver(&mut a, &news);
    // a's next write depends on what it merged: it stays above b's.
    let plain = a.remove(b"k".to_vec());
    assert_eq!(a.map().premise(b"k"), Some(version(3)));
    deliver(&mut b, &plain);
    assert_eq!(b.get(b"k"), None);
    assert_eq!(a.map(), b.map());
    // A key never written takes the zero premise.
    a.put(b"fresh".to_vec(), vec![1]);
    assert_eq!(a.map().premise(b"fresh"), Some(Premise::default()));
}

#[test]
fn removal_beats_older_writes_that_arrive_late() {
    let mut a = MapReplica::new(1, 1);
    let mut b = MapReplica::new(2, 1);
    let put = a.put(b"k".to_vec(), b"v".to_vec());
    deliver(&mut b, &put);
    let rm = b.remove(b"k".to_vec());
    deliver(&mut a, &rm);
    // The put is delivered again, late.
    deliver(&mut a, &put);
    assert_eq!(a.get(b"k"), None);
    assert_eq!(a.map().tombstones(), 1);
    assert!(a.map().is_empty());
}

#[test]
fn anti_entropy_repairs_lost_deltas_both_ways() {
    let mut a = MapReplica::new(1, 1);
    let mut b = MapReplica::new(2, 1);
    for i in 0..200u32 {
        // Every delta is lost.
        a.put(format!("a{i}").into_bytes(), vec![1]);
        b.put(format!("b{i}").into_bytes(), vec![2]);
    }
    b.put(b"a7".to_vec(), vec![3]);
    sync(&mut a, &mut b);
    assert_eq!(a.map(), b.map());
    assert_eq!(a.map().len(), 400);
    assert_eq!(a.get(b"a7"), Some(&[3][..]));
    // In sync: a digest gets no answer.
    assert_eq!(b.handle(a.sync()), None);
}

// Property tests. Writers, counters, premises and keys come from small
// ranges so that collisions (same key, same counter, same writer, same
// premise) are frequent.

/// A register tag from a small chain: the zero tag, or one of a few
/// stamps by one of two writers.
fn premise(i: u8) -> Premise {
    if i == 0 {
        return Premise::default();
    }
    Premise {
        stamp: crate::Stamp {
            epoch: 1,
            sequence: u64::from(i / 2),
        },
        writer: u64::from(i % 2) + 1,
        incarnation: 1,
        op: u64::from(i),
    }
}

fn entry() -> impl Strategy<Value = (Vec<u8>, Premise, Entry)> {
    (
        prop::collection::vec(0u8..4, 1..3),
        0u8..5,
        0u64..6,
        1u64..4,
        0u64..3,
        prop::option::of(prop::collection::vec(any::<u8>(), 0..3)),
    )
        .prop_map(|(key, ctx, counter, writer, incarnation, value)| {
            (
                key,
                premise(ctx),
                Entry {
                    tag: Tag {
                        counter,
                        writer,
                        incarnation,
                    },
                    value,
                },
            )
        })
}

fn map() -> impl Strategy<Value = Map> {
    prop::collection::vec(entry(), 0..12).prop_map(|entries| {
        let mut d = Delta::default();
        for (k, c, e) in entries {
            d.insert_with(k, c, e);
        }
        Map::from(d)
    })
}

fn join(a: &Map, b: &Map) -> Map {
    let mut m = a.clone();
    m.merge(&b.to_delta());
    m
}

/// The digest recomputed from scratch.
fn fresh_buckets(m: &Map) -> [u128; BUCKETS] {
    let mut b = [0; BUCKETS];
    for (k, h) in &m.entries {
        b[bucket_of(k)] ^= h.hash(k);
    }
    b
}

/// A write in a property test: the replica, the key, the value (`None`
/// removes) and the premise it names (`None`: it names none).
type Op = (usize, Vec<u8>, Option<u8>, Option<u8>);

fn op() -> impl Strategy<Value = Op> {
    (
        0usize..3,
        prop::collection::vec(0u8..3, 1..2),
        prop::option::of(any::<u8>()),
        prop::option::of(0u8..6),
    )
}

/// Runs `ops` on three replicas, delivering one earlier delta after
/// each write as `deliveries` names it (some twice, the rest lost),
/// then one round of anti-entropy along a chain and back.
fn run(ops: &[Op], deliveries: &[(prop::sample::Index, usize)]) -> Vec<MapReplica> {
    let mut replicas: Vec<_> = (1..=3).map(|w| MapReplica::new(w, 1)).collect();
    let mut sent: Vec<MapMessage> = Vec::new();
    for (i, (at, key, value, ctx)) in ops.iter().enumerate() {
        let r = &mut replicas[*at];
        let msg = match (value, ctx) {
            (Some(v), None) => Some(r.put(key.clone(), vec![*v])),
            (None, None) => Some(r.remove(key.clone())),
            (Some(v), Some(c)) => match r.put_after(key.clone(), vec![*v], premise(*c)) {
                Outcome::Written(m) => Some(m),
                Outcome::Superseded { .. } => None,
            },
            (None, Some(c)) => match r.remove_after(key.clone(), premise(*c)) {
                Outcome::Written(m) => Some(m),
                Outcome::Superseded { .. } => None,
            },
        };
        sent.extend(msg);
        if let Some((idx, to)) = deliveries.get(i)
            && !sent.is_empty()
        {
            replicas[*to].handle(idx.get(&sent).clone());
        }
    }
    let (r0, rest) = replicas.split_at_mut(1);
    let (r1, r2) = rest.split_at_mut(1);
    sync(&mut r0[0], &mut r1[0]);
    sync(&mut r1[0], &mut r2[0]);
    sync(&mut r0[0], &mut r1[0]);
    replicas
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn merge_is_commutative(a in map(), b in map()) {
        prop_assert_eq!(join(&a, &b), join(&b, &a));
    }

    #[test]
    fn merge_is_associative(a in map(), b in map(), c in map()) {
        prop_assert_eq!(join(&join(&a, &b), &c), join(&a, &join(&b, &c)));
    }

    #[test]
    fn merge_is_idempotent(a in map(), b in map()) {
        prop_assert_eq!(join(&a, &a), a.clone());
        let ab = join(&a, &b);
        prop_assert_eq!(join(&ab, &b), ab);
    }

    #[test]
    fn digest_is_kept_up_to_date(a in map(), b in map()) {
        let ab = join(&a, &b);
        prop_assert_eq!(ab.buckets, fresh_buckets(&ab));
    }

    #[test]
    fn delta_since_digest_brings_the_peer_up(a in map(), b in map()) {
        // b receives what a has that differs from b's digest.
        let mut b2 = b.clone();
        b2.merge(&a.delta_since(&b.digest()));
        prop_assert_eq!(b2, join(&a, &b));
    }

    /// Writes that name premises and writes that name none, delivered
    /// in any order, some twice and the rest lost, converge after
    /// anti-entropy.
    #[test]
    fn replicas_converge_under_loss_and_reordering(
        ops in prop::collection::vec(op(), 1..40),
        deliveries in prop::collection::vec((any::<prop::sample::Index>(), 0usize..3), 0..40),
    ) {
        let replicas = run(&ops, &deliveries);
        prop_assert_eq!(replicas[0].map(), replicas[1].map());
        prop_assert_eq!(replicas[1].map(), replicas[2].map());
    }
}
