//! NoXerve service packages.
//!
//! A package is a zstd-compressed tar archive named
//! `<id>-<version>.nox` with this layout:
//!
//! ```text
//! manifest.toml    what the service is, what it may do, how it scales
//! service.wasm     the WebAssembly component (path set by the manifest)
//! assets/...       optional files, read-only to the service
//! ```
//!
//! The manifest is the service's declaration: the interfaces it exports and
//! imports, the replicated state it keeps, what else it may do and how it
//! scales. [`pack`] checks the component against it (see [`component`]).
//!
//! Archives are reproducible: entries are sorted and timestamps, owners and
//! permissions are normalized, so the same inputs give the same tar stream
//! and the same [`Inspection::digest`], the BLAKE3 hash of that stream.
//!
//! A publisher signs a package's digest; the signature is a file next to
//! the package, `<id>-<version>.nox.sig`. [`signing`] has the format, the
//! package trust set and revocation lists.

#![forbid(unsafe_code)]

mod access;
mod archive;
mod combiner;
pub mod component;
pub mod describe;
pub mod evolution;
mod law;
mod manifest;
pub mod signing;
mod state;

pub use access::Who;
pub use archive::{
    Inspection, inspect, inspect_component, pack, pack_after, read_signature, sign, signature_path,
    unpack, unpack_tar,
};
pub use combiner::{Combiner, CombinerLaw, unchecked_combiner};
pub use component::Interfaces as ComponentInterfaces;
pub use describe::Description;
pub use law::{FunctionLaw, Law};
pub use manifest::{
    ACCESS_DEFAULT, Capabilities, DEFAULT_WORLD, EXTENSION, Interfaces, KERNEL_WORLD, Limits,
    MANIFEST, MAX_REPLICAS, Manifest, Mode, Needs, Placement, Service, Workers,
};
pub use state::{Assign, Faults, Hold, HoldScope, Space, State, StateKind, Storage};

/// Package errors.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Filesystem or archive I/O failed.
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    /// `manifest.toml` is missing or invalid.
    #[error("manifest: {0}")]
    Manifest(String),
    /// The package does not contain the component named by the manifest.
    #[error("component `{0}` not found")]
    MissingComponent(String),
    /// A path would escape the package root.
    #[error("unsafe path in package: {0}")]
    UnsafePath(String),
    /// The component could not be read as a WebAssembly component.
    #[error("component: {0}")]
    Component(String),
    /// The component and the manifest disagree.
    #[error("the component does not match manifest.toml:\n  - {}", .0.join("\n  - "))]
    Undeclared(Vec<String>),
    /// The package may not follow the previous version: the version it
    /// declares is too low for what changed ([`evolution`]).
    #[error("the package may not follow the previous version:\n  - {}", .0.join("\n  - "))]
    Evolution(Vec<String>),
}

#[cfg(test)]
mod tests;
