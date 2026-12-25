//! Which members of the view this one can count on no longer: when too few
//! members are heard here to decide whether the others crashed or are cut
//! off, no verdict on them comes, and they would stay in the view for good
//! with nothing said about them.

use noxerve_placement::WorkerId;

use super::{Event, Membership};

impl Membership {
    /// Whether this member is on the **small side**: for as many of its own
    /// rounds as a suspicion waits at most, it heard fewer members than a
    /// verdict needs witnesses, and nobody joined. Then no verdict of this
    /// member can follow, on however many members, as each needs as many
    /// heartbeats or nacks. It ends with the first round in which enough
    /// members were heard.
    ///
    /// A group of two has no small side: there each member decides alone.
    /// [`is_degraded`](Self::is_degraded) is the case in which nobody at
    /// all is heard, and comes sooner.
    pub fn is_on_small_side(&self) -> bool {
        let n = self.len();
        let need = self.config.witnesses_in(n);
        if self.left || need == 0 {
            return false;
        }
        // The round from which on fewer than `need` were heard.
        let since = match self.latest.len().checked_sub(need) {
            Some(at) => self.latest[at].0.max(self.grown),
            None => self.grown,
        };
        self.round - since > self.config.suspicion_rounds_after(n, 0)
    }

    /// Whether member `id` is **out of reach** of this one: it is not in
    /// the view (dead, left or never known), or this member hears nobody or
    /// too few to decide anything ([`is_degraded`](Self::is_degraded),
    /// [`is_on_small_side`](Self::is_on_small_side)), and `id` is not among
    /// those it hears.
    ///
    /// So a member that this one hears nothing of ends for it in one of two
    /// ways, in a bounded number of its own rounds: in a verdict, or out of
    /// reach without one. Hearing from others again undoes the second.
    /// [`Event::Reach`] tells each change that comes with no other event.
    pub fn is_out_of_reach(&self, id: WorkerId) -> bool {
        if id == self.id {
            return self.left;
        }
        !self.in_view(id) || self.hears_only().is_some_and(|few| !few.contains(&id))
    }

    /// The members this one still hears, if they are too few to decide
    /// anything; `None` while it decides. A member that was degraded, and
    /// hears one other again, decides nothing all the same, although by the
    /// clock it is not yet on the small side: it hears only those it heard
    /// since, until they are enough.
    fn hears_only(&self) -> Option<Vec<WorkerId>> {
        let n = self.len();
        let need = self.config.witnesses_in(n);
        // In a group of two the verdict follows by itself.
        if need > 0 && self.is_degraded() {
            return Some(Vec::new());
        }
        let heard_since = |since: u64| {
            let heard = (self.latest.iter()).filter(|&&(round, _)| round >= since);
            let mut heard: Vec<WorkerId> = heard.map(|&(_, m)| m).collect();
            heard.sort_unstable();
            heard
        };
        if let Some(at) = self.cut_at.filter(|_| self.cut_off.is_some()) {
            let heard = heard_since(at);
            if heard.len() < need {
                return Some(heard);
            }
        }
        self.is_on_small_side().then(|| {
            let wait = self.config.suspicion_rounds_after(n, 0);
            heard_since(self.round.saturating_sub(wait))
        })
    }

    /// Tells a change of reach, at the end of a call.
    pub(super) fn tell_reach(&mut self) {
        let now = self.hears_only();
        if now != self.cut_off {
            if now.is_none() {
                self.cut_at = None;
            } else if self.cut_off.is_none() && self.is_degraded() {
                self.cut_at = Some(self.round);
            }
            self.cut_off = now;
            self.out.events.push(Event::Reach);
        }
    }

    /// Takes in that a fresh heartbeat came from `from`: the members heard
    /// last are kept, oldest first, as many as any verdict needs witnesses.
    pub(super) fn note_heard(&mut self, from: WorkerId) {
        self.latest.retain(|&(_, m)| m != from);
        self.latest.push_back((self.round, from));
        while self.latest.len() > self.config.witnesses {
            self.latest.pop_front();
        }
    }
}
