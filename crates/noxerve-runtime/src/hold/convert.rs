//! The hold's messages and certificates in their wire form (protocol.md,
//! section 7.5), and back.

use super::*;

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

pub(super) fn seal_to_wire(s: &VoteSeal) -> HoldSeal {
    HoldSeal {
        key: s.key.to_vec(),
        trust: s.trust,
        signature: s.signature.to_vec(),
    }
}

/// A seal from the wire; `None` unless the key has 32 bytes and the
/// signature 64.
pub(super) fn seal_from_wire(s: HoldSeal) -> Option<VoteSeal> {
    Some(VoteSeal {
        key: s.key.try_into().ok()?,
        trust: s.trust,
        signature: s.signature.try_into().ok()?,
    })
}

pub(crate) fn certificate_to_wire(c: &Certificate) -> HoldCertificate {
    HoldCertificate {
        token: token_to_wire(c.token),
        holder: holder_to_wire(c.holder),
        votes: c.votes.iter().map(seal_to_wire).collect(),
    }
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
    }
}

pub(super) fn proof_from_wire(instance: Instance, p: HoldProof) -> Option<Proof> {
    Some(Proof {
        instance,
        first: vote_from_wire(p.first)?,
        second: vote_from_wire(p.second)?,
    })
}

pub(crate) fn refusal_to_wire(r: Refusal) -> HoldRefusal {
    match r {
        Refusal::Recovering => HoldRefusal::Recovering,
        Refusal::Behind { version } => HoldRefusal::Behind { version },
        Refusal::Held { holder } => HoldRefusal::Held { holder },
        Refusal::Stale => HoldRefusal::Stale,
        Refusal::Superseded => HoldRefusal::Superseded,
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
        } => wire::HoldRequest::Confirm {
            round: round_to_wire(round),
            token: token_to_wire(token),
            version,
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

pub(crate) fn request_from_wire(r: wire::HoldRequest) -> HoldRequest {
    match r {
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
        } => HoldRequest::Confirm {
            round: round_from_wire(round),
            token: token_from_wire(token),
            version,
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
    }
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
