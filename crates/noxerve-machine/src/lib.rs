//! The state machine of the NoXerve runtime library.
//!
//! Every part of the runtime library that decides anything is a **state
//! machine**: a state, and a step that takes one input, changes the state
//! and returns the outputs of that step, in order. Inputs are frames that
//! arrived, ticks of the pacer, the results of disk writes and of the
//! program's functions, and the program's own requests. Outputs are frames
//! to send, writes to make, functions to run, answers to give and events
//! to report. A state machine reads no clock, draws no random number from
//! the operating system, and touches no socket, file or task: a **driver**
//! does all of that, and is the only code that does (docs/architecture.md,
//! "The deterministic core").
//!
//! Formally, a state machine with inputs `I` and outputs `O` is a coalgebra
//! `S → (S × O*)^I` of the functor `F(X) = (X × O*)^I`: a Mealy machine
//! whose step gives a finite list of outputs. Its behaviour from a state
//! `s` is the map `I* → (O*)*` that sends a sequence of inputs to the
//! sequence of outputs of each step, the image of `s` in the final
//! coalgebra (docs/foundations.md, section 16).
//!
//! Two laws hold for every state machine, and [`law`] checks both:
//!
//! - **Determinism.** Two state machines built alike, given equal sequences
//!   of inputs, give equal sequences of outputs, step by step. Nothing
//!   outside the inputs decides an output: no clock, no operating-system
//!   randomness, no iteration order of a hash table.
//! - **The state is the whole state.** A copy of a state machine, taken
//!   after any prefix of inputs, gives the same outputs as the state
//!   machine itself for every continuation. Nothing outside the state
//!   carries over from one step to the next: no global, no thread-local,
//!   and no lock shared with another state machine.
//!
//! Together they make every run replayable: the inputs a driver fed a
//! state machine reproduce, in a test, every output it gave.
//!
//! The crate depends on nothing, so it also holds small tools for any
//! crate to share. They are a seeded generator, [`Rng`], from which a
//! state machine draws instead of from the operating system, and bytes as
//! hexadecimal text, [`hex()`] and [`unhex`].

#![forbid(unsafe_code)]
#![deny(clippy::disallowed_methods, clippy::disallowed_types)]

use std::fmt::Debug;

mod hex;
mod rng;

pub use hex::{Hex, hex, unhex};
pub use rng::{Rng, mix};

/// A state machine: see the crate documentation.
pub trait Machine {
    /// What one step takes.
    type Input;
    /// What a step gives, zero or more per step.
    type Output;

    /// Takes one input: changes the state, and appends the outputs of this
    /// step to `out`, in the order they must take effect. It never waits,
    /// and never reads anything but the state and the input.
    fn step(&mut self, input: Self::Input, out: &mut Vec<Self::Output>);
}

/// Feeds `inputs` to `machine`, one step each, and gives the outputs of
/// every step: the machine's trace.
pub fn run<M: Machine>(
    machine: &mut M,
    inputs: impl IntoIterator<Item = M::Input>,
) -> Vec<Vec<M::Output>> {
    inputs
        .into_iter()
        .map(|input| {
            let mut out = Vec::new();
            machine.step(input, &mut out);
            out
        })
        .collect()
}

/// A state machine that writes down every step it takes, one line per
/// step: the input and the outputs, as `Debug` prints them. Two runs that
/// write the same lines took the same steps; a replay of a seed compares
/// them line by line.
#[derive(Clone, Debug)]
pub struct Recorded<M> {
    /// The state machine.
    pub machine: M,
    /// One line per step taken.
    pub lines: Vec<String>,
}

impl<M> Recorded<M> {
    /// Records `machine` from now on.
    pub fn new(machine: M) -> Self {
        Self {
            machine,
            lines: Vec::new(),
        }
    }
}

impl<M> Machine for Recorded<M>
where
    M: Machine,
    M::Input: Debug,
    M::Output: Debug,
{
    type Input = M::Input;
    type Output = M::Output;

    fn step(&mut self, input: M::Input, out: &mut Vec<M::Output>) {
        let line = format!("{input:?} ->");
        let from = out.len();
        self.machine.step(input, out);
        self.lines.push(format!("{line} {:?}", &out[from..]));
    }
}

/// The laws of every state machine, as checks that a property test calls.
pub mod law {
    use super::{Debug, Machine};

    /// Where two runs that should agree first differ.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Divergence {
        /// The step, counted from 0, whose outputs differ.
        pub step: usize,
        /// That step's outputs in the first run.
        pub first: String,
        /// That step's outputs in the second run.
        pub second: String,
    }

    impl std::fmt::Display for Divergence {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(
                f,
                "step {} differs: {} against {}",
                self.step, self.first, self.second
            )
        }
    }

    impl std::error::Error for Divergence {}

    fn compare<O: PartialEq + Debug>(step: usize, a: &[O], b: &[O]) -> Result<(), Box<Divergence>> {
        if a == b {
            return Ok(());
        }
        Err(Box::new(Divergence {
            step,
            first: format!("{a:?}"),
            second: format!("{b:?}"),
        }))
    }

    /// The determinism law: two state machines that `build` makes, given
    /// `inputs`, give equal outputs at every step. `build` must make the
    /// same state each time, from the same seed and configuration.
    pub fn determinism<M, F>(build: F, inputs: &[M::Input]) -> Result<(), Box<Divergence>>
    where
        M: Machine,
        F: Fn() -> M,
        M::Input: Clone,
        M::Output: PartialEq + Debug,
    {
        let (mut a, mut b) = (build(), build());
        let (mut out_a, mut out_b) = (Vec::new(), Vec::new());
        for (step, input) in inputs.iter().enumerate() {
            out_a.clear();
            out_b.clear();
            a.step(input.clone(), &mut out_a);
            b.step(input.clone(), &mut out_b);
            compare(step, &out_a, &out_b)?;
        }
        Ok(())
    }

    /// The law that the state is the whole state: after every prefix of
    /// `inputs`, a copy of the state machine gives the same outputs as the
    /// state machine itself for the rest of `inputs`.
    ///
    /// This takes a number of steps quadratic in the length of `inputs`;
    /// keep the sequences short and run many of them.
    pub fn whole_state<M>(mut machine: M, inputs: &[M::Input]) -> Result<(), Box<Divergence>>
    where
        M: Machine + Clone,
        M::Input: Clone,
        M::Output: PartialEq + Debug,
    {
        let (mut out_a, mut out_b) = (Vec::new(), Vec::new());
        for at in 0..inputs.len() {
            let mut copy = machine.clone();
            let mut ahead = machine.clone();
            for (step, input) in inputs.iter().enumerate().skip(at) {
                out_a.clear();
                out_b.clear();
                ahead.step(input.clone(), &mut out_a);
                copy.step(input.clone(), &mut out_b);
                compare(step, &out_a, &out_b)?;
            }
            out_a.clear();
            machine.step(inputs[at].clone(), &mut out_a);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::collections::BTreeMap;
    use std::rc::Rc;

    /// Counts the inputs it saw per key, and says when a key reaches a
    /// multiple of three.
    #[derive(Clone, Default)]
    struct Counter(BTreeMap<u8, u32>);

    impl Machine for Counter {
        type Input = u8;
        type Output = (u8, u32);

        fn step(&mut self, key: u8, out: &mut Vec<(u8, u32)>) {
            let n = self.0.entry(key).or_default();
            *n += 1;
            if n.is_multiple_of(3) {
                out.push((key, *n));
            }
            // Every key reached so far, in key order.
            out.extend(
                self.0
                    .iter()
                    .filter(|(_, n)| **n > 5)
                    .map(|(k, n)| (*k, *n)),
            );
        }
    }

    fn inputs(seed: u64, len: usize) -> Vec<u8> {
        let mut x = seed;
        (0..len)
            .map(|_| {
                x = x
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                (x >> 60) as u8
            })
            .collect()
    }

    #[test]
    fn a_pure_machine_obeys_both_laws() {
        for seed in 0..64 {
            let inputs = inputs(seed, 40);
            law::determinism(Counter::default, &inputs).unwrap();
            law::whole_state(Counter::default(), &inputs).unwrap();
        }
    }

    /// Keeps part of its state where a copy shares it: a lock shared
    /// between state machines, in effect.
    #[derive(Clone, Default)]
    struct Shared(Rc<Cell<u32>>);

    impl Machine for Shared {
        type Input = ();
        type Output = u32;

        fn step(&mut self, (): (), out: &mut Vec<u32>) {
            self.0.set(self.0.get() + 1);
            out.push(self.0.get());
        }
    }

    #[test]
    fn state_outside_the_machine_breaks_the_whole_state_law() {
        let err = law::whole_state(Shared::default(), &[(), (), ()]).unwrap_err();
        assert_eq!(err.step, 0);
    }

    /// Iterates a hash table, whose order each table draws from the
    /// operating system.
    mod hashed {
        #![allow(clippy::disallowed_types, clippy::disallowed_methods)]
        use super::Machine;

        pub(super) struct Hashed(std::collections::HashMap<u32, ()>);

        pub(super) fn hashed() -> Hashed {
            Hashed((0..64).map(|k| (k, ())).collect())
        }

        impl Machine for Hashed {
            type Input = ();
            type Output = u32;

            fn step(&mut self, (): (), out: &mut Vec<u32>) {
                out.extend(self.0.keys().copied());
            }
        }
    }

    #[test]
    fn hash_order_breaks_the_determinism_law() {
        // Two tables of 64 keys iterate alike with a chance far below
        // one in a billion.
        assert!(law::determinism(hashed::hashed, &[()]).is_err());
    }

    #[test]
    fn a_recorded_machine_writes_one_line_per_step() {
        let mut m = Recorded::new(Counter::default());
        let trace = run(&mut m, [1, 1, 1, 2]);
        assert_eq!(trace, vec![vec![], vec![], vec![(1, 3)], vec![]]);
        assert_eq!(m.lines, ["1 -> []", "1 -> []", "1 -> [(1, 3)]", "2 -> []"]);
    }
}
