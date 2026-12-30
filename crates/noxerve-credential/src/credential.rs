//! Issuing and attenuating credentials.

use std::collections::{BTreeSet, HashMap};
use std::fmt;

use biscuit_auth::builder::{Algorithm, BlockBuilder, Check, Convert, Term};
use biscuit_auth::datalog::SymbolTable;
use biscuit_auth::public_keys::PublicKeys;
use biscuit_auth::{Biscuit, PrivateKey, UnverifiedBiscuit};
use noxerve_machine::Hex;

use crate::target::Form;
use crate::{Action, CallHint, Error, Target};

/// The root key id of credentials signed by an issuer key: the first four
/// bytes of the 32-byte Ed25519 public key, read as a big-endian integer.
pub fn key_id(public_key: &[u8; 32]) -> u32 {
    u32::from_be_bytes([public_key[0], public_key[1], public_key[2], public_key[3]])
}

/// The check that an issued block holds with its subject epoch. It passes
/// only where the checker states the subject's floor, which checkers that
/// predate floors do not.
pub(crate) const FLOOR_CHECK: &str = "check if floor($f), subject_epoch($e), $f <= $e";

/// The largest subject epoch a credential states, the largest Datalog
/// integer. A trust set's floors stay within it too.
pub const MAX_SUBJECT_EPOCH: u64 = i64::MAX as u64;

/// A revocation epoch as a Datalog integer, which is signed 64-bit: epochs
/// beyond its range count as its largest value.
pub(crate) fn epoch_term(epoch: u64) -> i64 {
    i64::try_from(epoch).unwrap_or(i64::MAX)
}

/// An Ed25519 signing key. The root cluster's trust set names each public key
/// in one role: an issuer key signs credentials (this crate); a publisher
/// key signs packages, and a revocation key signs package revocation lists
/// (`noxerve-pkg`). A key is trusted only in the roles it is listed in.
pub struct SigningKey(PrivateKey);

/// An issuer's signing key. Its public key goes in the trust set.
pub type IssuerKey = SigningKey;

impl SigningKey {
    /// A fresh key from the operating system's secure random source.
    pub fn generate() -> Self {
        SigningKey(PrivateKey::new_with_algorithm(Algorithm::Ed25519))
    }

    /// The key with this 32-byte Ed25519 secret (the RFC 8032 seed).
    pub fn from_seed(seed: &[u8; 32]) -> Self {
        SigningKey(PrivateKey::from_bytes(seed, Algorithm::Ed25519).expect("32 bytes"))
    }

    /// Reads an Ed25519 key from a PKCS#8 document in DER form, such as a
    /// peer key file.
    pub fn from_pkcs8_der(der: &[u8]) -> Result<Self, Error> {
        PrivateKey::from_private_key_der_with_algorithm(der, Algorithm::Ed25519)
            .map(SigningKey)
            .map_err(|e| Error::Format(e.to_string()))
    }

    /// Reads an Ed25519 key from a PKCS#8 document in PEM form
    /// (`-----BEGIN PRIVATE KEY-----`), as [`SigningKey::to_pkcs8_pem`]
    /// writes it.
    pub fn from_pkcs8_pem(pem: &str) -> Result<Self, Error> {
        PrivateKey::from_private_key_pem_with_algorithm(pem, Algorithm::Ed25519)
            .map(SigningKey)
            .map_err(|e| Error::Format(e.to_string()))
    }

    /// The key as a PKCS#8 v2 document in DER form, with the public key. It
    /// holds the secret, and whoever reads it can sign.
    pub fn to_pkcs8_der(&self) -> zeroize::Zeroizing<Vec<u8>> {
        self.0
            .to_private_key_der()
            .expect("an Ed25519 key encodes as PKCS#8")
    }

    /// The key as a PKCS#8 document in PEM form, for a key file. It holds
    /// the secret: whoever reads it can sign.
    pub fn to_pkcs8_pem(&self) -> String {
        self.0
            .to_private_key_pem()
            .expect("an Ed25519 key encodes as PKCS#8")
            .to_string()
    }

    /// The 32-byte Ed25519 public key.
    pub fn public_key(&self) -> [u8; 32] {
        self.0
            .public()
            .to_bytes()
            .try_into()
            .expect("an Ed25519 public key is 32 bytes")
    }

    /// The 32-byte Ed25519 secret (the RFC 8032 seed).
    pub(crate) fn seed(&self) -> zeroize::Zeroizing<Vec<u8>> {
        self.0.to_bytes()
    }

    /// The pure Ed25519 signature (RFC 8032, section 5.1.6) of `message`.
    /// Signatures are deterministic: the same key and message give the same
    /// bytes.
    pub fn sign(&self, message: &[u8]) -> [u8; 64] {
        let signature = self.0.sign(message).expect("Ed25519 signing does not fail");
        signature
            .to_bytes()
            .try_into()
            .expect("an Ed25519 signature is 64 bytes")
    }
}

impl fmt::Debug for SigningKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SigningKey")
            .field("public_key", &Hex(&self.public_key()))
            .finish_non_exhaustive()
    }
}

/// Whether `signature` is a valid Ed25519 signature of `message` by
/// `public_key`, under the strict rules of the protocol (section 2.1). The
/// signature's `S` must be below the group order, neither the public key
/// nor the signature's `R` may be a point of small order, and `R` must
/// equal the encoding of `[S]B - [k]A`. So one signature cannot verify for
/// several messages or keys. The links' certificates and hellos, package
/// signatures and threshold signatures are checked with it.
///
/// The small-order checks matter. For a public key of small order, `R` of
/// small order and `S = 0` pass the plain RFC 8032 check for about one
/// message in four, with no private key at all, so such a key would
/// complete a handshake as a peer that nobody holds.
pub fn verify_signature(public_key: &[u8; 32], message: &[u8], signature: &[u8; 64]) -> bool {
    let Ok(key) = biscuit_auth::PublicKey::from_bytes(public_key, Algorithm::Ed25519) else {
        return false;
    };
    let Ok(signature) = biscuit_auth::Signature::from_bytes(signature) else {
        return false;
    };
    key.verify_signature(message, &signature).is_ok()
}

/// A credential id: the revocation identifier of a credential's last block,
/// which for Ed25519 is that block's 64-byte signature.
///
/// Revoking it refuses the credential and every credential derived from it,
/// but not the credential it was derived from.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CredentialId(pub Vec<u8>);

impl fmt::Display for CredentialId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        Hex(&self.0).fmt(f)
    }
}

impl fmt::Debug for CredentialId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "CredentialId({self})")
    }
}

/// One action, paired with the targets it may be asked on.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Grant {
    /// The action. `read` allows read-only calls.
    pub action: Action,
    /// The targets of the action. An empty set allows nothing.
    pub targets: BTreeSet<Target>,
}

impl Grant {
    /// Whether the grant covers `request`, whose full name is `full`.
    fn covers(&self, request: &crate::Request, full: &str) -> bool {
        request.actions().contains(&self.action)
            && self
                .targets
                .iter()
                .any(|t| t.matches(request.service(), full))
    }
}

/// Limits on what a credential allows. Each field that is set narrows it;
/// a field that is not set leaves it as it is. An empty set allows nothing.
///
/// `actions` and `targets` are checked apart, so together they are their
/// product, every action on every target. A credential that allows one
/// action on some targets and another on others, such as a worker's
/// `admit` of its own service and `connect` of those it calls, pairs each
/// action with its own targets in `grants`.
///
/// The issuer can set restrictions when it issues a credential, and any
/// holder can add more by attenuating it. A request must pass the
/// restrictions of every block.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Restrictions {
    /// Valid only until the trust set's revocation epoch passes this one:
    /// while the trust set's epoch is at most this.
    pub epoch: Option<u64>,
    /// Only for requests from these peer IDs (section 2.2 of the protocol).
    pub peers: Option<BTreeSet<[u8; 32]>>,
    /// Only for these actions. `read` allows read-only calls.
    pub actions: Option<BTreeSet<Action>>,
    /// Only for requests that one of these patterns matches.
    pub targets: Option<BTreeSet<Target>>,
    /// Only for requests that one of these grants covers, by its action on
    /// one of its own targets.
    pub grants: Option<BTreeSet<Grant>>,
    /// Only for calls of functions with one of these hints.
    pub hints: Option<BTreeSet<CallHint>>,
}

impl Restrictions {
    /// No restriction.
    pub fn none() -> Self {
        Self::default()
    }

    /// Valid only while the trust set's revocation epoch is at most
    /// `epoch`.
    pub fn epoch(mut self, epoch: u64) -> Self {
        self.epoch = Some(epoch);
        self
    }

    /// Only from these peers.
    pub fn peers(mut self, peers: impl IntoIterator<Item = [u8; 32]>) -> Self {
        self.peers = Some(peers.into_iter().collect());
        self
    }

    /// Only these actions.
    pub fn actions(mut self, actions: impl IntoIterator<Item = Action>) -> Self {
        self.actions = Some(actions.into_iter().collect());
        self
    }

    /// Only these targets.
    pub fn targets(mut self, targets: impl IntoIterator<Item = Target>) -> Self {
        self.targets = Some(targets.into_iter().collect());
        self
    }

    /// Allows `action` on `targets`, besides any other grant, and on no
    /// other target, unlike [`actions`](Self::actions) and
    /// [`targets`](Self::targets), whose product allows each of their
    /// actions on each of their targets.
    pub fn grant(mut self, action: Action, targets: impl IntoIterator<Item = Target>) -> Self {
        let targets = targets.into_iter().collect();
        self.grants
            .get_or_insert_default()
            .insert(Grant { action, targets });
        self
    }

    /// Only calls with these hints.
    pub fn hints(mut self, hints: impl IntoIterator<Item = CallHint>) -> Self {
        self.hints = Some(hints.into_iter().collect());
        self
    }

    /// Only read-only calls.
    pub fn read_only(self) -> Self {
        self.actions([Action::Read])
    }

    /// Whether these restrictions alone let `request` through under the
    /// trust set's revocation epoch `epoch`. This is what the block's
    /// Datalog checks compute; the checker runs those.
    pub fn permits(&self, request: &crate::Request, epoch: u64) -> bool {
        let full = request.full_name();
        self.epoch
            .is_none_or(|e| epoch_term(epoch) <= epoch_term(e))
            && self
                .peers
                .as_ref()
                .is_none_or(|p| request.peer().is_some_and(|x| p.contains(x)))
            && self
                .actions
                .as_ref()
                .is_none_or(|a| request.actions().iter().any(|x| a.contains(x)))
            && self
                .targets
                .as_ref()
                .is_none_or(|t| t.iter().any(|t| t.matches(request.service(), &full)))
            && self
                .grants
                .as_ref()
                .is_none_or(|g| g.iter().any(|g| g.covers(request, &full)))
            && self
                .hints
                .as_ref()
                .is_none_or(|h| request.hint().is_some_and(|x| h.contains(&x)))
    }
}

/// What an issuer says about a credential's holder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Claims {
    /// Who the holder is: a user, a machine or an AI tool, or for a
    /// worker's admission credential the worker.
    pub subject: String,
    /// The user groups the holder is in.
    pub groups: BTreeSet<String>,
    /// The revocation epoch the credential belongs to: it is valid until
    /// the trust set's epoch passes this one. An issuer gives the trust
    /// set's current epoch, so that the next raise revokes it.
    pub epoch: u64,
    /// The subject epoch, the value of the subject's counter that the
    /// credential was issued at. It is valid while it is at least the
    /// subject's floor in the trust set, so that raising the floor revokes
    /// every credential of the subject issued below it, and no other
    /// subject's. An issuer raises the counter on every change of the
    /// subject's account, one counter for the subject under every issuer
    /// key. At most [`MAX_SUBJECT_EPOCH`]. Without one, the credential
    /// counts as issued at 0, and checkers that predate floors still accept
    /// it.
    pub subject_epoch: Option<u64>,
    /// When it was issued, in seconds since the Unix epoch, for people
    /// only: no check reads it.
    pub issued: Option<u64>,
    /// Further limits.
    pub restrictions: Restrictions,
}

impl Claims {
    /// Claims for `subject`, valid until the trust set's revocation epoch
    /// passes `epoch`, with no groups and no restrictions.
    pub fn new(subject: &str, epoch: u64) -> Self {
        Claims {
            subject: subject.to_owned(),
            groups: BTreeSet::new(),
            epoch,
            subject_epoch: None,
            issued: None,
            restrictions: Restrictions::none(),
        }
    }

    /// The same claims issued at the subject epoch `epoch`. The credential
    /// states it as `subject_epoch(epoch)`, and is valid while it is at
    /// least the subject's floor. Checkers that predate floors refuse it,
    /// and an epoch above [`MAX_SUBJECT_EPOCH`] is refused at issue.
    pub fn subject_epoch(mut self, epoch: u64) -> Self {
        self.subject_epoch = Some(epoch);
        self
    }

    /// The same claims with the date of issue, for people: the credential
    /// states it as `issued(date)`, and no check reads it.
    pub fn issued(mut self, time: u64) -> Self {
        self.issued = Some(time);
        self
    }

    /// The same claims with the holder in these groups.
    pub fn groups<S: AsRef<str>>(mut self, groups: impl IntoIterator<Item = S>) -> Self {
        self.groups = groups.into_iter().map(|g| g.as_ref().to_owned()).collect();
        self
    }

    /// The same claims with these restrictions.
    pub fn restrictions(mut self, restrictions: Restrictions) -> Self {
        self.restrictions = restrictions;
        self
    }
}

/// Datalog source with its parameters, so that no value is ever spliced
/// into the source text.
#[derive(Default)]
pub(crate) struct Code {
    pub(crate) source: String,
    pub(crate) params: HashMap<String, Term>,
}

impl Code {
    pub(crate) fn param(&mut self, term: Term) -> String {
        let name = format!("p{}", self.params.len());
        self.params.insert(name.clone(), term);
        format!("{{{name}}}")
    }

    fn line(&mut self, line: String) {
        self.source.push_str(&line);
        self.source.push_str(";\n");
    }

    /// `check if a or b or ...`; with no alternative, a check on
    /// `predicate` that never holds.
    fn check_any(&mut self, predicate: &str, alternatives: Vec<String>) {
        if alternatives.is_empty() {
            self.line(format!("check if {predicate}($x), false"));
        } else {
            self.line(format!("check if {}", alternatives.join(" or ")));
        }
    }

    fn epoch(&mut self, epoch: u64) {
        let p = self.param(Term::Integer(epoch_term(epoch)));
        self.line(format!("check if epoch($e), $e <= {p}"));
    }

    /// The subject epoch, and the check that compares it with the floor
    /// the checker states. A checker that predates floors states none, so
    /// the check fails there and the credential is refused.
    fn subject_epoch(&mut self, epoch: u64) {
        let p = self.param(Term::Integer(epoch_term(epoch)));
        self.line(format!("subject_epoch({p})"));
        self.line(FLOOR_CHECK.into());
    }

    fn restrictions(&mut self, r: &Restrictions) {
        if let Some(epoch) = r.epoch {
            self.epoch(epoch);
        }
        if let Some(peers) = &r.peers {
            let alts = peers
                .iter()
                .map(|p| format!("peer({})", self.param(Term::Bytes(p.to_vec()))))
                .collect();
            self.check_any("peer", alts);
        }
        if let Some(actions) = &r.actions {
            let alts = actions
                .iter()
                .map(|a| format!("action({})", self.param(Term::Str(a.as_str().into()))))
                .collect();
            self.check_any("action", alts);
        }
        if let Some(targets) = &r.targets
            && !targets.iter().any(|t| t.form() == Form::Any)
        {
            let mut alts = Vec::new();
            for t in targets {
                alts.extend(self.target(t));
            }
            self.check_any("name", alts);
        }
        if let Some(grants) = &r.grants {
            let mut alts = Vec::new();
            for grant in grants {
                let a = self.param(Term::Str(grant.action.as_str().into()));
                let action = format!("action({a})");
                let targets: Vec<&Target> = grant.targets.iter().collect();
                if targets.iter().any(|t| t.form() == Form::Any) {
                    alts.push(action);
                    continue;
                }
                for t in targets {
                    alts.extend(self.target(t).into_iter().map(|x| format!("{action}, {x}")));
                }
            }
            self.check_any("action", alts);
        }
        if let Some(hints) = &r.hints {
            let alts = hints
                .iter()
                .map(|h| format!("hint({})", self.param(Term::Str(h.as_str().into()))))
                .collect();
            self.check_any("hint", alts);
        }
    }

    /// The alternatives that one target pattern gives a check, none for
    /// `*`.
    fn target(&mut self, t: &Target) -> Vec<String> {
        match t.form() {
            Form::Any => Vec::new(),
            Form::Exact(name) => vec![
                format!("service({})", self.param(Term::Str(name.into()))),
                format!("name({})", self.param(Term::Str(name.into()))),
            ],
            Form::Prefix(prefix) => {
                let p = self.param(Term::Str(prefix.into()));
                vec![format!("name($n), $n.starts_with({p})")]
            }
        }
    }

    /// The block that [`Credential::attenuate`] adds with `restrictions`.
    fn attenuation(restrictions: &Restrictions) -> Result<BlockBuilder, Error> {
        let mut code = Code::default();
        code.restrictions(restrictions);
        code.block()
    }

    /// The checks of that block as [`crate::blocks::read`] reads them back
    /// from a token's encoding, in Datalog's own form with their parameters
    /// in place, with no token built and nothing signed. They are what the
    /// token library writes of the block's checks, read back as it reads
    /// them.
    fn attenuation_checks(restrictions: &Restrictions) -> Option<Vec<Check>> {
        let mut symbols = SymbolTable::new();
        Code::attenuation(restrictions)
            .ok()?
            .checks
            .iter()
            .map(|check| Check::convert_from(&check.convert(&mut symbols), &symbols).ok())
            .collect()
    }

    fn block(self) -> Result<BlockBuilder, Error> {
        BlockBuilder::new()
            .code_with_params(&self.source, self.params, HashMap::new())
            .map_err(|e| Error::Format(e.to_string()))
    }
}

/// A caller credential: a Biscuit token whose authority block an issuer
/// signed, followed by any attenuation blocks its holders added.
///
/// Parsing a credential does not check it; [`crate::Checker::check`] does.
#[derive(Clone)]
pub struct Credential(UnverifiedBiscuit);

impl Credential {
    /// Issues a credential, signed by `issuer`.
    pub fn issue(issuer: &IssuerKey, claims: &Claims) -> Result<Self, Error> {
        Self::issue_with(
            issuer,
            claims,
            &PrivateKey::new_with_algorithm(Algorithm::Ed25519),
        )
    }

    /// Issues a credential whose next key (the key that signs the first
    /// attenuation block) is the Ed25519 key with secret `next_key`. Only
    /// for reproducible test vectors: [`Credential::issue`] draws a fresh
    /// one.
    pub fn issue_with_next_key(
        issuer: &IssuerKey,
        claims: &Claims,
        next_key: &[u8; 32],
    ) -> Result<Self, Error> {
        let next = PrivateKey::from_bytes(next_key, Algorithm::Ed25519).expect("32 bytes");
        Self::issue_with(issuer, claims, &next)
    }

    fn issue_with(issuer: &IssuerKey, claims: &Claims, next: &PrivateKey) -> Result<Self, Error> {
        let bytes = Self::build(&issuer.0, &issuer.public_key(), claims, next)?;
        Self::from_bytes(&bytes)
    }

    /// The bytes of a credential for `claims`, whose authority block
    /// `signer` signs for the issuer key `issuer`.
    pub(crate) fn build<RK: biscuit_auth::Sign>(
        signer: &RK,
        issuer: &[u8; 32],
        claims: &Claims,
        next: &PrivateKey,
    ) -> Result<Vec<u8>, Error> {
        let mut names = std::iter::once(&claims.subject).chain(&claims.groups);
        if let Some(bad) = names.find(|n| n.is_empty()) {
            return Err(Error::InvalidName(bad.clone()));
        }
        if let Some(epoch) = claims.subject_epoch.filter(|e| *e > MAX_SUBJECT_EPOCH) {
            return Err(Error::SubjectEpoch(epoch));
        }
        let mut code = Code::default();
        let s = code.param(Term::Str(claims.subject.clone()));
        code.line(format!("subject({s})"));
        for g in &claims.groups {
            let g = code.param(Term::Str(g.clone()));
            code.line(format!("group({g})"));
        }
        if let Some(time) = claims.issued {
            let t = code.param(Term::Date(time));
            code.line(format!("issued({t})"));
        }
        code.epoch(claims.epoch);
        if let Some(epoch) = claims.subject_epoch {
            code.subject_epoch(epoch);
        }
        code.restrictions(&claims.restrictions);
        let token = Biscuit::builder()
            .merge(code.block()?)
            .root_key_id(key_id(issuer))
            .build_with_key_pair(signer, SymbolTable::default(), next)
            .map_err(|e| Error::Format(e.to_string()))?;
        let bytes = token.to_vec().map_err(|e| Error::Format(e.to_string()))?;
        // No string of the issued block, a name, a target or any other,
        // holds a control character or a `"`, so that the text the token
        // library prints of it, which signers read, reads as what it is.
        // A checker refuses such a block as malformed, by the same rule.
        let blocks = crate::blocks::read(&bytes)
            .ok_or_else(|| Error::Format("the issued block cannot be read".into()))?;
        if let Some(bad) = blocks[0].unplain() {
            return Err(Error::InvalidName(bad.clone()));
        }
        Ok(bytes)
    }

    /// Parses a credential without checking it, for example to attenuate it.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, Error> {
        UnverifiedBiscuit::from(bytes)
            .map(Credential)
            .map_err(|e| Error::Format(e.to_string()))
    }

    /// The credential's bytes: what a caller sends.
    pub fn to_bytes(&self) -> Vec<u8> {
        self.0.to_vec().expect("a parsed credential serializes")
    }

    /// A weaker credential: this one with `restrictions` added. Any holder
    /// can do this, offline. The result allows at most what this one allows.
    pub fn attenuate(&self, restrictions: &Restrictions) -> Result<Self, Error> {
        self.attenuate_with(
            restrictions,
            &PrivateKey::new_with_algorithm(Algorithm::Ed25519),
        )
    }

    /// [`Credential::attenuate`] with a given next key, for reproducible test
    /// vectors only.
    pub fn attenuate_with_next_key(
        &self,
        restrictions: &Restrictions,
        next_key: &[u8; 32],
    ) -> Result<Self, Error> {
        let next = PrivateKey::from_bytes(next_key, Algorithm::Ed25519).expect("32 bytes");
        self.attenuate_with(restrictions, &next)
    }

    fn attenuate_with(
        &self,
        restrictions: &Restrictions,
        next: &PrivateKey,
    ) -> Result<Self, Error> {
        self.0
            .append_with_key(next, Code::attenuation(restrictions)?)
            .map(Credential)
            .map_err(|e| Error::Format(e.to_string()))
    }

    /// The credential's id: the revocation identifier of its last block.
    pub fn id(&self) -> CredentialId {
        self.chain().pop().expect("a credential has a block")
    }

    /// The ids of this credential and of every credential it was derived
    /// from, the issued one first.
    pub fn chain(&self) -> Vec<CredentialId> {
        let mut ids = self.0.revocation_identifiers();
        ids.truncate(self.blocks());
        ids.into_iter().map(CredentialId).collect()
    }

    /// The number of blocks: 1 for an issued credential, plus one per
    /// attenuation.
    pub fn blocks(&self) -> usize {
        self.0.block_count()
    }

    /// The root key id, naming the issuer key that signed it.
    pub fn key_id(&self) -> Option<u32> {
        self.0.root_key_id()
    }

    /// The Datalog source of block `index`, for inspection.
    pub fn block_source(&self, index: usize) -> Option<String> {
        self.0.print_block_source(index).ok()
    }

    /// What block `index` holds beyond plain Datalog, or `None` if the
    /// credential has no such block. Blocks that this crate issues and
    /// attenuates hold none of it, but any holder can append a block that
    /// does, and the check accepts it as Biscuit version 3 defines it. A
    /// service that allows only plain blocks reads this before it trusts a
    /// credential, with no need to read Biscuit's encoding itself.
    ///
    /// A block whose encoding this crate cannot read counts as having trust
    /// scopes, so that a service that refuses them refuses it too.
    pub fn block_features(&self, index: usize) -> Option<BlockFeatures> {
        self.features(index, self.0.to_vec().ok().as_deref())
    }

    /// [`Credential::block_features`] of block `index`, with `token` the
    /// credential's bytes if it serializes, so that a caller that reads
    /// several blocks serializes it once.
    fn features(&self, index: usize, token: Option<&[u8]>) -> Option<BlockFeatures> {
        let public_keys = self.0.block_public_keys(index).ok()? != PublicKeys::default();
        let external_signature = self.0.block_external_key(index).ok()?.is_some();
        let trust_scopes = token
            .and_then(|token| crate::blocks::has_trust_scopes(token, index))
            .unwrap_or(true);
        Some(BlockFeatures {
            trust_scopes,
            public_keys,
            external_signature,
        })
    }

    /// Whether the credential is narrowed to `restrictions`, which it is
    /// if one of the blocks after the issued one is the block that
    /// [`Credential::attenuate`] adds with them. Every block's checks must
    /// pass, so a credential that the checker accepts and that is narrowed
    /// to `restrictions` allows at most what they allow, whatever its other
    /// blocks hold. A service that hands out or accepts a credential for
    /// one use reads this, with no need to read Biscuit's encoding itself.
    ///
    /// The block must hold exactly the checks that `attenuate` writes, in
    /// its order, read from Biscuit's encoding as the checker reads them,
    /// never from the text the token library prints, which writes strings
    /// as they are. It must hold no fact and no rule, and none of what
    /// [`Credential::block_features`] reports, so that it trusts only the
    /// blocks Biscuit trusts by default, and it must add no string to the
    /// token's symbols twice. A block that allows the same requests written
    /// otherwise does not count.
    ///
    /// The guarantee is for credentials that the checker accepts. Like the
    /// checker, this reads no credential longer than
    /// [`MAX_CREDENTIAL_SIZE`](crate::MAX_CREDENTIAL_SIZE) or with more
    /// than [`MAX_BLOCKS`](crate::MAX_BLOCKS) blocks, and such a credential
    /// is narrowed to nothing.
    pub fn narrowed_to(&self, restrictions: &Restrictions) -> bool {
        let Ok(token) = self.0.to_vec() else {
            return false;
        };
        if token.len() > crate::MAX_CREDENTIAL_SIZE || self.blocks() > crate::MAX_BLOCKS {
            return false;
        }
        let Some(expected) = Code::attenuation_checks(restrictions) else {
            return false;
        };
        // Whether block `index` trusts only what Biscuit trusts by default.
        let plain = |index| {
            self.features(index, Some(token.as_slice()))
                .is_some_and(|f| !f.any())
        };
        crate::blocks::read(&token).is_some_and(|blocks| {
            blocks.iter().enumerate().skip(1).any(|(index, block)| {
                block.stated.is_empty()
                    && !block.repeats()
                    && block.checks == expected
                    && plain(index)
            })
        })
    }

    pub(crate) fn token(&self) -> &UnverifiedBiscuit {
        &self.0
    }
}

/// What a credential block holds beyond plain Datalog. These are the parts
/// of Biscuit version 3 that let a block trust facts from blocks other than
/// the authority block and its own. [`Credential::block_features`] reads them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct BlockFeatures {
    /// A trust scope, such as `trusting previous` or `trusting` a public
    /// key, on the block itself or on one of its rules or checks.
    pub trust_scopes: bool,
    /// Public keys in the block's own key table. Only scopes that trust a
    /// key put one there.
    pub public_keys: bool,
    /// An external signature, which makes it a third-party block, whose
    /// contents a key outside the credential's chain signed.
    pub external_signature: bool,
}

impl BlockFeatures {
    /// Whether the block holds any of them.
    pub fn any(&self) -> bool {
        self.trust_scopes || self.public_keys || self.external_signature
    }
}

impl fmt::Debug for Credential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Credential")
            .field("id", &self.id())
            .field("blocks", &self.blocks())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use biscuit_auth::builder::{Binary, CheckKind, Op, Unary};

    use super::*;

    #[test]
    fn restrictions_are_written_as_checks_that_only_narrow() {
        // A check that negates, or a `reject if`, would hold for more
        // requests if a string of the block were read as another, so the
        // block that attenuation writes has neither.
        let t = |p: &str| Target::parse(p).unwrap();
        let none = Restrictions::none;
        let every = [
            none(),
            none().epoch(3),
            none().peers([[1; 32], [2; 32]]),
            none().peers([]),
            none().actions([Action::Read, Action::Call]),
            none().actions([]),
            none().targets([t("org.x.kv"), t("org.y.*")]),
            none().targets([Target::any()]),
            none().targets([]),
            none()
                .grant(Action::Admit, [t("org.x.kv"), t("org.z.*")])
                .grant(Action::Connect, [Target::any()]),
            Restrictions {
                grants: Some(BTreeSet::new()),
                ..none()
            },
            none().hints([CallHint::ReadOnly, CallHint::Plain]),
            none().hints([]),
            none()
                .epoch(3)
                .peers([[1; 32]])
                .read_only()
                .targets([t("org.x.*")])
                .grant(Action::Call, [t("org.x.kv")])
                .hints([CallHint::ReadOnly]),
        ];
        for r in every {
            let block = Code::attenuation(&r).unwrap();
            assert!(block.facts.is_empty() && block.rules.is_empty(), "{r:?}");
            assert!(block.scopes.is_empty(), "{r:?}");
            let checks = Code::attenuation_checks(&r).unwrap();
            assert_eq!(checks.len(), block.checks.len(), "{r:?}");
            for check in &checks {
                assert_eq!(check.kind, CheckKind::One, "{r:?}");
                for query in &check.queries {
                    assert!(query.scopes.is_empty(), "{r:?}");
                    let ops = query.expressions.iter().flat_map(|e| &e.ops);
                    for op in ops {
                        assert!(
                            !matches!(
                                op,
                                Op::Unary(Unary::Negate)
                                    | Op::Binary(Binary::NotEqual | Binary::HeterogeneousNotEqual)
                                    | Op::Closure(..)
                            ),
                            "{r:?} {op:?}"
                        );
                    }
                }
            }
        }
    }
}
