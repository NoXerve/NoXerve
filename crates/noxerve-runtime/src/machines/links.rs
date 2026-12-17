//! The `links` state machine: what this worker decides about its links.
//!
//! Today it holds two gates, both counted in ticks of the pacer:
//!
//! - **Dials.** After an attempt to open a link to an address fails, the
//!   address is not dialed again for [`BACKOFF_TICKS`], and what was meant
//!   for it is dropped meanwhile (membership and every other sender
//!   tolerate lost messages).
//! - **Direct links.** After a direct link to a member fails, the worker
//!   goes through relays for [`DIRECT_TICKS`] before it tries a direct link
//!   again.
//!
//! The rest of the link table moves here next (docs/architecture.md, "The
//! deterministic core").

use std::collections::BTreeMap;

use noxerve_machine::Machine;
use noxerve_placement::WorkerId;

/// After a failed attempt, the ticks before the same address is dialed
/// again.
pub(crate) const BACKOFF_TICKS: u64 = 50;

/// After a direct link to a member failed, the ticks the worker goes
/// through relays before it tries a direct link again.
pub(crate) const DIRECT_TICKS: u64 = 3_000;

/// One input to the `links` state machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Input {
    /// A tick of the pacer.
    Tick,
    /// A link to this address is wanted, and none is pooled.
    Dial(String),
    /// An attempt to open a link to this address failed.
    Failed(String),
    /// A link to this address opened.
    Opened(String),
    /// A link to this member is wanted: directly, or through relays?
    Direct(WorkerId),
    /// A direct link to this member failed (`true`) or opened (`false`).
    DirectFailed(WorkerId, bool),
}

/// One output of the `links` state machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Output {
    /// Open a link to this address.
    Dial(String),
    /// Do not: the address failed this many ticks ago.
    Refuse {
        /// The address.
        addr: String,
        /// The ticks since it failed.
        ago: u64,
    },
    /// Try a direct link to this member (`true`), or go through relays.
    Direct(WorkerId, bool),
}

/// The `links` state machine. See the module documentation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct LinksMachine {
    /// Ticks so far.
    now: u64,
    /// The tick of the last failed attempt, by address, while it counts.
    failed: BTreeMap<String, u64>,
    /// The tick a direct link to a member last failed, while it counts.
    direct: BTreeMap<WorkerId, u64>,
}

impl Machine for LinksMachine {
    type Input = Input;
    type Output = Output;

    fn step(&mut self, input: Input, out: &mut Vec<Output>) {
        match input {
            Input::Tick => {
                self.now += 1;
                let now = self.now;
                self.failed.retain(|_, &mut at| now - at < BACKOFF_TICKS);
                self.direct.retain(|_, &mut at| now - at < DIRECT_TICKS);
            }
            Input::Dial(addr) => match self.failed.get(&addr) {
                Some(&at) => out.push(Output::Refuse {
                    addr,
                    ago: self.now - at,
                }),
                None => out.push(Output::Dial(addr)),
            },
            Input::Failed(addr) => {
                self.failed.insert(addr, self.now);
            }
            Input::Opened(addr) => {
                self.failed.remove(&addr);
            }
            Input::Direct(id) => out.push(Output::Direct(id, !self.direct.contains_key(&id))),
            Input::DirectFailed(id, true) => {
                self.direct.insert(id, self.now);
            }
            Input::DirectFailed(id, false) => {
                self.direct.remove(&id);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use noxerve_machine::{law, run};

    #[test]
    fn a_failed_address_is_not_dialed_again_for_the_backoff() {
        let mut m = LinksMachine::default();
        let a = || "quic://10.0.0.1:43100".to_string();
        let trace = run(
            &mut m,
            [Input::Dial(a()), Input::Failed(a()), Input::Dial(a())],
        );
        assert_eq!(trace[0], [Output::Dial(a())]);
        assert_eq!(trace[2], [Output::Refuse { addr: a(), ago: 0 }]);
        for _ in 0..BACKOFF_TICKS - 1 {
            m.step(Input::Tick, &mut Vec::new());
        }
        let mut out = Vec::new();
        m.step(Input::Dial(a()), &mut out);
        assert!(matches!(out[..], [Output::Refuse { .. }]));
        m.step(Input::Tick, &mut Vec::new());
        out.clear();
        m.step(Input::Dial(a()), &mut out);
        assert_eq!(out, [Output::Dial(a())]);
    }

    #[test]
    fn the_links_machine_obeys_the_laws_of_state_machines() {
        let mut x = 7u64;
        let inputs: Vec<Input> = (0..400)
            .map(|_| {
                x = x.wrapping_mul(6364136223846793005).wrapping_add(1);
                let addr = format!("quic://10.0.0.{}:1", (x >> 61) % 4);
                match (x >> 40) % 11 {
                    8 => Input::Direct((x >> 61) % 4),
                    9 => Input::DirectFailed((x >> 61) % 4, true),
                    10 => Input::DirectFailed((x >> 61) % 4, false),
                    0 => Input::Failed(addr),
                    1 => Input::Opened(addr),
                    2 | 3 => Input::Dial(addr),
                    _ => Input::Tick,
                }
            })
            .collect();
        law::determinism(LinksMachine::default, &inputs).unwrap();
        law::whole_state(LinksMachine::default(), &inputs[..60]).unwrap();
    }
}
