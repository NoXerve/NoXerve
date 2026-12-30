//! The frames of joint actions between the holders of objects, and the ids,
//! legs and answers they carry (docs/as-of.md, section 8): `joint-leg`,
//! `joint-answer`, `joint-ended` and `joint-room`, and the
//! consequences of the outbox with their acknowledgements.

/// An object, by its place in the plan.
pub type Obj = u8;

/// An action, by its place in the plan. It stands for the call's effect
/// key, which every attempt of the action keeps.
pub type Act = u8;

/// The id of one attempt of an action: its effect key and its attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Id {
    /// The action.
    pub action: Act,
    /// The attempt, from 1.
    pub attempt: u8,
}

/// A leg of one attempt, as it travels, waits in an object's room or is
/// pledged there.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Leg {
    /// The attempt.
    pub id: Id,
    /// The action's ticket, taken when it began.
    pub ticket: u8,
}

impl Leg {
    /// The rank of the leg's attempt, (ticket, id), as the design orders
    /// attempts: the lower ranks higher, so the older action is the higher.
    pub fn rank(&self) -> (u8, Id) {
        (self.ticket, self.id)
    }
}

/// Why a leg was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Why {
    /// The leg's own method refused it, as a debit refuses a short balance.
    Method,
    /// The open pledge of an older attempt, which it names.
    Rank(Id),
    /// An apply or a save under way. Only a planted bug refuses for it.
    Busy,
    /// `no-room`: no room here for the answer in the leg's
    /// account, while every answer and admitted leg that holds that room
    /// is of an older action. Saved as every answer is, and charged to the
    /// link, not to the account.
    Room,
}

/// A participant's answer for its leg.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Answer {
    /// The leg is saved unapplied, and the object holds it as its pledge.
    Pledged,
    /// The leg is refused, and why.
    Refused(Why),
}

/// What one holder sends another.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Msg {
    /// `joint-leg`: a leg, from the holder of the action's origin, which
    /// sends it only once it saved its own pledge of the attempt. So a leg
    /// is also the origin's answer.
    Leg(Leg),
    /// `joint-answer`: the saved answer of participant `of`, with the
    /// participants whose answers the sender holds, as a mask.
    Answer {
        /// The attempt.
        id: Id,
        /// The participant whose answer this is.
        of: Obj,
        /// Its answer.
        answer: Answer,
        /// The participants whose answers the sender holds.
        holds: u8,
    },
    /// `joint-ended`: what refused the attempt at the sender has ended.
    Ended(Id),
    /// `joint-room`: the sender, which refused the attempt for
    /// room, has room again for its account.
    Room(Id),
    /// A consequence from the sender's outbox, by its index there.
    Effect(u8),
    /// The acknowledgement of a consequence.
    Ack(u8),
}

impl Msg {
    /// Whether the frame is a `joint-*` frame, which carries its sender's
    /// ticket counter.
    pub fn is_joint(&self) -> bool {
        matches!(
            self,
            Msg::Leg(_) | Msg::Answer { .. } | Msg::Ended(_) | Msg::Room(_)
        )
    }
}

/// A frame in flight.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Envelope {
    /// The sending object.
    pub from: Obj,
    /// The object it is for, served by whichever holder that object has.
    pub to: Obj,
    /// The sender's ticket counter, on a `joint-*` frame, and 0 otherwise.
    pub counter: u8,
    /// The highest ticket the sender has heard of, which the checks keep
    /// beside the counter to see that the counter spreads. The design has
    /// no such field.
    pub heard: u8,
    /// The frame.
    pub msg: Msg,
}

/// The bit of object `o` in a mask of participants.
pub fn bit(o: Obj) -> u8 {
    1 << o
}
