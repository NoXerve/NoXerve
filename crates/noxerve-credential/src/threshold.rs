//! Threshold keys: trust roots that `k` of their `n` key holders sign with.
//!
//! An issuer key, a publisher key or a revocation key may be a **threshold
//! key**: its secret exists only as `n` shares, one per key holder, and any
//! `k` holders together make a signature, while fewer than `k` cannot. The
//! scheme is FROST(Ed25519, SHA-512) (RFC 9591): the signature it makes is an
//! ordinary Ed25519 signature by the key, so every check of a signature
//! (packages, revocation lists, credentials) is the same for a threshold key
//! as for a single one, and a verifier cannot tell them apart.
//!
//! What a host learns about the key is its **key record**: the key, `k`, `n`
//! and each holder's verifying share. [`KeyRecord::from_bytes`] refuses a
//! record whose shares do not lie on one polynomial of degree exactly
//! `k - 1` whose value at 0 is the key, so the declared `k` is the true
//! threshold of the shares it names.
//!
//! Keys are made by a trusted dealer ([`deal`], or [`split`] of an existing
//! key, which keeps its public key), or by distributed key generation
//! ([`dkg_start`], [`dkg_shares`], [`dkg_finish`]), in which no one ever
//! holds the whole secret. Signing takes two rounds: each holder commits to
//! fresh nonces ([`commit`]), a coordinator gathers at least `k` commitments
//! into a [`SigningRequest`], each of those holders signs its share
//! ([`sign_share`]), and the coordinator [`aggregate`]s the shares into the
//! signature, naming every holder whose share does not verify.
//!
//! Every value that crosses between holders, and the key record, has a fixed
//! byte form with its own magic; see `docs/protocol.md`, section 8.10.
//!
//! ```
//! use noxerve_credential::threshold::*;
//!
//! let mut rng = rand_core::OsRng;
//! let (record, shares) = deal(Threshold::new(2, 3)?, &mut rng)?;
//!
//! // Holders 1 and 3 sign; holder 2 is away.
//! let (n1, c1) = commit(&shares[0], &mut rng)?;
//! let (n3, c3) = commit(&shares[2], &mut rng)?;
//! let request = SigningRequest::new(&record, b"a message".to_vec(), vec![c1, c3])?;
//! let s1 = sign_share(&shares[0], n1, &request)?;
//! let s3 = sign_share(&shares[2], n3, &request)?;
//! let signature = aggregate(&record, &request, &[s1, s3])?;
//! assert!(noxerve_credential::verify_signature(&record.key(), b"a message", &signature));
//! # Ok::<(), ThresholdError>(())
//! ```

use std::fmt;

use curve25519_dalek::edwards::{CompressedEdwardsY, EdwardsPoint};
use curve25519_dalek::scalar::Scalar;
use curve25519_dalek::traits::{Identity, VartimeMultiscalarMul};
use frost::Identifier;
use frost_ed25519 as frost;

mod dkg;
mod keys;
mod signing;

pub use dkg::{
    DKG_ROUND2_SIZE, DkgRound1, DkgRound2, DkgSecret, dkg_finish, dkg_shares, dkg_start,
};
pub use keys::{KeyRecord, KeyShare, SHARE_SIZE, deal, split};
pub use signing::{
    COMMITMENT_SIZE, Commitment, NONCES_SIZE, Nonces, SIGNATURE_SHARE_SIZE, SignatureShare,
    SigningRequest, aggregate, commit, sign_share,
};

/// What a key record starts with.
pub const RECORD_MAGIC: &[u8; 4] = b"NXK1";
/// What a key share file starts with.
pub const SHARE_MAGIC: &[u8; 4] = b"NXH1";
/// What a holder's nonces file starts with.
pub const NONCES_MAGIC: &[u8; 4] = b"NXN1";
/// What a signing commitment starts with.
pub const COMMITMENT_MAGIC: &[u8; 4] = b"NXC1";
/// What a signing request starts with.
pub const REQUEST_MAGIC: &[u8; 4] = b"NXQ1";
/// What a signature share starts with.
pub const SIGNATURE_SHARE_MAGIC: &[u8; 4] = b"NXZ1";
/// What a key generation round 1 package starts with.
pub const DKG_ROUND1_MAGIC: &[u8; 4] = b"NXD1";
/// What a key generation round 2 package starts with.
pub const DKG_ROUND2_MAGIC: &[u8; 4] = b"NXE1";
/// What a holder's key generation state after round 1 starts with.
pub const DKG_SECRET1_MAGIC: &[u8; 4] = b"NXF1";
/// What a holder's key generation state after round 2 starts with.
pub const DKG_SECRET2_MAGIC: &[u8; 4] = b"NXF2";

/// The most key holders a threshold key has.
pub const MAX_HOLDERS: u16 = 255;
/// The longest message a signing request carries, in bytes: a revocation
/// list of the largest size, with its label, fits.
pub const MAX_MESSAGE: usize = (4 << 20) + 64;

/// A key holder's number: `1` to `n`.
pub type Holder = u16;

/// Why a threshold value was refused, or a ceremony step failed.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ThresholdError {
    /// The bytes are not a value of this format.
    #[error("malformed {0}")]
    Malformed(&'static str),
    /// `k` and `n` break `1 <= k <= n <= 255`, or a threshold key has
    /// `k < 2`.
    #[error("{k} of {n} is not a threshold: a threshold key needs 2 <= k <= n <= 255")]
    BadThreshold {
        /// The holders needed to sign.
        k: u16,
        /// The holders in all.
        n: u16,
    },
    /// A key record whose shares do not make a threshold key with its `k`.
    #[error("inconsistent key record: {0}")]
    Inconsistent(&'static str),
    /// A value made for another key.
    #[error("made for key {}, not key {}", hex(.got), hex(.want))]
    WrongKey {
        /// The key expected.
        want: [u8; 32],
        /// The key the value names.
        got: [u8; 32],
    },
    /// A holder number that the key does not have.
    #[error("holder {0} is not a holder of the key")]
    UnknownHolder(Holder),
    /// A holder that appears twice.
    #[error("holder {0} appears twice")]
    DuplicateHolder(Holder),
    /// Fewer holders than the key's `k` take part.
    #[error("{got} holder(s) take part; the key needs {need}")]
    TooFewHolders {
        /// The key's `k`.
        need: u16,
        /// The holders taking part.
        got: usize,
    },
    /// A signature share from a holder whose commitment is not in the
    /// request, or a request without the signing holder's commitment.
    #[error("holder {0} has no commitment in the request")]
    NotInRequest(Holder),
    /// The request holds another commitment for this holder than the one
    /// its nonces make: it was not made from this holder's commitment.
    #[error("the request holds another commitment for this holder")]
    CommitmentMismatch,
    /// A holder of the request sent no signature share.
    #[error("no signature share from holder {0}")]
    MissingShare(Holder),
    /// Signature shares that do not verify, by holder: these holders signed
    /// something else, or not with their share.
    #[error("signature shares that do not verify, from holder(s) {0:?}")]
    BadShares(Vec<Holder>),
    /// The aggregated signature does not verify.
    #[error("the signature does not verify")]
    BadSignature,
    /// Distributed key generation failed; `culprits` are the holders whose
    /// packages were invalid, when known.
    #[error("key generation failed ({reason}); culprits: {culprits:?}")]
    KeyGeneration {
        /// The holders whose packages failed their checks.
        culprits: Vec<Holder>,
        /// What failed.
        reason: String,
    },
}

impl ThresholdError {
    /// The refusal's name in the specification and its vectors.
    pub fn name(&self) -> &'static str {
        match self {
            ThresholdError::Malformed(_) => "malformed",
            ThresholdError::BadThreshold { .. } => "bad-threshold",
            ThresholdError::Inconsistent(_) => "inconsistent",
            ThresholdError::WrongKey { .. } => "wrong-key",
            ThresholdError::UnknownHolder(_) => "unknown-holder",
            ThresholdError::DuplicateHolder(_) => "duplicate-holder",
            ThresholdError::TooFewHolders { .. } => "too-few-holders",
            ThresholdError::NotInRequest(_) => "not-in-request",
            ThresholdError::CommitmentMismatch => "commitment-mismatch",
            ThresholdError::MissingShare(_) => "missing-share",
            ThresholdError::BadShares(_) => "bad-shares",
            ThresholdError::BadSignature => "bad-signature",
            ThresholdError::KeyGeneration { .. } => "key-generation",
        }
    }
}

type Result<T> = std::result::Result<T, ThresholdError>;

/// How many key holders sign: `k` of `n`. A single key is 1 of 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Threshold {
    k: u16,
    n: u16,
}

impl Threshold {
    /// A single key: one holder, who signs alone.
    pub const SINGLE: Threshold = Threshold { k: 1, n: 1 };

    /// `k` of `n` holders, for a threshold key: `2 <= k <= n <= 255`.
    pub fn new(k: u16, n: u16) -> Result<Self> {
        if k < 2 || k > n || n > MAX_HOLDERS {
            return Err(ThresholdError::BadThreshold { k, n });
        }
        Ok(Threshold { k, n })
    }

    /// The holders needed to sign.
    pub fn k(self) -> u16 {
        self.k
    }

    /// The key holders in all.
    pub fn n(self) -> u16 {
        self.n
    }

    /// How many holders may be compromised while the key stays safe:
    /// `k - 1` of them together still cannot sign.
    pub fn tolerates_compromised(self) -> u16 {
        self.k - 1
    }

    /// How many holders may be unavailable while the key can still sign:
    /// `n - k`.
    pub fn tolerates_unavailable(self) -> u16 {
        self.n - self.k
    }
}

impl fmt::Display for Threshold {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} of {}", self.k, self.n)
    }
}

/// A key the trust set trusts in some role, with how many of its holders
/// sign: a single key (1 of 1) or a threshold key, from its key record.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TrustRoot {
    /// The 32-byte Ed25519 public key that signatures verify under.
    pub key: [u8; 32],
    /// How many of its holders sign.
    pub threshold: Threshold,
}

impl TrustRoot {
    /// A single key.
    pub fn single(key: [u8; 32]) -> Self {
        TrustRoot {
            key,
            threshold: Threshold::SINGLE,
        }
    }
}

impl From<&KeyRecord> for TrustRoot {
    fn from(record: &KeyRecord) -> Self {
        TrustRoot {
            key: record.key,
            threshold: record.threshold,
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn identifier(holder: Holder) -> Identifier {
    Identifier::try_from(holder).expect("holder numbers are not 0")
}

/// The holder whose identifier is `id`, among holders `1..=n`.
fn holder_of(id: &Identifier, n: u16) -> Option<Holder> {
    (1..=n).find(|h| identifier(*h) == *id)
}

/// A point of the prime-order subgroup, other than the identity, from its
/// canonical encoding.
fn point(bytes: &[u8; 32]) -> Option<EdwardsPoint> {
    let p = CompressedEdwardsY(*bytes).decompress()?;
    (p.compress().0 == *bytes && p.is_torsion_free() && p != EdwardsPoint::identity()).then_some(p)
}

/// A canonical scalar other than 0.
fn secret_scalar(bytes: &[u8; 32]) -> Option<Scalar> {
    Option::<Scalar>::from(Scalar::from_canonical_bytes(*bytes)).filter(|s| *s != Scalar::ZERO)
}

fn u16_at(bytes: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([bytes[at], bytes[at + 1]])
}

fn array32(bytes: &[u8], at: usize) -> [u8; 32] {
    bytes[at..at + 32].try_into().expect("32 bytes")
}

/// The Lagrange coefficient of point `i` among `xs`, evaluated at `at`.
fn lagrange(xs: &[Holder], i: Holder, at: Holder) -> Scalar {
    let s = |x: Holder| Scalar::from(u64::from(x));
    let (mut num, mut den) = (Scalar::ONE, Scalar::ONE);
    for &j in xs.iter().filter(|&&j| j != i) {
        num *= s(at) - s(j);
        den *= s(i) - s(j);
    }
    num * den.invert()
}

/// The value at `at` of the polynomial through `points` (in the exponent).
fn interpolate(points: &[(Holder, EdwardsPoint)], at: Holder) -> EdwardsPoint {
    let xs: Vec<Holder> = points.iter().map(|p| p.0).collect();
    EdwardsPoint::vartime_multiscalar_mul(
        points.iter().map(|(i, _)| lagrange(&xs, *i, at)),
        points.iter().map(|(_, y)| y),
    )
}

fn frost_error(reason: frost::Error, n: u16) -> ThresholdError {
    ThresholdError::KeyGeneration {
        culprits: reason
            .culprits()
            .iter()
            .filter_map(|id| holder_of(id, n))
            .collect(),
        reason: reason.to_string(),
    }
}

#[cfg(test)]
mod tests;
