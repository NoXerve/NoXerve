//! Caller credentials for NoXerve: the format, and the check every runtime
//! runs offline, with public keys only.
//!
//! A service that issues credentials (for example an identity service)
//! signs them with keys in the root cluster's **trust set**. Every worker of
//! every service checks a caller's credential locally, with no call to the
//! issuer. Any holder can derive a weaker credential from its own, offline.
//! The format and the check are specified in `docs/protocol.md`, section 14.
//!
//! # No clocks
//!
//! Nothing in the check reads a clock. A credential belongs to a
//! **revocation epoch**, a counter that the trust set carries and that only
//! grows: it is valid until the trust set's epoch passes its own, or until
//! its id or its issuer key is revoked. A date in a credential is for
//! people; no check reads it.
//!
//! # Floors
//!
//! A credential may also carry a **subject epoch**, the value of its
//! subject's counter when it was issued, which its issuer raises on every
//! change of the subject's account. The trust set holds a **floor** per
//! subject, and a credential whose subject epoch is below its subject's
//! floor is refused as `revoked`. Raising one floor revokes every
//! credential of that subject at once, and no other subject's. A
//! credential without a subject epoch counts as issued at 0. The issued
//! block of a credential that carries one holds a check that only a
//! checker that knows floors satisfies, so a checker that predates them
//! refuses it instead of accepting it below a floor. An issued block that
//! states a subject epoch without that check is malformed.
//!
//! # Request facts
//!
//! Only the checker states the facts of a request, its epoch and floor
//! among them. A credential any of whose blocks, the issued one or a
//! holder's, states one by a fact or a rule is malformed, so that every
//! check reads them as the checker states them.
//!
//! # Revoked ids
//!
//! Each revoked id in the trust set carries a [`Revoked`] scope, the
//! subject, subject epoch and epoch of the credential it was made from. A
//! credential whose chain holds the id is refused only if the scope covers
//! it, which the checker reads from what the issuer signed, so a scope that
//! names another subject revokes nothing of this one. An id may leave the
//! trust set once the set refuses, by its epoch or a floor, every
//! credential its scope covers ([`TrustSet::refuses_all`]), and its scope
//! may change only to one that covers every credential holding the id that
//! the scope held covered ([`TrustSet::lifted_by`]). The checker
//! refuses a credential by the same comparisons of the trust set's epoch
//! and floor with the scope it reads from it. Since neither ever goes
//! down, what was revoked stays refused.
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
//! // The trust set is at revocation epoch 7; Alice's credential belongs to it.
//! let mut checker = Checker::new(
//!     TrustSet::new([issuer.public_key()]).at_epoch(7),
//!     Policy::new(vec![Rule::group("ops", Action::Call, Target::parse("org.x.kv")?)]),
//! );
//! let alice = Credential::issue(&issuer, &Claims::new("alice", 7).groups(["ops"]))?;
//!
//! // Alice hands a script a read-only copy.
//! let script = alice.attenuate(&Restrictions::none().read_only())?;
//!
//! let get = Request::call("org.x.kv", "store.get", CallHint::ReadOnly);
//! let put = Request::call("org.x.kv", "store.put", CallHint::Idempotent);
//! assert_eq!(checker.check(&script.to_bytes(), &get)?.subject, "alice");
//! assert_eq!(checker.check(&script.to_bytes(), &put), Err(Refusal::Action));
//!
//! // Carol's credential was issued at her account's subject epoch 3. When
//! // her account changes, raising her floor past 3 revokes it, and every
//! // copy of it, at once, and nobody else's.
//! let carol = Claims::new("carol", 7).groups(["ops"]).subject_epoch(3);
//! let carol = Credential::issue(&issuer, &carol)?;
//! assert!(checker.check(&carol.to_bytes(), &get).is_ok());
//! checker.trust = checker.trust.clone().with_floor("carol", 4);
//! assert_eq!(
//!     checker.check(&carol.to_bytes(), &get),
//!     Err(Refusal::Revoked(carol.id()))
//! );
//! assert!(checker.check(&script.to_bytes(), &get).is_ok());
//!
//! // Raising the epoch revokes every credential of epoch 7 at once.
//! checker.trust.epoch = 8;
//! assert_eq!(checker.check(&alice.to_bytes(), &put), Err(Refusal::Epoch));
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

#![forbid(unsafe_code)]

mod blocks;
mod check;
mod credential;
mod issuance;
mod policy;
mod target;
pub mod threshold;

#[doc(hidden)]
pub use check::checker_limits;
pub use check::{
    Allowed, Checker, Lifted, MAX_BLOCKS, MAX_CREDENTIAL_SIZE, Refusal, Revoked, TrustSet, Verified,
};
pub use credential::{
    BlockFeatures, Claims, Credential, CredentialId, Grant, IssuerKey, MAX_SUBJECT_EPOCH,
    Restrictions, SigningKey, key_id, verify_signature,
};
pub use issuance::{UNSIGNED_MAGIC, UnsignedCredential};
pub use policy::{Action, CallHint, Policy, Principal, Request, Rule};
pub use target::Target;
pub use threshold::{KeyRecord, Threshold, TrustRoot};

/// Errors from building, issuing or parsing credentials. Checking reports a
/// [`Refusal`] instead.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// Not a valid target pattern.
    #[error("invalid target pattern {0:?}")]
    InvalidTarget(String),
    /// Not a valid name, such as an empty subject or group, a string of the
    /// issued block, a name, a target or any other, with a control character
    /// or a `"`, or an unknown action or call hint.
    #[error("invalid name {0:?}")]
    InvalidName(String),
    /// A subject epoch above [`MAX_SUBJECT_EPOCH`].
    #[error("subject epoch {0} is above the largest a credential states")]
    SubjectEpoch(u64),
    /// The token library refused the bytes or the block.
    #[error("credential format: {0}")]
    Format(String),
}
