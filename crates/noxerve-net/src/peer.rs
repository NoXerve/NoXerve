//! Peer keys and peer IDs.

use std::fmt;
use std::path::Path;
use std::str::FromStr;

use ring::rand::SystemRandom;
use ring::signature::{Ed25519KeyPair, KeyPair};

/// A worker's peer ID: the BLAKE3 hash of its Ed25519 public key (the 32
/// raw key bytes).
///
/// Displayed and parsed as 64 lowercase hexadecimal digits. Peer IDs
/// identify workers, never users.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PeerId(pub [u8; 32]);

impl PeerId {
    /// The peer ID of an Ed25519 public key.
    pub fn from_public_key(public_key: &[u8; 32]) -> Self {
        PeerId(*blake3::hash(public_key).as_bytes())
    }

    /// The 32 bytes of the ID.
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl fmt::Display for PeerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

impl fmt::Debug for PeerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PeerId({self})")
    }
}

impl FromStr for PeerId {
    type Err = KeyError;

    fn from_str(s: &str) -> Result<Self, KeyError> {
        let bad = || KeyError::Invalid("a peer ID is 64 lowercase hexadecimal digits");
        if s.len() != 64 || !s.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f')) {
            return Err(bad());
        }
        let mut id = [0u8; 32];
        for (i, byte) in id.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).map_err(|_| bad())?;
        }
        Ok(PeerId(id))
    }
}

/// Errors from creating, loading or saving a peer key.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum KeyError {
    /// Reading or writing the key file failed.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    /// The bytes are not a valid key or ID.
    #[error("invalid peer key: {0}")]
    Invalid(&'static str),
}

/// A worker's peer key: an Ed25519 key pair, generated for its process.
///
/// The public half yields the worker's [`PeerId`]. On disk the key is a
/// PKCS#8 document, PEM-encoded (`-----BEGIN PRIVATE KEY-----`), so standard
/// tools can read it (`openssl pkey -in key.pem -text`).
pub struct PeerKey {
    pkcs8: Vec<u8>,
    pair: Ed25519KeyPair,
}

const PEM_TAG: &str = "PRIVATE KEY";

impl PeerKey {
    /// Generates a fresh key from the operating system's secure random
    /// source.
    pub fn generate() -> Result<Self, KeyError> {
        let doc = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new())
            .map_err(|_| KeyError::Invalid("random source failed"))?;
        Self::from_pkcs8_der(doc.as_ref())
    }

    /// Reads a key from a PKCS#8 document in DER form.
    ///
    /// Accepts PKCS#8 v1 (as written by `openssl genpkey -algorithm
    /// ed25519`) and v2 (with the public key).
    pub fn from_pkcs8_der(der: &[u8]) -> Result<Self, KeyError> {
        let pair = Ed25519KeyPair::from_pkcs8_maybe_unchecked(der)
            .map_err(|_| KeyError::Invalid("not an Ed25519 PKCS#8 key"))?;
        Ok(PeerKey {
            pkcs8: der.to_vec(),
            pair,
        })
    }

    /// The key as a PKCS#8 document in DER form. This is the secret key.
    pub fn to_pkcs8_der(&self) -> &[u8] {
        &self.pkcs8
    }

    /// The key as a PEM-encoded PKCS#8 document. This is the secret key.
    pub fn to_pkcs8_pem(&self) -> String {
        pem::encode(&pem::Pem::new(PEM_TAG, self.pkcs8.clone()))
    }

    /// Loads a key file written by [`PeerKey::save`]. PEM or raw DER.
    pub fn load(path: impl AsRef<Path>) -> Result<Self, KeyError> {
        let bytes = std::fs::read(path)?;
        if bytes.starts_with(b"-----BEGIN") {
            let pem = pem::parse(&bytes).map_err(|_| KeyError::Invalid("bad PEM"))?;
            if pem.tag() != PEM_TAG {
                return Err(KeyError::Invalid("PEM is not a PKCS#8 PRIVATE KEY"));
            }
            Self::from_pkcs8_der(pem.contents())
        } else {
            Self::from_pkcs8_der(&bytes)
        }
    }

    /// Writes the key as a PEM file, replacing any file at `path`.
    ///
    /// On Unix the file's permissions are set to `0600` (owner read and
    /// write only), also when it already existed. On other systems the file
    /// inherits the permissions of its directory, which should be private to
    /// the worker's account.
    pub fn save(&self, path: impl AsRef<Path>) -> Result<(), KeyError> {
        use std::io::Write;
        let path = path.as_ref();
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            options.mode(0o600);
            // Tighten an existing file before writing the secret into it.
            if path.exists() {
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
            }
        }
        let mut file = options.open(path)?;
        file.write_all(self.to_pkcs8_pem().as_bytes())?;
        file.sync_all()?;
        Ok(())
    }

    /// Loads the key at `path`, or generates and saves one if there is no
    /// file there.
    pub fn load_or_generate(path: impl AsRef<Path>) -> Result<Self, KeyError> {
        let path = path.as_ref();
        match Self::load(path) {
            Err(KeyError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {
                let key = Self::generate()?;
                key.save(path)?;
                Ok(key)
            }
            other => other,
        }
    }

    /// The 32-byte Ed25519 public key.
    pub fn public_key(&self) -> [u8; 32] {
        self.pair
            .public_key()
            .as_ref()
            .try_into()
            .expect("an Ed25519 public key is 32 bytes")
    }

    /// The worker's peer ID.
    pub fn peer_id(&self) -> PeerId {
        PeerId::from_public_key(&self.public_key())
    }

    /// Signs `message` (Ed25519).
    pub fn sign(&self, message: &[u8]) -> [u8; 64] {
        self.pair
            .sign(message)
            .as_ref()
            .try_into()
            .expect("an Ed25519 signature is 64 bytes")
    }
}

impl fmt::Debug for PeerKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PeerKey")
            .field("peer_id", &self.peer_id())
            .finish_non_exhaustive()
    }
}

/// Checks an Ed25519 signature by the strict rules of the protocol
/// (section 2.1): `S` below the group order, neither the public key nor `R`
/// a point of small order, and `R` equal to the encoding of `[S]B - [k]A`.
///
/// The small-order checks matter here. For a public key of small order,
/// `R` of small order and `S = 0` pass the plain RFC 8032 check for about
/// one message in four, with no private key at all, so such a key would
/// complete a handshake as a peer that nobody holds.
pub(crate) fn verify(public_key: &[u8; 32], message: &[u8], signature: &[u8]) -> bool {
    let Ok(key) = ed25519_dalek::VerifyingKey::from_bytes(public_key) else {
        return false;
    };
    let Ok(signature) = ed25519_dalek::Signature::from_slice(signature) else {
        return false;
    };
    key.verify_strict(message, &signature).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_id_is_blake3_of_public_key_and_round_trips() {
        let key = PeerKey::generate().unwrap();
        let id = key.peer_id();
        assert_eq!(id.0, *blake3::hash(&key.public_key()).as_bytes());
        let text = id.to_string();
        assert_eq!(text.len(), 64);
        assert_eq!(text.parse::<PeerId>().unwrap(), id);
        assert!(text.to_uppercase().parse::<PeerId>().is_err());
        assert!(text[..62].parse::<PeerId>().is_err());
    }

    #[test]
    fn save_and_load() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("peer.key");
        let key = PeerKey::load_or_generate(&path).unwrap();
        let again = PeerKey::load_or_generate(&path).unwrap();
        assert_eq!(key.peer_id(), again.peer_id());
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("-----BEGIN PRIVATE KEY-----"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        // Raw DER loads too.
        let der = dir.path().join("peer.der");
        std::fs::write(&der, key.to_pkcs8_der()).unwrap();
        assert_eq!(PeerKey::load(&der).unwrap().peer_id(), key.peer_id());
    }

    #[test]
    fn signatures_verify() {
        let key = PeerKey::generate().unwrap();
        let sig = key.sign(b"hello");
        assert!(verify(&key.public_key(), b"hello", &sig));
        assert!(!verify(&key.public_key(), b"hellO", &sig));
    }

    /// A public key of small order (here the point of order 4 encoded as 32
    /// zero bytes) with the signature `R` = that point, `S = 0`: the plain
    /// RFC 8032 check that ring makes accepts it for about one message in
    /// four, and the strict check never does.
    #[test]
    fn small_order_keys_are_refused() {
        use ring::signature::{ED25519, UnparsedPublicKey};
        let (weak, signature) = ([0u8; 32], [0u8; 64]);
        let plain = |m: &[u8]| {
            UnparsedPublicKey::new(&ED25519, &weak)
                .verify(m, &signature)
                .is_ok()
        };
        let messages: Vec<[u8; 1]> = (0..=255u8).map(|i| [i]).collect();
        let forged = messages.iter().filter(|m| plain(&m[..])).count();
        assert!(forged > 0, "no message forged under the plain check");
        assert!(messages.iter().all(|m| !verify(&weak, m, &signature)));
    }
}
