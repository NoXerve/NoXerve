//! The hold's messages and certificates in their wire form (protocol.md,
//! section 7.5), and back.

use super::*;

pub(super) fn recoveries_to_wire(r: &[(WorkerId, Incarnation)]) -> Vec<HoldRecovery> {
    r.iter()
        .map(|&(worker, incarnation)| HoldRecovery {
            worker,
            incarnation,
        })
        .collect()
}

pub(super) fn recoveries_from_wire(r: &[HoldRecovery]) -> Vec<(WorkerId, Incarnation)> {
    r.iter().map(|r| (r.worker, r.incarnation)).collect()
}

pub(crate) fn recovery_answer_to_wire(
    asked: Vec<WorkerId>,
    a: &RecoveryAnswer,
) -> HoldRecoveryAnswer {
    HoldRecoveryAnswer {
        asked,
        lost: !a.resolved,
        highest: token_to_wire(a.durable.highest),
        holder: a.durable.holder.map(holder_to_wire),
        released: a.durable.released,
        open: a
            .durable
            .open_tenures()
            .iter()
            .map(tenure_to_wire)
            .collect(),
        version: a.durable.version,
        moving: (a.moving != MoveDurable::default()).then(|| move_state_to_wire(&a.moving)),
        voters: a.set.clone(),
        awaits: a.awaits.clone(),
        recovered: recoveries_to_wire(&a.recorded),
    }
}

/// A recovery answer from the wire; `None` if a seal is malformed.
pub(crate) fn recovery_answer_from_wire(a: HoldRecoveryAnswer) -> Option<RecoveryAnswer> {
    Some(RecoveryAnswer {
        resolved: !a.lost,
        durable: VoterDurable {
            highest: token_from_wire(a.highest),
            holder: a.holder.map(holder_from_wire),
            released: a.released,
            version: a.version,
            open: a.open.into_iter().map(open_from_wire).collect(),
        },
        moving: match a.moving {
            Some(m) => move_state_from_wire(m)?,
            None => MoveDurable::default(),
        },
        set: a.voters,
        awaits: a.awaits,
        recorded: recoveries_from_wire(&a.recovered),
    })
}

pub(crate) fn token_to_wire(t: Token) -> HoldToken {
    HoldToken {
        epoch: t.epoch,
        sequence: t.sequence,
    }
}

pub(crate) fn token_from_wire(t: HoldToken) -> Token {
    Token {
        epoch: t.epoch,
        sequence: t.sequence,
    }
}

pub(super) fn round_to_wire(r: RoundId) -> HoldRound {
    HoldRound {
        incarnation: r.incarnation,
        seq: r.seq,
    }
}

pub(super) fn round_from_wire(r: HoldRound) -> RoundId {
    RoundId {
        incarnation: r.incarnation,
        seq: r.seq,
    }
}

pub(super) fn holder_to_wire(h: Holder) -> HoldHolder {
    HoldHolder {
        worker: h.worker,
        incarnation: h.incarnation,
    }
}

pub(super) fn holder_from_wire(h: HoldHolder) -> Holder {
    Holder {
        worker: h.worker,
        incarnation: h.incarnation,
    }
}

pub(super) fn tenure_to_wire(t: &Tenure) -> HoldTenure {
    HoldTenure {
        token: token_to_wire(t.token),
        holder: holder_to_wire(t.holder),
    }
}

/// An open tenure that another voter keeps. What that voter may do with it
/// is its own matter, and does not travel.
pub(super) fn open_from_wire(t: HoldTenure) -> OpenTenure {
    OpenTenure {
        tenure: tenure_from_wire(t),
        proven: false,
        signs: false,
    }
}

pub(super) fn tenure_from_wire(t: HoldTenure) -> Tenure {
    Tenure {
        token: token_from_wire(t.token),
        holder: holder_from_wire(t.holder),
    }
}

pub(super) fn seal_to_wire(s: &VoteSeal) -> HoldSeal {
    HoldSeal {
        key: s.key.to_vec(),
        trust: s.trust,
        incarnation: s.incarnation,
        signature: s.signature.to_vec(),
    }
}

/// A seal from the wire; `None` unless the key has 32 bytes and the
/// signature 64.
pub(super) fn seal_from_wire(s: HoldSeal) -> Option<VoteSeal> {
    Some(VoteSeal {
        key: s.key.try_into().ok()?,
        trust: s.trust,
        incarnation: s.incarnation,
        signature: s.signature.try_into().ok()?,
    })
}

pub(crate) fn certificate_to_wire(c: &Certificate) -> HoldCertificate {
    HoldCertificate {
        token: token_to_wire(c.token),
        holder: holder_to_wire(c.holder),
        votes: c.votes.iter().map(seal_to_wire).collect(),
        moves: c.moves.iter().map(move_certificate_to_wire).collect(),
    }
}

pub(super) fn ballot_to_wire(b: Ballot) -> HoldBallot {
    HoldBallot {
        round: b.round,
        mover: b.mover,
    }
}

pub(super) fn ballot_from_wire(b: HoldBallot) -> Ballot {
    Ballot {
        round: b.round,
        mover: b.mover,
    }
}

pub(super) fn move_seal_to_wire(s: &MoveSeal) -> HoldMoveSeal {
    HoldMoveSeal {
        key: s.key.to_vec(),
        trust: s.trust,
        highest: token_to_wire(s.state.highest),
        holder: s.state.holder.map(holder_to_wire),
        released: s.state.released,
        open: s.state.open.iter().map(tenure_to_wire).collect(),
        signature: s.signature.to_vec(),
    }
}

pub(super) fn move_seal_from_wire(s: HoldMoveSeal) -> Option<MoveSeal> {
    Some(MoveSeal {
        key: s.key.try_into().ok()?,
        trust: s.trust,
        state: SealedState {
            highest: token_from_wire(s.highest),
            holder: s.holder.map(holder_from_wire),
            released: s.released,
            open: s.open.into_iter().map(tenure_from_wire).collect(),
        },
        signature: s.signature.try_into().ok()?,
    })
}

pub(crate) fn move_certificate_to_wire(m: &MoveCertificate) -> HoldMoveCertificate {
    HoldMoveCertificate {
        ballot: ballot_to_wire(m.ballot),
        from: m.from.clone(),
        to: m.to.clone(),
        seals: m.seals.iter().map(move_seal_to_wire).collect(),
    }
}

/// A move from the wire; `None` if a seal is malformed.
pub(crate) fn move_certificate_from_wire(m: HoldMoveCertificate) -> Option<MoveCertificate> {
    Some(MoveCertificate {
        ballot: ballot_from_wire(m.ballot),
        from: m.from,
        to: m.to,
        seals: m
            .seals
            .into_iter()
            .map(move_seal_from_wire)
            .collect::<Option<_>>()?,
    })
}

pub(crate) fn chain_to_wire(chain: &[MoveCertificate]) -> Vec<HoldMoveCertificate> {
    chain.iter().map(move_certificate_to_wire).collect()
}

pub(crate) fn chain_from_wire(chain: Vec<HoldMoveCertificate>) -> Option<Vec<MoveCertificate>> {
    chain.into_iter().map(move_certificate_from_wire).collect()
}

pub(super) fn sealed_to_wire(s: &Option<Sealed>) -> Option<HoldSealedMove> {
    s.as_ref().map(|(ballot, to)| HoldSealedMove {
        ballot: ballot_to_wire(*ballot),
        to: to.clone(),
    })
}

pub(super) fn sealed_from_wire(s: Option<HoldSealedMove>) -> Option<Sealed> {
    s.map(|s| (ballot_from_wire(s.ballot), s.to))
}

pub(crate) fn move_state_to_wire(m: &MoveDurable) -> HoldMoveState {
    HoldMoveState {
        promised: ballot_to_wire(m.promised),
        sealed: sealed_to_wire(&m.sealed),
        moves: chain_to_wire(&m.moves),
    }
}

/// What a voter keeps of moves, from storage; `None` if a seal is
/// malformed.
pub(crate) fn move_state_from_wire(m: HoldMoveState) -> Option<MoveDurable> {
    Some(MoveDurable {
        promised: ballot_from_wire(m.promised),
        sealed: sealed_from_wire(m.sealed),
        moves: chain_from_wire(m.moves)?,
    })
}

pub(crate) fn move_request_to_wire(r: &MoveRequest) -> HoldMoveRequest {
    match r {
        MoveRequest::Look { from } => HoldMoveRequest::Look { from: from.clone() },
        MoveRequest::Freeze { ballot, from } => HoldMoveRequest::Freeze {
            ballot: ballot_to_wire(*ballot),
            from: from.clone(),
        },
        MoveRequest::Seal { ballot, from, to } => HoldMoveRequest::Seal {
            ballot: ballot_to_wire(*ballot),
            from: from.clone(),
            to: to.clone(),
        },
        MoveRequest::Install { chain } => HoldMoveRequest::Install {
            chain: chain_to_wire(chain),
        },
    }
}

pub(crate) fn move_request_from_wire(r: HoldMoveRequest) -> Option<MoveRequest> {
    Some(match r {
        HoldMoveRequest::Look { from } => MoveRequest::Look { from },
        HoldMoveRequest::Freeze { ballot, from } => MoveRequest::Freeze {
            ballot: ballot_from_wire(ballot),
            from,
        },
        HoldMoveRequest::Seal { ballot, from, to } => MoveRequest::Seal {
            ballot: ballot_from_wire(ballot),
            from,
            to,
        },
        HoldMoveRequest::Install { chain } => MoveRequest::Install {
            chain: chain_from_wire(chain)?,
        },
    })
}

pub(crate) fn move_reply_to_wire(r: &MoveReply) -> HoldMoveReply {
    match r {
        MoveReply::Promised {
            ballot,
            sealed,
            moves,
        } => HoldMoveReply::Promised {
            ballot: ballot_to_wire(*ballot),
            sealed: sealed_to_wire(sealed),
            moves: chain_to_wire(moves),
        },
        MoveReply::Sealed { ballot, seal } => HoldMoveReply::Sealed {
            ballot: ballot_to_wire(*ballot),
            seal: move_seal_to_wire(seal),
        },
        MoveReply::Ready => HoldMoveReply::Ready,
        MoveReply::Installed => HoldMoveReply::Installed,
        MoveReply::Refused { promised } => HoldMoveReply::Refused {
            promised: ballot_to_wire(*promised),
        },
        MoveReply::Moved { chain } => HoldMoveReply::Moved {
            chain: chain_to_wire(chain),
        },
    }
}

pub(crate) fn move_reply_from_wire(r: HoldMoveReply) -> Option<MoveReply> {
    Some(match r {
        HoldMoveReply::Promised {
            ballot,
            sealed,
            moves,
        } => MoveReply::Promised {
            ballot: ballot_from_wire(ballot),
            sealed: sealed_from_wire(sealed),
            moves: chain_from_wire(moves)?,
        },
        HoldMoveReply::Sealed { ballot, seal } => MoveReply::Sealed {
            ballot: ballot_from_wire(ballot),
            seal: move_seal_from_wire(seal)?,
        },
        HoldMoveReply::Ready => MoveReply::Ready,
        HoldMoveReply::Installed => MoveReply::Installed,
        HoldMoveReply::Refused { promised } => MoveReply::Refused {
            promised: ballot_from_wire(promised),
        },
        HoldMoveReply::Moved { chain } => MoveReply::Moved {
            chain: chain_from_wire(chain)?,
        },
    })
}

/// A certificate in CBOR, as docs/protocol.md section 9.5 encodes it: the
/// form a component's `token.certificate` gives, and a sink receives with
/// an effect.
pub fn certificate_to_cbor(certificate: &Certificate) -> Vec<u8> {
    wire::to_cbor(&certificate_to_wire(certificate))
}

/// A certificate from CBOR; `None` if the bytes are not one. A decoded
/// certificate is not yet checked: a sink checks it against its voter set
/// ([`Certificate::verify`], or a [`Fence`]).
pub fn certificate_from_cbor(bytes: &[u8]) -> Option<Certificate> {
    certificate_from_wire(wire::from_cbor(bytes).ok()?)
}

/// A certificate from the wire; `None` if a seal is malformed.
pub(crate) fn certificate_from_wire(c: HoldCertificate) -> Option<Certificate> {
    Some(Certificate {
        token: token_from_wire(c.token),
        holder: holder_from_wire(c.holder),
        votes: c
            .votes
            .into_iter()
            .map(seal_from_wire)
            .collect::<Option<_>>()?,
        moves: chain_from_wire(c.moves)?,
    })
}

pub(super) fn vote_to_wire(v: &SignedVote) -> HoldVote {
    HoldVote {
        token: token_to_wire(v.token),
        holder: holder_to_wire(v.holder),
        seal: seal_to_wire(&v.seal),
    }
}

pub(super) fn vote_from_wire(v: HoldVote) -> Option<SignedVote> {
    Some(SignedVote {
        token: token_from_wire(v.token),
        holder: holder_from_wire(v.holder),
        seal: seal_from_wire(v.seal)?,
    })
}

pub(super) fn proof_to_wire(p: &Proof) -> HoldProof {
    HoldProof {
        first: vote_to_wire(&p.first),
        second: vote_to_wire(&p.second),
        certificate: p.certificate.as_ref().map(certificate_to_wire),
    }
}

pub(super) fn proof_from_wire(instance: Instance, p: HoldProof) -> Option<Proof> {
    let certificate = match p.certificate {
        Some(c) => Some(certificate_from_wire(c)?),
        None => None,
    };
    Some(Proof {
        instance,
        first: vote_from_wire(p.first)?,
        second: vote_from_wire(p.second)?,
        certificate,
    })
}

pub(crate) fn refusal_to_wire(r: Refusal) -> HoldRefusal {
    match r {
        Refusal::Recovering => HoldRefusal::Recovering,
        Refusal::Behind { version } => HoldRefusal::Behind { version },
        Refusal::Held { holder } => HoldRefusal::Held { holder },
        Refusal::Stale => HoldRefusal::Stale,
        Refusal::Superseded => HoldRefusal::Superseded,
        Refusal::Moving => HoldRefusal::Moving,
        Refusal::Unproven => HoldRefusal::Unproven,
        Refusal::NoPath => HoldRefusal::NoPath,
        Refusal::Named { holder } => HoldRefusal::Named { holder },
        Refusal::Dead => HoldRefusal::Dead,
    }
}

pub(super) fn refusal_from_wire(r: HoldRefusal) -> Refusal {
    match r {
        HoldRefusal::Recovering => Refusal::Recovering,
        HoldRefusal::Behind { version } => Refusal::Behind { version },
        HoldRefusal::Held { holder } => Refusal::Held { holder },
        HoldRefusal::Stale => Refusal::Stale,
        HoldRefusal::Superseded => Refusal::Superseded,
        HoldRefusal::Moving => Refusal::Moving,
        HoldRefusal::Unproven => Refusal::Unproven,
        HoldRefusal::NoPath => Refusal::NoPath,
        HoldRefusal::Named { holder } => Refusal::Named { holder },
        HoldRefusal::Dead => Refusal::Dead,
    }
}

pub(crate) fn request_to_wire(r: HoldRequest) -> wire::HoldRequest {
    match r {
        HoldRequest::PreVote {
            round,
            version,
            probe,
        } => wire::HoldRequest::PreVote {
            round: round_to_wire(round),
            version,
            probe,
        },
        HoldRequest::Grant {
            round,
            token,
            version,
        } => wire::HoldRequest::Grant {
            round: round_to_wire(round),
            token: token_to_wire(token),
            version,
        },
        HoldRequest::Confirm {
            round,
            token,
            version,
            certificate,
        } => wire::HoldRequest::Confirm {
            round: round_to_wire(round),
            token: token_to_wire(token),
            version,
            certificate: certificate.as_ref().map(certificate_to_wire),
        },
        HoldRequest::Release {
            round,
            token,
            successor,
            version,
            waits,
        } => wire::HoldRequest::Release {
            round: round_to_wire(round),
            token: token_to_wire(token),
            successor: successor.map(holder_to_wire),
            version,
            waits,
        },
    }
}

/// A request from the wire; `None` if its certificate is malformed.
pub(crate) fn request_from_wire(r: wire::HoldRequest) -> Option<HoldRequest> {
    Some(match r {
        wire::HoldRequest::PreVote {
            round,
            version,
            probe,
        } => HoldRequest::PreVote {
            round: round_from_wire(round),
            version,
            probe,
        },
        wire::HoldRequest::Grant {
            round,
            token,
            version,
        } => HoldRequest::Grant {
            round: round_from_wire(round),
            token: token_from_wire(token),
            version,
        },
        wire::HoldRequest::Confirm {
            round,
            token,
            version,
            certificate,
        } => HoldRequest::Confirm {
            round: round_from_wire(round),
            token: token_from_wire(token),
            version,
            certificate: match certificate {
                Some(c) => Some(certificate_from_wire(c)?),
                None => None,
            },
        },
        wire::HoldRequest::Release {
            round,
            token,
            successor,
            version,
            waits,
        } => HoldRequest::Release {
            round: round_from_wire(round),
            token: token_from_wire(token),
            successor: successor.map(holder_from_wire),
            version,
            waits,
        },
    })
}

pub(crate) fn reply_to_wire(r: HoldReply) -> wire::HoldReply {
    match r {
        HoldReply::PreVote {
            round,
            refusal,
            highest,
        } => wire::HoldReply::PreVote {
            round: round_to_wire(round),
            refusal: refusal.map(refusal_to_wire),
            highest: token_to_wire(highest),
        },
        HoldReply::Granted {
            round,
            token,
            holder,
        } => wire::HoldReply::Granted {
            round: round_to_wire(round),
            token: token_to_wire(token),
            holder: holder_to_wire(holder),
        },
        HoldReply::Confirmed {
            round,
            token,
            holder,
        } => wire::HoldReply::Confirmed {
            round: round_to_wire(round),
            token: token_to_wire(token),
            holder: holder_to_wire(holder),
        },
        HoldReply::Released { round } => wire::HoldReply::Released {
            round: round_to_wire(round),
        },
        HoldReply::Refused {
            round,
            refusal,
            highest,
        } => wire::HoldReply::Refused {
            round: round_to_wire(round),
            refusal: refusal_to_wire(refusal),
            highest: token_to_wire(highest),
        },
    }
}

pub(super) fn reply_from_wire(r: wire::HoldReply) -> HoldReply {
    match r {
        wire::HoldReply::PreVote {
            round,
            refusal,
            highest,
        } => HoldReply::PreVote {
            round: round_from_wire(round),
            refusal: refusal.map(refusal_from_wire),
            highest: token_from_wire(highest),
        },
        wire::HoldReply::Granted {
            round,
            token,
            holder,
        } => HoldReply::Granted {
            round: round_from_wire(round),
            token: token_from_wire(token),
            holder: holder_from_wire(holder),
        },
        wire::HoldReply::Confirmed {
            round,
            token,
            holder,
        } => HoldReply::Confirmed {
            round: round_from_wire(round),
            token: token_from_wire(token),
            holder: holder_from_wire(holder),
        },
        wire::HoldReply::Released { round } => HoldReply::Released {
            round: round_from_wire(round),
        },
        wire::HoldReply::Refused {
            round,
            refusal,
            highest,
        } => HoldReply::Refused {
            round: round_from_wire(round),
            refusal: refusal_from_wire(refusal),
            highest: token_from_wire(highest),
        },
    }
}

pub(crate) fn peer_to_wire(m: PeerMessage) -> HoldPeer {
    match m {
        PeerMessage::Back {
            rank,
            version,
            incarnation,
            token,
            claims,
        } => HoldPeer::Back {
            rank,
            version,
            incarnation,
            token: token_to_wire(token),
            claims,
        },
        PeerMessage::TakeOver {
            token,
            certificate,
            version,
            back,
            failed,
        } => HoldPeer::TakeOver {
            token: token_to_wire(token),
            certificate: certificate.as_ref().map(certificate_to_wire),
            version,
            back,
            failed,
        },
        PeerMessage::Unreleased { token, voter } => HoldPeer::Unreleased {
            token: token_to_wire(token),
            voter,
        },
    }
}

/// A message between candidates from the wire; `None` if its certificate
/// is malformed.
pub(super) fn peer_from_wire(m: HoldPeer) -> Option<PeerMessage> {
    Some(match m {
        HoldPeer::Back {
            rank,
            version,
            incarnation,
            token,
            claims,
        } => PeerMessage::Back {
            rank,
            version,
            incarnation,
            token: token_from_wire(token),
            claims,
        },
        HoldPeer::TakeOver {
            token,
            certificate,
            version,
            back,
            failed,
        } => PeerMessage::TakeOver {
            token: token_from_wire(token),
            certificate: match certificate {
                Some(c) => Some(certificate_from_wire(c)?),
                None => None,
            },
            version,
            back,
            failed,
        },
        HoldPeer::Unreleased { token, voter } => PeerMessage::Unreleased {
            token: token_from_wire(token),
            voter,
        },
    })
}
