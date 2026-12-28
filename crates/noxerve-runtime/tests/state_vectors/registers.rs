//! The frames of `register` and `epoch` objects.

use super::*;

pub(super) fn frames() -> Vec<(&'static str, Frame)> {
    vec![
        (
            "register-request store of a compare-and-set, with its replica set and lineage",
            state(
                "counter",
                StateMessage::RegisterRequest {
                    key: b"k".to_vec(),
                    set: vec![10, 20, 30],
                    request: RegisterRequest::Store {
                        id: ID,
                        epoch: 4,
                        tag: RegisterTag {
                            epoch: 4,
                            sequence: 2,
                            writer: 10,
                            incarnation: 7,
                            op: 3,
                        },
                        value: Some(vec![1, 2]),
                        lineage: vec![
                            RegisterTag {
                                epoch: 4,
                                sequence: 2,
                                writer: 10,
                                incarnation: 7,
                                op: 3,
                            },
                            RegisterTag {
                                epoch: 4,
                                sequence: 1,
                                writer: 20,
                                incarnation: 1,
                                op: 1,
                            },
                        ],
                    },
                },
            ),
        ),
        (
            "register-request recover",
            state(
                "counter",
                StateMessage::RegisterRequest {
                    key: b"k".to_vec(),
                    set: vec![10, 20, 30],
                    request: RegisterRequest::Recover { id: ID },
                },
            ),
        ),
        (
            "register-request finished: a notice that a round is over, not answered",
            state(
                "counter",
                StateMessage::RegisterRequest {
                    key: b"k".to_vec(),
                    set: vec![10, 20, 30],
                    request: RegisterRequest::Finished {
                        id: ID,
                        ballot: RegisterTag {
                            epoch: 4,
                            sequence: 3,
                            writer: 20,
                            incarnation: 1,
                            op: 2,
                        },
                    },
                },
            ),
        ),
        (
            "register-reply query naming a round said to be over",
            state(
                "counter",
                StateMessage::RegisterReply {
                    key: b"k".to_vec(),
                    reply: RegisterReply {
                        id: ID,
                        incarnation: 2,
                        recovered: Vec::new(),
                        from: Vec::new(),
                        answer: RegisterAnswer::Query {
                            tag: RegisterTag {
                                epoch: 4,
                                sequence: 1,
                                writer: 20,
                                incarnation: 1,
                                op: 1,
                            },
                            value: Some(vec![1]),
                            lineage: Vec::new(),
                            adopted: false,
                            promised: RegisterTag {
                                epoch: 4,
                                sequence: 3,
                                writer: 20,
                                incarnation: 1,
                                op: 2,
                            },
                            finished: RegisterTag {
                                epoch: 4,
                                sequence: 3,
                                writer: 20,
                                incarnation: 1,
                                op: 2,
                            },
                        },
                    },
                },
            ),
        ),
        (
            "register-reply fenced",
            state(
                "counter",
                StateMessage::RegisterReply {
                    key: b"k".to_vec(),
                    reply: RegisterReply {
                        id: ID,
                        incarnation: 2,
                        recovered: Vec::new(),
                        from: Vec::new(),
                        answer: RegisterAnswer::Fenced { epoch: 5 },
                    },
                },
            ),
        ),
        (
            "register-reply pinned to another set, naming a recovery",
            state(
                "counter",
                StateMessage::RegisterReply {
                    key: b"k".to_vec(),
                    reply: RegisterReply {
                        id: ID,
                        incarnation: 2,
                        recovered: vec![Recovered {
                            worker: 30,
                            incarnation: 9,
                        }],
                        from: Vec::new(),
                        answer: RegisterAnswer::Pinned {
                            set: vec![10, 20, 30],
                        },
                    },
                },
            ),
        ),
        (
            "register-request freeze of a growth from one replica to three",
            state(
                "counter",
                StateMessage::RegisterRequest {
                    key: b"k".to_vec(),
                    set: vec![10],
                    request: RegisterRequest::Freeze {
                        id: ID,
                        epoch: 4,
                        ballot: tag(4, 3, 20),
                        to: vec![10, 20, 30],
                    },
                },
            ),
        ),
        (
            "register-request seal of a growth, under the value's own tag",
            state(
                "counter",
                StateMessage::RegisterRequest {
                    key: b"k".to_vec(),
                    set: vec![10],
                    request: RegisterRequest::Seal {
                        id: ID,
                        epoch: 4,
                        ballot: tag(4, 3, 20),
                        to: vec![10, 20, 30],
                        tag: tag(4, 2, 10),
                        value: Some(vec![1, 2]),
                        lineage: vec![tag(4, 2, 10)],
                    },
                },
            ),
        ),
        (
            "register-request install on the grown set",
            state(
                "counter",
                StateMessage::RegisterRequest {
                    key: b"k".to_vec(),
                    set: vec![10, 20, 30],
                    request: RegisterRequest::Install {
                        id: ID,
                        epoch: 4,
                        tag: tag(4, 2, 10),
                        value: Some(vec![1, 2]),
                        lineage: vec![tag(4, 2, 10)],
                        adopted: false,
                        from: vec![10],
                    },
                },
            ),
        ),
        (
            "register-reply query under a promise, in a set that grew",
            state(
                "counter",
                StateMessage::RegisterReply {
                    key: b"k".to_vec(),
                    reply: RegisterReply {
                        id: ID,
                        incarnation: 2,
                        recovered: Vec::new(),
                        from: vec![10, 20],
                        answer: RegisterAnswer::Query {
                            tag: tag(4, 2, 10),
                            value: Some(vec![1, 2]),
                            lineage: vec![tag(4, 2, 10)],
                            adopted: false,
                            promised: tag(4, 3, 20),
                            finished: RegisterTag::default(),
                        },
                    },
                },
            ),
        ),
        (
            "register-reply record of a replica that sealed a growth",
            state(
                "counter",
                StateMessage::RegisterReply {
                    key: b"k".to_vec(),
                    reply: RegisterReply {
                        id: ID,
                        incarnation: 2,
                        recovered: vec![Recovered {
                            worker: 20,
                            incarnation: 9,
                        }],
                        from: vec![10],
                        answer: RegisterAnswer::Record {
                            unresolved: false,
                            record: Box::new(RegisterRecord {
                                epoch: 4,
                                promised: tag(4, 3, 20),
                                tag: tag(4, 2, 10),
                                value: Some(vec![1, 2]),
                                lineage: vec![tag(4, 2, 10)],
                                adopted: false,
                                set: vec![10, 20],
                                from: vec![10],
                                awaiting: false,
                                moving: vec![10, 20, 30],
                                sealed: Some(RegisterSeal {
                                    ballot: tag(4, 3, 20),
                                    to: vec![10, 20, 30],
                                    tag: tag(4, 2, 10),
                                    value: Some(vec![1, 2]),
                                    lineage: vec![tag(4, 2, 10)],
                                    adopted: false,
                                }),
                            }),
                        },
                    },
                },
            ),
        ),
        (
            "register-reply record of a replica that recovers itself, and learned a set",
            state(
                "counter",
                StateMessage::RegisterReply {
                    key: b"k".to_vec(),
                    reply: RegisterReply {
                        id: ID,
                        incarnation: 2,
                        recovered: Vec::new(),
                        from: Vec::new(),
                        answer: RegisterAnswer::Record {
                            unresolved: true,
                            record: Box::new(RegisterRecord {
                                set: vec![10, 20],
                                from: vec![10],
                                ..RegisterRecord::default()
                            }),
                        },
                    },
                },
            ),
        ),
        (
            "register-reply moving",
            state(
                "counter",
                StateMessage::RegisterReply {
                    key: b"k".to_vec(),
                    reply: RegisterReply {
                        id: ID,
                        incarnation: 2,
                        recovered: Vec::new(),
                        from: Vec::new(),
                        answer: RegisterAnswer::Moving {
                            to: vec![10, 20, 30],
                        },
                    },
                },
            ),
        ),
        (
            "register-reply sealed, from a replica that copied the seal",
            state(
                "counter",
                StateMessage::RegisterReply {
                    key: b"k".to_vec(),
                    reply: RegisterReply {
                        id: ID,
                        incarnation: 2,
                        recovered: Vec::new(),
                        from: Vec::new(),
                        answer: RegisterAnswer::Sealed {
                            ballot: tag(4, 3, 20),
                            promised: tag(4, 5, 30),
                            to: vec![10, 20, 30],
                            tag: tag(4, 2, 10),
                            value: Some(vec![1, 2]),
                            lineage: vec![tag(4, 2, 10)],
                            adopted: true,
                        },
                    },
                },
            ),
        ),
        (
            "register-reply awaiting",
            state(
                "counter",
                StateMessage::RegisterReply {
                    key: b"k".to_vec(),
                    reply: RegisterReply {
                        id: ID,
                        incarnation: 2,
                        recovered: Vec::new(),
                        from: Vec::new(),
                        answer: RegisterAnswer::Awaiting {},
                    },
                },
            ),
        ),
        (
            "register-reply recovering",
            state(
                "counter",
                StateMessage::RegisterReply {
                    key: b"k".to_vec(),
                    reply: RegisterReply {
                        id: ID,
                        incarnation: 3,
                        recovered: Vec::new(),
                        from: Vec::new(),
                        answer: RegisterAnswer::Recovering {},
                    },
                },
            ),
        ),
        (
            "register-requests of a worker that leaves: queries of two keys",
            state(
                "counter",
                StateMessage::RegisterRequests(
                    [b"j", b"k"]
                        .map(|key| RegisterBatched {
                            key: key.to_vec(),
                            set: vec![10, 20, 30],
                            request: RegisterRequest::Query { id: ID, epoch: 4 },
                        })
                        .to_vec(),
                ),
            ),
        ),
        (
            "register-replies to a worker that leaves: fenced for one key, recovering for the other",
            state(
                "counter",
                StateMessage::RegisterReplies(vec![
                    RegisterAnswered {
                        key: b"j".to_vec(),
                        reply: RegisterReply {
                            id: ID,
                            incarnation: 2,
                            recovered: Vec::new(),
                            from: Vec::new(),
                            answer: RegisterAnswer::Fenced { epoch: 5 },
                        },
                    },
                    RegisterAnswered {
                        key: b"k".to_vec(),
                        reply: RegisterReply {
                            id: ID,
                            incarnation: 3,
                            recovered: Vec::new(),
                            from: Vec::new(),
                            answer: RegisterAnswer::Recovering {},
                        },
                    },
                ]),
            ),
        ),
        (
            "epoch-request store under a compare-and-set's ballot",
            state(
                "counter",
                StateMessage::EpochRequest {
                    key: b"k".to_vec(),
                    request: EpochRequest::Store {
                        id: ID,
                        epoch: epoch(4, 10, 7),
                        ballot: epoch(5, 20, 1),
                    },
                    set: vec![10, 20, 30],
                },
            ),
        ),
        (
            "epoch-request prepare",
            state(
                "counter",
                StateMessage::EpochRequest {
                    key: b"k".to_vec(),
                    request: EpochRequest::Prepare {
                        id: ID,
                        ballot: epoch(6, 20, 1),
                        since: 4,
                        bids: 2,
                    },
                    set: vec![10, 20, 30],
                },
            ),
        ),
        (
            "epoch-request recover",
            state(
                "counter",
                StateMessage::EpochRequest {
                    key: b"k".to_vec(),
                    request: EpochRequest::Recover { id: ID },
                    set: vec![10, 20, 30],
                },
            ),
        ),
        (
            "epoch-reply query naming a recovery",
            state(
                "counter",
                StateMessage::EpochReply {
                    key: b"k".to_vec(),
                    reply: EpochReply {
                        id: ID,
                        incarnation: 12,
                        recovered: vec![Recovered {
                            worker: 30,
                            incarnation: 2,
                        }],
                        answer: EpochAnswer::Query {
                            epoch: epoch(4, 10, 7),
                            accepted: epoch(4, 20, 3),
                            adopted: true,
                            promised: epoch(5, 20, 1),
                            claim: None,
                        },
                    },
                },
            ),
        ),
        (
            "epoch-reply rejected, for a round that claims",
            state(
                "counter",
                StateMessage::EpochReply {
                    key: b"k".to_vec(),
                    reply: EpochReply {
                        id: ID,
                        incarnation: 12,
                        recovered: Vec::new(),
                        answer: EpochAnswer::Rejected {
                            above: epoch(6, 20, 1),
                            claim: Some(EpochClaim { since: 4, bids: 2 }),
                        },
                    },
                },
            ),
        ),
        (
            "epoch-reply recovering",
            state(
                "counter",
                StateMessage::EpochReply {
                    key: b"k".to_vec(),
                    reply: EpochReply {
                        id: ID,
                        incarnation: 13,
                        recovered: Vec::new(),
                        answer: EpochAnswer::Recovering {},
                    },
                },
            ),
        ),
    ]
}
