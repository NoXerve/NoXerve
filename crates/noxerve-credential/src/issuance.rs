//! Issuing a credential whose issuer key signs elsewhere, such as a
//! threshold key whose holders sign in rounds ([`crate::threshold`]).
//!
//! [`Credential::prepare`] builds the credential with every byte but the
//! issuer's signature, and gives the message that signature covers: the
//! authority block's signature payload, as Biscuit defines it.
//! [`UnsignedCredential::complete`] puts the signature in, and checks it.
//! The credential is then the same, byte for byte, as one an issuer key
//! signed directly, and every checker checks it the same way.

use std::cell::RefCell;

use biscuit_auth::builder::Algorithm;
use biscuit_auth::format::schema;
use biscuit_auth::{PrivateKey, PublicKey, UnverifiedBiscuit};
use prost::Message;

use crate::check::MAX_CREDENTIAL_SIZE;
use crate::{Claims, Credential, Error, key_id};

/// What an unsigned credential file starts with.
pub const UNSIGNED_MAGIC: &[u8; 4] = b"NXI1";

/// What a version 1 authority signature payload starts with.
const V1_PREFIX: &[u8] = b"\0BLOCK\0\0VERSION\0";

/// A credential with every byte but its issuer's signature, and the message
/// that signature covers. Its file:
///
/// ```text
/// "NXI1"     4 bytes
/// issuer    32 bytes, the issuer key's public key
/// token      the credential, with 64 zero bytes for the authority
///            block's signature
/// ```
///
/// It holds the credential's next secret key, so it is as secret as the
/// credential it becomes. The message alone, which the issuer's key holders
/// see, holds no secret.
#[derive(Clone, PartialEq, Eq)]
pub struct UnsignedCredential {
    issuer: [u8; 32],
    token: Vec<u8>,
    message: Vec<u8>,
}

/// A Biscuit signer that signs nothing: it keeps what it was asked to sign
/// and leaves zeros in place of the signature.
struct Placeholder {
    public: PublicKey,
    message: RefCell<Option<Vec<u8>>>,
}

impl biscuit_auth::Sign for Placeholder {
    type PublicKey = PublicKey;

    fn sign(&self, data: &[u8]) -> Result<biscuit_auth::Signature, biscuit_auth::error::Format> {
        *self.message.borrow_mut() = Some(data.to_vec());
        biscuit_auth::Signature::from_bytes(&[0; 64])
    }

    fn public(&self) -> PublicKey {
        self.public
    }

    fn algorithm(&self) -> Algorithm {
        Algorithm::Ed25519
    }
}

impl Credential {
    /// A credential for `claims`, to be signed by the issuer key `issuer`
    /// (its 32-byte public key) wherever that key signs.
    pub fn prepare(issuer: &[u8; 32], claims: &Claims) -> Result<UnsignedCredential, Error> {
        Self::prepare_with(
            issuer,
            claims,
            &PrivateKey::new_with_algorithm(Algorithm::Ed25519),
        )
    }

    /// [`Credential::prepare`] with a given next key, for reproducible test
    /// vectors only.
    pub fn prepare_with_next_key(
        issuer: &[u8; 32],
        claims: &Claims,
        next_key: &[u8; 32],
    ) -> Result<UnsignedCredential, Error> {
        let next = PrivateKey::from_bytes(next_key, Algorithm::Ed25519).expect("32 bytes");
        Self::prepare_with(issuer, claims, &next)
    }

    fn prepare_with(
        issuer: &[u8; 32],
        claims: &Claims,
        next: &PrivateKey,
    ) -> Result<UnsignedCredential, Error> {
        let public = PublicKey::from_bytes(issuer, Algorithm::Ed25519)
            .map_err(|e| Error::Format(e.to_string()))?;
        let signer = Placeholder {
            public,
            message: RefCell::new(None),
        };
        let token = Self::build(&signer, issuer, claims, next)?;
        let unsigned = UnsignedCredential::from_token(*issuer, token)?;
        if signer.message.into_inner().as_deref() != Some(unsigned.message.as_slice()) {
            return Err(Error::Format(
                "the authority block was signed in an unknown form".into(),
            ));
        }
        Ok(unsigned)
    }
}

impl UnsignedCredential {
    /// The message the issuer key signs: the authority block's signature
    /// payload.
    pub fn message(&self) -> &[u8] {
        &self.message
    }

    /// The issuer key's public key.
    pub fn issuer(&self) -> [u8; 32] {
        self.issuer
    }

    /// The Datalog of the authority block, for whoever signs it.
    pub fn source(&self) -> Result<String, Error> {
        UnverifiedBiscuit::from(&self.token)
            .and_then(|t| t.print_block_source(0))
            .map_err(|e| Error::Format(e.to_string()))
    }

    /// The credential, with the issuer's signature of [`Self::message`]. It
    /// refuses a signature that does not verify under the issuer key.
    pub fn complete(&self, signature: &[u8; 64]) -> Result<Credential, Error> {
        let mut token = schema::Biscuit::decode(self.token.as_slice())
            .map_err(|e| Error::Format(e.to_string()))?;
        token.authority.signature = signature.to_vec();
        let bytes = token.encode_to_vec();
        let credential = Credential::from_bytes(&bytes)?;
        let public = PublicKey::from_bytes(&self.issuer, Algorithm::Ed25519)
            .map_err(|e| Error::Format(e.to_string()))?;
        credential
            .token()
            .clone()
            .verify(public)
            .map_err(|e| Error::Format(format!("the issuer's signature does not verify: {e}")))?;
        Ok(credential)
    }

    /// The file's bytes.
    pub fn to_bytes(&self) -> Vec<u8> {
        [UNSIGNED_MAGIC.as_slice(), &self.issuer, &self.token].concat()
    }

    /// Reads an unsigned credential file, and checks its form.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, Error> {
        if bytes.len() < 36 || &bytes[..4] != UNSIGNED_MAGIC {
            return Err(Error::Format("not an unsigned credential".into()));
        }
        let issuer: [u8; 32] = bytes[4..36].try_into().expect("32 bytes");
        Self::from_token(issuer, bytes[36..].to_vec())
    }

    fn from_token(issuer: [u8; 32], token: Vec<u8>) -> Result<Self, Error> {
        let malformed = |what: &str| Error::Format(format!("unsigned credential: {what}"));
        if token.len() > MAX_CREDENTIAL_SIZE {
            return Err(malformed("too large"));
        }
        // The token as the token library writes it, and no other encoding
        // of it, so that the file's bytes are the ones the issuer's key
        // holders are asked to sign for.
        let proto = crate::blocks::canonical(&token)
            .ok_or_else(|| malformed("not a token in the token library's encoding"))?;
        if !proto.blocks.is_empty() {
            return Err(malformed("an unsigned credential has one block"));
        }
        if proto.root_key_id != Some(key_id(&issuer)) {
            return Err(malformed("the root key id does not name the issuer"));
        }
        let authority = &proto.authority;
        // An external signature would make it a third-party block, not an
        // authority block.
        if authority.external_signature.is_some()
            || authority.signature.len() != 64
            || authority.next_key.key.len() != 32
        {
            return Err(malformed("the authority block"));
        }
        if authority.signature != [0; 64] {
            return Err(malformed("the authority block is signed already"));
        }
        let message = payload(authority).ok_or_else(|| malformed("the signature version"))?;
        let unsigned = UnsignedCredential {
            issuer,
            token,
            message,
        };
        unsigned.source()?;
        let plain = crate::blocks::read(&unsigned.token).is_some_and(|b| b[0].unplain().is_none());
        if !plain {
            return Err(malformed("a string with a control character or a quote"));
        }
        Ok(unsigned)
    }

    /// What a message that an issuer key is asked to sign issues: the
    /// Datalog of the authority block it covers, or an error if it is not a
    /// credential's authority signature payload.
    pub fn describe_message(message: &[u8]) -> Result<String, Error> {
        let not = || Error::Format("not a credential's authority block".into());
        let (version, block, algorithm, next_key) = if let Some(rest) =
            message.strip_prefix(V1_PREFIX)
        {
            const TAIL: usize = 11 + 4 + 9 + 32;
            let version = u32::from_le_bytes(rest.get(..4).ok_or_else(not)?.try_into().expect("4"));
            let rest = rest[4..]
                .strip_prefix(b"\0PAYLOAD\0".as_slice())
                .ok_or_else(not)?;
            let (block, tail) = rest.split_at(rest.len().checked_sub(TAIL).ok_or_else(not)?);
            let tail = tail
                .strip_prefix(b"\0ALGORITHM\0".as_slice())
                .ok_or_else(not)?;
            let algorithm = &tail[..4];
            let next = tail[4..]
                .strip_prefix(b"\0NEXTKEY\0".as_slice())
                .ok_or_else(not)?;
            (version, block, algorithm, next)
        } else {
            let (block, tail) = message.split_at(message.len().checked_sub(36).ok_or_else(not)?);
            (0, block, &tail[..4], &tail[4..])
        };
        if algorithm != [0; 4] || version > 1 || block.len() > MAX_CREDENTIAL_SIZE {
            return Err(not());
        }
        // The Datalog printed for a signer writes strings as they are, so a
        // string with a control character or a quote could read as more of
        // the block than it is.
        let strings = crate::blocks::strings_of(block).ok_or_else(not)?;
        if !strings.iter().all(|s| crate::blocks::plain(s)) {
            return Err(not());
        }
        // A token around the block, with no signature and a zero next
        // secret, which is enough to read the block's Datalog.
        let token = schema::Biscuit {
            root_key_id: None,
            authority: schema::SignedBlock {
                block: block.to_vec(),
                next_key: schema::PublicKey {
                    algorithm: 0,
                    key: next_key.to_vec(),
                },
                signature: vec![0; 64],
                external_signature: None,
                version: (version != 0).then_some(version),
            },
            blocks: Vec::new(),
            proof: schema::Proof {
                content: Some(schema::proof::Content::NextSecret(vec![0; 32])),
            },
        }
        .encode_to_vec();
        UnverifiedBiscuit::from(&token)
            .and_then(|t| t.print_block_source(0))
            .map_err(|_| not())
    }
}

impl std::fmt::Debug for UnsignedCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UnsignedCredential")
            .field("key_id", &key_id(&self.issuer))
            .finish_non_exhaustive()
    }
}

/// The bytes the authority block `authority`'s signature covers, or `None`
/// for a key that is not Ed25519 or a signature version this crate does
/// not know.
fn payload(authority: &schema::SignedBlock) -> Option<Vec<u8>> {
    if authority.next_key.algorithm != 0 {
        return None;
    }
    let algorithm = 0i32.to_le_bytes();
    let (block, next) = (
        authority.block.as_slice(),
        authority.next_key.key.as_slice(),
    );
    match authority.version.unwrap_or(0) {
        0 => Some([block, &algorithm, next].concat()),
        1 => Some(
            [
                V1_PREFIX,
                &1u32.to_le_bytes(),
                b"\0PAYLOAD\0",
                block,
                b"\0ALGORITHM\0",
                &algorithm,
                b"\0NEXTKEY\0",
                next,
            ]
            .concat(),
        ),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{IssuerKey, verify_signature};

    #[test]
    fn a_prepared_credential_completes_to_the_directly_issued_one() {
        let issuer = IssuerKey::from_seed(&[1; 32]);
        let claims = Claims::new("alice", 3).groups(["ops"]);
        let next = [9; 32];
        let direct = Credential::issue_with_next_key(&issuer, &claims, &next).unwrap();
        let unsigned =
            Credential::prepare_with_next_key(&issuer.public_key(), &claims, &next).unwrap();
        let read = UnsignedCredential::from_bytes(&unsigned.to_bytes()).unwrap();
        assert_eq!(read, unsigned);
        let signature = issuer.sign(unsigned.message());
        assert!(verify_signature(
            &issuer.public_key(),
            unsigned.message(),
            &signature
        ));
        let done = unsigned.complete(&signature).unwrap();
        assert_eq!(done.to_bytes(), direct.to_bytes());
        // The holders see what they sign.
        let source = UnsignedCredential::describe_message(unsigned.message()).unwrap();
        assert_eq!(source, unsigned.source().unwrap());
        assert!(source.contains("subject(\"alice\")"), "{source}");
        // A wrong signature is refused.
        assert!(unsigned.complete(&[1; 64]).is_err());
        let other = IssuerKey::from_seed(&[2; 32]);
        assert!(unsigned.complete(&other.sign(unsigned.message())).is_err());
    }

    fn varint(mut value: u64) -> Vec<u8> {
        let mut out = Vec::new();
        while value >= 0x80 {
            out.push((value as u8) | 0x80);
            value >>= 7;
        }
        out.push(value as u8);
        out
    }

    fn field(number: u64, bytes: &[u8]) -> Vec<u8> {
        [
            varint((number << 3) | 2),
            varint(bytes.len() as u64),
            bytes.to_vec(),
        ]
        .concat()
    }

    #[test]
    fn an_unsigned_credential_is_read_in_the_library_s_encoding_only() {
        let issuer = IssuerKey::from_seed(&[1; 32]);
        let claims = Claims::new("alice", 3);
        let unsigned =
            Credential::prepare_with_next_key(&issuer.public_key(), &claims, &[9; 32]).unwrap();
        let file = |token: &[u8]| [UNSIGNED_MAGIC.as_slice(), &issuer.public_key(), token].concat();
        let token = unsigned.token.clone();
        assert!(UnsignedCredential::from_bytes(&file(&token)).is_ok());
        // The token written field by field, with the next key's algorithm
        // or without it, which a reader of the schema takes as Ed25519.
        let proto = schema::Biscuit::decode(token.as_slice()).unwrap();
        let signed = &proto.authority;
        let Some(schema::proof::Content::NextSecret(secret)) = &proto.proof.content else {
            panic!("an unsigned credential holds its next secret")
        };
        let written = |next_key: Vec<u8>| {
            let version = signed
                .version
                .map(|v| [varint(5 << 3), varint(u64::from(v))].concat())
                .unwrap_or_default();
            let authority = [
                field(1, &signed.block),
                field(2, &next_key),
                field(3, &signed.signature),
                version,
            ]
            .concat();
            [
                [
                    varint(1 << 3),
                    varint(u64::from(key_id(&issuer.public_key()))),
                ]
                .concat(),
                field(2, &authority),
                field(4, &field(1, secret)),
            ]
            .concat()
        };
        let key = &signed.next_key.key;
        let with_algorithm = written([varint(1 << 3), varint(0), field(2, key)].concat());
        assert_eq!(with_algorithm, token);
        let without_algorithm = written(field(2, key));
        // A field twice, here the root key id, which a reader keeps the
        // last of, and a field the schema lacks, which a reader skips.
        let root_twice = [
            token.as_slice(),
            &varint(1 << 3),
            &varint(u64::from(key_id(&issuer.public_key()))),
        ]
        .concat();
        let unknown = [token.as_slice(), &varint(9 << 3), &varint(1)].concat();
        // Each decodes as the same token, but none is the encoding the
        // token library writes, which alone the file holds.
        for other in [without_algorithm, root_twice, unknown] {
            assert_eq!(
                schema::Biscuit::decode(other.as_slice()).unwrap(),
                proto,
                "{other:?}"
            );
            assert!(
                UnsignedCredential::from_bytes(&file(&other)).is_err(),
                "{other:?}"
            );
        }
    }

    #[test]
    fn other_messages_are_not_credentials() {
        for m in [
            &b"noxerve package v1: signature"[..],
            &[0; 40],
            b"",
            &[0xff; 100],
        ] {
            assert!(UnsignedCredential::describe_message(m).is_err(), "{m:?}");
        }
    }
}
