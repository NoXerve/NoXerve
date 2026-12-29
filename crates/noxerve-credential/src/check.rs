//! Checking a credential, offline, against a trust set and a policy.
//!
//! Nothing here reads a clock. A credential belongs to a revocation epoch,
//! and stays valid until the trust set's epoch passes it, and to a subject
//! epoch, and stays valid while that is at least its subject's floor.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::time::Duration;

use biscuit_auth::builder::Algorithm;
use biscuit_auth::builder::Term;
use biscuit_auth::error::{Format, Logic, Token};
use biscuit_auth::{AuthorizerBuilder, AuthorizerLimits, Biscuit, PublicKey};

use crate::blocks;
use crate::credential::Code;
use crate::{Credential, CredentialId, Policy, Request, Threshold, TrustRoot, key_id};

/// The largest credential a checker reads, in bytes.
pub const MAX_CREDENTIAL_SIZE: usize = 8192;

/// The most blocks a checker reads: the issued block and 15 attenuations.
pub const MAX_BLOCKS: usize = 16;

/// The keys a root cluster trusts to issue credentials, and what it has
/// revoked.
///
/// The identity service keeps it in replicated state that only a quorum may
/// change; every runtime holds a copy. Its size grows with the issuer keys,
/// the revoked ids and the subjects that have a floor, never with the
/// credentials issued.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TrustSet {
    /// The revocation epoch: a counter that only grows. Every credential
    /// whose epoch is below it is revoked. Raising it by one revokes, at
    /// once, every credential issued for the epoch before.
    pub epoch: u64,
    /// Issuer public keys (32-byte Ed25519).
    pub issuers: BTreeSet<[u8; 32]>,
    /// Revoked issuer keys: credentials they signed are refused, even if the
    /// key is still among `issuers`.
    pub revoked_issuers: BTreeSet<[u8; 32]>,
    /// Revoked credential ids, each with the scope it revokes in. A
    /// credential whose chain holds the id is refused if the entry covers
    /// it, as it covers the credential the entry was made from. An entry
    /// leaves the set only once the set refuses, by its epoch or a floor,
    /// every credential it covers.
    pub revoked: BTreeMap<CredentialId, Revoked>,
    /// The declared threshold of each issuer key that is a threshold key,
    /// from its key record: how many of its holders sign. A key without an
    /// entry is a single key. The check of a credential is the same either
    /// way; the entry states the fault bound of that trust root.
    pub thresholds: BTreeMap<[u8; 32], Threshold>,
    /// The floor of each subject that has one, a counter that only grows.
    /// A credential whose subject epoch is below its subject's floor is
    /// revoked, and a credential without a subject epoch counts as issued
    /// at 0. Raising a subject's floor revokes, at once, every credential
    /// of that subject issued below it, and no other subject's. A subject
    /// without an entry has the floor 0, so an entry of 0 may be dropped.
    /// One floor serves the subject under every issuer key of the set, and
    /// stays when the keys change.
    pub floors: BTreeMap<String, u64>,
}

impl TrustSet {
    /// A trust set of these issuer keys, at epoch 0, with nothing revoked.
    pub fn new(issuers: impl IntoIterator<Item = [u8; 32]>) -> Self {
        TrustSet {
            issuers: issuers.into_iter().collect(),
            ..Self::default()
        }
    }

    /// A trust set of these issuer keys, each a single key or a threshold
    /// key, at epoch 0, with nothing revoked.
    pub fn from_roots(issuers: impl IntoIterator<Item = TrustRoot>) -> Self {
        let mut trust = Self::default();
        for root in issuers {
            trust.issuers.insert(root.key);
            if root.threshold != Threshold::SINGLE {
                trust.thresholds.insert(root.key, root.threshold);
            }
        }
        trust
    }

    /// How many holders of the issuer key `key` sign: its declared
    /// threshold, or 1 of 1 for a single key.
    pub fn threshold_of(&self, key: &[u8; 32]) -> Threshold {
        self.thresholds
            .get(key)
            .copied()
            .unwrap_or(Threshold::SINGLE)
    }

    /// The same trust set at revocation epoch `epoch`.
    pub fn at_epoch(mut self, epoch: u64) -> Self {
        self.epoch = epoch;
        self
    }

    /// The floor of `subject`, 0 for a subject without an entry.
    pub fn floor(&self, subject: &str) -> u64 {
        self.floors.get(subject).copied().unwrap_or(0)
    }

    /// The same trust set with the floor of `subject` at `floor`.
    pub fn with_floor(mut self, subject: &str, floor: u64) -> Self {
        self.floors.insert(subject.to_owned(), floor);
        self
    }

    /// Whether this trust set refuses, by its epoch or by a floor, every
    /// credential that `revoked` covers, so that the entry may leave it.
    /// Neither ever goes down, so every later trust set refuses them too.
    /// The checker refuses a credential by the same two comparisons with
    /// the scope it reads from it, so a trust set that refuses all of a
    /// scope refuses every credential it covers.
    pub fn refuses_all(&self, revoked: &Revoked) -> bool {
        self.below_floor(&revoked.subject, revoked.subject_epoch) || self.past(revoked.epoch)
    }

    /// Whether the floor of `subject` is above `subject_epoch`.
    fn below_floor(&self, subject: &str, subject_epoch: u64) -> bool {
        self.floor(subject) > subject_epoch
    }

    /// Whether this trust set's epoch is above `epoch`. The epoch counts as
    /// the checker states it, at most the largest Datalog integer, since an
    /// epoch beyond it refuses no more.
    fn past(&self, epoch: u64) -> bool {
        crate::credential::epoch_term(self.epoch).unsigned_abs() > epoch
    }

    /// The first revocation of this trust set that `offered` lifts while
    /// nothing else in `offered` refuses what it refused, or `None` if
    /// `offered` lifts none so. A revocation leaves only once the trust set
    /// refuses by another rule all it refused, and a revoked id's scope may
    /// change only to one that covers every credential holding the id that
    /// the scope held covered. `offered` shows that when it refuses, by its
    /// epoch or a floor, every credential the scope held covers, or revokes
    /// the id in a scope that covers all the scope held covers, of the same
    /// subject with a subject epoch and an epoch at least its own. Nothing
    /// else shows it, not even a credential that holds the id, since an
    /// attenuation block signs its own contents and next key, not the block
    /// before it, so a holder can append it to a credential of another
    /// subject or subject epoch. One revocation follows the same rule
    /// ([`TrustSet::lifted_by_revoking`]). No rule refuses for good what a
    /// revoked issuer key signs, since whoever holds the key signs any
    /// epoch and subject epoch, and the key may come back among the
    /// issuers, so a revoked key never leaves.
    pub fn lifted_by(&self, offered: &TrustSet) -> Option<Lifted> {
        if let Some(key) = self
            .revoked_issuers
            .difference(&offered.revoked_issuers)
            .next()
        {
            return Some(Lifted::IssuerKey(*key));
        }
        self.revoked
            .iter()
            .find(|(id, held)| !offered.keeps(held, offered.revoked.get(*id)))
            .map(|(id, _)| Lifted::Id(id.clone()))
    }

    /// The revocation that revoking `id` in `scope`, and changing nothing
    /// else, lifts while nothing else refuses what it refused, or `None`
    /// if it lifts none so. It is the rule of [`TrustSet::lifted_by`] for
    /// the trust set that differs from this one by that entry only, so a
    /// revocation of one id and a whole trust set with the same result are
    /// taken or refused alike.
    pub fn lifted_by_revoking(&self, id: &CredentialId, scope: &Revoked) -> Option<Lifted> {
        let held = self.revoked.get(id)?;
        (!self.keeps(held, Some(scope))).then(|| Lifted::Id(id.clone()))
    }

    /// Whether this trust set, revoking an id in `scope` or not at all
    /// (`None`), in place of one that revokes it in the scope `held`,
    /// still refuses every credential that `held` covers. It does if it
    /// refuses all of them by its epoch or a floor, or if `scope` covers
    /// all `held` covers.
    fn keeps(&self, held: &Revoked, scope: Option<&Revoked>) -> bool {
        self.refuses_all(held) || scope.is_some_and(|s| held.within(s))
    }
}

/// A revocation that a trust set would lift, while nothing else in it
/// refuses what the revocation refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Lifted {
    /// A revoked credential id.
    Id(CredentialId),
    /// A revoked issuer key.
    IssuerKey([u8; 32]),
}

impl std::fmt::Display for Lifted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Lifted::Id(id) => write!(f, "credential {id}"),
            Lifted::IssuerKey(key) => {
                f.write_str("issuer key ")?;
                key.iter().try_for_each(|b| write!(f, "{b:02x}"))
            }
        }
    }
}

/// The scope of a revoked id, the subject, the subject epoch and the epoch
/// of the credential it was made from. The id alone does not say whose it
/// is, since it is a signature over a block the trust set does not hold.
/// So the checker compares the scope with what the credential's issuer
/// signed, at every check, and an entry refuses only the credentials it
/// covers. An entry with the wrong subject refuses nothing it misnames,
/// and leaving the set can then make nothing valid again.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Revoked {
    /// The subject its issuer named.
    pub subject: String,
    /// The highest subject epoch it covers.
    pub subject_epoch: u64,
    /// The highest epoch it covers, as the issued block states it.
    pub epoch: u64,
}

impl Revoked {
    /// The scope of `verified`, and of every credential derived from it,
    /// which a revocation of its id, or of any id of its chain, covers.
    pub fn of(verified: &Verified) -> Self {
        Revoked {
            subject: verified.subject.clone(),
            subject_epoch: verified.subject_epoch(),
            epoch: verified.epoch,
        }
    }

    /// Whether this entry covers `verified`, of the same subject, with a
    /// subject epoch and an epoch at most its own.
    pub fn covers(&self, verified: &Verified) -> bool {
        self.holds(&verified.subject, verified.subject_epoch(), verified.epoch)
    }

    /// Whether `other` covers every credential that this scope covers, by
    /// the comparison of [`Revoked::covers`].
    pub fn within(&self, other: &Revoked) -> bool {
        other.holds(&self.subject, self.subject_epoch, self.epoch)
    }

    /// Whether this scope holds a credential of `subject`, issued at
    /// `subject_epoch`, of the epoch `epoch`.
    fn holds(&self, subject: &str, subject_epoch: u64, epoch: u64) -> bool {
        self.subject == subject && subject_epoch <= self.subject_epoch && epoch <= self.epoch
    }
}

/// A credential whose signatures verified against an issuer key of the
/// trust set: the expensive half of the check, which a runtime keeps for
/// the credentials it sees again. [`Checker::authorize`] finishes the check
/// for each request.
#[derive(Clone)]
pub struct Verified {
    token: Biscuit,
    issuer: [u8; 32],
    chain: Vec<CredentialId>,
    subject: String,
    subject_epoch: i64,
    epoch: u64,
    /// The names of the predicates each check of each block reads, so that
    /// a failed check is named from the encoding.
    predicates: Vec<Vec<BTreeSet<String>>>,
}

impl Verified {
    /// The public key of the issuer that signed it.
    pub fn issuer(&self) -> [u8; 32] {
        self.issuer
    }

    /// The ids of its blocks, the issued one first; the last is the
    /// credential's id.
    pub fn chain(&self) -> &[CredentialId] {
        &self.chain
    }

    /// The credential's id.
    pub fn id(&self) -> &CredentialId {
        self.chain.last().expect("a credential has a block")
    }

    /// The subject its issuer named.
    pub fn subject(&self) -> &str {
        &self.subject
    }

    /// The subject epoch it was issued at, 0 for a credential without one.
    pub fn subject_epoch(&self) -> u64 {
        self.subject_epoch.unsigned_abs()
    }

    /// The epoch its issued block states, by the check of section 14.2 of
    /// the protocol, read from the block's encoding, the smallest if it
    /// states several, and the largest epoch if it states none.
    /// Attenuation can only lower it.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }
}

impl std::fmt::Debug for Verified {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Verified")
            .field("id", self.id())
            .finish_non_exhaustive()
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
    /// The credential, or one it was derived from, is revoked, by its id
    /// or by its subject's floor. A floor names the issued credential, the
    /// first id of the chain.
    #[error("credential {0} revoked")]
    Revoked(CredentialId),
    /// The trust set's revocation epoch has passed the credential's epoch.
    #[error("the credential's epoch is revoked")]
    Epoch,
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
    /// Checking took more facts or iterations than allowed.
    #[error("credential too costly to check")]
    Limits,
    /// Valid, but no policy rule allows the request.
    #[error("not permitted")]
    NotPermitted,
}

impl Refusal {
    /// The refusal's name, as in the test vectors: `too-large`, `malformed`,
    /// `unknown-issuer`, `bad-signature`, `issuer-revoked`, `revoked`,
    /// `epoch`, `peer`, `action`, `target`, `hint`, `restricted`, `limits`
    /// or `not-permitted`.
    pub fn name(&self) -> &'static str {
        match self {
            Refusal::TooLarge => "too-large",
            Refusal::Malformed => "malformed",
            Refusal::UnknownIssuer => "unknown-issuer",
            Refusal::BadSignature => "bad-signature",
            Refusal::IssuerRevoked => "issuer-revoked",
            Refusal::Revoked(_) => "revoked",
            Refusal::Epoch => "epoch",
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
/// The embedding program keeps one per root cluster and replaces its trust set
/// and policy when the identity service publishes new ones. The check reads
/// no clock.
#[derive(Clone, Debug)]
pub struct Checker {
    /// The trusted issuer keys, the revocations and the revocation epoch.
    pub trust: TrustSet,
    /// Who may do what.
    pub policy: Policy,
}

impl Checker {
    /// A checker of this trust set and policy.
    pub fn new(trust: TrustSet, policy: Policy) -> Self {
        Checker { trust, policy }
    }

    /// Checks `credential` for `request`: its signatures against the trust
    /// set, the revocations, its subject's floor and the revocation epoch,
    /// its restrictions, and the policy.
    pub fn check(&self, credential: &[u8], request: &Request) -> Result<Allowed, Refusal> {
        let verified = self.verify(credential)?;
        let allowed = self.authorize(&verified, request)?;
        if !self.permits(&allowed, request) {
            return Err(Refusal::NotPermitted);
        }
        Ok(allowed)
    }

    /// Checks `credential` for `request` as [`Checker::check`] does, but
    /// leaves out the policy: the credential is valid, and its own
    /// restrictions let the request through. Who the holder is decides the
    /// rest, by rules of the caller's choosing.
    pub fn authenticate(&self, credential: &[u8], request: &Request) -> Result<Allowed, Refusal> {
        self.authorize(&self.verify(credential)?, request)
    }

    /// The first steps of the check, which depend on the credential alone:
    /// its size and form, the issuer key that signed it, its signatures,
    /// who its subject is, and the revocations, its subject's floor among
    /// them. [`Checker::authorize`] finishes it.
    pub fn verify(&self, credential: &[u8]) -> Result<Verified, Refusal> {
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
        let read = blocks::read(credential).ok_or(Refusal::Malformed)?;
        let mut verified = Verified {
            token,
            issuer,
            chain: parsed.chain(),
            subject: String::new(),
            subject_epoch: 0,
            epoch: u64::MAX,
            predicates: read
                .iter()
                .map(|b| b.checks.iter().map(blocks::predicates).collect())
                .collect(),
        };
        self.keys(&verified)?;
        (verified.subject, verified.subject_epoch, verified.epoch) =
            holder(&verified.token, &read)?;
        self.ids(&verified)?;
        self.bounds(&verified)?;
        Ok(verified)
    }

    /// Whether the trust set still trusts the issuer of `verified`, revokes
    /// none of its ids, and refuses it neither by its subject's floor nor
    /// by its epoch.
    fn revocations(&self, verified: &Verified) -> Result<(), Refusal> {
        self.keys(verified)?;
        self.ids(verified)?;
        self.bounds(verified)
    }

    /// Whether the trust set still trusts the issuer of `verified`.
    fn keys(&self, verified: &Verified) -> Result<(), Refusal> {
        if self.trust.revoked_issuers.contains(&verified.issuer) {
            return Err(Refusal::IssuerRevoked);
        }
        if !self.trust.issuers.contains(&verified.issuer) {
            return Err(Refusal::UnknownIssuer);
        }
        Ok(())
    }

    /// Whether the trust set revokes an id of the chain of `verified` by
    /// an entry that covers it.
    fn ids(&self, verified: &Verified) -> Result<(), Refusal> {
        let revokes = |id: &&CredentialId| {
            self.trust
                .revoked
                .get(*id)
                .is_some_and(|entry| entry.covers(verified))
        };
        if let Some(revoked) = verified.chain.iter().find(revokes) {
            return Err(Refusal::Revoked(revoked.clone()));
        }
        Ok(())
    }

    /// Whether the trust set refuses `verified` neither by its subject's
    /// floor nor by its epoch, compared with the scope read from it, its
    /// subject, subject epoch and epoch, as [`TrustSet::refuses_all`]
    /// compares a revoked id's. A floor above its subject epoch revokes the
    /// issued credential, and so every credential derived from it. The
    /// checks of its blocks compare the epoch again, and attenuation may
    /// lower it, never raise it, since no block states the epoch the
    /// checks read.
    fn bounds(&self, verified: &Verified) -> Result<(), Refusal> {
        if self
            .trust
            .below_floor(&verified.subject, verified.subject_epoch())
        {
            return Err(Refusal::Revoked(verified.chain[0].clone()));
        }
        if self.trust.past(verified.epoch) {
            return Err(Refusal::Epoch);
        }
        Ok(())
    }

    /// The floor of the subject of `verified`, as a Datalog integer.
    fn floor_of(&self, verified: &Verified) -> i64 {
        crate::credential::epoch_term(self.trust.floor(&verified.subject))
    }

    /// Finishes the check of a credential that [`Checker::verify`]
    /// verified, for `request`, without the policy: the revocations again,
    /// since the trust set may have changed since, then the checks of every
    /// block against the request, the trust set's epoch and the subject's
    /// floor, and who the holder is.
    pub fn authorize(&self, verified: &Verified, request: &Request) -> Result<Allowed, Refusal> {
        self.revocations(verified)?;
        // The checks of every block, against the request's facts.
        let facts = request_facts(request, self.trust.epoch, self.floor_of(verified));
        let mut authorizer = AuthorizerBuilder::new()
            .code_with_params(&facts.source, facts.params, HashMap::new())
            .and_then(|b| b.policy("allow if true"))
            .map(|b| b.set_limits(checker_limits()))
            .and_then(|b| b.build(&verified.token))
            .map_err(|_| Refusal::Malformed)?;
        match authorizer.authorize() {
            Ok(_) => {}
            Err(Token::FailedLogic(Logic::Unauthorized { checks, .. }))
            | Err(Token::FailedLogic(Logic::NoMatchingPolicy { checks })) => {
                let refusal = checks
                    .iter()
                    .map(|c| classify(failed_predicates(verified, c)))
                    .min_by_key(rank)
                    .unwrap_or(Refusal::Restricted);
                return Err(refusal);
            }
            Err(Token::RunLimit(_)) => return Err(Refusal::Limits),
            Err(_) => return Err(Refusal::Malformed),
        }

        // Who the issuer says the holder is, by the subject read when the
        // credential was verified, and the groups.
        let groups: Vec<(String,)> = authorizer
            .query("g($g) <- group($g)")
            .map_err(query_refusal)?;
        let mut groups: Vec<String> = groups.into_iter().map(|(g,)| g).collect();
        groups.sort();
        Ok(Allowed {
            subject: verified.subject.clone(),
            groups,
            id: verified.id().clone(),
            issuer: verified.issuer,
        })
    }

    /// Whether a rule of the policy allows `request` by the holder that
    /// `allowed` names.
    pub fn permits(&self, allowed: &Allowed, request: &Request) -> bool {
        self.policy
            .allows(&allowed.subject, &allowed.groups, request)
    }
}

/// The checker's bounds on Datalog evaluation. They count facts, iterations
/// and steps, the last at the token library's default, so that every
/// runtime reaches the same answer. These counts take the place of the
/// library's wall-clock bound, which is set far beyond what any credential
/// within them and [`MAX_CREDENTIAL_SIZE`] needs, so that it never decides.
/// Hidden, and public only so that a test can authorize as another checker
/// would, within the same bounds, and no slow build runs out of time.
#[doc(hidden)]
pub fn checker_limits() -> AuthorizerLimits {
    AuthorizerLimits {
        max_facts: 1000,
        max_iterations: 100,
        max_time: Duration::from_secs(1 << 32),
        ..AuthorizerLimits::default()
    }
}

fn query_refusal(e: Token) -> Refusal {
    match e {
        Token::RunLimit(_) => Refusal::Limits,
        _ => Refusal::Malformed,
    }
}

/// Who the issuer of `token`, whose blocks are `read`, says the holder is,
/// by its subject, exactly one string, and its subject epoch, at most one
/// integer that is not negative, 0 if none, and the epoch its issued block
/// states. A credential is malformed, in this order, if a string of its
/// issued block holds a control character or a `"`, since the text the
/// token library prints of it, which signers read, would not read as what
/// it is; if any of its blocks states a request predicate, by a fact or a
/// rule, since only the checker states those, so that every check reads
/// them as the checker states them; and unless its issued block states
/// its holder as above. Only the issued block and its rules count, since
/// facts that a holder writes in a later block are not trusted. An issued
/// block that states a subject epoch holds the check that compares it with
/// the floor exactly once, so that checkers that predate floors refuse it,
/// and one that states none holds no such check.
fn holder(token: &Biscuit, read: &[blocks::Block]) -> Result<(String, i64, u64), Refusal> {
    let issued = &read[0];
    if issued.unplain().is_some() {
        return Err(Refusal::Malformed);
    }
    if read.iter().any(blocks::Block::states_request) {
        return Err(Refusal::Malformed);
    }
    let mut authorizer = AuthorizerBuilder::new()
        .set_limits(checker_limits())
        .build(token)
        .map_err(|_| Refusal::Malformed)?;
    let subjects: Vec<(String,)> = authorizer
        .query("s($s) <- subject($s)")
        .map_err(query_refusal)?;
    let [(subject,)] = <[(String,); 1]>::try_from(subjects).map_err(|_| Refusal::Malformed)?;
    let epochs: Vec<(i64,)> = authorizer
        .query("e($e) <- subject_epoch($e)")
        .map_err(query_refusal)?;
    let (epoch, checks) = match epochs[..] {
        [] => (0, 0),
        [(e,)] if e >= 0 => (e, 1),
        _ => return Err(Refusal::Malformed),
    };
    let floor_checks = issued
        .checks
        .iter()
        .filter(|c| blocks::is_floor_check(c))
        .count();
    if floor_checks != checks {
        return Err(Refusal::Malformed);
    }
    Ok((subject, epoch, issued_epoch(issued)))
}

/// The epoch the issued block `issued` states, by the checks of the form
/// `check if epoch($e), $e <= N` among its checks, read from its encoding,
/// the smallest if it states several, and the largest epoch if none. No
/// block states an epoch fact, so the trust set's epoch is the only one
/// these checks read, and the checker refuses the credential once that
/// passes this one. So it bounds the epoch the credential is valid until
/// from above, and a revocation that covers it covers the credential.
fn issued_epoch(issued: &blocks::Block) -> u64 {
    issued
        .checks
        .iter()
        .filter_map(blocks::epoch_bound)
        .min()
        .unwrap_or(u64::MAX)
}

/// The facts that describe a request, under the trust set's revocation
/// epoch and the floor of the credential's subject, each of the predicate
/// of [`blocks::PREDICATES`] named for what it states.
fn request_facts(request: &Request, epoch: u64, floor: i64) -> Code {
    // The names come from the predicates that every block is read
    // against, each by its field, so the checker states no predicate a
    // block may also state.
    let p = &blocks::PREDICATES;
    let mut code = Code::default();
    let fact = |code: &mut Code, predicate: &str, term: Term| {
        let t = code.param(term);
        code.source.push_str(&format!("{predicate}({t});\n"));
    };
    fact(
        &mut code,
        p.epoch,
        Term::Integer(crate::credential::epoch_term(epoch)),
    );
    fact(&mut code, p.floor, Term::Integer(floor));
    for action in request.actions() {
        fact(&mut code, p.action, Term::Str(action.as_str().into()));
    }
    fact(&mut code, p.service, Term::Str(request.service().into()));
    fact(&mut code, p.name, Term::Str(request.full_name()));
    if let Some(hint) = request.hint() {
        fact(&mut code, p.hint, Term::Str(hint.as_str().into()));
    }
    if let Some(peer) = request.peer() {
        fact(&mut code, p.peer, Term::Bytes(peer.to_vec()));
    }
    code
}

/// The names of the predicates that the failed check `check` reads, from
/// the encoding of its block. The checker's own checks read none.
fn failed_predicates<'a>(
    verified: &'a Verified,
    check: &biscuit_auth::error::FailedCheck,
) -> Option<&'a BTreeSet<String>> {
    match check {
        biscuit_auth::error::FailedCheck::Block(b) => verified
            .predicates
            .get(b.block_id as usize)?
            .get(b.check_id as usize),
        biscuit_auth::error::FailedCheck::Authorizer(_) => None,
    }
}

/// Names a failed check by the request predicates it reads.
pub(crate) fn classify(predicates: Option<&BTreeSet<String>>) -> Refusal {
    let request: BTreeSet<&str> = predicates
        .into_iter()
        .flatten()
        .map(String::as_str)
        .filter(|p| blocks::REQUEST.contains(p))
        .collect();
    let only = |set: &[&str]| !request.is_empty() && request.iter().all(|p| set.contains(p));
    let p = &blocks::PREDICATES;
    if only(&[p.epoch]) {
        Refusal::Epoch
    } else if only(&[p.peer]) {
        Refusal::Peer
    } else if only(&[p.action]) {
        Refusal::Action
    } else if only(&[p.service, p.name]) {
        Refusal::Target
    } else if only(&[p.hint]) {
        Refusal::Hint
    } else {
        Refusal::Restricted
    }
}

fn rank(r: &Refusal) -> usize {
    match r {
        Refusal::Epoch => 0,
        Refusal::Peer => 1,
        Refusal::Action => 2,
        Refusal::Target => 3,
        Refusal::Hint => 4,
        _ => 5,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use biscuit_auth::builder::Check;

    /// The refusal a failed check of this Datalog gives.
    fn classify(code: &str) -> Refusal {
        let check = Check::try_from(code).unwrap();
        super::classify(Some(&blocks::predicates(&check)))
    }

    #[test]
    fn names_a_failed_check_by_its_predicates() {
        let check = Check::try_from(r#"check if name($n), $n.starts_with("a(b") or service("x(")"#)
            .unwrap();
        assert_eq!(
            blocks::predicates(&check),
            BTreeSet::from(["name".to_owned(), "service".to_owned()])
        );
        assert_eq!(classify("check if epoch($e), $e <= 7"), Refusal::Epoch);
        // No checker states a time: a check that reads one is foreign.
        assert_eq!(
            classify("check if time($t), $t < 2026-12-15T00:00:00Z"),
            Refusal::Restricted
        );
        assert_eq!(
            classify(r#"check if service("a") or name("a")"#),
            Refusal::Target
        );
        assert_eq!(classify("check if name($x), false"), Refusal::Target);
        assert_eq!(classify(r#"check if hint("read-only")"#), Refusal::Hint);
        assert_eq!(classify(r#"check if right("x")"#), Refusal::Restricted);
        assert_eq!(
            classify(r#"check if epoch($e), hint("x")"#),
            Refusal::Restricted
        );
        assert_eq!(classify("check if false"), Refusal::Restricted);
        assert_eq!(super::classify(None), Refusal::Restricted);
    }

    #[test]
    fn the_checker_states_the_request_predicates_only() {
        let stated = |request: &Request| -> BTreeSet<String> {
            request_facts(request, 7, 0)
                .source
                .lines()
                .filter_map(|line| Some(line.split_once('(')?.0.to_owned()))
                .collect()
        };
        let request = BTreeSet::from(blocks::REQUEST.map(str::to_owned));
        let call = Request::call("org.x.kv", "store.get", crate::CallHint::ReadOnly);
        assert_eq!(stated(&call.clone().with_peer([1; 32])), request);
        for other in [
            call,
            Request::manage("org.x.kv"),
            Request::grant("org.x.kv", Some("store.get")),
            Request::admit("org.x.kv").with_peer([1; 32]),
            Request::connect("org.x.kv").with_peer([1; 32]),
        ] {
            assert!(stated(&other).is_subset(&request), "{other:?}");
        }
    }

    #[test]
    fn reads_the_epoch_and_floor_checks_by_their_form() {
        let check = |code: &str| Check::try_from(code).unwrap();
        assert_eq!(
            blocks::epoch_bound(&check("check if epoch($e), $e <= 9")),
            Some(9)
        );
        assert_eq!(
            blocks::epoch_bound(&check("check if epoch($x), $x <= 3")),
            Some(3)
        );
        for other in [
            "check if epoch($e), $e < 9",
            "check if epoch($e), $e <= 9 or false",
            "check if epoch($e), time($t), $e <= 9",
            "check all epoch($e), $e <= 9",
            "check if epoch($e), $e <= 9 trusting previous",
        ] {
            assert_eq!(blocks::epoch_bound(&check(other)), None, "{other}");
        }
        assert!(blocks::is_floor_check(&check(
            "check if floor($f), subject_epoch($e), $f <= $e"
        )));
        assert!(blocks::is_floor_check(&check(
            "check if floor($a), subject_epoch($b), $a <= $b"
        )));
        for other in [
            "check if floor($f), subject_epoch($e), $e <= $f",
            "check if floor($f), subject_epoch($f), $f <= $f",
            "check if floor($f), $f <= 5",
            "check if subject_epoch($e), floor($f), $f <= $e",
        ] {
            assert!(!blocks::is_floor_check(&check(other)), "{other}");
        }
    }
}
