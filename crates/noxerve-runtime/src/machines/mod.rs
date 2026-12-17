//! The core of a worker: its state machines ([`noxerve_machine::Machine`]),
//! which decide everything and act on nothing (docs/architecture.md, "The
//! deterministic core"). Their driver, today [`crate::mesh::Mesh`], feeds
//! them inputs and carries out their outputs; nothing here reads a clock,
//! spawns a task, takes a lock or draws from the operating system.

#![deny(clippy::disallowed_methods, clippy::disallowed_types)]

pub(crate) mod links;
pub(crate) mod pacer;
pub(crate) mod view;

#[cfg(test)]
mod sim;

use noxerve_machine::Machine;

/// The core so far: the composite of the state machines built, wired as
/// the driver drives them. A tick of the pacer reaches every machine, in
/// one order: `links`, then `view`. The `view` machine runs once the
/// worker starts; an input for it before then is dropped.
#[derive(Clone, Default)]
pub(crate) struct Core {
    pub(crate) links: links::LinksMachine,
    pub(crate) view: Option<view::ViewMachine>,
}

/// One input to the core.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Input {
    /// A tick of the pacer, for every machine.
    Tick,
    /// An input for `links`.
    Links(links::Input),
    /// An input for `view`.
    View(view::Input),
}

/// One output of the core, tagged with the machine that gave it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Output {
    /// From `links`.
    Links(links::Output),
    /// From `view`.
    View(view::Output),
}

impl Core {
    fn links(&mut self, input: links::Input, out: &mut Vec<Output>) {
        let mut o = Vec::new();
        self.links.step(input, &mut o);
        out.extend(o.into_iter().map(Output::Links));
    }

    fn view(&mut self, input: view::Input, out: &mut Vec<Output>) {
        let Some(view) = self.view.as_mut() else {
            return;
        };
        let mut o = Vec::new();
        view.step(input, &mut o);
        out.extend(o.into_iter().map(Output::View));
    }
}

impl Machine for Core {
    type Input = Input;
    type Output = Output;

    fn step(&mut self, input: Input, out: &mut Vec<Output>) {
        match input {
            Input::Tick => {
                self.links(links::Input::Tick, out);
                self.view(view::Input::Tick, out);
            }
            Input::Links(i) => self.links(i, out),
            Input::View(i) => self.view(i, out),
        }
    }
}
