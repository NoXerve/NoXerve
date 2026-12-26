//! Moving a hold to a larger voter set: the hold's growth.
//!
//! A hold first used while the group had fewer workers than its voter
//! count is held by a set smaller than that count, and is only as durable
//! as those few voters. Its set grows by a **move**: a round of Paxos on
//! the old set `V` whose value is the new set `T`, then the hand-over of
//! the old set's epochs to `T`. It is the hold's form of a register's
//! growth (freeze, seal, install).
//!
//! - **Look.** A mover first asks the voters of `T` whether they can vote,
//!   and goes on once a quorum of `T` can ([`MoveReply::Ready`]): one that
//!   lost its state and has not recovered does not answer. Until then
//!   nothing is asked of `V` that stops it, so the hold goes on there for as
//!   long as it takes, and a move given up leaves nothing behind.
//! - **Freeze.** A mover sends its ballot to `V`. A voter that promises it
//!   ([`MoveReply::Promised`]) refuses every grant, confirm and release for
//!   `V` from then on ([`Refusal::Moving`](super::Refusal::Moving)): with a quorum frozen, no
//!   quorum of `V` grants or confirms anything more. Its promise reports
//!   the move it sealed, if any, and the moves that brought the hold to `V`.
//! - **Seal.** The mover takes the new set of the sealed move with the
//!   largest ballot among the promises, or its own if none, and asks `V`
//!   to seal it under its ballot. A voter that has promised no larger
//!   ballot signs a [`MoveSeal`]: "the hold moves from `V` to `T` under
//!   ballot `b`; my newest epoch is `x`, which I keep for `H`, or which `H`
//!   released; and these are the open tenures I keep". The seals of a quorum of `V` for one ballot and one `T` are
//!   the [`MoveCertificate`]. As in Paxos, a later ballot adopts the set
//!   that an earlier one may have sealed on a quorum, so every certificate
//!   of a move of `V` names one `T`.
//! - **Install.** The mover sends the certificate, with the moves before
//!   it, to `V` and `T`, until a quorum of `T` installed it. A voter of `T`
//!   whose newest epoch is below the certificate's **floor**, the newest
//!   any seal reports, takes the floor. It keeps every tenure that may be
//!   held by what the seals say as an [open tenure](super::OpenTenure)
//!   ([`MoveCertificate::may_be_held`]): those that a quorum of `V` may have
//!   granted, counting the voters that did not seal, and that nobody saw
//!   released. A voter of `V` not in `T` is pinned to `T` and keeps the
//!   certificate, which it hands to whoever asks it about `V`, and its
//!   state, so that it never forgets an epoch it voted in.
//!
//! **No epoch is held twice.** A quorum of `V` sealed, so it meets every
//! quorum of `V` that granted an epoch: every epoch certified under `V` is
//! at most the floor. After the freeze no quorum of `V` grants anything.
//! Under `T`, a voter grants only epochs above its newest, which is at
//! least the floor. It signs a vote for one up to the floor only for a
//! holder that shows the certificate of that epoch, and only if it never
//! voted for another lifetime in it. So the holder of such an epoch is the
//! one under `V`, if any, and every later epoch is new.
//!
//! **Fences.** A [`Fence`](super::Fence) pinned to `V` refuses a
//! certificate of `T`'s voters until it takes the move: the certificate of
//! a quorum of the set it pinned that names `T`. It then checks votes by
//! `T`'s workers, whose ids their keys give, and takes one of `V`'s voters
//! only for an epoch up to the floor. A holder sends the moves with its
//! certificate ([`Certificate::moves`](super::Certificate::moves)).
//!
//! **Holder across the move.** A holder's confirm during the freeze is
//! refused ([`Refusal::Moving`](super::Refusal::Moving)), never granted on
//! `V`. Once installed, the voters of `T` grant nothing while an open tenure
//! may be held, so a holder that lives keeps its epoch, also if a rival had
//! asked for the same epoch, or for a newer one, and some voter of `V`
//! granted it. It confirms its epoch on `T` with its certificate.
//!
//! **A set that came by a move is never known without its moves.** Its name
//! alone says nothing of the floor, so a voter that learns the name only, as
//! its worker joins, [awaits](super) the moves and answers `recovering` until
//! it has them.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use noxerve_placement::WorkerId;

use super::tenures::{self, Word};
use super::{
    CertificateError, Faults, Fencing, Holder, Instance, Scheme, Signature, Signer, Tenure,
    VoterDurable, VoterKey, lp, u64s,
};
use crate::{Incarnation, Stamp};

/// The context that begins every signed move seal.
pub const MOVE_CONTEXT: &[u8] = b"noxerve hold move\0";

/// The ballot of a move: a mover's attempt, ordered by `round`, then by
/// the mover.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Ballot {
    /// Counts a mover's attempts; above every ballot it was refused for.
    pub round: u64,
    /// The worker that moves.
    pub mover: WorkerId,
}

impl Ballot {
    /// Whether a voter has promised any move: the zero ballot is none.
    pub fn is_none(&self) -> bool {
        *self == Ballot::default()
    }

    /// The first ballot of `mover` above `other`.
    pub fn above(other: Ballot, mover: WorkerId) -> Ballot {
        Ballot {
            round: other.round.saturating_add(1),
            mover,
        }
    }
}

/// A move as a voter seals it: from one set to another, under a ballot.
#[derive(Clone, Copy, Debug)]
pub struct MoveOf<'a> {
    /// The hold instance.
    pub instance: &'a Instance,
    /// The ballot.
    pub ballot: Ballot,
    /// The set that moves, sorted.
    pub from: &'a [WorkerId],
    /// The set it moves to, sorted.
    pub to: &'a [WorkerId],
}

/// What a voter says of its epochs when it seals a move.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SealedState {
    /// Its newest epoch.
    pub highest: Stamp,
    /// The lifetime it granted that epoch to, if it granted it.
    pub holder: Option<Holder>,
    /// That lifetime released it.
    pub released: bool,
    /// The open tenures it keeps, newest first.
    pub open: Vec<Tenure>,
}

impl SealedState {
    fn of(d: &VoterDurable) -> Self {
        Self {
            highest: d.highest,
            holder: d.holder,
            released: d.holder.is_some() && d.released,
            open: d.open_tenures(),
        }
    }

    fn word(&self) -> Word<'_> {
        Word {
            vote: self.holder.map(|holder| Tenure {
                token: self.highest,
                holder,
            }),
            released: self.released,
            open: &self.open,
        }
    }
}

/// The bytes a voter signs to seal `of`, under trust epoch `trust`, with
/// what it says of its epochs:
///
/// ```text
/// "noxerve hold move" 0x00 ‖ lp(instance) ‖ trust ‖ ballot.round ‖ ballot.mover
///   ‖ |from| ‖ from… ‖ |to| ‖ to… ‖ highest.epoch ‖ highest.sequence
///   ‖ kept ‖ holder.worker ‖ holder.incarnation
///   ‖ |open| ‖ (token.epoch ‖ token.sequence ‖ holder.worker ‖ holder.incarnation)…
/// ```
///
/// with `from` and `to` worker ids in ascending order, `kept` one byte (0
/// and zero holder fields if the voter granted the epoch to nobody, 1 if it
/// keeps it for the holder, 2 if the holder released it), and every other
/// integer as 8 bytes, big-endian.
pub fn move_message(of: MoveOf<'_>, trust: u64, state: &SealedState) -> Vec<u8> {
    let mut out = MOVE_CONTEXT.to_vec();
    lp(&mut out, of.instance.as_bytes());
    u64s(&mut out, &[trust, of.ballot.round, of.ballot.mover]);
    u64s(&mut out, &[of.from.len() as u64]);
    u64s(&mut out, of.from);
    u64s(&mut out, &[of.to.len() as u64]);
    u64s(&mut out, of.to);
    u64s(&mut out, &[state.highest.epoch, state.highest.sequence]);
    out.push(match state.holder {
        None => 0,
        Some(_) if !state.released => 1,
        Some(_) => 2,
    });
    let h = state.holder.unwrap_or(Holder {
        worker: 0,
        incarnation: 0,
    });
    u64s(&mut out, &[h.worker, h.incarnation]);
    u64s(&mut out, &[state.open.len() as u64]);
    for Tenure {
        token: t,
        holder: h,
    } in &state.open
    {
        u64s(&mut out, &[t.epoch, t.sequence, h.worker, h.incarnation]);
    }
    out
}

/// One voter's seal of a move.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MoveSeal {
    /// The voter's key.
    pub key: VoterKey,
    /// The trust epoch the seal was made under.
    pub trust: u64,
    /// What the voter says of its epochs.
    pub state: SealedState,
    /// The signature of [`move_message`].
    pub signature: Signature,
}

impl fmt::Debug for MoveSeal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = &self.state;
        write!(
            f,
            "MoveSeal({:02x}{:02x}.. e{}.{}",
            self.key[0], self.key[1], s.highest.epoch, s.highest.sequence
        )?;
        if let Some(h) = s.holder {
            let how = if s.released { "released by" } else { "for" };
            write!(f, " {how} {}@{}", h.worker, h.incarnation)?;
        }
        for t in &s.open {
            let h = t.holder;
            write!(
                f,
                ", e{} open for {}@{}",
                t.token.epoch, h.worker, h.incarnation
            )?;
        }
        f.write_str(")")
    }
}

impl MoveSeal {
    /// Seals the move `of` with what the voter says of its epochs.
    pub fn sign(of: MoveOf<'_>, trust: u64, state: SealedState, signer: &dyn Signer) -> Self {
        Self {
            key: signer.key(),
            trust,
            signature: signer.sign(&move_message(of, trust, &state)),
            state,
        }
    }

    /// Whether the signature is valid for the move.
    pub fn verify(&self, of: MoveOf<'_>, scheme: Scheme) -> bool {
        let message = move_message(of, self.trust, &self.state);
        scheme.verify(&self.key, &message, &self.signature)
    }
}

/// The seals of a quorum of `from` for one move: the proof that the hold
/// moved from `from` to `to`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MoveCertificate {
    /// The ballot the move was sealed under.
    pub ballot: Ballot,
    /// The old set, sorted.
    pub from: Vec<WorkerId>,
    /// The new set, sorted.
    pub to: Vec<WorkerId>,
    /// The seals, one per voter of `from`.
    pub seals: Vec<MoveSeal>,
}

impl MoveCertificate {
    /// The move that the seals are of.
    fn of<'a>(&'a self, instance: &'a Instance) -> MoveOf<'a> {
        MoveOf {
            instance,
            ballot: self.ballot,
            from: &self.from,
            to: &self.to,
        }
    }

    /// Checks the seals: each by a key whose owner is a voter of `from`,
    /// each owner once, each valid, and a quorum of `from`.
    pub fn verify(
        &self,
        instance: &Instance,
        faults: Faults,
        scheme: Scheme,
    ) -> Result<(), CertificateError> {
        let mut owners = BTreeSet::new();
        for s in &self.seals {
            let owner = scheme.owner(&s.key);
            if self.from.binary_search(&owner).is_err() {
                return Err(CertificateError::NotAVoter);
            }
            if !owners.insert(owner) {
                return Err(CertificateError::Repeated);
            }
            if !s.verify(self.of(instance), scheme) {
                return Err(CertificateError::BadSignature);
            }
        }
        let quorum = faults.quorum(self.from.len());
        if owners.len() < quorum {
            return Err(CertificateError::TooFew {
                votes: owners.len(),
                quorum,
            });
        }
        Ok(())
    }

    /// The newest epoch any seal reports: every epoch certified under
    /// `from` is at most this one.
    pub fn floor(&self) -> Stamp {
        self.seals
            .iter()
            .map(|s| s.state.highest)
            .max()
            .unwrap_or_default()
    }

    /// The tenures that may still be held when the set moved, newest first,
    /// one for each start that may hold: the voters of the new set keep
    /// them as open tenures.
    pub fn may_be_held(&self, faults: Faults) -> Vec<Tenure> {
        let words: Vec<Word<'_>> = self.seals.iter().map(|s| s.state.word()).collect();
        let missing = self.from.len().saturating_sub(words.len());
        tenures::may_be_held(&words, missing, faults.quorum(self.from.len()))
    }
}

/// Checks that `chain` is a chain of moves from `from`: each certificate
/// valid and from the set the one before moved to. Returns the set it
/// ends at.
pub fn follow(
    chain: &[MoveCertificate],
    from: &[WorkerId],
    instance: &Instance,
    faults: Faults,
    scheme: Scheme,
) -> Result<Vec<WorkerId>, CertificateError> {
    let mut set = from.to_vec();
    for c in chain {
        if c.from != set {
            return Err(CertificateError::NotAVoter);
        }
        c.verify(instance, faults, scheme)?;
        set.clone_from(&c.to);
    }
    Ok(set)
}

/// A move a voter sealed: the ballot, and the set it moves to.
pub type Sealed = (Ballot, Vec<WorkerId>);

/// What a voter keeps of moves, besides its [`VoterDurable`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct MoveDurable {
    /// The largest ballot of a move of the voter's set it promised; zero
    /// for none. While it is not zero the voter is **frozen**: it grants,
    /// confirms and releases nothing for its set.
    pub promised: Ballot,
    /// The move of its set it sealed, if any: the ballot and the new set.
    pub sealed: Option<Sealed>,
    /// The moves that brought the hold to the set the voter is pinned to,
    /// oldest first.
    pub moves: Vec<MoveCertificate>,
}

impl MoveDurable {
    /// Whether the voter promised a move of its set.
    pub fn frozen(&self) -> bool {
        !self.promised.is_none()
    }
}

/// A request of a mover to a voter.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum MoveRequest {
    /// "Can you vote?", to a voter of the new set. One that lost its state
    /// and knows no set of the hold recovers on `from`.
    Look {
        /// The set that moves, sorted.
        from: Vec<WorkerId>,
    },
    /// "Promise ballot `ballot` for a move of `from`."
    Freeze {
        /// The ballot.
        ballot: Ballot,
        /// The set that moves, sorted.
        from: Vec<WorkerId>,
    },
    /// "Seal the move of `from` to `to` under `ballot`."
    Seal {
        /// The ballot.
        ballot: Ballot,
        /// The set that moves, sorted.
        from: Vec<WorkerId>,
        /// The set it moves to, sorted.
        to: Vec<WorkerId>,
    },
    /// "Take these moves; the last one ends at the hold's set."
    Install {
        /// The moves, oldest first.
        chain: Vec<MoveCertificate>,
    },
}

/// A voter's answer to a mover.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum MoveReply {
    /// The voter can vote: it knows what it voted for before.
    Ready,
    /// The voter promised `ballot`.
    Promised {
        /// The ballot.
        ballot: Ballot,
        /// The move it sealed, if any.
        sealed: Option<Sealed>,
        /// The moves that brought the hold to the voter's set.
        moves: Vec<MoveCertificate>,
    },
    /// The voter sealed the move under `ballot`.
    Sealed {
        /// The ballot.
        ballot: Ballot,
        /// The seal.
        seal: MoveSeal,
    },
    /// The voter installed the move, or had.
    Installed,
    /// The voter promised a larger ballot.
    Refused {
        /// That ballot.
        promised: Ballot,
    },
    /// The voter's set moved already: these are the moves, the last of
    /// which ends at the set it is pinned to now.
    Moved {
        /// The moves, oldest first.
        chain: Vec<MoveCertificate>,
    },
}

/// A voter's decision on a move request: the answer, and what to store
/// before it leaves.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MoveVote {
    /// The answer.
    pub reply: MoveReply,
    /// The voter's new state, if it changes.
    pub store: Option<VoterDurable>,
    /// The voter's new move state, if it changes.
    pub moving: Option<MoveDurable>,
    /// The set the voter is pinned to from now on, if it changes.
    pub pin: Option<Vec<WorkerId>>,
}

/// What a voter needs to decide on a move request, besides its state.
#[derive(Clone, Copy)]
pub struct MoveContext<'a> {
    /// The voter's worker.
    pub me: WorkerId,
    /// The hold instance.
    pub instance: &'a Instance,
    /// The fault model of every voter set of the hold.
    pub faults: Faults,
    /// How signatures are checked.
    pub scheme: Scheme,
    /// The trust epoch to seal under.
    pub trust: u64,
    /// The voter's key.
    pub signer: &'a dyn Signer,
}

/// Decides on a move request to a voter with state `durable` and
/// `moving`, pinned to `set` (empty if not pinned). Changes nothing: the
/// [`MoveVote`] says what to store before the answer leaves.
pub fn decide(
    durable: &VoterDurable,
    moving: &MoveDurable,
    set: &[WorkerId],
    request: &MoveRequest,
    cx: &MoveContext<'_>,
) -> MoveVote {
    let answer = |reply| MoveVote {
        reply,
        store: None,
        moving: None,
        pin: None,
    };
    match request {
        MoveRequest::Look { .. } => answer(MoveReply::Ready),
        MoveRequest::Freeze { ballot, from } => {
            if from.as_slice() != set {
                return answer(MoveReply::Moved {
                    chain: moving.moves.clone(),
                });
            }
            // The ballot it promised is promised again: the mover's
            // freeze went again, as one whose promise was lost does, and
            // a refusal of its own ballot would leave it waiting.
            #[cfg(test)]
            let own =
                REFUSES_ITS_OWN_FREEZE.with(std::cell::Cell::get) && *ballot == moving.promised;
            #[cfg(not(test))]
            let own = false;
            if *ballot < moving.promised || own {
                return answer(MoveReply::Refused {
                    promised: moving.promised,
                });
            }
            let next = MoveDurable {
                promised: *ballot,
                ..moving.clone()
            };
            MoveVote {
                reply: MoveReply::Promised {
                    ballot: *ballot,
                    sealed: moving.sealed.clone(),
                    moves: moving.moves.clone(),
                },
                store: None,
                moving: (next != *moving).then_some(next),
                pin: None,
            }
        }
        MoveRequest::Seal { ballot, from, to } => {
            if from.as_slice() != set {
                return answer(MoveReply::Moved {
                    chain: moving.moves.clone(),
                });
            }
            if *ballot < moving.promised {
                return answer(MoveReply::Refused {
                    promised: moving.promised,
                });
            }
            let of = MoveOf {
                instance: cx.instance,
                ballot: *ballot,
                from,
                to,
            };
            let seal = MoveSeal::sign(of, cx.trust, SealedState::of(durable), cx.signer);
            let next = MoveDurable {
                promised: *ballot,
                sealed: Some((*ballot, to.clone())),
                moves: moving.moves.clone(),
            };
            MoveVote {
                reply: MoveReply::Sealed {
                    ballot: *ballot,
                    seal,
                },
                store: None,
                moving: (next != *moving).then_some(next),
                pin: None,
            }
        }
        MoveRequest::Install { chain } => install(durable, moving, set, chain, cx),
    }
}

/// The decision on an install of `chain`. A voter that is on the set the
/// chain ends at already has installed it if it keeps its moves: one that
/// took that set as a first one knows no floor of it, and takes the moves.
fn install(
    durable: &VoterDurable,
    moving: &MoveDurable,
    set: &[WorkerId],
    chain: &[MoveCertificate],
    cx: &MoveContext<'_>,
) -> MoveVote {
    let answer = |reply| MoveVote {
        reply,
        store: None,
        moving: None,
        pin: None,
    };
    let moved = || MoveReply::Moved {
        chain: moving.moves.clone(),
    };
    let Some(last) = chain.last() else {
        return answer(moved());
    };
    let here = set == last.to.as_slice();
    if here && moving.moves.len() >= chain.len() {
        return answer(MoveReply::Installed);
    }
    // The part of the chain from the voter's set on; all of it for a voter
    // that has no set, or none that a move made.
    let start = match set.is_empty() || here {
        true => Some(0),
        false => chain.iter().position(|c| c.from == set),
    };
    let valid = start.is_some_and(|i| {
        let first = &chain[i].from;
        follow(&chain[i..], first, cx.instance, cx.faults, cx.scheme).is_ok()
    });
    if !valid {
        return answer(moved());
    }
    let next = match last.to.contains(&cx.me) {
        true => durable.raised(last.floor(), &last.may_be_held(cx.faults)),
        false => durable.clone(),
    };
    let moving = match here {
        true => MoveDurable {
            moves: chain.to_vec(),
            ..moving.clone()
        },
        false => MoveDurable {
            moves: chain.to_vec(),
            ..MoveDurable::default()
        },
    };
    MoveVote {
        reply: MoveReply::Installed,
        store: (next != *durable).then_some(next),
        moving: Some(moving),
        pin: Some(last.to.clone()),
    }
}

#[cfg(test)]
thread_local! {
    /// A planted bug, for the test that finds it: a voter refuses a freeze
    /// of the ballot it promised.
    pub(super) static REFUSES_ITS_OWN_FREEZE: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

/// A move's stage, for a [`Mover`].
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Stage {
    Look,
    Freeze,
    Seal,
    Install,
    Done,
    Refused(Ballot),
    GaveUp,
}

/// How a move ended.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum MoveOutcome {
    /// A quorum of the new set installed the moves; the last ends at it.
    Moved {
        /// The moves, oldest first.
        chain: Vec<MoveCertificate>,
    },
    /// A voter promised a larger ballot: move again above it.
    Refused {
        /// That ballot.
        promised: Ballot,
    },
    /// No quorum answered in the attempt's rounds.
    GaveUp,
}

/// One move of a hold's voter set, as its mover runs it: the look at the
/// new set, the freeze and seal on the old set, then the install on the new
/// one. Its only notion
/// of time is its own rounds ([`Mover::tick`]).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Mover {
    instance: Instance,
    faults: Faults,
    scheme: Scheme,
    ballot: Ballot,
    from: Vec<WorkerId>,
    /// The new set: the mover's own until a promise names a sealed one.
    to: Vec<WorkerId>,
    stage: Stage,
    /// The voters of the new set that can vote.
    ready: BTreeSet<WorkerId>,
    promised: BTreeMap<WorkerId, (Option<Sealed>, Vec<MoveCertificate>)>,
    seals: BTreeMap<WorkerId, MoveSeal>,
    installed: BTreeSet<WorkerId>,
    /// The voters' lifetimes, and the recoveries that ended some.
    fencing: Fencing,
    /// The incarnation of each voter whose answer counts.
    lives: BTreeMap<WorkerId, Incarnation>,
    /// The moves into `from`, then the new one once sealed.
    chain: Vec<MoveCertificate>,
    age: u64,
    quiet: u64,
    resend: u64,
    attempt: u64,
}

impl Mover {
    /// Starts a move of `from` to `to` under `ballot`, after the moves
    /// `chain` that brought the hold to `from`. Unanswered requests go out
    /// again every `resend` rounds; the move is given up after `attempt`
    /// rounds without an end.
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        instance: Instance,
        faults: Faults,
        scheme: Scheme,
        ballot: Ballot,
        from: Vec<WorkerId>,
        to: Vec<WorkerId>,
        chain: Vec<MoveCertificate>,
        resend: u64,
        attempt: u64,
    ) -> (Self, Vec<(WorkerId, MoveRequest)>) {
        let mut m = Self {
            instance,
            faults,
            scheme,
            ballot,
            from,
            to,
            stage: Stage::Look,
            ready: BTreeSet::new(),
            promised: BTreeMap::new(),
            seals: BTreeMap::new(),
            installed: BTreeSet::new(),
            fencing: Fencing::default(),
            lives: BTreeMap::new(),
            chain,
            age: 0,
            quiet: 0,
            resend: resend.max(1),
            attempt: attempt.max(1),
        };
        let out = m.send();
        (m, out)
    }

    /// The ballot.
    pub fn ballot(&self) -> Ballot {
        self.ballot
    }

    /// The set that moves.
    pub fn from(&self) -> &[WorkerId] {
        &self.from
    }

    /// The set it moves to, as far as the mover knows yet.
    pub fn to(&self) -> &[WorkerId] {
        &self.to
    }

    /// How the move ended, once it did.
    pub fn outcome(&self) -> Option<MoveOutcome> {
        match &self.stage {
            Stage::Done => Some(MoveOutcome::Moved {
                chain: self.chain.clone(),
            }),
            Stage::Refused(promised) => Some(MoveOutcome::Refused {
                promised: *promised,
            }),
            Stage::GaveUp => Some(MoveOutcome::GaveUp),
            _ => None,
        }
    }

    /// The requests of the current stage, to every voter that has not
    /// answered it.
    fn send(&mut self) -> Vec<(WorkerId, MoveRequest)> {
        self.quiet = 0;
        match self.stage {
            Stage::Look => {
                let asked = self.to.iter().filter(|w| !self.ready.contains(w));
                let from = || self.from.clone();
                asked
                    .map(|&w| (w, MoveRequest::Look { from: from() }))
                    .collect()
            }
            Stage::Freeze => self
                .from
                .iter()
                .filter(|w| !self.promised.contains_key(w))
                .map(|&w| {
                    (
                        w,
                        MoveRequest::Freeze {
                            ballot: self.ballot,
                            from: self.from.clone(),
                        },
                    )
                })
                .collect(),
            Stage::Seal => self
                .from
                .iter()
                .filter(|w| !self.seals.contains_key(w))
                .map(|&w| {
                    (
                        w,
                        MoveRequest::Seal {
                            ballot: self.ballot,
                            from: self.from.clone(),
                            to: self.to.clone(),
                        },
                    )
                })
                .collect(),
            Stage::Install => {
                let all: BTreeSet<WorkerId> = self.from.iter().chain(&self.to).copied().collect();
                all.into_iter()
                    .filter(|w| !self.installed.contains(w))
                    .map(|w| {
                        (
                            w,
                            MoveRequest::Install {
                                chain: self.chain.clone(),
                            },
                        )
                    })
                    .collect()
            }
            _ => Vec::new(),
        }
    }

    /// Takes in that the next answer from voter `from` comes from its
    /// incarnation `incarnation`, and names the recoveries `recovered`, as
    /// [`super::HoldCandidate::lifetime_of`] does: a promise, seal or install of a
    /// voter's lifetime that a recovery ended counts for nothing, and is
    /// asked for again.
    pub fn lifetime_of(
        &mut self,
        from: WorkerId,
        incarnation: Incarnation,
        recovered: &[(WorkerId, Incarnation)],
    ) {
        for (voter, inc) in self.fencing.learn(from, incarnation, recovered) {
            if self.lives.get(&voter).is_some_and(|&l| l < inc) {
                self.lives.remove(&voter);
                self.ready.remove(&voter);
                self.promised.remove(&voter);
                self.seals.remove(&voter);
                self.installed.remove(&voter);
            }
        }
    }

    /// Takes the answer of voter `from` and gives the requests that follow.
    pub fn handle(&mut self, from: WorkerId, reply: MoveReply) -> Vec<(WorkerId, MoveRequest)> {
        let life = self.fencing.current(from);
        if !self.fencing.counts(from, life) {
            return Vec::new();
        }
        self.lives.insert(from, life);
        match (self.stage.clone(), reply) {
            (Stage::Look, MoveReply::Ready) if self.to.contains(&from) => {
                self.ready.insert(from);
                if self.ready.len() < self.faults.quorum(self.to.len()) {
                    return Vec::new();
                }
                self.stage = Stage::Freeze;
                self.send()
            }
            (Stage::Freeze | Stage::Seal, MoveReply::Refused { promised })
                if promised > self.ballot =>
            {
                self.stage = Stage::Refused(promised);
                Vec::new()
            }
            (Stage::Freeze | Stage::Seal | Stage::Install, MoveReply::Moved { chain }) => {
                self.moved(chain)
            }
            (
                Stage::Freeze,
                MoveReply::Promised {
                    ballot,
                    sealed,
                    moves,
                    ..
                },
            ) if ballot == self.ballot && self.from.contains(&from) => {
                self.promised.insert(from, (sealed, moves));
                if self.promised.len() < self.faults.quorum(self.from.len()) {
                    return Vec::new();
                }
                // The sealed move with the largest ballot, as Paxos adopts
                // the value accepted under the largest ballot.
                if let Some((_, to)) = self
                    .promised
                    .values()
                    .filter_map(|(s, _)| s.clone())
                    .max_by_key(|(b, _)| *b)
                {
                    self.to = to;
                }
                if let Some(moves) = self
                    .promised
                    .values()
                    .map(|(_, m)| m)
                    .max_by_key(|m| m.len())
                    && moves.len() > self.chain.len()
                {
                    self.chain.clone_from(moves);
                }
                // No voter sealed a move, and the mover has no other set
                // to move to: a set never moves to itself, which would
                // let it move twice.
                if self.to == self.from {
                    self.stage = Stage::GaveUp;
                    return Vec::new();
                }
                self.stage = Stage::Seal;
                self.send()
            }
            (Stage::Seal, MoveReply::Sealed { ballot, seal })
                if ballot == self.ballot
                    && self.from.contains(&from)
                    && self.scheme.owner(&seal.key) == from
                    && seal.verify(
                        MoveOf {
                            instance: &self.instance,
                            ballot,
                            from: &self.from,
                            to: &self.to,
                        },
                        self.scheme,
                    ) =>
            {
                self.seals.insert(from, seal);
                if self.seals.len() < self.faults.quorum(self.from.len()) {
                    return Vec::new();
                }
                self.chain.push(MoveCertificate {
                    ballot: self.ballot,
                    from: self.from.clone(),
                    to: self.to.clone(),
                    seals: self.seals.values().cloned().collect(),
                });
                self.stage = Stage::Install;
                self.send()
            }
            (Stage::Install, MoveReply::Installed) => {
                self.installed.insert(from);
                let in_to = self.to.iter().filter(|w| self.installed.contains(w));
                if in_to.count() >= self.faults.quorum(self.to.len()) {
                    self.stage = Stage::Done;
                }
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    /// A voter's set moved already, by `chain`: install it, if it moves
    /// this mover's set.
    fn moved(&mut self, chain: Vec<MoveCertificate>) -> Vec<(WorkerId, MoveRequest)> {
        let Some(i) = chain.iter().position(|c| c.from == self.from) else {
            return Vec::new();
        };
        if follow(
            &chain[i..],
            &self.from,
            &self.instance,
            self.faults,
            self.scheme,
        )
        .is_err()
        {
            return Vec::new();
        }
        if self.stage == Stage::Install && self.chain.len() >= chain.len() {
            return Vec::new();
        }
        // Moves of one hold form one chain: the moves into this mover's
        // set are the mover's own, or the voter's if the mover knew fewer.
        let mut full = if self.chain.len() >= i {
            self.chain[..i].to_vec()
        } else {
            chain[..i].to_vec()
        };
        full.extend_from_slice(&chain[i..]);
        self.to = chain[i].to.clone();
        self.chain = full;
        self.installed.clear();
        self.stage = Stage::Install;
        // A later move of the new set may have moved it on: install up to
        // its end, and count the end set's quorum.
        if let Some(last) = self.chain.last() {
            self.to = last.to.clone();
        }
        self.send()
    }

    /// One round of the mover's own: resends what is unanswered, and
    /// gives the move up after its attempt's rounds.
    pub fn tick(&mut self) -> Vec<(WorkerId, MoveRequest)> {
        if self.outcome().is_some() {
            return Vec::new();
        }
        self.age += 1;
        self.quiet += 1;
        if self.age >= self.attempt {
            self.stage = Stage::GaveUp;
            return Vec::new();
        }
        if self.quiet >= self.resend {
            return self.send();
        }
        Vec::new()
    }
}
