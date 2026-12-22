//! Tests of how a pull ends: which answers count for which request, what
//! a `Missing` names, and when an item is unavailable.

use super::*;

#[test]
fn replicas_that_name_each_other_end_once_every_source_answered() {
    // The writer pins a blob on two replicas and is gone before either
    // holds a chunk. Each replica's `missing` names the other and the
    // writer: every source is asked once for each item, and the store
    // reports each item unavailable once each source failed it. The
    // writer fails as soon as its back-off lets it be asked.
    let d = data(3 * SMALL as usize, 9);
    let m = store(1).put(&d, SMALL, b"w", &[]).unwrap();
    let pin = BlobMessage::Pin {
        blob: m.id(),
        manifest: Some(m.clone()),
        holder: b"w".to_vec(),
        number: PinNumber::default(),
        sources: vec![1, 2, 3],
    };
    let mut stores: BTreeMap<_, _> = [(2, store(2)), (3, store(3))].into();
    let outs: Vec<_> = (stores.iter_mut())
        .map(|(&at, s)| (at, s.handle(1, pin.clone())))
        .collect();
    let mut seen: Vec<_> = (outs.into_iter())
        .flat_map(|(at, out)| pump_lost(&mut stores, at, out))
        .collect();
    let unavailable = |at: WorkerId, seen: &[(WorkerId, BlobEvent)]| -> BTreeSet<Hash> {
        (seen.iter())
            .filter_map(|(w, e)| match e {
                BlobEvent::Unavailable(h) if *w == at => Some(*h),
                _ => None,
            })
            .collect()
    };
    let all: BTreeSet<Hash> = m.chunks().iter().copied().collect();
    for at in [2, 3] {
        for _ in 0..config().max_backoff_ticks {
            if unavailable(at, &seen) == all {
                break;
            }
            let out = stores.get_mut(&at).unwrap().tick();
            seen.extend(pump_lost(&mut stores, at, out));
        }
        assert_eq!(unavailable(at, &seen), all, "{seen:?}");
        let s = &stores[&at];
        let others = BTreeSet::from([1, 5 - at]);
        for h in m.chunks() {
            assert!(s.wants.get(h).is_none_or(|w| w.tried.is_subset(&others)));
        }
    }
    let s = stores.get_mut(&2).unwrap();
    // Replica 3 is not asked again until the rechecks: it lacks them.
    let out = s.tick();
    assert!(sends(&out).iter().all(|(to, _)| *to != 3), "{out:?}");
    // A new read asks each source once more, and ends the same way.
    let h = m.chunks()[0];
    s.renew(&h);
    let mut again = Vec::new();
    for _ in 0..config().max_backoff_ticks {
        let out = stores.get_mut(&2).unwrap().tick();
        again.extend(pump_lost(&mut stores, 2, out));
        if unavailable(2, &again).contains(&h) {
            break;
        }
    }
    assert!(unavailable(2, &again).contains(&h), "{again:?}");
}

#[test]
fn missing_names_the_answerers_sources_and_pinners() {
    // A reader asks a replica that does not hold the chunk yet: the
    // replica names the writer, which pinned it there, and the reader gets
    // the chunk from the writer.
    let d = data(SMALL as usize, 10);
    let mut a = store(1);
    let m = a.put(&d, SMALL, b"w", &[]).unwrap();
    let mut b = store(2);
    let pin = BlobMessage::Pin {
        blob: m.id(),
        manifest: Some(m.clone()),
        holder: b"w".to_vec(),
        number: PinNumber::default(),
        sources: vec![2, 3],
    };
    b.handle(1, pin);
    let h = m.chunks()[0];
    assert_eq!(b.named(&h, |_| true), vec![1, 3]);
    assert_eq!(b.named(&h, |w| w != 1), vec![3]);
    let mut stores: BTreeMap<_, _> = [(1, a), (2, b), (4, store(4))].into();
    let r = stores.get_mut(&4).unwrap();
    r.pin(m.id(), Some(m.clone()), b"read", &[2]).unwrap();
    let out = stores.get_mut(&4).unwrap().tick();
    let seen = pump_lost(&mut stores, 4, out);
    assert!(seen.contains(&(4, BlobEvent::Complete(m.id()))), "{seen:?}");
    assert_eq!(stores[&4].read(m.id()).unwrap(), d);
}

#[test]
fn a_missing_answer_names_at_most_the_bound() {
    let d = data(SMALL as usize, 11);
    let mut b = store(2);
    let m = store(1).put(&d, SMALL, b"w", &[]).unwrap();
    let many: Vec<WorkerId> = (10..100).collect();
    b.pin(m.id(), Some(m.clone()), b"h", &many).unwrap();
    b.scan();
    let get = BlobMessage::Get {
        hash: m.chunks()[0],
        request: 1,
    };
    let out = b.handle(5, get);
    let Some((5, BlobMessage::Missing { sources, .. })) = sends(&out).into_iter().next() else {
        panic!("{out:?}");
    };
    assert_eq!(sources.len(), MISSING_SOURCES);
}

#[test]
fn a_request_whose_link_closed_is_asked_again_without_a_failure() {
    let d = data(SMALL as usize, 12);
    let mut a = store(1);
    let m = a.put(&d, SMALL, b"w", &[]).unwrap();
    let h = m.chunks()[0];
    let mut b = store(2);
    b.pin(m.id(), Some(m.clone()), b"r", &[1]).unwrap();
    assert_eq!(gets(&b.tick()), vec![(1, h)]);
    // Its only source may still be reached over another link.
    let out = b.resend(1);
    assert_eq!(gets(&out), vec![(1, h)]);
    assert!(events(&out).is_empty(), "{out:?}");
    assert_eq!(b.sources[&1].failures, 0);
    let mut stores = BTreeMap::from([(1, a), (2, b)]);
    pump(&mut stores, 2, out);
    assert_eq!(stores[&2].read(m.id()), Some(d));
}

/// A source serves requests in parallel, so its answers can come out of
/// order: one it overtook is asked of another source, and when that one
/// lacks the item, of the first again, not reported unavailable.
#[test]
fn an_overtaken_source_is_asked_again_once_the_others_lack_the_item() {
    let d = data(8 * SMALL as usize, 4);
    let mut a = store(1);
    let m = a.put(&d, SMALL, b"w", &[]).unwrap();
    let mut b = BlobStore::new(
        2,
        BlobConfig {
            per_source: 8,
            window: 8,
            ..config()
        },
        MemoryStorage::new(),
    );
    b.pin(m.id(), Some(m.clone()), b"r", &[1]).unwrap();
    let asked: Vec<Hash> = sends(&b.tick())
        .into_iter()
        .filter_map(|(_, msg)| match msg {
            BlobMessage::Get { hash, .. } => Some(hash),
            _ => None,
        })
        .collect();
    assert_eq!(asked.len(), 8);
    // Worker 3, which has nothing yet, becomes a source too.
    b.add_sources(m.id(), &[3]);
    let item = |b: &BlobStore<MemoryStorage>, h: &Hash| BlobMessage::Item {
        hash: *h,
        request: out_for(b, h),
        bytes: a.storage().get(h).unwrap(),
    };
    let mut out = Vec::new();
    for h in &asked[1..4] {
        let answer = item(&b, h);
        out.extend(b.handle(1, answer));
    }
    // Overtaken: asked of 3, which has not asked for it before.
    assert!(gets(&out).contains(&(3, asked[0])), "{out:?}");
    let out = b.handle(3, missing(asked[0], out_for(&b, &asked[0])));
    assert!(events(&out).is_empty(), "{out:?}");
    assert!(gets(&out).contains(&(1, asked[0])), "{out:?}");
    for h in asked[..1].iter().chain(&asked[4..]) {
        let answer = item(&b, h);
        let out = b.handle(1, answer);
        assert!(
            events(&out)
                .iter()
                .all(|e| !matches!(e, BlobEvent::Unavailable(_)))
        );
    }
    assert_eq!(b.read(m.id()), Some(d));
}

/// A copy of a `missing` answer that arrives after the item was reported
/// unavailable answers no request: the pinned blob still asks for the item
/// again once the recheck allows.
#[test]
fn a_copy_of_an_answer_spends_no_source() {
    let d = data(SMALL as usize, 13);
    let mut a = store(1);
    let m = a.put(&d, SMALL, b"w", &[]).unwrap();
    let h = m.chunks()[0];
    let mut b = store(2);
    b.pin(m.id(), Some(m.clone()), b"r", &[1]).unwrap();
    assert_eq!(gets(&b.tick()), vec![(1, h)]);
    let answer = missing(h, out_for(&b, &h));
    let out = b.handle(1, answer.clone());
    assert_eq!(events(&out), vec![BlobEvent::Unavailable(h)]);
    // The network delivers the answer twice.
    let out = b.handle(1, answer);
    assert!(out.is_empty(), "{out:?}");
    let asked = (0..=config().recheck_ticks).any(|_| {
        let out = b.tick();
        gets(&out).contains(&(1, h))
    });
    assert!(asked, "the item was never asked for again");
}

/// A source that lacked an item before a read began to wait for it is
/// asked again for that read: the read ends unavailable only once each
/// source failed the item since it began to wait.
#[test]
fn a_wait_counts_only_the_answers_given_since_it_began() {
    let d = data(SMALL as usize, 14);
    let m = store(1).put(&d, SMALL, b"w", &[]).unwrap();
    let h = m.chunks()[0];
    let mut b = store(2);
    b.pin(m.id(), Some(m.clone()), b"r", &[1, 3]).unwrap();
    let first = sends(&b.tick());
    let [(one, BlobMessage::Get { hash: asked, .. })] = first[..] else {
        panic!("{first:?}");
    };
    assert_eq!(asked, h);
    let other = 4 - one;
    let out = b.handle(one, missing(h, out_for(&b, &h)));
    assert_eq!(gets(&out), vec![(other, h)]);
    let wait = b.failures();
    b.renew(&h);
    // Each source failed it now, but not each since the wait began: the
    // report, if any, does not end it.
    let out = b.handle(other, missing(h, out_for(&b, &h)));
    assert!(b.reported(&h) <= wait, "{out:?}");
    assert_eq!(gets(&out), vec![(one, h)]);
    let out = b.handle(one, missing(h, out_for(&b, &h)));
    assert_eq!(events(&out), vec![BlobEvent::Unavailable(h)]);
    assert!(b.reported(&h) > wait);
}

/// A source a request could not be sent to is spent for that item only:
/// an item it was not asked for waits for it until its back-off ends,
/// and is reported unavailable only once it failed that item too.
#[test]
fn a_source_that_backs_off_is_waited_for() {
    let d = data(2 * SMALL as usize, 15);
    let m = store(1).put(&d, SMALL, b"w", &[]).unwrap();
    let mut b = store(2);
    b.pin(m.id(), Some(m.clone()), b"r", &[1, 3]).unwrap();
    let first = sends(&b.tick());
    let of = |w: WorkerId| {
        (first.iter()).find_map(|(to, msg)| match msg {
            BlobMessage::Get { hash, .. } if *to == w => Some(*hash),
            _ => None,
        })
    };
    let (h1, h3) = (of(1).expect("one asked of 1"), of(3).expect("one of 3"));
    // 1 cannot be reached: its item goes to 3, and 1 backs off.
    let out = b.unreachable(1);
    assert_eq!(gets(&out), vec![(3, h1)]);
    // 3 lacks the item it had: 1 was never asked for it.
    let out = b.handle(3, missing(h3, out_for(&b, &h3)));
    assert!(events(&out).is_empty(), "{out:?}");
    let out = b.handle(3, missing(h1, out_for(&b, &h1)));
    assert_eq!(events(&out), vec![BlobEvent::Unavailable(h1)]);
    let mut asked = false;
    for _ in 0..config().max_backoff_ticks {
        let out = b.tick();
        assert!(events(&out).is_empty(), "{out:?}");
        if gets(&out).contains(&(1, h3)) {
            asked = true;
            break;
        }
    }
    assert!(asked, "1 was not asked once its back-off ended");
    let out = b.unreachable(1);
    assert!(
        events(&out).contains(&BlobEvent::Unavailable(h3)),
        "{out:?}"
    );
}

/// A source that membership declared gone is no source any more: an item
/// it was not asked for does not wait for it.
#[test]
fn a_source_declared_gone_is_not_waited_for() {
    let d = data(SMALL as usize, 16);
    let m = store(1).put(&d, SMALL, b"w", &[]).unwrap();
    let h = m.chunks()[0];
    let mut b = store(2);
    b.pin(m.id(), Some(m.clone()), b"r", &[1, 3]).unwrap();
    let first = sends(&b.tick());
    let [(asked, _)] = first[..] else {
        panic!("{first:?}");
    };
    let other = 4 - asked;
    assert!(sends(&b.gone(other)).is_empty());
    assert_eq!(b.sources(m.id()).collect::<Vec<_>>(), [asked]);
    let out = b.handle(asked, missing(h, out_for(&b, &h)));
    assert_eq!(events(&out), vec![BlobEvent::Unavailable(h)]);
}

/// A source asked twice for an item, as after its link closed, may answer
/// the first request after the second went out: that answer ends nothing
/// and spends nothing, and the second request still waits for its own.
#[test]
fn an_answer_to_an_earlier_request_ends_nothing() {
    let d = data(SMALL as usize, 17);
    let m = store(1).put(&d, SMALL, b"w", &[]).unwrap();
    let h = m.chunks()[0];
    let mut b = store(2);
    b.pin(m.id(), Some(m.clone()), b"r", &[1]).unwrap();
    assert_eq!(gets(&b.tick()), vec![(1, h)]);
    let first = out_for(&b, &h);
    assert_eq!(gets(&b.resend(1)), vec![(1, h)]);
    let second = out_for(&b, &h);
    assert_ne!(first, second);
    let out = b.handle(1, missing(h, first));
    assert!(out.is_empty(), "{out:?}");
    assert_eq!(out_for(&b, &h), second, "the second request is still out");
    // The link closes again: 1 is asked once more, as it is not spent.
    let out = b.resend(1);
    assert!(events(&out).is_empty(), "{out:?}");
    assert_eq!(gets(&out), vec![(1, h)]);
    let out = b.handle(1, missing(h, out_for(&b, &h)));
    assert_eq!(events(&out), vec![BlobEvent::Unavailable(h)]);
}

/// Reads that begin to wait for a lost item faster than its sources
/// answer do not undo each other: each failure counts for every wait that
/// began before it, so every wait ends once each source failed since it
/// began, however many waits came after it.
#[test]
fn waits_that_come_faster_than_the_answers_all_end() {
    let d = data(SMALL as usize, 18);
    let m = store(1).put(&d, SMALL, b"w", &[]).unwrap();
    let h = m.chunks()[0];
    let mut b = store(2);
    b.pin(m.id(), Some(m.clone()), b"r", &[1, 3]).unwrap();
    b.tick();
    let mut waits = Vec::new();
    for _ in 0..20 {
        // A new wait begins before the source asked answers.
        waits.push(b.failures());
        b.renew(&h);
        b.poll();
        let asked = b.wants[&h].asked.expect("a request out");
        b.handle(asked.from, missing(h, asked.order));
    }
    // Two sources: a wait ends once both answered after it began.
    let reported = b.reported(&h);
    let ended = waits.iter().filter(|&&w| reported > w).count();
    assert!(ended >= waits.len() - 2, "{ended} of {} ended", waits.len());
}

/// A corrupt answer to an earlier request is reported, and counts against
/// nobody: the source is neither held back for the item nor backed off,
/// and the request out stays.
#[test]
fn a_corrupt_answer_to_an_earlier_request_counts_against_nobody() {
    let d = data(SMALL as usize, 19);
    let m = store(1).put(&d, SMALL, b"w", &[]).unwrap();
    let h = m.chunks()[0];
    let mut b = store(2);
    b.pin(m.id(), Some(m.clone()), b"r", &[1]).unwrap();
    assert_eq!(gets(&b.tick()), vec![(1, h)]);
    let first = out_for(&b, &h);
    assert_eq!(gets(&b.resend(1)), vec![(1, h)]);
    let second = out_for(&b, &h);
    let bytes = vec![0; 10];
    let out = b.handle(
        1,
        BlobMessage::Item {
            hash: h,
            request: first,
            bytes,
        },
    );
    assert_eq!(events(&out), vec![BlobEvent::Corrupt { from: 1, hash: h }]);
    assert_eq!(out_for(&b, &h), second, "the second request is still out");
    assert!(!b.lacks.contains_key(&(1, h)), "held back");
    assert_eq!(b.sources.get(&1).map_or(0, |s| s.failures), 0, "backed off");
}
