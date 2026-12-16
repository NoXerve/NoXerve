//! The NoXerve runtime: the library inside every worker process.
//!
//! Each worker is its own process, on its own copy of the runtime. The
//! runtime hosts the worker's WebAssembly component in wasmtime and
//! implements the `noxerve:platform` WIT interfaces for it, keeps the
//! node's package store, and connects the worker with the other workers of
//! its service and with clients.
//!
//! * [`Settings`]: the node's `settings.toml`;
//! * [`packages`]: the content-addressed package store;
//! * [`host`]: hosting one worker in wasmtime;
//! * [`mesh`]: links, membership, call routing and callable tables;
//! * [`callables`]: callable handles and the import and export tables;
//! * [`wire`]: the frames on a link (provisional);
//! * [`serve`]: a worker's directory, peer key and link, and serving it;
//! * [`call`]: the client side of a connection to a worker.

#![forbid(unsafe_code)]

use noxerve_placement::{ClusterSalt, Profile, View, WorkerId};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

pub mod call;
pub mod callables;
pub mod host;
pub mod mesh;
pub mod packages;
mod replicas;
pub mod serve;
mod values;
pub mod wire;

pub use noxerve_datatype as datatype;
pub use noxerve_membership as membership;
pub use noxerve_pkg as pkg;
pub use noxerve_placement as placement;
pub use noxerve_replication as replication;

/// `settings.toml`: everything a runtime needs to start.
///
/// Say no to config, say yes to settings: operators state facts about the machine; the deployment works out roles
/// (placement, replicas) by itself. No setting makes a node special.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Settings {
    /// Where the runtime keeps installed packages and worker storage.
    #[serde(default = "default_data_dir")]
    pub data_dir: PathBuf,
    /// Workers to join through, as link addresses such as
    /// `quic://192.168.1.10:43100`. Any worker of the service will do; none
    /// is special. `noxerve run --join` adds to these.
    #[serde(default)]
    pub join: Vec<String>,
    /// Shared deployment seed (hex or any text). Same for every node.
    pub deployment_seed: String,
    /// What this node offers, for placement.
    #[serde(default)]
    pub node: NodeSettings,
    /// The links this node listens on. Each kind of link has its own table.
    #[serde(default)]
    pub links: Links,
}

/// `[node]`: facts about this machine that placement uses.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct NodeSettings {
    /// Relative capacity (default 1). 0 means: take no placed work.
    #[serde(default = "one")]
    pub weight: u32,
    /// Where the node is, such as `home` or `office`.
    #[serde(default)]
    pub site: Option<String>,
    /// Features, such as `gpu` or `always-on`.
    #[serde(default)]
    pub features: BTreeSet<String>,
    /// Amounts, such as `ram-mb = 16000` or `vram-mb = 8000`.
    #[serde(default)]
    pub amounts: BTreeMap<String, u64>,
}

impl Default for NodeSettings {
    fn default() -> Self {
        Self {
            weight: 1,
            site: None,
            features: BTreeSet::new(),
            amounts: BTreeMap::new(),
        }
    }
}

impl NodeSettings {
    /// The placement profile these settings describe.
    pub fn profile(&self) -> Profile {
        Profile {
            weight: self.weight,
            site: self.site.clone(),
            features: self.features.clone(),
            amounts: self.amounts.clone(),
        }
    }
}

/// `[links.*]`: transports this node listens on. The core assumes only that
/// some link can carry frames to a neighbour; IP addresses belong to the
/// links that use IP.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Links {
    /// QUIC over UDP/IP.
    #[serde(default)]
    pub quic: Option<QuicLink>,
}

impl Default for Links {
    fn default() -> Self {
        Self {
            quic: Some(QuicLink {
                listen: default_listen(),
            }),
        }
    }
}

/// `[links.quic]`.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct QuicLink {
    /// UDP address to listen on.
    #[serde(default = "default_listen")]
    pub listen: String,
}

fn one() -> u32 {
    1
}

fn default_data_dir() -> PathBuf {
    PathBuf::from("./noxerve-data")
}
fn default_listen() -> String {
    "0.0.0.0:43100".into()
}

/// Runtime errors.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The settings file could not be read or parsed.
    #[error("settings: {0}")]
    Settings(String),
}

impl Settings {
    /// Parses settings from TOML.
    pub fn parse(text: &str) -> Result<Self, Error> {
        toml::from_str(text).map_err(|e| Error::Settings(e.to_string()))
    }

    /// The settings of a node that has no settings file: the deployment
    /// seed `local`, and every other setting at its default. Such a node
    /// forms a deployment of its own.
    pub fn local() -> Self {
        Self::parse("deployment-seed = \"local\"").expect("the local settings parse")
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
}

impl Runtime {
    /// Creates a runtime that, until it joins anyone, sees only itself.
    pub fn new(settings: Settings, me: WorkerId) -> Self {
        let salt = settings.salt();
        Self {
            settings,
            salt,
            view: View::new(0, [me]),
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

    /// The deployment's placement salt.
    pub fn salt(&self) -> &ClusterSalt {
        &self.salt
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_defaults() {
        let s = Settings::parse("deployment-seed = \"lab\"").unwrap();
        assert_eq!(s.links.quic.as_ref().unwrap().listen, "0.0.0.0:43100");
        assert_eq!(s.node.weight, 1);
        let rt = Runtime::new(s, 1);
        assert_eq!(rt.view().members(), &[1]);
        assert_eq!(Settings::local().deployment_seed, "local");
    }

    #[test]
    fn node_profile_from_settings() {
        let s = Settings::parse(
            r#"
deployment-seed = "lab"
join = ["quic://192.168.1.10:43100"]

[node]
weight = 2
site = "home"
features = ["gpu"]
amounts = { ram-mb = 32000 }

[links.quic]
listen = "[::]:43100"
"#,
        )
        .unwrap();
        let p = s.node.profile();
        assert_eq!(p.weight, 2);
        assert!(p.features.contains("gpu"));
        assert_eq!(p.amounts["ram-mb"], 32000);
        assert!(Settings::parse("deployment-seed = \"x\"\nmaster-group-size = 4").is_err());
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
