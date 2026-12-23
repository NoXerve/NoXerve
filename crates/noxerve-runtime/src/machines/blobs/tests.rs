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
fn pieces_out_of_order_fail_the_answer() {
    let mut m = machine(1);
    step(&mut m, pin());
    let hash = content().0.chunks()[0];
    let (from, first) = asked(&m, &hash);
    let piece = |request, offset, data: &[u8]| Input::Piece {
        from,
        hash,
        request,
        offset,
        size: 4,
        data: data.to_vec(),
    };
    assert_eq!(step(&mut m, piece(first, 0, b"on")), []);
    // Its only source sent it out of order: it is spent for the item.
    let out = step(&mut m, piece(first, 3, b" "));
    assert!(out.contains(&Output::Corrupt(from)), "{out:?}");
    assert!(
        out.iter()
            .any(|o| matches!(o, Output::Unavailable(h, _) if *h == hash)),
        "{out:?}"
    );
    assert_eq!(step(&mut m, piece(first, 2, b"e ")), []);
    // A read that waits for it has it asked for again, once the source's
    // back-off is over.
    step(&mut m, Input::Wait(hash));
    let again = (0..10).any(|_| {
        let out = step(&mut m, Input::Tick);
        (out.iter()).any(|o| {
            matches!(o, Output::Send(to, BlobMessage::Get { hash: h, .. })
            if (*to, *h) == (from, hash))
        })
    });
    assert!(again);
    let (_, second) = asked(&m, &hash);
    step(&mut m, piece(second, 0, b"on"));
    let whole = vec![b"on".to_vec(), b"e ".to_vec()];
    assert_eq!(
        step(&mut m, piece(second, 2, b"e ")),
        [Output::Arrived(from, hash, second, whole)]
    );
}

/// The source and the number of the request out for `hash`.
fn asked(m: &Blobs, hash: &Hash) -> (WorkerId, u64) {
    match m.store().item(hash) {
        ItemState::Fetching { from, request, .. } => (from, request),
        s => panic!("{s:?}"),
    }
}

/// A source asked twice for an item, as after its link closed, may answer
/// both requests at once: the pieces of each answer are kept apart, and
/// only those of the request out are taken.
#[test]
fn pieces_of_two_answers_from_one_source_are_kept_apart() {
    let mut m = machine(1);
    step(&mut m, pin());
    let hash = content().0.chunks()[0];
    let (from, first) = asked(&m, &hash);
    // The link closed: asked again of the same source, its only one.
    step(&mut m, Input::Closed(vec![from]));
    let (again, second) = asked(&m, &hash);
    assert_eq!(again, from);
    assert_ne!(first, second);
    let piece = |request, offset, data: &[u8]| Input::Piece {
        from,
        hash,
        request,
        offset,
        size: 4,
        data: data.to_vec(),
    };
    for input in [
        piece(second, 0, b"on"),
        piece(first, 0, b"on"),
        piece(first, 2, b"e "),
    ] {
        let out = step(&mut m, input);
        assert!(!out.contains(&Output::Corrupt(from)), "{out:?}");
        assert!(
            out.iter().all(|o| !matches!(o, Output::Arrived(..))),
            "{out:?}"
        );
    }
    let whole = vec![b"on".to_vec(), b"e ".to_vec()];
    assert_eq!(
        step(&mut m, piece(second, 2, b"e ")),
        [Output::Arrived(from, hash, second, whole)]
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
            request: 1,
            offset: 0,
            size: 4,
            data: chunks[0].clone(),
        });
        inputs.push(Input::Checked(from, hash, 1, Checked::Chunk));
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

/// Whether a message from the first worker to the second is held back.
type Held = Box<dyn Fn(WorkerId, WorkerId, &BlobMessage) -> bool>;

/// Machines of several workers, with the driver's storage: every message
/// is delivered at once, a `get` answered from the storage or with
/// `missing`, unless `held` holds it back.
struct Net {
    machines: BTreeMap<WorkerId, Blobs>,
    items: BTreeMap<WorkerId, BTreeMap<Hash, Vec<u8>>>,
    held: Held,
    unavailable: Vec<(WorkerId, Hash)>,
}

impl Net {
    fn new(
        members: &[WorkerId],
        held: impl Fn(WorkerId, WorkerId, &BlobMessage) -> bool + 'static,
    ) -> Self {
        let mut net = Net {
            machines: BTreeMap::new(),
            items: BTreeMap::new(),
            held: Box::new(held),
            unavailable: Vec::new(),
        };
        for &w in members {
            let mut m = Blobs::new(settings(w), Restored::default()).0;
            step(&mut m, Input::View(members.to_vec()));
            net.machines.insert(w, m);
            net.items.insert(w, BTreeMap::new());
        }
        net
    }

    /// Feeds `input` to worker `at`, and everything that follows.
    fn run(&mut self, at: WorkerId, input: Input) {
        let mut queue = std::collections::VecDeque::from([(at, input)]);
        while let Some((at, input)) = queue.pop_front() {
            let Some(m) = self.machines.get_mut(&at) else {
                continue;
            };
            for o in step(m, input) {
                match o {
                    Output::Store(hash, bytes) => {
                        self.items.get_mut(&at).unwrap().insert(hash, bytes);
                    }
                    Output::Send(to, message) if (self.held)(at, to, &message) => {}
                    Output::Send(to, BlobMessage::Get { hash, request }) => {
                        let answer = match self.items[&to].get(&hash) {
                            Some(bytes) => Input::Piece {
                                from: to,
                                hash,
                                request,
                                offset: 0,
                                size: bytes.len() as u64,
                                data: bytes.clone(),
                            },
                            None => {
                                let sources = self.machines[&to].named(&hash);
                                let missing = BlobMessage::Missing {
                                    hash,
                                    request,
                                    sources,
                                };
                                Input::Receive(to, missing)
                            }
                        };
                        queue.push_back((at, answer));
                    }
                    Output::Send(to, message) => queue.push_back((to, Input::Receive(at, message))),
                    Output::Arrived(from, hash, request, pieces) => {
                        let bytes = pieces.concat();
                        let item = Checked::of(&hash, &bytes);
                        if item != Checked::Corrupt {
                            self.items.get_mut(&at).unwrap().insert(hash, bytes);
                        }
                        queue.push_back((at, Input::Checked(from, hash, request, item)));
                    }
                    Output::Unavailable(hash, _) => self.unavailable.push((at, hash)),
                    _ => {}
                }
            }
        }
    }

    /// Worker `at` writes the content, as a put does.
    fn put(&mut self, at: WorkerId, write: u64) {
        let (manifest, chunks) = content();
        for (hash, bytes) in manifest.chunks().iter().zip(chunks) {
            self.items.get_mut(&at).unwrap().insert(*hash, bytes);
            self.run(at, Input::Stored(*hash));
        }
        let id = manifest.id();
        self.items
            .get_mut(&at)
            .unwrap()
            .insert(id.0, manifest.encode());
        self.run(at, Input::Stored(id.0));
        self.run(at, written(write));
    }
}

/// The workers a read asks first, by the ranking of the content's blob.
fn ranked(members: &[WorkerId]) -> Vec<WorkerId> {
    let s = settings(0);
    let view = View::new(0, members.iter().copied());
    place(
        &s.salt,
        &view,
        &s.domain,
        &content().0.id().0,
        s.replicas + SPARE,
    )
}

#[test]
fn a_read_right_after_a_put_finds_a_writer_it_did_not_rank() {
    // Seven workers: the replica set and the spares are four of them, and
    // the writer and the reader are two of the others. The replicas have
    // their pins and have not pulled a thing: what they ask for is held
    // back. Their `missing` names the writer, which the reader asks next.
    let members: Vec<WorkerId> = (1..=7).collect();
    let first = ranked(&members);
    let mut others = members.iter().copied().filter(|w| !first.contains(w));
    let (writer, reader) = (others.next().unwrap(), others.next().unwrap());
    let mut net = Net::new(&members, move |from, _, m| {
        matches!(m, BlobMessage::Get { .. }) && from != reader
    });
    let id = content().0.id();
    net.put(writer, 1);
    // The put returns: every replica confirmed its pin.
    assert_eq!(net.machines[&writer].placed(1), Some(true));
    net.run(writer, over(1));
    net.run(reader, Input::Read(id, None));
    net.run(reader, Input::Wait(id.0));
    assert_eq!(net.unavailable, []);
    let r = &net.machines[&reader];
    assert!(r.store().is_complete(id), "no tick passed, and it is whole");
    // The replicas have the chunk list from the pin, and no chunk.
    let chunks = content().0.chunks().to_vec();
    for w in r.replica_set(id) {
        assert!(chunks.iter().all(|h| !net.items[&w].contains_key(h)));
    }
}

#[test]
fn replicas_that_name_each_other_end_a_read_at_once() {
    // The writer is gone before either replica holds a chunk: the
    // replicas, the spares and the writer are each asked once, and the
    // read ends without a tick.
    let members: Vec<WorkerId> = (1..=7).collect();
    let first = ranked(&members);
    let mut others = members.iter().copied().filter(|w| !first.contains(w));
    let (writer, reader) = (others.next().unwrap(), others.next().unwrap());
    let mut net = Net::new(&members, |_, _, m| matches!(m, BlobMessage::Get { .. }));
    let id = content().0.id();
    net.put(writer, 1);
    net.run(writer, over(1));
    net.machines.remove(&writer);
    net.held = Box::new(move |_, to, m| to == writer && matches!(m, BlobMessage::Get { .. }));
    net.run(reader, Input::Read(id, None));
    net.run(reader, Input::Wait(id.0));
    // The replicas gave the chunk list from their pins. Every chunk waits
    // for the writer alone, until it cannot be reached: a request to it
    // cannot be sent.
    assert_eq!(net.unavailable, []);
    net.run(reader, Input::Unreachable(vec![writer]));
    let first = content().0.chunks()[0];
    assert!(
        net.unavailable.contains(&(reader, first)),
        "{:?}",
        net.unavailable
    );
}

#[test]
fn a_write_is_placed_once_each_replica_confirmed_or_was_lost() {
    let members: Vec<WorkerId> = (1..=7).collect();
    let id = content().0.id();
    let first = ranked(&members);
    let writer = *members.iter().find(|w| !first.contains(w)).unwrap();
    let set: Vec<WorkerId> = first[..2].to_vec();
    // No replica takes it: one is lost, the other declares no such blob
    // object. The blob is on the writer only.
    let mut m = Blobs::new(settings(writer), Restored::default()).0;
    step(&mut m, Input::View(members.clone()));
    write(&mut m);
    step(&mut m, Input::Stored(id.0));
    step(&mut m, written(1));
    assert_eq!(m.placed(1), None);
    step(&mut m, Input::Unreachable(vec![set[0]]));
    assert_eq!(m.placed(1), None);
    // A `missing` for the blob id that answers a `get` says nothing of
    // the pin.
    let lacks = BlobMessage::Missing {
        hash: id.0,
        request: 7,
        sources: Vec::new(),
    };
    step(&mut m, Input::Receive(set[1], lacks));
    assert_eq!(m.placed(1), None);
    let sources = Vec::new();
    let missing = BlobMessage::Missing {
        hash: id.0,
        request: 0,
        sources,
    };
    let out = step(&mut m, Input::Receive(set[1], missing));
    assert!(out.contains(&Output::Changed));
    assert_eq!(m.placed(1), Some(false));
    // One confirms and the other is lost.
    let mut m = Blobs::new(settings(writer), Restored::default()).0;
    step(&mut m, Input::View(members.clone()));
    write(&mut m);
    step(&mut m, Input::Stored(id.0));
    let out = step(&mut m, written(1));
    let number = out.iter().find_map(|o| match o {
        Output::Send(_, BlobMessage::Pin { number, .. }) => Some(*number),
        _ => None,
    });
    let pinned = BlobMessage::Pinned {
        blob: id,
        holder: b"a".to_vec(),
        number: number.expect("a pin went out"),
    };
    step(&mut m, Input::Receive(set[0], pinned));
    assert_eq!(m.placed(1), None);
    step(&mut m, Input::Unreachable(vec![set[1]]));
    assert_eq!(m.placed(1), Some(true));
    // A worker alone keeps it on itself only.
    let mut m = Blobs::new(settings(1), Restored::default()).0;
    write(&mut m);
    step(&mut m, Input::Stored(id.0));
    let out = step(&mut m, written(1));
    assert!(out.contains(&Output::Changed));
    assert_eq!(m.placed(1), Some(false));
}

/// The pins a step sent, by receiver.
fn pinned_to(out: &[Output]) -> Vec<WorkerId> {
    let to = |o: &Output| match o {
        Output::Send(to, BlobMessage::Pin { .. }) => Some(*to),
        _ => None,
    };
    out.iter().filter_map(to).collect()
}

#[test]
fn a_write_waits_only_for_the_members_still_in_its_set() {
    // The set of the first view is `b` and `c`; `d` joins and ranks above
    // `c`. The pin to `c` never came, and nothing would send it again:
    // the write waits for `b` alone.
    let members: Vec<WorkerId> = (1..=7).collect();
    let ranks = ranked(&members);
    let (d, b, c) = (ranks[0], ranks[1], ranks[2]);
    let writer = *members.iter().find(|w| !ranks.contains(w)).unwrap();
    let before: Vec<WorkerId> = members.iter().copied().filter(|&w| w != d).collect();
    let id = content().0.id();
    let mut m = Blobs::new(settings(writer), Restored::default()).0;
    step(&mut m, Input::View(before));
    write(&mut m);
    step(&mut m, Input::Stored(id.0));
    let out = step(&mut m, written(1));
    let mut to = pinned_to(&out);
    to.sort();
    assert_eq!(to, [b.min(c), b.max(c)]);
    let number = out.iter().find_map(|o| match o {
        Output::Send(_, BlobMessage::Pin { number, .. }) => Some(*number),
        _ => None,
    });
    let number = number.expect("a pin went out");
    let pinned = BlobMessage::Pinned {
        blob: id,
        holder: b"a".to_vec(),
        number,
    };
    step(&mut m, Input::Receive(b, pinned));
    assert_eq!(m.placed(1), None, "it waits for c");
    let out = step(&mut m, Input::View(members));
    assert!(!pinned_to(&out).contains(&c), "c left the set");
    assert!(out.contains(&Output::Changed));
    assert_eq!(m.placed(1), Some(true));
}

#[test]
fn a_closed_link_sends_again_the_pins_not_confirmed_over_it() {
    let members: Vec<WorkerId> = (1..=7).collect();
    let ranks = ranked(&members);
    let writer = *members.iter().find(|w| !ranks.contains(w)).unwrap();
    let id = content().0.id();
    let mut m = Blobs::new(settings(writer), Restored::default()).0;
    step(&mut m, Input::View(members));
    write(&mut m);
    step(&mut m, Input::Stored(id.0));
    let out = step(&mut m, written(1));
    let set = pinned_to(&out);
    let (b, c) = (set[0], set[1]);
    let out = step(&mut m, Input::Closed(vec![b]));
    assert_eq!(pinned_to(&out), [b], "only the pin to b may be lost");
    let number = out.iter().find_map(|o| match o {
        Output::Send(_, BlobMessage::Pin { number, .. }) => Some(*number),
        _ => None,
    });
    let pinned = BlobMessage::Pinned {
        blob: id,
        holder: b"a".to_vec(),
        number: number.expect("the pin went again"),
    };
    step(&mut m, Input::Receive(b, pinned));
    assert!(pinned_to(&step(&mut m, Input::Closed(vec![b]))).is_empty());
    assert_eq!(pinned_to(&step(&mut m, Input::Closed(vec![c]))), [c]);
}
