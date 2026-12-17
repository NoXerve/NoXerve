//! The `join` state machine: which member a newcomer asks next, and when
//! its join ends.
//!
//! A join ends on an event or on a count, never on a clock: a member
//! admits the worker; a member answers `denied`, which every member would;
//! or every address has been settled, by a refusal (its member answered,
//! and the others may still admit) or by [`ATTEMPTS`] attempts without an
//! answer. The addresses are asked one at a time, in passes: an address
//! without an answer is asked again only once every other unsettled
//! address was. The driver bounds each attempt by [`ASK_TICKS`] ticks of
//! the pacer, and pauses [`PAUSE_TICKS`] before each later pass.

use noxerve_machine::Machine;

/// The attempts at one address without an answer after which it is given
/// up.
pub(crate) const ATTEMPTS: u32 = 3;

/// The ticks of the pacer an attempt waits for its answer, the dial
/// included. A member that is joining itself answers once it is in the
/// group.
pub(crate) const ASK_TICKS: u64 = 500;

/// The ticks of the pacer before the addresses that did not answer are
/// asked again.
pub(crate) const PAUSE_TICKS: u64 = 50;

/// One input to the `join` state machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Input {
    /// The join starts.
    Start,
    /// The pause asked for is over.
    Paused,
    /// The member asked admitted the worker.
    Admitted,
    /// The member asked refused; `denied` if every member would.
    Refused {
        /// Whether the reason is `denied`.
        denied: bool,
    },
    /// The member asked did not answer, for this reason.
    Unanswered(String),
}

/// One output of the `join` state machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Output {
    /// Ask the member at this address, by its place in the list.
    Ask(usize),
    /// Pause [`PAUSE_TICKS`], then give [`Input::Paused`].
    Pause,
    /// The join is over: the member asked last admitted the worker.
    Joined,
    /// The join is over: a member refused, and no other admits. The last
    /// refusal says why.
    Refused,
    /// The join is over: no member answered. Why, for each address.
    Unreachable(Vec<(usize, String)>),
}

/// One address, as the join stands with it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Address {
    /// Its place in the list.
    index: usize,
    /// The attempts that got no answer.
    failed: u32,
    /// Whether its member refused.
    refused: bool,
    /// Why the last attempt got no answer.
    why: String,
}

impl Address {
    fn is_settled(&self) -> bool {
        self.refused || self.failed >= ATTEMPTS
    }
}

/// The `join` state machine. See the module documentation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Join {
    /// The addresses, in the order they are asked.
    addresses: Vec<Address>,
    /// The place in `addresses` of the next to ask, or of the one asked.
    next: usize,
    over: bool,
}

impl Join {
    /// A join that asks the addresses in `order`, each a place in the
    /// caller's list.
    pub(crate) fn new(order: Vec<usize>) -> Self {
        Self {
            addresses: order
                .into_iter()
                .map(|index| Address {
                    index,
                    failed: 0,
                    refused: false,
                    why: String::new(),
                })
                .collect(),
            next: 0,
            over: false,
        }
    }

    /// Asks the next unsettled address of this pass, starts another pass,
    /// or ends.
    fn advance(&mut self, out: &mut Vec<Output>) {
        if let Some(ahead) = self.addresses[self.next..]
            .iter()
            .position(|a| !a.is_settled())
        {
            self.next += ahead;
            out.push(Output::Ask(self.addresses[self.next].index));
        } else if self.addresses.iter().any(|a| !a.is_settled()) {
            self.next = 0;
            out.push(Output::Pause);
        } else {
            self.over = true;
            out.push(if self.addresses.iter().any(|a| a.refused) {
                Output::Refused
            } else {
                Output::Unreachable(
                    self.addresses
                        .iter()
                        .map(|a| (a.index, a.why.clone()))
                        .collect(),
                )
            });
        }
    }
}

impl Machine for Join {
    type Input = Input;
    type Output = Output;

    fn step(&mut self, input: Input, out: &mut Vec<Output>) {
        if self.over {
            return;
        }
        match input {
            Input::Start | Input::Paused => {}
            Input::Admitted => {
                self.over = true;
                out.push(Output::Joined);
                return;
            }
            Input::Refused { denied: true } => {
                self.over = true;
                out.push(Output::Refused);
                return;
            }
            Input::Refused { denied: false } => {
                if let Some(a) = self.addresses.get_mut(self.next) {
                    a.refused = true;
                    self.next += 1;
                }
            }
            Input::Unanswered(why) => {
                if let Some(a) = self.addresses.get_mut(self.next) {
                    a.failed += 1;
                    a.why = why;
                    self.next += 1;
                }
            }
        }
        self.advance(out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use noxerve_machine::law;

    /// Runs a join over `n` addresses whose members answer by `answer`;
    /// the addresses asked, and the last output.
    fn run(n: usize, mut answer: impl FnMut(usize) -> Input) -> (Vec<usize>, Output) {
        let mut join = Join::new((0..n).collect());
        let mut asked = Vec::new();
        let mut input = Input::Start;
        loop {
            let mut out = Vec::new();
            join.step(input, &mut out);
            assert_eq!(out.len(), 1, "one output per input: {out:?}");
            input = match out.remove(0) {
                Output::Ask(i) => {
                    asked.push(i);
                    answer(i)
                }
                Output::Pause => Input::Paused,
                end => return (asked, end),
            };
        }
    }

    fn unanswered() -> Input {
        Input::Unanswered("no answer".into())
    }

    #[test]
    fn a_join_nobody_answers_ends_after_every_address_had_its_attempts() {
        let (asked, end) = run(2, |_| unanswered());
        assert_eq!(asked, [0, 1, 0, 1, 0, 1]);
        assert_eq!(
            end,
            Output::Unreachable(vec![(0, "no answer".into()), (1, "no answer".into())])
        );
        assert_eq!(
            run(0, |_| unanswered()),
            (vec![], Output::Unreachable(vec![]))
        );
    }

    #[test]
    fn a_refusal_settles_its_address_and_a_denial_the_join() {
        let refused = Input::Refused { denied: false };
        let (asked, end) = run(2, |i| {
            if i == 0 {
                refused.clone()
            } else {
                unanswered()
            }
        });
        assert_eq!(asked, [0, 1, 1, 1]);
        assert_eq!(end, Output::Refused);
        let (asked, end) = run(2, |_| Input::Refused { denied: true });
        assert_eq!((asked, end), (vec![0], Output::Refused));
    }

    #[test]
    fn a_member_that_answers_a_later_attempt_admits() {
        let mut left = 4;
        let (asked, end) = run(3, |_| {
            left -= 1;
            if left == 0 {
                Input::Admitted
            } else {
                unanswered()
            }
        });
        assert_eq!((asked, end), (vec![0, 1, 2, 0], Output::Joined));
    }

    #[test]
    fn the_join_machine_obeys_the_laws_of_state_machines() {
        let mut x = 3u64;
        for _ in 0..50 {
            let inputs: Vec<Input> = (0..20)
                .map(|_| {
                    x = x.wrapping_mul(6364136223846793005).wrapping_add(1);
                    match (x >> 40) % 12 {
                        0 => Input::Start,
                        1 => Input::Paused,
                        2 => Input::Admitted,
                        3 => Input::Refused { denied: true },
                        4 | 5 => Input::Refused { denied: false },
                        n => Input::Unanswered(n.to_string()),
                    }
                })
                .collect();
            let join = || Join::new(vec![2, 0, 1]);
            law::determinism(join, &inputs).unwrap();
            law::whole_state(join(), &inputs).unwrap();
        }
    }
}
