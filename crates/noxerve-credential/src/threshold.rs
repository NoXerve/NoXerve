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

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use curve25519_dalek::edwards::{CompressedEdwardsY, EdwardsPoint};
use curve25519_dalek::scalar::Scalar;
use curve25519_dalek::traits::{Identity, VartimeMultiscalarMul};
use frost::keys::{KeyPackage, PublicKeyPackage, SigningShare, VerifyingShare};
use frost::round1::{NonceCommitment, SigningCommitments, SigningNonces};
use frost::{Identifier, SigningPackage, VerifyingKey};
use frost_ed25519 as frost;
use rand_core::{CryptoRng, RngCore};
use sha2::{Digest, Sha512};
use zeroize::Zeroizing;

use crate::{SigningKey, verify_signature};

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

/// A threshold key's public description: the key, `k`, `n`, and the
/// verifying share of each holder, `1` to `n`. Its bytes:
///
/// ```text
/// "NXK1"       4 bytes
/// k            2 bytes, unsigned, big-endian
/// n            2 bytes, unsigned, big-endian
/// key         32 bytes, the Ed25519 public key
/// shares  32 * n bytes, holder 1's verifying share first
/// ```
///
/// A record is valid only if `2 <= k <= n <= 255`, the key and every share
/// are canonical encodings of points of the prime-order subgroup other than
/// the identity, no two holders have one share, and the shares lie on one
/// polynomial of degree exactly `k - 1` whose value at 0 is the key.
#[derive(Clone, PartialEq, Eq)]
pub struct KeyRecord {
    threshold: Threshold,
    key: [u8; 32],
    shares: Vec<[u8; 32]>,
}

impl KeyRecord {
    /// A record from its parts, checked.
    pub fn new(threshold: Threshold, key: [u8; 32], shares: Vec<[u8; 32]>) -> Result<Self> {
        if shares.len() != usize::from(threshold.n) {
            return Err(ThresholdError::Inconsistent("the record names n shares"));
        }
        let record = KeyRecord {
            threshold,
            key,
            shares,
        };
        record.check()?;
        Ok(record)
    }

    /// Reads a record, and checks it.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        const MALFORMED: ThresholdError = ThresholdError::Malformed("key record");
        if bytes.len() < 40 || &bytes[..4] != RECORD_MAGIC {
            return Err(MALFORMED);
        }
        let (k, n) = (u16_at(bytes, 4), u16_at(bytes, 6));
        let threshold = Threshold::new(k, n)?;
        if bytes.len() != 40 + 32 * usize::from(n) {
            return Err(MALFORMED);
        }
        let shares = bytes[40..].as_chunks::<32>().0.to_vec();
        Self::new(threshold, array32(bytes, 8), shares)
    }

    /// The record's bytes.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(40 + 32 * self.shares.len());
        out.extend_from_slice(RECORD_MAGIC);
        out.extend_from_slice(&self.threshold.k.to_be_bytes());
        out.extend_from_slice(&self.threshold.n.to_be_bytes());
        out.extend_from_slice(&self.key);
        self.shares.iter().for_each(|s| out.extend_from_slice(s));
        out
    }

    /// The key: the Ed25519 public key that its signatures verify under.
    pub fn key(&self) -> [u8; 32] {
        self.key
    }

    /// How many holders sign.
    pub fn threshold(&self) -> Threshold {
        self.threshold
    }

    /// The verifying share of `holder`: its share's public key.
    pub fn verifying_share(&self, holder: Holder) -> Option<[u8; 32]> {
        let index = usize::from(holder).checked_sub(1)?;
        self.shares.get(index).copied()
    }

    fn check(&self) -> Result<()> {
        let key = point(&self.key).ok_or(ThresholdError::Inconsistent(
            "the key is not a point of prime order",
        ))?;
        let mut shares = Vec::with_capacity(self.shares.len());
        let mut seen = BTreeSet::new();
        for (holder, bytes) in (1..).zip(&self.shares) {
            let p = point(bytes).ok_or(ThresholdError::Inconsistent(
                "a verifying share is not a point of prime order",
            ))?;
            if !seen.insert(*bytes) {
                return Err(ThresholdError::Inconsistent(
                    "two holders have one verifying share",
                ));
            }
            shares.push((holder, p));
        }
        let k = usize::from(self.threshold.k);
        let (base, rest) = shares.split_at(k);
        if interpolate(base, 0) != key {
            return Err(ThresholdError::Inconsistent(
                "the first k verifying shares do not interpolate to the key",
            ));
        }
        // Every further share lies on the same polynomial: checked at once,
        // as a combination with weights that the record itself fixes, so
        // that a record with any share off the polynomial cannot pass.
        if !rest.is_empty() {
            let xs: Vec<Holder> = base.iter().map(|p| p.0).collect();
            let weights: Vec<Scalar> = rest.iter().map(|(m, _)| self.weight(*m)).collect();
            let mut scalars: Vec<Scalar> = base
                .iter()
                .map(|(i, _)| {
                    -rest
                        .iter()
                        .zip(&weights)
                        .map(|((m, _), w)| w * lagrange(&xs, *i, *m))
                        .sum::<Scalar>()
                })
                .collect();
            scalars.extend(weights);
            let sum = EdwardsPoint::vartime_multiscalar_mul(
                scalars,
                base.iter().chain(rest).map(|(_, p)| p),
            );
            if sum != EdwardsPoint::identity() {
                return Err(ThresholdError::Inconsistent(
                    "a verifying share is off the key's polynomial",
                ));
            }
        }
        // The degree is exactly k - 1: the first k - 1 shares alone do not
        // give the key.
        if interpolate(&base[..k - 1], 0) == key {
            return Err(ThresholdError::Inconsistent(
                "fewer than k holders determine the key",
            ));
        }
        Ok(())
    }

    /// The weight of share `m` in the combined check: a hash of the record
    /// and `m`.
    fn weight(&self, m: Holder) -> Scalar {
        let mut hash = Sha512::new();
        hash.update(b"noxerve key record check");
        hash.update(self.to_bytes());
        hash.update(m.to_be_bytes());
        Scalar::from_bytes_mod_order_wide(&hash.finalize().into())
    }

    fn public_key_package(&self) -> PublicKeyPackage {
        let shares = (1..=self.threshold.n)
            .zip(&self.shares)
            .map(|(h, s)| {
                (
                    identifier(h),
                    VerifyingShare::deserialize(s).expect("a checked record"),
                )
            })
            .collect();
        PublicKeyPackage::new(
            shares,
            VerifyingKey::deserialize(&self.key).expect("a checked record"),
            Some(self.threshold.k),
        )
    }
}

impl fmt::Debug for KeyRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeyRecord")
            .field("key", &hex(&self.key))
            .field("threshold", &self.threshold)
            .finish_non_exhaustive()
    }
}

/// One holder's share of a threshold key. It is a secret: whoever has `k`
/// shares can sign. Its bytes:
///
/// ```text
/// "NXH1"     4 bytes
/// holder     2 bytes, unsigned, big-endian: 1 to n
/// k          2 bytes
/// n          2 bytes
/// key       32 bytes, the key's public key
/// share     32 bytes, the secret share, a canonical scalar other than 0
/// ```
#[derive(Clone, PartialEq, Eq)]
pub struct KeyShare {
    holder: Holder,
    threshold: Threshold,
    key: [u8; 32],
    secret: Zeroizing<[u8; 32]>,
}

/// The size of a key share file.
pub const SHARE_SIZE: usize = 4 + 2 + 2 + 2 + 32 + 32;

impl KeyShare {
    /// Reads a share file, and checks its form.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        const MALFORMED: ThresholdError = ThresholdError::Malformed("key share");
        if bytes.len() != SHARE_SIZE || &bytes[..4] != SHARE_MAGIC {
            return Err(MALFORMED);
        }
        let holder = u16_at(bytes, 4);
        let threshold = Threshold::new(u16_at(bytes, 6), u16_at(bytes, 8))?;
        if holder == 0 || holder > threshold.n {
            return Err(ThresholdError::UnknownHolder(holder));
        }
        let key = array32(bytes, 10);
        let secret = Zeroizing::new(array32(bytes, 42));
        if point(&key).is_none() || secret_scalar(&secret).is_none() {
            return Err(MALFORMED);
        }
        Ok(KeyShare {
            holder,
            threshold,
            key,
            secret,
        })
    }

    /// The share file's bytes. They hold the secret.
    pub fn to_bytes(&self) -> Zeroizing<Vec<u8>> {
        let mut out = Zeroizing::new(Vec::with_capacity(SHARE_SIZE));
        out.extend_from_slice(SHARE_MAGIC);
        out.extend_from_slice(&self.holder.to_be_bytes());
        out.extend_from_slice(&self.threshold.k.to_be_bytes());
        out.extend_from_slice(&self.threshold.n.to_be_bytes());
        out.extend_from_slice(&self.key);
        out.extend_from_slice(&*self.secret);
        out
    }

    /// The holder's number.
    pub fn holder(&self) -> Holder {
        self.holder
    }

    /// The key it is a share of.
    pub fn key(&self) -> [u8; 32] {
        self.key
    }

    /// How many holders sign with the key.
    pub fn threshold(&self) -> Threshold {
        self.threshold
    }

    /// The share's public key, which the key record lists for this holder.
    pub fn verifying_share(&self) -> [u8; 32] {
        let s = secret_scalar(&self.secret).expect("a checked share");
        EdwardsPoint::mul_base(&s).compress().0
    }

    /// Whether this share is the one `record` lists for its holder, of the
    /// same key and threshold.
    pub fn check(&self, record: &KeyRecord) -> Result<()> {
        if record.key != self.key {
            return Err(ThresholdError::WrongKey {
                want: record.key,
                got: self.key,
            });
        }
        if record.threshold != self.threshold
            || record.verifying_share(self.holder) != Some(self.verifying_share())
        {
            return Err(ThresholdError::Inconsistent(
                "the share is not the one the record lists for its holder",
            ));
        }
        Ok(())
    }

    fn key_package(&self) -> KeyPackage {
        KeyPackage::new(
            identifier(self.holder),
            SigningShare::deserialize(&*self.secret).expect("a checked share"),
            VerifyingShare::deserialize(&self.verifying_share()).expect("a checked share"),
            VerifyingKey::deserialize(&self.key).expect("a checked share"),
            self.threshold.k,
        )
    }
}

impl fmt::Debug for KeyShare {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeyShare")
            .field("holder", &self.holder)
            .field("key", &hex(&self.key))
            .field("threshold", &self.threshold)
            .finish_non_exhaustive()
    }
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

/// The record and the shares a dealer made, holder 1's share first.
fn from_dealer(
    threshold: Threshold,
    shares: BTreeMap<Identifier, frost::keys::SecretShare>,
    public: &PublicKeyPackage,
) -> Result<(KeyRecord, Vec<KeyShare>)> {
    let n = threshold.n;
    let key: [u8; 32] = public
        .verifying_key()
        .serialize()
        .ok()
        .and_then(|k| k.try_into().ok())
        .ok_or(ThresholdError::Inconsistent("the key"))?;
    let mut verifying = Vec::new();
    let mut out = Vec::new();
    for holder in 1..=n {
        let share = shares
            .get(&identifier(holder))
            .ok_or(ThresholdError::MissingShare(holder))?;
        let package = KeyPackage::try_from(share.clone()).map_err(|e| frost_error(e, n))?;
        let secret: [u8; 32] = package
            .signing_share()
            .serialize()
            .try_into()
            .map_err(|_| ThresholdError::Malformed("key share"))?;
        let share = KeyShare {
            holder,
            threshold,
            key,
            secret: Zeroizing::new(secret),
        };
        verifying.push(share.verifying_share());
        out.push(share);
    }
    Ok((KeyRecord::new(threshold, key, verifying)?, out))
}

/// A new threshold key, made by a trusted dealer: the record and the `n`
/// shares, holder 1's first. The dealer sees every share, so it must run
/// where no one else can read its memory, and give each share to its
/// holder alone. [`dkg_start`] makes a key that no one ever sees whole.
pub fn deal<R: RngCore + CryptoRng>(
    threshold: Threshold,
    rng: &mut R,
) -> Result<(KeyRecord, Vec<KeyShare>)> {
    let (shares, public) = frost::keys::generate_with_dealer(
        threshold.n,
        threshold.k,
        frost::keys::IdentifierList::Default,
        &mut *rng,
    )
    .map_err(|e| frost_error(e, threshold.n))?;
    from_dealer(threshold, shares, &public)
}

/// Splits an existing Ed25519 key into `n` shares of which `k` sign. The
/// key keeps its public key, so a trust set that names it, and every
/// signature it made, stay as they are. Whoever splits it holds the whole
/// key, so the key file should be destroyed once the shares are with their
/// holders.
pub fn split<R: RngCore + CryptoRng>(
    key: &SigningKey,
    threshold: Threshold,
    rng: &mut R,
) -> Result<(KeyRecord, Vec<KeyShare>)> {
    // The Ed25519 secret scalar of the seed (RFC 8032, section 5.1.5).
    let seed = key.seed();
    let hash = Zeroizing::new(<[u8; 64]>::from(Sha512::digest(&*seed)));
    let mut clamped = Zeroizing::new(array32(&*hash, 0));
    clamped[0] &= 248;
    clamped[31] &= 127;
    clamped[31] |= 64;
    let scalar = Scalar::from_bytes_mod_order(*clamped);
    let secret = frost::SigningKey::deserialize(scalar.as_bytes())
        .map_err(|_| ThresholdError::Malformed("signing key"))?;
    let (shares, public) = frost::keys::split(
        &secret,
        threshold.n,
        threshold.k,
        frost::keys::IdentifierList::Default,
        rng,
    )
    .map_err(|e| frost_error(e, threshold.n))?;
    let (record, shares) = from_dealer(threshold, shares, &public)?;
    if record.key != key.public_key() {
        return Err(ThresholdError::Inconsistent(
            "the shares do not make the key that was split",
        ));
    }
    Ok((record, shares))
}

/// A holder's package for round 1 of distributed key generation, which it
/// sends to every other holder, the same to all. Its bytes:
///
/// ```text
/// "NXD1"         4 bytes
/// holder         2 bytes
/// k              2 bytes
/// n              2 bytes
/// commitments 32 * k bytes, to the coefficients of the holder's polynomial
/// proof         64 bytes, its proof of knowledge of the constant term
/// ```
#[derive(Clone, PartialEq, Eq)]
pub struct DkgRound1 {
    holder: Holder,
    threshold: Threshold,
    commitments: Vec<[u8; 32]>,
    proof: [u8; 64],
}

impl DkgRound1 {
    /// Reads a round 1 package, and checks its form.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        const MALFORMED: ThresholdError = ThresholdError::Malformed("key generation package");
        if bytes.len() < 10 || &bytes[..4] != DKG_ROUND1_MAGIC {
            return Err(MALFORMED);
        }
        let holder = u16_at(bytes, 4);
        let threshold = Threshold::new(u16_at(bytes, 6), u16_at(bytes, 8))?;
        if holder == 0 || holder > threshold.n {
            return Err(ThresholdError::UnknownHolder(holder));
        }
        let k = usize::from(threshold.k);
        if bytes.len() != 10 + 32 * k + 64 {
            return Err(MALFORMED);
        }
        let commitments: Vec<[u8; 32]> = bytes[10..10 + 32 * k].as_chunks::<32>().0.to_vec();
        if commitments.iter().any(|c| point(c).is_none()) {
            return Err(MALFORMED);
        }
        let proof = bytes[10 + 32 * k..].try_into().expect("64 bytes");
        let round = DkgRound1 {
            holder,
            threshold,
            commitments,
            proof,
        };
        round.package().map_err(|_| MALFORMED)?;
        Ok(round)
    }

    /// The package's bytes.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(10 + 32 * self.commitments.len() + 64);
        out.extend_from_slice(DKG_ROUND1_MAGIC);
        out.extend_from_slice(&self.holder.to_be_bytes());
        out.extend_from_slice(&self.threshold.k.to_be_bytes());
        out.extend_from_slice(&self.threshold.n.to_be_bytes());
        self.commitments
            .iter()
            .for_each(|c| out.extend_from_slice(c));
        out.extend_from_slice(&self.proof);
        out
    }

    /// The holder that sent it.
    pub fn holder(&self) -> Holder {
        self.holder
    }

    /// The threshold of the key being made.
    pub fn threshold(&self) -> Threshold {
        self.threshold
    }

    fn package(&self) -> std::result::Result<frost::keys::dkg::round1::Package, frost::Error> {
        let commitment =
            frost::keys::VerifiableSecretSharingCommitment::deserialize(self.commitments.clone())?;
        let proof = frost::Signature::deserialize(&self.proof)?;
        Ok(frost::keys::dkg::round1::Package::new(commitment, proof))
    }

    fn from_package(
        holder: Holder,
        threshold: Threshold,
        package: &frost::keys::dkg::round1::Package,
    ) -> Result<Self> {
        let commitments = package
            .commitment()
            .serialize()
            .map_err(|e| frost_error(e, threshold.n))?
            .into_iter()
            .map(|c| {
                c.try_into()
                    .map_err(|_| ThresholdError::Malformed("commitment"))
            })
            .collect::<Result<_>>()?;
        let proof = package
            .proof_of_knowledge()
            .serialize()
            .map_err(|e| frost_error(e, threshold.n))?
            .try_into()
            .map_err(|_| ThresholdError::Malformed("proof"))?;
        Ok(DkgRound1 {
            holder,
            threshold,
            commitments,
            proof,
        })
    }
}

impl fmt::Debug for DkgRound1 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DkgRound1")
            .field("holder", &self.holder)
            .field("threshold", &self.threshold)
            .finish_non_exhaustive()
    }
}

/// A package for round 2 of distributed key generation, from one holder to
/// another. It holds a secret: send it to its recipient alone, over a
/// channel no one else reads. Its bytes:
///
/// ```text
/// "NXE1"    4 bytes
/// from      2 bytes, the sender
/// to        2 bytes, the recipient
/// share    32 bytes, the sender's polynomial at the recipient's number
/// ```
#[derive(Clone, PartialEq, Eq)]
pub struct DkgRound2 {
    from: Holder,
    to: Holder,
    share: Zeroizing<[u8; 32]>,
}

/// The size of a round 2 package.
pub const DKG_ROUND2_SIZE: usize = 4 + 2 + 2 + 32;

impl DkgRound2 {
    /// Reads a round 2 package, and checks its form.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        const MALFORMED: ThresholdError = ThresholdError::Malformed("key generation package");
        if bytes.len() != DKG_ROUND2_SIZE || &bytes[..4] != DKG_ROUND2_MAGIC {
            return Err(MALFORMED);
        }
        let (from, to) = (u16_at(bytes, 4), u16_at(bytes, 6));
        let share = Zeroizing::new(array32(bytes, 8));
        if from == 0 || to == 0 || from == to || secret_scalar(&share).is_none() {
            return Err(MALFORMED);
        }
        Ok(DkgRound2 { from, to, share })
    }

    /// The package's bytes. They hold a secret.
    pub fn to_bytes(&self) -> Zeroizing<Vec<u8>> {
        let mut out = Zeroizing::new(Vec::with_capacity(DKG_ROUND2_SIZE));
        out.extend_from_slice(DKG_ROUND2_MAGIC);
        out.extend_from_slice(&self.from.to_be_bytes());
        out.extend_from_slice(&self.to.to_be_bytes());
        out.extend_from_slice(&*self.share);
        out
    }

    /// The holder that sent it.
    pub fn from(&self) -> Holder {
        self.from
    }

    /// The holder it is for.
    pub fn to(&self) -> Holder {
        self.to
    }
}

impl fmt::Debug for DkgRound2 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DkgRound2")
            .field("from", &self.from)
            .field("to", &self.to)
            .finish_non_exhaustive()
    }
}

/// What a holder keeps, secret, between the steps of distributed key
/// generation: after round 1 ([`DKG_SECRET1_MAGIC`]) and after round 2
/// ([`DKG_SECRET2_MAGIC`]). Only the holder's own tool reads it, so past
/// its header (magic, holder, `k`, `n`) its bytes are the FROST library's
/// own serialization.
#[derive(Clone, PartialEq, Eq)]
pub struct DkgSecret {
    round: u8,
    holder: Holder,
    threshold: Threshold,
    inner: Zeroizing<Vec<u8>>,
}

impl DkgSecret {
    /// Reads a holder's state, and checks its form.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        const MALFORMED: ThresholdError = ThresholdError::Malformed("key generation state");
        if bytes.len() < 10 {
            return Err(MALFORMED);
        }
        let round = match &bytes[..4] {
            m if m == DKG_SECRET1_MAGIC => 1,
            m if m == DKG_SECRET2_MAGIC => 2,
            _ => return Err(MALFORMED),
        };
        let holder = u16_at(bytes, 4);
        let threshold = Threshold::new(u16_at(bytes, 6), u16_at(bytes, 8))?;
        if holder == 0 || holder > threshold.n {
            return Err(ThresholdError::UnknownHolder(holder));
        }
        let state = DkgSecret {
            round,
            holder,
            threshold,
            inner: Zeroizing::new(bytes[10..].to_vec()),
        };
        let ok = match round {
            1 => state.round1_secret().is_ok(),
            _ => state.round2_secret().is_ok(),
        };
        ok.then_some(state).ok_or(MALFORMED)
    }

    /// The state's bytes. They hold secrets.
    pub fn to_bytes(&self) -> Zeroizing<Vec<u8>> {
        let mut out = Zeroizing::new(Vec::with_capacity(10 + self.inner.len()));
        out.extend_from_slice(if self.round == 1 {
            DKG_SECRET1_MAGIC
        } else {
            DKG_SECRET2_MAGIC
        });
        out.extend_from_slice(&self.holder.to_be_bytes());
        out.extend_from_slice(&self.threshold.k.to_be_bytes());
        out.extend_from_slice(&self.threshold.n.to_be_bytes());
        out.extend_from_slice(&self.inner);
        out
    }

    /// The holder whose state it is.
    pub fn holder(&self) -> Holder {
        self.holder
    }

    /// The round it follows: 1 or 2.
    pub fn round(&self) -> u8 {
        self.round
    }

    /// The threshold of the key being made.
    pub fn threshold(&self) -> Threshold {
        self.threshold
    }

    fn round1_secret(
        &self,
    ) -> std::result::Result<frost::keys::dkg::round1::SecretPackage, frost::Error> {
        frost::keys::dkg::round1::SecretPackage::deserialize(&self.inner)
    }

    fn round2_secret(
        &self,
    ) -> std::result::Result<frost::keys::dkg::round2::SecretPackage, frost::Error> {
        frost::keys::dkg::round2::SecretPackage::deserialize(&self.inner)
    }
}

impl fmt::Debug for DkgSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DkgSecret")
            .field("round", &self.round)
            .field("holder", &self.holder)
            .field("threshold", &self.threshold)
            .finish_non_exhaustive()
    }
}

/// Round 1 of distributed key generation, for `holder`: the state it keeps,
/// and the package it sends to every other holder.
pub fn dkg_start<R: RngCore + CryptoRng>(
    holder: Holder,
    threshold: Threshold,
    rng: &mut R,
) -> Result<(DkgSecret, DkgRound1)> {
    if holder == 0 || holder > threshold.n {
        return Err(ThresholdError::UnknownHolder(holder));
    }
    let (secret, package) =
        frost::keys::dkg::part1(identifier(holder), threshold.n, threshold.k, &mut *rng)
            .map_err(|e| frost_error(e, threshold.n))?;
    let state = DkgSecret {
        round: 1,
        holder,
        threshold,
        inner: Zeroizing::new(
            secret
                .serialize()
                .map_err(|e| frost_error(e, threshold.n))?,
        ),
    };
    Ok((state, DkgRound1::from_package(holder, threshold, &package)?))
}

/// Every holder's round 1 package, by holder: exactly one from each of the
/// `n` holders, all for `threshold`, `own` among them.
fn round1_map(
    own: &DkgSecret,
    round1: &[DkgRound1],
) -> Result<BTreeMap<Identifier, frost::keys::dkg::round1::Package>> {
    let mut seen = BTreeSet::new();
    let mut packages = BTreeMap::new();
    for r in round1 {
        if r.threshold != own.threshold {
            return Err(ThresholdError::BadThreshold {
                k: r.threshold.k,
                n: r.threshold.n,
            });
        }
        if !seen.insert(r.holder) {
            return Err(ThresholdError::DuplicateHolder(r.holder));
        }
        if r.holder != own.holder {
            let package = r.package().map_err(|e| frost_error(e, own.threshold.n))?;
            packages.insert(identifier(r.holder), package);
        }
    }
    if let Some(missing) = (1..=own.threshold.n).find(|h| !seen.contains(h)) {
        return Err(ThresholdError::MissingShare(missing));
    }
    Ok(packages)
}

/// Round 2 of distributed key generation: given every holder's round 1
/// package (its own included), the state the holder keeps, and one package
/// for each other holder, to be sent to that holder alone.
pub fn dkg_shares(state: &DkgSecret, round1: &[DkgRound1]) -> Result<(DkgSecret, Vec<DkgRound2>)> {
    if state.round != 1 {
        return Err(ThresholdError::Malformed(
            "key generation state after round 1",
        ));
    }
    let n = state.threshold.n;
    let packages = round1_map(state, round1)?;
    let secret = state
        .round1_secret()
        .map_err(|_| ThresholdError::Malformed("key generation state"))?;
    let (secret, out) =
        frost::keys::dkg::part2(secret, &packages).map_err(|e| frost_error(e, n))?;
    let mut sends = Vec::new();
    for (id, package) in &out {
        let to = holder_of(id, n).ok_or(ThresholdError::Malformed("recipient"))?;
        let share: [u8; 32] = package
            .signing_share()
            .serialize()
            .try_into()
            .map_err(|_| ThresholdError::Malformed("share"))?;
        sends.push(DkgRound2 {
            from: state.holder,
            to,
            share: Zeroizing::new(share),
        });
    }
    let next = DkgSecret {
        round: 2,
        holder: state.holder,
        threshold: state.threshold,
        inner: Zeroizing::new(secret.serialize().map_err(|e| frost_error(e, n))?),
    };
    Ok((next, sends))
}

/// The end of distributed key generation: given every holder's round 1
/// package (the same as in [`dkg_shares`]) and the round 2 package every
/// other holder sent to this one, the key record and this holder's share.
/// Every holder gets the same record when every holder received the same
/// round 1 packages; holders compare their records before the key is used.
pub fn dkg_finish(
    state: &DkgSecret,
    round1: &[DkgRound1],
    round2: &[DkgRound2],
) -> Result<(KeyRecord, KeyShare)> {
    if state.round != 2 {
        return Err(ThresholdError::Malformed(
            "key generation state after round 2",
        ));
    }
    let n = state.threshold.n;
    let packages = round1_map(state, round1)?;
    let mut received = BTreeMap::new();
    for r in round2 {
        if r.to != state.holder || r.from == 0 || r.from > n {
            return Err(ThresholdError::UnknownHolder(r.from));
        }
        let share = SigningShare::deserialize(&*r.share)
            .map_err(|_| ThresholdError::Malformed("key generation package"))?;
        if received
            .insert(
                identifier(r.from),
                frost::keys::dkg::round2::Package::new(share),
            )
            .is_some()
        {
            return Err(ThresholdError::DuplicateHolder(r.from));
        }
    }
    if let Some(missing) =
        (1..=n).find(|h| *h != state.holder && !received.contains_key(&identifier(*h)))
    {
        return Err(ThresholdError::MissingShare(missing));
    }
    let secret = state
        .round2_secret()
        .map_err(|_| ThresholdError::Malformed("key generation state"))?;
    let (package, public) =
        frost::keys::dkg::part3(&secret, &packages, &received).map_err(|e| frost_error(e, n))?;
    let key: [u8; 32] = public
        .verifying_key()
        .serialize()
        .ok()
        .and_then(|k| k.try_into().ok())
        .ok_or(ThresholdError::Inconsistent("the key"))?;
    let mut shares = Vec::new();
    for holder in 1..=n {
        let share = public
            .verifying_shares()
            .get(&identifier(holder))
            .and_then(|s| s.serialize().ok())
            .and_then(|s| s.try_into().ok())
            .ok_or(ThresholdError::MissingShare(holder))?;
        shares.push(share);
    }
    let record = KeyRecord::new(state.threshold, key, shares)?;
    let secret: [u8; 32] = package
        .signing_share()
        .serialize()
        .try_into()
        .map_err(|_| ThresholdError::Malformed("key share"))?;
    let share = KeyShare {
        holder: state.holder,
        threshold: state.threshold,
        key,
        secret: Zeroizing::new(secret),
    };
    share.check(&record)?;
    Ok((record, share))
}

/// A holder's nonces for one signing: a secret, used once. Signing with the
/// same nonces twice, for two requests, gives the holder's share away;
/// [`sign_share`] takes them by value, and a tool that keeps them in a file
/// removes the file before it signs. Its bytes:
///
/// ```text
/// "NXN1"     4 bytes
/// holder     2 bytes
/// key       32 bytes
/// hiding    32 bytes, a canonical scalar
/// binding   32 bytes, a canonical scalar
/// ```
pub struct Nonces {
    holder: Holder,
    key: [u8; 32],
    nonces: SigningNonces,
}

/// The size of a nonces file.
pub const NONCES_SIZE: usize = 4 + 2 + 32 + 64;

impl Nonces {
    /// Reads a nonces file, and checks its form.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        const MALFORMED: ThresholdError = ThresholdError::Malformed("nonces");
        if bytes.len() != NONCES_SIZE || &bytes[..4] != NONCES_MAGIC {
            return Err(MALFORMED);
        }
        let holder = u16_at(bytes, 4);
        let key = array32(bytes, 6);
        let hiding = frost_core::round1::Nonce::<frost::Ed25519Sha512>::deserialize(&bytes[38..70])
            .map_err(|_| MALFORMED)?;
        let binding = frost_core::round1::Nonce::<frost::Ed25519Sha512>::deserialize(&bytes[70..])
            .map_err(|_| MALFORMED)?;
        let nonces = Nonces {
            holder,
            key,
            nonces: SigningNonces::from_nonces(hiding, binding),
        };
        if holder == 0 || point(&key).is_none() || nonces.commitment().is_err() {
            return Err(MALFORMED);
        }
        Ok(nonces)
    }

    /// The file's bytes. They hold the secret nonces.
    pub fn to_bytes(&self) -> Zeroizing<Vec<u8>> {
        let mut out = Zeroizing::new(Vec::with_capacity(NONCES_SIZE));
        out.extend_from_slice(NONCES_MAGIC);
        out.extend_from_slice(&self.holder.to_be_bytes());
        out.extend_from_slice(&self.key);
        out.extend_from_slice(&self.nonces.hiding().serialize());
        out.extend_from_slice(&self.nonces.binding().serialize());
        out
    }

    /// The holder they belong to.
    pub fn holder(&self) -> Holder {
        self.holder
    }

    /// The commitment to these nonces, which the holder sends.
    pub fn commitment(&self) -> Result<Commitment> {
        let c = self.nonces.commitments();
        let bytes = |n: &NonceCommitment| -> Result<[u8; 32]> {
            n.serialize()
                .ok()
                .and_then(|b| b.try_into().ok())
                .ok_or(ThresholdError::Malformed("nonces"))
        };
        Ok(Commitment {
            holder: self.holder,
            key: self.key,
            hiding: bytes(c.hiding())?,
            binding: bytes(c.binding())?,
        })
    }
}

impl fmt::Debug for Nonces {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Nonces")
            .field("holder", &self.holder)
            .finish_non_exhaustive()
    }
}

/// A holder's commitment to its nonces, for one signing: what it sends the
/// coordinator in round 1. Its bytes:
///
/// ```text
/// "NXC1"     4 bytes
/// holder     2 bytes
/// key       32 bytes
/// hiding    32 bytes, a point
/// binding   32 bytes, a point
/// ```
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Commitment {
    holder: Holder,
    key: [u8; 32],
    hiding: [u8; 32],
    binding: [u8; 32],
}

/// The size of a commitment.
pub const COMMITMENT_SIZE: usize = 4 + 2 + 32 + 64;

impl Commitment {
    /// Reads a commitment, and checks its form.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        if bytes.len() != COMMITMENT_SIZE || &bytes[..4] != COMMITMENT_MAGIC {
            return Err(ThresholdError::Malformed("commitment"));
        }
        let c = Commitment {
            holder: u16_at(bytes, 4),
            key: array32(bytes, 6),
            hiding: array32(bytes, 38),
            binding: array32(bytes, 70),
        };
        c.checked()
    }

    fn checked(self) -> Result<Self> {
        if self.holder == 0
            || point(&self.key).is_none()
            || point(&self.hiding).is_none()
            || point(&self.binding).is_none()
        {
            return Err(ThresholdError::Malformed("commitment"));
        }
        Ok(self)
    }

    /// The commitment's bytes.
    pub fn to_bytes(&self) -> [u8; COMMITMENT_SIZE] {
        let mut out = [0; COMMITMENT_SIZE];
        out[..4].copy_from_slice(COMMITMENT_MAGIC);
        out[4..6].copy_from_slice(&self.holder.to_be_bytes());
        out[6..38].copy_from_slice(&self.key);
        out[38..70].copy_from_slice(&self.hiding);
        out[70..].copy_from_slice(&self.binding);
        out
    }

    /// The holder that made it.
    pub fn holder(&self) -> Holder {
        self.holder
    }

    /// The key it is for.
    pub fn key(&self) -> [u8; 32] {
        self.key
    }

    fn signing_commitments(&self) -> SigningCommitments {
        SigningCommitments::new(
            NonceCommitment::deserialize(&self.hiding).expect("a checked commitment"),
            NonceCommitment::deserialize(&self.binding).expect("a checked commitment"),
        )
    }
}

impl fmt::Debug for Commitment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Commitment")
            .field("holder", &self.holder)
            .field("key", &hex(&self.key))
            .finish_non_exhaustive()
    }
}

/// Round 1 of signing, for the holder of `share`: fresh nonces, which the
/// holder keeps secret and uses once, and the commitment it sends.
pub fn commit<R: RngCore + CryptoRng>(
    share: &KeyShare,
    rng: &mut R,
) -> Result<(Nonces, Commitment)> {
    let signing = SigningShare::deserialize(&*share.secret).expect("a checked share");
    let nonces = Nonces {
        holder: share.holder,
        key: share.key,
        nonces: SigningNonces::new(&signing, rng),
    };
    let commitment = nonces.commitment()?;
    Ok((nonces, commitment))
}

/// What a coordinator asks the signing holders to sign: the message, and
/// the commitment of each holder that signs, at least `k` of them. Its
/// bytes:
///
/// ```text
/// "NXQ1"          4 bytes
/// key            32 bytes
/// count           2 bytes, the holders that sign
/// commitments    66 bytes each, in ascending order of holder, none twice:
///   holder        2 bytes
///   hiding       32 bytes
///   binding      32 bytes
/// message length  4 bytes, at most MAX_MESSAGE
/// message         the bytes to sign
/// ```
#[derive(Clone, PartialEq, Eq)]
pub struct SigningRequest {
    key: [u8; 32],
    commitments: Vec<Commitment>,
    message: Vec<u8>,
}

impl SigningRequest {
    /// A request to the holders of `record` to sign `message`, with their
    /// commitments: at least `k` of them, from distinct holders of the key.
    pub fn new(record: &KeyRecord, message: Vec<u8>, commitments: Vec<Commitment>) -> Result<Self> {
        let request = Self::unchecked(record.key, message, commitments)?;
        for c in &request.commitments {
            if c.holder > record.threshold.n {
                return Err(ThresholdError::UnknownHolder(c.holder));
            }
        }
        if request.commitments.len() < usize::from(record.threshold.k) {
            return Err(ThresholdError::TooFewHolders {
                need: record.threshold.k,
                got: request.commitments.len(),
            });
        }
        Ok(request)
    }

    fn unchecked(
        key: [u8; 32],
        message: Vec<u8>,
        mut commitments: Vec<Commitment>,
    ) -> Result<Self> {
        if message.len() > MAX_MESSAGE {
            return Err(ThresholdError::Malformed("signing request"));
        }
        commitments.sort_by_key(|c| c.holder);
        for pair in commitments.windows(2) {
            if pair[0].holder == pair[1].holder {
                return Err(ThresholdError::DuplicateHolder(pair[0].holder));
            }
        }
        if let Some(c) = commitments.iter().find(|c| c.key != key) {
            return Err(ThresholdError::WrongKey {
                want: key,
                got: c.key,
            });
        }
        Ok(SigningRequest {
            key,
            commitments,
            message,
        })
    }

    /// Reads a request, and checks its form.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        const MALFORMED: ThresholdError = ThresholdError::Malformed("signing request");
        if bytes.len() < 4 + 32 + 2 + 4 || &bytes[..4] != REQUEST_MAGIC {
            return Err(MALFORMED);
        }
        let key = array32(bytes, 4);
        if point(&key).is_none() {
            return Err(MALFORMED);
        }
        let count = usize::from(u16_at(bytes, 36));
        let mut at = 38;
        let mut commitments = Vec::with_capacity(count);
        let mut last = 0;
        for _ in 0..count {
            let item = bytes.get(at..at + 66).ok_or(MALFORMED)?;
            let c = Commitment {
                holder: u16_at(item, 0),
                key,
                hiding: array32(item, 2),
                binding: array32(item, 34),
            }
            .checked()
            .map_err(|_| MALFORMED)?;
            if c.holder <= last {
                return Err(MALFORMED);
            }
            last = c.holder;
            commitments.push(c);
            at += 66;
        }
        let len = bytes
            .get(at..at + 4)
            .map(|b| u32::from_be_bytes(b.try_into().expect("4 bytes")) as usize)
            .ok_or(MALFORMED)?;
        at += 4;
        if len > MAX_MESSAGE || bytes.len() != at + len {
            return Err(MALFORMED);
        }
        Self::unchecked(key, bytes[at..].to_vec(), commitments)
    }

    /// The request's bytes.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(42 + 66 * self.commitments.len() + self.message.len());
        out.extend_from_slice(REQUEST_MAGIC);
        out.extend_from_slice(&self.key);
        out.extend_from_slice(&(self.commitments.len() as u16).to_be_bytes());
        for c in &self.commitments {
            out.extend_from_slice(&c.holder.to_be_bytes());
            out.extend_from_slice(&c.hiding);
            out.extend_from_slice(&c.binding);
        }
        out.extend_from_slice(&(self.message.len() as u32).to_be_bytes());
        out.extend_from_slice(&self.message);
        out
    }

    /// The key that signs.
    pub fn key(&self) -> [u8; 32] {
        self.key
    }

    /// The bytes to sign.
    pub fn message(&self) -> &[u8] {
        &self.message
    }

    /// The holders that sign, in ascending order.
    pub fn holders(&self) -> Vec<Holder> {
        self.commitments.iter().map(|c| c.holder).collect()
    }

    fn package(&self) -> SigningPackage {
        let commitments = self
            .commitments
            .iter()
            .map(|c| (identifier(c.holder), c.signing_commitments()))
            .collect();
        SigningPackage::new(commitments, &self.message)
    }
}

impl fmt::Debug for SigningRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SigningRequest")
            .field("key", &hex(&self.key))
            .field("holders", &self.holders())
            .field("message", &self.message.len())
            .finish()
    }
}

/// A holder's share of a signature: what it sends the coordinator in
/// round 2. Its bytes:
///
/// ```text
/// "NXZ1"     4 bytes
/// holder     2 bytes
/// key       32 bytes
/// share     32 bytes, a canonical scalar
/// ```
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct SignatureShare {
    holder: Holder,
    key: [u8; 32],
    share: [u8; 32],
}

/// The size of a signature share.
pub const SIGNATURE_SHARE_SIZE: usize = 4 + 2 + 32 + 32;

impl SignatureShare {
    /// Reads a signature share, and checks its form.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        const MALFORMED: ThresholdError = ThresholdError::Malformed("signature share");
        if bytes.len() != SIGNATURE_SHARE_SIZE || &bytes[..4] != SIGNATURE_SHARE_MAGIC {
            return Err(MALFORMED);
        }
        let share = SignatureShare {
            holder: u16_at(bytes, 4),
            key: array32(bytes, 6),
            share: array32(bytes, 38),
        };
        if share.holder == 0
            || point(&share.key).is_none()
            || frost::round2::SignatureShare::deserialize(&share.share).is_err()
        {
            return Err(MALFORMED);
        }
        Ok(share)
    }

    /// The share's bytes.
    pub fn to_bytes(&self) -> [u8; SIGNATURE_SHARE_SIZE] {
        let mut out = [0; SIGNATURE_SHARE_SIZE];
        out[..4].copy_from_slice(SIGNATURE_SHARE_MAGIC);
        out[4..6].copy_from_slice(&self.holder.to_be_bytes());
        out[6..38].copy_from_slice(&self.key);
        out[38..].copy_from_slice(&self.share);
        out
    }

    /// The holder that made it.
    pub fn holder(&self) -> Holder {
        self.holder
    }
}

impl fmt::Debug for SignatureShare {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SignatureShare")
            .field("holder", &self.holder)
            .field("key", &hex(&self.key))
            .finish_non_exhaustive()
    }
}

/// Round 2 of signing, for the holder of `share`: its share of the
/// signature of the request's message. It refuses a request for another
/// key, one with fewer than `k` holders, and one that does not hold the
/// commitment of exactly these nonces. The nonces are used up.
pub fn sign_share(
    share: &KeyShare,
    nonces: Nonces,
    request: &SigningRequest,
) -> Result<SignatureShare> {
    for key in [nonces.key, request.key] {
        if key != share.key {
            return Err(ThresholdError::WrongKey {
                want: share.key,
                got: key,
            });
        }
    }
    if nonces.holder != share.holder {
        return Err(ThresholdError::CommitmentMismatch);
    }
    if request.commitments.len() < usize::from(share.threshold.k) {
        return Err(ThresholdError::TooFewHolders {
            need: share.threshold.k,
            got: request.commitments.len(),
        });
    }
    if let Some(c) = request
        .commitments
        .iter()
        .find(|c| c.holder > share.threshold.n)
    {
        return Err(ThresholdError::UnknownHolder(c.holder));
    }
    let own = request
        .commitments
        .iter()
        .find(|c| c.holder == share.holder)
        .ok_or(ThresholdError::NotInRequest(share.holder))?;
    if *own != nonces.commitment()? {
        return Err(ThresholdError::CommitmentMismatch);
    }
    let signed = frost::round2::sign(&request.package(), &nonces.nonces, &share.key_package())
        .map_err(|_| ThresholdError::CommitmentMismatch)?;
    let bytes: [u8; 32] = signed
        .serialize()
        .try_into()
        .map_err(|_| ThresholdError::Malformed("signature share"))?;
    Ok(SignatureShare {
        holder: share.holder,
        key: share.key,
        share: bytes,
    })
}

/// The coordinator's last step: the signature of the request's message by
/// the key of `record`, from the signature share of every holder of the
/// request. It refuses shares for another key or from holders outside the
/// request, a missing share, and names every holder whose share does not
/// verify. The signature is an ordinary Ed25519 signature by the key,
/// checked before it is returned.
pub fn aggregate(
    record: &KeyRecord,
    request: &SigningRequest,
    shares: &[SignatureShare],
) -> Result<[u8; 64]> {
    if request.key != record.key {
        return Err(ThresholdError::WrongKey {
            want: record.key,
            got: request.key,
        });
    }
    let k = record.threshold.k;
    if let Some(c) = request
        .commitments
        .iter()
        .find(|c| c.holder > record.threshold.n)
    {
        return Err(ThresholdError::UnknownHolder(c.holder));
    }
    if request.commitments.len() < usize::from(k) {
        return Err(ThresholdError::TooFewHolders {
            need: k,
            got: request.commitments.len(),
        });
    }
    let holders = request.holders();
    let mut by_holder = BTreeMap::new();
    for s in shares {
        if s.key != record.key {
            return Err(ThresholdError::WrongKey {
                want: record.key,
                got: s.key,
            });
        }
        if !holders.contains(&s.holder) {
            return Err(ThresholdError::NotInRequest(s.holder));
        }
        let share = frost::round2::SignatureShare::deserialize(&s.share)
            .map_err(|_| ThresholdError::Malformed("signature share"))?;
        if by_holder.insert(identifier(s.holder), share).is_some() {
            return Err(ThresholdError::DuplicateHolder(s.holder));
        }
    }
    if let Some(missing) = holders
        .iter()
        .find(|h| !by_holder.contains_key(&identifier(**h)))
    {
        return Err(ThresholdError::MissingShare(*missing));
    }
    let signature = frost::aggregate_custom(
        &request.package(),
        &by_holder,
        &record.public_key_package(),
        frost::CheaterDetection::AllCheaters,
    )
    .map_err(|e| match e {
        frost::Error::InvalidSignatureShare { culprits } => ThresholdError::BadShares(
            culprits
                .iter()
                .filter_map(|id| holder_of(id, record.threshold.n))
                .collect(),
        ),
        _ => ThresholdError::BadSignature,
    })?;
    let bytes: [u8; 64] = signature
        .serialize()
        .ok()
        .and_then(|s| s.try_into().ok())
        .ok_or(ThresholdError::BadSignature)?;
    if !verify_signature(&record.key, &request.message, &bytes) {
        return Err(ThresholdError::BadSignature);
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand_chacha::ChaCha20Rng;
    use rand_chacha::rand_core::SeedableRng;

    fn rng(seed: u8) -> ChaCha20Rng {
        ChaCha20Rng::from_seed([seed; 32])
    }

    /// Signs `message` with the holders `signers` (numbers from 1).
    fn sign_with(
        record: &KeyRecord,
        shares: &[KeyShare],
        signers: &[Holder],
        message: &[u8],
        rng: &mut ChaCha20Rng,
    ) -> Result<[u8; 64]> {
        let mut nonces = Vec::new();
        let mut commitments = Vec::new();
        for &h in signers {
            let (n, c) = commit(&shares[usize::from(h) - 1], rng)?;
            nonces.push(n);
            commitments.push(c);
        }
        let request = SigningRequest::new(record, message.to_vec(), commitments)?;
        let signed = signers
            .iter()
            .zip(nonces)
            .map(|(h, n)| sign_share(&shares[usize::from(*h) - 1], n, &request))
            .collect::<Result<Vec<_>>>()?;
        aggregate(record, &request, &signed)
    }

    #[test]
    fn every_set_of_k_holders_signs() {
        let mut r = rng(1);
        let (record, shares) = deal(Threshold::new(3, 5).unwrap(), &mut r).unwrap();
        assert_eq!(
            KeyRecord::from_bytes(&record.to_bytes()),
            Ok(record.clone())
        );
        for set in [&[1, 2, 3][..], &[2, 4, 5], &[1, 3, 5], &[1, 2, 3, 4, 5]] {
            let sig = sign_with(&record, &shares, set, b"m", &mut r).unwrap();
            assert!(verify_signature(&record.key(), b"m", &sig), "{set:?}");
        }
        assert_eq!(
            sign_with(&record, &shares, &[1, 2], b"m", &mut r),
            Err(ThresholdError::TooFewHolders { need: 3, got: 2 })
        );
    }

    #[test]
    fn shares_round_trip_and_match_the_record() {
        let mut r = rng(2);
        let (record, shares) = deal(Threshold::new(2, 3).unwrap(), &mut r).unwrap();
        for s in &shares {
            let back = KeyShare::from_bytes(&s.to_bytes()).unwrap();
            assert_eq!(&back, s);
            back.check(&record).unwrap();
        }
        let (other, _) = deal(Threshold::new(2, 3).unwrap(), &mut r).unwrap();
        assert!(matches!(
            shares[0].check(&other),
            Err(ThresholdError::WrongKey { .. })
        ));
    }

    #[test]
    fn a_split_key_keeps_its_public_key() {
        let key = SigningKey::from_seed(&[7; 32]);
        let mut r = rng(3);
        let (record, shares) = split(&key, Threshold::new(2, 3).unwrap(), &mut r).unwrap();
        assert_eq!(record.key(), key.public_key());
        let sig = sign_with(&record, &shares, &[2, 3], b"x", &mut r).unwrap();
        assert!(verify_signature(&key.public_key(), b"x", &sig));
    }

    #[test]
    fn records_with_a_false_threshold_are_refused() {
        let mut r = rng(4);
        let (record, _) = deal(Threshold::new(3, 4).unwrap(), &mut r).unwrap();
        let mut bytes = record.to_bytes();
        // Claim 4 of 4: the shares lie on a polynomial of degree 2, not 3.
        bytes[5] = 4;
        assert_eq!(
            KeyRecord::from_bytes(&bytes),
            Err(ThresholdError::Inconsistent(
                "fewer than k holders determine the key"
            ))
        );
        // Claim 2 of 4: the first two shares do not give the key.
        bytes[5] = 2;
        assert_eq!(
            KeyRecord::from_bytes(&bytes),
            Err(ThresholdError::Inconsistent(
                "the first k verifying shares do not interpolate to the key"
            ))
        );
        // A share swapped for another point.
        let mut bytes = record.to_bytes();
        let last = bytes.len() - 32;
        bytes[last..].copy_from_slice(&EdwardsPoint::mul_base(&Scalar::from(9u8)).compress().0);
        assert_eq!(
            KeyRecord::from_bytes(&bytes),
            Err(ThresholdError::Inconsistent(
                "a verifying share is off the key's polynomial"
            ))
        );
        // The identity is not a key.
        let mut bytes = record.to_bytes();
        bytes[8..40].copy_from_slice(&EdwardsPoint::identity().compress().0);
        assert!(matches!(
            KeyRecord::from_bytes(&bytes),
            Err(ThresholdError::Inconsistent(_))
        ));
        assert_eq!(
            KeyRecord::from_bytes(&record.to_bytes()[..100]),
            Err(ThresholdError::Malformed("key record"))
        );
    }

    #[test]
    fn distributed_generation_makes_one_key() {
        let t = Threshold::new(2, 3).unwrap();
        let mut states = Vec::new();
        let mut round1 = Vec::new();
        for h in 1..=3 {
            let (s, p) = dkg_start(h, t, &mut rng(10 + h as u8)).unwrap();
            let s = DkgSecret::from_bytes(&s.to_bytes()).unwrap();
            assert_eq!(DkgRound1::from_bytes(&p.to_bytes()).unwrap(), p);
            states.push(s);
            round1.push(p);
        }
        let mut next = Vec::new();
        let mut sent = Vec::new();
        for s in &states {
            let (n, out) = dkg_shares(s, &round1).unwrap();
            next.push(DkgSecret::from_bytes(&n.to_bytes()).unwrap());
            for p in out {
                sent.push(DkgRound2::from_bytes(&p.to_bytes()).unwrap());
            }
        }
        let mut records = Vec::new();
        let mut shares = Vec::new();
        for s in &next {
            let mine: Vec<_> = sent
                .iter()
                .filter(|p| p.to() == s.holder())
                .cloned()
                .collect();
            let (record, share) = dkg_finish(s, &round1, &mine).unwrap();
            records.push(record);
            shares.push(share);
        }
        assert!(records.windows(2).all(|w| w[0] == w[1]));
        let sig = sign_with(&records[0], &shares, &[1, 3], b"dkg", &mut rng(20)).unwrap();
        assert!(verify_signature(&records[0].key(), b"dkg", &sig));

        // A holder whose round 2 share was changed names its sender.
        let mut bad: Vec<_> = sent.iter().filter(|p| p.to() == 1).cloned().collect();
        let mut bytes = bad[0].to_bytes();
        bytes[8] ^= 1;
        bad[0] = DkgRound2::from_bytes(&bytes).unwrap();
        let from = bad[0].from();
        match dkg_finish(&next[0], &round1, &bad) {
            Err(ThresholdError::KeyGeneration { culprits, .. }) => assert_eq!(culprits, [from]),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_coordinator_names_a_bad_share_and_refuses_strangers() {
        let mut r = rng(5);
        let (record, shares) = deal(Threshold::new(2, 3).unwrap(), &mut r).unwrap();
        let (n1, c1) = commit(&shares[0], &mut r).unwrap();
        let (n2, c2) = commit(&shares[1], &mut r).unwrap();
        let (_, c3) = commit(&shares[2], &mut r).unwrap();
        let request = SigningRequest::new(&record, b"m".to_vec(), vec![c2, c1]).unwrap();
        assert_eq!(
            SigningRequest::from_bytes(&request.to_bytes()),
            Ok(request.clone())
        );
        let s1 = sign_share(&shares[0], n1, &request).unwrap();
        let s2 = sign_share(&shares[1], n2, &request).unwrap();

        let mut forged = s2;
        forged.share = s1.share;
        assert_eq!(
            aggregate(&record, &request, &[s1, forged]),
            Err(ThresholdError::BadShares(vec![2]))
        );
        assert_eq!(
            aggregate(&record, &request, &[s1]),
            Err(ThresholdError::MissingShare(2))
        );
        let stranger = SignatureShare { holder: 3, ..s1 };
        assert_eq!(
            aggregate(&record, &request, &[s1, s2, stranger]),
            Err(ThresholdError::NotInRequest(3))
        );
        assert_eq!(
            SigningRequest::new(&record, b"m".to_vec(), vec![c1, c1]),
            Err(ThresholdError::DuplicateHolder(1))
        );
        assert!(SigningRequest::new(&record, b"m".to_vec(), vec![c1, c3]).is_ok());

        // A holder whose commitment is not in the request does not sign.
        let (n3, _) = commit(&shares[2], &mut r).unwrap();
        assert_eq!(
            sign_share(&shares[2], n3, &request).err(),
            Some(ThresholdError::NotInRequest(3))
        );
        // Nor does one whose commitment was replaced.
        let (n1, _) = commit(&shares[0], &mut r).unwrap();
        assert_eq!(
            sign_share(&shares[0], n1, &request).err(),
            Some(ThresholdError::CommitmentMismatch)
        );
    }

    #[test]
    fn nonces_round_trip() {
        let mut r = rng(6);
        let (_, shares) = deal(Threshold::new(2, 2).unwrap(), &mut r).unwrap();
        let (n, c) = commit(&shares[0], &mut r).unwrap();
        let back = Nonces::from_bytes(&n.to_bytes()).unwrap();
        assert_eq!(back.commitment().unwrap(), c);
        assert_eq!(Commitment::from_bytes(&c.to_bytes()), Ok(c));
    }
}
