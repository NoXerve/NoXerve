//! Signed statements of a hold: votes, answers, certificates and proofs,
//! and the [`Fence`] that checks certificates.
//!
//! # Statements
//!
//! A voter signs every answer it gives with its peer key (protocol.md,
//! sections 2.1 and 7.5):
//!
//! - a **vote**, "I grant epoch `token` of hold `instance` to `holder`", is
//!   the answer to a grant or a confirm, and to a handover. It names no
//!   round, so that the votes of one grant can be gathered into a
//!   certificate;
//! - every other answer, a pre-vote, a release or a refusal, is signed
//!   over its round and the candidate it goes to.
//!
//! Each statement also names the **trust epoch** it was made under. A
//! candidate counts only answers that verify under the key of the voter
//! that sent them.
//!
//! # Certificates
//!
//! The votes of a quorum for one epoch and one holder form a
//! [`Certificate`]. A holder sends its epoch with its certificate, and
//! anyone who knows the voters' keys checks it from those keys alone: the
//! epoch was granted, and to whom. A [`Fence`] refuses an epoch that comes
//! without a valid certificate from a quorum of the voters it pinned, so a
//! process that invents an epoch cannot fence out the holder.
//!
//! # Proofs
//!
//! A voter that keeps its rules never votes for two holders in one epoch
//! within one incarnation: it grants an epoch only above every epoch it
//! granted, and stores it before it answers. Each vote signs the voter's
//! incarnation, so two votes by one key and one incarnation for one epoch
//! and two holders prove that the key's owner lied. Such a pair is a
//! [`Proof`], and anyone checks it from the public key alone. A voter that
//! lost its state starts a new incarnation, and may sign again in an epoch
//! whose only vote it forgot, but never in one where a certificate counts
//! its vote: its recovery sees every such epoch. So two votes of two
//! incarnations prove a lie only with a valid certificate that counts the
//! first, which the proof carries. Two certificates for one epoch with
//! different holders hold a proof for every voter that signed both, since
//! two quorums meet. Under the default fault model, crash-tolerant
//! majorities, a lying voter in the meet can make two certificates for one
//! epoch, but not without signing the proof that evicts it.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use noxerve_placement::WorkerId;

use super::{
    HoldReply, HoldRequest, Holder, MoveCertificate, Refusal, RoundId, SinkFence, SinkRefusal,
    follow,
};
use crate::{Incarnation, Stamp};

/// A voter's public key: a 32-byte Ed25519 public key (RFC 8032).
pub type VoterKey = [u8; 32];

/// A 64-byte Ed25519 signature.
pub type Signature = [u8; 64];

/// The context that begins every signed vote.
pub const VOTE_CONTEXT: &[u8] = b"noxerve hold vote\0";

/// The context that begins every other signed answer of a voter.
pub const ANSWER_CONTEXT: &[u8] = b"noxerve hold answer\0";

/// Signs statements with one key: a voter's peer key.
pub trait Signer {
    /// The public key.
    fn key(&self) -> VoterKey;
    /// The signature of `message`.
    fn sign(&self, message: &[u8]) -> Signature;
}

impl Signer for ed25519_dalek::SigningKey {
    fn key(&self) -> VoterKey {
        self.verifying_key().to_bytes()
    }

    fn sign(&self, message: &[u8]) -> Signature {
        ed25519_dalek::Signer::sign(self, message).to_bytes()
    }
}

/// How signatures are checked, and which worker a key belongs to.
pub trait SignatureScheme: Send + Sync + 'static {
    /// The scheme's name; two schemes with one name are the same.
    fn name(&self) -> &'static str;
    /// Whether `signature` is a valid signature of `message` by `key`.
    fn verify(&self, key: &VoterKey, message: &[u8], signature: &Signature) -> bool;
    /// The worker whose key `key` is.
    fn owner(&self, key: &VoterKey) -> WorkerId;
}

/// Ed25519 under the strict rules of protocol.md, section 2.1, with a key
/// naming the worker whose worker id its peer ID gives (section 2.4).
#[derive(Clone, Copy, Debug, Default)]
pub struct Ed25519;

impl SignatureScheme for Ed25519 {
    fn name(&self) -> &'static str {
        "ed25519"
    }

    fn verify(&self, key: &VoterKey, message: &[u8], signature: &Signature) -> bool {
        verify_strict(key, message, signature)
    }

    fn owner(&self, key: &VoterKey) -> WorkerId {
        worker_of_key(key)
    }
}

/// Whether `signature` is a valid Ed25519 signature of `message` by `key`,
/// by the strict rules of protocol.md, section 2.1: `S` below the group
/// order, neither the key nor `R` a point of small order, and `R` equal to
/// the encoding of `[S]B - [k]A`.
pub fn verify_strict(key: &VoterKey, message: &[u8], signature: &Signature) -> bool {
    let Ok(key) = ed25519_dalek::VerifyingKey::from_bytes(key) else {
        return false;
    };
    let signature = ed25519_dalek::Signature::from_bytes(signature);
    key.verify_strict(message, &signature).is_ok()
}

/// The worker id of the worker whose peer key is `key`: the first 8 bytes
/// of its peer ID, `BLAKE3(key)`, big-endian, top bit cleared.
pub fn worker_of_key(key: &VoterKey) -> WorkerId {
    let peer = blake3::hash(key);
    let mut first = [0u8; 8];
    first.copy_from_slice(&peer.as_bytes()[..8]);
    u64::from_be_bytes(first) & !(1 << 63)
}

static ED25519: Ed25519 = Ed25519;

/// A [`SignatureScheme`] to check with: [`Scheme::ED25519`] everywhere but
/// in models, which sign with a cheaper scheme of their own.
#[derive(Clone, Copy)]
pub struct Scheme(&'static dyn SignatureScheme);

impl Scheme {
    /// Ed25519 under the strict rules: the protocol's scheme.
    pub const ED25519: Scheme = Scheme(&ED25519);

    /// A scheme of one's own.
    pub const fn new(scheme: &'static dyn SignatureScheme) -> Self {
        Scheme(scheme)
    }

    /// Whether `signature` is a valid signature of `message` by `key`.
    pub fn verify(&self, key: &VoterKey, message: &[u8], signature: &Signature) -> bool {
        self.0.verify(key, message, signature)
    }

    /// The worker whose key `key` is.
    pub fn owner(&self, key: &VoterKey) -> WorkerId {
        self.0.owner(key)
    }
}

impl Default for Scheme {
    fn default() -> Self {
        Self::ED25519
    }
}

impl fmt::Debug for Scheme {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0.name())
    }
}

impl PartialEq for Scheme {
    fn eq(&self, other: &Self) -> bool {
        self.0.name() == other.0.name()
    }
}

impl Eq for Scheme {}

impl std::hash::Hash for Scheme {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.0.name().hash(state);
    }
}

/// The fault model of a hold's voters, which sets the size of a quorum
/// and so of a certificate.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Faults {
    /// Crash-tolerant majorities with signed statements: `n = 2f + 1`
    /// voters, quorums of `f + 1`. A lying voter is detected by the proof
    /// it signs, not masked.
    #[default]
    Crash,
}

impl Faults {
    /// The votes a quorum of `n` voters needs.
    pub fn quorum(self, n: usize) -> usize {
        match self {
            Faults::Crash => n / 2 + 1,
        }
    }
}

/// Names one instance of a hold in every statement about it: the service,
/// the hold's name, the instance's scope, and the key of a per-key hold.
///
/// Its bytes are `lp(service) ‖ lp(name) ‖ lp(scope) ‖ key`, where `lp(x)`
/// is the length of `x` as a 4-byte big-endian integer followed by `x`, and
/// `key` is the byte 0 for no key, or the byte 1 followed by `lp(key)`.
#[derive(Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Instance(Vec<u8>);

impl Instance {
    /// The instance of hold `name` of `service` at `scope` (`group`, or
    /// `machine/<node>`), for `key` if it is held per key.
    pub fn new(service: &str, name: &str, scope: &str, key: Option<&[u8]>) -> Self {
        let mut out = Vec::new();
        lp(&mut out, service.as_bytes());
        lp(&mut out, name.as_bytes());
        lp(&mut out, scope.as_bytes());
        match key {
            None => out.push(0),
            Some(k) => {
                out.push(1);
                lp(&mut out, k);
            }
        }
        Self(out)
    }

    /// An instance from its bytes, as a statement carries them.
    pub fn from_bytes(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    /// Its bytes.
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

impl fmt::Debug for Instance {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Instance({})", String::from_utf8_lossy(&self.0))
    }
}

pub(super) fn lp(out: &mut Vec<u8>, bytes: &[u8]) {
    let len = u32::try_from(bytes.len()).expect("a field of a statement fits 4 GiB");
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(bytes);
}

pub(super) fn u64s(out: &mut Vec<u8>, values: &[u64]) {
    for v in values {
        out.extend_from_slice(&v.to_be_bytes());
    }
}

/// The bytes a voter in its incarnation `voter` signs to vote for `holder`
/// in epoch `token` of `instance`, under trust epoch `trust`:
///
/// ```text
/// "noxerve hold vote" 0x00 ‖ lp(instance) ‖ trust ‖ token.epoch ‖ token.sequence
///   ‖ holder.worker ‖ holder.incarnation ‖ voter
/// ```
///
/// every integer as 8 bytes, big-endian.
pub fn vote_message(
    instance: &Instance,
    trust: u64,
    token: Stamp,
    holder: Holder,
    voter: Incarnation,
) -> Vec<u8> {
    let mut out = VOTE_CONTEXT.to_vec();
    lp(&mut out, instance.as_bytes());
    u64s(
        &mut out,
        &[
            trust,
            token.epoch,
            token.sequence,
            holder.worker,
            holder.incarnation,
            voter,
        ],
    );
    out
}

/// The code of a refusal in a signed answer, and its parameter.
fn refusal_code(refusal: Option<Refusal>) -> (u8, u64) {
    match refusal {
        None => (0, 0),
        Some(Refusal::Recovering) => (1, 0),
        Some(Refusal::Behind { version }) => (2, version),
        Some(Refusal::Held { holder }) => (3, holder),
        Some(Refusal::Stale) => (4, 0),
        Some(Refusal::Superseded) => (5, 0),
        Some(Refusal::NoPath) => (6, 0),
        Some(Refusal::Named { holder }) => (7, holder),
        Some(Refusal::Dead) => (8, 0),
        Some(Refusal::Moving) => (9, 0),
        Some(Refusal::Unproven) => (10, 0),
    }
}

/// The bytes a voter signs for an answer other than a vote, to candidate
/// `to`:
///
/// ```text
/// "noxerve hold answer" 0x00 ‖ lp(instance) ‖ trust ‖ to ‖ round.incarnation ‖ round.seq
///   ‖ kind ‖ refusal ‖ parameter ‖ highest.epoch ‖ highest.sequence
/// ```
///
/// with `kind` one byte (1 for a pre-vote, 2 for a release, 3 for a
/// refusal, 4 for a confirm answered yes without a vote); `refusal` one byte
/// (0 for none, then `recovering`, `behind`, `held`, `stale`, `superseded`,
/// `no-path`, `named`, `dead`, `moving`, `unproven` as 1 to 10);
/// `parameter` the version of `behind`, the holder of `held` or `named`, 0
/// otherwise; `highest` zero for a release, and the token confirmed for a
/// confirm, whose holder is the candidate's lifetime in the round; every
/// other integer as 8 bytes, big-endian. `None` for a
/// vote, which is signed by [`vote_message`].
pub fn answer_message(
    instance: &Instance,
    trust: u64,
    to: WorkerId,
    reply: &HoldReply,
) -> Option<Vec<u8>> {
    let (round, kind, refusal, highest): (RoundId, u8, Option<Refusal>, Stamp) = match *reply {
        HoldReply::PreVote {
            round,
            refusal,
            highest,
        } => (round, 1, refusal, highest),
        HoldReply::Released { round } => (round, 2, None, Stamp::default()),
        HoldReply::Refused {
            round,
            refusal,
            highest,
        } => (round, 3, Some(refusal), highest),
        // The bytes name the candidate and its incarnation: nobody else.
        HoldReply::Confirmed {
            round,
            token,
            holder,
        } if holder
            == (Holder {
                worker: to,
                incarnation: round.incarnation,
            }) =>
        {
            (round, 4, None, token)
        }
        HoldReply::Confirmed { .. } | HoldReply::Granted { .. } => return None,
    };
    let (code, parameter) = refusal_code(refusal);
    let mut out = ANSWER_CONTEXT.to_vec();
    lp(&mut out, instance.as_bytes());
    u64s(&mut out, &[trust, to, round.incarnation, round.seq]);
    out.push(kind);
    out.push(code);
    u64s(&mut out, &[parameter, highest.epoch, highest.sequence]);
    Some(out)
}

/// One voter's signature in a certificate.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct VoteSeal {
    /// The voter's key.
    pub key: VoterKey,
    /// The trust epoch the vote was made under.
    pub trust: u64,
    /// The voter's incarnation when it voted.
    pub incarnation: Incarnation,
    /// The signature of the vote.
    pub signature: Signature,
}

impl fmt::Debug for VoteSeal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "VoteSeal({}..@{}", hex(&self.key[..4]), self.incarnation)?;
        if self.trust != 0 {
            write!(f, " trust {}", self.trust)?;
        }
        f.write_str(")")
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A signed vote: one voter grants epoch `token` to `holder`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SignedVote {
    /// The epoch.
    pub token: Stamp,
    /// The holder it is granted to.
    pub holder: Holder,
    /// The voter's key, trust epoch and signature.
    pub seal: VoteSeal,
}

impl SignedVote {
    /// Signs, as a voter in its incarnation `voter`, a vote for `holder`
    /// in epoch `token` of `instance`.
    pub fn sign(
        instance: &Instance,
        trust: u64,
        token: Stamp,
        holder: Holder,
        voter: Incarnation,
        signer: &dyn Signer,
    ) -> Self {
        let signature = signer.sign(&vote_message(instance, trust, token, holder, voter));
        Self {
            token,
            holder,
            seal: VoteSeal {
                key: signer.key(),
                trust,
                incarnation: voter,
                signature,
            },
        }
    }

    /// Whether the signature is valid for `instance`.
    pub fn verify(&self, instance: &Instance, scheme: Scheme) -> bool {
        let (trust, voter) = (self.seal.trust, self.seal.incarnation);
        let message = vote_message(instance, trust, self.token, self.holder, voter);
        scheme.verify(&self.seal.key, &message, &self.seal.signature)
    }
}

/// A voter's answer with its signature, as it travels to the candidate.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct SignedReply {
    /// The answer.
    pub reply: HoldReply,
    /// The voter's key.
    pub key: VoterKey,
    /// The trust epoch the answer was made under.
    pub trust: u64,
    /// The voter's incarnation, which a vote signs; an answer other than a
    /// vote does not.
    pub incarnation: Incarnation,
    /// The signature: of the vote ([`vote_message`]) for a grant, of the
    /// answer ([`answer_message`]) otherwise.
    pub signature: Signature,
}

impl fmt::Debug for SignedReply {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?} signed {}..", self.reply, hex(&self.key[..4]))
    }
}

impl SignedReply {
    /// Signs `reply`, an answer to candidate `to`, for `instance`, as a
    /// voter in its incarnation `voter`.
    pub fn sign(
        reply: HoldReply,
        to: WorkerId,
        instance: &Instance,
        trust: u64,
        voter: Incarnation,
        signer: &dyn Signer,
    ) -> Self {
        let message = match reply {
            HoldReply::Granted { token, holder, .. } => {
                vote_message(instance, trust, token, holder, voter)
            }
            _ => answer_message(instance, trust, to, &reply).expect("not a vote"),
        };
        Self {
            reply,
            key: signer.key(),
            trust,
            incarnation: voter,
            signature: signer.sign(&message),
        }
    }

    /// Whether the signature is valid for an answer to `to` about
    /// `instance`.
    pub fn verify(&self, to: WorkerId, instance: &Instance, scheme: Scheme) -> bool {
        let message = match self.reply {
            HoldReply::Granted { token, holder, .. } => {
                vote_message(instance, self.trust, token, holder, self.incarnation)
            }
            _ => match answer_message(instance, self.trust, to, &self.reply) {
                Some(m) => m,
                None => return false,
            },
        };
        scheme.verify(&self.key, &message, &self.signature)
    }

    /// The vote, if the answer is one.
    pub fn vote(&self) -> Option<SignedVote> {
        match self.reply {
            HoldReply::Granted { token, holder, .. } => Some(SignedVote {
                token,
                holder,
                seal: VoteSeal {
                    key: self.key,
                    trust: self.trust,
                    incarnation: self.incarnation,
                    signature: self.signature,
                },
            }),
            _ => None,
        }
    }
}

/// Why a certificate does not show that its epoch was granted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, thiserror::Error)]
pub enum CertificateError {
    /// A vote's key is not a voter's.
    #[error("a vote is not a voter's")]
    NotAVoter,
    /// One voter's vote appears twice.
    #[error("a voter's vote appears twice")]
    Repeated,
    /// A vote's signature is not valid.
    #[error("a vote's signature is not valid")]
    BadSignature,
    /// Fewer votes than a quorum.
    #[error("{votes} votes, a quorum is {quorum}")]
    TooFew {
        /// Valid votes.
        votes: usize,
        /// Votes needed.
        quorum: usize,
    },
    /// The certificate is for another epoch than the one it came with.
    #[error("the certificate is for another epoch")]
    OtherEpoch,
}

/// The votes of a quorum for one epoch and one holder: the proof that the
/// epoch was granted, and to whom.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Certificate {
    /// The epoch.
    pub token: Stamp,
    /// The holder.
    pub holder: Holder,
    /// The voters' signatures, by key.
    pub votes: Vec<VoteSeal>,
    /// The moves of the hold's voter set, oldest first, that bring a fence
    /// pinned to an earlier set to the one whose voters signed `votes`
    /// ([`MoveCertificate`]); empty if the hold never moved.
    pub moves: Vec<MoveCertificate>,
}

impl fmt::Debug for Certificate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Certificate(e{}.{} to {}@{}, {} votes)",
            self.token.epoch,
            self.token.sequence,
            self.holder.worker,
            self.holder.incarnation,
            self.votes.len()
        )
    }
}

impl Certificate {
    /// The certificate of `votes`, which are for `token` and `holder`.
    /// Votes for anything else are left out, and so is a second vote by
    /// one key.
    pub fn from_votes(
        token: Stamp,
        holder: Holder,
        votes: impl IntoIterator<Item = SignedVote>,
    ) -> Self {
        let mut by_key: BTreeMap<VoterKey, VoteSeal> = BTreeMap::new();
        for v in votes {
            if v.token == token && v.holder == holder {
                by_key.entry(v.seal.key).or_insert(v.seal);
            }
        }
        Self {
            token,
            holder,
            votes: by_key.into_values().collect(),
            moves: Vec::new(),
        }
    }

    /// The certificate's votes, one by one.
    pub fn signed_votes(&self) -> impl Iterator<Item = SignedVote> + '_ {
        self.votes.iter().map(|&seal| SignedVote {
            token: self.token,
            holder: self.holder,
            seal,
        })
    }

    /// Checks the votes against `instance`: each of a voter that `voter`
    /// accepts, each voter at most once, each signature valid, and at least
    /// `quorum` of them.
    fn check(
        &self,
        instance: &Instance,
        quorum: usize,
        scheme: Scheme,
        mut voter: impl FnMut(&VoterKey) -> bool,
    ) -> Result<(), CertificateError> {
        let mut seen = BTreeSet::new();
        for v in self.signed_votes() {
            if !voter(&v.seal.key) {
                return Err(CertificateError::NotAVoter);
            }
            if !seen.insert(v.seal.key) {
                return Err(CertificateError::Repeated);
            }
            if !v.verify(instance, scheme) {
                return Err(CertificateError::BadSignature);
            }
        }
        if seen.len() < quorum {
            return Err(CertificateError::TooFew {
                votes: seen.len(),
                quorum,
            });
        }
        Ok(())
    }

    /// Checks the certificate against a pinned voter set: votes from a
    /// quorum of `voters`, each valid.
    pub fn verify(&self, voters: &VoterSet, scheme: Scheme) -> Result<(), CertificateError> {
        self.check(&voters.instance, voters.quorum(), scheme, |k| {
            voters.keys.binary_search(k).is_ok()
        })
    }

    /// Checks the certificate inside the group, where voters are named by
    /// worker id: votes from a quorum of `voters`, each by a key whose
    /// owner is the voter, each valid.
    pub fn verify_by_worker(
        &self,
        instance: &Instance,
        voters: &[WorkerId],
        faults: Faults,
        scheme: Scheme,
    ) -> Result<(), CertificateError> {
        let mut owners = BTreeSet::new();
        self.check(instance, faults.quorum(voters.len()), scheme, |k| {
            let owner = scheme.owner(k);
            voters.contains(&owner) && owners.insert(owner)
        })
    }

    /// As [`verify_by_worker`](Self::verify_by_worker), for a hold that
    /// `moves` brought to `voters`: the votes are of a quorum of `voters`,
    /// or of a set it moved on from, for an epoch up to that move's floor. A
    /// quorum of that set sealed the move, so none of it granted a newer one.
    pub fn verify_along(
        &self,
        instance: &Instance,
        voters: &[WorkerId],
        moves: &[MoveCertificate],
        faults: Faults,
        scheme: Scheme,
    ) -> Result<(), CertificateError> {
        let earlier = moves.iter().filter(|m| self.token <= m.floor());
        self.verify_one_of(
            instance,
            earlier.map(|m| m.from.as_slice()).chain([voters]),
            faults,
            scheme,
        )
    }

    /// Checks the certificate against the first of `sets` that a quorum of
    /// signed, and otherwise against the last.
    fn verify_one_of<'a>(
        &self,
        instance: &Instance,
        sets: impl Iterator<Item = &'a [WorkerId]>,
        faults: Faults,
        scheme: Scheme,
    ) -> Result<(), CertificateError> {
        let owners: Vec<WorkerId> = self.votes.iter().map(|v| scheme.owner(&v.key)).collect();
        let mut last = &[][..];
        for set in sets {
            last = set;
            if owners.len() >= faults.quorum(set.len()) && owners.iter().all(|w| set.contains(w)) {
                break;
            }
        }
        self.verify_by_worker(instance, last, faults, scheme)
    }
}

impl HoldRequest {
    /// Whether the request carries a certificate, valid or not.
    pub fn shows_certificate(&self) -> bool {
        matches!(
            self,
            Self::Confirm {
                certificate: Some(_),
                ..
            }
        )
    }

    /// Whether this is a confirm from `from` with a valid certificate of its
    /// token, for a voter on the set `voters` that `moves` led to: what
    /// [`HoldVoter::vote`](super::HoldVoter::vote) takes as proven.
    pub fn proves(
        &self,
        from: WorkerId,
        instance: &Instance,
        voters: &[WorkerId],
        moves: &[MoveCertificate],
        faults: Faults,
        scheme: Scheme,
    ) -> bool {
        let Self::Confirm {
            round,
            token,
            certificate: Some(c),
            ..
        } = self
        else {
            return false;
        };
        let holder = Holder {
            worker: from,
            incarnation: round.incarnation,
        };
        (c.token, c.holder) == (*token, holder)
            && c.verify_along(instance, voters, moves, faults, scheme)
                .is_ok()
    }
}

/// The voters of one hold instance by key, as a sink pins them.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct VoterSet {
    instance: Instance,
    keys: Vec<VoterKey>,
    faults: Faults,
}

impl VoterSet {
    /// The voters `keys` of `instance`, under crash-tolerant majorities.
    pub fn new(instance: Instance, keys: impl IntoIterator<Item = VoterKey>) -> Self {
        let mut keys: Vec<VoterKey> = keys.into_iter().collect();
        keys.sort_unstable();
        keys.dedup();
        Self {
            instance,
            keys,
            faults: Faults::Crash,
        }
    }

    /// The instance.
    pub fn instance(&self) -> &Instance {
        &self.instance
    }

    /// The voters' keys, sorted.
    pub fn keys(&self) -> &[VoterKey] {
        &self.keys
    }

    /// The fault model.
    pub fn faults(&self) -> Faults {
        self.faults
    }

    /// Votes a certificate needs.
    pub fn quorum(&self) -> usize {
        self.faults.quorum(self.keys.len())
    }
}

/// Two votes signed by one key for one epoch of one instance, for two
/// holders, of which no voter that keeps its rules signs both: so the
/// key's owner lied (protocol.md, section 7.5, equivocation). Either both
/// are of one incarnation, and anyone checks the proof from the key alone,
/// or the first is of the earlier incarnation and counted in a valid
/// certificate, which the proof carries. A voter that lost its state may
/// sign again in an epoch whose vote it forgot, in its next incarnation,
/// but only one that no quorum took: it recovers from enough voters that
/// every quorum holds one of them, and a move carries every epoch a quorum
/// granted to the next set in its floor. So a vote in a certificate is one
/// it never signs against later. The vote it signs again may itself be
/// counted, as a quorum may take it: a certificate that counts the later
/// vote proves nothing against the earlier one, which decided nothing.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Proof {
    /// The instance both votes are about.
    pub instance: Instance,
    /// One vote.
    pub first: SignedVote,
    /// The other, for another holder.
    pub second: SignedVote,
    /// A certificate that counts `first`, where the two votes are of two
    /// incarnations and `first` is of the earlier; `None` where they are of
    /// one.
    pub certificate: Option<Certificate>,
}

impl Proof {
    /// The proofs that two certificates for one epoch of `instance`, with
    /// different holders, hold: one for every key that signed both. Where
    /// the two votes are of two incarnations, the vote of the earlier is
    /// first, with the certificate that counts it. Empty if they are for
    /// different epochs or the same holder.
    pub fn between(instance: &Instance, a: &Certificate, b: &Certificate) -> Vec<Proof> {
        if a.token != b.token || a.holder == b.holder {
            return Vec::new();
        }
        let theirs: BTreeMap<VoterKey, SignedVote> =
            b.signed_votes().map(|v| (v.seal.key, v)).collect();
        a.signed_votes()
            .filter_map(|ours| {
                let other = *theirs.get(&ours.seal.key)?;
                let (first, second, certificate) =
                    match ours.seal.incarnation.cmp(&other.seal.incarnation) {
                        std::cmp::Ordering::Equal => (ours, other, None),
                        std::cmp::Ordering::Less => (ours, other, Some(a.clone())),
                        std::cmp::Ordering::Greater => (other, ours, Some(b.clone())),
                    };
                Some(Proof {
                    instance: instance.clone(),
                    first,
                    second,
                    certificate,
                })
            })
            .collect()
    }

    /// The key that signed both votes.
    pub fn liar(&self) -> VoterKey {
        self.first.seal.key
    }

    /// Whether the proof holds: one key, one epoch, two holders, both
    /// signatures valid, and the votes of one incarnation, or the first of
    /// the earlier incarnation and counted in the certificate the proof
    /// carries, which `certified` says is valid where the verifier checks
    /// it, as against the voter set it knows.
    pub fn verify(&self, scheme: Scheme, certified: impl FnOnce(&Certificate) -> bool) -> bool {
        let earlier = self.first.seal.incarnation < self.second.seal.incarnation;
        let counted = || {
            (self.certificate.as_ref())
                .is_some_and(|c| c.signed_votes().any(|v| v == self.first) && certified(c))
        };
        self.first.seal.key == self.second.seal.key
            && self.first.token == self.second.token
            && self.first.holder != self.second.holder
            && self.first.verify(&self.instance, scheme)
            && self.second.verify(&self.instance, scheme)
            && (self.first.seal.incarnation == self.second.seal.incarnation
                || (earlier && counted()))
    }
}

/// Why a [`Fence`] refused an effect or a raise.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum FenceRefusal {
    /// The epoch is older than the newest taken.
    Stale {
        /// The newest epoch taken.
        newest: Stamp,
    },
    /// An effect with this id was already taken.
    Duplicate,
    /// The epoch came without a valid certificate from a quorum of the
    /// pinned voters.
    Uncertified(CertificateError),
    /// A valid certificate names another holder for an epoch the fence
    /// took: the voters in both lied, and the proofs name them.
    Equivocation(Vec<Proof>),
}

/// The receiving side of a holder's effects, for a sink that can check
/// certificates: a [`SinkFence`] that takes an epoch only with a valid
/// certificate from a quorum of the voters it pinned, or of the set the
/// hold moved to from them ([`Fence::moved`]).
///
/// A [`SinkFence`] trusts any epoch it is shown, so whoever can send to it
/// can fence out the holder with an epoch nobody granted. A `Fence`
/// refuses such an epoch: only the voters' signatures make one. It also
/// notices two valid certificates for one epoch with different holders,
/// refuses the second, and keeps the proofs against the voters that signed
/// both.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Fence<K> {
    voters: VoterSet,
    /// The moves it took, from the set of `voters` on: the sets, by worker,
    /// that it takes certificates of.
    moves: Vec<MoveCertificate>,
    scheme: Scheme,
    sink: SinkFence<K>,
    /// The certificate of the newest epoch taken.
    certificate: Option<Certificate>,
    proofs: BTreeSet<Proof>,
}

impl<K: Ord> Fence<K> {
    /// A fence that has taken nothing, for the hold whose voters are
    /// `voters`.
    pub fn new(voters: VoterSet) -> Self {
        Self::with_scheme(voters, Scheme::ED25519)
    }

    /// A fence that checks signatures with `scheme`.
    pub fn with_scheme(voters: VoterSet, scheme: Scheme) -> Self {
        Self {
            voters,
            moves: Vec::new(),
            scheme,
            sink: SinkFence::new(),
            certificate: None,
            proofs: BTreeSet::new(),
        }
    }

    /// The voters it pinned.
    pub fn voters(&self) -> &VoterSet {
        &self.voters
    }

    /// The newest epoch taken.
    pub fn newest(&self) -> Option<Stamp> {
        self.sink.newest()
    }

    /// The certificate of the newest epoch taken.
    pub fn certificate(&self) -> Option<&Certificate> {
        self.certificate.as_ref()
    }

    /// The proofs it found against voters that lied.
    pub fn proofs(&self) -> impl Iterator<Item = &Proof> {
        self.proofs.iter()
    }

    /// Number of effect ids taken.
    pub fn len(&self) -> usize {
        self.sink.len()
    }

    /// Whether no effect was taken.
    pub fn is_empty(&self) -> bool {
        self.sink.is_empty()
    }

    /// The workers of the set whose certificates the fence takes: the
    /// owners of the pinned keys, or the set the hold moved to.
    pub fn set(&self) -> Vec<WorkerId> {
        match self.moves.last() {
            Some(m) => m.to.clone(),
            None => {
                let mut ids: Vec<WorkerId> = self
                    .voters
                    .keys
                    .iter()
                    .map(|k| self.scheme.owner(k))
                    .collect();
                ids.sort_unstable();
                ids.dedup();
                ids
            }
        }
    }

    /// Takes the moves of `chain` that start at the fence's set: each
    /// certificate valid, signed by a quorum of the set before it. From
    /// then on the fence takes certificates of the set the last one ends
    /// at, and of one before it only for epochs up to the floor of the move
    /// from there: a holder keeps its epoch across a move, and may have no
    /// other certificate yet, while nobody granted a newer epoch there. The
    /// moves raise no epoch: the floor may be one that nobody holds. A chain
    /// that ends at the fence's set changes nothing; one that does not pass
    /// through it is refused.
    pub fn moved(&mut self, chain: &[MoveCertificate]) -> Result<(), FenceRefusal> {
        let set = self.set();
        if chain.is_empty() || chain.last().is_some_and(|c| c.to == set) {
            return Ok(());
        }
        let Some(i) = chain.iter().position(|c| c.from == set) else {
            return Err(FenceRefusal::Uncertified(CertificateError::NotAVoter));
        };
        follow(
            &chain[i..],
            &set,
            &self.voters.instance,
            self.voters.faults,
            self.scheme,
        )
        .map_err(FenceRefusal::Uncertified)?;
        self.moves.extend_from_slice(&chain[i..]);
        Ok(())
    }

    /// Checks `certificate` for `epoch`, without changing the fence but for
    /// the moves it takes and the proofs it finds.
    fn check(&mut self, epoch: Stamp, certificate: &Certificate) -> Result<(), FenceRefusal> {
        self.moved(&certificate.moves)?;
        if certificate.token != epoch {
            return Err(FenceRefusal::Uncertified(CertificateError::OtherEpoch));
        }
        if let Some(newest) = self.sink.newest()
            && epoch < newest
        {
            return Err(FenceRefusal::Stale { newest });
        }
        match &self.certificate {
            // The epoch taken, for its holder: checked already.
            Some(c) if c.token == epoch && c.holder == certificate.holder => return Ok(()),
            _ => {}
        }
        match self.moves.last() {
            Some(m) => certificate.verify_along(
                &self.voters.instance,
                &m.to,
                &self.moves,
                self.voters.faults,
                self.scheme,
            ),
            None => certificate.verify(&self.voters, self.scheme),
        }
        .map_err(FenceRefusal::Uncertified)?;
        if let Some(c) = &self.certificate
            && c.token == epoch
        {
            let proofs = Proof::between(&self.voters.instance, c, certificate);
            self.proofs.extend(proofs.iter().cloned());
            return Err(FenceRefusal::Equivocation(proofs));
        }
        Ok(())
    }

    fn took(&mut self, certificate: &Certificate) {
        if self
            .certificate
            .as_ref()
            .is_none_or(|c| certificate.token > c.token)
        {
            self.certificate = Some(certificate.clone());
        }
    }

    /// Raises the fence to `epoch`, which `certificate` shows was granted,
    /// without taking an effect: from now on, effects under older epochs
    /// are refused. A new holder raises the fence of every sink before it
    /// reads there.
    pub fn raise(&mut self, epoch: Stamp, certificate: &Certificate) -> Result<(), FenceRefusal> {
        self.check(epoch, certificate)?;
        self.sink.raise(epoch).map_err(refused)?;
        self.took(certificate);
        Ok(())
    }

    /// Takes effect `id` under `epoch`, which `certificate` shows was
    /// granted, or refuses it. An accepted effect raises the fence.
    pub fn accept(
        &mut self,
        epoch: Stamp,
        certificate: &Certificate,
        id: K,
    ) -> Result<(), FenceRefusal> {
        self.check(epoch, certificate)?;
        self.sink.accept(epoch, id).map_err(refused)?;
        self.took(certificate);
        Ok(())
    }
}

fn refused(r: SinkRefusal) -> FenceRefusal {
    match r {
        SinkRefusal::Stale { newest } => FenceRefusal::Stale { newest },
        SinkRefusal::Duplicate => FenceRefusal::Duplicate,
    }
}

#[cfg(test)]
mod tests {
    use ed25519_dalek::SigningKey;

    use super::*;

    fn key(i: u8) -> SigningKey {
        SigningKey::from_bytes(&[i; 32])
    }

    fn instance() -> Instance {
        Instance::new("ledger", "writer", "group", None)
    }

    fn token(epoch: u64) -> Stamp {
        Stamp { epoch, sequence: 0 }
    }

    fn holder(worker: WorkerId) -> Holder {
        Holder {
            worker,
            incarnation: 1,
        }
    }

    fn certificate(epoch: u64, to: WorkerId, voters: &[u8]) -> Certificate {
        Certificate::from_votes(
            token(epoch),
            holder(to),
            voters
                .iter()
                .map(|&i| SignedVote::sign(&instance(), 0, token(epoch), holder(to), 1, &key(i))),
        )
    }

    fn voters() -> VoterSet {
        VoterSet::new(instance(), [1, 2, 3].map(|i| key(i).key()))
    }

    #[test]
    fn instances_frame_their_fields() {
        assert_ne!(
            Instance::new("ab", "c", "group", None),
            Instance::new("a", "bc", "group", None)
        );
        assert_ne!(
            Instance::new("a", "b", "group", None),
            Instance::new("a", "b", "group", Some(b""))
        );
        assert_eq!(
            Instance::new("s", "h", "group", Some(b"k")).as_bytes(),
            b"\0\0\0\x01s\0\0\0\x01h\0\0\0\x05group\x01\0\0\0\x01k"
        );
    }

    #[test]
    fn votes_and_answers_verify_under_their_key_alone() {
        let k = key(1);
        let vote = SignedVote::sign(&instance(), 0, token(4), holder(10), 1, &k);
        assert!(vote.verify(&instance(), Scheme::ED25519));
        // Another instance, trust epoch, epoch or holder: not this vote.
        assert!(!vote.verify(
            &Instance::new("x", "writer", "group", None),
            Scheme::ED25519
        ));
        for other in [
            SignedVote {
                token: token(5),
                ..vote
            },
            SignedVote {
                holder: holder(11),
                ..vote
            },
            SignedVote {
                seal: VoteSeal {
                    trust: 1,
                    ..vote.seal
                },
                ..vote
            },
            SignedVote {
                seal: VoteSeal {
                    key: key(2).key(),
                    ..vote.seal
                },
                ..vote
            },
            SignedVote {
                seal: VoteSeal {
                    incarnation: 2,
                    ..vote.seal
                },
                ..vote
            },
        ] {
            assert!(!other.verify(&instance(), Scheme::ED25519));
        }
        let round = RoundId {
            incarnation: 1,
            seq: 7,
        };
        let answer = SignedReply::sign(
            HoldReply::Refused {
                round,
                refusal: Refusal::Held { holder: 20 },
                highest: token(3),
            },
            10,
            &instance(),
            0,
            1,
            &k,
        );
        assert!(answer.verify(10, &instance(), Scheme::ED25519));
        assert!(
            !answer.verify(11, &instance(), Scheme::ED25519),
            "to another"
        );
        let mut changed = answer;
        changed.reply = HoldReply::Refused {
            round,
            refusal: Refusal::Held { holder: 21 },
            highest: token(3),
        };
        assert!(!changed.verify(10, &instance(), Scheme::ED25519));
        assert_eq!(answer.vote(), None);
        let granted = SignedReply::sign(
            HoldReply::Granted {
                round,
                token: token(4),
                holder: holder(10),
            },
            10,
            &instance(),
            0,
            1,
            &k,
        );
        assert!(granted.verify(10, &instance(), Scheme::ED25519));
        // A vote names no round and no recipient: it is the same statement
        // wherever it goes, and gathers into certificates.
        assert_eq!(granted.vote(), Some(vote));
        assert_eq!(Scheme::ED25519.owner(&k.key()), worker_of_key(&k.key()));
        assert_eq!(worker_of_key(&k.key()) >> 63, 0);
    }

    #[test]
    fn strict_verification_refuses_small_order_keys() {
        // The identity point: every signature with R the identity and S = 0
        // would pass a lax check.
        let mut identity = [0u8; 32];
        identity[0] = 1;
        let mut signature = [0u8; 64];
        signature[..32].copy_from_slice(&identity);
        assert!(!verify_strict(&identity, b"anything", &signature));
        // S at or above the group order is refused.
        let k = key(1);
        let mut s = k.sign(b"m");
        assert!(verify_strict(&k.key(), b"m", &s));
        s[63] |= 0xf0;
        assert!(!verify_strict(&k.key(), b"m", &s));
    }

    #[test]
    fn a_certificate_needs_a_quorum_of_distinct_valid_voters() {
        let set = voters();
        assert_eq!(set.quorum(), 2);
        let s = Scheme::ED25519;
        assert_eq!(certificate(4, 10, &[1, 2]).verify(&set, s), Ok(()));
        assert_eq!(certificate(4, 10, &[1, 2, 3]).verify(&set, s), Ok(()));
        assert_eq!(
            certificate(4, 10, &[1]).verify(&set, s),
            Err(CertificateError::TooFew {
                votes: 1,
                quorum: 2
            })
        );
        assert_eq!(
            certificate(4, 10, &[1, 9]).verify(&set, s),
            Err(CertificateError::NotAVoter)
        );
        let mut twice = certificate(4, 10, &[1]);
        twice.votes.push(twice.votes[0]);
        assert_eq!(twice.verify(&set, s), Err(CertificateError::Repeated));
        let mut forged = certificate(4, 10, &[1, 2]);
        forged.holder = holder(11);
        assert_eq!(forged.verify(&set, s), Err(CertificateError::BadSignature));
        let other = VoterSet::new(
            Instance::new("ledger", "writer", "machine/a", None),
            [1, 2, 3].map(|i| key(i).key()),
        );
        assert_eq!(
            certificate(4, 10, &[1, 2]).verify(&other, s),
            Err(CertificateError::BadSignature)
        );
        // Inside the group, voters are named by worker id.
        let ids: Vec<WorkerId> = [1, 2, 3].map(|i| worker_of_key(&key(i).key())).to_vec();
        assert_eq!(
            certificate(4, 10, &[2, 3]).verify_by_worker(&instance(), &ids, Faults::Crash, s),
            Ok(())
        );
        assert!(
            certificate(4, 10, &[2, 9])
                .verify_by_worker(&instance(), &ids, Faults::Crash, s)
                .is_err()
        );
    }

    #[test]
    fn two_certificates_for_one_epoch_prove_the_voters_in_both() {
        // Voter 2 votes for 10 and for 20 in epoch 4.
        let a = certificate(4, 10, &[1, 2]);
        let b = certificate(4, 20, &[2, 3]);
        let proofs = Proof::between(&instance(), &a, &b);
        assert_eq!(proofs.len(), 1);
        assert_eq!(proofs[0].liar(), key(2).key());
        assert_eq!(proofs[0].certificate, None, "one incarnation");
        assert!(proofs[0].verify(Scheme::ED25519, |_| false));
        // No proof between epochs, or for one holder.
        assert!(Proof::between(&instance(), &a, &certificate(5, 20, &[2, 3])).is_empty());
        assert!(Proof::between(&instance(), &a, &certificate(4, 10, &[2, 3])).is_empty());
        // A proof with a forged half does not hold.
        let mut bad = proofs[0].clone();
        bad.second.holder = holder(30);
        assert!(!bad.verify(Scheme::ED25519, |_| true));
    }

    /// Voter 2's vote for 10 is counted in a certificate, and it votes for
    /// 20 in epoch 4 in its next incarnation: a lie, which a voter that
    /// lost its state never tells, as its recovery reads a voter of every
    /// quorum. The proof carries the certificate; without it, or with one
    /// the verifier does not take, the two votes prove nothing.
    #[test]
    fn a_vote_counted_in_a_certificate_and_another_of_a_later_incarnation_prove_a_lie() {
        let s = Scheme::ED25519;
        let a = certificate(4, 10, &[1, 2]);
        let again = SignedVote::sign(&instance(), 0, token(4), holder(20), 2, &key(2));
        let three = SignedVote::sign(&instance(), 0, token(4), holder(20), 1, &key(3));
        let b = Certificate::from_votes(token(4), holder(20), [again, three]);
        let proofs = Proof::between(&instance(), &a, &b);
        assert_eq!(proofs.len(), 1);
        let proof = &proofs[0];
        assert_eq!(proof.certificate.as_ref(), Some(&a));
        let valid = |c: &Certificate| c.verify(&voters(), s).is_ok();
        assert!(proof.verify(s, valid));
        assert!(!proof.verify(s, |_| false));
        let bare = Proof {
            certificate: None,
            ..proof.clone()
        };
        assert!(!bare.verify(s, valid));
        // A certificate that does not count the first vote shows nothing.
        let other = Proof {
            certificate: Some(certificate(4, 10, &[1, 3])),
            ..proof.clone()
        };
        assert!(!other.verify(s, valid));
    }

    /// Voter 2 votes for 20 in epoch 4 in its first incarnation, and no
    /// quorum takes it. It loses its state, recovers below epoch 4, and
    /// votes for 10 in epoch 4 in its next incarnation, which a certificate
    /// counts. It kept its rules: the vote counted is the later one, and the
    /// two prove nothing, in either order. Planted, the rule that takes a
    /// counted vote of any incarnation convicts it.
    #[test]
    fn a_vote_signed_again_after_a_recovery_and_counted_proves_nothing() {
        let s = Scheme::ED25519;
        let valid = |c: &Certificate| c.verify(&voters(), s).is_ok();
        let forgotten = SignedVote::sign(&instance(), 0, token(4), holder(20), 1, &key(2));
        let again = SignedVote::sign(&instance(), 0, token(4), holder(10), 2, &key(2));
        let one = SignedVote::sign(&instance(), 0, token(4), holder(10), 1, &key(1));
        let counted = Certificate::from_votes(token(4), holder(10), [one, again]);
        assert!(counted.verify(&voters(), s).is_ok());
        let proof = Proof {
            instance: instance(),
            first: again,
            second: forgotten,
            certificate: Some(counted),
        };
        assert!(!proof.verify(s, valid), "the later vote counted");
        let other_way = Proof {
            first: forgotten,
            second: again,
            ..proof.clone()
        };
        assert!(!other_way.verify(s, valid), "the earlier vote not counted");
    }

    /// Voter 2 votes for 10 in epoch 4 in its first incarnation and for 20
    /// in its next, and a certificate counts each: two quorums share it.
    /// Whichever certificate comes first, the proof puts the earlier vote
    /// first, with the certificate that counts it, and holds.
    #[test]
    fn two_certificates_prove_a_voter_in_both_with_its_earlier_vote_first() {
        let s = Scheme::ED25519;
        let valid = |c: &Certificate| c.verify(&voters(), s).is_ok();
        let a = certificate(4, 10, &[1, 2]);
        let again = SignedVote::sign(&instance(), 0, token(4), holder(20), 2, &key(2));
        let three = SignedVote::sign(&instance(), 0, token(4), holder(20), 1, &key(3));
        let b = Certificate::from_votes(token(4), holder(20), [again, three]);
        for (x, y) in [(&a, &b), (&b, &a)] {
            let proofs = Proof::between(&instance(), x, y);
            assert_eq!(proofs.len(), 1);
            let proof = &proofs[0];
            assert_eq!(proof.first.seal.incarnation, 1);
            assert_eq!(proof.second, again);
            assert_eq!(proof.certificate.as_ref(), Some(&a));
            assert!(proof.verify(s, valid));
        }
    }

    #[test]
    fn the_fence_takes_only_certified_epochs_and_catches_equivocation() {
        let mut fence: Fence<&str> = Fence::new(voters());
        // An invented epoch cannot fence anyone out.
        let invented = certificate(9, 66, &[9, 8]);
        assert!(matches!(
            fence.raise(token(9), &invented),
            Err(FenceRefusal::Uncertified(CertificateError::NotAVoter))
        ));
        assert!(matches!(
            fence.raise(token(9), &certificate(9, 66, &[1])),
            Err(FenceRefusal::Uncertified(CertificateError::TooFew { .. }))
        ));
        assert_eq!(fence.newest(), None);
        // A certificate for another epoch than the one it comes with.
        let four = certificate(4, 10, &[1, 2]);
        assert!(matches!(
            fence.raise(token(5), &four),
            Err(FenceRefusal::Uncertified(CertificateError::OtherEpoch))
        ));
        assert_eq!(fence.raise(token(4), &four), Ok(()));
        assert_eq!(fence.accept(token(4), &four, "a"), Ok(()));
        assert_eq!(
            fence.accept(token(4), &four, "a"),
            Err(FenceRefusal::Duplicate)
        );
        assert_eq!(fence.certificate(), Some(&four));
        // Voter 2 lies: a second certificate for epoch 4, another holder.
        let rival = certificate(4, 20, &[2, 3]);
        let Err(FenceRefusal::Equivocation(proofs)) = fence.accept(token(4), &rival, "b") else {
            panic!("equivocation not caught");
        };
        assert_eq!(proofs.len(), 1);
        assert_eq!(proofs[0].liar(), key(2).key());
        assert_eq!(fence.proofs().count(), 1);
        assert_eq!(fence.len(), 1, "the rival's effect was not taken");
        // A newer certified epoch raises the fence; the older is stale.
        let five = certificate(5, 20, &[1, 3]);
        assert_eq!(fence.accept(token(5), &five, "c"), Ok(()));
        assert_eq!(
            fence.accept(token(4), &four, "d"),
            Err(FenceRefusal::Stale { newest: token(5) })
        );
        assert_eq!(fence.newest(), Some(token(5)));
    }
}
