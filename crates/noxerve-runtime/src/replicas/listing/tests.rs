#![allow(clippy::disallowed_methods)]

use noxerve_machine::Machine;

use super::*;
use crate::machines::pins::Pins;

/// A start that no longer declares an object finds the pins that the
/// start before it stored, and fails on one it cannot read.
#[tokio::test]
async fn the_pins_of_an_object_no_longer_declared_are_found() {
    let temp = tempfile::tempdir().unwrap();
    let data = StoragePath::files(temp.path());
    let declared = BTreeMap::from([("r".to_string(), StateKind::Register)]);
    let before = Replicas::new(1, 1, declared);
    before.open_dir(&data, false).unwrap();
    let driver = Driver::os(Arc::new(noxerve_net::PeerKey::generate().unwrap()));
    let query = Request::Query {
        id: RequestId::default(),
        epoch: 0,
    };
    let k = ("r".to_string(), b"key".to_vec());
    let set = [1, 2, 3];
    before.decide(&driver, &k, 2, &set, query).await.unwrap();
    crate::hold::store_voter(&data, "h", 1, &[1, 4, 5], 2);

    let registers = data.join("registers");
    let read = |name: &str, after: Option<&[u8]>| {
        let none = crate::machines::pins::tree_of([]);
        let mut part = Part::new(
            1,
            2,
            true,
            &none,
            after.map(|k| (Object::Register(name.to_string()), k.to_vec())),
            PART,
        );
        stored_register(&registers, name, after, &mut part).map(|()| object_pins(part.into_pins()))
    };
    let pins = read("r", None).unwrap();
    let [ObjectPins::Register { name, keys }] = &pins[..] else {
        panic!("{pins:?}");
    };
    assert_eq!((name.as_str(), keys.len()), ("r", 1));
    assert_eq!(
        (&keys[0].key[..], &keys[0].set[..]),
        (&b"key"[..], &set[..])
    );
    assert_eq!(read("r", Some(b"key")).unwrap(), []);
    let voters = stored_hold(&registers, "h").unwrap().map(|p| p.set);
    assert_eq!(voters, Some(vec![1, 4, 5]));
    assert_eq!(read("none", None).unwrap(), []);
    assert_eq!(stored_hold(&registers, "none").unwrap(), None);

    let file = registers.join(hex(b"r")).join(hex(b"key"));
    file.write(b"not a record").unwrap();
    assert!(read("r", None).is_err());
}

/// The frames of one join, both ways, and their bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Cost {
    frames: u64,
    bytes: u64,
}

/// A group of `n` workers at rest, whose `objects` registers and holds, half
/// of each, are pinned to three workers each, and `keys` pins in each
/// register. Worker `n` joins. Every frame is encoded as it goes out.
fn join(n: usize, objects: usize, keys: usize) -> Cost {
    let id = |i: usize| (1 << 63) | (i as u64 + 1) << 32;
    let group: Vec<WorkerId> = (0..n).map(id).collect();
    let me = id(n);
    let set = |i: usize| {
        let of: BTreeSet<_> = (0..3).map(|j| id((i + j) % n)).collect();
        of.into_iter().collect::<Vec<_>>()
    };
    let names = |of: &str| (0..objects / 2).map(|i| format!("{of}-{i:04}")).collect();
    let declared = Objects {
        registers: names("register"),
        holds: names("hold"),
    };
    // The workers know of the same ones: one machine answers for all.
    let mut other = Pins::new(id(0), 7);
    other.step(pins::Input::View(group.clone()), &mut Vec::new());
    other.step(pins::Input::Asked(me), &mut Vec::new());
    let mut m = Pins::new(me, 7);
    m.restore([], true);
    let mut out = Vec::new();
    let members = group.clone();
    m.step(
        pins::Input::CatchUp {
            declares: true,
            members,
            lost: false,
        },
        &mut out,
    );
    m.step(pins::Input::Complete, &mut out);
    let mut cost = Cost {
        frames: 0,
        bytes: 0,
    };
    let mut send = |m: PinsMessage| {
        cost.frames += 1;
        let frame = wire::encode(&Frame::Pins(m)).unwrap();
        cost.bytes += frame.len() as u64;
        match wire::decode(&frame).unwrap() {
            Frame::Pins(m) => m,
            f => panic!("{f:?}"),
        }
    };
    let mut learned = None;
    while let Some(o) = out.pop() {
        let input = match o {
            pins::Output::Ask { id, to, after, all } => {
                assert_eq!((&after, all), (&None, false), "each is asked once");
                send(declared.query(id, false, after, all, None));
                let view = crate::machines::pins::tree_of(group.iter().copied());
                let mut part = Part::new(to, me, false, &view, None, PART);
                let mut at = 0;
                for name in &declared.registers {
                    for k in 0..keys {
                        let pin = KeyPin {
                            key: format!("key-{k:06}").into_bytes(),
                            set: set(at),
                            from: Vec::new(),
                            sealed: Vec::new(),
                            unsure: None,
                        };
                        assert!(add_key(&mut part, name, pin));
                        at += 1;
                    }
                }
                for name in &declared.holds {
                    assert!(add_hold(&mut part, name, PinnedSet::first(set(at))));
                    at += 1;
                }
                let knows = other.digests(me, crate::machines::pins::loss_tree_of([]).digest());
                match send(answer_of(part, id, None, knows, false, None)) {
                    PinsMessage::Answer {
                        id, pins, knows, ..
                    } => pins::Input::Listed {
                        id,
                        from: to,
                        start: 1,
                        after: None,
                        pins: pins_of(pins, None).unwrap(),
                        more: false,
                        knows: digests(knows).unwrap(),
                        complete: true,
                        lost: false,
                    },
                    a => panic!("{a:?}"),
                }
            }
            pins::Output::AskWorkers {
                id,
                to,
                universe,
                view,
                losses,
            } => {
                assert_eq!(losses, None, "nobody lost its state");
                let PinsMessage::WorkersQuery { universe, view, .. } =
                    send(workers_query(id, universe, view, None))
                else {
                    panic!("a workers-query");
                };
                let asked = |a: Option<RangesAsked>| a.map(|a| asked_of(a).unwrap());
                let (universe, view) = (asked(universe), asked(view));
                let named = |list, a: Option<Asked>| {
                    a.map(|a| named_wire(other.ranges(list, me, &a), |w| w))
                };
                match send(PinsMessage::Workers {
                    id,
                    universe: named(List::Universe, universe),
                    view: named(List::View, view),
                    losses: None,
                }) {
                    PinsMessage::Workers {
                        id, universe, view, ..
                    } => pins::Input::Workers {
                        id,
                        from: to,
                        universe: universe.map(|r| ranges_from_wire(r, |w| w).unwrap()),
                        view: view.map(|r| ranges_from_wire(r, |w| w).unwrap()),
                        losses: None,
                    },
                    a => panic!("{a:?}"),
                }
            }
            pins::Output::Learned(sets) => {
                learned = Some(sets);
                continue;
            }
            _ => continue,
        };
        m.step(input, &mut out);
    }
    // The newcomer knows the set of every key and hold.
    let learned = learned.expect("every worker answered");
    assert_eq!(learned.len(), declared.registers.len() * keys);
    for (at, l) in learned.values().enumerate() {
        assert_eq!(l.pin.set, set(at));
    }
    for (i, name) in declared.holds.iter().enumerate() {
        let voters = m.hold_set(name, |_| true).map(|p| p.set);
        assert_eq!(voters, Some(set(learned.len() + i)));
    }
    cost
}

/// A join costs one question and one answer per worker, whatever the number
/// of objects. An object costs no more among many workers than if each of
/// its replicas and voters named each pin by itself.
#[test]
fn the_bytes_of_an_object_do_not_grow_with_the_members() {
    const KEYS: usize = 10;
    let set = vec![u64::MAX; 3];
    let key = ObjectPins::Register {
        name: "register-0000".into(),
        keys: vec![KeyPin {
            key: b"key-000000".to_vec(),
            set: set.clone(),
            from: Vec::new(),
            sealed: Vec::new(),
            unsure: None,
        }],
    };
    let hold = ObjectPins::Hold {
        name: "hold-0000".into(),
        voters: set,
        from: Vec::new(),
        pinned: true,
        unsure: None,
    };
    let of = |p: &ObjectPins| 3 * wire::to_cbor(p).len() as u64;
    // Half of the objects are registers, and half are holds.
    let most = (KEYS as u64 * of(&key) + of(&hold)) / 2;
    for n in [3, 30, 300] {
        let (some, more) = (join(n, 20, KEYS), join(n, 60, KEYS));
        assert_eq!(some.frames, more.frames, "{n} members");
        assert_eq!(some.frames, 2 * n as u64, "{n} members at rest");
        // The length of an array takes up to 8 bytes more.
        let per_object = (more.bytes - some.bytes) / 40;
        assert!(per_object <= most + 1, "{n} members: {per_object} > {most}");
    }
}

/// What one join costs is what the table "What a join costs" in
/// replication.md says, within its rounding: two frames for each worker,
/// and the bytes within a tenth of the table's.
#[test]
fn the_cost_of_a_join_is_as_the_table_says() {
    let table = [
        (3, 900, 148_000),
        (30, 5_000, 161_000),
        (300, 46_000, 230_000),
    ];
    for (n, few, many) in table {
        for ((objects, keys), bytes) in [((2, 1), few), ((20, 100), many)] {
            let cost = join(n, objects, keys);
            assert_eq!(cost.frames, 2 * n as u64, "{n} members");
            let (least, most) = (bytes * 9 / 10, bytes * 11 / 10);
            let within = (least..=most).contains(&cost.bytes);
            assert!(
                within,
                "{n} members, {objects} objects, {keys} keys: {cost:?}"
            );
        }
    }
}
