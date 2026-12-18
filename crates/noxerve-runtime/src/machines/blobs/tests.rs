//! Tests of the `blobs` machine, one input at a time.

use noxerve_machine::law;
use noxerve_placement::GroupSalt;
use noxerve_replication::blob::{BlobConfig, chunk_hash};

use super::*;

const CHUNK: u32 = 4;

fn settings(me: WorkerId) -> Settings {
    Settings {
        me,
        incarnation: 5,
        salt: GroupSalt::derive(b"blobs"),
        domain: b"org.example/state/files".to_vec(),
        replicas: 2,
        config: BlobConfig {
            grace_ticks: 4,
            ..BlobConfig::default()
        },
    }
}

fn machine(me: WorkerId) -> Blobs {
    let mut m = Blobs::new(settings(me), Restored::default()).0;
    step(&mut m, Input::View(vec![1, 2]));
    m
}

fn step(m: &mut Blobs, input: Input) -> Vec<Output> {
    let mut out = Vec::new();
    m.step(input, &mut out);
    out
}

fn number(count: u64) -> PinNumber {
    PinNumber {
        incarnation: 5,
        count,
    }
}

fn content() -> (Manifest, Vec<Vec<u8>>) {
    Manifest::split(b"one two three", CHUNK).expect("a manifest")
}

fn pin() -> Input {
    Input::Pin {
        blob: content().0.id(),
        manifest: Some(content().0),
        holder: b"a".to_vec(),
    }
}

/// The chunks of a write are stored.
fn write(m: &mut Blobs) {
    for hash in content().0.chunks() {
        assert_eq!(step(m, Input::Stored(*hash)), []);
    }
}

#[test]
fn a_pin_is_written_before_it_is_sent_or_confirmed() {
    let id = content().0.id();
    let mut m = machine(1);
    write(&mut m);
    let out = step(&mut m, pin());
    assert!(matches!(out[0], Output::Store(h, _) if h == id.0));
    assert!(matches!(&out[1], Output::Persist(b, Some(p)) if *b == id
        && p.mine[0].sent == [(2, number(1))] && !p.mine[0].unpinning));
    assert!(matches!(
        out[2..],
        [Output::Changed, Output::Send(2, BlobMessage::Pin { .. })]
            | [Output::Send(2, BlobMessage::Pin { .. }), Output::Changed]
    ));
    let received = BlobMessage::Pin {
        blob: id,
        manifest: Some(content().0),
        holder: b"a".to_vec(),
        number: number(1),
        sources: vec![1, 2],
    };
    let out = step(&mut machine(2), Input::Receive(1, received));
    let at = |f: fn(&Output) -> bool| out.iter().position(f).expect("an output");
    let written = at(|o| matches!(o, Output::Persist(_, Some(_))));
    assert!(written < at(|o| matches!(o, Output::Send(1, BlobMessage::Pinned { .. }))));
}

fn written(write: u64) -> Input {
    Input::Written {
        write,
        manifest: content().0,
        holder: b"a".to_vec(),
    }
}

fn over(write: u64) -> Input {
    Input::WriteOver {
        write,
        blob: content().0.id(),
        holder: b"a".to_vec(),
        stored: true,
    }
}

/// The numbers of the pins and the unpins sent.
fn sent(out: &[Output]) -> Vec<(bool, u64)> {
    let number = |o: &Output| match o {
        Output::Send(_, BlobMessage::Pin { number, .. }) => Some((true, number.count)),
        Output::Send(_, BlobMessage::Unpin { number, .. }) => Some((false, number.count)),
        _ => None,
    };
    out.iter().filter_map(number).collect()
}

/// A write that fails ends its own pin only: not that of another write
/// of the same blob, nor one the program made meanwhile or before.
#[test]
fn a_write_that_fails_takes_back_its_own_pin_only() {
    let hash = content().0.chunks()[0];
    let id = content().0.id();
    let is_pinned = |m: &Blobs| m.store().is_pinned(id);
    // Alone.
    let mut m = machine(1);
    write(&mut m);
    step(&mut m, written(1));
    step(&mut m, Input::Lost(hash));
    let out = step(&mut m, over(1));
    assert!(out.contains(&Output::WriteOver(1, false)), "{out:?}");
    assert_eq!(sent(&out), [(false, 1)]);
    assert!(!is_pinned(&m));
    // Another write stores the chunk again, and ends first or last.
    for first in [1, 2] {
        let mut m = machine(1);
        write(&mut m);
        step(&mut m, written(1));
        step(&mut m, written(2));
        step(&mut m, Input::Lost(hash));
        if first == 1 {
            let out = step(&mut m, over(1));
            assert!(out.contains(&Output::WriteOver(1, false)), "{out:?}");
        }
        step(&mut m, Input::Stored(hash));
        let out = step(&mut m, over(2));
        assert!(out.contains(&Output::WriteOver(2, true)), "{out:?}");
        if first == 2 {
            step(&mut m, Input::Lost(hash));
            let out = step(&mut m, over(1));
            assert!(out.contains(&Output::WriteOver(1, false)), "{out:?}");
        }
        assert!(is_pinned(&m), "write {first} ended first");
    }
    // The program pins the blob before the write, or within it.
    for before in [true, false] {
        let mut m = machine(1);
        write(&mut m);
        let inputs = if before {
            [pin(), written(1)]
        } else {
            [written(1), pin()]
        };
        for input in inputs {
            step(&mut m, input);
        }
        step(&mut m, Input::Lost(hash));
        assert_eq!(sent(&step(&mut m, over(1))), []);
        assert!(is_pinned(&m), "pinned before: {before}");
    }
}

/// An answer about an earlier pin neither confirms nor ends a later
/// one, and a replica that says it keeps a pin that ended is told.
#[test]
fn an_answer_counts_for_the_pin_it_names() {
    let id = content().0.id();
    let holder = || b"a".to_vec();
    let pinned = |n| {
        let number = number(n);
        let message = BlobMessage::Pinned {
            blob: id,
            holder: holder(),
            number,
        };
        Input::Receive(2, message)
    };
    let unpinned = |n| {
        let number = number(n);
        let message = BlobMessage::Unpinned {
            blob: id,
            holder: holder(),
            number,
        };
        Input::Receive(2, message)
    };
    let repair = |m: &mut Blobs| {
        let ticks = (0..REPAIR_TICKS).flat_map(|_| step(m, Input::Tick));
        sent(&ticks.collect::<Vec<_>>())
    };
    let mut m = machine(1);
    write(&mut m);
    assert_eq!(sent(&step(&mut m, pin())), [(true, 1)]);
    step(&mut m, pinned(1));
    let unpin = || Input::Unpin(id, holder());
    assert_eq!(sent(&step(&mut m, unpin())), [(false, 1)]);
    assert_eq!(sent(&step(&mut m, pin())), [(true, 2)]);
    step(&mut m, unpinned(1));
    step(&mut m, pinned(1));
    assert_eq!(repair(&mut m), [(true, 2)]);
    step(&mut m, pinned(2));
    assert_eq!(repair(&mut m), []);
    assert_eq!(sent(&step(&mut m, unpin())), [(false, 2)]);
    step(&mut m, unpinned(1));
    assert_eq!(repair(&mut m), [(false, 2)]);
    step(&mut m, unpinned(2));
    assert_eq!(repair(&mut m), []);
    // A pin that came late: the replica keeps what nobody wants.
    // It is told once, and this worker keeps nothing about it.
    assert_eq!(sent(&step(&mut m, pinned(2))), [(false, 2)]);
    assert!(m.mine.is_empty());
    assert_eq!(repair(&mut m), []);
}

#[test]
fn pins_that_could_not_be_written_are_given_again_at_the_next_repair() {
    let id = content().0.id();
    let mut m = machine(1);
    write(&mut m);
    step(&mut m, pin());
    assert_eq!(step(&mut m, Input::Unsaved(id)), []);
    assert_eq!(step(&mut m, Input::Unstored(id)), []);
    let mut again = Vec::new();
    for _ in 0..REPAIR_TICKS {
        again.extend(step(&mut m, Input::Tick));
    }
    again.retain(|o| *o != Output::Collect);
    assert!(matches!(again[0], Output::Store(h, _) if h == id.0));
    assert!(matches!(&again[1], Output::Persist(b, Some(_)) if *b == id));
}

#[test]
fn pieces_out_of_order_drop_the_item() {
    let mut m = machine(1);
    step(&mut m, pin());
    let hash = content().0.chunks()[0];
    let from = match m.store().item(&hash) {
        ItemState::Fetching { from, .. } => from,
        s => panic!("{s:?}"),
    };
    let piece = |offset, data: &[u8]| Input::Piece {
        from,
        hash,
        offset,
        size: 4,
        data: data.to_vec(),
    };
    assert_eq!(step(&mut m, piece(0, b"on")), []);
    assert_eq!(step(&mut m, piece(3, b" ")), []);
    assert_eq!(step(&mut m, piece(2, b"e ")), []);
    step(&mut m, piece(0, b"on"));
    let whole = vec![b"on".to_vec(), b"e ".to_vec()];
    assert_eq!(
        step(&mut m, piece(2, b"e ")),
        [Output::Arrived(from, hash, whole)]
    );
}

#[test]
fn a_start_removes_the_items_no_blob_uses() {
    let (manifest, chunks) = content();
    let mut items: BTreeSet<Hash> = chunks.iter().map(|c| chunk_hash(c)).collect();
    items.insert(manifest.id().0);
    let stray = chunk_hash(b"stray");
    items.insert(stray);
    let pins = Pins {
        pinners: vec![Pinner {
            worker: 2,
            holder: b"a".to_vec(),
            number: number(1),
        }],
        sources: vec![2],
        mine: Vec::new(),
    };
    let restored = Restored {
        items,
        pins: BTreeMap::from([(manifest.id(), (pins, Some(manifest.clone())))]),
    };
    let (m, removed) = Blobs::new(settings(1), restored);
    assert_eq!(removed, [Output::Remove(stray)]);
    assert!(m.store().is_complete(manifest.id()));
}

#[test]
fn the_blobs_machine_obeys_the_laws_of_state_machines() {
    let (manifest, chunks) = content();
    let id = manifest.id();
    let hash = manifest.chunks()[0];
    let mut inputs = vec![
        Input::View(vec![1, 2, 3]),
        pin(),
        Input::Read(id, None),
        Input::Unreachable(vec![2]),
    ];
    for from in [2, 3] {
        inputs.push(Input::Piece {
            from,
            hash,
            offset: 0,
            size: 4,
            data: chunks[0].clone(),
        });
        inputs.push(Input::Checked(from, hash, Checked::Chunk));
        inputs.push(Input::Receive(
            from,
            BlobMessage::Pinned {
                blob: id,
                holder: b"a".to_vec(),
                number: number(1),
            },
        ));
    }
    inputs.extend([
        Input::Stored(hash),
        Input::Continue,
        written(1),
        over(1),
        pin(),
        Input::Lost(hash),
        Input::Unsaved(id),
        Input::View(vec![1, 3]),
    ]);
    inputs.extend(std::iter::repeat_n(Input::Tick, 12));
    inputs.extend([Input::ReadOver(id), Input::Unpin(id, b"a".to_vec())]);
    for by in [2, 3] {
        inputs.push(Input::Receive(
            by,
            BlobMessage::Unpinned {
                blob: id,
                holder: b"a".to_vec(),
                number: number(1),
            },
        ));
    }
    inputs.extend(std::iter::repeat_n(Input::Tick, 12));
    inputs.push(Input::Collect);
    let build = || Blobs::new(settings(1), Restored::default()).0;
    law::determinism(build, &inputs).unwrap();
    law::whole_state(build(), &inputs).unwrap();
    let mut m = build();
    let out: Vec<Output> = inputs.into_iter().flat_map(|i| step(&mut m, i)).collect();
    assert!(out.contains(&Output::Persist(id, None)), "{out:?}");
    assert!(out.contains(&Output::Remove(hash)), "{out:?}");
}
