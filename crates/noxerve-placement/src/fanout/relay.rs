//! Delivery and repair for broadcasts, as a sans-IO state machine.
//!
//! A [`Relay`] runs in every member. It pushes each message down the
//! message's [broadcast tree](super), and repairs what the tree loses:
//! the tree is the fast path, gossip is the safety net.
//!
//! - **Push.** The sender numbers its messages `1, 2, 3...` and sends each to
//!   its children in the tree for `(sender, seq)`; the sequence number is the
//!   message key. A member that receives a message for the first time
//!   delivers it and forwards it to its own children, whoever it came from,
//!   so a repaired member repairs its subtree too.
//! - **Gaps.** A member that receives `seq` from a sender after `seq - 2` knows
//!   that `seq - 1` is missing. It waits `gap_ticks` of its own ticks for
//!   the tree to deliver it, then pulls it.
//! - **Checks.** A digest lists, per sender, the highest sequence number a
//!   member has delivered. `check_ticks` ticks after a member first
//!   delivers a message, it sends its digest to its children in that
//!   message's tree, and twice that many ticks after, to its grandchildren.
//!   A child the copy did not reach learns of it from its parent, and a
//!   member whose parent crashed learns of it from its grandparent; either
//!   pulls it from the member that told it. Checks to the same member are
//!   merged into one digest.
//! - **Gossip.** As a safety net, for `digest_rounds` digests after it last
//!   delivered something new, a member also sends its digest to one member
//!   drawn at random every `digest_ticks` ticks. A member that learns of messages it
//!   lacks pulls them from the digest's sender; a member that knows more
//!   answers with its own digest, so the other side pulls. This finds what
//!   both a parent and a grandparent failed to deliver, and the last message
//!   of a burst, which no gap reveals.
//! - **Pulls.** A missing message is pulled first from whoever revealed it,
//!   or else from its parent in the tree, then from members drawn at
//!   random. A pull
//!   moves on to the next member when the one asked is reported
//!   [unreachable](Relay::unreachable) or leaves the view, or after
//!   `pull_ticks` ticks without an answer, at most `pull_attempts` times;
//!   after that the relay reports it [`Output::Lost`].
//! - **View changes.** [`Relay::set_view`] installs a new plan. Trees are
//!   recomputed on the new view, and a pending pull whose target left the
//!   view is sent again at once, to the member's parent in the new tree.
//!
//! The relay opens no sockets and reads no clock: the caller calls
//! [`Relay::tick`] at a pace of its choosing, a tick carrying no value,
//! and sends the messages it returns. Every wait is a count of those
//! ticks. Every random choice is a draw by pedigree ([`crate::draw`]): the
//! digest's member at the pedigree of the member's own loop, counted by its
//! ticks ([`Purpose::FanoutDigest`]), and the member a pull asks at the
//! pedigree of the message, `(sender, seq)`, counted by the pull's attempts
//! ([`Purpose::FanoutPull`]). No choice depends on the order of others.
//! Every message is delivered at most once per member; messages from one
//! sender may be delivered out of order.

use super::{FanoutPlan, FanoutTree};
use crate::WorkerId;
use crate::draw::{NodeDraws, Purpose, index, message_pedigree};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// A message's bytes, shared between the copies sent to several children.
pub type Payload = Arc<[u8]>;

/// Settings of a [`Relay`], in ticks of the relay's own loop and in
/// counts. The defaults suit a loop that ticks every 25 ms or so; the
/// caller picks the pace. A wait of `t` ticks lasts at least `t - 1` full
/// ticks, as the first may come at once: a gap waits 50 to 75 ms at that
/// pace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelayConfig {
    /// Most children a member forwards a message to.
    pub fanout: usize,
    /// How many ticks a gap may stay open before the missing message is
    /// pulled. Default 3.
    pub gap_ticks: u32,
    /// How many ticks after delivering a message a member checks its
    /// children (twice as many for its grandchildren). Default 3.
    pub check_ticks: u32,
    /// How many ticks a pull waits for its answer before asking another
    /// member, unless the member asked is reported unreachable or leaves
    /// the view first. Default 5.
    pub pull_ticks: u32,
    /// How many members are asked for a missing message before giving up.
    pub pull_attempts: u32,
    /// Ticks between two digests. Default 4.
    pub digest_ticks: u32,
    /// How many digests a member sends after it last delivered something new.
    pub digest_rounds: u32,
    /// How many recent messages per sender are kept to answer pulls.
    pub retain: usize,
}

impl Default for RelayConfig {
    fn default() -> Self {
        Self {
            fanout: 8,
            gap_ticks: 3,
            check_ticks: 3,
            pull_ticks: 5,
            pull_attempts: 10,
            digest_ticks: 4,
            digest_rounds: 10,
            retain: 1024,
        }
    }
}

/// What relays send each other.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Message {
    /// A broadcast message, pushed down the tree or answering a pull.
    Data {
        /// Who broadcast it.
        sender: WorkerId,
        /// Its number among the sender's messages, from 1.
        seq: u64,
        /// Its contents.
        payload: Payload,
    },
    /// A request for messages the requester is missing.
    Pull {
        /// Whose messages.
        sender: WorkerId,
        /// Which ones.
        seqs: Vec<u64>,
    },
    /// The highest sequence number the digest's sender has delivered, per
    /// sender.
    Digest {
        /// `(sender, highest seq)`, sorted by sender.
        heads: Vec<(WorkerId, u64)>,
        /// Whether this answers a digest or is a check. Such a digest is
        /// never answered.
        reply: bool,
    },
}

/// What the caller must do after a call into the relay.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Output {
    /// Send `message` to `to`.
    Send {
        /// The recipient.
        to: WorkerId,
        /// The message.
        message: Message,
    },
    /// Hand a message to the application. Happens once per message.
    Deliver {
        /// Who broadcast it.
        sender: WorkerId,
        /// Its sequence number.
        seq: u64,
        /// Its contents.
        payload: Payload,
    },
    /// A missing message could not be found after `pull_attempts` tries.
    Lost {
        /// Who broadcast it.
        sender: WorkerId,
        /// Its sequence number.
        seq: u64,
    },
}

/// What a member knows about one sender's messages.
#[derive(Debug, Default)]
struct SenderLog {
    /// Every seq up to and including this one has been delivered.
    low: u64,
    /// Delivered seqs above `low`.
    above: BTreeSet<u64>,
    /// The highest seq known to exist.
    high: u64,
    /// Recent messages, kept to answer pulls.
    kept: BTreeMap<u64, Payload>,
}

impl SenderLog {
    fn has(&self, seq: u64) -> bool {
        seq <= self.low || self.above.contains(&seq)
    }

    /// The highest seq delivered.
    fn top(&self) -> u64 {
        self.above.last().copied().unwrap_or(self.low)
    }

    fn mark(&mut self, seq: u64) {
        self.above.insert(seq);
        while self.above.remove(&(self.low + 1)) {
            self.low += 1;
        }
    }
}

#[derive(Debug)]
struct Pending {
    /// The tick at which it is pulled (again).
    due: u64,
    attempts: u32,
    /// A member known to have the message.
    hint: Option<WorkerId>,
    /// The epoch whose tree parent was last asked.
    parent_asked: Option<u64>,
    /// The member asked last.
    last: Option<WorkerId>,
}

/// The broadcast state machine of one member. See the [module
/// documentation](self).
#[derive(Debug)]
pub struct Relay {
    me: WorkerId,
    config: RelayConfig,
    plan: FanoutPlan,
    draws: NodeDraws,
    next_seq: u64,
    logs: BTreeMap<WorkerId, SenderLog>,
    pending: BTreeMap<(WorkerId, u64), Pending>,
    /// Members to send a check digest to, and at which tick.
    checks: BTreeMap<WorkerId, u64>,
    /// Digests still to send since the last new delivery.
    digests_left: u32,
    next_digest: u64,
    /// The ticks run so far.
    ticks: u64,
    trees: BTreeMap<(WorkerId, u64), FanoutTree>,
}

/// Trees cached per relay; the cache is emptied when it fills up and on
/// every view change.
const TREE_CACHE: usize = 64;
/// The most missing messages one gap or digest may open, so a bogus
/// sequence number cannot exhaust memory.
const MAX_GAP: u64 = 4096;

impl Relay {
    /// A relay for member `me`, over `plan`, drawing with `draws`: the
    /// draws of `me`'s own loop.
    pub fn new(me: WorkerId, plan: FanoutPlan, config: RelayConfig, draws: NodeDraws) -> Self {
        Self {
            me,
            config,
            plan,
            draws,
            next_seq: 1,
            logs: BTreeMap::new(),
            pending: BTreeMap::new(),
            checks: BTreeMap::new(),
            digests_left: 0,
            next_digest: 0,
            ticks: 0,
            trees: BTreeMap::new(),
        }
    }

    /// This member.
    pub fn me(&self) -> WorkerId {
        self.me
    }

    /// The plan in use.
    pub fn plan(&self) -> &FanoutPlan {
        &self.plan
    }

    /// Whether this member has delivered `seq` from `sender`.
    pub fn has(&self, sender: WorkerId, seq: u64) -> bool {
        self.logs.get(&sender).is_some_and(|l| l.has(seq))
    }

    /// How many messages this member is trying to pull.
    pub fn missing(&self) -> usize {
        self.pending.len()
    }

    /// Broadcasts `payload`. Returns its sequence number and the outputs,
    /// which include delivering it to this member.
    pub fn broadcast(&mut self, payload: Payload) -> (u64, Vec<Output>) {
        let seq = self.next_seq;
        self.next_seq += 1;
        let mut out = Vec::new();
        self.accept(self.me, self.me, seq, payload, &mut out);
        (seq, out)
    }

    /// Handles a message from `from`.
    pub fn receive(&mut self, from: WorkerId, message: Message) -> Vec<Output> {
        let mut out = Vec::new();
        match message {
            Message::Data {
                sender,
                seq,
                payload,
            } => self.accept(from, sender, seq, payload, &mut out),
            Message::Pull { sender, seqs } => {
                if let Some(log) = self.logs.get(&sender) {
                    for seq in seqs {
                        if let Some(payload) = log.kept.get(&seq) {
                            out.push(Output::Send {
                                to: from,
                                message: Message::Data {
                                    sender,
                                    seq,
                                    payload: payload.clone(),
                                },
                            });
                        }
                    }
                }
            }
            Message::Digest { heads, reply } => {
                let mut they_lack = false;
                let mut theirs = heads.iter().peekable();
                for (&sender, log) in &self.logs {
                    while theirs.next_if(|(s, _)| *s < sender).is_some() {}
                    let known = theirs
                        .peek()
                        .filter(|(s, _)| *s == sender)
                        .map_or(0, |h| h.1);
                    they_lack |= log.top() > known;
                }
                for &(sender, high) in &heads {
                    self.learn(sender, high, Some(from));
                }
                if they_lack && !reply {
                    out.push(Output::Send {
                        to: from,
                        message: Message::Digest {
                            heads: self.heads(),
                            reply: true,
                        },
                    });
                }
                self.pull_due(&mut out);
            }
        }
        out
    }

    /// Runs one tick: sends the pulls, checks and digests that are due.
    pub fn tick(&mut self) -> Vec<Output> {
        self.ticks += 1;
        let now = self.ticks;
        self.draws.set_round(now);
        let mut out = Vec::new();
        self.pull_due(&mut out);
        let due: Vec<WorkerId> = self
            .checks
            .iter()
            .filter(|(_, at)| **at <= now)
            .map(|(&w, _)| w)
            .collect();
        if !due.is_empty() {
            let heads = self.heads();
            for to in due {
                self.checks.remove(&to);
                out.push(Output::Send {
                    to,
                    message: Message::Digest {
                        heads: heads.clone(),
                        reply: true,
                    },
                });
            }
        }
        if self.digests_left > 0 && now >= self.next_digest {
            self.digests_left -= 1;
            self.next_digest = now + u64::from(self.config.digest_ticks.max(1));
            let draw = self.draws.stream(Purpose::FanoutDigest).next_u64();
            if let Some(to) = self.member_at(draw) {
                out.push(Output::Send {
                    to,
                    message: Message::Digest {
                        heads: self.heads(),
                        reply: false,
                    },
                });
            }
        }
        out
    }

    /// Whether ticks have nothing to do: no pull, check or digest waits.
    /// A caller may stop ticking an idle relay until the next call that
    /// hands it something.
    pub fn is_idle(&self) -> bool {
        self.pending.is_empty() && self.checks.is_empty() && self.digests_left == 0
    }

    /// The ticks run so far.
    pub fn ticks(&self) -> u64 {
        self.ticks
    }

    /// Installs the plan of a new view. Pulls waiting on a member that left
    /// are sent again at once.
    pub fn set_view(&mut self, plan: FanoutPlan) -> Vec<Output> {
        self.plan = plan;
        self.trees.clear();
        let now = self.ticks;
        for p in self.pending.values_mut() {
            if p.last.is_some_and(|w| !self.plan.contains(w)) {
                p.due = now;
            }
        }
        let mut out = Vec::new();
        self.pull_due(&mut out);
        out
    }

    /// The caller could not reach `member`: its link closed or failed to
    /// open, or membership suspects it. Pulls waiting on it are sent again
    /// at once, to another member.
    pub fn unreachable(&mut self, member: WorkerId) -> Vec<Output> {
        let now = self.ticks;
        for p in self.pending.values_mut() {
            if p.last == Some(member) {
                p.due = now;
            }
            if p.hint == Some(member) {
                p.hint = None;
            }
        }
        let mut out = Vec::new();
        self.pull_due(&mut out);
        out
    }

    fn accept(
        &mut self,
        from: WorkerId,
        sender: WorkerId,
        seq: u64,
        payload: Payload,
        out: &mut Vec<Output>,
    ) {
        if seq == 0 || self.has(sender, seq) {
            return;
        }
        // Everything between the last known message and this one is missing.
        self.learn(sender, seq.saturating_sub(1), None);
        let log = self.logs.entry(sender).or_default();
        log.high = log.high.max(seq);
        log.mark(seq);
        log.kept.insert(seq, payload.clone());
        while log.kept.len() > self.config.retain {
            log.kept.pop_first();
        }
        self.pending.remove(&(sender, seq));
        let now = self.ticks;
        if self.digests_left == 0 || self.next_digest < now {
            self.next_digest = now + u64::from(self.config.digest_ticks.max(1));
        }
        self.digests_left = self.config.digest_rounds;
        out.push(Output::Deliver {
            sender,
            seq,
            payload: payload.clone(),
        });
        let me = self.me;
        let check = u64::from(self.config.check_ticks.max(1));
        let (near, far) = (now + check, now + 2 * check);
        let mut checks = Vec::new();
        let tree = self.tree(sender, seq);
        for &child in tree.children(me) {
            if child != from {
                out.push(Output::Send {
                    to: child,
                    message: Message::Data {
                        sender,
                        seq,
                        payload: payload.clone(),
                    },
                });
            }
            checks.push((child, near));
            checks.extend(tree.children(child).iter().map(|&g| (g, far)));
        }
        for (to, at) in checks {
            let due = self.checks.entry(to).or_insert(at);
            *due = (*due).min(at);
        }
    }

    /// Records that `sender` has sent up to `high`, and schedules pulls for
    /// what this member lacks. `hint` has those messages.
    fn learn(&mut self, sender: WorkerId, high: u64, hint: Option<WorkerId>) {
        if sender == self.me {
            return;
        }
        let log = self.logs.entry(sender).or_default();
        if high <= log.high {
            return;
        }
        let from = log.high.max(log.low).max(high.saturating_sub(MAX_GAP)) + 1;
        log.high = high;
        let due = match hint {
            Some(_) => self.ticks,
            None => self.ticks + u64::from(self.config.gap_ticks),
        };
        for seq in from..=high {
            if !log.has(seq) {
                self.pending.entry((sender, seq)).or_insert(Pending {
                    due,
                    attempts: 0,
                    hint,
                    parent_asked: None,
                    last: None,
                });
            }
        }
    }

    fn pull_due(&mut self, out: &mut Vec<Output>) {
        let now = self.ticks;
        let due: Vec<(WorkerId, u64)> = self
            .pending
            .iter()
            .filter(|(_, p)| p.due <= now)
            .map(|(&k, _)| k)
            .collect();
        let mut batches: BTreeMap<(WorkerId, WorkerId), Vec<u64>> = BTreeMap::new();
        for (sender, seq) in due {
            let attempts = self.pending[&(sender, seq)].attempts;
            if attempts >= self.config.pull_attempts {
                self.pending.remove(&(sender, seq));
                out.push(Output::Lost { sender, seq });
                continue;
            }
            let Some(target) = self.pull_target(sender, seq) else {
                continue;
            };
            let p = self.pending.get_mut(&(sender, seq)).expect("pending");
            p.attempts += 1;
            p.last = Some(target);
            p.due = now + u64::from(self.config.pull_ticks.max(1));
            batches.entry((target, sender)).or_default().push(seq);
        }
        for ((to, sender), seqs) in batches {
            out.push(Output::Send {
                to,
                message: Message::Pull { sender, seqs },
            });
        }
    }

    /// Whom to ask for a missing message: the member that revealed it, then
    /// the parent in the current tree, then random members.
    fn pull_target(&mut self, sender: WorkerId, seq: u64) -> Option<WorkerId> {
        let epoch = self.plan.epoch();
        let p = self.pending.get_mut(&(sender, seq))?;
        if let Some(hint) = p.hint.take()
            && hint != self.me
        {
            return Some(hint);
        }
        let last = p.last;
        let attempts = p.attempts;
        if p.parent_asked != Some(epoch) {
            p.parent_asked = Some(epoch);
            let me = self.me;
            if let Some(parent) = self.tree(sender, seq).parent(me)
                && parent != me
                && Some(parent) != last
            {
                return Some(parent);
            }
        }
        // Another member than the one asked last, if a few draws find one.
        // The draws are the message's own, numbered by the pull's attempt.
        let base = u64::from(attempts) * 8;
        let pedigree = message_pedigree(sender, seq);
        let mut pick = None;
        for i in 0..8 {
            let draw = self.draws.draw_at(&pedigree, Purpose::FanoutPull, base + i);
            pick = self.member_at(draw);
            if pick != last {
                break;
            }
        }
        pick
    }

    fn tree(&mut self, sender: WorkerId, seq: u64) -> &FanoutTree {
        if self.trees.len() >= TREE_CACHE && !self.trees.contains_key(&(sender, seq)) {
            self.trees.clear();
        }
        let (plan, fanout) = (&self.plan, self.config.fanout);
        self.trees
            .entry((sender, seq))
            .or_insert_with(|| plan.tree(sender, &seq.to_be_bytes(), fanout))
    }

    fn heads(&self) -> Vec<(WorkerId, u64)> {
        // The sender's own messages are logged like any other, so they are
        // included.
        self.logs
            .iter()
            .filter(|(_, l)| l.top() > 0)
            .map(|(&s, l)| (s, l.top()))
            .collect()
    }

    /// The member other than this one that `draw` picks: by index among
    /// the others, in the plan's order.
    fn member_at(&self, draw: u64) -> Option<WorkerId> {
        let others: Vec<WorkerId> = self
            .plan
            .members()
            .iter()
            .copied()
            .filter(|&m| m != self.me)
            .collect();
        (!others.is_empty()).then(|| others[index(draw, others.len())])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::draw::DrawKey;
    use crate::{GroupSalt, View};

    fn draws(me: WorkerId, seed: u64) -> NodeDraws {
        NodeDraws::new(DrawKey::derive(&seed.to_be_bytes()), me, 1)
    }

    fn plan(epoch: u64, members: impl IntoIterator<Item = WorkerId>) -> FanoutPlan {
        FanoutPlan::new(
            &GroupSalt::derive(b"relay unit tests"),
            &View::new(epoch, members),
        )
    }

    fn config() -> RelayConfig {
        RelayConfig {
            fanout: 2,
            ..RelayConfig::default()
        }
    }

    /// Runs `n` ticks and returns everything they produced.
    fn ticks(relay: &mut Relay, n: u32) -> Vec<Output> {
        (0..n).flat_map(|_| relay.tick()).collect()
    }

    fn sends(out: &[Output]) -> Vec<(WorkerId, Message)> {
        out.iter()
            .filter_map(|o| match o {
                Output::Send { to, message } => Some((*to, message.clone())),
                _ => None,
            })
            .collect()
    }

    fn data(sender: WorkerId, seq: u64) -> Message {
        Message::Data {
            sender,
            seq,
            payload: Arc::from(&b"x"[..]),
        }
    }

    #[test]
    fn broadcast_goes_to_the_senders_children() {
        let p = plan(1, 1..=10);
        let mut relay = Relay::new(1, p.clone(), config(), draws(1, 7));
        let (seq, out) = relay.broadcast(Arc::from(&b"hi"[..]));
        assert_eq!(seq, 1);
        assert!(matches!(
            out[0],
            Output::Deliver {
                sender: 1,
                seq: 1,
                ..
            }
        ));
        let to: Vec<_> = sends(&out).into_iter().map(|(to, _)| to).collect();
        assert_eq!(to, p.tree(1, &1u64.to_be_bytes(), 2).children(1));
    }

    #[test]
    fn first_copy_is_delivered_and_forwarded_once() {
        let p = plan(1, 1..=10);
        let tree = p.tree(1, &1u64.to_be_bytes(), 2);
        let me = tree.children(1)[0];
        let mut relay = Relay::new(me, p, config(), draws(me, 7));
        let out = relay.receive(1, data(1, 1));
        let delivered = out
            .iter()
            .filter(|o| matches!(o, Output::Deliver { .. }))
            .count();
        assert_eq!(delivered, 1);
        let to: Vec<_> = sends(&out).into_iter().map(|(to, _)| to).collect();
        assert_eq!(to, tree.children(me));
        assert!(relay.receive(5, data(1, 1)).is_empty());
    }

    #[test]
    fn a_gap_is_pulled_from_the_parent_after_a_wait() {
        let p = plan(1, 1..=10);
        let me = 4;
        let mut relay = Relay::new(me, p.clone(), config(), draws(me, 7));
        relay.receive(9, data(1, 3));
        assert_eq!(relay.missing(), 2);
        assert!(
            sends(&ticks(&mut relay, 2)).is_empty(),
            "waits for the tree"
        );
        let pulls = sends(&relay.tick());
        // Seqs 1 and 2 go to their own tree parents.
        let mut asked: Vec<_> = pulls
            .iter()
            .flat_map(|(to, m)| match m {
                Message::Pull { sender: 1, seqs } => seqs.iter().map(|&s| (s, *to)).collect(),
                _ => Vec::new(),
            })
            .collect();
        asked.sort_unstable();
        let parent = |seq: u64| p.tree(1, &seq.to_be_bytes(), 2).parent(me).unwrap();
        assert_eq!(asked, vec![(1, parent(1)), (2, parent(2))]);
        relay.receive(parent(1), data(1, 1));
        relay.receive(parent(2), data(1, 2));
        assert_eq!(relay.missing(), 0);
        assert!(relay.has(1, 1) && relay.has(1, 2) && relay.has(1, 3));
    }

    #[test]
    fn digests_reveal_the_last_message() {
        let p = plan(1, 1..=10);
        let mut a = Relay::new(2, p.clone(), config(), draws(2, 1));
        let mut b = Relay::new(3, p, config(), draws(3, 2));
        a.receive(1, data(1, 1));
        // `a` gossips to someone; hand its digest to `b` instead.
        let heads = vec![(1, 1)];
        let out = b.receive(
            2,
            Message::Digest {
                heads,
                reply: false,
            },
        );
        assert_eq!(
            sends(&out),
            vec![(
                2,
                Message::Pull {
                    sender: 1,
                    seqs: vec![1]
                }
            )]
        );
        let answer = sends(&a.receive(3, sends(&out)[0].1.clone()));
        assert_eq!(answer, vec![(3, data(1, 1))]);
        b.receive(2, answer[0].1.clone());
        assert!(b.has(1, 1));
    }

    #[test]
    fn a_member_that_knows_more_answers_a_digest() {
        let p = plan(1, 1..=10);
        let mut a = Relay::new(2, p, config(), draws(2, 1));
        a.receive(1, data(1, 1));
        let out = sends(&a.receive(
            5,
            Message::Digest {
                heads: vec![],
                reply: false,
            },
        ));
        assert_eq!(
            out,
            vec![(
                5,
                Message::Digest {
                    heads: vec![(1, 1)],
                    reply: true
                }
            )]
        );
        // An answer is never answered.
        let out = a.receive(
            5,
            Message::Digest {
                heads: vec![],
                reply: true,
            },
        );
        assert!(sends(&out).is_empty());
    }

    #[test]
    fn digests_stop_after_their_rounds() {
        let p = plan(1, 1..=10);
        let mut a = Relay::new(2, p, config(), draws(2, 1));
        assert!(a.is_idle(), "a quiet relay may sleep");
        a.receive(1, data(1, 1));
        let mut digests = 0;
        while !a.is_idle() {
            digests += sends(&a.tick())
                .iter()
                .filter(|(_, m)| matches!(m, Message::Digest { reply: false, .. }))
                .count();
        }
        assert_eq!(digests, config().digest_rounds as usize);
        let c = config();
        assert!(a.ticks() >= u64::from(c.digest_rounds * c.digest_ticks) - 1);
    }

    #[test]
    fn children_and_grandchildren_are_checked() {
        let p = plan(1, 1..=20);
        let tree = p.tree(1, &1u64.to_be_bytes(), 2);
        let mut relay = Relay::new(1, p, config(), draws(1, 7));
        relay.broadcast(Arc::from(&b"x"[..]));
        let checked = |out: Vec<Output>| -> Vec<WorkerId> {
            let mut to: Vec<_> = sends(&out)
                .into_iter()
                .filter(|(_, m)| matches!(m, Message::Digest { reply: true, .. }))
                .map(|(to, _)| to)
                .collect();
            to.sort_unstable();
            to
        };
        let mut children = tree.children(1).to_vec();
        children.sort_unstable();
        let mut grandchildren: Vec<_> = children
            .iter()
            .flat_map(|&c| tree.children(c).to_vec())
            .collect();
        grandchildren.sort_unstable();
        assert!(checked(ticks(&mut relay, 2)).is_empty());
        assert_eq!(checked(relay.tick()), children);
        assert!(checked(ticks(&mut relay, 2)).is_empty());
        assert_eq!(checked(relay.tick()), grandchildren);
    }

    #[test]
    fn a_view_change_resends_pulls_to_the_new_parent() {
        let p1 = plan(1, 1..=10);
        // A member whose parent for (1, 1) is not the sender itself.
        let tree = p1.tree(1, &1u64.to_be_bytes(), 2);
        let me = (2..=10)
            .find(|&w| tree.parent(w).is_some_and(|p| p != 1))
            .expect("a member two levels down");
        let mut relay = Relay::new(me, p1.clone(), config(), draws(me, 7));
        relay.receive(9, data(1, 2));
        let pulls = sends(&ticks(&mut relay, 3));
        let (old_parent, _) = pulls[0];
        assert_eq!(Some(old_parent), tree.parent(me));
        // The parent dies; the new view leaves it out.
        let p2 = plan(2, (1..=10).filter(|&w| w != old_parent));
        let out = sends(&relay.set_view(p2.clone()));
        let new_parent = p2.tree(1, &1u64.to_be_bytes(), 2).parent(me).unwrap();
        assert_eq!(
            out,
            vec![(
                new_parent,
                Message::Pull {
                    sender: 1,
                    seqs: vec![1]
                }
            )]
        );
    }

    #[test]
    fn a_message_nobody_has_is_reported_lost() {
        let p = plan(1, 1..=10);
        let mut relay = Relay::new(4, p, config(), draws(4, 7));
        relay.receive(9, data(1, 2));
        let mut lost = Vec::new();
        let mut pulls = 0;
        while relay.missing() > 0 {
            for o in relay.tick() {
                match o {
                    Output::Lost { sender, seq } => lost.push((sender, seq)),
                    Output::Send {
                        message: Message::Pull { .. },
                        ..
                    } => pulls += 1,
                    _ => {}
                }
            }
        }
        assert_eq!(lost, vec![(1, 1)]);
        assert_eq!(pulls, config().pull_attempts);
        assert_eq!(relay.missing(), 0);
    }

    #[test]
    fn a_pull_moves_on_at_once_when_its_member_is_unreachable() {
        let p = plan(1, 1..=10);
        let me = 4;
        let mut relay = Relay::new(me, p, config(), draws(me, 7));
        relay.receive(9, data(1, 2));
        let pulls = sends(&ticks(&mut relay, 3));
        let (asked, _) = pulls[0];
        let again = sends(&relay.unreachable(asked));
        assert_eq!(again.len(), 1, "{again:?}");
        assert_ne!(again[0].0, asked);
        assert!(matches!(&again[0].1, Message::Pull { sender: 1, seqs } if seqs == &[1]));
        // Others' pulls are not touched.
        assert!(sends(&relay.unreachable(99)).is_empty());
    }
}
