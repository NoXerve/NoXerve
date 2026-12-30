//! What a shared secret lets the peers that prove it do with a worker's
//! service, and the secrets a worker admits by (docs/protocol.md, section
//! 9.7).
//!
//! A secret grants `admit`, `connect` or both, the two actions of an
//! admission credential (section 14.8), and a hello is let in by a secret
//! only if the secret it proves grants the action the hello asks. That is
//! `admit` when it names the worker's service, to join its group, and
//! `connect` for every other hello, a client's or a worker's of another
//! service.

use std::collections::BTreeMap;

use noxerve_net::Connection;

use super::{SharedSecret, Side};

/// The actions of a worker's service that a shared secret grants the
/// peers that prove it. They are `admit`, to join the service's group,
/// and `connect`, to connect to its workers from outside the group, as a
/// client or a worker of another service. Neither stands in for the
/// other, as with an admission credential (docs/protocol.md, section
/// 14.8).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Grants {
    admit: bool,
    connect: bool,
}

impl Grants {
    /// `admit` alone, for a secret that only the group's workers hold.
    pub const ADMIT: Grants = Grants {
        admit: true,
        connect: false,
    };

    /// `connect` alone, for the secret a deployment gives the programs
    /// that connect to the group, which never lets them join it.
    pub const CONNECT: Grants = Grants {
        admit: false,
        connect: true,
    };

    /// `admit` and `connect`, for the one secret the group's workers hold
    /// where the deployment also gives it to the programs that connect.
    /// Whoever holds it may join the group.
    pub const ADMIT_AND_CONNECT: Grants = Grants {
        admit: true,
        connect: true,
    };

    /// Whether it grants `admit`.
    pub fn admit(self) -> bool {
        self.admit
    }

    /// Whether it grants `connect`.
    pub fn connect(self) -> bool {
        self.connect
    }

    /// Whether it grants what a hello asks, `admit` if the hello `joins`
    /// the group and `connect` if not.
    pub(crate) fn allows(self, joins: bool) -> bool {
        if joins { self.admit } else { self.connect }
    }
}

/// The shared secrets of a worker. Those it admits by each grant what
/// they grant, and at most one grants `admit`, the group's. Those it was
/// given toward other services it only proves, and they admit nobody.
///
/// One rule holds on both sides of a link. The side that opens it proves
/// the secret set for the service it opens it toward, and the answer
/// proves that same secret.
#[derive(Clone, Default)]
pub(crate) struct Secrets {
    /// The secrets it admits by, each with what it grants.
    admits: Vec<(SharedSecret, Grants)>,
    /// The secret it proves toward each other service.
    toward: BTreeMap<String, SharedSecret>,
}

impl Secrets {
    /// Adds `secret`, which grants `grants`.
    pub(crate) fn add(&mut self, secret: SharedSecret, grants: Grants) {
        self.admits.push((secret, grants));
    }

    /// Sets `secret` as the one this worker proves on the links it opens
    /// toward `service`.
    pub(crate) fn add_toward(&mut self, service: String, secret: SharedSecret) {
        self.toward.insert(service, secret);
    }

    /// How many of the secrets it admits by grant `admit`.
    pub(crate) fn admitting(&self) -> usize {
        self.admits.iter().filter(|(_, g)| g.admit).count()
    }

    /// Whether it admits by any secret.
    pub(crate) fn admits_by_any(&self) -> bool {
        !self.admits.is_empty()
    }

    /// The secrets it admits by that `proof` proves the peer of `conn`, on
    /// `side` of it, holds. Each is checked in constant time, and all are
    /// checked.
    fn proven(
        &self,
        conn: &dyn Connection,
        side: Side,
        proof: &[u8],
    ) -> Vec<&(SharedSecret, Grants)> {
        (self.admits.iter())
            .filter(|(s, _)| s.verify(conn, side, proof))
            .collect()
    }

    /// Whether the peer of `conn`, on `side` of it, proved with `proof` a
    /// secret that grants what its hello asks, `admit` if it `joins` the
    /// group and `connect` if not.
    pub(crate) fn allow(
        &self,
        conn: &dyn Connection,
        side: Side,
        proof: &[u8],
        joins: bool,
    ) -> bool {
        (self.proven(conn, side, proof).iter()).any(|(_, g)| g.allows(joins))
    }

    /// Whether a secret to prove toward `service` was set.
    pub(crate) fn toward_set(&self, service: &str) -> bool {
        self.toward.contains_key(service)
    }

    /// The secret a worker of `own` proves on a link it opens toward
    /// `service`. It is the one set for that service, or toward its own
    /// service the group's, the one that grants `admit`. None if neither
    /// is there.
    pub(crate) fn toward(&self, own: &str, service: &str) -> Option<&SharedSecret> {
        let group = || self.admits.iter().find(|(_, g)| g.admit).map(|(s, _)| s);
        (self.toward.get(service)).or_else(|| (service == own).then(group).flatten())
    }

    /// The secret this worker proves in answer on a link of `conn` it
    /// accepted. A proof answers a proof, so it is the one of its secrets
    /// that the peer proved with `theirs`, which lets a peer that holds
    /// only a secret that grants `connect` check the answer. It is none if
    /// the peer proved none of them, since such a peer could check nothing
    /// and could only test guesses against it.
    pub(crate) fn answer(&self, conn: &dyn Connection, theirs: &[u8]) -> Option<&SharedSecret> {
        (self.proven(conn, Side::Opened, theirs).first().copied()).map(|(s, _)| s)
    }
}
