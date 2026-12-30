//! Tests of the wire format: every frame round-trips, and encodes as the
//! protocol specification says.

use super::*;

fn round_trip(frame: Frame) {
    assert_eq!(decode(&encode(&frame).unwrap()).unwrap(), frame);
}

/// A refusal reason this version does not know reads as `unknown`.
#[test]
fn unknown_refusal_reasons_read_as_unknown() {
    let mut bytes = Vec::new();
    ciborium::into_writer(
        &BTreeMap::from([(
            "refused",
            BTreeMap::from([
                ("id", ciborium::Value::Integer(4.into())),
                ("reason", ciborium::Value::Text("collision".into())),
                ("message", ciborium::Value::Text("old".into())),
            ]),
        )]),
        &mut bytes,
    )
    .unwrap();
    let Frame::Refused(refused) = decode(&bytes).unwrap() else {
        panic!("not a refusal");
    };
    assert_eq!(refused.reason, RefusedReason::Unknown);
    assert_eq!(refused.id, 4);
}

#[test]
fn frames_round_trip() {
    round_trip(Frame::Hello(Hello {
        version: VERSION,
        service: Some("org.example.a".into()),
        digest: Some("ab".into()),
        listen: Some("quic://127.0.0.1:1".into()),
        incarnation: Some(3),
        credential: b"credential".to_vec(),
        proof: vec![7; 32],
        detail: [("name".to_string(), "a".to_string())].into(),
        asks: Some(crate::wire::Asks::Watch),
    }));
    round_trip(Frame::Hello(Hello {
        version: VERSION,
        service: None,
        digest: None,
        listen: None,
        incarnation: None,
        credential: vec![],
        proof: vec![],
        detail: BTreeMap::new(),
        asks: None,
    }));
    round_trip(Frame::Join(Join { id: 1 }));
    round_trip(Frame::Echo(crate::wire::Echo { id: 5 }));
    round_trip(Frame::Echoed(crate::wire::Echo { id: 5 }));
    round_trip(Frame::Drain(crate::wire::Drain {}));
    let start = |worker| Start {
        worker,
        incarnation: 2,
    };
    round_trip(Frame::Joining(Joining {
        id: 1,
        reports: vec![
            Report {
                of: start(1),
                number: 3,
                founds: true,
                on: Some(vec![start(4)]),
            },
            Report {
                of: start(4),
                number: 1,
                founds: false,
                on: None,
            },
        ],
    }));
    round_trip(Frame::Admitted(Admitted {
        id: 1,
        worker: 7,
        epoch: 3,
        members: vec![1, 7],
        seed: b"lab".to_vec(),
        earlier: Some(6),
    }));
    round_trip(Frame::Refused(Refused {
        id: 0,
        reason: RefusedReason::NotAnnounced,
        message: "not in a group".into(),
        incarnation: None,
    }));
    round_trip(Frame::Refused(Refused {
        id: 0,
        reason: RefusedReason::Superseded,
        message: "start 9 is known".into(),
        incarnation: Some(9),
    }));
    round_trip(Frame::Call(Call {
        id: 3,
        function: "greet.echo".into(),
        args: vec![
            Value::Text("hi".into()),
            Value::Callable(noxerve_datatype::CallableIndex(0)),
        ],
        callables: vec![Desc::Returned { export: 4 }],
        key: Some(b"k".to_vec()),
        deadline_ms: 10_000,
        idempotent: true,
        any: true,
        credential: Some(b"token".to_vec()),
        credential_ref: Some(2),
        caller_peer: Some(vec![7; 32]),
        request: Some(vec![5; 16]),
        root: Some(Root {
            worker: 7,
            incarnation: 2,
            number: 40,
        }),
        mark: Some(38),
    }));
    round_trip(Frame::Call(Call {
        id: 4,
        function: "greet.echo".into(),
        args: vec![],
        callables: vec![],
        key: None,
        deadline_ms: 10,
        idempotent: false,
        any: false,
        credential: None,
        credential_ref: Some(2),
        caller_peer: None,
        request: None,
        root: None,
        mark: None,
    }));
    round_trip(Frame::Reply(Reply {
        id: 3,
        result: Ok(Returned {
            value: Value::Callable(noxerve_datatype::CallableIndex(0)),
            callables: vec![Desc::Lent {
                export: 1,
                owner: 9,
                local_id: 2,
            }],
        }),
    }));
    round_trip(Frame::Reply(Reply {
        id: 4,
        result: Err(Failure::new(FailureKind::Timeout, "late")),
    }));
    round_trip(Frame::Reply(Reply {
        id: 6,
        result: Err(Failure::new(FailureKind::Unavailable, "unknown").settled()),
    }));
    round_trip(Frame::Reply(Reply {
        id: 7,
        result: Err(Failure::refused("worker at its limit")),
    }));
    round_trip(Frame::Invoke(Invoke {
        id: 5,
        target: Target::Named(7),
        args: Value::Null,
        callables: vec![Desc::Named {
            owner: 1,
            local_id: 2,
        }],
        deadline_ms: 1,
        request: Some(vec![7; 16]),
        root: Some(Root {
            worker: 1,
            incarnation: 2,
            number: 3,
        }),
        mark: Some(3),
        reads: true,
    }));
    round_trip(Frame::Release(Release {
        export: 1,
        count: 2,
    }));
    round_trip(Frame::State(StateFrame {
        name: "visitors".into(),
        message: StateMessage::MapRepair {
            delta: vec![MapEntry {
                key: b"ada".to_vec(),
                counter: 1,
                writer: 3,
                incarnation: 2,
                value: None,
            }],
            digest: vec![0; 16],
        },
    }));
    for message in [
        StateMessage::MapHandOver { id: 3 },
        StateMessage::MapHeld {
            id: 3,
            digest: vec![0; 16],
        },
        StateMessage::MapLeaving { id: 3 },
    ] {
        round_trip(Frame::State(StateFrame {
            name: "visitors".into(),
            message,
        }));
    }
    round_trip(Frame::State(StateFrame {
        name: "visitors".into(),
        message: StateMessage::WatchOpen {
            id: 4,
            prefix: b"room/".to_vec(),
            digest: vec![0; 16],
        },
    }));
    round_trip(Frame::State(StateFrame {
        name: "visitors".into(),
        message: StateMessage::WatchBatch {
            id: 4,
            entries: vec![MapEntry {
                key: b"room/1".to_vec(),
                counter: 1,
                writer: 3,
                incarnation: 2,
                value: Some(vec![1]),
            }],
            synced: true,
        },
    }));
    round_trip(Frame::State(StateFrame {
        name: "visitors".into(),
        message: StateMessage::WatchClose { id: 4 },
    }));
    round_trip(Frame::State(StateFrame {
        name: "config".into(),
        message: StateMessage::RegisterRequest {
            key: vec![],
            set: vec![1, 2, 3],
            request: RegisterRequest::Store {
                id: RegisterId {
                    incarnation: 0x5eed,
                    op: 1,
                    attempt: 0,
                },
                epoch: 2,
                tag: RegisterTag {
                    epoch: 2,
                    sequence: 1,
                    writer: 3,
                    incarnation: 0x5eed,
                    op: 1,
                },
                value: Some(vec![1, 2]),
                lineage: vec![RegisterTag {
                    epoch: 2,
                    sequence: 1,
                    writer: 3,
                    incarnation: 0x5eed,
                    op: 1,
                }],
            },
        },
    }));
    round_trip(Frame::State(StateFrame {
        name: "config".into(),
        message: StateMessage::RegisterReply {
            key: vec![],
            reply: RegisterReply {
                id: RegisterId {
                    incarnation: 0x5eed,
                    op: 1,
                    attempt: 0,
                },
                incarnation: 4,
                recovered: vec![Recovered {
                    worker: 2,
                    incarnation: 9,
                }],
                from: vec![1],
                answer: RegisterAnswer::Pinned { set: vec![1, 2, 3] },
            },
        },
    }));
    round_trip(Frame::Hold(HoldFrame {
        name: "leader".into(),
        key: None,
        message: HoldMessage::Request {
            voters: vec![1, 2, 3],
            request: HoldRequest::Release {
                round: HoldRound {
                    incarnation: 7,
                    seq: 2,
                },
                token: HoldToken {
                    epoch: 1,
                    sequence: 4,
                },
                successor: Some(HoldHolder {
                    worker: 2,
                    incarnation: 9,
                }),
                version: 4,
                waits: false,
            },
        },
    }));
    round_trip(Frame::Hold(HoldFrame {
        name: "leader".into(),
        key: None,
        message: HoldMessage::Request {
            voters: vec![1, 2, 3],
            request: HoldRequest::Confirm {
                round: HoldRound {
                    incarnation: 7,
                    seq: 4,
                },
                token: HoldToken {
                    epoch: 5,
                    sequence: 0,
                },
                version: 3,
                certificate: Some(certificate()),
            },
        },
    }));
    round_trip(Frame::Hold(HoldFrame {
        name: "leader".into(),
        key: None,
        message: HoldMessage::Withdraw {
            round: HoldRound {
                incarnation: 2,
                seq: 7,
            },
        },
    }));
    round_trip(Frame::Hold(HoldFrame {
        name: "leader".into(),
        key: None,
        message: HoldMessage::Holder {
            token: HoldToken {
                epoch: 5,
                sequence: 0,
            },
            holding: true,
            certificate: Some(certificate()),
            voters: Some(vec![1, 2, 3]),
        },
    }));
    round_trip(Frame::Hold(HoldFrame {
        name: "leader".into(),
        key: None,
        message: HoldMessage::Reply {
            reply: HoldReply::Refused {
                round: HoldRound {
                    incarnation: 7,
                    seq: 3,
                },
                refusal: HoldRefusal::Held { holder: 3 },
                highest: HoldToken::default(),
            },
            seal: seal(1),
            recovered: Vec::new(),
        },
    }));
    round_trip(Frame::Hold(HoldFrame {
        name: "leader".into(),
        key: Some(b"order-7".to_vec()),
        message: HoldMessage::Reply {
            reply: HoldReply::Granted {
                round: HoldRound {
                    incarnation: 7,
                    seq: 4,
                },
                token: HoldToken {
                    epoch: 5,
                    sequence: 0,
                },
                holder: HoldHolder {
                    worker: 2,
                    incarnation: 9,
                },
            },
            seal: seal(2),
            recovered: vec![HoldRecovery {
                worker: 4,
                incarnation: 2,
            }],
        },
    }));
    round_trip(Frame::Hold(HoldFrame {
        name: "leader".into(),
        key: None,
        message: HoldMessage::Proof(HoldProof {
            first: HoldVote {
                token: HoldToken {
                    epoch: 5,
                    sequence: 0,
                },
                holder: HoldHolder {
                    worker: 2,
                    incarnation: 9,
                },
                seal: seal(3),
            },
            second: HoldVote {
                token: HoldToken {
                    epoch: 5,
                    sequence: 0,
                },
                holder: HoldHolder {
                    worker: 4,
                    incarnation: 1,
                },
                seal: seal(3),
            },
            certificate: None,
        }),
    }));
    round_trip(Frame::Hold(HoldFrame {
        name: "leader".into(),
        key: None,
        message: HoldMessage::Peer {
            voters: vec![1, 2, 3],
            from: vec![1],
            message: HoldPeer::TakeOver {
                token: HoldToken {
                    epoch: 5,
                    sequence: 0,
                },
                certificate: Some(certificate()),
                version: 6,
                back: true,
                failed: false,
            },
        },
    }));
    round_trip(Frame::Hold(HoldFrame {
        name: "leader".into(),
        key: None,
        message: HoldMessage::Peer {
            voters: vec![1, 2, 3],
            from: vec![1],
            message: HoldPeer::Back {
                rank: 0,
                version: 0,
                incarnation: 4,
                token: HoldToken::default(),
                claims: true,
            },
        },
    }));
    round_trip(Frame::LocalHold(LocalHold {
        id: 1,
        name: "leader".into(),
        op: LocalHoldOp::Acquire,
    }));
    round_trip(Frame::LocalHold(LocalHold {
        id: 6,
        name: "leader".into(),
        op: LocalHoldOp::Confirm,
    }));
    round_trip(Frame::LocalHold(LocalHold {
        id: 2,
        name: "leader".into(),
        op: LocalHoldOp::Handover,
    }));
    round_trip(Frame::LocalHoldReply(LocalHoldReply {
        id: 1,
        result: Ok(LocalHoldAnswer::Held {
            token: HoldToken {
                epoch: 5,
                sequence: 0,
            },
            certificate: certificate(),
        }),
    }));
    round_trip(Frame::LocalHoldReply(LocalHoldReply {
        id: 8,
        result: Ok(LocalHoldAnswer::Voters {
            instance: b"leader".to_vec(),
            keys: vec![HoldKey(vec![1; 32]), HoldKey(vec![2; 32])],
        }),
    }));
    round_trip(Frame::LocalHoldEvent(LocalHoldEvent {
        id: 5,
        name: "leader".into(),
        event: LocalHoldNews::Held {
            token: HoldToken {
                epoch: 5,
                sequence: 0,
            },
            certificate: certificate(),
        },
    }));
    round_trip(Frame::LocalHoldReply(LocalHoldReply {
        id: 3,
        result: Ok(LocalHoldAnswer::Refused(HoldRefusal::Held { holder: 4 })),
    }));
    round_trip(Frame::LocalHoldReply(LocalHoldReply {
        id: 3,
        result: Ok(LocalHoldAnswer::GivesWay),
    }));
    round_trip(Frame::LocalHoldReply(LocalHoldReply {
        id: 4,
        result: Ok(LocalHoldAnswer::Holder(Some(LocalHolder {
            worker: 4,
            token: HoldToken::default(),
            yours: false,
        }))),
    }));
    round_trip(Frame::LocalHoldEvent(LocalHoldEvent {
        id: 5,
        name: "leader".into(),
        event: LocalHoldNews::Holder {
            worker: 4,
            token: HoldToken::default(),
        },
    }));
    assert!(decode(b"\xff").is_err());
}

fn seal(i: u8) -> HoldSeal {
    HoldSeal {
        key: vec![i; 32],
        trust: 0,
        incarnation: u64::from(i),
        signature: vec![i; 64],
    }
}

fn certificate() -> HoldCertificate {
    HoldCertificate {
        token: HoldToken {
            epoch: 5,
            sequence: 0,
        },
        holder: HoldHolder {
            worker: 2,
            incarnation: 9,
        },
        votes: vec![seal(1), seal(2)],
        moves: Vec::new(),
    }
}

#[test]
fn local_hold_frames_have_the_documented_form() {
    use ciborium::Value as Cbor;
    use ciborium::cbor;
    // protocol.md, section 9.5.1.
    let frame = Frame::LocalHold(LocalHold {
        id: 1,
        name: "leader".into(),
        op: LocalHoldOp::Held,
    });
    let mut expected = Vec::new();
    ciborium::into_writer(
        &cbor!({"local-hold" => {"id" => 1, "name" => "leader", "op" => "held"}}).unwrap(),
        &mut expected,
    )
    .unwrap();
    assert_eq!(encode(&frame).unwrap().as_ref(), expected.as_slice());
    let frame = Frame::LocalHoldReply(LocalHoldReply {
        id: 1,
        result: Ok(LocalHoldAnswer::Held {
            token: HoldToken {
                epoch: 5,
                sequence: 0,
            },
            certificate: HoldCertificate {
                votes: vec![seal(1)],
                ..certificate()
            },
        }),
    });
    let k = Cbor::Bytes(vec![1; 32]);
    let sig = Cbor::Bytes(vec![1; 64]);
    let mut expected = Vec::new();
    ciborium::into_writer(
        &cbor!({"local-hold-reply" => {"id" => 1, "result" => {"Ok" => {"held" => {
        "token" => {"epoch" => 5, "sequence" => 0},
        "certificate" => {
            "token" => {"epoch" => 5, "sequence" => 0},
            "holder" => {"worker" => 2, "incarnation" => 9},
            "votes" => [{"key" => k, "trust" => 0, "incarnation" => 1, "signature" => sig}]
        }}}}}})
        .unwrap(),
        &mut expected,
    )
    .unwrap();
    assert_eq!(encode(&frame).unwrap().as_ref(), expected.as_slice());
}

#[test]
fn relay_frames_have_the_documented_form() {
    use ciborium::Value as Cbor;
    // protocol.md, section 9.8.
    let bytes = |b: &[u8]| Cbor::Bytes(b.to_vec());
    let text = |t: &str| Cbor::Text(t.into());
    let map = |kind: &str, fields: Vec<(&str, Cbor)>| {
        Cbor::Map(vec![(
            text(kind),
            Cbor::Map(fields.into_iter().map(|(k, v)| (text(k), v)).collect()),
        )])
    };
    let cbor = |v: Cbor| {
        let mut out = Vec::new();
        ciborium::into_writer(&v, &mut out).unwrap();
        out
    };
    let cases = [
        (
            Frame::RelayOpen(RelayOpen {
                stream: 1,
                to: vec![0xc; 32],
                from: vec![0xa; 32],
                hops: 2,
            }),
            map(
                "relay-open",
                vec![
                    ("stream", 1.into()),
                    ("to", bytes(&[0xc; 32])),
                    ("from", bytes(&[0xa; 32])),
                    ("hops", 2.into()),
                ],
            ),
        ),
        (
            Frame::RelayOpened(RelayOpened {
                stream: 1,
                credit: 131072,
            }),
            map(
                "relay-opened",
                vec![("stream", 1.into()), ("credit", 131072.into())],
            ),
        ),
        (
            Frame::RelayRefused(RelayRefused {
                stream: 1,
                reason: RelayRefusal::HopLimit,
                message: "no".into(),
            }),
            map(
                "relay-refused",
                vec![
                    ("stream", 1.into()),
                    ("reason", text("hop-limit")),
                    ("message", text("no")),
                ],
            ),
        ),
        (
            Frame::RelayData(RelayData {
                stream: 1,
                opener: true,
                data: vec![1, 2, 3],
            }),
            map(
                "relay-data",
                vec![
                    ("stream", 1.into()),
                    ("opener", true.into()),
                    ("data", bytes(&[1, 2, 3])),
                ],
            ),
        ),
        (
            Frame::RelayData(RelayData {
                stream: 4,
                opener: false,
                data: vec![],
            }),
            map(
                "relay-data",
                vec![("stream", 4.into()), ("data", bytes(&[]))],
            ),
        ),
        (
            Frame::RelayCredit(RelayCredit {
                stream: 1,
                opener: false,
                bytes: 65536,
            }),
            map(
                "relay-credit",
                vec![("stream", 1.into()), ("bytes", 65536.into())],
            ),
        ),
        (
            Frame::RelayClose(RelayClose {
                stream: 1,
                opener: true,
            }),
            map(
                "relay-close",
                vec![("stream", 1.into()), ("opener", true.into())],
            ),
        ),
        (
            Frame::RelayHeld(RelayHeld { stream: 3 }),
            map("relay-held", vec![("stream", 3.into())]),
        ),
    ];
    for (frame, expected) in cases {
        assert_eq!(encode(&frame).unwrap().as_ref(), cbor(expected).as_slice());
        round_trip(frame);
    }
}

#[test]
fn blob_frames_have_the_documented_form() {
    use ciborium::Value as Cbor;
    // protocol.md, section 9.5.
    let bytes = |b: &[u8]| Cbor::Bytes(b.to_vec());
    let text = |t: &str| Cbor::Text(t.into());
    let kind = |kind: &str, value: Cbor| Cbor::Map(vec![(text(kind), value)]);
    let fields = |fields: Vec<(&str, Cbor)>| {
        Cbor::Map(fields.into_iter().map(|(k, v)| (text(k), v)).collect())
    };
    let frame = |message: Cbor| {
        kind(
            "blob",
            fields(vec![("name", text("files")), ("message", message)]),
        )
    };
    let cbor = |v: Cbor| {
        let mut out = Vec::new();
        ciborium::into_writer(&v, &mut out).unwrap();
        out
    };
    let id = vec![0xb; 32];
    let number = PinNumber {
        incarnation: 5,
        count: 2,
    };
    let numbered = || {
        Cbor::Map(vec![
            (text("incarnation"), 5.into()),
            (text("count"), 2.into()),
        ])
    };
    let cases = [
        (
            BlobMessage::Pin {
                blob: id.clone(),
                manifest: Some(vec![1, 2]),
                holder: b"h".to_vec(),
                number,
                sources: vec![3, 4],
            },
            kind(
                "pin",
                fields(vec![
                    ("blob", bytes(&id)),
                    ("manifest", bytes(&[1, 2])),
                    ("holder", bytes(b"h")),
                    ("number", numbered()),
                    ("sources", Cbor::Array(vec![3.into(), 4.into()])),
                ]),
            ),
        ),
        (
            BlobMessage::Pin {
                blob: id.clone(),
                manifest: None,
                holder: vec![],
                number,
                sources: vec![],
            },
            kind(
                "pin",
                fields(vec![
                    ("blob", bytes(&id)),
                    ("holder", bytes(&[])),
                    ("number", numbered()),
                    ("sources", Cbor::Array(vec![])),
                ]),
            ),
        ),
        (
            BlobMessage::Unpinned {
                blob: id.clone(),
                holder: b"h".to_vec(),
                number,
            },
            kind(
                "unpinned",
                fields(vec![
                    ("blob", bytes(&id)),
                    ("holder", bytes(b"h")),
                    ("number", numbered()),
                ]),
            ),
        ),
        (
            BlobMessage::Get {
                hash: id.clone(),
                request: 5,
            },
            kind(
                "get",
                fields(vec![("hash", bytes(&id)), ("request", 5.into())]),
            ),
        ),
        (
            BlobMessage::Item {
                hash: id.clone(),
                request: 5,
                offset: 65536,
                size: 70000,
                data: vec![7; 3],
            },
            kind(
                "item",
                fields(vec![
                    ("hash", bytes(&id)),
                    ("request", 5.into()),
                    ("offset", 65536.into()),
                    ("size", 70000.into()),
                    ("data", bytes(&[7; 3])),
                ]),
            ),
        ),
        (
            BlobMessage::Missing {
                hash: id.clone(),
                request: 5,
                sources: vec![7, 9],
            },
            kind(
                "missing",
                fields(vec![
                    ("hash", bytes(&id)),
                    ("request", 5.into()),
                    ("sources", Cbor::Array(vec![7.into(), 9.into()])),
                ]),
            ),
        ),
    ];
    for (message, expected) in cases {
        let f = Frame::Blob(BlobFrame {
            name: "files".into(),
            message,
        });
        assert_eq!(
            encode(&f).unwrap().as_ref(),
            cbor(frame(expected)).as_slice()
        );
        round_trip(f);
    }
}

#[test]
fn byte_strings_are_compact() {
    let frame = Frame::State(StateFrame {
        name: "m".into(),
        message: StateMessage::MapDigest(vec![0xab; 1024]),
    });
    // A byte string, not an array of integers.
    assert!(encode(&frame).unwrap().len() < 1100);
}

#[test]
fn names_are_kebab_case() {
    let frame = Frame::Reply(Reply {
        id: 1,
        result: Ok(Returned {
            value: Value::Null,
            callables: vec![Desc::Lent {
                export: 1,
                owner: 2,
                local_id: 3,
            }],
        }),
    });
    let bytes = encode(&frame).unwrap();
    let text = String::from_utf8_lossy(&bytes);
    for name in ["reply", "Ok", "lent", "local-id"] {
        assert!(text.contains(name), "{name} in {text:?}");
    }
}
