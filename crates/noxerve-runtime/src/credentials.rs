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
//!   admission credential: for the action `admit`, the peer's service (or,
//!   for a client, this worker's), and the peer ID the link proved. The
//!   result goes to the program's admission decision
//!   ([`Presented::admission`](crate::Presented::admission));
//!   [`admit_credentials`](crate::WorkerBuilder::admit_credentials) admits
//!   exactly the peers whose credential passed.
//!
//! What a worker checked it keeps, per connection and credential, until
//! the trust set or the policy changes. Nothing here reads a clock: a
//! credential is valid until the trust set's revocation epoch passes its
//! own, or its id or issuer key is revoked.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, RwLock};

use noxerve_credential::{Allowed, CallHint, Checker, CredentialId, Policy, Refusal, Request};
use noxerve_credential::{TrustSet, Verified};
use noxerve_net::PeerId;
use noxerve_pkg::{Law, Who};

use crate::wire::{Failure, FailureKind};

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
}

struct State {
    checker: Checker,
    /// Raised on every change, so that what was checked before is checked
    /// again.
    generation: u64,
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let state = self.inner.read().expect("credentials lock");
        f.debug_struct("Credentials")
            .field("epoch", &state.checker.trust.epoch)
            .field("issuers", &state.checker.trust.issuers.len())
            .field("rules", &state.checker.policy.rules.len())
            .finish_non_exhaustive()
    }
}

/// A trust set older than the one a worker holds: its revocation epoch is
/// lower.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("the trust set's epoch {offered} is below the epoch {held} already held")]
pub struct OlderTrust {
    /// The epoch held.
    pub held: u64,
    /// The epoch offered.
    pub offered: u64,
}

impl Credentials {
    /// Checks by `trust` and the deployment's `policy`.
    pub fn new(trust: TrustSet, policy: Policy) -> Self {
        Credentials {
            inner: Arc::new(RwLock::new(State {
                checker: Checker::new(trust, policy),
                generation: 0,
            })),
        }
    }

    /// The trust set.
    pub fn trust(&self) -> TrustSet {
        self.read().checker.trust.clone()
    }

    /// The deployment's policy.
    pub fn policy(&self) -> Policy {
        self.read().checker.policy.clone()
    }

    /// Replaces the trust set. The revocation epoch only grows, so a trust
    /// set with a lower epoch than the one held is refused, and nothing
    /// changes.
    pub fn set_trust(&self, trust: TrustSet) -> Result<(), OlderTrust> {
        let mut state = self.inner.write().expect("credentials lock");
        let held = state.checker.trust.epoch;
        if trust.epoch < held {
            return Err(OlderTrust {
                held,
                offered: trust.epoch,
            });
        }
        state.checker.trust = trust;
        state.generation += 1;
        Ok(())
    }

    /// Replaces the deployment's policy.
    pub fn set_policy(&self, policy: Policy) {
        let mut state = self.inner.write().expect("credentials lock");
        state.checker.policy = policy;
        state.generation += 1;
    }

    /// Checks `credential` for `request`, with the policy.
    pub fn check(&self, credential: &[u8], request: &Request) -> Result<Allowed, Refusal> {
        self.read().checker.check(credential, request)
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, State> {
        self.inner.read().expect("credentials lock")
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
    generation: u64,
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
    /// signature once, each request once, until `credentials` change.
    fn check(&self, credentials: &Credentials, request: &Request) -> Result<Allowed, Refusal> {
        let state = credentials.read();
        let mut checked = self.checked.lock().expect("checked lock");
        if checked.generation != state.generation {
            checked.generation = state.generation;
            checked.results.clear();
            // A signature that verified stays verified; the revocations are
            // read again for each request. A refusal may not hold any more.
            if matches!(checked.verified, Some(Err(_))) {
                checked.verified = None;
            }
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
mod tests {
    use super::*;
    use noxerve_credential::{Action, Claims, Credential, IssuerKey, Restrictions, Rule, Target};

    fn issuer() -> IssuerKey {
        IssuerKey::from_seed(&[3; 32])
    }

    fn credentials() -> Credentials {
        Credentials::new(
            TrustSet::new([issuer().public_key()]).at_epoch(4),
            Policy::new(vec![Rule::group(
                "ops",
                Action::Call,
                Target::parse("org.x.kv.store.*").unwrap(),
            )]),
        )
    }

    fn issue(subject: &str, groups: &[&str]) -> Vec<u8> {
        Credential::issue(&issuer(), &Claims::new(subject, 4).groups(groups))
            .unwrap()
            .to_bytes()
    }

    fn ask<'a>(function: &'a str, held: Option<Arc<Held>>, from_group: bool) -> Asked<'a> {
        Asked {
            service: "org.x.kv",
            function,
            law: Law::ReadOnly,
            held,
            peer: PeerId([9; 32]),
            from_group,
        }
    }

    fn access() -> Access {
        Access::new(
            [
                ("store.get".into(), "store.get".into(), vec![Who::Anyone]),
                (
                    "example:kv/store@1.0.0.get".into(),
                    "store.get".into(),
                    vec![Who::Anyone],
                ),
                (
                    "store.who".into(),
                    "store.who".into(),
                    vec![Who::Authenticated],
                ),
                (
                    "store.admin".into(),
                    "store.admin".into(),
                    vec![Who::Subject("root".into())],
                ),
            ],
            vec![],
        )
    }

    #[test]
    fn calls_are_admitted_by_access_or_policy() {
        let creds = credentials();
        let access = access();
        let held = |bytes: Vec<u8>| Some(Arc::new(Held::new(bytes)));
        // Open to anyone, with or without a credential.
        assert_eq!(
            admit_call(Some(&creds), &access, ask("store.get", None, false)).unwrap(),
            None
        );
        let alice = issue("alice", &["ops"]);
        let caller = admit_call(
            Some(&creds),
            &access,
            ask("example:kv/store@1.0.0.get", held(alice.clone()), false),
        )
        .unwrap()
        .unwrap();
        assert_eq!(caller.subject, "alice");
        assert!(caller.in_group("ops"));
        assert_eq!(caller.credential(), &alice[..]);
        assert_eq!(caller.peer, Some(PeerId([9; 32])));
        // A credential is needed.
        let denied = admit_call(Some(&creds), &access, ask("store.who", None, false));
        assert_eq!(denied.unwrap_err().kind, FailureKind::Denied);
        let bob = issue("bob", &[]);
        assert!(
            admit_call(
                Some(&creds),
                &access,
                ask("store.who", held(bob.clone()), false)
            )
            .is_ok()
        );
        // Only root, or the deployment's policy.
        assert!(
            admit_call(
                Some(&creds),
                &access,
                ask("store.admin", held(bob.clone()), false)
            )
            .is_err()
        );
        assert!(
            admit_call(
                Some(&creds),
                &access,
                ask("store.admin", held(alice.clone()), false)
            )
            .is_ok()
        );
        // Not listed: the default, empty here, so the policy only.
        assert!(
            admit_call(
                Some(&creds),
                &access,
                ask("store.put", held(alice.clone()), false)
            )
            .is_ok()
        );
        assert!(
            admit_call(
                Some(&creds),
                &access,
                ask("store.put", held(bob.clone()), false)
            )
            .is_err()
        );
        // A worker of the group checked who may call; the credential still
        // has to be valid.
        assert!(admit_call(Some(&creds), &access, ask("store.put", held(bob), true)).is_ok());
        let revoked = Credentials::new(
            TrustSet::new([issuer().public_key()]).at_epoch(5),
            Policy::default(),
        );
        let refused = admit_call(
            Some(&revoked),
            &access,
            ask("store.get", held(alice.clone()), true),
        );
        assert!(refused.unwrap_err().message.contains("epoch"));
        // Without credentials, a credential counts for nothing.
        assert_eq!(
            admit_call(None, &access, ask("store.get", held(alice.clone()), false)).unwrap(),
            None
        );
        assert!(admit_call(None, &access, ask("store.who", held(alice), false)).is_err());
    }

    #[test]
    fn a_credential_is_checked_once_until_the_trust_set_changes() {
        let creds = credentials();
        let access = access();
        let alice = Credential::issue(&issuer(), &Claims::new("alice", 4).groups(["ops"])).unwrap();
        let read = alice.attenuate(&Restrictions::none().read_only()).unwrap();
        let held = Arc::new(Held::new(read.to_bytes()));
        for _ in 0..3 {
            let asked = ask("store.get", Some(held.clone()), false);
            assert!(admit_call(Some(&creds), &access, asked).is_ok());
        }
        assert_eq!(held.checked.lock().unwrap().results.len(), 1);
        // Attenuated to reads only: a `once` function is refused.
        let mut put = ask("store.put", Some(held.clone()), false);
        put.law = Law::Once;
        assert!(admit_call(Some(&creds), &access, put).is_err());
        // Revoking the parent revokes the copy, at once.
        let mut trust = creds.trust();
        trust.revoked.insert(alice.id());
        creds.set_trust(trust).unwrap();
        let again = admit_call(Some(&creds), &access, ask("store.get", Some(held), false));
        assert!(again.unwrap_err().message.contains("revoked"));
        // The epoch only grows.
        assert_eq!(
            creds.set_trust(TrustSet::new([issuer().public_key()])),
            Err(OlderTrust {
                held: 4,
                offered: 0
            })
        );
    }

    #[test]
    fn numbers_are_reused_oldest_first() {
        let mut sent = Sent::default();
        let creds: Vec<Arc<[u8]>> = (0..=MAX_PRESENTED as u8)
            .map(|i| Arc::from(vec![i; 4]))
            .collect();
        for (i, c) in creds.iter().take(MAX_PRESENTED as usize).enumerate() {
            assert_eq!(sent.assign(c), (i as u64 + 1, true));
        }
        assert_eq!(sent.assign(&creds[3]), (4, false));
        assert_eq!(sent.assign(&creds[MAX_PRESENTED as usize]), (1, true));
        assert_eq!(sent.assign(&creds[0]), (2, true));
        sent.forget(2);
        assert_eq!(sent.assign(&creds[5]), (6, false));

        let mut presented = Presented::default();
        assert!(presented.resolve(None, None).unwrap().is_none());
        assert!(presented.resolve(None, Some(1)).is_err());
        assert!(presented.resolve(Some(vec![1]), Some(0)).is_err());
        assert!(
            presented
                .resolve(Some(vec![1]), Some(MAX_PRESENTED + 1))
                .is_err()
        );
        let first = presented.resolve(Some(vec![1]), Some(1)).unwrap().unwrap();
        let again = presented.resolve(None, Some(1)).unwrap().unwrap();
        assert!(Arc::ptr_eq(&first, &again));
        let same = presented.resolve(Some(vec![1]), Some(1)).unwrap().unwrap();
        assert!(Arc::ptr_eq(&first, &same));
        let replaced = presented.resolve(Some(vec![2]), Some(1)).unwrap().unwrap();
        assert_eq!(&*replaced.bytes, &[2]);
    }
}
