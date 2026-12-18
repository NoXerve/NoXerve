//! A key's public record, its secret shares, and a trusted dealer that
//! makes or splits a key.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use curve25519_dalek::edwards::EdwardsPoint;
use curve25519_dalek::scalar::Scalar;
use curve25519_dalek::traits::{Identity, VartimeMultiscalarMul};
use frost::keys::{KeyPackage, PublicKeyPackage, SigningShare, VerifyingShare};
use frost::{Identifier, VerifyingKey};
use frost_ed25519 as frost;
use rand_core::{CryptoRng, RngCore};
use sha2::{Digest, Sha512};
use zeroize::Zeroizing;

use super::{
    Holder, RECORD_MAGIC, Result, SHARE_MAGIC, Threshold, ThresholdError, array32, frost_error,
    hex, identifier, interpolate, lagrange, point, secret_scalar, u16_at,
};
use crate::SigningKey;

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
    pub(super) threshold: Threshold,
    pub(super) key: [u8; 32],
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

    pub(super) fn public_key_package(&self) -> PublicKeyPackage {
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
    pub(super) holder: Holder,
    pub(super) threshold: Threshold,
    pub(super) key: [u8; 32],
    pub(super) secret: Zeroizing<[u8; 32]>,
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

    pub(super) fn key_package(&self) -> KeyPackage {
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
/// holder alone. [`dkg_start`](super::dkg_start) makes a key that no one ever sees whole.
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
