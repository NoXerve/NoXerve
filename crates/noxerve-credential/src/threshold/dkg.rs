//! Distributed key generation: the holders make a key together, and no one
//! ever has the whole of it.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use frost::Identifier;
use frost::keys::SigningShare;
use frost_ed25519 as frost;
use rand_core::{CryptoRng, RngCore};
use zeroize::Zeroizing;

use super::keys::{KeyRecord, KeyShare};
use super::{
    DKG_ROUND1_MAGIC, DKG_ROUND2_MAGIC, DKG_SECRET1_MAGIC, DKG_SECRET2_MAGIC, Holder, Result,
    Threshold, ThresholdError, array32, frost_error, holder_of, identifier, point, secret_scalar,
    u16_at,
};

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
