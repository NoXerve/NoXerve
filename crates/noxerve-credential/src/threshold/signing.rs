//! Signing: nonces and commitments, the request the holders sign, their
//! shares, and the signature made from them.

use std::collections::BTreeMap;
use std::fmt;

use frost::SigningPackage;
use frost::keys::SigningShare;
use frost::round1::{NonceCommitment, SigningCommitments, SigningNonces};
use frost_ed25519 as frost;
use rand_core::{CryptoRng, RngCore};
use zeroize::Zeroizing;

use super::keys::{KeyRecord, KeyShare};
use super::{
    COMMITMENT_MAGIC, Holder, MAX_MESSAGE, NONCES_MAGIC, REQUEST_MAGIC, Result,
    SIGNATURE_SHARE_MAGIC, ThresholdError, array32, hex, holder_of, identifier, point, u16_at,
};
use crate::verify_signature;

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
    pub(super) holder: Holder,
    pub(super) key: [u8; 32],
    pub(super) share: [u8; 32],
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
