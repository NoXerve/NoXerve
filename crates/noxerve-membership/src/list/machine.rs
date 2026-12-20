//! One worker's copy of the member list, as a state machine: what it holds,
//! which other copy it compares with and when, and what it hears.
//!
//! - **When.** Every probe and every answer to one carries the digest of the
//!   sender's list. Once another digest than this copy's was shown in some
//!   rounds since it last asked, it asks the member that showed the latest.
//!   An equal digest in between changes nothing: when news reached half of
//!   the members, each of them meets equal lists all the time. The rounds
//!   leave gossip time to bring the news by itself. A member that was lost
//!   and returns is asked at once, as many records may differ. One
//!   comparison runs at a time.
//! - **What it hears** goes to the view as updates, with the member that
//!   said so. The list joins them as they are; what the view makes of a
//!   verdict from another member is the view's decision.

use noxerve_machine::Machine;
use noxerve_placement::WorkerId;
use noxerve_replication::reconcile::{
    self, Cause, Content, Digest, Limits, Message, Range, Reconciler,
};

use super::Entry;
use crate::wire::Update;

/// What happens to the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Input {
    /// This worker learned something of a member, or of itself, other than
    /// from a list: by gossip, or by its own verdict.
    Learned(Update),
    /// This worker forgets a member that is dead or left: the list keeps its
    /// tombstone.
    Forgot(WorkerId),
    /// A member entered the view.
    Entered(WorkerId),
    /// A member was lost or left.
    Gone(WorkerId),
    /// A member that was lost returned, with a list of its own.
    Returned(WorkerId),
    /// The link to a member closed, with what was under way on it.
    Closed(WorkerId),
    /// A link to a member opened: what waited for the one that closed may
    /// go on.
    Opened(WorkerId),
    /// This worker, which joins, was admitted: the members that were listed
    /// then, those to ask first at the front.
    Admitted(Vec<WorkerId>),
    /// A round of this worker.
    Round,
    /// A probe of a member, or its answer, showed the digest of its list.
    Showed(WorkerId, Digest),
    /// A message from another copy.
    Received(WorkerId, Message<WorkerId, Entry>),
    /// The worker stops.
    Stop,
}

/// What the list asks for, and what it tells.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Output {
    /// Sends a message to another copy.
    Send(WorkerId, Message<WorkerId, Entry>),
    /// This member's list said something new of these members.
    Heard(WorkerId, Vec<Update>),
    /// This member's answer makes no sense: the link to it must be closed.
    Broken(WorkerId),
    /// The list is whole. Given once, to a worker that joined.
    Whole,
    /// The list may lack members. Given once, before [`Output::Whole`].
    MayLack(Cause),
    /// After [`Output::MayLack`]: that has ended.
    LacksNothing,
}

/// One worker's copy of the member list.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct List {
    copy: Reconciler<WorkerId, Entry>,
    /// In how many rounds a digest must differ before it asks.
    patience: u64,
    /// In how many rounds one did, since it last asked.
    differed: u64,
    /// One did in this round.
    counted: bool,
}

impl List {
    /// The list of the worker that founds a group: whole, and empty until
    /// [`Input::Learned`] brings its own record. `patience` is at least 1.
    pub fn founded(limits: Limits, patience: u64) -> Self {
        Self::new(Reconciler::founded(limits), patience)
    }

    /// The list of a worker that joins one.
    pub fn joining(limits: Limits, patience: u64) -> Self {
        Self::new(Reconciler::joining(limits), patience)
    }

    fn new(copy: Reconciler<WorkerId, Entry>, patience: u64) -> Self {
        Self {
            copy,
            patience: patience.max(1),
            differed: 0,
            counted: false,
        }
    }

    /// The digest to show on every probe and answer.
    pub fn digest(&self) -> Digest {
        self.copy.content().digest(&Range::all())
    }

    /// What the list says of each member.
    pub fn content(&self) -> &Content<WorkerId, Entry> {
        self.copy.content()
    }

    /// Whether it covers every member.
    pub fn is_whole(&self) -> bool {
        self.copy.is_whole()
    }

    /// Passes `input` on to the copy. `from` is the member that sent it, if
    /// one did.
    fn pass(
        &mut self,
        from: Option<WorkerId>,
        input: reconcile::Input<WorkerId, Entry>,
        out: &mut Vec<Output>,
    ) {
        let mut all = Vec::new();
        self.copy.step(input, &mut all);
        out.extend(all.into_iter().filter_map(|o| match o {
            reconcile::Output::Send(to, message) => Some(Output::Send(to, message)),
            reconcile::Output::Broken(of) => Some(Output::Broken(of)),
            reconcile::Output::Whole => Some(Output::Whole),
            reconcile::Output::MayLack(cause) => Some(Output::MayLack(cause)),
            reconcile::Output::LacksNothing => Some(Output::LacksNothing),
            // What this worker learned itself is no news to it.
            reconcile::Output::Changed(entries) => from.map(|from| {
                let updates = entries.iter().map(|(id, e)| e.update(*id));
                Output::Heard(from, updates.collect())
            }),
            // No part of this worker waits for a name of the list.
            reconcile::Output::Covered(_)
            | reconcile::Output::Unavailable(_)
            | reconcile::Output::Compared { .. } => None,
        }));
    }

    /// Compares the whole list with that of `with`, which is known to differ.
    /// The copy starts the comparison once it asks nothing else.
    fn ask(&mut self, with: WorkerId, out: &mut Vec<Output>) {
        self.differed = 0;
        let compare = reconcile::Input::Compare {
            with,
            range: Range::all(),
            differs: true,
        };
        self.pass(None, compare, out);
    }
}

impl Machine for List {
    type Input = Input;
    type Output = Output;

    fn step(&mut self, input: Input, out: &mut Vec<Output>) {
        use reconcile::Input as To;
        match input {
            Input::Learned(u) => self.pass(None, To::Join(u.id, Entry::new(&u)), out),
            Input::Forgot(id) => {
                let tombstone = self.copy.content().get(&id).and_then(Entry::forgotten);
                if let Some(tombstone) = tombstone {
                    self.pass(None, To::Join(id, tombstone), out);
                }
            }
            Input::Entered(id) => self.pass(None, To::Entered(id), out),
            Input::Gone(id) => self.pass(None, To::Left(id), out),
            Input::Returned(id) => self.ask(id, out),
            Input::Closed(id) => self.pass(None, To::Closed(id), out),
            Input::Opened(id) => self.pass(None, To::Opened(id), out),
            Input::Admitted(listed) => self.pass(None, To::CatchUp(listed), out),
            Input::Round => self.counted = false,
            // A copy that still takes the list is behind anyway.
            Input::Showed(from, digest) => {
                if self.is_whole() && digest != self.digest() {
                    self.differed += u64::from(!self.counted);
                    self.counted = true;
                    if self.differed >= self.patience && self.copy.is_idle() {
                        self.ask(from, out);
                    }
                }
            }
            Input::Received(from, message) => {
                self.pass(Some(from), To::Received(from, message), out);
            }
            Input::Stop => self.pass(None, To::Stop, out),
        }
    }
}

#[cfg(test)]
mod tests;
