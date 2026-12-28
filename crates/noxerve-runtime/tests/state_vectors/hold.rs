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
            }),
        ),
        (
            "holder of the hold with its epoch and certificate",
            hold(HoldMessage::Holder {
                token: grant(5),
                holding: true,
                certificate: Some(certificate()),
            }),
        ),
        (
            "hold peer back",
            hold(HoldMessage::Peer {
                voters: vec![10, 20, 30],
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
            "hold peer take-over that answers a back, without a certificate",
            hold(HoldMessage::Peer {
                voters: vec![10, 20, 30],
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
