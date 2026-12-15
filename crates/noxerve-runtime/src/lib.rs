//! The NoXerve runtime: one process per machine.
//!
//! A runtime hosts the workers of any number of services (WebAssembly
//! components, executed by wasmtime), connects peer-to-peer to the other
//! runtimes of the deployment, and implements the `noxerve:agent` WIT
//! interfaces for its guests: worker sockets, scopes, groups and replicated
//! variables, activity sessions, NoxDataType callables, logging.
//!
//! **Status: skeleton.** This crate currently defines the runtime's settings
//! and its state model; the wasmtime host, the transport and the membership
//! protocol are tracked in `docs/roadmap.md`.

#![forbid(unsafe_code)]

use noxerve_placement::{ClusterSalt, MasterSchedule, View, WorkerId};
use serde::Deserialize;
use std::path::PathBuf;

pub use noxerve_datatype as datatype;
pub use noxerve_pkg as pkg;
pub use noxerve_placement as placement;
pub use noxerve_replication as replication;

/// `settings.toml`: everything a runtime needs to start.
///
/// The old philosophy card said "say no to config, say yes to settings":
/// operators state facts about the machine; the deployment works out roles
/// (placement, masters, replicas) by itself.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Settings {
    /// Where the runtime keeps installed packages and worker storage.
    #[serde(default = "default_data_dir")]
    pub data_dir: PathBuf,
    /// UDP address to listen on for peers (QUIC).
    #[serde(default = "default_listen")]
    pub listen: String,
    /// Peers to contact when joining. Any member will do; none is special.
    #[serde(default)]
    pub join: Vec<String>,
    /// Shared deployment seed (hex or any text). Same for every runtime.
    pub deployment_seed: String,
    /// Masters per generation of the rotating master group.
    #[serde(default = "default_masters")]
    pub master_group_size: usize,
}

fn default_data_dir() -> PathBuf {
    PathBuf::from("./noxerve-data")
}
fn default_listen() -> String {
    "0.0.0.0:43100".into()
}
fn default_masters() -> usize {
    4
}

/// Runtime errors.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The settings file could not be read or parsed.
    #[error("settings: {0}")]
    Settings(String),
    /// The feature is designed but not built yet.
    #[error("not implemented yet: {0} (see docs/roadmap.md)")]
    NotImplemented(&'static str),
}

impl Settings {
    /// Parses settings from TOML.
    pub fn parse(text: &str) -> Result<Self, Error> {
        toml::from_str(text).map_err(|e| Error::Settings(e.to_string()))
    }

    /// The deployment's placement salt.
    pub fn salt(&self) -> ClusterSalt {
        ClusterSalt::derive(self.deployment_seed.as_bytes())
    }
}

/// A runtime's local view of the deployment.
#[derive(Debug)]
pub struct Runtime {
    settings: Settings,
    salt: ClusterSalt,
    view: View,
    masters: MasterSchedule,
}

impl Runtime {
    /// Creates a runtime that, until it joins anyone, sees only itself.
    pub fn new(settings: Settings, me: WorkerId) -> Self {
        let salt = settings.salt();
        let masters = MasterSchedule::new(settings.master_group_size);
        Self {
            settings,
            salt,
            view: View::new(0, [me]),
            masters,
        }
    }

    /// The current membership view.
    pub fn view(&self) -> &View {
        &self.view
    }

    /// The settings this runtime started with.
    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// The current master group for `generation`.
    pub fn masters(&self, generation: u64) -> Vec<WorkerId> {
        self.masters.masters(&self.salt, &self.view, generation)
    }

    /// Starts serving: listen, join peers, host installed services.
    pub fn run(&mut self) -> Result<(), Error> {
        Err(Error::NotImplemented("runtime main loop"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_defaults() {
        let s = Settings::parse("deployment-seed = \"lab\"").unwrap();
        assert_eq!(s.listen, "0.0.0.0:43100");
        assert_eq!(s.master_group_size, 4);
        let rt = Runtime::new(s, 1);
        assert_eq!(rt.masters(0), vec![1]);
    }

    #[test]
    fn wit_package_is_valid() {
        let wit = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../wit");
        let mut resolve = wit_parser::Resolve::default();
        resolve.push_dir(&wit).expect("wit/ must parse");
        assert!(
            resolve
                .worlds
                .iter()
                .any(|(_, w)| w.name == "service-worker"),
            "world service-worker must exist"
        );
    }
}
