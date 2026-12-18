//! Generators of maps, logs and blob stores, and their joins and orders.

use std::collections::{BTreeMap, BTreeSet};

use noxerve_placement::WorkerId;
use noxerve_replication::Stamp;
use noxerve_replication::blob::{BlobConfig, BlobId, BlobStore, MemoryStorage};
use noxerve_replication::log::{self, Log};
use noxerve_replication::map::{self, Delta, Map};
use noxerve_replication::register::{self};
use proptest::prelude::*;

pub(super) fn stamp() -> impl Strategy<Value = Stamp> {
    (0u64..3, 0u64..3).prop_map(|(epoch, sequence)| Stamp { epoch, sequence })
}

pub(super) fn any_stamp() -> impl Strategy<Value = Stamp> {
    (any::<u64>(), any::<u64>()).prop_map(|(epoch, sequence)| Stamp { epoch, sequence })
}

/// A register tag from a short chain, to name as a map write's premise:
/// the zero tag for `0`, larger tags for larger `i`.
pub(super) fn premise(i: u8) -> map::Premise {
    if i == 0 {
        return map::Premise::default();
    }
    register::Tag {
        stamp: Stamp {
            epoch: 1,
            sequence: u64::from(i / 2),
        },
        writer: u64::from(i % 2) + 1,
        incarnation: 1,
        op: u64::from(i),
    }
}

pub(super) fn map_entry() -> impl Strategy<Value = (Vec<u8>, map::Premise, map::Entry)> {
    (
        prop::collection::vec(0u8..4, 1..3),
        0u8..4,
        0u64..6,
        1u64..4,
        0u64..2,
        prop::option::of(prop::collection::vec(any::<u8>(), 0..3)),
    )
        .prop_map(|(key, ctx, counter, writer, incarnation, value)| {
            (
                key,
                premise(ctx),
                map::Entry {
                    tag: map::Tag {
                        counter,
                        writer,
                        incarnation,
                    },
                    value,
                },
            )
        })
}

pub(super) fn map_from(entries: Vec<(Vec<u8>, map::Premise, map::Entry)>) -> Map {
    let mut delta = Delta::default();
    for (k, c, e) in entries {
        delta.insert_with(k, c, e);
    }
    let mut m = Map::new();
    m.merge(&delta);
    m
}

pub(super) fn a_map() -> impl Strategy<Value = Map> {
    prop::collection::vec(map_entry(), 0..10).prop_map(map_from)
}

pub(super) fn map_join(a: &Map, b: &Map) -> Map {
    let mut m = a.clone();
    m.merge(&b.to_delta());
    m
}

/// `a ≤ b` in the map's order: joining `a` into `b` changes nothing.
pub(super) fn map_le(a: &Map, b: &Map) -> bool {
    map_join(b, a) == *b
}

pub(super) fn map_of_delta(d: &Delta) -> Map {
    let mut m = Map::new();
    m.merge(d);
    m
}

/// Any entries, including two at the same position: only a writer that
/// reused a sequence number makes those, but merge must stay a lattice.
pub(super) fn log_entry() -> impl Strategy<Value = log::Entry> {
    (
        1u64..4,
        1u64..5,
        0u64..6,
        prop::collection::vec(0u8..3, 0..2),
    )
        .prop_map(|(writer, seq, counter, payload)| log::Entry {
            writer,
            seq,
            counter,
            payload,
        })
}

/// An entry of a well-behaved writer: one entry per position.
fn honest_entry(writer: WorkerId, seq: u64) -> log::Entry {
    log::Entry {
        writer,
        seq,
        counter: seq * 10 + writer,
        payload: vec![writer as u8, seq as u8],
    }
}

pub(super) fn honest_entries() -> impl Strategy<Value = Vec<log::Entry>> {
    prop::collection::vec((1u64..4, 1u64..6), 0..12)
        .prop_map(|v| v.into_iter().map(|(w, s)| honest_entry(w, s)).collect())
}

pub(super) fn log_from(entries: &[log::Entry]) -> Log {
    let mut l = Log::new();
    for e in entries {
        l.insert(e);
    }
    l
}

pub(super) fn a_log() -> impl Strategy<Value = Log> {
    prop::collection::vec(log_entry(), 0..10).prop_map(|v| log_from(&v))
}

/// Every entry `l` holds, gaps or not.
pub(super) fn held(l: &Log) -> Vec<log::Entry> {
    l.since(&log::Digest::default())
}

pub(super) fn log_join(a: &Log, b: &Log) -> Log {
    let mut l = a.clone();
    for e in held(b) {
        l.insert(&e);
    }
    l
}

pub(super) fn log_le(a: &Log, b: &Log) -> bool {
    log_join(b, a) == *b
}

/// Six small blobs over a pool of shared chunk contents, with chunk sizes
/// of 1 to 3 bytes, so that blobs share chunks.
pub(super) fn blob_data(i: usize) -> (Vec<u8>, u32) {
    let data: Vec<u8> = (0..(i as u8 % 4 + 1) * 2).map(|b| b % 3).collect();
    (data, (i % 3) as u32 + 1)
}

/// Puts: (blob, holder).
pub(super) fn puts() -> impl Strategy<Value = Vec<(usize, u8)>> {
    prop::collection::vec((0usize..6, 0u8..3), 0..8)
}

pub(super) fn blob_store(puts: &[(usize, u8)]) -> BlobStore<MemoryStorage> {
    let mut s = BlobStore::new(1, BlobConfig::default(), MemoryStorage::new());
    for &(i, holder) in puts {
        let (data, size) = blob_data(i);
        s.put(&data, size, &[holder], &[]).unwrap();
    }
    s
}

/// What a blob store's state is, for the lattice: the items stored, and
/// who pins which blob.
type BlobState = (MemoryStorage, BTreeMap<BlobId, BTreeSet<Vec<u8>>>);

pub(super) fn blob_state(s: &BlobStore<MemoryStorage>) -> BlobState {
    let pins = s
        .blobs()
        .map(|b| (b, s.holders(b).map(<[u8]>::to_vec).collect()))
        .collect();
    (s.storage().clone(), pins)
}

/// Joins `b` into `a`: every blob of `b`, pinned by its holders.
pub(super) fn blob_join(
    a: &BlobStore<MemoryStorage>,
    b: &BlobStore<MemoryStorage>,
) -> BlobStore<MemoryStorage> {
    let mut s = a.clone();
    for id in b.blobs() {
        let m = b.manifest(id).expect("manifest").clone();
        let data = b.read(id).expect("complete");
        let chunks = if m.size() == 0 {
            Vec::new()
        } else {
            data.chunks(m.chunk_size() as usize)
                .map(<[u8]>::to_vec)
                .collect()
        };
        for holder in b.holders(id) {
            s.put_chunks(&m, chunks.clone(), holder, &[]).unwrap();
        }
    }
    s
}
