//! Pre-votes that wait at a voter until it can grant.
//!
//! A voter that refuses a pre-vote because another member holds the hold
//! keeps it open, as long as the candidate keeps it open and its link to
//! the voter lasts. Once the voter can grant, it answers the same pre-vote
//! again, now with a yes, and to one waiter at a time: the best-ranked by
//! the hold's succession order. That order compares two members by their
//! worker ids, the group's salt and the hold's name alone, so every voter
//! ranks the same waiters alike, whatever its view and whatever it learns
//! late. The member named waits for nothing more: it asks for the grant,
//! and the voter names nobody worse until it holds or held, withdraws, its
//! link closes, or it asks again. A better-ranked member that asks is
//! named at once: so the voters that a member reaches all come to name the
//! best one, and a split of the first answers resolves.
//!
//! A candidate withdraws with the round it is at: a withdrawal ends what
//! waits of that round and older ones, never a newer pre-vote that
//! overtook it on another link.
//!
//! The hold may pass to another member while pre-votes wait, by a
//! handover, without the voter ever being free to grant. It then tells
//! the best-ranked waiter who holds now, once: that one tells the new
//! holder it is back, and a holder that does not hold lets go. A waiter
//! that the handover made the holder is told so: with a quorum of such
//! answers it asks for the epoch kept for it, and holds it also when its
//! take-over is lost.
//!
//! A waiter's pre-vote carries the state version it had when it asked. If
//! the voter is free to grant and every waiter asked under an older
//! version than the voter's, each hears `behind` once: one whose version
//! has caught up since asks again under it. A waiter that a tenure still
//! open blocks, of a member that may hold it although the voter holds for
//! nobody, hears whose tenure it is, once per tenure: it tells that member
//! it is back, and the member holds the epoch or lets go of it.

use std::collections::{BTreeMap, BTreeSet};

use noxerve_placement::{GroupSalt, View, WorkerId, place};

use super::{HoldReply, HoldRequest, HoldVoter, Refusal, RoundId, Stamp, VoterDurable};

/// The waiting pre-votes of one voter, and the member it named.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub(super) struct Waiting {
    /// The order, if set; by worker id otherwise.
    ranking: Option<(GroupSalt, Vec<u8>)>,
    /// The open pre-votes, by candidate: round and state version.
    open: BTreeMap<WorkerId, (RoundId, u64)>,
    /// The member this voter last said yes to, with the round and state
    /// version of that pre-vote, until that one or another holds, it goes,
    /// or it asks again.
    named: Option<(WorkerId, RoundId, u64)>,
    /// Whether the member named made way, and this voter names it on its
    /// release with `waits`: it has no pre-vote here, and once the naming
    /// ends nothing of it waits.
    made_way: bool,
    /// The holding that waiters were last told of: the holder, and the
    /// epoch it holds.
    told: Option<(WorkerId, Stamp)>,
    /// The holding that the waiters which rank before its holder were told
    /// of, and those told: each once per holding, as a holder that comes
    /// to hold again under a newer epoch may keep an epoch there anew.
    heard: Option<((WorkerId, Stamp), BTreeSet<WorkerId>)>,
    /// A waiter that a handover made the holder: it is told so.
    handed: Option<WorkerId>,
    /// The tenure, open here and of another member, that each waiter last
    /// heard of while nobody held: the member and its epoch. Each waiter
    /// hears of each such tenure that blocks it once.
    tenures_told: BTreeMap<WorkerId, (WorkerId, Stamp)>,
    /// The members named until the voter named another or came to hold
    /// for another, each with the round of the pre-vote it named, open
    /// here again. Once a member holds here, each hears so, whatever its
    /// rank ([`retell`](HoldVoter::retell)), as the yes it had of this
    /// voter counts no more.
    unnamed: BTreeMap<WorkerId, RoundId>,
    /// The link that each candidate's kept pre-vote came on: it waits, or
    /// stays named, as long as that link lasts, and its late answer goes
    /// on it.
    links: BTreeMap<WorkerId, u64>,
    /// The newest round that each candidate withdrew: a pre-vote of that
    /// round or an older one that comes after came late.
    withdrawn: BTreeMap<WorkerId, RoundId>,
    /// The newest round of each candidate whose pre-vote the voter let go
    /// of, answered, without a newer one: a pre-vote of an older round
    /// that comes after came late, as after a withdrawal. A copy of that
    /// round itself is the candidate asking again over the next link, as
    /// the link that took the first closed, and its answer to the first
    /// may be lost with it: it is taken as any pre-vote.
    answered: BTreeMap<WorkerId, RoundId>,
    /// The newest round of each candidate whose pre-vote the voter
    /// answered with a refusal that keeps it nowhere, as `behind` or
    /// `dead`, at once or later, without a newer one: the candidate asks
    /// again, if at all, with a newer round. A release with `waits` of an
    /// older round that comes after names nobody ([`keep_place`]), and an
    /// older pre-vote that comes after came late. A grant's round is no
    /// older than it, so a grant refused `named` keeps its round waiting
    /// all the same ([`made_way`]).
    ///
    /// [`keep_place`]: HoldVoter::keep_place
    /// [`made_way`]: HoldVoter::made_way
    sent_away: BTreeMap<WorkerId, RoundId>,
}

impl Waiting {
    /// The rounds of `member` that wait here or that the voter named.
    pub(super) fn rounds_of(&self, member: WorkerId) -> impl Iterator<Item = super::Incarnation> {
        let open = self.open.get(&member).map(|&(r, _)| r.incarnation);
        let named = (self.named)
            .filter(|&(n, ..)| n == member)
            .map(|(_, r, _)| r.incarnation);
        open.into_iter().chain(named)
    }

    /// `member` runs `incarnation` now: what an older lifetime withdrew
    /// is older than every round of this one.
    pub(super) fn forget_withdrawn(&mut self, member: WorkerId, incarnation: super::Incarnation) {
        let earlier = |w: &RoundId| crate::starts_after(incarnation, w.incarnation);
        if self.withdrawn.get(&member).is_some_and(earlier) {
            self.withdrawn.remove(&member);
        }
        if (self.answered.get(&member)).is_some_and(earlier) {
            self.answered.remove(&member);
        }
        if (self.sent_away.get(&member)).is_some_and(earlier) {
            self.sent_away.remove(&member);
        }
    }

    /// The pre-vote of `w` waits here no more, nor its naming in the
    /// voter's place.
    fn close(&mut self, w: &WorkerId) -> Option<(RoundId, u64)> {
        self.unnamed.remove(w);
        self.open.remove(w)
    }

    /// The pre-vote of `w` of `round` waits here, and what told of another
    /// round of it is over.
    fn keep(&mut self, w: WorkerId, round: RoundId, version: u64) {
        if self.unnamed.get(&w) != Some(&round) {
            self.unnamed.remove(&w);
        }
        self.open.insert(w, (round, version));
    }

    /// The pre-vote of `from` of `round` was answered and waits no more:
    /// a copy of an older one that comes later came late.
    fn let_go(&mut self, from: WorkerId, round: RoundId) {
        let answered = self.answered.entry(from).or_insert(round);
        *answered = (*answered).max(round);
    }

    /// The pre-vote of `from` of `round` was refused, and is kept nowhere:
    /// its candidate asks again, if at all, with a newer round.
    fn send_away(&mut self, from: WorkerId, round: RoundId) {
        let sent = self.sent_away.entry(from).or_insert(round);
        *sent = (*sent).max(round);
    }

    /// A stored state: a member that the voter named holds now, or held
    /// and released, and is named no more. If another member came to hold
    /// with it, by a grant or a handover, the naming ends too, also when
    /// that member held here before and released: the pre-vote of the
    /// member named waits again, as one refused while another holds, and
    /// the voter can name it, or a better one, once it is free to grant
    /// again. A waiter that a handover made the holder is told so once, in
    /// case its take-over is lost.
    pub(super) fn stored(&mut self, durable: &VoterDurable, before: &VoterDurable) {
        let Some(holder) = durable.holder.map(|h| h.worker) else {
            return;
        };
        match self.named {
            Some((n, round, _)) if n == holder && !durable.released => {
                // The waiters rank after it: they need not hear of it. Its
                // pre-vote counts as answered, so that an older one that
                // comes late waits for nothing. A release of the member
                // named answers nothing here: a pre-vote newer than the
                // release asked again since it held, and is its own; one
                // older than it waits no more ([`take_pre_vote`]).
                self.named = None;
                self.let_go(n, round);
                self.told = Some((holder, durable.highest));
            }
            Some((n, round, version))
                if !durable.released && (durable.holder != before.holder || before.released) =>
            {
                self.named = None;
                self.reopen(n, round, version);
            }
            _ => {}
        }
        if !durable.released && self.open.contains_key(&holder) {
            self.handed = Some(holder);
        }
    }

    /// `holder`, which the voter took for dead, holds here again, as
    /// membership says it is alive: it comes to hold as by a grant. The
    /// naming ends, and the pre-vote of the member named waits again, as
    /// one refused while another holds, or is answered if the holder is
    /// the member named; each waiter is told of the holder again, as what
    /// it heard while the voter took the holder for dead may be a naming.
    pub(super) fn held_again(&mut self, holder: WorkerId, highest: Stamp) {
        match self.named.take() {
            Some((n, round, _)) if n == holder => {
                self.let_go(n, round);
                self.told = Some((holder, highest));
            }
            Some((n, round, version)) => {
                self.reopen(n, round, version);
                self.told = None;
            }
            None => self.told = None,
        }
        self.heard = None;
        if self.open.contains_key(&holder) {
            self.handed = Some(holder);
        }
    }

    /// The member named before, `n`, is named no more: its pre-vote of
    /// `round` waits again, unless it made way and has none here.
    fn reopen(&mut self, n: WorkerId, round: RoundId, version: u64) {
        if !std::mem::take(&mut self.made_way) {
            self.open.insert(n, (round, version));
            self.unnamed.insert(n, round);
        }
    }

    /// The waiters told that `holder` holds: none yet if it is new.
    fn heard(&mut self, holder: (WorkerId, Stamp)) -> &mut BTreeSet<WorkerId> {
        if self.heard.as_ref().is_none_or(|&(h, _)| h != holder) {
            self.heard = Some((holder, BTreeSet::new()));
        }
        &mut self.heard.as_mut().expect("set").1
    }

    /// The best-ranked of `among`, which is not empty.
    fn best(&self, among: Vec<WorkerId>) -> WorkerId {
        match &self.ranking {
            Some((salt, name)) => {
                let view = View::new(0, among);
                place(salt, &view, b"noxerve hold", name, 1)[0]
            }
            None => among.into_iter().min().expect("a waiter"),
        }
    }
}

impl HoldVoter {
    /// Ranks waiting candidates by the succession order of the hold `name`
    /// in a group with salt `salt`.
    pub fn with_ranking(mut self, salt: GroupSalt, name: &[u8]) -> Self {
        self.rank_by(salt, name);
        self
    }

    /// Ranks waiting candidates by the succession order of the hold `name`
    /// in a group with salt `salt`, from now on.
    pub fn rank_by(&mut self, salt: GroupSalt, name: &[u8]) {
        self.waiting.ranking = Some((salt, name.to_vec()));
    }

    /// Whether the voter ranks waiters by a succession order.
    pub fn is_ranked(&self) -> bool {
        self.waiting.ranking.is_some()
    }

    /// Whether `a` ranks before `b` in the order of the waiters: never
    /// when they are the same member.
    pub fn ranks_before(&self, a: WorkerId, b: WorkerId) -> bool {
        a != b && self.waiting.best(vec![a, b]) == a
    }

    /// The member the voter named last: it said yes to it, and says yes to
    /// nobody else until that member holds, goes or asks again, or a
    /// better-ranked waiter may be named in its place.
    pub fn named(&self) -> Option<WorkerId> {
        self.waiting.named.map(|(n, ..)| n)
    }

    /// The member named, if it ranks before `from`: a grant of `from` is
    /// refused naming it ([`Refusal::Named`]).
    pub(super) fn named_before(&self, from: WorkerId) -> Option<WorkerId> {
        self.named()
            .filter(|&n| n != from && self.ranks_before(n, from))
    }

    /// The grant `request` of `from`, which came on `link`, was refused
    /// naming a better-ranked member: `from` makes way, and asks again
    /// only once this voter says more of its pre-vote. One that this
    /// voter keeps waits on; otherwise the grant's round waits in its
    /// place, unless `from` withdrew it, so that the voter's next word
    /// reaches `from` whatever became of its pre-vote here.
    fn made_way(&mut self, from: WorkerId, link: u64, request: &HoldRequest) {
        let &HoldRequest::Grant { round, version, .. } = request else {
            return;
        };
        let w = &self.waiting;
        let over =
            |seen: &BTreeMap<WorkerId, RoundId>| seen.get(&from).is_some_and(|&s| s >= round);
        if self.kept_round(from).is_some() || over(&w.withdrawn) || over(&w.answered) {
            return;
        }
        self.waiting.keep(from, round, version);
        self.waiting.links.insert(from, link);
    }

    /// The release `request` of `from`, which came on `link`, says that it
    /// makes way and waits for the hold still (`waits`): taken, with no
    /// naming here, and no waiter here that ranks before `from`, the voter
    /// names `from`, as it did before it granted it. So the hold, free
    /// again, wakes no worse-ranked waiter, which would ask in vain while
    /// `from` asks again; that new pre-vote of `from` takes the naming's
    /// place at once. The naming ends as any other: when `from` holds,
    /// withdraws, asks again, its link closes, or it dies; and a
    /// better-ranked member that asks is named in its place.
    fn keep_place(&mut self, from: WorkerId, link: u64, request: &HoldRequest, reply: &HoldReply) {
        let &HoldRequest::Release {
            round,
            successor: None,
            version,
            waits: true,
            ..
        } = request
        else {
            return;
        };
        let w = &self.waiting;
        let better = w
            .open
            .keys()
            .any(|&o| o != from && self.ranks_before(o, from));
        let withdrawn = w.withdrawn.get(&from).is_some_and(|&r| r >= round);
        // A release that comes after a newer pre-vote of its member, as one
        // sent again over the next link, takes nothing's place: that
        // pre-vote waits on, and is named as any other; or the voter
        // answered it, and its member asked again since the release. Named
        // as of the release, a member that then gave up would be named for
        // good, and every worse-ranked waiter here would wait for it.
        let newer = self.kept_round(from).is_some_and(|r| r > round)
            || [&w.answered, &w.sent_away]
                .iter()
                .any(|seen| seen.get(&from).is_some_and(|&a| a > round));
        if !matches!(reply, HoldReply::Released { .. })
            || w.named.is_some()
            || better
            || withdrawn
            || newer
        {
            return;
        }
        self.waiting.close(&from);
        self.waiting.named = Some((from, round, version));
        self.waiting.made_way = true;
        self.waiting.links.insert(from, link);
    }

    /// The candidates whose pre-votes wait here.
    pub fn waiting(&self) -> impl Iterator<Item = WorkerId> + '_ {
        self.waiting.open.keys().copied()
    }

    /// The link that `from`'s kept pre-vote came on, the one its late
    /// answer goes on.
    pub fn link(&self, from: WorkerId) -> Option<u64> {
        self.waiting.links.get(&from).copied()
    }

    /// The round of `from`'s pre-vote that waits here, or that the voter
    /// named.
    pub fn kept_round(&self, from: WorkerId) -> Option<RoundId> {
        let named = self.waiting.named.filter(|&(n, ..)| n == from);
        let open = self.waiting.open.get(&from).map(|&(r, _)| r);
        open.or(named.map(|(_, r, _)| r))
    }

    /// Takes in a pre-vote from `from`, which came on its link `link`, and
    /// the reply that [`vote`](Self::vote) gave it: a pre-vote refused
    /// because another member holds the hold, or because the voter named
    /// another, stays open, and one answered yes names its candidate. A new
    /// pre-vote of the member named ends the naming first: it asks again,
    /// so its last attempt failed. A probe, and a pre-vote of an older
    /// round than the one that waits or was named, change nothing, and so
    /// leave the link of the kept one as it was.
    pub fn take_pre_vote(
        &mut self,
        from: WorkerId,
        link: u64,
        request: &HoldRequest,
        reply: &HoldReply,
    ) {
        let &HoldRequest::PreVote {
            round,
            version,
            probe,
        } = request
        else {
            // A member granted the hold waits here no more with the
            // pre-vote of that attempt, or an older one. A grant that came
            // late, after a newer pre-vote of the member came to wait here,
            // ends nothing: the member waits for an answer to that one.
            if let HoldReply::Granted { holder, .. } = reply
                && holder.worker == from
                && let Some(&(round, _)) = self.waiting.open.get(&from)
                && round < request.round()
            {
                self.waiting.close(&from);
                self.waiting.let_go(from, round);
            }
            if let HoldReply::Refused {
                refusal: Refusal::Named { .. },
                ..
            } = reply
            {
                self.made_way(from, link, request);
            }
            // A release ends every attempt of its member older than it: a
            // member releases only between attempts, and sends a release
            // again with its round of then. A pre-vote of an older round,
            // open or named, waits no more, as after a withdraw, so that a
            // better waiter can be named; one of a newer round asked again
            // since, and stays.
            if let HoldRequest::Release { round, .. } = *request
                && let Some(older) = self.kept_round(from).filter(|&r| r < round)
            {
                self.withdraw(from, older);
            }
            self.keep_place(from, link, request, reply);
            return;
        };
        // A probe only asks for the voter's key: it waits for nothing.
        if probe {
            return;
        }
        // A pre-vote older than the one of `from` that waits here or that
        // the voter named came late, over a link that closed since: it
        // takes the place of neither, or the candidate, which withdraws
        // the old round, would wait here for nothing.
        let named = self.waiting.named.filter(|&(n, ..)| n == from);
        let kept = self.waiting.open.get(&from).map(|&(r, _)| r);
        if kept
            .into_iter()
            .chain(named.map(|(_, r, _)| r))
            .any(|r| r > round)
        {
            return;
        }
        // So did one of a round that the candidate withdrew already, or of
        // an older one, or of an older round than one that the voter let go
        // of answered or sent away: it would wait here for an attempt that
        // is over. A
        // copy of the round let go of asks again, over the next link: the
        // voter answers it, and keeps it as it answered it, or the
        // candidate would wait here for nothing.
        let w = &self.waiting;
        let late = |&answered: &RoundId| answered > round;
        if (w.withdrawn.get(&from)).is_some_and(|&w| w >= round)
            || (w.answered.get(&from)).is_some_and(late)
            || (w.sent_away.get(&from)).is_some_and(late)
        {
            return;
        }
        if self.named() == Some(from) {
            self.waiting.named = None;
        }
        self.waiting.links.insert(from, link);
        match reply {
            HoldReply::PreVote {
                refusal: Some(Refusal::Named { .. }),
                ..
            } => {
                self.waiting.keep(from, round, version);
            }
            HoldReply::PreVote {
                refusal: Some(Refusal::Held { holder }),
                ..
            } => {
                self.waiting.keep(from, round, version);
                if self.holding().map(|h| h.worker) == Some(*holder) {
                    let holding = (*holder, self.durable.highest);
                    self.waiting.told = Some(holding);
                    self.waiting.heard(holding).insert(from);
                } else if let Some(t) = self.blocks(from).filter(|t| t.holder.worker == *holder) {
                    let tenure = (*holder, t.token);
                    self.waiting.tenures_told.insert(from, tenure);
                }
            }
            // A yes names it. A member named before it, which ranks after
            // it, waits again, as one that a better waiter takes the
            // naming from ([`due`](Self::due)): its yes binds nobody, and
            // its attempt may need this voter once the better one is done.
            HoldReply::PreVote { refusal: None, .. } => {
                self.waiting.close(&from);
                let before = self.waiting.named.replace((from, round, version));
                match before.filter(|&(n, ..)| n != from) {
                    Some((n, r, v)) => self.waiting.reopen(n, r, v),
                    None => self.waiting.made_way = false,
                }
            }
            // Any other answer sends it away: a release of an older round
            // that comes after names its member nowhere ([`keep_place`]).
            _ => {
                self.waiting.close(&from);
                self.waiting.send_away(from, round);
            }
        }
    }

    /// The link `link` to `from` closed: a pre-vote that came on it waits
    /// no more, and is named no more. One that came on another link, newer
    /// or older, stays: the close of one link says nothing of another, and
    /// may be taken in after a pre-vote that came on the next one.
    pub fn link_closed(&mut self, from: WorkerId, link: u64) {
        if self.waiting.links.get(&from) != Some(&link) {
            return;
        }
        self.waiting.links.remove(&from);
        // Not a withdrawal: the candidate's attempt may go on, and ask
        // again over the next link.
        self.wait_no_more(
            from,
            RoundId {
                incarnation: u64::MAX,
                seq: u64::MAX,
            },
        );
    }

    /// The newest round that `from` withdrew here, if this voter still
    /// remembers it.
    pub fn withdrawn(&self, from: WorkerId) -> Option<RoundId> {
        self.waiting.withdrawn.get(&from).copied()
    }

    /// Forgets each round withdrawn, let go of answered, or sent away, for
    /// which `under_way(candidate, round)` is false. Only a pre-vote, a
    /// grant, or a release with `waits`, of that round or an older one that
    /// comes after reads it, so one that knows every message under way, as
    /// a model does, forgets it once none is: no answer changes, and states
    /// that differ only in it are one.
    pub fn forget_withdrawn_unless(
        &mut self,
        mut under_way: impl FnMut(WorkerId, RoundId) -> bool,
    ) {
        self.waiting
            .withdrawn
            .retain(|&from, &mut round| under_way(from, round));
        self.waiting
            .answered
            .retain(|&from, &mut round| under_way(from, round));
        self.waiting
            .sent_away
            .retain(|&from, &mut round| under_way(from, round));
    }

    /// `from` withdrew at `round`: a pre-vote of that round or an older one
    /// waits no more, and one that named it names it no more.
    pub fn withdraw(&mut self, from: WorkerId, round: RoundId) {
        let withdrawn = self.waiting.withdrawn.entry(from).or_insert(round);
        *withdrawn = (*withdrawn).max(round);
        self.wait_no_more(from, round);
    }

    /// A pre-vote of `from` of `round` or an older one waits no more, and
    /// one that named it names it no more.
    fn wait_no_more(&mut self, from: WorkerId, round: RoundId) {
        if self
            .waiting
            .open
            .get(&from)
            .is_some_and(|&(r, _)| r <= round)
        {
            self.waiting.close(&from);
        }
        if self
            .waiting
            .named
            .is_some_and(|(n, r, _)| n == from && r <= round)
        {
            self.waiting.named = None;
        }
    }

    /// The second answer that is due now, if any: once the voter can grant
    /// and names nobody alive, a yes to the best-ranked waiting pre-vote it can
    /// grant. Call it after every change of the voter's state, verdicts and
    /// lifetimes included, and after [`withdraw`](Self::withdraw).
    pub fn due(&mut self) -> Option<(WorkerId, HoldReply)> {
        // A member named whose lifetime is dead goes as if its link closed.
        if let Some((n, r, _)) = self.waiting.named
            && self.takes_for_dead(n, r.incarnation)
        {
            self.waiting.named = None;
        }
        // A waiter whose lifetime is dead waits no more: it hears so, as a
        // waiter that is behind does, and is never named.
        let dead = (self.waiting.open.iter())
            .find(|&(&w, &(r, _))| self.takes_for_dead(w, r.incarnation))
            .map(|(&w, &(r, _))| (w, r));
        if let Some((w, round)) = dead {
            self.waiting.close(&w);
            self.waiting.send_away(w, round);
            let reply = HoldReply::PreVote {
                round,
                refusal: Some(Refusal::Dead),
                highest: self.durable.highest,
            };
            return Some((w, reply));
        }
        if let Some(holder) = self.waiting.handed.take()
            && let Some((round, _)) = self.waiting.close(&holder)
        {
            self.waiting.let_go(holder, round);
            let reply = HoldReply::PreVote {
                round,
                refusal: Some(Refusal::Held { holder }),
                highest: self.durable.highest,
            };
            return Some((holder, reply));
        }
        if self.waiting.open.is_empty() {
            return None;
        }
        if let Some((named, ..)) = self.waiting.named {
            return self
                .better_than(named)
                .or_else(|| self.behind_better(named));
        }
        let open = &self.waiting.open;
        let can: Vec<WorkerId> = (open.iter())
            .filter(|&(&w, &(_, version))| self.check(w, version).is_ok())
            .map(|(&w, _)| w)
            .collect();
        if can.is_empty() {
            // Nobody holds, but no waiter may be named: each that asked
            // under an older state version than the voter's hears so once,
            // and asks again under its own version, which may have caught
            // up since. One that a tenure still open blocks is not behind:
            // told so, it would ask again at once under the same version,
            // be refused for that tenure and wait again, for ever. It
            // hears of the tenure instead (`retell`).
            let behind = (self.waiting.open.iter())
                .find(|&(&w, &(_, v))| matches!(self.check(w, v), Err(Refusal::Behind { .. })))
                .map(|(&w, &(round, _))| (w, round));
            if self.holding().is_none()
                && let Some((w, round)) = behind
            {
                self.waiting.close(&w);
                self.waiting.send_away(w, round);
                let reply = HoldReply::PreVote {
                    round,
                    refusal: Some(Refusal::Behind {
                        version: self.durable.version,
                    }),
                    highest: self.durable.highest,
                };
                return Some((w, reply));
            }
            return self.retell();
        }
        let best = self.waiting.best(can);
        let (round, version) = self.waiting.close(&best).expect("open");
        self.waiting.named = Some((best, round, version));
        self.waiting.made_way = false;
        let reply = HoldReply::PreVote {
            round,
            refusal: None,
            highest: self.durable.highest,
        };
        Some((best, reply))
    }

    /// The voter, free to grant, names `named` while a better-ranked waiter
    /// that it can grant waits: the best of those is named in its place, and
    /// `named` waits again. Checked at every answer due while the voter is
    /// free. A naming given while the voter held, to the holder's own
    /// pre-vote, stays when the holder's release of an older round comes,
    /// as one sent again after a heal; a waiter refused while the holder
    /// held would otherwise wait on a voter that names a worse-ranked
    /// member, which waits on voters that name it.
    fn better_than(&mut self, named: WorkerId) -> Option<(WorkerId, HoldReply)> {
        if self.holding().is_some() {
            return None;
        }
        let better: Vec<WorkerId> = (self.waiting.open.iter())
            .filter(|&(&w, &(_, version))| {
                self.ranks_before(w, named) && self.check(w, version).is_ok()
            })
            .map(|(&w, _)| w)
            .collect();
        if better.is_empty() {
            return None;
        }
        let best = self.waiting.best(better);
        let (round, version) = self.waiting.close(&best).expect("open");
        if let Some((n, r, v)) = self.waiting.named.replace((best, round, version)) {
            self.waiting.reopen(n, r, v);
        }
        let reply = HoldReply::PreVote {
            round,
            refusal: None,
            highest: self.durable.highest,
        };
        Some((best, reply))
    }

    /// The voter names `named`: a better-ranked waiter that the voter,
    /// free to grant, may not name only because it asked under an older
    /// state version hears `behind`, as when the voter names nobody. It
    /// asks again under its own version, which may have caught up since,
    /// and its new pre-vote is named in place of `named` as it comes
    /// ([`Self::take_pre_vote`]).
    fn behind_better(&mut self, named: WorkerId) -> Option<(WorkerId, HoldReply)> {
        if self.holding().is_some() {
            return None;
        }
        let behind = (self.waiting.open.iter())
            .map(|(&w, &(r, v))| (w, r, v))
            .filter(|&(w, ..)| self.ranks_before(w, named))
            .find(|&(w, _, v)| matches!(self.check(w, v), Err(Refusal::Behind { .. })));
        let (w, round, _) = behind?;
        self.waiting.close(&w);
        self.waiting.send_away(w, round);
        let reply = HoldReply::PreVote {
            round,
            refusal: Some(Refusal::Behind {
                version: self.durable.version,
            }),
            highest: self.durable.highest,
        };
        Some((w, reply))
    }

    /// Tells each waiter that ranks before the holder who holds now, once
    /// per holder, best-ranked first, and the best-ranked waiter, if the
    /// holder changed since waiters were last told. A waiter that ranks
    /// before the holder claims the hold from it ([`PeerMessage::Back`]),
    /// and the holder makes way: also one that only keeps an epoch here
    /// for a handover, and waits at the voters that name the waiter. Were
    /// only the best-ranked waiter told, and its claim found no way to
    /// the holder, the next one would wait here for good (protocol
    /// section 7.5). A waiter that this voter named before the holder came
    /// is told too, whatever its rank, as it counts the yes it had of this
    /// voter no longer, and would otherwise start a grant round that could
    /// not win.
    ///
    /// [`PeerMessage::Back`]: super::PeerMessage::Back
    fn retell(&mut self) -> Option<(WorkerId, HoldReply)> {
        let Some(holder) = self.holding().map(|h| h.worker) else {
            return self.retell_tenure();
        };
        let open: Vec<WorkerId> = self.waiting.open.keys().copied().collect();
        let holding = (holder, self.durable.highest);
        let heard = self.waiting.heard(holding).clone();
        let unnamed =
            |w: &WorkerId| self.waiting.unnamed.get(w) == self.waiting.open.get(w).map(|(r, _)| r);
        let before: Vec<WorkerId> = (open.iter().copied())
            .filter(|&w| !heard.contains(&w) && (self.ranks_before(w, holder) || unnamed(&w)))
            .collect();
        let best = match before.is_empty() {
            false => self.waiting.best(before),
            true => {
                if self.waiting.told == Some(holding) {
                    return None;
                }
                self.waiting.told = Some(holding);
                let best = self.waiting.best(open);
                if heard.contains(&best) {
                    return None;
                }
                best
            }
        };
        self.waiting.heard(holding).insert(best);
        self.waiting.unnamed.remove(&best);
        let (round, _) = self.waiting.open[&best];
        let reply = HoldReply::PreVote {
            round,
            refusal: Some(Refusal::Held { holder }),
            highest: self.durable.highest,
        };
        Some((best, reply))
    }

    /// Nobody holds here, but a tenure that another member may still hold
    /// blocks a waiter ([`blocks`](Self::blocks)): the waiter hears whose
    /// it is, once per tenure, and tells that member it is back; the member
    /// holds the epoch, or lets go of it, and then the next tenure that
    /// blocks the waiter is told in turn.
    fn retell_tenure(&mut self) -> Option<(WorkerId, HoldReply)> {
        let Waiting {
            open, tenures_told, ..
        } = &mut self.waiting;
        tenures_told.retain(|w, _| open.contains_key(w));
        let (waiter, round, tenure) =
            (self.waiting.open.iter()).find_map(|(&w, &(round, _))| {
                let t = self.blocks(w)?;
                let tenure = (t.holder.worker, t.token);
                (self.waiting.tenures_told.get(&w) != Some(&tenure)).then_some((w, round, tenure))
            })?;
        self.waiting.tenures_told.insert(waiter, tenure);
        let reply = HoldReply::PreVote {
            round,
            refusal: Some(Refusal::Held { holder: tenure.0 }),
            highest: self.durable.highest,
        };
        Some((waiter, reply))
    }
}
