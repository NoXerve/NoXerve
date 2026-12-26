//! Signed parts of the hold frames.

use super::*;

/// Voter `i`'s key: the Ed25519 key of 32 bytes of `i`, as in
/// `spec/vectors/hold.json`.
pub(super) fn voter(i: u8) -> SigningKey {
    SigningKey::from_bytes(&[i; 32])
}

/// The hold `leader` of the service of `hello` below, at group scope.
pub(super) fn instance() -> Instance {
    Instance::new("org.noxerve.example.hello", "leader", "group", None)
}

/// The holder of the vectors: worker 10 in its incarnation 7.
pub(super) const HOLDER: HoldHolder = HoldHolder {
    worker: 10,
    incarnation: 7,
};

pub(super) fn holder() -> Holder {
    Holder {
        worker: HOLDER.worker,
        incarnation: HOLDER.incarnation,
    }
}

/// The incarnation every voter of these vectors signs in.
pub(super) const VOTER_LIFE: u64 = 1;

pub(super) fn seal(key: &SigningKey, signature: [u8; 64]) -> HoldSeal {
    HoldSeal {
        key: key.key().to_vec(),
        trust: 0,
        incarnation: VOTER_LIFE,
        signature: signature.to_vec(),
    }
}

/// Voter `i`'s signed answer `reply` to worker 10.
pub(super) fn signed(i: u8, reply: machine::HoldReply) -> HoldSeal {
    let s = SignedReply::sign(reply, HOLDER.worker, &instance(), 0, VOTER_LIFE, &voter(i));
    seal(&voter(i), s.signature)
}

/// Voter `i`'s vote for `to` in epoch `epoch`.
pub(super) fn vote(i: u8, epoch: u64, to: Holder) -> HoldVote {
    let token = Stamp { epoch, sequence: 0 };
    let v = SignedVote::sign(&instance(), 0, token, to, VOTER_LIFE, &voter(i));
    HoldVote {
        token: grant(epoch),
        holder: HoldHolder {
            worker: to.worker,
            incarnation: to.incarnation,
        },
        seal: seal(&voter(i), v.seal.signature),
    }
}

/// The certificate of epoch 5 for worker 10: the votes of voters 1 and 2.
pub(super) fn certificate() -> HoldCertificate {
    HoldCertificate {
        token: grant(5),
        holder: HOLDER,
        votes: [1, 2].map(|i| vote(i, 5, holder()).seal).to_vec(),
        moves: Vec::new(),
    }
}

/// The ballot of the move of the vectors: worker 10's first.
pub(super) const BALLOT: HoldBallot = HoldBallot {
    round: 1,
    mover: 10,
};

/// The epoch before the newest one: worker 30 may hold it still.
pub(super) const OPEN: HoldTenure = HoldTenure {
    token: grant(4),
    holder: HoldHolder {
        worker: 30,
        incarnation: 2,
    },
};

/// Voter `i`'s seal of the move of `[10]` to `[10, 20, 30]` under
/// [`BALLOT`]: its newest epoch 5, granted to worker 10, which released it
/// if `released`, and the open tenures `open`.
pub(super) fn move_seal(i: u8, released: bool, open: &[HoldTenure]) -> HoldMoveSeal {
    let of = MoveOf {
        instance: &instance(),
        ballot: Ballot {
            round: BALLOT.round,
            mover: BALLOT.mover,
        },
        from: &[10],
        to: &[10, 20, 30],
    };
    let tenure = |t: &HoldTenure| Tenure {
        token: Stamp {
            epoch: t.token.epoch,
            sequence: t.token.sequence,
        },
        holder: Holder {
            worker: t.holder.worker,
            incarnation: t.holder.incarnation,
        },
    };
    let state = SealedState {
        highest: Stamp {
            epoch: 5,
            sequence: 0,
        },
        holder: Some(holder()),
        released,
        open: open.iter().map(tenure).collect(),
    };
    let s = MoveSeal::sign(of, 0, state, &voter(i));
    HoldMoveSeal {
        key: voter(i).key().to_vec(),
        trust: 0,
        highest: grant(5),
        holder: Some(HOLDER),
        released,
        open: open.to_vec(),
        signature: s.signature.to_vec(),
    }
}

/// The move of `[10]` to `[10, 20, 30]`, sealed by voter 1.
pub(super) fn hold_move() -> HoldMoveCertificate {
    HoldMoveCertificate {
        ballot: BALLOT,
        from: vec![10],
        to: vec![10, 20, 30],
        seals: vec![move_seal(1, false, &[])],
    }
}

pub(super) fn machine_round() -> RoundId {
    RoundId {
        incarnation: ROUND.incarnation,
        seq: ROUND.seq,
    }
}

/// A hold request from a candidate that uses the voters 10, 20 and 30.
pub(super) fn ask(request: HoldRequest) -> Frame {
    hold(HoldMessage::Request {
        voters: vec![10, 20, 30],
        request,
    })
}

/// A candidate's round: its incarnation and the round's number in it.
pub(super) const ROUND: HoldRound = HoldRound {
    incarnation: 7,
    seq: 3,
};
