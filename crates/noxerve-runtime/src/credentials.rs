//! Caller credentials on calls, and admission credentials on links
//! (docs/protocol.md, sections 9.3, 9.7 and 14).
//!
//! A worker that a program gives [`Credentials`] (a trust set and the
//! deployment's policy, from the service that issues credentials) checks
//! every credential it is shown, offline, with the trust set's public keys:
//!
//! * **On calls.** A `call` frame carries the caller's credential, or the
//!   number it gave the credential when it first presented it on the same
//!   connection, so that a credential crosses each connection once. The
//!   worker that receives a call from outside its group checks the
//!   credential for the function the call names, then who may call the
//!   function: the function's own `[access]` list, or the deployment's
//!   policy. A refusal is `denied`, and the function does not run. A call
//!   it passes on to another worker of its group carries the credential,
//!   and the peer ID of the caller that presented it; that worker checks
//!   the credential again, so that the function learns who called it, and
//!   trusts its group for the rest.
//! * **On links.** The credential of a peer's hello is checked as an
//!   admission credential, for the peer ID the link proved and one action
//!   of this worker's service, `admit` when the hello names that service
//!   and `connect` for every other hello, a client's or a worker's of
//!   another service. The
//!   result goes to the program's admission decision
//!   ([`Presented::admission`](crate::Presented::admission));
//!   [`admit_credentials`](crate::WorkerBuilder::admit_credentials) admits
//!   exactly the peers whose credential passed.
//!
//! What a worker checked it keeps, per connection and credential, until a
//! change of the trust set touches the credential. Raising a subject's
//! floor touches that subject's credentials, revoking an id the
//! credentials derived from it, and any other change of the trust set every
//! credential. A worker also decides again about every link whose hello's
//! admission credential a change of the trust set touches, or about every
//! link that presented one when the policy changes, and closes those it
//! would now refuse, as it closes a refused hello's.
//!
//! Nothing here reads a clock. A credential is valid until the trust set's
//! revocation epoch passes its own, its subject's floor passes its subject
//! epoch, or its id or issuer key is revoked.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, RwLock};

use noxerve_credential::{Allowed, CallHint, Checker, CredentialId, Policy, Refusal, Request};
use noxerve_credential::{Revoked, TrustSet, Verified};
use noxerve_net::PeerId;
use noxerve_pkg::{Law, Who};
use tokio::sync::watch;

use crate::wire::{Failure, FailureKind};

mod change;
pub(crate) use change::Key;
pub use change::RefusedTrust;
use change::{Change, Stamps, may_raise};

/// The most credentials one side numbers on a connection. A sender that
/// presents more reuses its numbers, the oldest first.
pub const MAX_PRESENTED: u64 = 64;

/// How many checked requests a worker keeps per credential and connection.
const MAX_RESULTS: usize = 256;

/// The trust set and the deployment's policy that a worker checks
/// credentials against. Clones share them: the program replaces them when
/// the service that issues credentials publishes new ones, and every
/// worker it gave a clone checks by the new ones from then on.
#[derive(Clone)]
pub struct Credentials {
    inner: Arc<RwLock<State>>,
    /// Held by every change from start to end, so that changes come one at
    /// a time and none waits for the lock while another reads the trust
    /// set. Checks share the lock with that reading, so they are never held
    /// up behind a waiting change.
    writer: Arc<Mutex<()>>,
}

struct State {
    checker: Checker,
    /// Raised on every change.
    version: u64,
    /// The version of the last change of the trust set that may touch any
    /// credential, so that every credential checked before is checked
    /// again, such as other issuer keys, a raised epoch, or a revoked id
    /// dropped.
    every: u64,
    /// The version of the last change of the policy.
    policy: u64,
    /// When each raised floor and revoked id changed.
    stamps: Stamps,
    /// Tells the workers that decide about links the version of each
    /// change.
    changes: watch::Sender<u64>,
}

impl State {
    /// Counts a change, and returns its version.
    fn next(&mut self) -> u64 {
        self.version += 1;
        self.version
    }

    /// Tells the workers of the change at version `now`.
    fn tell(&self, now: u64) {
        self.changes.send_replace(now);
    }
}

/// What the changes after a version touch.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Touched {
    /// Any credential.
    Every,
    /// The credentials with these keys.
    Keys(Vec<Key>),
}

/// An admission credential, checked, with the result, what a later change
/// would touch it by, and the version it was checked at.
#[derive(Debug)]
pub(crate) struct Admission {
    pub result: Result<Allowed, Refusal>,
    pub keys: Vec<Key>,
    pub version: u64,
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let state = self.inner.read().expect("credentials lock");
        f.debug_struct("Credentials")
            .field("epoch", &state.checker.trust.epoch)
            .field("issuers", &state.checker.trust.issuers.len())
            .field("floors", &state.checker.trust.floors.len())
            .field("rules", &state.checker.policy.rules.len())
            .finish_non_exhaustive()
    }
}

impl Credentials {
    /// Checks by `trust` and the deployment's `policy`. A trust set with a
    /// floor above [`MAX_SUBJECT_EPOCH`](noxerve_credential::MAX_SUBJECT_EPOCH)
    /// is refused, as [`set_trust`](Self::set_trust) refuses it.
    pub fn new(trust: TrustSet, policy: Policy) -> Result<Self, RefusedTrust> {
        for (subject, floor) in &trust.floors {
            may_raise(subject, 0, *floor)?;
        }
        Ok(Credentials {
            inner: Arc::new(RwLock::new(State {
                checker: Checker::new(trust, policy),
                version: 0,
                every: 0,
                policy: 0,
                stamps: Stamps::default(),
                changes: watch::Sender::new(0),
            })),
            writer: Arc::default(),
        })
    }

    /// The trust set.
    pub fn trust(&self) -> TrustSet {
        self.read().checker.trust.clone()
    }

    /// The deployment's policy.
    pub fn policy(&self) -> Policy {
        self.read().checker.policy.clone()
    }

    /// Replaces the trust set. The revocation epoch and every subject's
    /// floor only grow, and a revocation leaves only once the trust set
    /// refuses by another rule what it refused. A revoked id leaves once
    /// the epoch or its subject's floor refuses every credential its
    /// scope covers, and a revoked issuer key never does. So a trust set
    /// with a lower epoch than the one held, a lower floor for a subject,
    /// none for a subject whose floor is above 0, or without a revocation
    /// held that nothing else in it refuses, is refused, and nothing
    /// changes. So is a floor above
    /// [`MAX_SUBJECT_EPOCH`](noxerve_credential::MAX_SUBJECT_EPOCH).
    ///
    /// The credentials checked before that the change touches are checked
    /// again by the new one, at their next use, and the links whose
    /// admission credential it touches are decided about again at once. A
    /// raised floor touches its subject's credentials only, a revoked id
    /// the credentials derived from it, and any other change every
    /// credential.
    ///
    /// A whole trust set says nothing of what changed, so this compares it
    /// with the one held, reading each floor and each revoked id of both
    /// once. Checks go on meanwhile, and other changes wait. To raise one
    /// floor or revoke one id, [`raise_floor`](Self::raise_floor) and
    /// [`revoke`](Self::revoke) cost in proportion to the change instead.
    pub fn set_trust(&self, trust: TrustSet) -> Result<(), RefusedTrust> {
        let _one_at_a_time = self.writer.lock().expect("credentials writer lock");
        let change = Change::between(&self.read().checker.trust, &trust)?;
        let held = {
            let mut state = self.write();
            let now = state.next();
            if change.every {
                state.every = now;
            }
            for key in &change.forgotten {
                state.stamps.forget(key);
            }
            for key in change.touched {
                state.stamps.stamp(key, now);
            }
            let held = std::mem::replace(&mut state.checker.trust, trust);
            state.tell(now);
            held
        };
        // Freed once checks may go on.
        drop(held);
        Ok(())
    }

    /// Raises the floor of `subject` to `floor`, which revokes every
    /// credential of that subject below it, as a trust set that differs
    /// from the one held by that floor only would. A lower floor, or one
    /// above [`MAX_SUBJECT_EPOCH`](noxerve_credential::MAX_SUBJECT_EPOCH),
    /// is refused, and the floor held changes nothing.
    pub fn raise_floor(&self, subject: &str, floor: u64) -> Result<(), RefusedTrust> {
        let _one_at_a_time = self.writer.lock().expect("credentials writer lock");
        let mut state = self.write();
        let held = state.checker.trust.floor(subject);
        may_raise(subject, held, floor)?;
        if floor == held {
            return Ok(());
        }
        state.checker.trust.floors.insert(subject.to_owned(), floor);
        let now = state.next();
        state.stamps.stamp(Key::Subject(subject.into()), now);
        state.tell(now);
        Ok(())
    }

    /// Revokes `verified`, and every credential derived from it, in the
    /// scope the checker reads from it, as a trust set that differs from
    /// the one held by that entry only would. So a revoked id's scope
    /// changes by the rule of [`set_trust`](Self::set_trust), only to one
    /// that covers every credential holding the id that the scope held
    /// covered, a scope of the same subject at least as wide, unless the
    /// epoch or a floor refuses all the scope held covered
    /// ([`TrustSet::lifted_by_revoking`]). Any other change is refused as
    /// `set_trust` refuses it, and nothing changes. The verified credential
    /// shows no more than the scopes do, since an attenuation block signs
    /// its own contents and next key, not the block before it, so a holder
    /// can append the block of a revoked credential to a credential of
    /// another subject, whose scope would lift the revocation.
    pub fn revoke(&self, verified: &Verified) -> Result<(), RefusedTrust> {
        let _one_at_a_time = self.writer.lock().expect("credentials writer lock");
        let mut state = self.write();
        let id = verified.id().clone();
        let revoked = Revoked::of(verified);
        if let Some(lifted) = state.checker.trust.lifted_by_revoking(&id, &revoked) {
            return Err(RefusedTrust::Unrevokes { revoked: lifted });
        }
        if state.checker.trust.revoked.get(&id) == Some(&revoked) {
            return Ok(());
        }
        state.checker.trust.revoked.insert(id.clone(), revoked);
        let now = state.next();
        state.stamps.stamp(Key::Id(id), now);
        state.tell(now);
        Ok(())
    }

    /// Replaces the deployment's policy. The links that presented an
    /// admission credential are decided about again at once.
    pub fn set_policy(&self, policy: Policy) {
        let _one_at_a_time = self.writer.lock().expect("credentials writer lock");
        let held = {
            let mut state = self.write();
            let held = std::mem::replace(&mut state.checker.policy, policy);
            let now = state.next();
            state.policy = now;
            state.tell(now);
            held
        };
        drop(held);
    }

    /// Checks `credential` as an admission credential for `request`, with
    /// the policy, and says what a later change would touch it by.
    pub(crate) fn admission(&self, credential: &[u8], request: &Request) -> Admission {
        let state = self.read();
        let checker = &state.checker;
        let (result, keys) = match checker.verify(credential) {
            Ok(verified) => {
                let result = checker.authorize(&verified, request).and_then(|allowed| {
                    if checker.permits(&allowed, request) {
                        Ok(allowed)
                    } else {
                        Err(Refusal::NotPermitted)
                    }
                });
                (result, Key::of(&verified))
            }
            Err(refusal) => (Err(refusal), Vec::new()),
        };
        Admission {
            result,
            keys,
            version: state.version,
        }
    }

    /// The version of the latest change, and a receiver that wakes on each
    /// later one.
    pub(crate) fn changes(&self) -> (u64, watch::Receiver<u64>) {
        let state = self.read();
        (state.version, state.changes.subscribe())
    }

    /// The version of the latest change.
    pub(crate) fn version(&self) -> u64 {
        self.read().version
    }

    /// What the changes after version `since` touch, and the version of
    /// the latest one, read in proportion to those changes. A change of
    /// the policy counts as touching every admission credential.
    pub(crate) fn touched_since(&self, since: u64) -> (Touched, u64) {
        let state = self.read();
        if state.every > since || state.policy > since {
            return (Touched::Every, state.version);
        }
        (Touched::Keys(state.stamps.since(since)), state.version)
    }

    /// Checks `credential` for `request`, with the policy.
    pub fn check(&self, credential: &[u8], request: &Request) -> Result<Allowed, Refusal> {
        self.read().checker.check(credential, request)
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, State> {
        self.inner.read().expect("credentials lock")
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, State> {
        self.inner.write().expect("credentials lock")
    }

    /// Whether the deployment's policy allows `request` by `caller`.
    pub(crate) fn permits(&self, caller: &Caller, request: &Request) -> bool {
        self.read()
            .checker
            .policy
            .allows(&caller.subject, &caller.groups, request)
    }
}

/// Who made a call, as its credential says, once the runtime library
/// checked it: [`Request::caller`](crate::Request::caller) for a program's
/// functions, `peer.caller` for a hosted component.
#[derive(Clone, PartialEq, Eq)]
pub struct Caller {
    /// The subject the issuer named: a user, a machine, an AI agent or a
    /// worker.
    pub subject: String,
    /// The subject's groups, in order.
    pub groups: Vec<String>,
    /// The id of the credential presented.
    pub id: CredentialId,
    /// The public key of the issuer that signed it.
    pub issuer: [u8; 32],
    /// The peer ID of the client or worker that presented it to the group:
    /// the one its link proved.
    pub peer: Option<PeerId>,
    credential: Arc<[u8]>,
}

impl std::fmt::Debug for Caller {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Caller")
            .field("subject", &self.subject)
            .field("groups", &self.groups)
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

impl Caller {
    fn new(allowed: Allowed, credential: Arc<[u8]>, peer: Option<PeerId>) -> Self {
        Caller {
            subject: allowed.subject,
            groups: allowed.groups,
            id: allowed.id,
            issuer: allowed.issuer,
            peer,
            credential,
        }
    }

    /// Whether the caller is in `group`.
    pub fn in_group(&self, group: &str) -> bool {
        self.groups.iter().any(|g| g == group)
    }

    /// The credential's bytes, to present on the caller's behalf, as a
    /// client: [`Client::present`](crate::client::Client::present). Any
    /// holder can narrow it first
    /// ([`Credential::attenuate`](noxerve_credential::Credential::attenuate)).
    pub fn credential(&self) -> &[u8] {
        &self.credential
    }

    /// What a call made on this caller's behalf presents to another worker
    /// of the group.
    pub(crate) fn presenting(&self) -> Presenting {
        Presenting {
            bytes: self.credential.clone(),
            peer: self.peer,
        }
    }
}

/// What an outgoing call presents: a credential, and for a call to another
/// worker of the group, the peer that presented it first.
#[derive(Clone, Debug)]
pub(crate) struct Presenting {
    pub bytes: Arc<[u8]>,
    pub peer: Option<PeerId>,
}

/// The numbers a sender gave the credentials it presented on one
/// connection.
#[derive(Debug, Default)]
pub(crate) struct Sent {
    slots: Vec<Option<Arc<[u8]>>>,
    next: usize,
}

impl Sent {
    /// The number of `credential` on this connection, and whether it is
    /// new, so that its bytes go with the call. A new one takes the next
    /// number, after [`MAX_PRESENTED`] the oldest one's.
    pub(crate) fn assign(&mut self, credential: &Arc<[u8]>) -> (u64, bool) {
        if let Some(i) = self
            .slots
            .iter()
            .position(|s| s.as_ref().is_some_and(|b| b == credential))
        {
            return (i as u64 + 1, false);
        }
        let i = self.next;
        self.next = (self.next + 1) % MAX_PRESENTED as usize;
        if i == self.slots.len() {
            self.slots.push(Some(credential.clone()));
        } else {
            self.slots[i] = Some(credential.clone());
        }
        (i as u64 + 1, true)
    }

    /// Forgets number `n`: the call that would have carried its bytes was
    /// never sent.
    pub(crate) fn forget(&mut self, n: u64) {
        if let Some(slot) = self.slots.get_mut(n as usize - 1) {
            *slot = None;
        }
    }
}

/// A credential presented on a connection, with what the worker checked
/// of it.
pub(crate) struct Held {
    bytes: Arc<[u8]>,
    checked: Mutex<Checked>,
}

#[derive(Default)]
struct Checked {
    /// The version of the trust set the results hold for.
    version: u64,
    verified: Option<Result<Arc<Verified>, Refusal>>,
    /// By full name and peer.
    results: BTreeMap<RequestKey, Result<Allowed, Refusal>>,
}

/// A request a credential was checked for: its full name and its peer.
type RequestKey = (String, Option<[u8; 32]>);

impl Held {
    pub(crate) fn new(bytes: Vec<u8>) -> Self {
        Held {
            bytes: bytes.into(),
            checked: Mutex::default(),
        }
    }

    /// Checks the credential for `request`, without the policy; the
    /// signature once, each request once, until a change of the trust set
    /// touches the credential.
    fn check(&self, credentials: &Credentials, request: &Request) -> Result<Allowed, Refusal> {
        let state = credentials.read();
        let mut checked = self.checked.lock().expect("checked lock");
        if checked.version != state.version {
            if checked.version < state.every {
                checked.results.clear();
                // A signature that verified stays verified, and the
                // revocations are read again for each request. A refusal
                // may not hold any more.
                if matches!(checked.verified, Some(Err(_))) {
                    checked.verified = None;
                }
            } else if let Some(Ok(verified)) = &checked.verified
                && state.stamps.touches(verified, checked.version)
            {
                // A raised floor or a revoked id only refuses more, so
                // what was refused stays refused.
                checked.results.clear();
            }
            checked.version = state.version;
        }
        let key = (request.full_name(), request.peer().copied());
        if let Some(result) = checked.results.get(&key) {
            return result.clone();
        }
        let verified = match &checked.verified {
            Some(v) => v.clone(),
            None => {
                let v = state.checker.verify(&self.bytes).map(Arc::new);
                checked.verified = Some(v.clone());
                v
            }
        };
        let result = verified.and_then(|v| state.checker.authorize(&v, request));
        if checked.results.len() >= MAX_RESULTS {
            checked.results.clear();
        }
        checked.results.insert(key, result.clone());
        result
    }
}

/// The credentials presented on one connection, by number.
#[derive(Default)]
pub(crate) struct Presented {
    held: BTreeMap<u64, Arc<Held>>,
}

impl Presented {
    /// The credential a call names: `bytes` presented now, under number
    /// `number` if it has one, or the one presented earlier under
    /// `number`.
    pub(crate) fn resolve(
        &mut self,
        bytes: Option<Vec<u8>>,
        number: Option<u64>,
    ) -> Result<Option<Arc<Held>>, Failure> {
        let invalid = |why: String| Failure::new(FailureKind::Invalid, why);
        if let Some(n) = number
            && !(1..=MAX_PRESENTED).contains(&n)
        {
            return Err(invalid(format!(
                "credential number {n} is not between 1 and {MAX_PRESENTED}"
            )));
        }
        match (bytes, number) {
            (None, None) => Ok(None),
            (Some(bytes), None) => Ok(Some(Arc::new(Held::new(bytes)))),
            (Some(bytes), Some(n)) => {
                let held = match self.held.get(&n) {
                    Some(h) if *h.bytes == *bytes => h.clone(),
                    _ => Arc::new(Held::new(bytes)),
                };
                self.held.insert(n, held.clone());
                Ok(Some(held))
            }
            (None, Some(n)) => self.held.get(&n).cloned().map(Some).ok_or_else(|| {
                invalid(format!(
                    "no credential was presented as number {n} on this connection"
                ))
            }),
        }
    }
}

/// Who may call each function of a worker, and the names the deployment's
/// policy knows it by. There is no default: a worker builds it from its
/// manifest's `[access]` or its program's [`Functions::access`] lists, and
/// takes no call from outside its group until it has one.
///
/// [`Functions::access`]: crate::Functions::access
#[derive(Clone, Debug)]
pub(crate) struct Access {
    /// By every name a call may use: the function's name with its
    /// interface's short name, and who may call it.
    functions: BTreeMap<String, (String, Vec<Who>)>,
    /// For a function without an entry.
    default: Vec<Who>,
}

impl Access {
    /// Who may call the functions named in `functions`, each as
    /// `(name a call may use, name with the interface's short name, who)`;
    /// `default` for the others.
    pub(crate) fn new(
        functions: impl IntoIterator<Item = (String, String, Vec<Who>)>,
        default: Vec<Who>,
    ) -> Self {
        Access {
            functions: functions
                .into_iter()
                .map(|(name, short, who)| (name, (short, who)))
                .collect(),
            default,
        }
    }

    fn of(&self, function: &str) -> (String, &[Who]) {
        match self.functions.get(function) {
            Some((short, who)) => (short.clone(), who),
            None => (function.to_string(), &self.default),
        }
    }
}

/// The call hint the policy reads, from a function's law.
pub(crate) fn hint(law: Law) -> CallHint {
    match law {
        Law::ReadOnly => CallHint::ReadOnly,
        Law::Idempotent => CallHint::Idempotent,
        Law::Once => CallHint::Plain,
    }
}

/// What a worker knows about a call it is asked to run, to decide who
/// made it and whether it may run.
pub(crate) struct Asked<'a> {
    pub service: &'a str,
    pub function: &'a str,
    pub law: Law,
    /// The credential the call presented.
    pub held: Option<Arc<Held>>,
    /// The peer the credential counts as presented by: the caller's link,
    /// or for a call from another worker of the group, the caller that
    /// worker names.
    pub peer: PeerId,
    /// The call comes from another worker of the group, which checked who
    /// may call the function.
    pub from_group: bool,
}

/// Decides who made a call and whether it may run: checks the credential
/// it presented, then, for a call from outside the group, who may call the
/// function. Without `credentials`, a credential is not checked, and the
/// call counts as made by no one.
pub(crate) fn admit_call(
    credentials: Option<&Credentials>,
    access: &Access,
    asked: Asked<'_>,
) -> Result<Option<Arc<Caller>>, Failure> {
    let (short, who) = access.of(asked.function);
    let request = Request::call(asked.service, &short, hint(asked.law)).with_peer(asked.peer.0);
    let caller = match (asked.held, credentials) {
        (Some(held), Some(credentials)) => match held.check(credentials, &request) {
            Ok(allowed) => Some(Arc::new(Caller::new(
                allowed,
                held.bytes.clone(),
                Some(asked.peer),
            ))),
            Err(refusal) => {
                return Err(Failure::new(
                    FailureKind::Denied,
                    format!(
                        "the caller's credential is refused for {}: {refusal} ({})",
                        request.full_name(),
                        refusal.name()
                    ),
                ));
            }
        },
        _ => None,
    };
    if asked.from_group {
        return Ok(caller);
    }
    let as_seen = caller
        .as_deref()
        .map(|c| (c.subject.as_str(), c.groups.as_slice()));
    if who.iter().any(|w| w.admits(as_seen)) {
        return Ok(caller);
    }
    if let (Some(c), Some(credentials)) = (&caller, credentials)
        && credentials.permits(c, &request)
    {
        return Ok(caller);
    }
    let whom = match &caller {
        Some(c) => format!("subject {}", c.subject),
        None => "a caller without a credential".to_string(),
    };
    Err(Failure::new(
        FailureKind::Denied,
        format!(
            "{} is not open to {whom}: its access list and the deployment's policy do not allow it",
            request.full_name()
        ),
    ))
}

/// `credential`, checked for a call of `function` of `service` from
/// `peer`, as a caller: for tests of what is made on a caller's behalf.
#[cfg(test)]
pub(crate) fn checked(
    credentials: &Credentials,
    credential: Vec<u8>,
    service: &str,
    function: &str,
    peer: PeerId,
) -> Arc<Caller> {
    admit_call(
        Some(credentials),
        &Access::new([], vec![Who::Anyone]),
        Asked {
            service,
            function,
            law: Law::ReadOnly,
            held: Some(Arc::new(Held::new(credential))),
            peer,
            from_group: false,
        },
    )
    .expect("the credential is valid")
    .expect("a credential was presented")
}

#[cfg(test)]
mod tests;
