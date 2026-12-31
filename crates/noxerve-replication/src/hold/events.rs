//! What a hold's parts tell each other beside requests and replies: the
//! messages between candidates, membership's verdicts for the voters, and
//! what a candidate asks its caller to do and reports.

use super::*;

/// A message between candidates.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum PeerMessage {
    /// From a candidate to a member that a voter named as holder: "I am
    /// back, at this rank and state version, in this lifetime". A holder
    /// hands the hold over to the sender if the sender claims it, ranks
    /// earlier and is not behind; a member that does not hold the hold
    /// releases whatever token a voter may still keep for it, up to
    /// `token`.
    Back {
        /// The sender's rank.
        rank: u32,
        /// The sender's state version.
        version: u64,
        /// The sender's incarnation.
        incarnation: Incarnation,
        /// The newest epoch that a voter which named the receiver as holder
        /// keeps for it.
        token: Stamp,
        /// The sender wants the hold until it has it ([`Wish::Hold`]): a
        /// holder that ranks later gives way. Without it, the holder keeps
        /// the hold.
        claims: bool,
    },
    /// To a successor, from the former holder: with a certificate, "you
    /// hold this epoch"; without one and with `failed`, the handover did
    /// not gather a quorum, "ask now"; without either, to a member whose
    /// claim the sender does not take, no handover comes.
    TakeOver {
        /// The epoch after the one the sender held: the successor's, if a
        /// quorum voted for it.
        token: Stamp,
        /// The certificate of the successor's epoch.
        certificate: Option<Certificate>,
        /// The sender's state version: the successor holds only at this
        /// version or a newer one.
        version: u64,
        /// It answers the receiver's [`Back`](Self::Back): a receiver that
        /// no longer wants the hold lets it go.
        back: bool,
        /// The handover to the receiver did not gather a quorum, the sender
        /// releases the epoch it held instead, and the receiver asks.
        /// Without it, a take-over without a certificate says only that no
        /// handover comes, and starts nothing.
        failed: bool,
    },
    /// To a member that claimed the sender's hold, from a member that does
    /// not hold: "my release of `token` found no way to `voter`, which
    /// keeps it for me". The receiver counts that voter out of reach while
    /// it waits on voters that named the sender, until it hears from the
    /// voter again.
    Unreleased {
        /// The epoch released.
        token: Stamp,
        /// The voter that no way took the release to.
        voter: WorkerId,
    },
}

/// How much a member wants the hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Wish {
    /// It does not want the hold, and releases what a voter keeps for it.
    Nothing,
    /// It makes one attempt: it takes the hold if nobody has it.
    Attempt,
    /// It wants the hold until it has it: a holder that ranks later gives
    /// way to it.
    Hold,
}

/// What membership says about a member's current lifetime.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Verdict {
    /// Alive, or back with a refutation.
    Alive,
    /// Suspected, not declared: a voter treats it as alive.
    Suspect,
    /// Declared dead, or left: its lifetime is over.
    Dead,
}

/// Why a holder stopped acting.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StopReason {
    /// A newer epoch exists, or a majority of the voters no longer answers
    /// the holder's own.
    Superseded,
    /// A voter knows a newer state version than the holder's own: the
    /// holder's state is behind.
    Behind,
    /// Too few voters are in reach for any confirm round to succeed.
    OutOfReach,
    /// It released the hold.
    Released,
    /// It is handing the hold over to `successor`.
    HandingOver {
        /// The lifetime the hold goes to.
        successor: Holder,
    },
}

/// Something the caller should know about.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum HoldEvent {
    /// This member has the hold under `token` and may act from now on,
    /// sending the token and its certificate with every effect.
    Acquired {
        /// The epoch.
        token: Stamp,
        /// The votes of a quorum for it.
        certificate: Certificate,
    },
    /// A majority of the voters answered that `token` is still their newest
    /// and this member's.
    Confirmed {
        /// The epoch.
        token: Stamp,
    },
    /// This member still has the hold under `token`, as far as it knows,
    /// but too few voters can be asked now to confirm it: another may have
    /// a newer epoch. It is said once, until a confirm succeeds. For work
    /// that no fence protects, which may pause until
    /// [`Confirmed`](Self::Confirmed).
    Unconfirmed {
        /// The epoch.
        token: Stamp,
    },
    /// This member must stop acting now.
    Stopped {
        /// The token it held.
        token: Stamp,
        /// Why.
        reason: StopReason,
    },
    /// A majority took a release of `token`: no voter of it keeps the
    /// hold for this member.
    Released {
        /// The token released.
        token: Stamp,
    },
    /// A quorum granted the next epoch to the successor.
    HandedOver {
        /// The token that was held.
        token: Stamp,
        /// The successor.
        successor: Holder,
        /// The successor's certificate.
        certificate: Certificate,
    },
    /// A handover did not gather a quorum for the successor: the hold was
    /// released instead, and the successor was told to ask.
    NotHandedOver {
        /// The token that was held.
        token: Stamp,
        /// The successor.
        successor: Holder,
    },
    /// A voter refused the attempt under way. An answer that does not count
    /// in the attempt, to an earlier round say, is none of these.
    Refused {
        /// Why.
        refusal: Refusal,
        /// The newest token the voter has granted. Of two voters that name
        /// different holders, the one with the newer token knows more.
        highest: Stamp,
    },
    /// A voter promised a move of the voter set ([`Refusal::Moving`]): the
    /// set grants and confirms nothing until the move is installed. Run a
    /// move of the set, which completes the one under way
    /// ([`Mover`]), then hand its moves to [`HoldCandidate::moved`].
    Moving,
}

/// What a candidate asks the caller to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Output {
    /// Send a request to a voter.
    Request(WorkerId, HoldRequest),
    /// Send a message to another candidate.
    Peer(WorkerId, PeerMessage),
    /// Report an event.
    Event(HoldEvent),
    /// Tell a voter that pre-votes of this candidate up to this round wait
    /// no more, and that it names this candidate no more.
    Withdraw(WorkerId, RoundId),
}
