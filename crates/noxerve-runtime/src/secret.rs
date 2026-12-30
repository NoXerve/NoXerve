//! Admission by a shared secret: a peer proves on each link that it holds
//! the secret, and the secret itself never crosses the link
//! (docs/protocol.md, section 9.7).
//!
//! The proof is `HMAC-SHA256(secret, E || R || P)`, where `E` is what the
//! link exports under the label [`PROOF_LABEL`] ([`Connection::export`]),
//! `R` the prover's [`Side`] of the link and `P` its peer ID. `E` binds the
//! proof to this connection, so a proof taken from one link is refused on
//! any other. `R` and `P` bind it to the side that sends it, so the peer
//! cannot send a proof back as its own, even under the same peer key. The
//! receiver compares in constant time.
//!
//! A worker admits by secrets that each grant `admit`, `connect` or both
//! ([`Grants`]), and a proof lets a hello in only for what its secret
//! grants.

use noxerve_net::{Connection, LinkError, PeerId};
use ring::hmac;
use zeroize::Zeroizing;

/// The label a link exports the proof's binding under.
pub const PROOF_LABEL: &[u8] = b"EXPORTER-noxerve hello proof";

/// The fewest bytes a shared secret has.
pub const MIN_SECRET: usize = 16;

/// A secret that the workers of a group share, or that they share with
/// the programs that connect to them, granting what a worker says it
/// grants ([`Grants`]). Its bytes stay in this process, and links carry
/// only proofs that are good for one connection.
///
/// Draw it at random. The side that opens a link sends its proof before it
/// knows who answered, so whoever answers at the address, also one posing
/// as a worker, can test guesses of the secret against that proof,
/// offline. Naming the expected peer ID of the worker dialed, where the
/// program knows it, sends the proof to that worker only.
///
/// `Debug` does not print it, and its bytes are wiped when it is dropped.
#[derive(Clone)]
pub struct SharedSecret(Zeroizing<Vec<u8>>);

/// A shared secret shorter than [`MIN_SECRET`] bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("a shared secret has at least {MIN_SECRET} bytes, drawn at random")]
pub struct ShortSecret;

/// The side of a link: the one that opened it, or the one that accepted
/// it. Each side's proof names its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    /// It opened the link, and said hello first.
    Opened,
    /// It accepted the link.
    Accepted,
}

impl Side {
    /// The side's label in a proof.
    pub fn label(self) -> &'static [u8] {
        match self {
            Side::Opened => b"dial",
            Side::Accepted => b"accept",
        }
    }

    /// The side of a link that this end `opened`, or not.
    pub(crate) fn of(opened: bool) -> Side {
        if opened { Side::Opened } else { Side::Accepted }
    }

    /// The other side.
    pub fn other(self) -> Side {
        match self {
            Side::Opened => Side::Accepted,
            Side::Accepted => Side::Opened,
        }
    }
}

impl SharedSecret {
    /// The secret `bytes`, of at least [`MIN_SECRET`] bytes.
    pub fn new(bytes: impl Into<Vec<u8>>) -> Result<Self, ShortSecret> {
        let bytes = Zeroizing::new(bytes.into());
        if bytes.len() < MIN_SECRET {
            return Err(ShortSecret);
        }
        Ok(SharedSecret(bytes))
    }

    /// The proof that `prover`, on `side` of a connection that exports
    /// `exporter` under [`PROOF_LABEL`], holds this secret.
    pub fn proof(&self, exporter: &[u8; 32], side: Side, prover: &PeerId) -> [u8; 32] {
        let tag = hmac::sign(&self.key(), &message(exporter, side, prover));
        tag.as_ref().try_into().expect("32 bytes")
    }

    fn key(&self) -> hmac::Key {
        hmac::Key::new(hmac::HMAC_SHA256, &self.0)
    }

    /// What this side, `prover` on `side` of `conn`, sends to prove that
    /// it holds the secret.
    pub(crate) fn prove(
        &self,
        conn: &dyn Connection,
        side: Side,
        prover: &PeerId,
    ) -> Result<Vec<u8>, LinkError> {
        let message = self.bound(conn, side, prover)?;
        Ok(hmac::sign(&self.key(), &message).as_ref().to_vec())
    }

    /// Whether `proof` proves that the peer of `conn`, on `side` of it,
    /// holds the secret. Compares in constant time.
    pub(crate) fn verify(&self, conn: &dyn Connection, side: Side, proof: &[u8]) -> bool {
        (self.bound(conn, side, &conn.peer_id()))
            .is_ok_and(|message| hmac::verify(&self.key(), &message, proof).is_ok())
    }

    /// What a proof for `prover` on `side` of `conn` signs.
    fn bound(
        &self,
        conn: &dyn Connection,
        side: Side,
        prover: &PeerId,
    ) -> Result<Vec<u8>, LinkError> {
        let exporter = conn.export(PROOF_LABEL)?;
        Ok(message(&exporter, side, prover))
    }
}

/// What a proof signs: `E || R || P`.
fn message(exporter: &[u8; 32], side: Side, prover: &PeerId) -> Vec<u8> {
    let side = side.label();
    let prover = &prover.0[..];
    [&exporter[..], side, prover].concat()
}

impl std::fmt::Debug for SharedSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SharedSecret(..)")
    }
}

/// Bytes that `Debug` shows by their length only: a credential or a proof.
pub(crate) struct Redacted<'a>(pub(crate) &'a [u8]);

impl std::fmt::Debug for Redacted<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "<{} bytes>", self.0.len())
    }
}

mod grants;
pub use grants::Grants;
pub(crate) use grants::Secrets;

#[cfg(test)]
mod tests;
