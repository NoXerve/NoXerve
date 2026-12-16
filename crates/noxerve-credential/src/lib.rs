//! Caller credentials for NoXerve: the format, and the check every runtime
//! runs offline, with public keys only.
//!
//! A service that issues credentials (for example an identity service)
//! signs them with keys in the deployment's **trust set**. Every worker of
//! every service checks a caller's credential locally, with no call to the
//! issuer. Any holder can derive a weaker credential from its own, offline.
//! The format and the check are specified in `docs/protocol.md`, section 14.
//!
//! # Choice of format
//!
//! The format must be checked offline with public keys only, let any holder
//! delegate by narrowing only, stay small on every call, have one encoding
//! that signatures cover, and have Rust and Python libraries. Checks run in
//! the host runtime, so a WebAssembly guest needs nothing.
//!
//! | | Biscuit | Macaroons | UCAN | Own Ed25519 chain |
//! |---|---|---|---|---|
//! | Offline check, public keys only | yes | no: HMAC, so every checker holds the secret that mints them | yes | yes |
//! | Delegation by any holder, narrowing only | yes: appended blocks add checks; their facts are not trusted | yes | yes | yes, by design |
//! | Size per call | about 260 bytes issued, about 180 more per attenuation | about 150 bytes | about 1 KB and more: proofs travel with the token | about 150 bytes, 100 more per link |
//! | Encoding | Protobuf; signatures cover the bytes as sent, never re-encoded | binary or JSON | DAG-CBOR envelopes | deterministic CBOR |
//! | Rust | `biscuit-auth` 7 | small, little-maintained crates | `rs-ucan`, not at 1.0 | to write |
//! | Python | `biscuit-python` (bindings of the Rust crate) | `pymacaroons` | partial | to write |
//! | Maturity, license | Eclipse Foundation project, specification v3, several implementations; Apache-2.0 | mature idea, few maintained libraries | specification 1.0 release candidate | new, unreviewed |
//!
//! Macaroons fail the first criterion, and UCAN is larger and its Rust
//! library is not stable. A chain of our own would be smallest, but would be
//! a new signature format to review. Biscuit meets every criterion, so
//! NoXerve uses Biscuit v3 and adds only a profile: how issuer keys are
//! named, the facts an issuer writes, the facts that describe a request,
//! the shape of restrictions, and a small allow-rule policy evaluated by the
//! checker after the credential's own checks pass.
//!
//! # Use
//!
//! ```
//! use noxerve_credential::*;
//!
//! let issuer = IssuerKey::from_seed(&[1; 32]);
//! let now = 1_800_000_000;
//! let alice = Credential::issue(
//!     &issuer,
//!     &Claims::new("alice", now + 8 * 3600).groups(["ops"]),
//! )?;
//!
//! // Alice hands a script a read-only copy, valid for ten minutes.
//! let script = alice.attenuate(&Restrictions::none().read_only().expires(now + 600))?;
//!
//! let checker = Checker::new(
//!     TrustSet::new([issuer.public_key()]),
//!     Policy::new(vec![Rule::group("ops", Action::Call, Target::parse("org.x.kv")?)]),
//! );
//! let get = Request::call("org.x.kv", "store.get", CallHint::ReadOnly);
//! let put = Request::call("org.x.kv", "store.put", CallHint::Idempotent);
//! assert_eq!(checker.check(&script.to_bytes(), &get, now)?.subject, "alice");
//! assert_eq!(checker.check(&script.to_bytes(), &put, now), Err(Refusal::Action));
//! assert_eq!(checker.check(&alice.to_bytes(), &put, now + 9 * 3600), Err(Refusal::Expired));
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

#![forbid(unsafe_code)]

mod check;
mod credential;
mod policy;
mod target;

pub use check::{
    Allowed, Checker, DEFAULT_SKEW, MAX_BLOCKS, MAX_CREDENTIAL_SIZE, Refusal, TrustSet,
};
pub use credential::{
    Claims, Credential, CredentialId, IssuerKey, Restrictions, SigningKey, key_id, verify_signature,
};
pub use policy::{Action, CallHint, Policy, Principal, Request, Rule};
pub use target::Target;

/// Errors from building, issuing or parsing credentials. Checking reports a
/// [`Refusal`] instead.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// Not a valid target pattern.
    #[error("invalid target pattern {0:?}")]
    InvalidTarget(String),
    /// Not a valid name: an empty subject or group, or an unknown action or
    /// call hint.
    #[error("invalid name {0:?}")]
    InvalidName(String),
    /// The token library refused the bytes or the block.
    #[error("credential format: {0}")]
    Format(String),
}
