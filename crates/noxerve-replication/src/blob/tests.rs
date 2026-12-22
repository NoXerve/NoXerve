//! Tests of the blob store: pins, pulls from several sources, scans and
//! collection.

use super::*;
use crate::blob::pull::Asked;

const SMALL: u32 = 1024;

fn config() -> BlobConfig {
    BlobConfig {
        overtaken: 3,
        backoff_ticks: 2,
        max_backoff_ticks: 64,
        recheck_fetches: 4,
        recheck_ticks: 30,
        window: 4,
        per_source: 2,
        grace_ticks: 100,
        step: 1_024,
    }
}

/// Runs `n` ticks of store `at`, delivering everything after each; a
/// worker without a store cannot be reached.
fn run(stores: &mut BTreeMap<WorkerId, BlobStore<MemoryStorage>>, at: WorkerId, n: usize) {
    for _ in 0..n {
        let out = stores.get_mut(&at).unwrap().tick();
        pump_lost(stores, at, out);
    }
}

fn store(id: WorkerId) -> BlobStore<MemoryStorage> {
    BlobStore::new(id, config(), MemoryStorage::new())
}

fn data(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed) ^ (i >> 8) as u8)
        .collect()
}

fn sends(out: &[BlobOutput]) -> Vec<(WorkerId, BlobMessage)> {
    out.iter()
        .filter_map(|o| match o {
            BlobOutput::Send(to, m) => Some((*to, m.clone())),
            BlobOutput::Event(_) => None,
        })
        .collect()
}

fn events(out: &[BlobOutput]) -> Vec<BlobEvent> {
    out.iter()
        .filter_map(|o| match o {
            BlobOutput::Event(e) => Some(e.clone()),
            BlobOutput::Send(..) => None,
        })
        .collect()
}

/// Delivers every message at once until none is left. Returns the
/// events, by the store that reported them.
fn pump(
    stores: &mut BTreeMap<WorkerId, BlobStore<MemoryStorage>>,
    from: WorkerId,
    out: Vec<BlobOutput>,
) -> Vec<(WorkerId, BlobEvent)> {
    let mut queue: Vec<(WorkerId, WorkerId, BlobMessage)> = sends(&out)
        .into_iter()
        .map(|(to, m)| (from, to, m))
        .collect();
    let mut seen: Vec<(WorkerId, BlobEvent)> =
        events(&out).into_iter().map(|e| (from, e)).collect();
    while !queue.is_empty() {
        let (from, to, msg) = queue.remove(0);
        let Some(s) = stores.get_mut(&to) else {
            continue;
        };
        let out = s.handle(from, msg);
        seen.extend(events(&out).into_iter().map(|e| (to, e)));
        queue.extend(sends(&out).into_iter().map(|(t, m)| (to, t, m)));
    }
    seen
}

#[test]
fn manifests_round_trip_and_name_the_blob() {
    let d = data(5_000, 1);
    let (m, chunks) = Manifest::split(&d, SMALL).unwrap();
    assert_eq!(m.size(), 5_000);
    assert_eq!(m.chunks().len(), 5);
    assert_eq!(chunks.concat(), d);
    assert_eq!(chunks[4].len(), 5_000 - 4 * 1024);
    assert_eq!(Manifest::decode(&m.encode()), Ok(m.clone()));
    let (m2, _) = Manifest::split(&data(5_000, 2), SMALL).unwrap();
    assert_ne!(m.id(), m2.id());
    // The id is not the hash of the manifest's bytes or of a chunk.
    assert_ne!(m.id().0, chunk_hash(&m.encode()));
    let (empty, none) = Manifest::split(&[], SMALL).unwrap();
    assert!(none.is_empty() && empty.chunks().is_empty());
    assert_eq!(Manifest::decode(&empty.encode()), Ok(empty));
}

#[test]
fn bad_manifests_are_refused() {
    let (m, _) = Manifest::split(&data(3_000, 1), SMALL).unwrap();
    let bytes = m.encode();
    assert_eq!(Manifest::decode(&bytes[..11]), Err(Error::BadManifest));
    assert_eq!(
        Manifest::decode(&bytes[..bytes.len() - 1]),
        Err(Error::BadManifest)
    );
    assert_eq!(
        Manifest::decode(&bytes[..bytes.len() - 32]),
        Err(Error::BadManifest),
        "too few hashes for the size"
    );
    let mut big = bytes.clone();
    big[8..12].copy_from_slice(&(CHUNK_SIZE + 1).to_le_bytes());
    assert_eq!(Manifest::decode(&big), Err(Error::BadManifest));
    assert_eq!(
        Manifest::split(&[1], 0),
        Err(Error::ChunkSize {
            size: 0,
            max: CHUNK_SIZE
        })
    );
}

#[test]
fn one_mebibyte_chunks() {
    let d = data(2 * CHUNK_SIZE as usize + 17, 3);
    let (m, chunks) = Manifest::split(&d, CHUNK_SIZE).unwrap();
    assert_eq!(m.chunks().len(), 3);
    assert_eq!(chunks[0].len(), CHUNK_SIZE as usize);
    assert_eq!(chunks[2].len(), 17);
    let mut a = store(1);
    let mut stores = BTreeMap::from([(2, store(2))]);
    let id = a.put(&d, CHUNK_SIZE, b"w", &[2]).unwrap().id();
    stores.insert(1, a);
    let pin = stores.get_mut(&2).unwrap().handle(
        1,
        BlobMessage::Pin {
            blob: id,
            manifest: None,
            holder: b"w".to_vec(),
            number: PinNumber::default(),
            sources: vec![1, 2],
        },
    );
    let seen = pump(&mut stores, 2, pin);
    assert!(seen.contains(&(2, BlobEvent::Complete(id))));
    assert!(seen.contains(&(
        1,
        BlobEvent::Pinned {
            by: 2,
            blob: id,
            holder: b"w".to_vec(),
            number: PinNumber::default(),
        }
    )));
    assert_eq!(stores[&2].read(id), Some(d));
}

/// A message about an earlier pin changes nothing of a later one, two
/// workers' holders of one name do not meet, and every answer says what
/// the replica keeps.
#[test]
fn a_pin_ends_only_under_its_own_number() {
    let id = BlobId([7; 32]);
    let number = |incarnation, count| PinNumber { incarnation, count };
    let pin = |number| BlobMessage::Pin {
        blob: id,
        manifest: None,
        holder: b"h".to_vec(),
        number,
        sources: vec![1],
    };
    let unpin = |number| BlobMessage::Unpin {
        blob: id,
        holder: b"h".to_vec(),
        number,
    };
    let mut s = store(3);
    let mut tell = |from, message| {
        let answer = s.handle(from, message).into_iter().find_map(|o| match o {
            BlobOutput::Send(_, BlobMessage::Pinned { number, .. }) => Some((true, number)),
            BlobOutput::Send(_, BlobMessage::Unpinned { number, .. }) => Some((false, number)),
            _ => None,
        });
        (answer.expect("an answer"), s.pinners(id).count())
    };
    assert_eq!(tell(1, pin(number(5, 1))), ((true, number(5, 1)), 1));
    assert_eq!(tell(1, pin(number(5, 2))), ((true, number(5, 2)), 1));
    // Late messages of the first pin.
    assert_eq!(tell(1, unpin(number(5, 1))), ((true, number(5, 2)), 1));
    assert_eq!(tell(1, pin(number(5, 1))), ((true, number(5, 2)), 1));
    // The same name on another worker.
    assert_eq!(tell(2, pin(number(9, 1))), ((true, number(9, 1)), 2));
    assert_eq!(tell(1, unpin(number(5, 2))), ((false, number(5, 2)), 1));
    assert_eq!(tell(1, pin(number(5, 2))), ((false, number(5, 2)), 1));
    // Another incarnation's number ends nothing, and its pin counts,
    // unless it ended before it came.
    assert_eq!(tell(2, unpin(number(8, 4))), ((true, number(9, 1)), 1));
    assert_eq!(tell(2, pin(number(8, 4))), ((true, number(9, 1)), 1));
    assert_eq!(tell(2, pin(number(8, 5))), ((true, number(8, 5)), 1));
    assert_eq!(tell(2, unpin(number(8, 5))), ((false, number(8, 5)), 0));
}

#[test]
fn a_replica_pulls_a_blob_and_rejects_corrupt_chunks() {
    let d = data(4_000, 7);
    let mut a = store(1);
    let m = a.put(&d, SMALL, b"w", &[2]).unwrap();
    let id = m.id();
    assert!(a.is_complete(id));
    let mut b = store(2);
    b.pin(id, Some(m.clone()), b"w", &[1]).unwrap();
    assert_eq!(b.progress(id), Some((0, 4)));
    let out = b.tick();
    let asked = sends(&out);
    assert_eq!(asked.len(), 2, "two per source");
    assert!(asked.iter().all(|(to, _)| *to == 1));
    // The first answer is corrupt: refused, reported, asked again later.
    let (_, BlobMessage::Get(h)) = asked[0].clone() else {
        panic!()
    };
    let out = b.handle(
        1,
        BlobMessage::Item {
            hash: h,
            bytes: vec![0; 10],
        },
    );
    // Its only source is spent for it: it is unavailable for now.
    assert_eq!(
        events(&out),
        vec![
            BlobEvent::Corrupt { from: 1, hash: h },
            BlobEvent::Unavailable(h)
        ]
    );
    assert!(!b.storage().contains(&h));
    assert_eq!(b.item(&h), ItemState::Want);
    // Deliver honestly from now on.
    let mut stores = BTreeMap::from([(1, a), (2, b)]);
    run(&mut stores, 2, 200);
    assert_eq!(stores[&2].read(id), Some(d));
}

#[test]
fn a_missing_or_unreachable_source_is_replaced() {
    let d = data(3_000, 9);
    let mut a = store(1);
    let m = a.put(&d, SMALL, b"w", &[]).unwrap();
    let id = m.id();
    // Source 3 has nothing; source 4 cannot be reached.
    let mut stores = BTreeMap::from([(1, a), (3, store(3))]);
    let mut b = store(2);
    b.pin(id, None, b"r", &[1, 3, 4]).unwrap();
    stores.insert(2, b);
    for _ in 0..300 {
        run(&mut stores, 2, 1);
        if stores[&2].is_complete(id) {
            break;
        }
    }
    assert_eq!(stores[&2].read(id), Some(d));
    assert!(stores[&2].sources[&4].failures > 0, "4 was overdue");
}

/// A source that answers later requests and not an earlier one has
/// overtaken it: the request is overdue without waiting for ticks.
#[test]
fn a_request_overtaken_by_later_answers_is_overdue() {
    let d = data(8 * SMALL as usize, 3);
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
            BlobMessage::Get(h) => Some(h),
            _ => None,
        })
        .collect();
    assert_eq!(asked.len(), 8);
    // 1 answers every request but the first.
    let mut again = Vec::new();
    for (i, h) in asked.iter().enumerate().skip(1) {
        let out = b.handle(
            1,
            BlobMessage::Item {
                hash: *h,
                bytes: a.storage().get(h).unwrap(),
            },
        );
        if i < 3 {
            assert!(matches!(b.item(&asked[0]), ItemState::Fetching { .. }));
        }
        again.extend(sends(&out));
    }
    // Overdue after three later answers, and asked for again at once:
    // the source answers, so it is not backing off.
    assert_eq!(
        again
            .iter()
            .filter(|m| **m == (1, BlobMessage::Get(asked[0])))
            .count(),
        1
    );
    assert_eq!(b.ticks(), 1, "no tick passed");
    let Some(Asked { order, .. }) = b.wants[&asked[0]].asked else {
        panic!("asked again");
    };
    assert_eq!(order, 9, "a new request");
}

#[test]
fn requests_to_an_unreachable_source_move_on_at_once() {
    let d = data(2 * SMALL as usize, 5);
    let mut a = store(1);
    let m = a.put(&d, SMALL, b"w", &[]).unwrap();
    let mut b = store(2);
    b.pin(m.id(), Some(m.clone()), b"r", &[1, 3]).unwrap();
    let first = sends(&b.tick());
    let to: BTreeSet<WorkerId> = first.iter().map(|(to, _)| *to).collect();
    assert_eq!(to.len(), 2, "{first:?}");
    let out = b.unreachable(3);
    assert!(
        sends(&out).iter().all(|(to, _)| *to == 1),
        "{:?}",
        sends(&out)
    );
    assert_eq!(b.sources[&3].failures, 1);
    assert!(b.unreachable(3).is_empty(), "nothing more to move");
    assert_eq!(b.sources[&3].failures, 1);
}

#[test]
fn a_lacking_source_is_asked_again_after_other_fetches_or_a_view_change() {
    let d = data(SMALL as usize, 6);
    let mut a = store(1);
    let m = a.put(&d, SMALL, b"w", &[]).unwrap();
    let h = m.chunks()[0];
    let mut b = store(2);
    b.pin(m.id(), Some(m.clone()), b"r", &[1]).unwrap();
    assert_eq!(sends(&b.tick()), vec![(1, BlobMessage::Get(h))]);
    let out = b.handle(
        1,
        BlobMessage::Missing {
            hash: h,
            sources: vec![],
        },
    );
    assert!(sends(&out).is_empty(), "the only source lacks it");
    for _ in 0..10 {
        assert!(sends(&b.tick()).is_empty(), "not asked again yet");
    }
    assert_eq!(sends(&b.view_changed()), vec![(1, BlobMessage::Get(h))]);
    // Lacking again: asked again after the last resort.
    b.handle(
        1,
        BlobMessage::Missing {
            hash: h,
            sources: vec![],
        },
    );
    let at = (0..100).find(|_| !sends(&b.tick()).is_empty());
    assert_eq!(at, Some(config().recheck_ticks as usize - 1));
}

#[test]
fn a_wrong_manifest_is_refused() {
    let (m, _) = Manifest::split(&data(100, 1), SMALL).unwrap();
    let (other, _) = Manifest::split(&data(100, 2), SMALL).unwrap();
    let mut b = store(2);
    assert_eq!(
        b.pin(m.id(), Some(other.clone()), b"r", &[1]),
        Err(Error::ManifestMismatch)
    );
    b.pin(m.id(), None, b"r", &[1]).unwrap();
    let out = b.tick();
    assert_eq!(sends(&out), vec![(1, BlobMessage::Get(m.id().0))]);
    let out = b.handle(
        1,
        BlobMessage::Item {
            hash: m.id().0,
            bytes: other.encode(),
        },
    );
    assert!(matches!(
        events(&out)[..],
        [
            BlobEvent::Corrupt { from: 1, .. },
            BlobEvent::Unavailable(_)
        ]
    ));
    assert_eq!(b.manifest(m.id()), None);
    let out = b.handle(
        1,
        BlobMessage::Item {
            hash: m.id().0,
            bytes: m.encode(),
        },
    );
    assert_eq!(b.manifest(m.id()), Some(&m));
    assert!(
        sends(&out)
            .iter()
            .any(|(_, msg)| *msg == BlobMessage::Get(m.chunks()[0])),
        "chunks are asked for once the manifest is in"
    );
}

#[test]
fn collection_waits_for_the_grace_period_and_spares_shared_chunks() {
    let shared = data(1024, 5);
    let mut one = shared.clone();
    one.extend(data(1024, 6));
    let mut two = shared.clone();
    two.extend(data(1024, 8));
    let mut s = store(1);
    let a = s.put(&one, SMALL, b"x", &[]).unwrap().id();
    let b = s.put(&two, SMALL, b"y", &[]).unwrap().id();
    assert_eq!(s.storage().len(), 2 + 3, "two manifests, three chunks");
    let grace = config().grace_ticks;
    assert!(s.unpin(a, b"x"));
    assert!(!s.unpin(a, b"x"), "already unpinned");
    for _ in 0..grace - 1 {
        s.tick();
    }
    assert_eq!(s.collect(), vec![]);
    // Pinned again within the grace period: kept.
    s.pin(a, None, b"z", &[]).unwrap();
    for _ in 0..grace * 2 {
        s.tick();
    }
    assert_eq!(s.collect(), vec![]);
    s.unpin(a, b"z");
    for _ in 0..grace {
        s.tick();
    }
    assert_eq!(s.collect(), vec![a]);
    assert_eq!(s.storage().len(), 1 + 2, "b's manifest and chunks");
    assert_eq!(s.read(b), Some(two));
    assert_eq!(s.read(a), None);
}

#[derive(Clone, Debug)]
enum Op {
    Put { blob: usize, holder: u8 },
    Pin { blob: usize, holder: u8 },
    Unpin { blob: usize, holder: u8 },
    Ticks(u64),
    Collect,
}

#[test]
fn blob_ids_read_and_print_as_hex() {
    let (m, _) = Manifest::split(&data(3_000, 9), SMALL).unwrap();
    let id = m.id();
    let text = id.to_string();
    assert_eq!(text.len(), 64);
    assert_eq!(text.parse::<BlobId>().unwrap(), id);
    assert_eq!(text.to_uppercase().parse::<BlobId>().unwrap(), id);
    assert_eq!("ab".parse::<BlobId>(), Err(Error::BadBlobId));
    assert_eq!("zz".repeat(32).parse::<BlobId>(), Err(Error::BadBlobId));
    let parts = Manifest::from_parts(m.size(), m.chunk_size(), m.chunks().to_vec()).unwrap();
    assert_eq!(parts, m);
    assert_eq!(
        Manifest::from_parts(m.size() + 5_000, m.chunk_size(), m.chunks().to_vec()),
        Err(Error::BadManifest)
    );
    assert!(Manifest::from_parts(0, 0, Vec::new()).is_err());
}

#[test]
fn chunks_are_fetched_in_order_and_lost_ones_again() {
    let (a, b) = (1, 2);
    let d = data(20 * SMALL as usize, 4);
    let mut stores = BTreeMap::new();
    stores.insert(a, store(a));
    stores.insert(b, store(b));
    let m = stores
        .get_mut(&a)
        .unwrap()
        .put(&d, SMALL, b"h", &[b])
        .unwrap();
    let id = m.id();
    stores
        .get_mut(&b)
        .unwrap()
        .pin(id, Some(m.clone()), b"h", &[a])
        .unwrap();
    // The first requests ask for the first chunks.
    let out = stores.get_mut(&b).unwrap().tick();
    let asked: Vec<Hash> = sends(&out)
        .into_iter()
        .filter_map(|(_, msg)| match msg {
            BlobMessage::Get(h) => Some(h),
            _ => None,
        })
        .collect();
    assert_eq!(asked, m.chunks()[..2].to_vec());
    // No count of ticks moves a request on: a slow source keeps it.
    let s = stores.get_mut(&b).unwrap();
    let later: Vec<_> = (0..1_000).flat_map(|_| s.tick()).collect();
    assert!(
        !sends(&later).contains(&(a, BlobMessage::Get(asked[0]))),
        "a request was sent again while its source was reachable"
    );
    // The answers come at last.
    pump(&mut stores, b, out);
    run(&mut stores, b, 60);
    assert_eq!(stores[&b].read(id).unwrap(), d);
    // A chunk lost from the storage is fetched again.
    let s = stores.get_mut(&b).unwrap();
    s.lost(&m.chunks()[7]);
    assert!(!s.is_complete(id));
    assert_eq!(s.item(&m.chunks()[7]), ItemState::Want);
    let out = s.tick();
    let events = pump(&mut stores, b, out);
    assert!(events.contains(&(b, BlobEvent::Complete(id))));
    assert_eq!(stores[&b].read(id).unwrap(), d);
    // A lost manifest is stored again from memory.
    let s = stores.get_mut(&b).unwrap();
    s.lost(&id.0);
    assert!(s.is_complete(id));
    // New sources are used for the blob.
    s.add_sources(id, &[3]);
    assert_eq!(s.sources(id).collect::<Vec<_>>(), vec![a, 3]);
}

fn op() -> impl proptest::strategy::Strategy<Value = Op> {
    use proptest::prelude::*;
    prop_oneof![
        2 => (0..6usize, 0..3u8).prop_map(|(blob, holder)| Op::Put { blob, holder }),
        2 => (0..6usize, 0..3u8).prop_map(|(blob, holder)| Op::Pin { blob, holder }),
        3 => (0..6usize, 0..3u8).prop_map(|(blob, holder)| Op::Unpin { blob, holder }),
        2 => (0..150u64).prop_map(Op::Ticks),
        3 => Just(Op::Collect),
    ]
}

/// Six blobs made of four shared chunk contents, and a byte of their
/// own: most chunks are used by several blobs.
fn blob_data(k: usize) -> Vec<u8> {
    let pool = |i: usize| vec![i as u8; SMALL as usize];
    let mut d = pool(k % 4);
    d.extend(pool((k + 1) % 4));
    d.push(k as u8);
    d
}

proptest::proptest! {
    #[test]
    fn collection_never_removes_a_pinned_blob(
        ops in proptest::collection::vec(op(), 0..80),
    ) {
        let grace = config().grace_ticks;
        let mut s = store(1);
        let manifests: Vec<Manifest> = (0..6)
            .map(|k| Manifest::split(&blob_data(k), SMALL).unwrap().0)
            .collect();
        // The model: per blob, its holders, since when nobody pins it,
        // and whether all its chunks were put.
        let mut holders: Vec<BTreeSet<u8>> = vec![BTreeSet::new(); 6];
        let mut idle: Vec<Option<u64>> = vec![None; 6];
        let mut whole = [false; 6];
        let mut known = [false; 6];
        let mut now = 0;
        for o in ops {
            match o {
                Op::Put { blob, holder } => {
                    s.put(&blob_data(blob), SMALL, &[holder], &[]).unwrap();
                    holders[blob].insert(holder);
                    idle[blob] = None;
                    whole[blob] = true;
                    known[blob] = true;
                }
                Op::Pin { blob, holder } => {
                    let m = &manifests[blob];
                    s.pin(m.id(), Some(m.clone()), &[holder], &[]).unwrap();
                    holders[blob].insert(holder);
                    idle[blob] = None;
                    known[blob] = true;
                }
                Op::Unpin { blob, holder } => {
                    let had = s.unpin(manifests[blob].id(), &[holder]);
                    proptest::prop_assert_eq!(had, holders[blob].remove(&holder));
                    if had && holders[blob].is_empty() {
                        idle[blob] = Some(now);
                    }
                }
                Op::Ticks(n) => {
                    for _ in 0..n {
                        s.tick();
                    }
                    now += n;
                }
                Op::Collect => {
                    let gone = s.collect();
                    for (k, m) in manifests.iter().enumerate() {
                        let id = m.id();
                        let expired = idle[k].is_some_and(|t| now >= t + grace);
                        proptest::prop_assert_eq!(gone.contains(&id), known[k] && expired);
                        if known[k] && expired {
                            known[k] = false;
                            whole[k] = false;
                            idle[k] = None;
                        }
                    }
                }
            }
            for (k, m) in manifests.iter().enumerate() {
                let id = m.id();
                proptest::prop_assert_eq!(s.is_pinned(id), !holders[k].is_empty());
                proptest::prop_assert_eq!(s.blobs().any(|b| b == id), known[k]);
                if whole[k] {
                    proptest::prop_assert_eq!(s.read(id), Some(blob_data(k)));
                }
            }
        }
        // Everything stored is used by a blob still kept.
        let used: BTreeSet<Hash> = s
            .blobs()
            .flat_map(|b| {
                let m = s.manifest(b).unwrap();
                std::iter::once(b.0).chain(m.chunks().iter().copied())
            })
            .collect();
        proptest::prop_assert!(s.storage().hashes().all(|h| used.contains(h)));
    }
}

/// Delivers every message at once until none is left, as [`pump`]; a
/// message to a worker without a store is lost, and its sender is told
/// that the worker cannot be reached, as a failed send tells it.
fn pump_lost(
    stores: &mut BTreeMap<WorkerId, BlobStore<MemoryStorage>>,
    from: WorkerId,
    out: Vec<BlobOutput>,
) -> Vec<(WorkerId, BlobEvent)> {
    let mut queue: Vec<(WorkerId, Vec<BlobOutput>)> = vec![(from, out)];
    let mut seen = Vec::new();
    while let Some((at, out)) = queue.pop() {
        seen.extend(events(&out).into_iter().map(|e| (at, e)));
        for (to, msg) in sends(&out) {
            let next = match stores.get_mut(&to) {
                Some(s) => (to, s.handle(at, msg)),
                None => (at, stores.get_mut(&at).unwrap().unreachable(to)),
            };
            queue.push(next);
        }
    }
    seen
}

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
    let out = b.handle(5, BlobMessage::Get(m.chunks()[0]));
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
    assert_eq!(sends(&b.tick()), vec![(1, BlobMessage::Get(h))]);
    // Its only source may still be reached over another link.
    let out = b.resend(1);
    assert_eq!(sends(&out), vec![(1, BlobMessage::Get(h))]);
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
            BlobMessage::Get(h) => Some(h),
            _ => None,
        })
        .collect();
    assert_eq!(asked.len(), 8);
    // Worker 3, which has nothing yet, becomes a source too.
    b.add_sources(m.id(), &[3]);
    let item = |h: &Hash| BlobMessage::Item {
        hash: *h,
        bytes: a.storage().get(h).unwrap(),
    };
    let mut out = Vec::new();
    for h in &asked[1..4] {
        out.extend(b.handle(1, item(h)));
    }
    // Overtaken: asked of 3, which has not asked for it before.
    assert!(
        sends(&out).contains(&(3, BlobMessage::Get(asked[0]))),
        "{out:?}"
    );
    let sources = Vec::new();
    let missing = BlobMessage::Missing {
        hash: asked[0],
        sources,
    };
    let out = b.handle(3, missing);
    assert!(events(&out).is_empty(), "{out:?}");
    assert!(
        sends(&out).contains(&(1, BlobMessage::Get(asked[0]))),
        "{out:?}"
    );
    for h in asked[..1].iter().chain(&asked[4..]) {
        let out = b.handle(1, item(h));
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
    assert_eq!(sends(&b.tick()), vec![(1, BlobMessage::Get(h))]);
    let missing = || BlobMessage::Missing {
        hash: h,
        sources: Vec::new(),
    };
    let out = b.handle(1, missing());
    assert_eq!(events(&out), vec![BlobEvent::Unavailable(h)]);
    // The network delivers the answer twice.
    let out = b.handle(1, missing());
    assert!(out.is_empty(), "{out:?}");
    let asked = (0..=config().recheck_ticks).any(|_| {
        let out = b.tick();
        sends(&out).contains(&(1, BlobMessage::Get(h)))
    });
    assert!(asked, "the item was never asked for again");
}

fn missing(hash: Hash) -> BlobMessage {
    BlobMessage::Missing {
        hash,
        sources: Vec::new(),
    }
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
    let [(one, BlobMessage::Get(asked))] = first[..] else {
        panic!("{first:?}");
    };
    assert_eq!(asked, h);
    let other = 4 - one;
    let out = b.handle(one, missing(h));
    assert_eq!(sends(&out), vec![(other, BlobMessage::Get(h))]);
    b.renew(&h);
    let out = b.handle(other, missing(h));
    assert!(events(&out).is_empty(), "{out:?}");
    assert_eq!(sends(&out), vec![(one, BlobMessage::Get(h))]);
    let out = b.handle(one, missing(h));
    assert_eq!(events(&out), vec![BlobEvent::Unavailable(h)]);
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
            BlobMessage::Get(h) if *to == w => Some(*h),
            _ => None,
        })
    };
    let (h1, h3) = (of(1).expect("one asked of 1"), of(3).expect("one of 3"));
    // 1 cannot be reached: its item goes to 3, and 1 backs off.
    let out = b.unreachable(1);
    assert_eq!(sends(&out), vec![(3, BlobMessage::Get(h1))]);
    // 3 lacks the item it had: 1 was never asked for it.
    let out = b.handle(3, missing(h3));
    assert!(events(&out).is_empty(), "{out:?}");
    let out = b.handle(3, missing(h1));
    assert_eq!(events(&out), vec![BlobEvent::Unavailable(h1)]);
    let mut asked = false;
    for _ in 0..config().max_backoff_ticks {
        let out = b.tick();
        assert!(events(&out).is_empty(), "{out:?}");
        if sends(&out).contains(&(1, BlobMessage::Get(h3))) {
            asked = true;
            break;
        }
    }
    assert!(asked, "1 was not asked once its back-off ended");
    let out = b.unreachable(1);
    assert_eq!(events(&out), vec![BlobEvent::Unavailable(h3)]);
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
    let out = b.handle(asked, missing(h));
    assert_eq!(events(&out), vec![BlobEvent::Unavailable(h)]);
}
