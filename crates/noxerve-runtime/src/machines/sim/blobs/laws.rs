//! The laws of blobs on the bus, over runs with faults that then settle.

use super::*;

const CALM: u64 = 20_000;

/// Time for every read, repair and grace period after the programs stop.
const SETTLED: u64 = CALM + 16_000;

/// The blob of the run in which every write fails while the faults last.
const HELD: u8 = 3;

/// A run for each of a few seeds, settled, and one more in which only
/// worker 1's program writes blob [`HELD`] and pins it meanwhile, and every
/// such write fails until the faults end: its pins are older than the blob,
/// which is written once they are over. A damaged item is found when it is
/// read, so every item is read once before the end.
fn runs() -> &'static [Bus] {
    static RUNS: OnceLock<Vec<Bus>> = OnceLock::new();
    RUNS.get_or_init(|| {
        let run = |seed, held: Option<u8>| {
            let mut bus = Bus::new(seed, 5, CALM);
            let ids: Vec<WorkerId> = bus.workers.keys().copied().collect();
            if let Some(n) = held {
                bus.blobs.held = held;
                // Worker 1 never crashes.
                for time in (2_000..CALM).step_by(4_000) {
                    bus.run(time);
                    if !bus.blobs.collecting.contains(&1) {
                        *bus.blobs.writing.entry(1).or_default() += 1;
                        let at = bus.start(1);
                        bus.blob_event(Event::Write(at, n, 0));
                    }
                    let manifest = bus.blob_manifest(1, blob(n));
                    bus.pin_blob(1, n, manifest);
                }
            }
            // Once the programs stop, they unpin two blobs everywhere.
            bus.run(CALM);
            if let Some(n) = held {
                assert!(!bus.blobs.written.contains(&n), "{n} written");
                assert!(bus.pins_blob(1, n), "{n} not pinned");
            }
            bus.write_the_unwritten();
            bus.run(CALM + 3_000);
            for n in [seed, seed + 3].map(|n| (n % u64::from(BLOBS)) as u8) {
                for &id in &ids {
                    bus.unpin_blob(id, n);
                }
            }
            bus.run(SETTLED);
            for id in ids {
                let stored: Vec<Hash> = bus.blobs.disks[&id].items.keys().copied().collect();
                for hash in stored {
                    bus.check(id, &hash);
                }
            }
            bus.run(SETTLED + 6_000);
            bus
        };
        let seeded = (0..16).map(|seed| run(seed, None));
        seeded.chain([run(16, Some(HELD))]).collect()
    })
}

#[test]
fn a_pin_told_stored_keeps_its_blob_whole_on_its_replica_set() {
    let mut pins = 0;
    for (seed, bus) in runs().iter().enumerate() {
        for (&(id, n), &told) in &bus.blobs.told {
            let machine = bus.files(id);
            let pinned = bus.pins_blob(id, n);
            if told == Told::Pinned {
                pins += 1;
                assert!(pinned, "seed {seed}: worker {id} lost its pin of {n}");
            }
            if !pinned {
                continue;
            }
            let mut set = machine.replica_set(blob(n));
            assert_eq!(set.len(), 3, "seed {seed}");
            set.push(id);
            for w in set {
                assert!(
                    bus.blobs.whole(w, n),
                    "seed {seed}: blob {n}, pinned by {id} ({told:?}), is not whole on {w}"
                );
                let mut pinners = bus.files(w).store().pinners(blob(n));
                assert!(
                    pinners.any(|p| p.worker == id),
                    "seed {seed}: {w} does not keep the pin of blob {n} by {id} ({told:?})"
                );
            }
        }
    }
    assert!(pins > 50, "{pins} pins");
    // What no program was told it pins, none pins.
    for (seed, bus) in runs().iter().enumerate() {
        for &id in bus.workers.keys() {
            for n in 0..BLOBS {
                let pinned = bus.pins_blob(id, n) && !bus.blobs.told.contains_key(&(id, n));
                assert!(!pinned, "seed {seed}: worker {id} pins {n}, untold");
            }
        }
    }
}

#[test]
fn a_blob_nobody_pins_leaves_no_item_and_no_pin_behind() {
    let mut gone = 0;
    for (seed, bus) in runs().iter().enumerate() {
        for n in 0..BLOBS {
            let ids = bus.workers.keys().copied();
            let pinners: Vec<WorkerId> = ids.filter(|id| bus.pins_blob(*id, n)).collect();
            for (id, disk) in &bus.blobs.disks {
                if pinners.is_empty() {
                    gone += 1;
                    assert!(
                        !disk.pins.contains_key(&blob(n)) && !disk.items.contains_key(&blob(n).0),
                        "seed {seed}: worker {id} keeps blob {n}: {:?}",
                        disk.pins.get(&blob(n))
                    );
                }
                for p in disk.pins.get(&blob(n)).iter().flat_map(|p| &p.pinners) {
                    assert!(
                        pinners.contains(&p.worker),
                        "seed {seed}: worker {id} pins blob {n} for worker {}, which does not",
                        p.worker
                    );
                }
            }
        }
        // Every item stored belongs to a blob kept there.
        for (id, disk) in &bus.blobs.disks {
            let used: BTreeSet<Hash> = (bus.files(*id).store().blobs())
                .flat_map(|b| {
                    let n = (0..BLOBS).find(|&n| blob(n) == b).expect("a blob");
                    let chunks = content(n).0.chunks().to_vec();
                    chunks.into_iter().chain([b.0])
                })
                .collect();
            for hash in disk.items.keys() {
                assert!(
                    used.contains(hash),
                    "seed {seed}: worker {id} leaks an item"
                );
            }
        }
    }
    assert!(gone >= 160, "{gone} blobs gone");
}

#[test]
fn once_the_faults_are_over_every_read_of_a_pinned_blob_ends_with_it() {
    let mut read = 0;
    for (seed, bus) in runs().iter().enumerate() {
        assert_eq!(bus.blobs.unread, Vec::<String>::new(), "seed {seed}");
        read += bus.blobs.read;
    }
    assert!(read > 100, "{read} reads");
}

#[test]
fn the_bus_meets_every_fault_of_blobs() {
    let mut seen: BTreeMap<&str, usize> = BTreeMap::new();
    for bus in runs() {
        for (&what, n) in &bus.blobs.seen {
            *seen.entry(what).or_default() += n;
        }
    }
    for what in [
        "a link broke",
        "a get or a pin could not go out",
        "a missing named sources",
        "an item could not be stored",
        "a crash between two outputs",
        "a corrupt item came",
        "a collection waited for a write",
        "a write to storage failed",
        "a blob was written after its pins",
        "a stored item was damaged",
        "a damaged item was found",
        "a message took a second link",
        "two writes of a blob pinned it at once",
        "a write failed",
        "a write failed during another of the blob",
        "a write failed after its program pinned the blob",
        "a scan took another step",
        "a removal took another step",
    ] {
        assert!(seen.contains_key(what), "never: {what}; {seen:?}");
    }
}
