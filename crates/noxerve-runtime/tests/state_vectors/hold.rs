//! The hold frames of the vectors: between workers, and lent to local
//! clients.

use super::*;

pub(super) fn frames() -> Vec<(&'static str, Frame)> {
    vec![
        (
            "hold pre-vote",
            ask(HoldRequest::PreVote {
                round: ROUND,
                version: 2,
                probe: false,
            }),
        ),
        (
            "hold pre-vote that only asks for the key",
            ask(HoldRequest::PreVote {
                round: ROUND,
                version: 2,
                probe: true,
            }),
        ),
        (
            "hold grant under the next epoch",
            ask(HoldRequest::Grant {
                round: ROUND,
                token: grant(5),
                version: 2,
            }),
        ),
        (
            "hold confirm",
            ask(HoldRequest::Confirm {
                round: ROUND,
                token: grant(5),
                version: 2,
                certificate: None,
            }),
        ),
        (
            "hold confirm showing the certificate, to a voter that asked for it",
            ask(HoldRequest::Confirm {
                round: ROUND,
                token: grant(5),
                version: 2,
                certificate: Some(certificate()),
            }),
        ),
        (
            "hold reply confirmed: yes without a vote, signed by voter 2",
            hold(HoldMessage::Reply {
                reply: HoldReply::Confirmed {
                    round: ROUND,
                    token: grant(5),
                    holder: HOLDER,
                },
                seal: signed(
                    2,
                    machine::HoldReply::Confirmed {
                        round: machine_round(),
                        token: Stamp {
                            epoch: 5,
                            sequence: 0,
                        },
                        holder: holder(),
                    },
                ),
                recovered: Vec::new(),
            }),
        ),
        (
            "hold reply refused: the voter asks for the certificate",
            hold(HoldMessage::Reply {
                reply: HoldReply::Refused {
                    round: ROUND,
                    refusal: HoldRefusal::Unproven,
                    highest: grant(5),
                },
                seal: signed(
                    2,
                    machine::HoldReply::Refused {
                        round: machine_round(),
                        refusal: machine::Refusal::Unproven,
                        highest: Stamp {
                            epoch: 5,
                            sequence: 0,
                        },
                    },
                ),
                recovered: Vec::new(),
            }),
        ),
        (
            "hold release handing over to a successor",
            ask(HoldRequest::Release {
                round: ROUND,
                token: grant(5),
                successor: Some(HoldHolder {
                    worker: 20,
                    incarnation: 3,
                }),
                version: 6,
                waits: false,
            }),
        ),
        (
            "hold release of a member that makes way and waits for the hold still",
            ask(HoldRequest::Release {
                round: ROUND,
                token: grant(5),
                successor: None,
                version: 6,
                waits: true,
            }),
        ),
        (
            "hold reply granted, signed by voter 1",
            hold(HoldMessage::Reply {
                reply: HoldReply::Granted {
                    round: ROUND,
                    token: grant(5),
                    holder: HOLDER,
                },
                seal: vote(1, 5, holder()).seal,
                recovered: Vec::new(),
            }),
        ),
        (
            "hold reply refused: recovering",
            hold(HoldMessage::Reply {
                reply: HoldReply::Refused {
                    round: ROUND,
                    refusal: HoldRefusal::Recovering,
                    highest: HoldToken::default(),
                },
                seal: signed(
                    1,
                    machine::HoldReply::Refused {
                        round: machine_round(),
                        refusal: machine::Refusal::Recovering,
                        highest: Stamp::default(),
                    },
                ),
                recovered: Vec::new(),
            }),
        ),
        (
            "hold reply refused: held by a holder whose lifetime is not over",
            hold(HoldMessage::Reply {
                reply: HoldReply::Refused {
                    round: ROUND,
                    refusal: HoldRefusal::Held { holder: 30 },
                    highest: grant(5),
                },
                seal: signed(
                    2,
                    machine::HoldReply::Refused {
                        round: machine_round(),
                        refusal: machine::Refusal::Held { holder: 30 },
                        highest: Stamp {
                            epoch: 5,
                            sequence: 0,
                        },
                    },
                ),
                recovered: Vec::new(),
            }),
        ),
        (
            "hold reply refused: superseded",
            hold(HoldMessage::Reply {
                reply: HoldReply::Refused {
                    round: ROUND,
                    refusal: HoldRefusal::Superseded,
                    highest: grant(6),
                },
                seal: signed(
                    3,
                    machine::HoldReply::Refused {
                        round: machine_round(),
                        refusal: machine::Refusal::Superseded,
                        highest: Stamp {
                            epoch: 6,
                            sequence: 0,
                        },
                    },
                ),
                recovered: Vec::new(),
            }),
        ),
        (
            "hold reply refused: the voter set is moving",
            hold(HoldMessage::Reply {
                reply: HoldReply::Refused {
                    round: ROUND,
                    refusal: HoldRefusal::Moving,
                    highest: grant(5),
                },
                seal: signed(
                    1,
                    machine::HoldReply::Refused {
                        round: machine_round(),
                        refusal: machine::Refusal::Moving,
                        highest: Stamp {
                            epoch: 5,
                            sequence: 0,
                        },
                    },
                ),
                recovered: Vec::new(),
            }),
        ),
        (
            "hold move look: whether a voter of the new set can vote",
            hold(HoldMessage::Move(HoldMoveRequest::Look { from: vec![10] })),
        ),
        (
            "hold move-reply ready",
            hold(HoldMessage::MoveReply {
                reply: HoldMoveReply::Ready,
                recovered: Vec::new(),
            }),
        ),
        (
            "hold move freeze",
            hold(HoldMessage::Move(HoldMoveRequest::Freeze {
                ballot: BALLOT,
                from: vec![10],
            })),
        ),
        (
            "hold move-reply promised",
            hold(HoldMessage::MoveReply {
                reply: HoldMoveReply::Promised {
                    ballot: BALLOT,
                    sealed: None,
                    moves: Vec::new(),
                },
                recovered: Vec::new(),
            }),
        ),
        (
            "hold move seal",
            hold(HoldMessage::Move(HoldMoveRequest::Seal {
                ballot: BALLOT,
                from: vec![10],
                to: vec![10, 20, 30],
            })),
        ),
        (
            "hold move-reply sealed",
            hold(HoldMessage::MoveReply {
                reply: HoldMoveReply::Sealed {
                    ballot: BALLOT,
                    seal: move_seal(1, false, &[]),
                },
                recovered: Vec::new(),
            }),
        ),
        (
            "hold move-reply sealed: released, with an epoch that may be held",
            hold(HoldMessage::MoveReply {
                reply: HoldMoveReply::Sealed {
                    ballot: BALLOT,
                    seal: move_seal(1, true, &[OPEN]),
                },
                recovered: Vec::new(),
            }),
        ),
        (
            "hold move install without moves: which do you know?",
            hold(HoldMessage::Move(HoldMoveRequest::Install {
                chain: Vec::new(),
            })),
        ),
        (
            "hold move install",
            hold(HoldMessage::Move(HoldMoveRequest::Install {
                chain: vec![hold_move()],
            })),
        ),
        (
            "hold move-reply installed",
            hold(HoldMessage::MoveReply {
                reply: HoldMoveReply::Installed,
                recovered: Vec::new(),
            }),
        ),
        (
            "hold move-reply refused: a larger ballot",
            hold(HoldMessage::MoveReply {
                reply: HoldMoveReply::Refused {
                    promised: HoldBallot {
                        round: 2,
                        mover: 20,
                    },
                },
                recovered: Vec::new(),
            }),
        ),
        (
            "hold move-reply installed, naming a recovery",
            hold(HoldMessage::MoveReply {
                reply: HoldMoveReply::Installed,
                recovered: vec![HoldRecovery {
                    worker: 20,
                    incarnation: 3,
                }],
            }),
        ),
        (
            "hold recover: a voter that lost its state reads another",
            hold(HoldMessage::Recover {
                voters: vec![10, 20, 30],
            }),
        ),
        (
            "hold recovery: the answer, once the recovery is recorded",
            hold(HoldMessage::Recovery(HoldRecoveryAnswer {
                asked: vec![10, 20, 30],
                lost: false,
                highest: grant(5),
                holder: Some(HOLDER),
                released: false,
                open: vec![OPEN],
                version: 2,
                moving: None,
                voters: vec![10, 20, 30],
                awaits: Vec::new(),
                recovered: vec![HoldRecovery {
                    worker: 20,
                    incarnation: 3,
                }],
            })),
        ),
        (
            "hold recovery from a voter that awaits the moves to its set",
            hold(HoldMessage::Recovery(HoldRecoveryAnswer {
                asked: vec![10, 20, 30],
                lost: false,
                highest: HoldToken::default(),
                holder: None,
                released: false,
                open: Vec::new(),
                version: 0,
                moving: None,
                voters: vec![10, 20, 30],
                awaits: vec![10],
                recovered: Vec::new(),
            })),
        ),
        (
            "hold recovery: a voter that recovers itself",
            hold(HoldMessage::Recovery(HoldRecoveryAnswer {
                asked: vec![10, 20, 30],
                lost: true,
                highest: grant(0),
                holder: None,
                released: false,
                open: vec![],
                version: 0,
                moving: None,
                voters: vec![],
                awaits: vec![],
                recovered: vec![],
            })),
        ),
        (
            "hold moved: the moves from the set the request named",
            hold(HoldMessage::Moved(vec![hold_move()])),
        ),
        (
            "holder of the hold after a move, with the moves",
            hold(HoldMessage::Holder {
                token: grant(5),
                holding: true,
                certificate: Some(HoldCertificate {
                    moves: vec![hold_move()],
                    ..certificate()
                }),
                voters: Some(vec![10, 20, 30]),
            }),
        ),
        (
            "hold reply refused: no path from the successor of a handover",
            hold(HoldMessage::Reply {
                reply: HoldReply::Refused {
                    round: ROUND,
                    refusal: HoldRefusal::NoPath,
                    highest: grant(6),
                },
                seal: signed(
                    3,
                    machine::HoldReply::Refused {
                        round: machine_round(),
                        refusal: machine::Refusal::NoPath,
                        highest: Stamp {
                            epoch: 6,
                            sequence: 0,
                        },
                    },
                ),
                recovered: Vec::new(),
            }),
        ),
        (
            "hold reply refused: the voter named a better-ranked member, 20",
            hold(HoldMessage::Reply {
                reply: HoldReply::Refused {
                    round: ROUND,
                    refusal: HoldRefusal::Named { holder: 20 },
                    highest: grant(6),
                },
                seal: signed(
                    3,
                    machine::HoldReply::Refused {
                        round: machine_round(),
                        refusal: machine::Refusal::Named { holder: 20 },
                        highest: Stamp {
                            epoch: 6,
                            sequence: 0,
                        },
                    },
                ),
                recovered: Vec::new(),
            }),
        ),
        (
            "hold reply refused: the candidate's lifetime is taken for dead",
            hold(HoldMessage::Reply {
                reply: HoldReply::Refused {
                    round: ROUND,
                    refusal: HoldRefusal::Dead,
                    highest: grant(6),
                },
                seal: signed(
                    3,
                    machine::HoldReply::Refused {
                        round: machine_round(),
                        refusal: machine::Refusal::Dead,
                        highest: Stamp {
                            epoch: 6,
                            sequence: 0,
                        },
                    },
                ),
                recovered: Vec::new(),
            }),
        ),
        (
            "holder of the hold with its epoch and certificate",
            hold(HoldMessage::Holder {
                token: grant(5),
                holding: true,
                certificate: Some(certificate()),
                voters: Some(vec![10, 20, 30]),
            }),
        ),
        (
            "hold peer back",
            hold(HoldMessage::Peer {
                voters: vec![10, 20, 30],
                from: Vec::new(),
                message: HoldPeer::Back {
                    rank: 1,
                    version: 2,
                    incarnation: 4,
                    token: grant(5),
                    claims: false,
                },
            }),
        ),
        (
            "hold peer back that claims the hold",
            hold(HoldMessage::Peer {
                voters: vec![10, 20, 30],
                from: Vec::new(),
                message: HoldPeer::Back {
                    rank: 1,
                    version: 2,
                    incarnation: 4,
                    token: grant(5),
                    claims: true,
                },
            }),
        ),
        (
            "hold peer take-over with the certificate",
            hold(HoldMessage::Peer {
                voters: vec![10, 20, 30],
                from: Vec::new(),
                message: HoldPeer::TakeOver {
                    token: grant(5),
                    certificate: Some(certificate()),
                    version: 6,
                    back: false,
                    failed: false,
                },
            }),
        ),
        (
            "hold peer back, naming a set that a move made",
            hold(HoldMessage::Peer {
                voters: vec![10, 20, 30],
                from: vec![10],
                message: HoldPeer::Back {
                    rank: 1,
                    version: 2,
                    incarnation: 4,
                    token: grant(5),
                    claims: false,
                },
            }),
        ),
        (
            "hold peer take-over that answers a back, without a certificate",
            hold(HoldMessage::Peer {
                voters: vec![10, 20, 30],
                from: Vec::new(),
                message: HoldPeer::TakeOver {
                    token: grant(5),
                    certificate: None,
                    version: 6,
                    back: true,
                    failed: false,
                },
            }),
        ),
        (
            "hold peer take-over of a handover that failed, without a certificate",
            hold(HoldMessage::Peer {
                voters: vec![10, 20, 30],
                from: Vec::new(),
                message: HoldPeer::TakeOver {
                    token: grant(6),
                    certificate: None,
                    version: 6,
                    back: false,
                    failed: true,
                },
            }),
        ),
        (
            "hold peer unreleased: no way took the release of epoch 5 to voter 20",
            hold(HoldMessage::Peer {
                voters: vec![10, 20, 30],
                from: Vec::new(),
                message: HoldPeer::Unreleased {
                    token: grant(5),
                    voter: 20,
                },
            }),
        ),
        (
            "hold proof: voter 2 voted for two holders in epoch 5",
            hold(HoldMessage::Proof(HoldProof {
                first: vote(2, 5, holder()),
                second: vote(
                    2,
                    5,
                    Holder {
                        worker: 30,
                        incarnation: 1,
                    },
                ),
                certificate: None,
            })),
        ),
        (
            "local-hold confirm",
            Frame::LocalHold(LocalHold {
                id: 4,
                name: "leader".to_string(),
                op: LocalHoldOp::Confirm,
            }),
        ),
        (
            "local-hold-reply held",
            Frame::LocalHoldReply(LocalHoldReply {
                id: 4,
                result: Ok(LocalHoldAnswer::Held {
                    token: grant(5),
                    certificate: certificate(),
                }),
            }),
        ),
        (
            "local-hold voters",
            Frame::LocalHold(LocalHold {
                id: 5,
                name: "leader".to_string(),
                op: LocalHoldOp::Voters,
            }),
        ),
        (
            "local-hold-reply voters",
            Frame::LocalHoldReply(LocalHoldReply {
                id: 5,
                result: Ok(LocalHoldAnswer::Voters {
                    instance: instance().as_bytes().to_vec(),
                    keys: [1, 2, 3].map(|i| HoldKey(voter(i).key().to_vec())).to_vec(),
                }),
            }),
        ),
        (
            "local-hold-event held, for the client that watches",
            Frame::LocalHoldEvent(LocalHoldEvent {
                id: 6,
                name: "leader".to_string(),
                event: LocalHoldNews::Held {
                    token: grant(5),
                    certificate: certificate(),
                },
            }),
        ),
        (
            "local-hold-event lost",
            Frame::LocalHoldEvent(LocalHoldEvent {
                id: 6,
                name: "leader".to_string(),
                event: LocalHoldNews::Lost(grant(5)),
            }),
        ),
        (
            "local-hold-event holder, another worker under a later epoch",
            Frame::LocalHoldEvent(LocalHoldEvent {
                id: 6,
                name: "leader".to_string(),
                event: LocalHoldNews::Holder {
                    worker: 20,
                    token: grant(6),
                },
            }),
        ),
    ]
}
