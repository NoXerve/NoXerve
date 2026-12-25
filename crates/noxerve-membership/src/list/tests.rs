//! Tests of the member list as a content: an entry is an element of a
//! chain, its hash tells all entries apart, and its weight is close to what
//! it takes on the wire.

use noxerve_replication::reconcile::{Content, Encoded, Item, Range};
use proptest::prelude::*;

use noxerve_replication::starts_after;

use super::{Entry, Record, State};
use crate::start_of;
use crate::wire::{Meta, START_KEY, Status, Update};

fn update() -> impl Strategy<Value = Update> {
    let status = prop::sample::select(vec![
        Status::Alive,
        Status::Suspect,
        Status::Dead,
        Status::Left,
    ]);
    let meta = prop::collection::btree_map("start|[ab]{0,2}", "[0-9]?|[ab]{0,2}", 0..3);
    (0u64..4, 0u64..3, status, "[ab]{0,2}", meta).prop_map(
        |(id, incarnation, status, addr, meta)| Update {
            id,
            incarnation,
            status,
            addr,
            meta,
            accuser: None,
        },
    )
}

fn joined(a: &Entry, b: &Entry) -> Entry {
    let mut a = a.clone();
    a.join(b);
    a
}

proptest! {
    #[test]
    fn entries_are_a_chain(a in update(), b in update(), c in update()) {
        let (a, b, c) = (Entry::new(&a), Entry::new(&b), Entry::new(&c));
        prop_assert_eq!(joined(&a, &b), joined(&b, &a));
        prop_assert_eq!(joined(&a, &joined(&b, &c)), joined(&joined(&a, &b), &c));
        prop_assert_eq!(joined(&a, &a), a.clone());
        let ab = joined(&a, &b);
        prop_assert!(ab == a || ab == b);
        prop_assert_eq!(a.clone().join(&b), ab != a);
    }

    /// The list never decides otherwise than the view does, but for a
    /// suspicion, which is alive there, and for two records of which one
    /// names a start and the other none, which the view orders by their
    /// incarnations and the list as if the other named start 0.
    #[test]
    fn the_chain_is_the_precedence_of_updates(a in update(), b in update()) {
        prop_assume!(a.status != Status::Suspect && b.status != Status::Suspect);
        let wins = match (start_of(&a.meta), start_of(&b.meta)) {
            (Some(x), Some(y)) if x != y => starts_after(y, x),
            (Some(_), Some(_)) | (None, None) => {
                (b.incarnation, b.status.rank()) > (a.incarnation, a.status.rank())
            }
            _ => false,
        };
        if wins {
            prop_assert_eq!(joined(&Entry::new(&a), &Entry::new(&b)), Entry::new(&b));
        }
    }

    #[test]
    fn a_hash_tells_entries_apart(a in update(), b in update()) {
        let (x, y) = (Entry::new(&a), Entry::new(&b));
        let same = a.id == b.id && x == y;
        prop_assert_eq!(x.hash128(&a.id) == y.hash128(&b.id), same);
    }

    #[test]
    fn an_update_comes_back(a in update()) {
        let status = match a.status {
            Status::Suspect => Status::Alive,
            s => s,
        };
        prop_assert_eq!(Entry::new(&a).update(a.id), Update { status, ..a });
    }

    #[test]
    fn an_entry_comes_back_from_a_frame(a in update()) {
        let entry = Entry::new(&a);
        let read = Entry::read_entry(entry.entry(&a.id));
        prop_assert_eq!(read, Some((a.id, entry.clone())));
        let record = Record {
            id: a.id,
            addr: a.addr.clone(),
            meta: a.meta.clone(),
            status: a.status,
            incarnation: a.incarnation,
        };
        let suspected = Entry::read_entry(record);
        prop_assert_eq!(suspected.is_none(), a.status == Status::Suspect);
    }

    /// Two lists that hold the same members have one digest, whatever dead
    /// or left members each still knows.
    #[test]
    fn a_digest_counts_members_alone(all in prop::collection::vec(update(), 0..12)) {
        let (mut some, mut every) = (Content::new(), Content::new());
        let mut last = std::collections::BTreeMap::new();
        for u in &all {
            every.join(&u.id, &Entry::new(u));
            let entry = last.entry(u.id).or_insert_with(|| Entry::new(u));
            entry.join(&Entry::new(u));
        }
        for (id, entry) in last {
            if entry.state() == State::Alive {
                some.join(&id, &entry);
            }
        }
        prop_assert_eq!(some.digest(&Range::all()), every.digest(&Range::all()));
    }
}

/// The weight is near the size of the update on the wire: what a message
/// may hold follows from it.
#[test]
fn a_weight_is_about_the_encoded_size() {
    for fields in [0, 1, 4, 12] {
        let meta = (0..fields).map(|i| (format!("key-{i}"), "v".repeat(5 * i)));
        let u = Update {
            id: u64::MAX,
            incarnation: 70_000,
            status: Status::Alive,
            addr: "/ip4/192.168.100.200/udp/45678/quic-v1".into(),
            meta: meta.collect(),
            accuser: None,
        };
        let mut bytes = Vec::new();
        ciborium::into_writer(&Entry::new(&u).entry(&u.id), &mut bytes).expect("it encodes");
        let (weight, size) = (Entry::new(&u).weight(&u.id), bytes.len() as u64);
        assert!(weight >= size && weight <= size + 40, "{weight} for {size}");
    }
}

proptest! {
    /// Ranks order entries exactly as join does: of two entries, the one of
    /// the larger rank wins, and equal entries have equal ranks. Two
    /// different entries have one rank only if their fingerprints collide,
    /// which no generated pair does; the exchange then sends them whole. A
    /// guard of the order: what is sent when two ranks tie is tested in the
    /// replication crate's `reconcile_ranks.rs`.
    #[test]
    fn ranks_order_entries_as_join_does(a in update(), b in update()) {
        let (x, y) = (Entry::new(&a), Entry::new(&b));
        let (rx, ry) = (x.rank().expect("a rank"), y.rank().expect("a rank"));
        prop_assert_eq!(rx.cmp(&ry), x.cmp(&y));
        prop_assert_eq!(joined(&x, &y).rank(), Some(rx.max(ry)));
        prop_assert_eq!(rx == ry, x == y);
    }

    /// A tombstone wins over the entry it was, and over an entry of an
    /// earlier start or of an older incarnation of its start, and loses to
    /// one of a later start or of a newer incarnation of its start.
    #[test]
    fn a_tombstone_wins_over_what_it_forgets(a in update(), b in update()) {
        let x = Entry::new(&a);
        let Some(tombstone) = x.forgotten() else {
            prop_assert_eq!(x.state(), State::Alive);
            return Ok(());
        };
        prop_assert!(tombstone >= x);
        prop_assert!(tombstone.is_forgotten());
        let told = tombstone.update(a.id);
        prop_assert_eq!(told.meta.get(START_KEY), a.meta.get(START_KEY));
        let y = Entry::new(&b);
        let key = |e: &Entry| (e.start(), e.incarnation());
        if key(&y) < key(&x) {
            prop_assert_eq!(joined(&tombstone, &y), tombstone.clone());
        }
        if key(&y) > key(&x) {
            prop_assert_eq!(joined(&tombstone, &y), y);
        }
    }
}

/// Of two entries of a member that name different starts, the one of the
/// later start wins, whatever their incarnations, as in the view: a death
/// of an earlier start at a higher incarnation, or its tombstone, ends no
/// later start, and a later start's tombstone ends every earlier one. So a
/// member that restarts is alive in every list as soon as its record of the
/// new start arrives, and no list that is later wired to the view makes it
/// suspected there.
#[test]
fn an_entry_of_a_later_start_wins_whatever_its_incarnation() {
    let record = |incarnation, status, start: &str| {
        Entry::new(&Update {
            id: 2,
            incarnation,
            status,
            addr: format!("test://2/{start}"),
            meta: Meta::from([(START_KEY.to_string(), start.to_string())]),
            accuser: None,
        })
    };
    let next = record(0, Status::Alive, "20");
    let old_death = record(9, Status::Dead, "10");
    let old_tombstone = old_death.forgotten().expect("a tombstone");
    assert_eq!(joined(&next, &old_death), next);
    assert_eq!(joined(&old_tombstone, &next), next);
    let next_tombstone = record(0, Status::Dead, "20")
        .forgotten()
        .expect("a tombstone");
    let old_alive = record(9, Status::Alive, "10");
    assert_eq!(joined(&old_alive, &next_tombstone), next_tombstone);
    assert!(next.rank() > old_death.rank() && next_tombstone.rank() > old_alive.rank());
}

/// A larger rank is a larger entry, also of incarnations the rank does not
/// tell apart: of an incarnation of 2³² - 1 or more, entries of one start
/// have one rank, and are sent whole.
#[test]
fn a_larger_rank_is_a_larger_entry_at_any_incarnation() {
    let most = u64::from(u32::MAX);
    let states = [Status::Alive, Status::Dead, Status::Left];
    let all: Vec<Entry> = (most - 2..most + 2)
        .flat_map(|incarnation| {
            states.iter().map(move |&status| {
                Entry::new(&Update {
                    id: 2,
                    incarnation,
                    status,
                    addr: format!("test://{incarnation}"),
                    meta: Meta::from([(START_KEY.to_string(), "1".to_string())]),
                    accuser: None,
                })
            })
        })
        .collect();
    for x in &all {
        for y in &all {
            if x.rank() < y.rank() {
                assert!(x < y, "{x:?} ranks below {y:?}");
            }
            if x.incarnation() < most || y.incarnation() < most {
                assert_eq!(x.rank() == y.rank(), x == y);
            }
        }
    }
}

/// A tombstone keeps the start of the record it was, and nothing else of
/// its strings: the death it tells of is on that start.
#[test]
fn a_tombstone_keeps_the_start_it_ends() {
    let meta = Meta::from([
        (START_KEY.to_string(), "20".to_string()),
        ("service".to_string(), "s".to_string()),
    ]);
    let dead = Update {
        id: 2,
        incarnation: 3,
        status: Status::Dead,
        addr: "test://2".into(),
        meta,
        accuser: None,
    };
    let tombstone = Entry::new(&dead).forgotten().expect("a tombstone");
    assert!(tombstone.is_forgotten());
    let told = tombstone.update(2);
    assert_eq!((told.addr.as_str(), told.incarnation), ("", 3));
    assert_eq!(crate::start_of(&told.meta), Some(20));
    assert_eq!(told.meta.len(), 1);
}

/// A record has one encoding, the deterministic one of RFC 8949: the keys
/// of each map in the order of their encodings, shorter keys first, the
/// metadata's as well.
#[test]
fn a_record_is_written_in_the_deterministic_order() {
    use ciborium::Value;
    let keys = |v: &Value| -> Vec<String> {
        let Value::Map(pairs) = v else {
            panic!("a map: {v:?}")
        };
        let text = |k: &Value| k.as_text().expect("a text key").to_string();
        pairs.iter().map(|(k, _)| text(k)).collect()
    };
    let meta = [("site", "x"), ("bb", "y"), ("a", "z"), ("ab", "w")];
    let u = Update {
        id: 7,
        incarnation: 3,
        status: Status::Alive,
        addr: "test://7".into(),
        meta: meta
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
        accuser: None,
    };
    let mut bytes = Vec::new();
    ciborium::into_writer(&Entry::new(&u).entry(&7), &mut bytes).expect("it encodes");
    let value: Value = ciborium::from_reader(bytes.as_slice()).expect("it decodes");
    assert_eq!(
        keys(&value),
        ["id", "addr", "meta", "status", "incarnation"]
    );
    let Value::Map(fields) = &value else {
        unreachable!()
    };
    assert_eq!(keys(&fields[2].1), ["a", "ab", "bb", "site"]);
}
