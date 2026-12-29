//! How a copy asks: what it asks of whom, and what it makes of the
//! answers.

use std::collections::{BTreeMap, BTreeSet};

use noxerve_placement::WorkerId;

use super::answer::above;
use super::{Cause, Follow, Known, Output, Peer, Phase, Reconciler, Task};
use crate::reconcile::message::{Ask, Body, Claim, Cover, ENTRY, Message, Reply, least, weight_of};
use crate::reconcile::{Digest, Item, Name, Range, Ranges};

impl<N: Name, I: Item<N>> Reconciler<N, I> {
    /// Takes `range` from the question that `from` has not answered yet. If
    /// it keeps it for later, other sources are asked meanwhile. Gives what
    /// the question knew of the answer, if it followed an answer by rank:
    /// the most that it may cover, and the names it claimed.
    pub(super) fn answered(&mut self, from: WorkerId, range: &Range<N>, later: bool) -> Known<N> {
        let mut known = Known::default();
        let Some(peer) = self.peers.get_mut(&from) else {
            return known;
        };
        for (task, shared) in std::mem::take(&mut peer.open) {
            let met = task.range.meet(range);
            if met.is_empty() {
                peer.open.push((task, shared));
                continue;
            }
            if let Some(follow) = &task.follows {
                let most = known.most.map_or(follow.covers, |m| m.min(follow.covers));
                known.most = Some(most);
                if let Some(names) = &follow.names {
                    known
                        .named
                        .get_or_insert_with(Vec::new)
                        .extend(names.clone());
                }
            }
            let mut rest = Ranges::none();
            rest.insert(task.range.clone());
            rest.remove(range);
            for r in rest.iter() {
                let mut rest = task.clone();
                (rest.range, rest.theirs) = (r.clone(), None);
                peer.open.push((rest, shared));
            }
            if later && shared {
                let mut kept = task;
                kept.theirs = kept.theirs.filter(|_| met == kept.range);
                kept.range = met;
                kept.kept_by.insert(from);
                kept.follows = None;
                self.shared.push_back(kept);
            }
        }
        known
    }

    /// The parts of `range` that an answer named, if they are in order.
    pub(super) fn parts_of(
        range: &Range<N>,
        parts: &[(Option<N>, Digest)],
    ) -> Option<Vec<Task<N>>> {
        let mut tasks: Vec<Task<N>> = Vec::with_capacity(parts.len());
        for (at, (from, digest)) in parts.iter().enumerate() {
            let from = if at == 0 { &range.from } else { from }.clone();
            if let Some(last) = tasks.last_mut() {
                last.range.to = Some(from.clone()?);
            }
            let part = Range::new(from, range.to.clone());
            tasks.push(Task::new(part, Some(*digest)));
        }
        let placed = |t: &Task<N>| !t.range.is_empty() && range.covers(&t.range);
        (!tasks.is_empty() && tasks.iter().all(placed)).then_some(tasks)
    }

    pub(super) fn take_answer(
        &mut self,
        from: WorkerId,
        replies: Vec<Reply<N, I>>,
        changed: &mut Vec<(N, I)>,
        out: &mut Vec<Output<N, I>>,
    ) {
        let cause = || Cause::Source(from);
        let mut give = Vec::new();
        // What it holds more of than it can give in this message.
        let mut again = Ranges::none();
        let mut checks = Vec::new();
        let mut room = self.limits.piece;
        for Reply {
            range,
            body,
            covers,
        } in replies
        {
            let parts = match &body {
                Body::Parts(parts) => {
                    let Some(parts) = Self::parts_of(&range, parts) else {
                        out.push(Output::Broken(from));
                        break;
                    };
                    parts
                }
                _ => Vec::new(),
            };
            let known = self.answered(from, &range, body == Body::Later);
            let covers = known.most.map_or(covers, |most| covers.min(most));
            match body {
                Body::Later => continue,
                Body::Equal => {}
                Body::Lacks(items) => self.take(items, changed),
                Body::Items(theirs) => {
                    self.take(theirs.clone(), changed);
                    let lacks = self.lacks(&range, &theirs, room);
                    if let Some(left) = Self::offer(lacks, &range, &mut give, &mut room) {
                        again.insert(left);
                    }
                }
                Body::Ranked(lacks, wants, theirs) => {
                    self.take(lacks, changed);
                    // Where it wants nothing, this copy now holds what that
                    // one does, unless items of equal rank differ: then the
                    // digests of those names differ, and it asks with its
                    // items.
                    let wanted: BTreeSet<&N> = wants.iter().filter(|n| range.contains(n)).collect();
                    let mine = match &known.named {
                        Some(names) => self.check(
                            names
                                .iter()
                                .filter(|n| range.contains(n) && !wanted.contains(n)),
                        ),
                        None => self.check_range(&range, &wanted),
                    };
                    if mine != theirs {
                        self.follow(from, range, None, covers);
                        continue;
                    }
                    let held = wants.iter().filter(|n| range.contains(n));
                    let items =
                        held.filter_map(|n| Some((n.clone(), self.content.get(n)?.clone())));
                    let offered = (items.collect(), None);
                    if let Some(left) = Self::offer(offered, &range, &mut give, &mut room) {
                        again.insert(left);
                    }
                }
                Body::Ranks(theirs) => {
                    let ranks: BTreeMap<&N, &u128> = theirs.iter().map(|(n, r)| (n, r)).collect();
                    let (lacks, left) =
                        self.newer(&range, room, |n, i| above(i, ranks.get(n).copied()));
                    let weight = weight_of(&lacks);
                    let none = lacks.is_empty();
                    let fits = weight <= room || give.is_empty();
                    if fits {
                        room = room.saturating_sub(weight);
                        give.extend(lacks);
                    }
                    let behind = theirs.iter().any(|(name, rank)| {
                        self.content
                            .get(name)
                            .is_none_or(|mine| mine.rank().is_none_or(|m| m < *rank))
                    });
                    // What it could not give is given once it asks again,
                    // and what the other copy holds more of, it asks for by
                    // the ranks it holds of those names. Each item crosses
                    // once: the other copy asks nothing of this range. If
                    // each rank is equal to one this copy holds, and it
                    // holds nothing more here, the copies still differ, or
                    // the other one would have said so: equal ranks of items
                    // that differ. Then it asks with its items.
                    let tied = none && left.is_none() && !behind;
                    if fits && left.is_none() && (behind || tied) {
                        let names = theirs.into_iter().map(|(n, _)| n).collect();
                        self.follow(from, range, (!tied).then_some(names), covers);
                        continue;
                    }
                    if !fits || left.is_some() {
                        if self.covers_by(covers, &range) {
                            self.shared.push_front(Task::new(range, None));
                        } else {
                            self.ask_again(from, range);
                        }
                        continue;
                    }
                    // Once the other copy took what it is given, it holds
                    // what this one does here, unless items of equal rank
                    // differ: it checks.
                    checks.push((range.clone(), self.check_range(&range, &BTreeSet::new())));
                }
                Body::Parts(_) => {
                    // The first of them is asked first: what is left to ask
                    // stays small.
                    for part in parts.into_iter().rev() {
                        if part.theirs == Some(self.content.digest(&part.range)) {
                            self.cover(part.range, covers, cause, out);
                        } else if self.covers_by(covers, &part.range) {
                            self.shared.push_front(part);
                        } else {
                            self.peers.entry(from).or_default().tasks.push_front(part);
                        }
                    }
                    continue;
                }
            }
            self.cover(range, covers, cause, out);
        }
        // Asked about first, in the order of their names.
        let again: Vec<Range<N>> = again.iter().cloned().collect();
        for range in again.into_iter().rev() {
            self.ask_again(from, range);
        }
        // In the order of their names, each once.
        give.sort_by(|a, b| a.0.cmp(&b.0));
        give.dedup_by(|later, kept| {
            let same = later.0 == kept.0;
            if same {
                kept.1.join(&later.1);
            }
            same
        });
        // In order and apart, as replies to questions about ranges apart
        // are: one that meets the one before is left out.
        checks.sort_by(|a: &(Range<N>, Digest), b| a.0.from.cmp(&b.0.from));
        let mut end: Option<Option<N>> = None;
        checks.retain(|(r, _)| {
            let apart = end
                .as_ref()
                .is_none_or(|to| matches!((to, &r.from), (Some(to), Some(from)) if to <= from));
            if apart {
                end = Some(r.to.clone());
            }
            apart
        });
        // At most `parts` of them, as no reader takes more: neighbours join
        // into their span, whose digest is checked instead. A wider range
        // that differs costs one comparison more, no more. What a gift asks
        // the other copy to compare never holds a name that this copy still
        // asks about, so a span ends before such a name. Spans that no gift
        // can hold, it checks when it asks again.
        let most = self.limits.parts;
        if checks.len() > most {
            let per = checks.len().div_ceil(most);
            let asking = self.asking();
            let mut runs: Vec<Vec<(Range<N>, Digest)>> = Vec::new();
            for check in checks {
                let joins = runs
                    .last()
                    .and_then(|run| run.first())
                    .is_some_and(|(first, _)| {
                        let span = Range::new(first.from.clone(), check.0.to.clone());
                        asking.within(&span).is_empty()
                    });
                match runs.last_mut() {
                    Some(run) if joins => run.push(check),
                    _ => runs.push(vec![check]),
                }
            }
            let mut groups: Vec<&[(Range<N>, Digest)]> =
                runs.iter().flat_map(|run| run.chunks(per)).collect();
            if groups.len() > most {
                groups = runs.iter().map(Vec::as_slice).collect();
            }
            let spans: Vec<Range<N>> = groups
                .iter()
                .map(|c| Range::new(c[0].0.from.clone(), c[c.len() - 1].0.to.clone()))
                .collect();
            let (held, asked) = spans.split_at(spans.len().min(most));
            let checked = held.iter().map(|span| {
                let digest = self.check_range(span, &BTreeSet::new());
                (span.clone(), digest)
            });
            checks = checked.collect();
            for span in asked.iter().rev() {
                self.ask_again(from, span.clone());
            }
        }
        if !give.is_empty() || !checks.is_empty() {
            out.push(Output::Send(from, Message::Give(give, checks)));
        }
    }

    /// Whether a source that answered `covers` of `range` is to cover it.
    pub(super) fn covers_by(&self, covers: Cover, range: &Range<N>) -> bool {
        covers != Cover::No && self.phase == Phase::Listed && !self.covered.covers(range)
    }

    /// Asks `from` again about `range`, which it answered by rank and
    /// covered so: by the names it named, or by its items if `names` is
    /// none. It alone is asked so.
    pub(super) fn follow(
        &mut self,
        from: WorkerId,
        range: Range<N>,
        names: Option<Vec<N>>,
        covers: Cover,
    ) {
        let cover = self.covers_by(covers, &range);
        let mut task = Task::new(range, None);
        task.follows = Some(Follow {
            names,
            covers,
            cover,
        });
        self.peers.entry(from).or_default().tasks.push_front(task);
    }

    /// Adds `lacks`, what the other copy of `range` lacks, to what is given
    /// it, if it fits `room` or nothing is given yet. Gives the part of
    /// `range` whose items are not given, if there is one.
    pub(super) fn offer(
        (lacks, left): (Vec<(N, I)>, Option<N>),
        range: &Range<N>,
        give: &mut Vec<(N, I)>,
        room: &mut u64,
    ) -> Option<Range<N>> {
        let weight = weight_of(&lacks);
        if weight > *room && !give.is_empty() {
            return Some(range.clone());
        }
        *room = room.saturating_sub(weight);
        give.extend(lacks);
        left.map(|left| Range::new(Some(left), range.to.clone()))
    }

    /// The names that this copy still asks about, of any copy, in questions
    /// under way, in ranges it is to ask about, in those that any source may
    /// be asked about, and in comparisons that wait.
    fn asking(&self) -> Ranges<N> {
        let mut asking = Ranges::none();
        for peer in self.peers.values() {
            let open = peer.open.iter().map(|(task, _)| task);
            for task in open.chain(&peer.tasks) {
                asking.insert(task.range.clone());
            }
        }
        for task in &self.shared {
            asking.insert(task.range.clone());
        }
        for (_, ranges, _) in &self.later {
            for range in ranges.iter() {
                asking.insert(range.clone());
            }
        }
        asking
    }

    /// Asks `of` about `range` again, in this exchange, to give it what this
    /// copy holds more of there and could not give yet. The other copy is
    /// never told to ask for it, since an exchange of its own would ask
    /// about names that this one still asks about, and the same item could
    /// cross twice.
    pub(super) fn ask_again(&mut self, of: WorkerId, range: Range<N>) {
        let task = Task::new(range, None);
        self.peers.entry(of).or_default().tasks.push_front(task);
    }

    /// The next range to ask `of` about, and whether any source could be
    /// asked instead.
    pub(super) fn next_task(&mut self, of: WorkerId, source: bool) -> Option<(Task<N>, bool)> {
        if let Some(peer) = self.peers.get_mut(&of) {
            while let Some(task) = peer.tasks.pop_front() {
                if task.theirs != Some(self.content.digest(&task.range)) {
                    let cover = task.follows.as_ref().is_some_and(|f| f.cover);
                    return Some((task, cover));
                }
            }
        }
        if !source {
            return None;
        }
        loop {
            let at = self.shared.iter().position(|t| !t.kept_by.contains(&of))?;
            let task = self.shared.remove(at)?;
            let mut missing = self.covered.missing(&task.range);
            if missing.is_empty() {
                continue;
            }
            let next = missing.remove(0);
            let part = |range: Range<N>| Task {
                theirs: task.theirs.filter(|_| range == task.range),
                range,
                kept_by: task.kept_by.clone(),
                follows: None,
            };
            for r in missing.into_iter().rev() {
                self.shared.push_front(part(r));
            }
            return Some((part(next), true));
        }
    }

    /// Asks `of` as much as it can answer in one message.
    pub(super) fn ask(&mut self, of: WorkerId, source: bool, out: &mut Vec<Output<N, I>>) {
        let (mut asks, mut open) = (Vec::new(), Vec::new());
        let (mut question, mut answer) = (0, 0);
        while asks.len() < self.limits.parts
            && let Some((task, cover)) = self.next_task(of, source)
        {
            let (_, weight) = self.content.size(&task.range);
            let follows = task.follows.as_ref().map(|f| f.names.as_ref());
            let claim = if let Some(Some(names)) = follows {
                let within = names.iter().filter(|n| task.range.contains(n));
                let rank = |n: &N| self.content.get(n).and_then(Item::rank);
                Claim::Named(within.map(|n| (n.clone(), rank(n))).collect())
            } else if let Some(None) = follows {
                let items = self.content.iter(&task.range);
                Claim::Items(items.map(|(n, i)| (n.clone(), i.clone())).collect())
            } else if weight <= self.limits.eager {
                match self.ranks(&task.range) {
                    Some(ranks) => Claim::Ranks(ranks),
                    None => {
                        let items = self.content.iter(&task.range);
                        Claim::Items(items.map(|(n, i)| (n.clone(), i.clone())).collect())
                    }
                }
            } else {
                Claim::Digest(self.content.digest(&task.range))
            };
            let piece = self.limits.piece;
            question += ENTRY + task.range.weight() + Self::claim_weight(&claim);
            // To a copy that holds nothing here comes all there is, and to
            // another one a few items, or the digests of the parts.
            let most = if weight == 0 {
                piece
            } else {
                let part = task.range.weight() + Digest::WEIGHT;
                self.limits.eager.max(self.limits.parts as u64 * part)
            };
            answer += least(&task.range) + task.theirs.map_or(most, |d| d.length.min(most));
            if !asks.is_empty() && (question > piece || answer > piece) {
                if cover && task.follows.is_none() {
                    self.shared.push_front(task);
                } else {
                    self.peers.entry(of).or_default().tasks.push_front(task);
                }
                break;
            }
            asks.push(Ask {
                range: task.range.clone(),
                claim,
                cover,
            });
            open.push((task, cover));
        }
        if !asks.is_empty() {
            self.peers.entry(of).or_default().open = open;
            out.push(Output::Send(of, Message::Question(asks)));
        }
    }

    /// Asks every copy that has no question under way and is to be asked.
    pub(super) fn ask_all(&mut self, out: &mut Vec<Output<N, I>>) {
        let free = |p: &Peer<N>| !p.resting && p.open.is_empty();
        let mut sources = Vec::new();
        if self.phase == Phase::Listed {
            let up = |w: &WorkerId| self.peers.get(w).is_none_or(|p| !p.resting);
            sources.extend(self.sources.iter().copied().filter(up));
            sources.truncate(self.limits.sources);
        }
        let with_tasks = self.peers.iter().filter(|(_, p)| !p.tasks.is_empty());
        let mut all: Vec<WorkerId> = with_tasks.map(|(w, _)| *w).collect();
        all.extend(
            sources
                .iter()
                .filter(|w| !all.contains(w))
                .copied()
                .collect::<Vec<_>>(),
        );
        for w in all {
            if self.peers.get(&w).is_none_or(free) {
                self.ask(w, sources.contains(&w), out);
            }
        }
        // An exchange that it asked in ends with the last answer, and the
        // comparisons with that copy with it, unless another one waits.
        for (w, p) in std::mem::take(&mut self.peers) {
            if p.resting || !p.is_idle() {
                self.peers.insert(w, p);
            } else if p.comparing.is_some() && !self.waits_for(w) {
                out.push(Output::Compared {
                    with: w,
                    completed: true,
                });
            }
        }
    }

    /// Asks `of` for whatever this copy does not cover, when nobody who
    /// must cover it is left.
    pub(super) fn ask_remaining(&mut self, of: WorkerId) {
        let missing = self.covered.missing(&Range::all());
        let tasks = missing.into_iter().map(|r| Task::new(r, None));
        self.peers.entry(of).or_default().tasks.extend(tasks);
    }

    /// The link to `w` closed. What any source can answer goes to another,
    /// and the comparison it ran waits again, if `w` is in the view.
    pub(super) fn close(&mut self, w: WorkerId) {
        self.kept.remove(&w);
        // A gift that the link carried is gone with it.
        self.lent.remove(&w);
        if let Some(peer) = self.peers.remove(&w) {
            if let Some((ranges, differs)) = peer.comparing
                && self.view.contains(&w)
            {
                self.wait(w, ranges, differs);
            }
            // A question by name is one for this copy alone: another source
            // is asked about the whole range.
            let waiting = peer.tasks.into_iter().filter_map(|t| {
                let cover = t.follows.as_ref().is_some_and(|f| f.cover);
                cover.then_some((t, true))
            });
            for (mut task, shared) in peer.open.into_iter().chain(waiting).rev() {
                if shared {
                    task.follows = None;
                    self.shared.push_front(task);
                }
            }
        }
        // It keeps no question any more, whoever was asked meanwhile.
        let open = self.peers.values_mut().flat_map(|p| &mut p.open);
        for t in self.shared.iter_mut().chain(open.map(|(t, _)| t)) {
            t.kept_by.remove(&w);
        }
    }
}
