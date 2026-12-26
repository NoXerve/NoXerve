//! Draws by pedigree: every random choice as a function of a seed and the
//! position of the computation that makes it.
//!
//! A shared stream of random numbers gives each choice whatever number
//! comes next, so a choice depends on how many choices were drawn before
//! it: on arrival order, threads and timing. A retried call would draw
//! differently, and a replay would match only if everything else arrived
//! in the same order. A **draw** depends on nothing of the kind:
//!
//! ```text
//! draw(key, pedigree, purpose, counter) = u64le(first 8 bytes of
//!     BLAKE3-keyed(key, u64be(len(pedigree)) || pedigree
//!                       || u64be(len(purpose)) || purpose || u64be(counter)))
//! ```
//!
//! - `key` ([`DrawKey`]) is derived from the group's placement seed, which
//!   only the members of the group hold, so a client can neither predict
//!   nor steer a draw.
//! - `pedigree` names the computation that draws: a call's request id for
//!   choices made on the call's behalf, or a worker id and incarnation for
//!   choices of a worker's own loop ([`NodeDraws`]), or a message's sender
//!   and sequence number.
//! - `purpose` ([`Purpose`]) is a fixed label, so that two kinds of choice
//!   at one position never share a number.
//! - `counter` numbers the draws of one purpose at one position, from 0: a
//!   call's attempt, or a worker's round.
//!
//! The draw is a pure function. It never depends on which other draws were
//! made, or in what order, which is the law the tests check
//! (`draws_do_not_depend_on_other_draws`). A number becomes an index in
//! `0..n` by multiply-shift ([`index`]); a purpose that needs many numbers
//! at one position seeds a [`Rng`] stream from one draw, and that stream is
//! its own.
//!
//! This follows the pedigrees of deterministic parallel random-number
//! generation (Leiserson, Schardl and Sukha, PPoPP 2012), with a keyed hash
//! in place of their dot-mix compression.

use std::collections::BTreeMap;

use crate::WorkerId;
use crate::balance::Rng;

/// The key of every draw of a group: derived from the group's placement
/// seed, and secret to the group.
#[derive(Clone, PartialEq, Eq)]
pub struct DrawKey([u8; 32]);

impl std::fmt::Debug for DrawKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The key is secret to the group: never printed.
        f.write_str("DrawKey(..)")
    }
}

impl DrawKey {
    /// `BLAKE3-derive-key("noxerve 2026 draw key", seed)`, from the group's
    /// placement seed.
    pub fn derive(seed: &[u8]) -> Self {
        Self(blake3::derive_key("noxerve 2026 draw key", seed))
    }

    /// Uses 32 bytes directly.
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// The key's bytes.
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

/// What a draw chooses: a fixed label per kind of choice. The labels are
/// part of the protocol (docs/protocol.md, section 6.10).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Purpose {
    /// The two workers that a call without a key compares by load; counters
    /// `2a` and `2a + 1` for attempt `a`.
    TwoChoices,
    /// The worker of another service's list that a call tries first;
    /// counter: the attempt.
    RetryOrder,
    /// The order in which a newcomer tries the addresses it may join
    /// through; counter 0.
    JoinOrder,
    /// The member a worker's state replicas exchange digests with; counter:
    /// the round.
    AntiEntropy,
    /// The phase of a member's full-list exchanges; counter: the round.
    SyncPhase,
    /// The shuffled order of a member's probe ring; counter: the round.
    ProbeRing,
    /// Where a member that entered the view goes in the probe ring's
    /// current pass; counter: the round.
    ProbeInsert,
    /// The members a probe asks to check a target indirectly; counter: the
    /// round.
    ProbeHelpers,
    /// The alive members that membership sends to: indirect checks and
    /// repairs; counter: the round.
    Peers,
    /// The member a fan-out relay sends a digest of what it holds; counter:
    /// the round.
    FanoutDigest,
    /// The member a fan-out relay asks for a missing message, at the
    /// message's own pedigree; counter: the ask.
    FanoutPull,
    /// The rank of a worker among the starts that resume its group, at the
    /// worker id as eight bytes, big-endian; counter 0.
    ResumeRank,
}

impl Purpose {
    /// Every purpose.
    pub const ALL: [Purpose; 12] = [
        Purpose::TwoChoices,
        Purpose::RetryOrder,
        Purpose::JoinOrder,
        Purpose::AntiEntropy,
        Purpose::SyncPhase,
        Purpose::ProbeRing,
        Purpose::ProbeInsert,
        Purpose::ProbeHelpers,
        Purpose::Peers,
        Purpose::FanoutDigest,
        Purpose::FanoutPull,
        Purpose::ResumeRank,
    ];

    /// The label that enters the hash.
    pub const fn label(self) -> &'static str {
        match self {
            Purpose::TwoChoices => "two-choices",
            Purpose::RetryOrder => "retry-order",
            Purpose::JoinOrder => "join-order",
            Purpose::AntiEntropy => "anti-entropy",
            Purpose::SyncPhase => "sync-phase",
            Purpose::ProbeRing => "probe-ring",
            Purpose::ProbeInsert => "probe-insert",
            Purpose::ProbeHelpers => "probe-helpers",
            Purpose::Peers => "peers",
            Purpose::FanoutDigest => "fanout-digest",
            Purpose::FanoutPull => "fanout-pull",
            Purpose::ResumeRank => "resume-rank",
        }
    }
}

/// The draw of `purpose` number `counter` at `pedigree`, under `key`.
pub fn draw(key: &DrawKey, pedigree: &[u8], purpose: Purpose, counter: u64) -> u64 {
    let label = purpose.label().as_bytes();
    let mut h = blake3::Hasher::new_keyed(&key.0);
    h.update(&(pedigree.len() as u64).to_be_bytes());
    h.update(pedigree);
    h.update(&(label.len() as u64).to_be_bytes());
    h.update(label);
    h.update(&counter.to_be_bytes());
    let bytes = h.finalize();
    u64::from_le_bytes(bytes.as_bytes()[..8].try_into().expect("eight bytes"))
}

/// `value` as an index in `0..n`, by multiply-shift: `(value × n) >> 64`.
/// `n` must be above 0.
pub fn index(value: u64, n: usize) -> usize {
    ((u128::from(value) * n as u128) >> 64) as usize
}

/// The pedigree of a worker's own loop: its worker id, then its
/// incarnation, each as eight bytes, big-endian.
pub fn node_pedigree(node: WorkerId, incarnation: u64) -> [u8; 16] {
    let mut p = [0u8; 16];
    p[..8].copy_from_slice(&node.to_be_bytes());
    p[8..].copy_from_slice(&incarnation.to_be_bytes());
    p
}

/// The pedigree of a broadcast message: its sender, then its sequence
/// number, each as eight bytes, big-endian.
pub fn message_pedigree(sender: WorkerId, seq: u64) -> [u8; 16] {
    node_pedigree(sender, seq)
}

/// The counter of the `n`-th stream of one purpose that a worker's loop
/// takes in round `round`: `round × 65536 + n`.
pub fn round_counter(round: u64, n: u16) -> u64 {
    round.wrapping_mul(1 << 16).wrapping_add(u64::from(n))
}

/// The draws of one worker's own loop: at the pedigree of its worker id and
/// incarnation, counted by its rounds.
///
/// Each choice takes a [`Rng`] stream of its own, seeded by one draw whose
/// counter is the round and the number of streams of the same purpose
/// already taken in that round ([`round_counter`]). So a choice depends on
/// the round, the purpose and the order of the loop's own choices of that
/// purpose within the round, never on choices of other purposes, on other
/// workers, or on time.
#[derive(Clone, Debug)]
pub struct NodeDraws {
    key: DrawKey,
    pedigree: [u8; 16],
    round: u64,
    taken: BTreeMap<Purpose, u16>,
}

impl NodeDraws {
    /// The draws of worker `node` in incarnation `incarnation`, under `key`.
    pub fn new(key: DrawKey, node: WorkerId, incarnation: u64) -> Self {
        NodeDraws {
            key,
            pedigree: node_pedigree(node, incarnation),
            round: 0,
            taken: BTreeMap::new(),
        }
    }

    /// The key.
    pub fn key(&self) -> &DrawKey {
        &self.key
    }

    /// The loop's round from now on. Streams taken in a round are counted
    /// again from 0 in the next.
    pub fn set_round(&mut self, round: u64) {
        if round != self.round {
            self.round = round;
            self.taken.clear();
        }
    }

    /// The round.
    pub fn round(&self) -> u64 {
        self.round
    }

    /// The next stream of `purpose` in this round.
    pub fn stream(&mut self, purpose: Purpose) -> Rng {
        Rng::new(self.seed(purpose))
    }

    /// The draw that seeds the next stream of `purpose` in this round, for
    /// a caller with a generator of its own.
    pub fn seed(&mut self, purpose: Purpose) -> u64 {
        let n = self.taken.entry(purpose).or_insert(0);
        let counter = round_counter(self.round, *n);
        *n = n.wrapping_add(1);
        draw(&self.key, &self.pedigree, purpose, counter)
    }

    /// One draw of `purpose` at this loop's pedigree, with a counter of the
    /// caller's choosing, which takes no stream.
    pub fn draw(&self, purpose: Purpose, counter: u64) -> u64 {
        draw(&self.key, &self.pedigree, purpose, counter)
    }

    /// One draw of `purpose` at another pedigree under the same key, such
    /// as a message's ([`message_pedigree`]).
    pub fn draw_at(&self, pedigree: &[u8], purpose: Purpose, counter: u64) -> u64 {
        draw(&self.key, pedigree, purpose, counter)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_draw_is_a_function_of_its_position() {
        let key = DrawKey::derive(b"lab");
        let a = draw(&key, b"call", Purpose::TwoChoices, 0);
        assert_eq!(a, draw(&key, b"call", Purpose::TwoChoices, 0));
        assert_ne!(a, draw(&key, b"call", Purpose::TwoChoices, 1));
        assert_ne!(a, draw(&key, b"call", Purpose::RetryOrder, 0));
        assert_ne!(a, draw(&key, b"cal", Purpose::TwoChoices, 0));
        assert_ne!(
            a,
            draw(&DrawKey::derive(b"lab2"), b"call", Purpose::TwoChoices, 0)
        );
    }

    #[test]
    fn index_is_in_range() {
        for n in 1..20 {
            assert_eq!(index(0, n), 0);
            assert_eq!(index(u64::MAX, n), n - 1);
        }
    }

    #[test]
    fn streams_of_a_round_are_numbered_per_purpose() {
        let mut d = NodeDraws::new(DrawKey::derive(b"lab"), 7, 1);
        d.set_round(3);
        let mut a = d.stream(Purpose::Peers);
        let mut b = d.stream(Purpose::Peers);
        assert_ne!(a.next_u64(), b.next_u64());
        // Another purpose in between changes nothing.
        let mut e = NodeDraws::new(DrawKey::derive(b"lab"), 7, 1);
        e.set_round(3);
        let _ = e.stream(Purpose::ProbeRing);
        let mut a2 = e.stream(Purpose::Peers);
        let mut a1 = NodeDraws::new(DrawKey::derive(b"lab"), 7, 1);
        a1.set_round(3);
        assert_eq!(a1.stream(Purpose::Peers).next_u64(), a2.next_u64());
        // The next round starts over.
        d.set_round(4);
        let mut c = d.stream(Purpose::Peers);
        let mut c2 = NodeDraws::new(DrawKey::derive(b"lab"), 7, 1);
        c2.set_round(4);
        assert_eq!(c.next_u64(), c2.stream(Purpose::Peers).next_u64());
        // Another incarnation draws otherwise.
        let mut other = NodeDraws::new(DrawKey::derive(b"lab"), 7, 2);
        other.set_round(4);
        let mut c3 = NodeDraws::new(DrawKey::derive(b"lab"), 7, 1);
        c3.set_round(4);
        assert_ne!(
            other.stream(Purpose::Peers).next_u64(),
            c3.stream(Purpose::Peers).next_u64()
        );
    }
}
