//! The frames of a catch-up.

use noxerve_runtime::replication::sets::digest_names;
use noxerve_runtime::replication::tree::Tree;
use noxerve_runtime::wire::{
    Frame, KeyPin, Knows, NodeWorkers, ObjectPins, PinPlace, PinsMessage, RangePart, RangesAsked,
    RangesNamed, Recovered, WorkersRange,
};

/// The digest of a list of workers (protocol.md, section 9.5, digests).
fn workers(list: &[u64]) -> Vec<u8> {
    Tree::of("noxerve 2026 worker tree", list.iter().copied())
        .digest()
        .to_vec()
}

/// A worker that knows 10, 20, 30 and 40, with 10, 20 and 30 in its view,
/// and one loss of state, says so to worker 20.
fn knows() -> Knows {
    Knows {
        universe: workers(&[10, 20, 30, 40]),
        view: workers(&[10, 20, 30]),
        losses: Tree::of("noxerve 2026 worker tree", [(20u64, 4u64)])
            .digest()
            .to_vec(),
    }
}

/// The register object `counter` and the hold `leader`.
fn objects() -> Vec<u8> {
    digest_names(&["counter".into()], &["leader".into()]).to_vec()
}

pub fn frames() -> Vec<(&'static str, Frame)> {
    let at = |name: &str, key: &[u8]| PinPlace::Register {
        name: name.to_string(),
        key: key.to_vec(),
    };
    [
        (
            "pins query of a worker that lost its state",
            PinsMessage::Query {
                id: 7,
                objects: objects(),
                registers: vec![],
                holds: vec![],
                after: None,
                all: false,
                lost: Some(4),
            },
        ),
        (
            "pins objects query: which objects are these",
            PinsMessage::ObjectsQuery { id: 7 },
        ),
        (
            "pins query that names the objects",
            PinsMessage::Query {
                id: 7,
                objects: objects(),
                registers: vec!["counter".into()],
                holds: vec!["leader".into()],
                after: None,
                all: false,
                lost: Some(4),
            },
        ),
        (
            "pins answer: the first part",
            PinsMessage::Answer {
                id: 7,
                after: None,
                pins: vec![ObjectPins::Register {
                    name: "counter".into(),
                    keys: vec![KeyPin {
                        key: b"k".to_vec(),
                        set: vec![10],
                        from: Vec::new(),
                        sealed: vec![10, 20, 30],
                        unsure: None,
                    }],
                }],
                more: true,
                knows: knows(),
                complete: false,
                lost: false,
                nearby: None,
            },
        ),
        (
            "pins query for what follows",
            PinsMessage::Query {
                id: 7,
                objects: objects(),
                registers: vec![],
                holds: vec![],
                after: Some(at("counter", b"k")),
                all: true,
                lost: Some(4),
            },
        ),
        (
            "pins answer: the last part",
            PinsMessage::Answer {
                id: 7,
                after: Some(at("counter", b"k")),
                pins: vec![
                    ObjectPins::Register {
                        name: "counter".into(),
                        keys: vec![KeyPin {
                            key: b"n".to_vec(),
                            set: vec![10, 20, 30],
                            from: vec![10],
                            sealed: Vec::new(),
                            unsure: None,
                        }],
                    },
                    ObjectPins::Hold {
                        name: "leader".into(),
                        voters: vec![10, 20, 30],
                        from: vec![10],
                        pinned: true,
                        unsure: None,
                    },
                ],
                more: false,
                knows: knows(),
                complete: true,
                lost: false,
                nearby: None,
            },
        ),
        (
            "pins answer of a worker that cannot tell its sets yet",
            PinsMessage::Answer {
                id: 7,
                after: None,
                pins: vec![
                    ObjectPins::Register {
                        name: "counter".into(),
                        keys: vec![KeyPin {
                            key: b"k".to_vec(),
                            set: vec![10, 20, 30],
                            from: Vec::new(),
                            sealed: Vec::new(),
                            unsure: Some(vec![vec![20, 30, 40]]),
                        }],
                    },
                    ObjectPins::Hold {
                        name: "leader".into(),
                        voters: vec![10, 20, 30],
                        from: Vec::new(),
                        pinned: false,
                        unsure: Some(Vec::new()),
                    },
                ],
                more: false,
                knows: knows(),
                complete: true,
                lost: false,
                nearby: None,
            },
        ),
        (
            "pins answer that names the workers seen on the sender's node",
            PinsMessage::Answer {
                id: 7,
                after: None,
                pins: Vec::new(),
                more: false,
                knows: knows(),
                complete: true,
                lost: false,
                nearby: Some(NodeWorkers {
                    node: "rack-1".into(),
                    workers: vec![10, 30],
                }),
            },
        ),
        (
            "pins answer of a worker that lost its state too",
            PinsMessage::Answer {
                id: 7,
                after: Some(PinPlace::Hold {
                    name: "leader".into(),
                }),
                pins: Vec::new(),
                more: false,
                knows: knows(),
                complete: false,
                lost: true,
                nearby: None,
            },
        ),
        (
            "pins workers-query",
            PinsMessage::WorkersQuery {
                id: 7,
                universe: Some(RangesAsked {
                    of: vec![0x5a; 16],
                    ranges: vec![
                        WorkersRange {
                            bits: 0,
                            path: Vec::new(),
                        },
                        WorkersRange {
                            bits: 3,
                            path: vec![0xa0],
                        },
                    ],
                }),
                view: None,
                losses: Some(RangesAsked {
                    of: vec![0x5c; 16],
                    ranges: vec![WorkersRange {
                        bits: 0,
                        path: Vec::new(),
                    }],
                }),
            },
        ),
        (
            "pins workers",
            PinsMessage::Workers {
                id: 7,
                universe: Some(RangesNamed {
                    of: vec![0x5a; 16],
                    now: vec![0x5b; 16],
                    parts: vec![
                        RangePart::Split {
                            range: WorkersRange {
                                bits: 0,
                                path: Vec::new(),
                            },
                            common: WorkersRange {
                                bits: 1,
                                path: vec![0x00],
                            },
                            low: vec![0x11; 16],
                            high: vec![0x22; 16],
                        },
                        RangePart::Workers {
                            range: WorkersRange {
                                bits: 3,
                                path: vec![0xa0],
                            },
                            workers: vec![10, 20, 30, 40],
                        },
                    ],
                }),
                view: None,
                losses: Some(RangesNamed {
                    of: vec![0x5c; 16],
                    now: vec![0x5c; 16],
                    parts: vec![RangePart::Workers {
                        range: WorkersRange {
                            bits: 0,
                            path: Vec::new(),
                        },
                        workers: vec![Recovered {
                            worker: 20,
                            incarnation: 4,
                        }],
                    }],
                }),
            },
        ),
    ]
    .map(|(name, message)| (name, Frame::Pins(message)))
    .into()
}
