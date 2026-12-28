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
use std::ops::Range;

use biscuit_auth::builder::Algorithm;
use biscuit_auth::{PrivateKey, PublicKey, UnverifiedBiscuit};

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
    signature_at: usize,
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
        let mut bytes = self.token.clone();
        bytes[self.signature_at..self.signature_at + 64].copy_from_slice(signature);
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
        let top = fields(&token).ok_or_else(|| malformed("not a token"))?;
        let one = |n: u32| {
            let mut found = top.iter().filter(|f| f.number == n);
            match (found.next(), found.next()) {
                (Some(f), None) => Ok(f.clone()),
                _ => Err(malformed("the token's fields")),
            }
        };
        if top.iter().any(|f| f.number == 3) {
            return Err(malformed("an unsigned credential has one block"));
        }
        let root = one(1)?;
        if root.wire != 0 || root.varint != u64::from(key_id(&issuer)) {
            return Err(malformed("the root key id does not name the issuer"));
        }
        let authority = one(2)?;
        let block = Block::read(&token, authority.value.clone())
            .ok_or_else(|| malformed("the authority block"))?;
        if token[block.signature.clone()] != [0; 64] {
            return Err(malformed("the authority block is signed already"));
        }
        let message = block
            .payload(&token)
            .ok_or_else(|| malformed("the signature version"))?;
        let unsigned = UnsignedCredential {
            issuer,
            signature_at: block.signature.start,
            token,
            message,
        };
        unsigned.source()?;
        let plain = crate::blocks::read(&unsigned.token)
            .is_some_and(|b| b[0].strings.iter().all(|s| crate::blocks::plain(s)));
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
        // secret: enough to read the block's Datalog.
        let public_key = [field_varint(1, 0), field_bytes(2, next_key)].concat();
        let mut signed = [
            field_bytes(1, block),
            field_bytes(2, &public_key),
            field_bytes(3, &[0; 64]),
        ]
        .concat();
        if version != 0 {
            signed.extend(field_varint(5, u64::from(version)));
        }
        let token = [
            field_bytes(2, &signed),
            field_bytes(4, &field_bytes(1, &[0; 32])),
        ]
        .concat();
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

/// One field of a Protocol Buffers message: its number, its wire type (0, a
/// varint, or 2, length-delimited) and its value.
#[derive(Clone)]
pub(crate) struct Field {
    pub(crate) number: u32,
    pub(crate) wire: u8,
    pub(crate) varint: u64,
    pub(crate) value: Range<usize>,
}

fn read_varint(bytes: &[u8], at: &mut usize) -> Option<u64> {
    let mut value = 0u64;
    for shift in (0..64).step_by(7) {
        let byte = *bytes.get(*at)?;
        *at += 1;
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some(value);
        }
    }
    None
}

/// The fields of the message `bytes[range]`, with absolute ranges; `None`
/// for anything but varint and length-delimited fields.
pub(crate) fn fields_in(bytes: &[u8], range: Range<usize>) -> Option<Vec<Field>> {
    let mut out = Vec::new();
    let mut at = range.start;
    while at < range.end {
        let key = read_varint(bytes, &mut at)?;
        let number = u32::try_from(key >> 3).ok().filter(|n| *n != 0)?;
        let wire = (key & 7) as u8;
        let field = match wire {
            0 => {
                let start = at;
                let varint = read_varint(bytes, &mut at)?;
                Field {
                    number,
                    wire,
                    varint,
                    value: start..at,
                }
            }
            2 => {
                let len = usize::try_from(read_varint(bytes, &mut at)?).ok()?;
                let end = at.checked_add(len).filter(|e| *e <= range.end)?;
                let f = Field {
                    number,
                    wire,
                    varint: 0,
                    value: at..end,
                };
                at = end;
                f
            }
            _ => return None,
        };
        out.push(field);
    }
    (at == range.end).then_some(out)
}

fn fields(bytes: &[u8]) -> Option<Vec<Field>> {
    fields_in(bytes, 0..bytes.len())
}

/// A signed block's parts, as ranges of the token.
struct Block {
    block: Range<usize>,
    algorithm: u64,
    next_key: Range<usize>,
    signature: Range<usize>,
    version: u64,
}

impl Block {
    fn read(token: &[u8], range: Range<usize>) -> Option<Block> {
        let fields = fields_in(token, range)?;
        let one = |n: u32, wire: u8| {
            let mut found = fields.iter().filter(|f| f.number == n);
            match (found.next(), found.next()) {
                (Some(f), None) if f.wire == wire => Some(f.clone()),
                _ => None,
            }
        };
        if fields.iter().any(|f| f.number == 4) {
            return None; // an external signature: not an authority block
        }
        let key = one(2, 2)?;
        let key_fields = fields_in(token, key.value)?;
        let algorithm = key_fields.iter().find(|f| f.number == 1 && f.wire == 0)?;
        let next_key = key_fields.iter().find(|f| f.number == 2 && f.wire == 2)?;
        let signature = one(3, 2)?.value;
        if signature.len() != 64 || next_key.value.len() != 32 {
            return None;
        }
        let version = match fields.iter().find(|f| f.number == 5) {
            Some(f) if f.wire == 0 => f.varint,
            Some(_) => return None,
            None => 0,
        };
        Some(Block {
            block: one(1, 2)?.value,
            algorithm: algorithm.varint,
            next_key: next_key.value.clone(),
            signature,
            version,
        })
    }

    /// The bytes the authority block's signature covers.
    fn payload(&self, token: &[u8]) -> Option<Vec<u8>> {
        if self.algorithm != 0 {
            return None;
        }
        let algorithm = 0i32.to_le_bytes();
        let (block, next) = (&token[self.block.clone()], &token[self.next_key.clone()]);
        match self.version {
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
}

fn varint(mut value: u64) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return out;
        }
        out.push(byte | 0x80);
    }
}

fn field_varint(number: u32, value: u64) -> Vec<u8> {
    [varint(u64::from(number) << 3), varint(value)].concat()
}

fn field_bytes(number: u32, value: &[u8]) -> Vec<u8> {
    [
        varint((u64::from(number) << 3) | 2),
        varint(value.len() as u64),
        value.to_vec(),
    ]
    .concat()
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
