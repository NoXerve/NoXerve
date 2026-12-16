//! Checking a credential, offline, against a trust set and a policy.

use std::collections::{BTreeSet, HashMap};
use std::time::Duration;

use biscuit_auth::builder::Algorithm;
use biscuit_auth::builder::Term;
use biscuit_auth::error::{Format, Logic, Token};
use biscuit_auth::{AuthorizerBuilder, AuthorizerLimits, PublicKey};

use crate::credential::Code;
use crate::{Credential, CredentialId, Policy, Request, key_id};

/// The largest credential a checker reads, in bytes.
pub const MAX_CREDENTIAL_SIZE: usize = 8192;

/// The most blocks a checker reads: the issued block and 15 attenuations.
pub const MAX_BLOCKS: usize = 16;

/// The default clock skew allowance, in seconds.
pub const DEFAULT_SKEW: u64 = 60;

/// The keys a deployment trusts to issue credentials, and what it has
/// revoked.
///
/// The identity service keeps it in replicated state that only a quorum may
/// change; every runtime holds a copy.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TrustSet {
    /// Issuer public keys (32-byte Ed25519).
    pub issuers: BTreeSet<[u8; 32]>,
    /// Revoked issuer keys: credentials they signed are refused, even if the
    /// key is still among `issuers`.
    pub revoked_issuers: BTreeSet<[u8; 32]>,
    /// Revoked credential ids.
    pub revoked: BTreeSet<CredentialId>,
}

impl TrustSet {
    /// A trust set of these issuer keys, with nothing revoked.
    pub fn new(issuers: impl IntoIterator<Item = [u8; 32]>) -> Self {
        TrustSet {
            issuers: issuers.into_iter().collect(),
            ..Self::default()
        }
    }
}

/// A credential that passed: who made the request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Allowed {
    /// The subject the issuer named.
    pub subject: String,
    /// The subject's groups.
    pub groups: Vec<String>,
    /// The id of the credential presented.
    pub id: CredentialId,
    /// The public key of the issuer that signed it.
    pub issuer: [u8; 32],
}

/// Why a credential was refused, in the order the check tests them.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum Refusal {
    /// Longer than [`MAX_CREDENTIAL_SIZE`], or more than [`MAX_BLOCKS`]
    /// blocks.
    #[error("credential too large")]
    TooLarge,
    /// Not a credential in this format.
    #[error("malformed credential")]
    Malformed,
    /// No trusted or revoked issuer key has the credential's root key id.
    #[error("unknown issuer")]
    UnknownIssuer,
    /// The signatures do not verify against any issuer key with that id.
    #[error("bad signature")]
    BadSignature,
    /// Signed by a revoked issuer key.
    #[error("issuer key revoked")]
    IssuerRevoked,
    /// The credential, or one it was derived from, is revoked.
    #[error("credential {0} revoked")]
    Revoked(CredentialId),
    /// Expired, allowing for clock skew.
    #[error("credential expired")]
    Expired,
    /// Bound to other peers than the caller.
    #[error("credential not valid for this peer")]
    Peer,
    /// Restricted to other actions.
    #[error("credential restricted to other actions")]
    Action,
    /// Restricted to other services or functions.
    #[error("credential restricted to other targets")]
    Target,
    /// Restricted to calls with other hints.
    #[error("credential restricted to other call hints")]
    Hint,
    /// Some other check in the credential failed.
    #[error("credential restricted")]
    Restricted,
    /// Checking took more facts, iterations or time than allowed.
    #[error("credential too costly to check")]
    Limits,
    /// Valid, but no policy rule allows the request.
    #[error("not permitted")]
    NotPermitted,
}

impl Refusal {
    /// The refusal's name, as in the test vectors: `too-large`, `malformed`,
    /// `unknown-issuer`, `bad-signature`, `issuer-revoked`, `revoked`,
    /// `expired`, `peer`, `action`, `target`, `hint`, `restricted`, `limits`
    /// or `not-permitted`.
    pub fn name(&self) -> &'static str {
        match self {
            Refusal::TooLarge => "too-large",
            Refusal::Malformed => "malformed",
            Refusal::UnknownIssuer => "unknown-issuer",
            Refusal::BadSignature => "bad-signature",
            Refusal::IssuerRevoked => "issuer-revoked",
            Refusal::Revoked(_) => "revoked",
            Refusal::Expired => "expired",
            Refusal::Peer => "peer",
            Refusal::Action => "action",
            Refusal::Target => "target",
            Refusal::Hint => "hint",
            Refusal::Restricted => "restricted",
            Refusal::Limits => "limits",
            Refusal::NotPermitted => "not-permitted",
        }
    }
}

/// Checks credentials against a trust set and a policy, offline.
///
/// The embedding program keeps one per deployment and replaces its trust set
/// and policy when the identity service publishes new ones.
#[derive(Clone, Debug)]
pub struct Checker {
    /// The trusted issuer keys and the revocations.
    pub trust: TrustSet,
    /// Who may do what.
    pub policy: Policy,
    /// How far the local clock may be ahead of the issuers', in seconds: a
    /// credential is accepted until `expires + skew`.
    pub skew: u64,
}

impl Checker {
    /// A checker with the default skew allowance.
    pub fn new(trust: TrustSet, policy: Policy) -> Self {
        Checker {
            trust,
            policy,
            skew: DEFAULT_SKEW,
        }
    }

    /// Checks `credential` for `request` at `now` (seconds since the Unix
    /// epoch): its signatures against the trust set, the revocations, its
    /// expiry and restrictions, and the policy.
    pub fn check(
        &self,
        credential: &[u8],
        request: &Request,
        now: u64,
    ) -> Result<Allowed, Refusal> {
        if credential.len() > MAX_CREDENTIAL_SIZE {
            return Err(Refusal::TooLarge);
        }
        let parsed = Credential::from_bytes(credential).map_err(|_| Refusal::Malformed)?;
        if parsed.blocks() > MAX_BLOCKS {
            return Err(Refusal::TooLarge);
        }
        let id = parsed.key_id().ok_or(Refusal::Malformed)?;

        // The issuer: a trusted or revoked key with this id that verifies.
        let candidates: BTreeSet<&[u8; 32]> = self
            .trust
            .issuers
            .iter()
            .chain(&self.trust.revoked_issuers)
            .filter(|k| key_id(k) == id)
            .collect();
        if candidates.is_empty() {
            return Err(Refusal::UnknownIssuer);
        }
        let mut verified = None;
        for key in candidates {
            let Ok(public) = PublicKey::from_bytes(key, Algorithm::Ed25519) else {
                continue;
            };
            match parsed.token().clone().verify(public) {
                Ok(token) => {
                    verified = Some((*key, token));
                    break;
                }
                Err(Format::Signature(_)) => continue,
                Err(_) => return Err(Refusal::Malformed),
            }
        }
        let (issuer, token) = verified.ok_or(Refusal::BadSignature)?;
        if self.trust.revoked_issuers.contains(&issuer) {
            return Err(Refusal::IssuerRevoked);
        }
        let chain = parsed.chain();
        if let Some(revoked) = chain.iter().find(|c| self.trust.revoked.contains(c)) {
            return Err(Refusal::Revoked(revoked.clone()));
        }

        // The checks of every block, against the request's facts.
        let facts = request_facts(request, now.saturating_sub(self.skew));
        let mut authorizer = AuthorizerBuilder::new()
            .code_with_params(&facts.source, facts.params, HashMap::new())
            .and_then(|b| b.policy("allow if true"))
            .map(|b| b.set_limits(limits()))
            .and_then(|b| b.build(&token))
            .map_err(|_| Refusal::Malformed)?;
        match authorizer.authorize() {
            Ok(_) => {}
            Err(Token::FailedLogic(Logic::Unauthorized { checks, .. }))
            | Err(Token::FailedLogic(Logic::NoMatchingPolicy { checks })) => {
                let refusal = checks
                    .iter()
                    .map(|c| classify(&failed_rule(c)))
                    .min_by_key(rank)
                    .unwrap_or(Refusal::Restricted);
                return Err(refusal);
            }
            Err(Token::RunLimit(_)) => return Err(Refusal::Limits),
            Err(_) => return Err(Refusal::Malformed),
        }

        // Who the issuer says the holder is.
        let subjects: Vec<(String,)> = authorizer
            .query("s($s) <- subject($s)")
            .map_err(query_refusal)?;
        let [(subject,)] = <[(String,); 1]>::try_from(subjects).map_err(|_| Refusal::Malformed)?;
        let groups: Vec<(String,)> = authorizer
            .query("g($g) <- group($g)")
            .map_err(query_refusal)?;
        let mut groups: Vec<String> = groups.into_iter().map(|(g,)| g).collect();
        groups.sort();

        if !self.policy.allows(&subject, &groups, request) {
            return Err(Refusal::NotPermitted);
        }
        Ok(Allowed {
            subject,
            groups,
            id: chain.last().expect("a credential has a block").clone(),
            issuer,
        })
    }
}

/// The checker's bounds on Datalog evaluation. The time bound is a guard
/// only; credentials in this format stay far below the fact, iteration and
/// step bounds.
fn limits() -> AuthorizerLimits {
    AuthorizerLimits {
        max_facts: 1000,
        max_iterations: 100,
        max_time: Duration::from_millis(50),
        ..AuthorizerLimits::default()
    }
}

fn query_refusal(e: Token) -> Refusal {
    match e {
        Token::RunLimit(_) => Refusal::Limits,
        _ => Refusal::Malformed,
    }
}

/// The facts that describe a request at `time`.
fn request_facts(request: &Request, time: u64) -> Code {
    let mut code = Code::default();
    let fact = |code: &mut Code, predicate: &str, term: Term| {
        let p = code.param(term);
        code.source.push_str(&format!("{predicate}({p});\n"));
    };
    fact(&mut code, "time", Term::Date(time));
    for action in request.actions() {
        fact(&mut code, "action", Term::Str(action.as_str().into()));
    }
    fact(&mut code, "service", Term::Str(request.service().into()));
    fact(&mut code, "name", Term::Str(request.full_name()));
    if let Some(hint) = request.hint() {
        fact(&mut code, "hint", Term::Str(hint.as_str().into()));
    }
    if let Some(peer) = request.peer() {
        fact(&mut code, "peer", Term::Bytes(peer.to_vec()));
    }
    code
}

fn failed_rule(check: &biscuit_auth::error::FailedCheck) -> String {
    match check {
        biscuit_auth::error::FailedCheck::Block(b) => b.rule.clone(),
        biscuit_auth::error::FailedCheck::Authorizer(a) => a.rule.clone(),
    }
}

/// Names a failed check by the request predicates it reads.
pub(crate) fn classify(rule: &str) -> Refusal {
    let request: BTreeSet<&str> = predicates(rule)
        .into_iter()
        .filter(|p| matches!(*p, "time" | "peer" | "action" | "service" | "name" | "hint"))
        .collect();
    let only = |set: &[&str]| !request.is_empty() && request.iter().all(|p| set.contains(p));
    if only(&["time"]) {
        Refusal::Expired
    } else if only(&["peer"]) {
        Refusal::Peer
    } else if only(&["action"]) {
        Refusal::Action
    } else if only(&["service", "name"]) {
        Refusal::Target
    } else if only(&["hint"]) {
        Refusal::Hint
    } else {
        Refusal::Restricted
    }
}

fn rank(r: &Refusal) -> usize {
    match r {
        Refusal::Expired => 0,
        Refusal::Peer => 1,
        Refusal::Action => 2,
        Refusal::Target => 3,
        Refusal::Hint => 4,
        _ => 5,
    }
}

/// The names of the predicates in printed Datalog: identifiers followed by
/// `(`, outside string literals and not after a `.` (method calls).
fn predicates(rule: &str) -> Vec<&str> {
    let bytes = rule.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if c == b'"' {
            i += 1;
            while i < bytes.len() && bytes[i] != b'"' {
                i += if bytes[i] == b'\\' { 2 } else { 1 };
            }
            i += 1;
        } else if c.is_ascii_alphabetic() || c == b'_' {
            let start = i;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'_' | b':'))
            {
                i += 1;
            }
            let method = start > 0 && bytes[start - 1] == b'.';
            if !method && bytes.get(i) == Some(&b'(') {
                out.push(&rule[start..i]);
            }
        } else {
            i += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_predicates() {
        assert_eq!(
            predicates(r#"check if name($n), $n.starts_with("a(b") or service("x\"y(")"#),
            ["name", "service"]
        );
        assert_eq!(
            classify("check if time($t), $t < 2026-12-15T00:00:00Z"),
            Refusal::Expired
        );
        assert_eq!(
            classify(r#"check if service("a") or name("a")"#),
            Refusal::Target
        );
        assert_eq!(classify("check if name($x), false"), Refusal::Target);
        assert_eq!(classify(r#"check if hint("read-only")"#), Refusal::Hint);
        assert_eq!(classify(r#"check if right("x")"#), Refusal::Restricted);
        assert_eq!(
            classify(r#"check if time($t), hint("x")"#),
            Refusal::Restricted
        );
        assert_eq!(classify("check if false"), Refusal::Restricted);
    }
}
