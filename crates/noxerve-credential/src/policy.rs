//! Requests, and the policy that says who may make them.

use std::fmt;
use std::str::FromStr;

use crate::{Error, Target};

/// What a request does, or what a rule or a restriction allows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Action {
    /// Call a function, whatever its call hint.
    Call,
    /// Call a function whose call hint is `read-only`. A rule or restriction
    /// only: a read-only call is a request with action [`Action::Call`].
    Read,
    /// Manage a service: install, update, stop or configure it.
    Manage,
    /// Grant permissions on a target to others.
    Grant,
    /// Join a service's group as one of its workers. It never lets its
    /// holder connect to a worker of the service from outside the group,
    /// which is [`Action::Connect`].
    Admit,
    /// Connect to a worker of a service from outside its group, as a
    /// client or a worker of another service. It never lets its holder
    /// join the service's group, which is [`Action::Admit`].
    Connect,
}

impl Action {
    /// Every action, in order.
    pub const ALL: [Action; 6] = [
        Action::Call,
        Action::Read,
        Action::Manage,
        Action::Grant,
        Action::Admit,
        Action::Connect,
    ];

    /// The action's name: `call`, `read`, `manage`, `grant`, `admit` or
    /// `connect`.
    pub fn as_str(self) -> &'static str {
        match self {
            Action::Call => "call",
            Action::Read => "read",
            Action::Manage => "manage",
            Action::Grant => "grant",
            Action::Admit => "admit",
            Action::Connect => "connect",
        }
    }
}

impl FromStr for Action {
    type Err = Error;
    fn from_str(s: &str) -> Result<Self, Error> {
        Action::ALL
            .into_iter()
            .find(|a| a.as_str() == s)
            .ok_or_else(|| Error::InvalidName(s.to_owned()))
    }
}

impl fmt::Display for Action {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The call hint of the function a call invokes, from its service's
/// declaration.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CallHint {
    /// The function changes nothing.
    ReadOnly,
    /// The function may change state, and calling it twice is harmless.
    Idempotent,
    /// The function has none of the other hints.
    Plain,
    /// The function destroys data or state.
    Destructive,
}

impl CallHint {
    /// Every hint, in order.
    pub const ALL: [CallHint; 4] = [
        CallHint::ReadOnly,
        CallHint::Idempotent,
        CallHint::Plain,
        CallHint::Destructive,
    ];

    /// The hint's name: `read-only`, `idempotent`, `plain` or `destructive`.
    pub fn as_str(self) -> &'static str {
        match self {
            CallHint::ReadOnly => "read-only",
            CallHint::Idempotent => "idempotent",
            CallHint::Plain => "plain",
            CallHint::Destructive => "destructive",
        }
    }
}

impl FromStr for CallHint {
    type Err = Error;
    fn from_str(s: &str) -> Result<Self, Error> {
        CallHint::ALL
            .into_iter()
            .find(|h| h.as_str() == s)
            .ok_or_else(|| Error::InvalidName(s.to_owned()))
    }
}

impl fmt::Display for CallHint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A request to check a credential against: what the caller asks to do.
///
/// The embedding runtime builds it from what it knows itself (the service,
/// the function it resolved, the function's call hint, the peer ID its link
/// authenticated), never from claims in the call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    action: Action,
    service: String,
    function: Option<String>,
    hint: Option<CallHint>,
    peer: Option<[u8; 32]>,
}

impl Request {
    /// A call of `function` (`interface.function`, with the interface's
    /// short name) of `service`, whose call hint is `hint`.
    pub fn call(service: &str, function: &str, hint: CallHint) -> Self {
        Request {
            action: Action::Call,
            service: service.to_owned(),
            function: Some(function.to_owned()),
            hint: Some(hint),
            peer: None,
        }
    }

    /// Managing `service`.
    pub fn manage(service: &str) -> Self {
        Self::other(Action::Manage, service, None)
    }

    /// Granting permissions on `service`, or on one of its functions.
    pub fn grant(service: &str, function: Option<&str>) -> Self {
        Self::other(Action::Grant, service, function)
    }

    /// Joining the group of `service` as one of its workers, which a hello
    /// that names the receiver's own service asks.
    pub fn admit(service: &str) -> Self {
        Self::other(Action::Admit, service, None)
    }

    /// Connecting to a worker of `service` from outside its group, which a
    /// hello asks that names another service or none.
    pub fn connect(service: &str) -> Self {
        Self::other(Action::Connect, service, None)
    }

    fn other(action: Action, service: &str, function: Option<&str>) -> Self {
        Request {
            action,
            service: service.to_owned(),
            function: function.map(str::to_owned),
            hint: None,
            peer: None,
        }
    }

    /// The same request, made by the worker with this peer ID, as its link
    /// authenticated it.
    pub fn with_peer(mut self, peer_id: [u8; 32]) -> Self {
        self.peer = Some(peer_id);
        self
    }

    /// The request's action: never [`Action::Read`].
    pub fn action(&self) -> Action {
        self.action
    }

    /// The actions a rule or restriction may name to cover this request:
    /// the request's action, and `read` for a read-only call.
    pub fn actions(&self) -> Vec<Action> {
        let mut actions = vec![self.action];
        if self.hint == Some(CallHint::ReadOnly) {
            actions.push(Action::Read);
        }
        actions
    }

    /// The service id.
    pub fn service(&self) -> &str {
        &self.service
    }

    /// The function, if any.
    pub fn function(&self) -> Option<&str> {
        self.function.as_deref()
    }

    /// The call hint, for a call.
    pub fn hint(&self) -> Option<CallHint> {
        self.hint
    }

    /// The caller's peer ID, if known.
    pub fn peer(&self) -> Option<&[u8; 32]> {
        self.peer.as_ref()
    }

    /// The service id, or `service.function`.
    pub fn full_name(&self) -> String {
        match &self.function {
            Some(f) => format!("{}.{f}", self.service),
            None => self.service.clone(),
        }
    }
}

/// Whom a rule applies to.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Principal {
    /// The credential's subject.
    Subject(String),
    /// Anyone in the user group.
    Group(String),
}

/// One allow rule: `principal` may do `action` on `target`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Rule {
    /// Whom it applies to.
    pub principal: Principal,
    /// What it allows.
    pub action: Action,
    /// On what.
    pub target: Target,
}

impl Rule {
    /// A rule for a subject.
    pub fn subject(name: &str, action: Action, target: Target) -> Self {
        Rule {
            principal: Principal::Subject(name.to_owned()),
            action,
            target,
        }
    }

    /// A rule for a group.
    pub fn group(name: &str, action: Action, target: Target) -> Self {
        Rule {
            principal: Principal::Group(name.to_owned()),
            action,
            target,
        }
    }

    /// Whether the rule allows `request` by `subject`, who is in the user
    /// groups `groups`.
    pub fn allows(&self, subject: &str, groups: &[String], request: &Request) -> bool {
        let who = match &self.principal {
            Principal::Subject(s) => s == subject,
            Principal::Group(g) => groups.iter().any(|m| m == g),
        };
        who && request.actions().contains(&self.action)
            && self.target.matches(request.service(), &request.full_name())
    }
}

/// Who may do what: a list of allow rules. A request is allowed if any rule
/// allows it; an empty policy allows nothing.
///
/// The embedding program builds it from what the root cluster's identity
/// service publishes, and replaces it when that changes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Policy {
    /// The rules, in any order.
    pub rules: Vec<Rule>,
}

impl Policy {
    /// A policy with these rules.
    pub fn new(rules: Vec<Rule>) -> Self {
        Policy { rules }
    }

    /// Whether any rule allows `request` by `subject`, who is in the user
    /// groups `groups`.
    pub fn allows(&self, subject: &str, groups: &[String], request: &Request) -> bool {
        self.rules
            .iter()
            .any(|rule| rule.allows(subject, groups, request))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(p: &str) -> Target {
        Target::parse(p).unwrap()
    }

    #[test]
    fn read_covers_read_only_calls_only() {
        let policy = Policy::new(vec![Rule::group("ops", Action::Read, Target::any())]);
        let ops = vec!["ops".to_owned()];
        let read = Request::call("org.x.svc", "kv.get", CallHint::ReadOnly);
        let write = Request::call("org.x.svc", "kv.put", CallHint::Idempotent);
        assert!(policy.allows("alice", &ops, &read));
        assert!(!policy.allows("alice", &ops, &write));
        assert!(!policy.allows("alice", &[], &read));
        assert!(!policy.allows("alice", &ops, &Request::manage("org.x.svc")));
    }

    #[test]
    fn call_covers_every_call() {
        let policy = Policy::new(vec![Rule::subject("bob", Action::Call, t("org.x.svc"))]);
        for hint in CallHint::ALL {
            assert!(policy.allows("bob", &[], &Request::call("org.x.svc", "f.g", hint)));
        }
        assert!(!policy.allows(
            "bob",
            &[],
            &Request::call("org.x.other", "f.g", CallHint::Plain)
        ));
        assert!(!policy.allows("bob", &[], &Request::admit("org.x.svc")));
    }

    #[test]
    fn admit_and_connect_cover_only_themselves() {
        let workers = vec!["workers".to_owned()];
        let users = vec!["users".to_owned()];
        let policy = Policy::new(vec![
            Rule::group("workers", Action::Admit, t("org.x.svc")),
            Rule::group("users", Action::Connect, t("org.x.svc")),
        ]);
        let (admit, connect) = (Request::admit("org.x.svc"), Request::connect("org.x.svc"));
        assert!(policy.allows("w", &workers, &admit));
        assert!(!policy.allows("w", &workers, &connect));
        assert!(policy.allows("u", &users, &connect));
        assert!(!policy.allows("u", &users, &admit));
        assert_eq!(connect.actions(), vec![Action::Connect]);
        assert_eq!("connect".parse::<Action>().unwrap(), Action::Connect);
    }

    #[test]
    fn names_round_trip() {
        for a in Action::ALL {
            assert_eq!(a.as_str().parse::<Action>().unwrap(), a);
        }
        for h in CallHint::ALL {
            assert_eq!(h.as_str().parse::<CallHint>().unwrap(), h);
        }
        assert!("write".parse::<Action>().is_err());
    }
}
