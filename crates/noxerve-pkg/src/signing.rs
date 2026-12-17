//! Package signatures, the package trust set and revocation lists
//! (`docs/protocol.md`, sections 8.7 to 8.10).
//!
//! A publisher signs a package's digest with an Ed25519 key. The signature
//! is a detached file next to the package (`<id>-<version>.nox.sig`), so
//! signing never changes the package or its digest. A host trusts a
//! package when a publisher of its [`PackageTrust`] signed it, and neither
//! the package nor the publisher is revoked by the newest
//! [`Revocations`] list it has accepted. Lists are ordered by an epoch, a
//! counter, never by dates: nothing here depends on a clock.
//!
//! ```
//! use noxerve_pkg::signing::*;
//!
//! let publisher = SigningKey::from_seed(&[1; 32]);
//! let revoker = SigningKey::from_seed(&[2; 32]);
//! let trust = PackageTrust::new([publisher.public_key()], [revoker.public_key()]);
//!
//! let digest = [7; 32]; // a package's digest
//! let signature = Signature::sign(&publisher, &digest).to_bytes();
//! assert_eq!(trust.check(None, &digest, Some(&signature)), Ok(publisher.public_key()));
//!
//! // The revocation key revokes the package; the host accepts the list.
//! let list = Revocations::new(1).digests([digest]).sign(&revoker);
//! let Accepted::Newer(list) = trust.accept(None, &list.to_bytes())? else { panic!() };
//! assert_eq!(
//!     trust.check(Some(&list.list), &digest, Some(&signature)),
//!     Err(Refusal::PackageRevoked)
//! );
//! # Ok::<(), Refusal>(())
//! ```

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

pub use noxerve_credential::SigningKey;
pub use noxerve_credential::threshold::{KeyRecord, Threshold, TrustRoot};
use noxerve_credential::verify_signature;

/// What a signature file starts with.
pub const SIGNATURE_MAGIC: &[u8; 4] = b"NXS1";
/// What a revocation list starts with.
pub const REVOCATIONS_MAGIC: &[u8; 4] = b"NXV1";
/// The label a package signature signs before the digest.
pub const SIGNATURE_LABEL: &[u8] = b"noxerve package v1: signature";
/// The label a revocation list's signature signs before the list.
pub const REVOCATIONS_LABEL: &[u8] = b"noxerve package v1: revocations";
/// The size of a signature file.
pub const SIGNATURE_SIZE: usize = 4 + 32 + 32 + 64;
/// The largest revocation list a reader accepts, in bytes.
pub const MAX_REVOCATIONS_SIZE: usize = 4 << 20;
/// What a signature file's name adds to its package's name.
pub const SIGNATURE_EXTENSION: &str = ".sig";

/// A 32-byte Ed25519 public key.
pub type PublicKey = [u8; 32];
/// A package digest: the BLAKE3 hash of its tar stream.
pub type Digest = [u8; 32];

/// Why a host refuses a package or a revocation list, in the order the
/// checks run.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum Refusal {
    /// The package has no signature, and the host requires one.
    #[error("the package is not signed")]
    Unsigned,
    /// The signature file or the list is not in the format.
    #[error("malformed {0}")]
    Malformed(&'static str),
    /// The signature is for another package.
    #[error("the signature is for package blake3:{}, not this one", hex(.0))]
    WrongPackage(Digest),
    /// The signer is not a publisher of the trust set.
    #[error("publisher {} is not trusted", hex(.0))]
    UnknownPublisher(PublicKey),
    /// The signature does not verify.
    #[error("bad signature")]
    BadSignature,
    /// The newest revocation list revokes the publisher's key.
    #[error("publisher {} is revoked", hex(.0))]
    PublisherRevoked(PublicKey),
    /// The newest revocation list revokes the package.
    #[error("the package is revoked")]
    PackageRevoked,
    /// The list's signer is not a revocation key of the trust set.
    #[error("revocation key {} is not trusted", hex(.0))]
    UnknownRevoker(PublicKey),
    /// The newest revocation list revokes the new list's signer.
    #[error("revocation key {} is revoked", hex(.0))]
    RevokerRevoked(PublicKey),
    /// The list is older than the newest one the host has accepted.
    #[error("revocation list epoch {got} is older than epoch {have}")]
    Stale {
        /// The epoch of the host's newest list.
        have: u64,
        /// The epoch of the list refused.
        got: u64,
    },
    /// Another list with the same epoch was accepted already.
    #[error("another revocation list has epoch {0}")]
    Conflict(u64),
}

impl Refusal {
    /// The refusal's name in the specification and its vectors, such as
    /// `package-revoked`.
    pub fn name(&self) -> &'static str {
        match self {
            Refusal::Unsigned => "unsigned",
            Refusal::Malformed(_) => "malformed",
            Refusal::WrongPackage(_) => "wrong-package",
            Refusal::UnknownPublisher(_) => "unknown-publisher",
            Refusal::BadSignature => "bad-signature",
            Refusal::PublisherRevoked(_) => "publisher-revoked",
            Refusal::PackageRevoked => "package-revoked",
            Refusal::UnknownRevoker(_) => "unknown-revoker",
            Refusal::RevokerRevoked(_) => "revoker-revoked",
            Refusal::Stale { .. } => "stale",
            Refusal::Conflict(_) => "conflict",
        }
    }
}

/// A package signature: who signed which package. Its file is
/// [`SIGNATURE_SIZE`] bytes:
///
/// ```text
/// "NXS1"      4 bytes
/// publisher  32 bytes, the Ed25519 public key
/// digest     32 bytes, the package digest
/// signature  64 bytes, Ed25519 over SIGNATURE_LABEL || digest
/// ```
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Signature {
    /// The publisher's public key.
    pub publisher: PublicKey,
    /// The digest of the package signed.
    pub digest: Digest,
    /// The Ed25519 signature.
    pub signature: [u8; 64],
}

impl Signature {
    /// `key`'s signature of the package with this digest.
    pub fn sign(key: &SigningKey, digest: &Digest) -> Self {
        Signature {
            publisher: key.public_key(),
            digest: *digest,
            signature: key.sign(&Self::message(digest)),
        }
    }

    /// The signature `signature` that `publisher` made of the package with
    /// this digest elsewhere, for example by its key holders together
    /// ([`noxerve_credential::threshold`]). Refuses one that does not
    /// verify.
    pub fn from_parts(
        publisher: PublicKey,
        digest: &Digest,
        signature: [u8; 64],
    ) -> Result<Self, Refusal> {
        let s = Signature {
            publisher,
            digest: *digest,
            signature,
        };
        if !s.verifies() {
            return Err(Refusal::BadSignature);
        }
        Ok(s)
    }

    /// The bytes a package signature signs: [`SIGNATURE_LABEL`], then the
    /// digest.
    pub fn message(digest: &Digest) -> Vec<u8> {
        [SIGNATURE_LABEL, digest].concat()
    }

    /// The signature file's bytes.
    pub fn to_bytes(&self) -> [u8; SIGNATURE_SIZE] {
        let mut out = [0; SIGNATURE_SIZE];
        out[..4].copy_from_slice(SIGNATURE_MAGIC);
        out[4..36].copy_from_slice(&self.publisher);
        out[36..68].copy_from_slice(&self.digest);
        out[68..].copy_from_slice(&self.signature);
        out
    }

    /// Reads a signature file. Checks the format, not the signature.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, Refusal> {
        if bytes.len() != SIGNATURE_SIZE || &bytes[..4] != SIGNATURE_MAGIC {
            return Err(Refusal::Malformed("signature"));
        }
        Ok(Signature {
            publisher: bytes[4..36].try_into().expect("32 bytes"),
            digest: bytes[36..68].try_into().expect("32 bytes"),
            signature: bytes[68..].try_into().expect("64 bytes"),
        })
    }

    /// Whether the signature verifies for its publisher and digest.
    pub fn verifies(&self) -> bool {
        verify_signature(
            &self.publisher,
            &Self::message(&self.digest),
            &self.signature,
        )
    }

    /// Reads `bytes` as the signature of the package `digest`, and checks
    /// that it verifies, with no trust set: who signed it, or why it is
    /// refused (`malformed`, `wrong-package` or `bad-signature`).
    pub fn check(bytes: &[u8], digest: &Digest) -> Result<PublicKey, Refusal> {
        let signature = Signature::from_bytes(bytes)?;
        if signature.digest != *digest {
            return Err(Refusal::WrongPackage(signature.digest));
        }
        if !signature.verifies() {
            return Err(Refusal::BadSignature);
        }
        Ok(signature.publisher)
    }
}

impl fmt::Debug for Signature {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Signature")
            .field("publisher", &hex(&self.publisher))
            .field("digest", &hex(&self.digest))
            .finish_non_exhaustive()
    }
}

/// A revocation list's contents: the package digests and the keys it
/// revokes, at an epoch. A newer list replaces an older one whole, so each
/// list names everything revoked at its epoch.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Revocations {
    /// The list's place in the order of lists: a host accepts only a list
    /// with a larger epoch than its newest.
    pub epoch: u64,
    /// Revoked keys: publisher keys, whose packages are refused, and
    /// revocation keys, whose later lists are refused.
    pub keys: BTreeSet<PublicKey>,
    /// Revoked package digests.
    pub digests: BTreeSet<Digest>,
}

impl Revocations {
    /// An empty list at `epoch`.
    pub fn new(epoch: u64) -> Self {
        Revocations {
            epoch,
            ..Self::default()
        }
    }

    /// Also revokes these keys.
    pub fn keys(mut self, keys: impl IntoIterator<Item = PublicKey>) -> Self {
        self.keys.extend(keys);
        self
    }

    /// Also revokes these packages.
    pub fn digests(mut self, digests: impl IntoIterator<Item = Digest>) -> Self {
        self.digests.extend(digests);
        self
    }

    /// The bytes that the revocation key `signer` signs for this list:
    /// [`REVOCATIONS_LABEL`], then every byte of the list before the
    /// signature.
    pub fn message(&self, signer: &PublicKey) -> Vec<u8> {
        [REVOCATIONS_LABEL, &self.body(signer)].concat()
    }

    /// The list as `signer` will sign it, without the signature: what a
    /// revocation key that signs elsewhere, such as a threshold key, is
    /// given to sign ([`Revocations::from_unsigned`] reads it).
    pub fn unsigned(&self, signer: &PublicKey) -> Vec<u8> {
        self.body(signer)
    }

    /// Reads a list without its signature, as [`Revocations::unsigned`]
    /// wrote it: the list and the key that is to sign it.
    pub fn from_unsigned(bytes: &[u8]) -> Result<(Self, PublicKey), Refusal> {
        let mut whole = bytes.to_vec();
        whole.extend_from_slice(&[0; 64]);
        let read = SignedRevocations::from_bytes(&whole)?;
        Ok((read.list, read.signer))
    }

    /// The list with the signature `signature` that `signer` made of
    /// [`Revocations::message`] elsewhere. Refuses one that does not
    /// verify.
    pub fn with_signature(
        self,
        signer: PublicKey,
        signature: [u8; 64],
    ) -> Result<SignedRevocations, Refusal> {
        let mut bytes = self.body(&signer);
        bytes.extend_from_slice(&signature);
        if bytes.len() > MAX_REVOCATIONS_SIZE {
            return Err(Refusal::Malformed("revocation list"));
        }
        let list = SignedRevocations {
            list: self,
            signer,
            signature,
            bytes,
        };
        if !list.verifies() {
            return Err(Refusal::BadSignature);
        }
        Ok(list)
    }

    /// The list signed by `key`.
    pub fn sign(self, key: &SigningKey) -> SignedRevocations {
        let mut bytes = self.body(&key.public_key());
        let signature = key.sign(&[REVOCATIONS_LABEL, &bytes].concat());
        bytes.extend_from_slice(&signature);
        SignedRevocations {
            list: self,
            signer: key.public_key(),
            signature,
            bytes,
        }
    }

    /// The bytes before the signature.
    fn body(&self, signer: &PublicKey) -> Vec<u8> {
        let mut out = Vec::with_capacity(52 + 32 * (self.keys.len() + self.digests.len()) + 64);
        out.extend_from_slice(REVOCATIONS_MAGIC);
        out.extend_from_slice(&self.epoch.to_be_bytes());
        out.extend_from_slice(signer);
        for set in [&self.keys, &self.digests] {
            out.extend_from_slice(&(set.len() as u32).to_be_bytes());
            set.iter().for_each(|k| out.extend_from_slice(k));
        }
        out
    }
}

/// A signed revocation list, as it travels and as a host stores it:
///
/// ```text
/// "NXV1"      4 bytes
/// epoch       8 bytes, unsigned, big-endian
/// signer     32 bytes, the revocation key's public key
/// key count   4 bytes, unsigned, big-endian
/// keys       32 bytes each, in ascending order, no duplicates
/// digest count 4 bytes, unsigned, big-endian
/// digests    32 bytes each, in ascending order, no duplicates
/// signature  64 bytes, Ed25519 over REVOCATIONS_LABEL || every byte before it
/// ```
#[derive(Clone, PartialEq, Eq)]
pub struct SignedRevocations {
    /// What it revokes.
    pub list: Revocations,
    /// The public key of the revocation key that signed it.
    pub signer: PublicKey,
    /// The Ed25519 signature.
    pub signature: [u8; 64],
    bytes: Vec<u8>,
}

impl SignedRevocations {
    /// Reads a list. Checks the format, not the signature.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, Refusal> {
        const MALFORMED: Refusal = Refusal::Malformed("revocation list");
        if bytes.len() > MAX_REVOCATIONS_SIZE || bytes.len() < 4 + 8 + 32 + 4 + 4 + 64 {
            return Err(MALFORMED);
        }
        if &bytes[..4] != REVOCATIONS_MAGIC {
            return Err(MALFORMED);
        }
        let epoch = u64::from_be_bytes(bytes[4..12].try_into().expect("8 bytes"));
        let signer: PublicKey = bytes[12..44].try_into().expect("32 bytes");
        let mut at = 44;
        let mut sets = [BTreeSet::new(), BTreeSet::new()];
        for set in &mut sets {
            let count = bytes
                .get(at..at + 4)
                .map(|b| u32::from_be_bytes(b.try_into().expect("4 bytes")) as usize)
                .ok_or(MALFORMED)?;
            at += 4;
            let end = count
                .checked_mul(32)
                .and_then(|n| n.checked_add(at))
                .filter(|&end| end <= bytes.len())
                .ok_or(MALFORMED)?;
            let mut last: Option<[u8; 32]> = None;
            for &item in bytes[at..end].as_chunks::<32>().0 {
                if last.is_some_and(|last| last >= item) {
                    return Err(MALFORMED);
                }
                last = Some(item);
                set.insert(item);
            }
            at = end;
        }
        if bytes.len() != at + 64 {
            return Err(MALFORMED);
        }
        let [keys, digests] = sets;
        Ok(SignedRevocations {
            list: Revocations {
                epoch,
                keys,
                digests,
            },
            signer,
            signature: bytes[at..].try_into().expect("64 bytes"),
            bytes: bytes.to_vec(),
        })
    }

    /// The list's bytes.
    pub fn to_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Whether the signature verifies for the signer.
    pub fn verifies(&self) -> bool {
        let body = &self.bytes[..self.bytes.len() - 64];
        verify_signature(
            &self.signer,
            &[REVOCATIONS_LABEL, body].concat(),
            &self.signature,
        )
    }
}

impl fmt::Debug for SignedRevocations {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SignedRevocations")
            .field("epoch", &self.list.epoch)
            .field("signer", &hex(&self.signer))
            .field("keys", &self.list.keys.len())
            .field("digests", &self.list.digests.len())
            .finish_non_exhaustive()
    }
}

/// What [`PackageTrust::accept`] did with a list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Accepted {
    /// The list is newer than the host's: it replaces the host's list.
    Newer(SignedRevocations),
    /// The list is the host's own newest list again: nothing changes.
    Same,
}

/// The package part of a root cluster's trust set: the keys whose package
/// signatures a host accepts, and the keys whose revocation lists it
/// accepts. It sits next to the credential issuers (`noxerve-credential`),
/// and its roles are separate from theirs and from each other: a key is
/// trusted only in the roles it is listed in.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PackageTrust {
    /// Publisher keys: a package signed by one of them is trusted.
    pub publishers: BTreeSet<PublicKey>,
    /// Revocation keys: a revocation list signed by one of them is
    /// accepted.
    pub revokers: BTreeSet<PublicKey>,
    /// The declared threshold of each publisher or revocation key that is
    /// a threshold key, from its key record: how many of its holders sign.
    /// A key without an entry is a single key. The checks are the same
    /// either way: a threshold key's signature is an Ed25519 signature by
    /// the key. The entry states the fault bound of that trust root.
    pub thresholds: BTreeMap<PublicKey, Threshold>,
}

impl PackageTrust {
    /// A trust set of these publisher and revocation keys.
    pub fn new(
        publishers: impl IntoIterator<Item = PublicKey>,
        revokers: impl IntoIterator<Item = PublicKey>,
    ) -> Self {
        PackageTrust {
            publishers: publishers.into_iter().collect(),
            revokers: revokers.into_iter().collect(),
            thresholds: BTreeMap::new(),
        }
    }

    /// A trust set of these publisher and revocation keys, each a single
    /// key or a threshold key.
    pub fn from_roots(
        publishers: impl IntoIterator<Item = TrustRoot>,
        revokers: impl IntoIterator<Item = TrustRoot>,
    ) -> Self {
        let mut trust = PackageTrust::default();
        for (role, roots) in [
            (
                &mut trust.publishers,
                publishers.into_iter().collect::<Vec<_>>(),
            ),
            (&mut trust.revokers, revokers.into_iter().collect()),
        ] {
            for root in roots {
                role.insert(root.key);
                if root.threshold != Threshold::SINGLE {
                    trust.thresholds.insert(root.key, root.threshold);
                }
            }
        }
        trust
    }

    /// How many holders of `key` sign: its declared threshold, or 1 of 1
    /// for a single key.
    pub fn threshold_of(&self, key: &PublicKey) -> Threshold {
        self.thresholds
            .get(key)
            .copied()
            .unwrap_or(Threshold::SINGLE)
    }

    /// Checks the signature `signature` (a signature file's bytes) of the
    /// package `digest`, against this trust set and the host's newest
    /// revocation list. Returns the publisher who signed it.
    pub fn check(
        &self,
        revocations: Option<&Revocations>,
        digest: &Digest,
        signature: Option<&[u8]>,
    ) -> Result<PublicKey, Refusal> {
        let signature = Signature::from_bytes(signature.ok_or(Refusal::Unsigned)?)?;
        if signature.digest != *digest {
            return Err(Refusal::WrongPackage(signature.digest));
        }
        if !self.publishers.contains(&signature.publisher) {
            return Err(Refusal::UnknownPublisher(signature.publisher));
        }
        if !signature.verifies() {
            return Err(Refusal::BadSignature);
        }
        if let Some(list) = revocations {
            if list.keys.contains(&signature.publisher) {
                return Err(Refusal::PublisherRevoked(signature.publisher));
            }
            if list.digests.contains(digest) {
                return Err(Refusal::PackageRevoked);
            }
        }
        Ok(signature.publisher)
    }

    /// Checks a revocation list `bytes` that a host received, given its
    /// newest list `current`.
    pub fn accept(
        &self,
        current: Option<&SignedRevocations>,
        bytes: &[u8],
    ) -> Result<Accepted, Refusal> {
        let new = SignedRevocations::from_bytes(bytes)?;
        if !self.revokers.contains(&new.signer) {
            return Err(Refusal::UnknownRevoker(new.signer));
        }
        if !new.verifies() {
            return Err(Refusal::BadSignature);
        }
        let Some(current) = current else {
            return if new.list.epoch == 0 {
                Err(Refusal::Stale { have: 0, got: 0 })
            } else {
                Ok(Accepted::Newer(new))
            };
        };
        if new.bytes == current.bytes {
            return Ok(Accepted::Same);
        }
        if current.list.keys.contains(&new.signer) {
            return Err(Refusal::RevokerRevoked(new.signer));
        }
        match new.list.epoch.cmp(&current.list.epoch) {
            std::cmp::Ordering::Greater => Ok(Accepted::Newer(new)),
            std::cmp::Ordering::Equal => Err(Refusal::Conflict(new.list.epoch)),
            std::cmp::Ordering::Less => Err(Refusal::Stale {
                have: current.list.epoch,
                got: new.list.epoch,
            }),
        }
    }

    /// Of the lists a host stored, the newest that it still accepts: the
    /// list with the largest epoch among those whose signer is a revocation
    /// key of this trust set and whose signature verifies.
    pub fn newest<'a>(
        &self,
        lists: impl IntoIterator<Item = &'a SignedRevocations>,
    ) -> Option<&'a SignedRevocations> {
        lists
            .into_iter()
            .filter(|l| self.revokers.contains(&l.signer) && l.verifies())
            .max_by_key(|l| l.list.epoch)
    }
}

/// What a package-role key is asked to sign, read from the message: a
/// package's signature or a revocation list. A key holder's tool reads it
/// to show what it signs, and signs nothing else for these roles.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Signable {
    /// The signature of the package with this digest.
    Package(Digest),
    /// A revocation list, to be signed by `signer`.
    Revocations {
        /// The key that signs it.
        signer: PublicKey,
        /// The list.
        list: Revocations,
    },
}

impl Signable {
    /// What `message` is, if it is the message of a package signature or of
    /// a revocation list.
    pub fn from_message(message: &[u8]) -> Option<Self> {
        if let Some(digest) = message.strip_prefix(SIGNATURE_LABEL) {
            return digest.try_into().ok().map(Signable::Package);
        }
        let body = message.strip_prefix(REVOCATIONS_LABEL)?;
        let (list, signer) = Revocations::from_unsigned(body).ok()?;
        Some(Signable::Revocations { signer, list })
    }
}

/// Lowercase hex.
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Reads 64 hex digits, with or without a `blake3:` prefix, as a digest
/// or a public key.
pub fn from_hex(text: &str) -> Option<[u8; 32]> {
    let text = text.trim();
    let text = text.strip_prefix("blake3:").unwrap_or(text);
    if text.len() != 64 || !text.is_ascii() {
        return None;
    }
    let mut out = [0; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys() -> (SigningKey, SigningKey, SigningKey) {
        (
            SigningKey::from_seed(&[1; 32]),
            SigningKey::from_seed(&[2; 32]),
            SigningKey::from_seed(&[3; 32]),
        )
    }

    #[test]
    fn a_signature_round_trips_and_verifies() {
        let (publisher, _, other) = keys();
        let s = Signature::sign(&publisher, &[9; 32]);
        let bytes = s.to_bytes();
        assert_eq!(Signature::from_bytes(&bytes), Ok(s));
        assert!(s.verifies());
        assert_eq!(
            Signature::check(&bytes, &[9; 32]),
            Ok(publisher.public_key())
        );
        assert_eq!(
            Signature::check(&bytes, &[8; 32]),
            Err(Refusal::WrongPackage([9; 32]))
        );
        // Another key's name on the signature.
        let forged = Signature {
            publisher: other.public_key(),
            ..s
        };
        assert!(!forged.verifies());
        assert_eq!(
            Signature::from_bytes(&bytes[..131]),
            Err(Refusal::Malformed("signature"))
        );
    }

    #[test]
    fn the_check_refuses_in_order() {
        let (publisher, revoker, other) = keys();
        let trust = PackageTrust::new([publisher.public_key()], [revoker.public_key()]);
        let digest = [5; 32];
        let good = Signature::sign(&publisher, &digest).to_bytes();
        let pk = publisher.public_key();
        assert_eq!(trust.check(None, &digest, Some(&good)), Ok(pk));
        assert_eq!(trust.check(None, &digest, None), Err(Refusal::Unsigned));
        let untrusted = Signature::sign(&other, &digest).to_bytes();
        assert_eq!(
            trust.check(None, &digest, Some(&untrusted)),
            Err(Refusal::UnknownPublisher(other.public_key()))
        );
        let mut bad = good;
        bad[100] ^= 1;
        assert_eq!(
            trust.check(None, &digest, Some(&bad)),
            Err(Refusal::BadSignature)
        );
        let revoked_key = Revocations::new(1).keys([pk]);
        assert_eq!(
            trust.check(Some(&revoked_key), &digest, Some(&good)),
            Err(Refusal::PublisherRevoked(pk))
        );
        let revoked_package = Revocations::new(1).digests([digest]);
        assert_eq!(
            trust.check(Some(&revoked_package), &digest, Some(&good)),
            Err(Refusal::PackageRevoked)
        );
        // An empty trust set trusts nothing.
        assert_eq!(
            PackageTrust::default().check(None, &digest, Some(&good)),
            Err(Refusal::UnknownPublisher(pk))
        );
    }

    #[test]
    fn lists_round_trip_and_go_forward_only() {
        let (publisher, revoker, other) = keys();
        let trust = PackageTrust::new([publisher.public_key()], [revoker.public_key()]);
        let one = Revocations::new(1)
            .digests([[3; 32], [1; 32]])
            .keys([other.public_key()])
            .sign(&revoker);
        let read = SignedRevocations::from_bytes(one.to_bytes()).unwrap();
        assert_eq!(read, one);
        assert!(read.verifies());

        assert_eq!(
            trust.accept(None, one.to_bytes()),
            Ok(Accepted::Newer(one.clone()))
        );
        assert_eq!(trust.accept(Some(&one), one.to_bytes()), Ok(Accepted::Same));
        let two = Revocations::new(2).sign(&revoker);
        assert_eq!(
            trust.accept(Some(&one), two.to_bytes()),
            Ok(Accepted::Newer(two.clone()))
        );
        assert_eq!(
            trust.accept(Some(&two), one.to_bytes()),
            Err(Refusal::Stale { have: 2, got: 1 })
        );
        let rival = Revocations::new(2).digests([[4; 32]]).sign(&revoker);
        assert_eq!(
            trust.accept(Some(&two), rival.to_bytes()),
            Err(Refusal::Conflict(2))
        );
        assert_eq!(
            trust.accept(None, Revocations::new(0).sign(&revoker).to_bytes()),
            Err(Refusal::Stale { have: 0, got: 0 })
        );
        // Only revocation keys sign lists, publishers included.
        assert_eq!(
            trust.accept(None, Revocations::new(3).sign(&publisher).to_bytes()),
            Err(Refusal::UnknownRevoker(publisher.public_key()))
        );
        // A list that revokes its own signer ends that key's lists.
        let last = Revocations::new(3)
            .keys([revoker.public_key()])
            .sign(&revoker);
        assert!(matches!(
            trust.accept(Some(&two), last.to_bytes()),
            Ok(Accepted::Newer(_))
        ));
        assert_eq!(
            trust.accept(Some(&last), Revocations::new(4).sign(&revoker).to_bytes()),
            Err(Refusal::RevokerRevoked(revoker.public_key()))
        );
        assert_eq!(
            trust.accept(Some(&last), last.to_bytes()),
            Ok(Accepted::Same)
        );
        assert_eq!(trust.newest([&one, &last, &two]), Some(&last));
        assert_eq!(PackageTrust::default().newest([&one]), None);
    }

    #[test]
    fn malformed_lists_are_refused() {
        let (_, revoker, _) = keys();
        let list = Revocations::new(1)
            .digests([[1; 32], [2; 32]])
            .sign(&revoker);
        let bytes = list.to_bytes().to_vec();
        let malformed = Err(Refusal::Malformed("revocation list"));
        assert_eq!(
            SignedRevocations::from_bytes(&bytes[..bytes.len() - 1]),
            malformed
        );
        let mut extra = bytes.clone();
        extra.push(0);
        assert_eq!(SignedRevocations::from_bytes(&extra), malformed);
        // Digests out of order.
        let mut swapped = bytes.clone();
        let at = 4 + 8 + 32 + 4 + 4;
        swapped[at..at + 32].copy_from_slice(&[2; 32]);
        swapped[at + 32..at + 64].copy_from_slice(&[1; 32]);
        assert_eq!(SignedRevocations::from_bytes(&swapped), malformed);
        let mut magic = bytes;
        magic[3] = b'2';
        assert_eq!(SignedRevocations::from_bytes(&magic), malformed);
        // A count that claims more than the list holds.
        let mut count = list.to_bytes().to_vec();
        count[44..48].copy_from_slice(&u32::MAX.to_be_bytes());
        assert_eq!(SignedRevocations::from_bytes(&count), malformed);
    }

    #[test]
    fn hex_reads_digests_and_keys() {
        let text = hex(&[0xab; 32]);
        assert_eq!(from_hex(&text), Some([0xab; 32]));
        assert_eq!(from_hex(&format!("blake3:{text}")), Some([0xab; 32]));
        assert_eq!(from_hex(&text[1..]), None);
        assert_eq!(from_hex(&"é".repeat(32)), None);
    }
}
