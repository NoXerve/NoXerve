//! Membership as a [`Machine`]: one input per call of [`Membership`]'s
//! methods that change it, one [`Output`] per step.

use std::collections::BTreeSet;

use noxerve_machine::Machine;
use noxerve_placement::WorkerId;

use crate::{Membership, Message, Meta, Output};

/// One input to membership.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Input {
    /// Join through the members at these addresses: [`Membership::join`].
    Join(Vec<String>),
    /// Join through them in their order: [`Membership::join_in_order`].
    JoinInOrder(Vec<String>),
    /// A message from member `from`: [`Membership::receive`].
    Receive {
        /// The sender, as its link proved.
        from: WorkerId,
        /// The message.
        message: Message,
    },
    /// One round of the member's loop: [`Membership::tick`].
    Tick,
    /// An answer of this member is overdue: [`Membership::check_on`].
    CheckOn(WorkerId),
    /// Leave the group: [`Membership::leave`].
    Leave,
    /// Once left, keep detecting the failures of these members:
    /// [`Membership::watch`].
    Watch(BTreeSet<WorkerId>),
    /// Announce this metadata: [`Membership::set_meta`].
    SetMeta(Meta),
    /// A join request to this address could not go out:
    /// [`Membership::unreachable`].
    Unreachable(String),
}

impl Machine for Membership {
    type Input = Input;
    type Output = Output;

    fn step(&mut self, input: Input, out: &mut Vec<Output>) {
        out.push(match input {
            Input::Join(seeds) => self.join(seeds),
            Input::JoinInOrder(seeds) => self.join_in_order(seeds),
            Input::Receive { from, message } => self.receive(from, message),
            Input::Tick => self.tick(),
            Input::CheckOn(member) => self.check_on(member),
            Input::Leave => self.leave(),
            Input::Watch(members) => self.watch(members),
            Input::SetMeta(meta) => self.set_meta(meta),
            Input::Unreachable(addr) => self.unreachable(&addr),
        });
    }
}
