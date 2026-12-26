//! The watches of workers in limbo: each asks the workers at its addresses
//! to say once the start that admitted it is gone. A watch ends
//! with that word, or without one, as when the word is lost or the link
//! closes; one that ended so is asked again on a later round.

use super::*;

impl World {
    /// The events of the watches of worker `i`, in limbo, through each of
    /// its addresses: a watch asked, again once one ended without a word
    /// (planted `NoRewatch`: never again); one under way that ends without
    /// a word; and a word of a member, once the start that admitted `i` is
    /// not in the group, or a later one is, or of that later start itself,
    /// which is up, joining or not, once its incarnation is greater
    /// (planted `NoSuccessor`: never). Planted `Deaf`, and `Limbo`, which
    /// takes that start for gone in no way, take no word.
    pub(super) fn watch_events(&self, s: &Setting, i: usize, events: &mut Vec<Event>) {
        let Some(&(through, start, incarnation)) = self.admitted_by.get(&i) else {
            return;
        };
        let gone = self.workers[through] != Worker::Member || self.starts[through] > start;
        let later = self.incarnations[through] > incarnation && s.rule != Rule::NoSuccessor;
        let says = |j: usize| match j == through {
            true => later && self.is_up(through),
            false => gone && self.workers[j] == Worker::Member,
        };
        for &j in &s.addresses[i] {
            match self.watches.get(&(i, j)) {
                None if s.can_reach(i, j) && self.is_up(j) => events.push(Event::Watch(i, j)),
                Some(false) if s.rule != Rule::NoRewatch && s.can_reach(i, j) && self.is_up(j) => {
                    events.push(Event::Watch(i, j));
                }
                Some(true) => {
                    if self.losses > 0 {
                        events.push(Event::Lost(i, j));
                    }
                    if says(j) && !matches!(s.rule, Rule::Deaf | Rule::Limbo) {
                        events.push(Event::Verdict(i, j));
                    }
                }
                _ => {}
            }
        }
    }

    /// Worker `i`, in limbo, asks `j` to watch the start that admitted it.
    /// A joining start of that worker that the watch names a start of its
    /// own with the same count, which it does not pass, learns of it: it
    /// goes on as the start after it, as on a refusal of a member that knows
    /// it (planted `Untaught`: it does not).
    pub(super) fn watch(&mut self, s: &Setting, i: usize, j: usize) -> Result<(), String> {
        self.watches.insert((i, j), true);
        let &(through, start, incarnation) = self.admitted_by.get(&i).expect("an admitter");
        let joining = matches!(self.workers[j], Worker::Joining(_));
        let ties = self.incarnations[j] == incarnation && self.starts[j] > start;
        if j != through || !joining || !ties || s.rule == Rule::Untaught {
            return Ok(());
        }
        self.incarnations[j] = incarnation + 1;
        self.stored[j] = false;
        self.held.retain(|&(w, _), _| w != j);
        let incarnation = incarnation + 1;
        self.input(
            s,
            j,
            Input::Raised {
                at: None,
                incarnation,
            },
        )
    }

    /// Worker `i` heard of the start of `j` that is up now.
    pub(super) fn learn(&mut self, i: usize, j: usize) {
        let learned = self.learned.entry((i, j)).or_default();
        *learned = self.starts[j].max(*learned);
    }

    /// Worker `i` stops: its watches end, and so do those through it,
    /// without a word.
    pub(super) fn end_watches(&mut self, i: usize) {
        self.watches.retain(|&(w, _), _| w != i);
        for ((_, j), open) in &mut self.watches {
            if *j == i {
                *open = false;
            }
        }
    }
}
