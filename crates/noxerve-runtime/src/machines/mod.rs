//! The core of a worker: its state machines ([`noxerve_machine::Machine`]),
//! which decide everything and act on nothing (docs/architecture.md, "The
//! deterministic core"). Their driver, today [`crate::mesh::Mesh`], feeds
//! them inputs and carries out their outputs; nothing here reads a clock,
//! spawns a task, takes a lock or draws from the operating system.

pub(crate) mod blobs;
pub(crate) mod calls;
pub(crate) mod effects;
pub(crate) mod join;
pub(crate) mod leave;
pub(crate) mod links;
pub(crate) mod pacer;
pub(crate) mod pins;
pub(crate) mod view;

#[cfg(test)]
mod catch_up;
#[cfg(test)]
mod first_set;
#[cfg(test)]
mod lost_set;
#[cfg(test)]
mod sim;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};

use noxerve_machine::Machine;
use noxerve_membership::Status;
use noxerve_placement::{View, WorkerId};

use crate::worker::Event;

/// The core so far, the composite of the state machines built, wired as
/// the driver drives them. A tick of the pacer reaches `view`, then the
/// `blobs` machine of each declared object, whose rounds end once the
/// worker leaves. The other machines take no tick. `links`, `leave` and
/// `pins` act on the inputs that events give them, and the attempts of
/// `effects` count no ticks, since each input they take carries the tick
/// it came at. The `view` machine runs once the
/// worker starts; an input for it before then is dropped, and so is one for
/// `pins`. The view changes and the first view's completion that `view`
/// gives reach the other machines in the same step, after `view`'s own
/// outputs.
#[derive(Clone)]
pub(crate) struct Core {
    pub(crate) links: links::LinksMachine,
    pub(crate) view: Option<view::ViewMachine>,
    pub(crate) calls: calls::Calls,
    /// Whether this worker heard nobody after the last step of the view.
    quiet: bool,
    /// The count of the pacer's ticks, as the last tick gave it.
    now: u64,
    pub(crate) effects: effects::Effects,
    pub(crate) leave: leave::Leave,
    pub(crate) pins: Option<pins::Pins>,
    /// The declared `blob` objects, by name.
    pub(crate) blobs: BTreeMap<String, blobs::Blobs>,
    /// When their rounds come.
    blob_round: pacer::Every,
    /// The members membership suspected at the last of those rounds.
    suspected: BTreeSet<WorkerId>,
    /// A planted fault: report every suspect at every round, not only
    /// those newly suspected.
    #[cfg(test)]
    every_round: bool,
    /// For a test, the first view's completion does not reach `pins`, as
    /// when a member buried before the join holds it back for ever.
    #[cfg(test)]
    pub(crate) holds_first_view: bool,
}

/// One input to the core.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Input {
    /// A tick of the pacer, for every machine: the count of its ticks.
    Tick(u64),
    /// An input for `links`.
    Links(links::Input),
    /// An input for `view`.
    View(view::Input),
    /// An input for `calls`.
    Calls(calls::Input),
    /// An input for `effects`.
    Effects(effects::EffectsInput),
    /// An input for `pins`.
    Pins(pins::Input),
    /// An input for `leave`.
    Leave(leave::Input),
    /// An input for the `blobs` machine of the object with this name.
    Blobs(String, blobs::Input),
}

/// One output of the core, tagged with the machine that gave it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Output {
    /// From `links`.
    Links(links::Output),
    /// From `view`.
    View(view::Output),
    /// From `calls`.
    Calls(calls::Output),
    /// From `effects`: an output of the attempt with this number.
    Effects(u64, effects::Output),
    /// From `pins`.
    Pins(pins::Output),
    /// From `leave`.
    Leave(leave::Output),
    /// From `blobs`: an output of the object with this name.
    Blobs(String, blobs::Output),
}

impl Core {
    /// The core of a worker before it starts: no view yet.
    pub(crate) fn new(
        calls: calls::Calls,
        blobs: BTreeMap<String, blobs::Blobs>,
        pins: Option<pins::Pins>,
    ) -> Self {
        Self {
            links: links::LinksMachine::default(),
            view: None,
            calls,
            quiet: false,
            now: 0,
            effects: effects::Effects::default(),
            leave: leave::Leave::default(),
            pins,
            blobs,
            blob_round: pacer::Every::pace(blobs::ROUND),
            suspected: BTreeSet::new(),
            #[cfg(test)]
            every_round: false,
            #[cfg(test)]
            holds_first_view: false,
        }
    }

    fn calls(&mut self, input: calls::Input, out: &mut Vec<Output>) {
        let mut o = Vec::new();
        self.calls.step(input, &mut o);
        out.extend(o.into_iter().map(Output::Calls));
    }

    fn links(&mut self, input: links::Input, out: &mut Vec<Output>) {
        let mut o = Vec::new();
        self.links.step(input, &mut o);
        out.extend(o.into_iter().map(Output::Links));
    }

    fn view(&mut self, input: view::Input, out: &mut Vec<Output>) {
        let Some(view) = self.view.as_mut() else {
            return;
        };
        let asks = match &input {
            view::Input::Join(addrs) => addrs.len(),
            _ => 0,
        };
        let mut o = Vec::new();
        view.step(input, &mut o);
        // A join through no address but the worker's own is done at once.
        if asks > 0 && !view.membership().is_joined() {
            self.leave
                .step(leave::Input::Joining(asks), &mut Vec::new());
        }
        // The wiring: `calls` forgets the load of workers that left and
        // moves calls on that wait for one in doubt, `blobs` repairs the
        // replica sets, `leave` learns who is there to take the maps over,
        // and `pins` takes in every view and the first view's completion.
        let mut others: Vec<leave::Input> = o
            .iter()
            .filter_map(|o| match o {
                view::Output::Gone(id) => Some(leave::Input::Gone(*id)),
                view::Output::Event(Event::Joined(peer)) => Some(leave::Input::Joined(peer.worker)),
                // Only a join asks an address without knowing whose it is.
                view::Output::Send { to: None, addr, .. } => {
                    addr.is_some().then_some(leave::Input::AsksToJoin)
                }
                _ => None,
            })
            .collect();
        // After the members that the answer named.
        if o.contains(&view::Output::InGroup) {
            others.push(leave::Input::InGroup);
        }
        let changed: Vec<View> = o
            .iter()
            .filter_map(|o| match o {
                view::Output::ViewChanged(v) => Some(v.clone()),
                _ => None,
            })
            .collect();
        let fed: Vec<pins::Input> = o
            .iter()
            .filter_map(|o| match o {
                view::Output::ViewChanged(v) => Some(pins::Input::View(v.members().to_vec())),
                #[cfg(test)]
                view::Output::Complete(_) if self.holds_first_view => None,
                view::Output::Complete(_) => Some(pins::Input::Complete),
                view::Output::Member(noxerve_membership::Event::Left(id, _)) => {
                    Some(pins::Input::Left(*id))
                }
                _ => None,
            })
            .collect();
        let unwell = (!changed.is_empty()).then(|| view.unwell());
        let round = o.contains(&view::Output::Round);
        let heard: Vec<_> = match round {
            true => view.membership().heard_lately().collect(),
            false => Vec::new(),
        };
        let now = view.membership().round();
        let quiet = view.membership().hears_nobody();
        let news = quiet != self.quiet || o.iter().any(|o| matches!(o, view::Output::Member(_)));
        self.quiet = quiet;
        let doubted: Option<Vec<_>> = news.then(|| match quiet {
            true => (view.membership().members())
                .filter(|m| m.status.in_view())
                .map(|m| m.id)
                .collect(),
            false => view.membership().suspects().collect(),
        });
        out.extend(o.into_iter().map(Output::View));
        for input in others {
            self.leave(input, out);
        }
        for view in changed {
            let members = view.members().to_vec();
            let unwell = unwell.clone().unwrap_or_default();
            self.calls(calls::Input::View { view, unwell }, out);
            self.every_blob(&blobs::Input::View(members), out);
        }
        if let Some(doubted) = doubted.filter(|d| d != self.calls.doubted()) {
            self.calls(calls::Input::Doubted(doubted), out);
        }
        if round {
            self.links(links::Input::Round, out);
            self.leave(leave::Input::Round, out);
            let mut overdue = Vec::new();
            let round = calls::Input::Round {
                round: now,
                heard,
                now: self.now,
            };
            self.calls.step(round, &mut overdue);
            for o in overdue {
                match o {
                    calls::Output::CheckOn(w) => self.view(view::Input::CheckOn(w), out),
                    o => out.push(Output::Calls(o)),
                }
            }
        }
        for input in fed {
            self.pins(input, out);
        }
    }

    fn pins(&mut self, input: pins::Input, out: &mut Vec<Output>) {
        let Some(pins) = self.pins.as_mut() else {
            return;
        };
        let mut o = Vec::new();
        pins.step(input, &mut o);
        out.extend(o.into_iter().map(Output::Pins));
    }

    /// Starts this worker's leave with the other members of its view as of
    /// this step, in the order `order` puts them: a member that the view
    /// takes in before the step is asked, and one it takes in after it
    /// reaches the running leave as it joins.
    pub(crate) fn start_leave(
        &mut self,
        maps: BTreeSet<String>,
        width: usize,
        order: impl FnOnce(Vec<WorkerId>) -> Vec<WorkerId>,
        out: &mut Vec<Output>,
    ) {
        let others = match &self.view {
            Some(view) => {
                let me = view.membership().id();
                let members = view.membership().view();
                members
                    .members()
                    .iter()
                    .copied()
                    .filter(|&w| w != me)
                    .collect()
            }
            None => Vec::new(),
        };
        let workers = order(others);
        self.leave(
            leave::Input::Start {
                maps,
                workers,
                width,
            },
            out,
        );
    }

    fn leave(&mut self, input: leave::Input, out: &mut Vec<Output>) {
        let mut o = Vec::new();
        self.leave.step(input, &mut o);
        out.extend(o.into_iter().map(Output::Leave));
    }

    fn blobs(&mut self, name: &str, input: blobs::Input, out: &mut Vec<Output>) {
        let Some(blobs) = self.blobs.get_mut(name) else {
            return;
        };
        let mut o = Vec::new();
        blobs.step(input, &mut o);
        out.extend(o.into_iter().map(|o| Output::Blobs(name.to_string(), o)));
    }

    /// Feeds `input` to the `blobs` machine of every object.
    fn every_blob(&mut self, input: &blobs::Input, out: &mut Vec<Output>) {
        let names: Vec<String> = self.blobs.keys().cloned().collect();
        for name in names {
            self.blobs(&name, input.clone(), out);
        }
    }

    /// A tick for the `blobs` machines: their round, if one falls on it.
    /// Requests out to a member that membership began to suspect are
    /// asked again, of the source that is best then: one not yet asked
    /// for the item if there is one, otherwise possibly the same; pins it
    /// has not confirmed are sent to it again. A suspicion does
    /// not lose the member: it may refute it, and only a verdict, or a
    /// request that cannot be sent, does.
    fn tick_blobs(&mut self, out: &mut Vec<Output>) {
        if !self.blob_round.tick() || self.blobs.is_empty() {
            return;
        }
        let mut suspects = BTreeSet::new();
        if let Some(view) = &self.view {
            let membership = view.membership();
            if membership.status(membership.id()) == Some(Status::Left) {
                return;
            }
            suspects.extend(
                membership
                    .members()
                    .filter(|m| m.status == Status::Suspect)
                    .map(|m| m.id),
            );
        }
        #[cfg(test)]
        if self.every_round {
            self.suspected.clear();
        }
        let new: Vec<WorkerId> = suspects.difference(&self.suspected).copied().collect();
        self.suspected = suspects;
        if !new.is_empty() {
            self.every_blob(&blobs::Input::Closed(new), out);
        }
        self.every_blob(&blobs::Input::Tick, out);
    }
}

impl Machine for Core {
    type Input = Input;
    type Output = Output;

    fn step(&mut self, input: Input, out: &mut Vec<Output>) {
        match input {
            Input::Tick(now) => {
                self.now = now;
                self.view(view::Input::Tick, out);
                self.tick_blobs(out);
            }
            Input::Links(i) => self.links(i, out),
            Input::View(i) => self.view(i, out),
            Input::Calls(i) => self.calls(i, out),
            Input::Pins(i) => self.pins(i, out),
            Input::Leave(i) => self.leave(i, out),
            Input::Blobs(name, i) => self.blobs(&name, i, out),
            Input::Effects(i) => {
                let mut o = Vec::new();
                self.effects.step(i, &mut o);
                out.extend(o.into_iter().map(|(id, o)| Output::Effects(id, o)));
            }
        }
    }
}
