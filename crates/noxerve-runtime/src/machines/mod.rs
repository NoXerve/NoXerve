//! The core of a worker: its state machines ([`noxerve_machine::Machine`]),
//! which decide everything and act on nothing (docs/architecture.md, "The
//! deterministic core"). Their driver, today [`crate::mesh::Mesh`], feeds
//! them inputs and carries out their outputs; nothing here reads a clock,
//! spawns a task, takes a lock or draws from the operating system.

#![deny(clippy::disallowed_methods, clippy::disallowed_types)]

pub(crate) mod links;
pub(crate) mod pacer;
pub(crate) mod view;
