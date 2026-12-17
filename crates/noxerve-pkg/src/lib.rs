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

pub mod component;
pub mod describe;
pub mod evolution;
pub mod signing;

pub use component::Interfaces as ComponentInterfaces;
pub use describe::Description;

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};

/// The file name of the manifest inside a package.
pub const MANIFEST: &str = "manifest.toml";
/// The extension every package file ends with.
pub const EXTENSION: &str = ".nox";
/// The WIT world services are built against.
pub const DEFAULT_WORLD: &str = "noxerve:platform/service-worker@0.1.0";
/// The WIT world kernel-mode services are built against.
pub const KERNEL_WORLD: &str = "noxerve:platform/kernel-worker@0.1.0";

/// `manifest.toml`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Manifest {
    /// Identity of the service.
    pub service: Service,
    /// The interfaces the service exports and imports.
    #[serde(default)]
    pub interfaces: Interfaces,
    /// Replicated state objects, by name (`[state.<name>]`).
    #[serde(default)]
    pub state: BTreeMap<String, State>,
    /// Holds, by name (`[holds.<name>]`): at most one holder per epoch.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub holds: BTreeMap<String, Hold>,
    /// What a node must offer to run this service's workers.
    #[serde(default)]
    pub needs: Needs,
    /// The only places a worker may keep files.
    #[serde(default)]
    pub storage: Storage,
    /// What else the service may do. Everything is denied by default.
    #[serde(default)]
    pub capabilities: Capabilities,
    /// How many workers to run.
    #[serde(default)]
    pub workers: Workers,
    /// Resource limits per worker.
    #[serde(default)]
    pub limits: Limits,
    /// The law of every exported function, keyed by `interface#function`
    /// (`[laws]`).
    #[serde(default)]
    pub laws: BTreeMap<String, FunctionLaw>,
    /// Who may call each exported function, keyed as `[laws]` is, with `*`
    /// for every function without an entry of its own (`[access]`).
    /// Without either, a function is open to every admitted caller.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub access: BTreeMap<String, Vec<Who>>,
}

/// The `[access]` key that applies to every function without an entry of
/// its own.
pub const ACCESS_DEFAULT: &str = "*";

/// One entry of an `[access]` list: who may call a function. A call is
/// allowed if any entry of the function's list lets its caller in, or the
/// root cluster's own policy allows it; the runtime library checks before the
/// function runs, and refuses with `denied`.
///
/// In the manifest each entry is text: `anyone`, `authenticated`,
/// `group:<name>` or `subject:<name>`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Who {
    /// Every admitted caller, with or without a credential.
    Anyone,
    /// Every caller whose credential the trust set vouches for, whoever it
    /// names.
    Authenticated,
    /// A caller whose credential puts it in this group.
    Group(String),
    /// A caller whose credential names this subject.
    Subject(String),
}

impl Who {
    /// Whether this entry lets in a caller: `None` for a caller without a
    /// valid credential, or the subject and groups its credential names.
    pub fn admits(&self, caller: Option<(&str, &[String])>) -> bool {
        match (self, caller) {
            (Who::Anyone, _) => true,
            (_, None) => false,
            (Who::Authenticated, Some(_)) => true,
            (Who::Group(g), Some((_, groups))) => groups.iter().any(|x| x == g),
            (Who::Subject(s), Some((subject, _))) => s == subject,
        }
    }
}

impl std::fmt::Display for Who {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Who::Anyone => f.write_str("anyone"),
            Who::Authenticated => f.write_str("authenticated"),
            Who::Group(g) => write!(f, "group:{g}"),
            Who::Subject(s) => write!(f, "subject:{s}"),
        }
    }
}

impl std::str::FromStr for Who {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        let named = |name: &str, make: fn(String) -> Who| {
            if name.is_empty() || name.chars().any(|c| c.is_whitespace() || c.is_control()) {
                Err(format!(
                    "`{s}` names no {}",
                    s.split(':').next().unwrap_or("")
                ))
            } else {
                Ok(make(name.to_owned()))
            }
        };
        match s {
            "anyone" => Ok(Who::Anyone),
            "authenticated" => Ok(Who::Authenticated),
            _ => match s.split_once(':') {
                Some(("group", name)) => named(name, Who::Group),
                Some(("subject", name)) => named(name, Who::Subject),
                _ => Err(format!(
                    "unknown caller `{s}`: expected \"anyone\", \"authenticated\", \
                     \"group:<name>\" or \"subject:<name>\""
                )),
            },
        }
    }
}

impl Serialize for Who {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Who {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let text = String::deserialize(d)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

/// `[service]`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Service {
    /// Reverse-DNS style id, e.g. `org.noxerve.command`.
    pub id: String,
    /// Human-readable name.
    pub name: String,
    /// Semantic version.
    pub version: String,
    /// One-line description.
    #[serde(default)]
    pub description: String,
    /// The WIT world the component implements: usually the service's own
    /// world, which includes `noxerve:platform/service-worker`, or
    /// `noxerve:platform/kernel-worker` in kernel mode.
    #[serde(default = "default_world")]
    pub world: String,
    /// Path of the component inside the package.
    #[serde(default = "default_component")]
    pub component: String,
    /// The mode the service asks to run in. Only a kernel-mode service may
    /// import the kernel interfaces, and only once its host grants it
    /// kernel mode; the package asks, it never grants.
    #[serde(default)]
    pub mode: Mode,
}

/// `[service] mode`: which platform interfaces a hosted service may import.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    /// The user world, `noxerve:platform/service-worker`: the service's own
    /// group, state and interfaces, and the interfaces it imports.
    #[default]
    User,
    /// The kernel world, `noxerve:platform/kernel-worker`: the user world
    /// plus the kernel interfaces, which reach across services. Its host
    /// links them only when the host program grants kernel mode.
    Kernel,
}

impl Mode {
    /// The mode's name in the manifest: `user` or `kernel`.
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::User => "user",
            Mode::Kernel => "kernel",
        }
    }
}

impl std::fmt::Display for Mode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

fn default_world() -> String {
    DEFAULT_WORLD.into()
}
fn default_component() -> String {
    "service.wasm".into()
}

/// `[interfaces]`: the service's API, declared. Names are fully qualified
/// WIT interfaces such as `example:chat/chat@1.0.0`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Interfaces {
    /// Interfaces this service provides. Clients and other services import them.
    #[serde(default)]
    pub exports: Vec<String>,
    /// Other services' interfaces this service uses. This is also the
    /// permission list: a service can call nothing it does not import.
    /// The platform (`noxerve:platform/*`) is always available.
    #[serde(default)]
    pub imports: Vec<String>,
}

/// `[state.<name>]`: a replicated object, opened in code by its name.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct State {
    /// The kind, which sets the consistency.
    pub kind: StateKind,
    /// The placement key of entries, such as `room-id`: related state and
    /// work with the same key land on the same workers. Not for a `blob`,
    /// which is placed by its id.
    #[serde(default)]
    pub key: Option<String>,
    /// How many workers keep each blob, for a `blob` only; by default
    /// `[workers].replicas`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replicas: Option<u32>,
}

/// `[holds.<name>]`: a hold, opened in code by its name (docs/protocol.md,
/// section 7.5). Its voters grant each epoch to one holder, with a
/// certificate of their signed votes.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Hold {
    /// Where the hold has its instances, and who votes on each.
    #[serde(default)]
    pub scope: HoldScope,
    /// Who decides which worker holds it.
    #[serde(default)]
    pub assign: Assign,
    /// How many workers vote on each instance: odd. By default the
    /// smaller of 5 and the workers in scope, made odd.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voters: Option<u32>,
    /// Whether the workers lend the hold to clients on their node; for a
    /// `machine` hold that workers contend for only.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub lend: bool,
    /// The faults the voters tolerate.
    #[serde(default)]
    pub faults: Faults,
}

/// Where a hold has its instances.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HoldScope {
    /// One instance for the whole group; every worker is a candidate.
    #[default]
    Group,
    /// One instance per node: the workers on the node vote and are its
    /// candidates.
    Machine,
}

/// Who decides which worker holds a hold.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Assign {
    /// Workers ask for it in code (`acquire`, `try-acquire`).
    #[default]
    Contend,
    /// The runtime library keeps it on the first live candidate of the
    /// succession order, and calls the service's `holds` export when its
    /// worker holds it and when it lost it.
    Runtime,
}

/// The faults a hold's voters tolerate.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Faults {
    /// Crashes: a majority of the voters grants each epoch. Votes are
    /// signed all the same, and a voter that signs two grants of one
    /// epoch is proved to have lied and is evicted.
    #[default]
    Crash,
}

/// The kind of a state object, from the weakest coordination that is
/// correct for it (see docs/replication.md).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StateKind {
    /// A counter that merges without coordination (CRDT).
    Counter,
    /// A set that merges without coordination (CRDT).
    Set,
    /// A map whose entries merge without coordination (CRDT,
    /// last-writer-wins per entry).
    Map,
    /// Linearizable read/write values through a leaderless quorum.
    Register,
    /// Immutable byte strings addressed by their content, cut into chunks
    /// that replicas pull from each other (coordination-free).
    Blob,
    /// Mutual exclusion; needs a reachable majority.
    Lock,
    /// A FIFO queue; needs a reachable majority.
    Queue,
}

/// What running a function twice does: the law an exported function
/// declares. The callee's law decides whether the runtime library may send
/// a call again, never a flag the caller sends.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Law {
    /// Changes nothing. Implies `idempotent`: a call may be retried, sent
    /// to a second worker (hedged) or run concurrently with others.
    ReadOnly,
    /// Running it twice has the effect of running it once: a call may be
    /// retried and hedged.
    Idempotent,
    /// Runs at most once per call: never retried, never hedged.
    Once,
}

impl Law {
    /// Every law, from the one that licenses the most.
    pub const ALL: [Law; 3] = [Law::ReadOnly, Law::Idempotent, Law::Once];

    /// The law's name in `[laws]`: `read-only`, `idempotent` or `once`.
    pub fn as_str(self) -> &'static str {
        match self {
            Law::ReadOnly => "read-only",
            Law::Idempotent => "idempotent",
            Law::Once => "once",
        }
    }

    /// Whether a call may be sent more than once: retried after a failure
    /// or hedged with a second copy. True for `read-only` and `idempotent`.
    pub fn may_repeat(self) -> bool {
        matches!(self, Law::ReadOnly | Law::Idempotent)
    }
}

impl std::fmt::Display for Law {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for Law {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Law::ALL
            .into_iter()
            .find(|l| l.as_str() == s)
            .ok_or_else(|| {
                format!("unknown law `{s}`: expected \"read-only\", \"idempotent\" or \"once\"")
            })
    }
}

/// One entry of `[laws]`: a function's law, and for a `once` function
/// optionally the parameter that names each effect.
///
/// In the manifest an entry is the law alone (`"read-only"`) or a table
/// (`{ law = "once", effect-key = "order-id" }`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub struct FunctionLaw {
    /// The law.
    pub law: Law,
    /// The parameter whose value names the call's effect. Only for `once`.
    pub effect_key: Option<String>,
}

impl From<Law> for FunctionLaw {
    fn from(law: Law) -> Self {
        FunctionLaw {
            law,
            effect_key: None,
        }
    }
}

impl<'de> Deserialize<'de> for FunctionLaw {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = FunctionLaw;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(
                    "a law (\"read-only\", \"idempotent\" or \"once\") or a table \
                     { law = .., effect-key = .. }",
                )
            }
            fn visit_str<E: serde::de::Error>(self, s: &str) -> Result<FunctionLaw, E> {
                s.parse::<Law>().map(FunctionLaw::from).map_err(E::custom)
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<FunctionLaw, A::Error> {
                use serde::de::Error;
                let (mut law, mut effect_key) = (None, None);
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "law" => {
                            let s: String = map.next_value()?;
                            law = Some(s.parse::<Law>().map_err(A::Error::custom)?);
                        }
                        "effect-key" => effect_key = Some(map.next_value::<String>()?),
                        other => {
                            return Err(A::Error::unknown_field(other, &["law", "effect-key"]));
                        }
                    }
                }
                Ok(FunctionLaw {
                    law: law.ok_or_else(|| A::Error::missing_field("law"))?,
                    effect_key,
                })
            }
        }
        d.deserialize_any(Visitor)
    }
}

/// `[needs]`: what a node must offer to run a worker. Placement only
/// considers nodes whose profile meets these.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Needs {
    /// Node features required, such as `gpu`.
    #[serde(default)]
    pub features: Vec<String>,
    /// Node amounts required at least, such as `ram-mb = 4096`.
    #[serde(default)]
    pub at_least: BTreeMap<String, u64>,
}

/// `[storage]`: where a worker may keep files. A service never chooses host
/// paths: the host mounts each declared space at a fixed path inside the
/// sandbox (through WASI preopens) and enforces its size. Nothing else on
/// the host is visible. The package's `assets/` is always mounted
/// read-only at `/assets`.
///
/// Files are local to one node. Data that must survive a worker moving to
/// another node belongs in declared `[state]` or in a storage service.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Storage {
    /// `/data`: private to this worker, kept across restarts and upgrades.
    #[serde(default)]
    pub data: Option<Space>,
    /// `/cache`: private to this worker; the host may empty it at any time.
    #[serde(default)]
    pub cache: Option<Space>,
}

/// One storage space.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Space {
    /// The most it may hold, in MiB.
    pub size_mb: u32,
}

impl Space {
    /// The most it may hold, in bytes: what the host enforces.
    pub fn size_bytes(&self) -> u64 {
        u64::from(self.size_mb) << 20
    }
}

impl Storage {
    /// The fixed path of the private persistent space.
    pub const DATA: &'static str = "/data";
    /// The fixed path of the evictable space.
    pub const CACHE: &'static str = "/cache";
    /// The fixed path of the package's read-only assets.
    pub const ASSETS: &'static str = "/assets";
}

/// `[capabilities]`. Least privilege: declared up front, granted
/// by the host, denied when absent. Calling other services is declared in
/// `[interfaces].imports` instead.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Capabilities {
    /// Outbound network destinations outside NoXerve (`host:port`).
    #[serde(default)]
    pub network: Vec<String>,
    /// Privileged: start processes on the node. Requires operator approval
    /// at install time.
    #[serde(default)]
    pub process: bool,
}

/// `[workers]`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Workers {
    /// Minimum number of workers.
    #[serde(default = "one")]
    pub min: u32,
    /// Maximum number of workers (unbounded if absent).
    #[serde(default)]
    pub max: Option<u32>,
    /// Replicas per replicated record.
    #[serde(default = "three")]
    pub replicas: u32,
    /// How the workers are placed on nodes.
    #[serde(default)]
    pub placement: Placement,
}

impl Default for Workers {
    fn default() -> Self {
        Self {
            min: 1,
            max: None,
            replicas: 3,
            placement: Placement::default(),
        }
    }
}

/// `[workers] placement`: how a service's workers are placed on nodes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Placement {
    /// Workers run on nodes that placement chooses among those that meet
    /// `[needs]`, between `min` and `max` of them, and each call or piece
    /// of state goes to the workers responsible for its key.
    #[default]
    Distributed,
    /// One worker runs on every node whose profile meets `[needs]`, for a
    /// service that wraps something that cannot be distributed, such as a
    /// GPU or a device. A client reaches the worker on its own node, or one
    /// picked by key.
    PerNode,
}

fn one() -> u32 {
    1
}
fn three() -> u32 {
    3
}

/// `[limits]`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Limits {
    /// Linear memory cap per worker, in MiB.
    #[serde(default = "sixty_four")]
    pub memory_mb: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Self { memory_mb: 64 }
    }
}

fn sixty_four() -> u32 {
    64
}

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

impl Manifest {
    /// Parses and validates a manifest.
    pub fn parse(text: &str) -> Result<Self, Error> {
        let m: Manifest = toml::from_str(text).map_err(|e| Error::Manifest(e.to_string()))?;
        m.validate()?;
        Ok(m)
    }

    /// Checks fields that serde cannot.
    pub fn validate(&self) -> Result<(), Error> {
        let s = &self.service;
        if s.id.is_empty()
            || !s
                .id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || ".-_".contains(c))
        {
            return Err(Error::Manifest(format!("invalid service id `{}`", s.id)));
        }
        if s.version.is_empty() {
            return Err(Error::Manifest("version must not be empty".into()));
        }
        safe_relative(&s.component)?;
        if let Some(max) = self.workers.max
            && max < self.workers.min
        {
            return Err(Error::Manifest("workers.max is below workers.min".into()));
        }
        if self.workers.placement == Placement::PerNode && self.workers.max.is_some() {
            return Err(Error::Manifest(
                "a per-node service runs one worker on every node that meets [needs]; \
                 it takes no workers.max"
                    .into(),
            ));
        }
        for name in self
            .interfaces
            .exports
            .iter()
            .chain(&self.interfaces.imports)
        {
            if !is_interface_name(name) {
                return Err(Error::Manifest(format!(
                    "`{name}` is not a WIT interface name like `example:chat/chat@1.0.0`"
                )));
            }
            if name.starts_with(component::PLATFORM) {
                return Err(Error::Manifest(format!(
                    "`{name}` is part of the platform; do not list it in [interfaces]"
                )));
            }
        }
        for name in self.state.keys() {
            if name.is_empty()
                || !name
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
            {
                return Err(Error::Manifest(format!(
                    "state name `{name}` must be lowercase kebab-case"
                )));
            }
        }
        for (name, state) in &self.state {
            match (state.kind, state.replicas) {
                (StateKind::Blob, Some(0)) => {
                    return Err(Error::Manifest(format!(
                        "state.{name}.replicas must be at least 1"
                    )));
                }
                (StateKind::Blob, _) | (_, None) => {}
                (kind, Some(_)) => {
                    return Err(Error::Manifest(format!(
                        "state.{name}.replicas applies to a blob, not a {kind:?}; \
                         [workers].replicas sets it for the other kinds"
                    )));
                }
            }
            if state.kind == StateKind::Blob && state.key.is_some() {
                return Err(Error::Manifest(format!(
                    "state.{name}.key does not apply to a blob, which is placed by its id"
                )));
            }
        }
        for (name, hold) in &self.holds {
            if !is_kebab(name) {
                return Err(Error::Manifest(format!(
                    "hold name `{name}` must be lowercase kebab-case"
                )));
            }
            if self.state.contains_key(name) {
                return Err(Error::Manifest(format!(
                    "`{name}` is declared as both a hold and a state object"
                )));
            }
            if let Some(k) = hold.voters
                && k % 2 == 0
            {
                return Err(Error::Manifest(format!(
                    "holds.{name}.voters must be odd, not {k}"
                )));
            }
            if hold.lend && hold.scope != HoldScope::Machine {
                return Err(Error::Manifest(format!(
                    "holds.{name}.lend needs scope = \"machine\": only a machine hold is \
                     lent to the clients on a node"
                )));
            }
            if hold.lend && hold.assign == Assign::Runtime {
                return Err(Error::Manifest(format!(
                    "holds.{name}.lend needs assign = \"contend\": the runtime library \
                     keeps an assigned hold on a worker"
                )));
            }
        }
        for (name, space) in [("data", self.storage.data), ("cache", self.storage.cache)] {
            if space.is_some_and(|s| s.size_mb == 0) {
                return Err(Error::Manifest(format!(
                    "storage.{name}.size-mb must be at least 1"
                )));
            }
        }
        if self.workers.replicas == 0 {
            return Err(Error::Manifest(
                "workers.replicas must be at least 1".into(),
            ));
        }
        for (key, law) in &self.laws {
            self.check_law(key, law)?;
        }
        for key in self.access.keys() {
            if key != ACCESS_DEFAULT {
                self.check_function_key("access", key)?;
            }
        }
        Ok(())
    }

    /// Checks a function key of `[laws]` or `[access]` against the
    /// manifest alone.
    fn check_function_key(&self, table: &str, key: &str) -> Result<(), Error> {
        let bad = |why: String| Err(Error::Manifest(format!("[{table}] `{key}`: {why}")));
        match key.split_once('#') {
            Some((interface, function)) => {
                if !self.interfaces.exports.iter().any(|e| e == interface) {
                    return bad(format!(
                        "`{interface}` is not in [interfaces].exports; key it as \
                         `interface#function`, with the interface as exports lists it"
                    ));
                }
                if function.is_empty() {
                    return bad("names no function after `#`".into());
                }
            }
            None if !is_kebab(key) => {
                return bad("key it as `interface#function`, such as \
                     `example:notes/notes@0.1.0#get`"
                    .into());
            }
            None => {}
        }
        Ok(())
    }

    /// Checks one `[laws]` entry against the manifest alone; [`pack`] also
    /// checks it against the component's functions.
    fn check_law(&self, key: &str, law: &FunctionLaw) -> Result<(), Error> {
        let bad = |why: String| Err(Error::Manifest(format!("[laws] `{key}`: {why}")));
        self.check_function_key("laws", key)?;
        if let Some(param) = &law.effect_key {
            if law.law != Law::Once {
                return bad(format!(
                    "only a `once` function names an effect key; a `{}` function may already run twice",
                    law.law
                ));
            }
            if !is_kebab(param) {
                return bad(format!("effect-key `{param}` is not a parameter name"));
            }
        }
        Ok(())
    }

    /// The law of `function` of the exported `interface` (its full name,
    /// as `[interfaces].exports` lists it), or of a function the world
    /// exports directly when `interface` is `None`.
    pub fn law_of(&self, interface: Option<&str>, function: &str) -> Option<&FunctionLaw> {
        match interface {
            Some(i) => self.laws.get(&format!("{i}#{function}")),
            None => self.laws.get(function),
        }
    }

    /// Who may call `function`, keyed as [`Manifest::law_of`] keys it: its
    /// own `[access]` entry, else the entry `*`, else every admitted caller.
    pub fn access_of(&self, interface: Option<&str>, function: &str) -> Vec<Who> {
        let key = match interface {
            Some(i) => format!("{i}#{function}"),
            None => function.to_owned(),
        };
        self.access
            .get(&key)
            .or_else(|| self.access.get(ACCESS_DEFAULT))
            .cloned()
            .unwrap_or_else(|| vec![Who::Anyone])
    }

    /// The canonical package file name.
    pub fn file_name(&self) -> String {
        format!("{}-{}{}", self.service.id, self.service.version, EXTENSION)
    }
}

/// `namespace:package/interface`, optionally `@version`.
fn is_interface_name(name: &str) -> bool {
    let (base, _version) = name.split_once('@').unwrap_or((name, ""));
    let Some((package, interface)) = base.split_once('/') else {
        return false;
    };
    let Some((namespace, package)) = package.split_once(':') else {
        return false;
    };
    [namespace, package, interface].iter().all(|part| {
        !part.is_empty()
            && part
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    })
}

/// Lowercase letters, digits and `-`, not empty: a WIT name.
fn is_kebab(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

fn safe_relative(path: &str) -> Result<(), Error> {
    let p = Path::new(path);
    if p.is_absolute()
        || p.components()
            .any(|c| !matches!(c, std::path::Component::Normal(_)))
    {
        return Err(Error::UnsafePath(path.into()));
    }
    Ok(())
}

/// What [`inspect`] finds in a package.
#[derive(Clone, Debug)]
pub struct Inspection {
    /// What the service exports, with its types and laws.
    pub description: Description,
    /// The parsed manifest.
    pub manifest: Manifest,
    /// Every file in the archive, sorted.
    pub files: Vec<String>,
    /// The package digest: the BLAKE3 hash of its uncompressed tar stream,
    /// hex. It does not depend on the compression.
    pub digest: String,
    /// The component's imported and exported interfaces.
    pub interfaces: ComponentInterfaces,
}

/// Packs `source_dir` (which must contain `manifest.toml` and the component)
/// into `out_dir`, returning the path of the new package. Refuses a
/// component whose interfaces differ from the manifest's declaration.
pub fn pack(source_dir: &Path, out_dir: &Path) -> Result<PathBuf, Error> {
    pack_checked(source_dir, out_dir, None).map(|(path, _)| path)
}

/// Packs as [`pack`] does, once the package is found to follow `previous`,
/// the package of the service's previous version: its version is high
/// enough for what changed ([`evolution`]). Writes nothing otherwise.
pub fn pack_after(
    source_dir: &Path,
    out_dir: &Path,
    previous: &Path,
) -> Result<(PathBuf, evolution::Evolution), Error> {
    let (path, evolution) = pack_checked(source_dir, out_dir, Some(previous))?;
    Ok((
        path,
        evolution.expect("checked against the previous package"),
    ))
}

fn pack_checked(
    source_dir: &Path,
    out_dir: &Path,
    previous: Option<&Path>,
) -> Result<(PathBuf, Option<evolution::Evolution>), Error> {
    // CRLF line endings (a Windows checkout) are packed as LF, so that one
    // source makes the same package on every OS. TOML reads both alike.
    let manifest_text = std::fs::read_to_string(source_dir.join(MANIFEST))
        .map_err(|e| Error::Manifest(format!("reading {MANIFEST}: {e}")))?
        .replace("\r\n", "\n");
    let manifest = Manifest::parse(&manifest_text)?;
    let component_path = source_dir.join(&manifest.service.component);
    if !component_path.is_file() {
        return Err(Error::MissingComponent(manifest.service.component.clone()));
    }
    let component = std::fs::read(&component_path)?;
    ComponentInterfaces::of_component(&component)?.check(&manifest)?;
    let evolution = match previous {
        Some(previous) => {
            let previous = inspect(previous)?;
            let description = Description::of_component(&component, &manifest, "")?;
            Some(
                evolution::evolve(
                    (&previous.description, &previous.manifest),
                    (&description, &manifest),
                )?
                .into_result()?,
            )
        }
        None => None,
    };

    let mut files = vec![MANIFEST.to_string(), manifest.service.component.clone()];
    let assets = source_dir.join("assets");
    if assets.is_dir() {
        collect(&assets, source_dir, &mut files)?;
    }
    files.sort();
    files.dedup();

    std::fs::create_dir_all(out_dir)?;
    let out = out_dir.join(manifest.file_name());
    let encoder = zstd::Encoder::new(std::fs::File::create(&out)?, 19)?;
    let mut tar = tar::Builder::new(encoder);
    for rel in &files {
        let data = if rel == MANIFEST {
            manifest_text.as_bytes().to_vec()
        } else {
            std::fs::read(source_dir.join(rel))?
        };
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_mtime(0);
        header.set_uid(0);
        header.set_gid(0);
        header.set_cksum();
        tar.append_data(&mut header, rel, data.as_slice())?;
    }
    tar.into_inner()?.finish()?;
    Ok((out, evolution))
}

fn collect(dir: &Path, root: &Path, out: &mut Vec<String>) -> Result<(), Error> {
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            collect(&path, root, out)?;
        } else if path.is_file() {
            let rel = path.strip_prefix(root).expect("inside root");
            out.push(rel.to_string_lossy().replace('\\', "/"));
        }
    }
    Ok(())
}

/// Reads a package without unpacking it to disk.
pub fn inspect(package: &Path) -> Result<Inspection, Error> {
    let bytes = std::fs::read(package)?;
    let mut archive = tar::Archive::new(Hashing::new(zstd::Decoder::new(bytes.as_slice())?));
    let mut files = Vec::new();
    let mut contents = BTreeMap::new();
    for entry in archive.entries()? {
        let mut entry = entry?;
        let path = entry.path()?.to_string_lossy().into_owned();
        safe_relative(&path)?;
        if path == MANIFEST || path.ends_with(".wasm") {
            let mut data = Vec::new();
            entry.read_to_end(&mut data)?;
            contents.insert(path.clone(), data);
        }
        files.push(path);
    }
    // The digest covers the whole stream, also what follows the end of the
    // archive.
    let mut rest = archive.into_inner();
    std::io::copy(&mut rest, &mut std::io::sink())?;
    let digest = rest.hasher.finalize().to_hex().to_string();
    let manifest_text = contents
        .get(MANIFEST)
        .map(|b| String::from_utf8_lossy(b).into_owned());
    files.sort();
    let manifest = Manifest::parse(
        &manifest_text.ok_or_else(|| Error::Manifest(format!("{MANIFEST} missing")))?,
    )?;
    let component = contents
        .get(&manifest.service.component)
        .ok_or_else(|| Error::MissingComponent(manifest.service.component.clone()))?;
    let interfaces = ComponentInterfaces::of_component(component)?;
    interfaces.check(&manifest)?;
    let description = Description::of_component(component, &manifest, &digest)?;
    Ok(Inspection {
        description,
        manifest,
        files,
        digest,
        interfaces,
    })
}

impl Inspection {
    /// What changed from `previous`, the package of the service's previous
    /// version, and whether this package may follow it ([`evolution`]).
    pub fn evolution_from(&self, previous: &Inspection) -> Result<evolution::Evolution, Error> {
        evolution::evolve(
            (&previous.description, &previous.manifest),
            (&self.description, &self.manifest),
        )
    }
}

/// A reader that hashes what it reads.
struct Hashing<R> {
    inner: R,
    hasher: blake3::Hasher,
}

impl<R> Hashing<R> {
    fn new(inner: R) -> Self {
        Hashing {
            inner,
            hasher: blake3::Hasher::new(),
        }
    }
}

impl<R: Read> Read for Hashing<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.hasher.update(&buf[..n]);
        Ok(n)
    }
}

/// Where the signature of `package` is kept: next to it, with
/// [`signing::SIGNATURE_EXTENSION`] added (`hello-0.1.0.nox.sig`).
pub fn signature_path(package: &Path) -> PathBuf {
    let mut name = package.as_os_str().to_owned();
    name.push(signing::SIGNATURE_EXTENSION);
    PathBuf::from(name)
}

/// Reads the signature next to `package`, if there is one.
pub fn read_signature(package: &Path) -> Result<Option<Vec<u8>>, Error> {
    match std::fs::read(signature_path(package)) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// Signs `package` with `key`: checks the package as [`inspect`] does, and
/// writes its signature next to it. Returns the signature's path and the
/// signature. Signing changes neither the package nor its digest.
pub fn sign(
    package: &Path,
    key: &signing::SigningKey,
) -> Result<(PathBuf, signing::Signature), Error> {
    let info = inspect(package)?;
    let digest = signing::from_hex(&info.digest).expect("inspect gives a hex digest");
    let signature = signing::Signature::sign(key, &digest);
    let path = signature_path(package);
    std::fs::write(&path, signature.to_bytes())?;
    Ok((path, signature))
}

/// Unpacks a package into `dest`, refusing paths that escape it.
pub fn unpack(package: &Path, dest: &Path) -> Result<Inspection, Error> {
    let inspection = inspect(package)?;
    let bytes = std::fs::read(package)?;
    unpack_tar(zstd::Decoder::new(bytes.as_slice())?, dest)?;
    Ok(inspection)
}

/// Unpacks the tar stream of a package (section 8.2 of the protocol) into
/// `dest`. It writes files and folders only, inside `dest`: it refuses an
/// entry whose path escapes `dest`, and a link, device or any other kind of
/// entry, which a package never holds. [`unpack`] checks the package first,
/// then calls this.
pub fn unpack_tar(tar: impl std::io::Read, dest: &Path) -> Result<(), Error> {
    let mut archive = tar::Archive::new(tar);
    std::fs::create_dir_all(dest)?;
    for entry in archive.entries()? {
        let mut entry = entry?;
        let kind = entry.header().entry_type();
        if !kind.is_file() && !kind.is_dir() {
            return Err(Error::UnsafePath(format!(
                "{}: a {kind:?} entry, where a package holds only files",
                entry.path()?.to_string_lossy()
            )));
        }
        if !entry.unpack_in(dest)? {
            return Err(Error::UnsafePath(
                entry.path()?.to_string_lossy().into_owned(),
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const MANIFEST_TEXT: &str = r#"
[service]
id = "org.noxerve.hello"
name = "Hello"
version = "0.1.0"
world = "test:hello/service@0.1.0"

[interfaces]
exports = ["test:hello/greet@0.1.0"]

[state.greetings]
kind = "counter"

[state.rooms]
kind = "map"
key = "room-id"

[needs]
features = ["gpu"]
at-least = { ram-mb = 4096 }

[storage]
data = { size-mb = 16 }

[workers]
min = 2
replicas = 3

[laws]
"test:hello/greet@0.1.0#echo" = "read-only"
"test:hello/greet@0.1.0#[constructor]session" = { law = "once", effect-key = "name" }
"test:hello/greet@0.1.0#[method]session.greet" = "idempotent"
"#;

    const TEST_WIT: &str = r#"
package test:hello@0.1.0;

interface greet {
    echo: func(text: string) -> string;
    resource session {
        constructor(name: string) -> result<session, string>;
        greet: func() -> string;
    }
}

interface other {
    ping: func();
}

world service {
    include noxerve:platform/service-worker@0.1.0;
    export greet;
}

world service-using-other {
    include service;
    import other;
}

world bare {
    export greet;
}

world kernel-service {
    include noxerve:platform/kernel-worker@0.1.0;
    export greet;
}

world holding-service {
    include service;
    export noxerve:platform/holds@0.1.0;
}

/// Shapes, colors and sessions.
interface rich {
    use noxerve:platform/types@0.1.0.{callable};

    /// Who answered.
    record info {
        worker: u64,
        peers: list<u64>,
        note: option<string>,
    }

    variant shape {
        none,
        circle(f64),
        named(string),
    }

    enum color { red, green }

    flags perms { read, write }

    type id = u32;

    /// Says who answered.
    whoami: func() -> info;
    paint: func(c: color, p: perms, s: shape) -> result<tuple<u8, s64>, string>;
    greeter: func(id: id) -> callable;
    take: func(cb: callable, data: list<u8>) -> result<_, string>;

    resource session {
        constructor(name: string);
        greet: func() -> string;
        merge: static func(a: borrow<session>, b: session) -> session;
    }
    open: func(name: string) -> result<session, string>;
}

world rich-service {
    include noxerve:platform/service-worker@0.1.0;
    export rich;
}
"#;

    /// Builds a component for one of the worlds in `TEST_WIT`, against the
    /// real platform WIT.
    fn component(world: &str) -> Vec<u8> {
        let mut resolve = wit_parser::Resolve::default();
        resolve
            .push_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../wit"))
            .unwrap();
        let pkg = resolve.push_str("test.wit", TEST_WIT).unwrap();
        let world = resolve.select_world(&[pkg], Some(world)).unwrap();
        let mut module = wit_component::dummy_module(
            &resolve,
            world,
            wit_parser::ManglingAndAbi::Standard32,
            wit_component::IndexType::I32,
        );
        wit_component::embed_component_metadata(
            &mut module,
            &resolve,
            world,
            wit_component::StringEncoding::UTF8,
            false,
        )
        .unwrap();
        wit_component::ComponentEncoder::default()
            .module(&module)
            .unwrap()
            .validate(true)
            .encode()
            .unwrap()
    }

    fn source(manifest: &str, world: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(MANIFEST), manifest).unwrap();
        std::fs::write(dir.path().join("service.wasm"), component(world)).unwrap();
        std::fs::create_dir_all(dir.path().join("assets/img")).unwrap();
        std::fs::write(dir.path().join("assets/img/logo.txt"), b"logo").unwrap();
        dir
    }

    #[test]
    fn defaults_apply() {
        let m = Manifest::parse(MANIFEST_TEXT).unwrap();
        assert_eq!(m.service.component, "service.wasm");
        assert_eq!(m.limits.memory_mb, 64);
        assert!(!m.capabilities.process);
        assert_eq!(m.service.mode, Mode::User);
        assert_eq!(m.state["greetings"].kind, StateKind::Counter);
        assert_eq!(m.state["rooms"].key.as_deref(), Some("room-id"));
        assert_eq!(m.storage.data, Some(Space { size_mb: 16 }));
        assert_eq!(m.storage.cache, None);
        assert_eq!(m.needs.features, vec!["gpu"]);
        assert_eq!(m.needs.at_least["ram-mb"], 4096);
        assert_eq!(m.file_name(), "org.noxerve.hello-0.1.0.nox");
        assert_eq!(
            m.law_of(Some("test:hello/greet@0.1.0"), "echo"),
            Some(&FunctionLaw::from(Law::ReadOnly))
        );
        assert_eq!(
            m.law_of(Some("test:hello/greet@0.1.0"), "[constructor]session"),
            Some(&FunctionLaw {
                law: Law::Once,
                effect_key: Some("name".into())
            })
        );
        assert_eq!(m.law_of(None, "echo"), None);
    }

    #[test]
    fn laws_license_repeats() {
        assert!(Law::ReadOnly.may_repeat() && Law::Idempotent.may_repeat());
        assert!(!Law::Once.may_repeat());
        for law in Law::ALL {
            assert_eq!(law.as_str().parse::<Law>(), Ok(law));
        }
    }

    #[test]
    fn rejects_bad_laws() {
        let base = "[service]\nid=\"a\"\nname=\"x\"\nversion=\"1\"\n\
                    [interfaces]\nexports=[\"example:x/api@1.0.0\"]\n[laws]\n";
        let ok = format!("{base}\"example:x/api@1.0.0#get\" = \"read-only\"\nping = \"once\"");
        Manifest::parse(&ok).unwrap();
        for (bad, why) in [
            (
                "\"example:x/api@1.0.0#get\" = \"sometimes\"",
                "unknown law `sometimes`",
            ),
            (
                "\"example:x/api@1.0.0#get\" = { law = \"once\", retries = 3 }",
                "unknown field",
            ),
            (
                "\"example:x/api@1.0.0#get\" = { effect-key = \"id\" }",
                "missing field `law`",
            ),
            (
                "\"example:y/api@1.0.0#get\" = \"once\"",
                "not in [interfaces].exports",
            ),
            ("\"example:x/api@1.0.0#\" = \"once\"", "names no function"),
            ("\"api.get\" = \"once\"", "interface#function"),
            (
                "\"example:x/api@1.0.0#put\" = { law = \"idempotent\", effect-key = \"id\" }",
                "only a `once` function",
            ),
        ] {
            let err = Manifest::parse(&format!("{base}{bad}"))
                .unwrap_err()
                .to_string();
            assert!(err.contains(why), "{bad}: {err}");
        }
    }

    #[test]
    fn pack_refuses_functions_without_laws() {
        let out = tempfile::tempdir().unwrap();
        let line = "\"test:hello/greet@0.1.0#echo\" = \"read-only\"\n";
        let missing = MANIFEST_TEXT.replace(line, "");
        let err = pack(source(&missing, "service").path(), out.path()).unwrap_err();
        assert!(
            err.to_string()
                .contains("exports `test:hello/greet@0.1.0#echo` without a law"),
            "{err}"
        );

        let unknown = MANIFEST_TEXT.replace(
            line,
            &format!("{line}\"test:hello/greet@0.1.0#nope\" = \"once\"\n"),
        );
        let err = pack(source(&unknown, "service").path(), out.path()).unwrap_err();
        assert!(
            err.to_string().contains(
                "declares `test:hello/greet@0.1.0#nope`, which the component does not export"
            ),
            "{err}"
        );

        let wrong_key = MANIFEST_TEXT.replace("effect-key = \"name\"", "effect-key = \"order-id\"");
        let err = pack(source(&wrong_key, "service").path(), out.path()).unwrap_err();
        assert!(
            err.to_string().contains("not one of its parameters (name)"),
            "{err}"
        );
    }

    #[test]
    fn access_names_who_may_call() {
        let base = "[service]\nid=\"a\"\nname=\"x\"\nversion=\"1\"\n\
                    [interfaces]\nexports=[\"example:x/api@1.0.0\"]\n[access]\n";
        let open = Manifest::parse(base).unwrap();
        assert_eq!(
            open.access_of(Some("example:x/api@1.0.0"), "get"),
            [Who::Anyone]
        );
        let m = Manifest::parse(&format!(
            "{base}\"*\" = [\"authenticated\"]\n\
             \"example:x/api@1.0.0#get\" = [\"anyone\"]\n\
             \"example:x/api@1.0.0#purge\" = [\"group:admins\", \"subject:root\"]\n\
             \"example:x/api@1.0.0#off\" = []\n\
             ping = [\"group:ops\"]"
        ))
        .unwrap();
        let api = Some("example:x/api@1.0.0");
        assert_eq!(m.access_of(api, "get"), [Who::Anyone]);
        assert_eq!(m.access_of(api, "put"), [Who::Authenticated]);
        assert_eq!(
            m.access_of(api, "purge"),
            [Who::Group("admins".into()), Who::Subject("root".into())]
        );
        assert!(m.access_of(api, "off").is_empty());
        assert_eq!(m.access_of(None, "ping"), [Who::Group("ops".into())]);

        let ops = ["ops".to_owned()];
        assert!(Who::Anyone.admits(None));
        assert!(!Who::Authenticated.admits(None));
        assert!(Who::Authenticated.admits(Some(("alice", &[]))));
        assert!(Who::Group("ops".into()).admits(Some(("alice", &ops))));
        assert!(!Who::Group("ops".into()).admits(Some(("alice", &[]))));
        assert!(Who::Subject("alice".into()).admits(Some(("alice", &[]))));
        assert!(!Who::Subject("bob".into()).admits(Some(("alice", &ops))));
        for who in ["anyone", "authenticated", "group:ops", "subject:alice"] {
            assert_eq!(who.parse::<Who>().unwrap().to_string(), who);
        }

        for (bad, why) in [
            (
                "\"example:x/api@1.0.0#get\" = [\"everyone\"]",
                "unknown caller",
            ),
            (
                "\"example:x/api@1.0.0#get\" = [\"group:\"]",
                "names no group",
            ),
            (
                "\"example:x/api@1.0.0#get\" = [\"subject:a b\"]",
                "names no subject",
            ),
            (
                "\"example:y/api@1.0.0#get\" = [\"anyone\"]",
                "not in [interfaces].exports",
            ),
            ("\"api.get\" = [\"anyone\"]", "interface#function"),
            ("\"example:x/api@1.0.0#get\" = \"anyone\"", "invalid type"),
        ] {
            let err = Manifest::parse(&format!("{base}{bad}"))
                .unwrap_err()
                .to_string();
            assert!(err.contains(why), "{bad}: {err}");
        }
    }

    #[test]
    fn pack_refuses_access_to_unknown_functions() {
        let out = tempfile::tempdir().unwrap();
        let known = format!(
            "{MANIFEST_TEXT}\n[access]\n\"*\" = [\"authenticated\"]\n\
             \"test:hello/greet@0.1.0#echo\" = [\"anyone\"]\n"
        );
        pack(source(&known, "service").path(), out.path()).unwrap();
        let unknown =
            format!("{MANIFEST_TEXT}\n[access]\n\"test:hello/greet@0.1.0#nope\" = [\"anyone\"]\n");
        let err = pack(source(&unknown, "service").path(), out.path()).unwrap_err();
        assert!(
            err.to_string().contains(
                "[access] names `test:hello/greet@0.1.0#nope`, which the component does not export"
            ),
            "{err}"
        );
    }

    #[test]
    fn rejects_bad_manifests() {
        let base = "[service]\nid=\"a\"\nname=\"x\"\nversion=\"1\"\n";
        for bad in [
            "[service]\nid=\"a b\"\nname=\"x\"\nversion=\"1\"".to_string(),
            format!("{base}component=\"../x.wasm\""),
            format!("{base}bogus=1"),
            format!("{base}[interfaces]\nexports=[\"not-an-interface\"]"),
            format!("{base}[interfaces]\nimports=[\"noxerve:platform/log@0.1.0\"]"),
            format!("{base}[state.Rooms]\nkind=\"map\""),
            format!("{base}[state.rooms]\nkind=\"spreadsheet\""),
            format!("{base}[state.rooms]\nkind=\"map\"\nreplicas=2"),
            format!("{base}[state]\nfiles={{kind=\"blob\",replicas=0}}"),
            format!("{base}[state]\nfiles={{kind=\"blob\",key=\"x\"}}"),
            format!("{base}[storage]\ndata={{size-mb=0}}"),
            format!("{base}[storage]\nhome={{size-mb=1}}"),
            format!("{base}[capabilities]\nstorage=true"),
            format!("{base}[holds.Leader]\n"),
            format!("{base}[holds.leader]\nvoters=4"),
            format!("{base}[holds.leader]\nvoters=0"),
            format!("{base}[holds.leader]\nlend=true"),
            format!("{base}[holds.leader]\nscope=\"machine\"\nassign=\"runtime\"\nlend=true"),
            format!("{base}[holds.leader]\nscope=\"cluster\""),
            format!("{base}[holds.leader]\nfaults=\"byzantine\""),
            format!("{base}[holds.leader]\nper-key=true"),
            format!("{base}[holds.leader]\nfences=[\"jobs\"]"),
            format!("{base}[holds.rooms]\n[state.rooms]\nkind=\"map\""),
        ] {
            assert!(Manifest::parse(&bad).is_err(), "accepted:\n{bad}");
        }
    }

    #[test]
    fn holds_parse() {
        let base = "[service]\nid=\"a\"\nname=\"x\"\nversion=\"1\"\n";
        let m = Manifest::parse(&format!(
            "{base}[holds.leader]\n[holds.turn]\nscope = \"machine\"\nvoters = 3\nlend = true\n\
             [holds.scheduler]\nassign = \"runtime\"\nfaults = \"crash\"\n"
        ))
        .unwrap();
        assert_eq!(m.holds["leader"], Hold::default());
        assert_eq!(m.holds["leader"].scope, HoldScope::Group);
        assert_eq!(m.holds["turn"].scope, HoldScope::Machine);
        assert_eq!(m.holds["turn"].voters, Some(3));
        assert!(m.holds["turn"].lend);
        assert_eq!(m.holds["scheduler"].assign, Assign::Runtime);
        assert_eq!(m.holds["scheduler"].faults, Faults::Crash);
    }

    /// A service exports `holds` exactly when it declares an assigned
    /// hold, and imports `hold` as any other user import.
    #[test]
    fn assigned_holds_need_the_holds_export() {
        let out = tempfile::tempdir().unwrap();
        let assigned = format!("{MANIFEST_TEXT}\n[holds.scheduler]\nassign = \"runtime\"\n");
        let contended = format!("{MANIFEST_TEXT}\n[holds.scheduler]\n");
        pack(source(&assigned, "holding-service").path(), out.path()).unwrap();
        pack(source(&contended, "service").path(), out.path()).unwrap();
        let err = pack(source(&assigned, "service").path(), out.path()).unwrap_err();
        assert!(
            err.to_string()
                .contains("does not export noxerve:platform/holds, which the runtime library calls for the assigned holds scheduler"),
            "{err}"
        );
        let err = pack(source(&contended, "holding-service").path(), out.path()).unwrap_err();
        assert!(
            err.to_string().contains("declares no hold with assign"),
            "{err}"
        );
    }

    #[test]
    fn accepts_blob_state_with_replicas() {
        let base = "[service]\nid=\"a\"\nname=\"x\"\nversion=\"1\"\n";
        let m = Manifest::parse(&format!(
            "{base}[state]\nfiles = {{ kind = \"blob\", replicas = 3 }}\nmedia = {{ kind = \"blob\" }}"
        ))
        .unwrap();
        assert_eq!(m.state["files"].kind, StateKind::Blob);
        assert_eq!(m.state["files"].replicas, Some(3));
        assert_eq!(m.state["media"].replicas, None);
    }

    #[test]
    fn reads_component_interfaces() {
        let i = ComponentInterfaces::of_component(&component("service")).unwrap();
        assert!(i.exports.contains(&"test:hello/greet@0.1.0".to_string()));
        assert!(
            i.exports
                .contains(&"noxerve:platform/lifecycle@0.1.0".to_string())
        );
        assert!(
            i.imports
                .contains(&"noxerve:platform/group@0.1.0".to_string())
        );
    }

    #[test]
    fn pack_refuses_what_the_manifest_does_not_declare() {
        let out = tempfile::tempdir().unwrap();
        let no_exports = MANIFEST_TEXT.replace("exports = [\"test:hello/greet@0.1.0\"]", "");
        let no_exports = &no_exports[..no_exports.find("[laws]").unwrap()];
        let err = pack(source(no_exports, "service").path(), out.path()).unwrap_err();
        assert!(err.to_string().contains("does not declare"), "{err}");

        let err = pack(
            source(MANIFEST_TEXT, "service-using-other").path(),
            out.path(),
        )
        .unwrap_err();
        assert!(err.to_string().contains("test:hello/other@0.1.0"), "{err}");

        let with_import = MANIFEST_TEXT.replace(
            "[interfaces]",
            "[interfaces]\nimports = [\"test:hello/other@0.1.0\"]",
        );
        pack(
            source(&with_import, "service-using-other").path(),
            out.path(),
        )
        .unwrap();

        let err = pack(source(MANIFEST_TEXT, "bare").path(), out.path()).unwrap_err();
        assert!(err.to_string().contains("service-worker"), "{err}");
    }

    #[test]
    fn only_kernel_mode_imports_kernel_interfaces() {
        let out = tempfile::tempdir().unwrap();
        let i = ComponentInterfaces::of_component(&component("kernel-service")).unwrap();
        for k in component::KERNEL_IMPORTS {
            assert!(
                i.imports.contains(&format!("noxerve:platform/{k}@0.1.0")),
                "{k} in {:?}",
                i.imports
            );
        }

        // In user mode, the default, packing refuses it and names each
        // kernel interface.
        let err = pack(source(MANIFEST_TEXT, "kernel-service").path(), out.path()).unwrap_err();
        for k in component::KERNEL_IMPORTS {
            assert!(
                err.to_string().contains(&format!(
                    "imports `noxerve:platform/{k}@0.1.0`, a kernel interface, without kernel mode"
                )),
                "{err}"
            );
        }

        // Declared, it packs, and reads back in kernel mode.
        let kernel = MANIFEST_TEXT.replace(
            "world = \"test:hello/service@0.1.0\"",
            "world = \"test:hello/kernel-service@0.1.0\"\nmode = \"kernel\"",
        );
        let pkg = pack(source(&kernel, "kernel-service").path(), out.path()).unwrap();
        let info = inspect(&pkg).unwrap();
        assert_eq!(info.manifest.service.mode, Mode::Kernel);
        assert_eq!(info.description.mode, Some(Mode::Kernel));

        // A user-mode component may still run in a kernel-mode package.
        pack(source(&kernel, "service").path(), out.path()).unwrap();

        // A package whose manifest was changed after packing is refused
        // when read, so a host never installs it.
        let tampered = out.path().join("tampered.nox");
        write_package(
            &tampered,
            &[
                (MANIFEST, MANIFEST_TEXT.as_bytes().to_vec()),
                ("service.wasm", component("kernel-service")),
            ],
        );
        let err = inspect(&tampered).unwrap_err();
        assert!(err.to_string().contains("a kernel interface"), "{err}");
        let dest = tempfile::tempdir().unwrap();
        assert!(unpack(&tampered, dest.path()).is_err());
    }

    #[test]
    fn modes_parse() {
        let base = "[service]\nid=\"a\"\nname=\"x\"\nversion=\"1\"\n";
        assert_eq!(Manifest::parse(base).unwrap().service.mode, Mode::User);
        for (text, mode) in [("user", Mode::User), ("kernel", Mode::Kernel)] {
            let m = Manifest::parse(&format!("{base}mode = \"{text}\"\n")).unwrap();
            assert_eq!(m.service.mode, mode);
            assert_eq!(mode.as_str(), text);
        }
        assert!(Manifest::parse(&format!("{base}mode = \"root\"\n")).is_err());
        // Kernel mode is a mode, not a capability.
        assert!(Manifest::parse(&format!("{base}[capabilities]\nadmin = true\n")).is_err());
    }

    /// The kernel interfaces are exactly what the kernel world imports
    /// beyond the user world, and the user imports what the user world
    /// imports.
    #[test]
    fn kernel_interfaces_match_the_wit() {
        let mut resolve = wit_parser::Resolve::default();
        let (pkg, _) = resolve
            .push_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../wit"))
            .unwrap();
        let imports = |world: &str| -> std::collections::BTreeSet<String> {
            let w = resolve.select_world(&[pkg], Some(world)).unwrap();
            resolve.worlds[w]
                .imports
                .values()
                .filter_map(|item| match item {
                    wit_parser::WorldItem::Interface { id, .. } => resolve.id_of(*id),
                    _ => None,
                })
                .map(|n| component::platform_interface(&n).unwrap().to_string())
                .collect()
        };
        let user = imports("service-worker");
        let kernel = imports("kernel-worker");
        let expected_user: std::collections::BTreeSet<String> = component::USER_IMPORTS
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(user, expected_user);
        let only_kernel: std::collections::BTreeSet<String> =
            kernel.difference(&user).cloned().collect();
        let expected_kernel: std::collections::BTreeSet<String> = component::KERNEL_IMPORTS
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(only_kernel, expected_kernel);
        assert!(component::is_kernel_interface(
            "noxerve:platform/dynamic@0.1.0"
        ));
        assert!(!component::is_kernel_interface(
            "noxerve:platform/peer@0.1.0"
        ));
        assert!(!component::is_kernel_interface("example:x/dynamic@0.1.0"));
    }

    #[test]
    fn describes_a_component() {
        use describe::{Ty, TypeKind};
        let manifest = Manifest::parse(
            "[service]\nid = \"org.example.rich\"\nname = \"Rich\"\nversion = \"2.0.0\"\n\
             [interfaces]\nexports = [\"test:hello/rich@0.1.0\"]\n[laws]\n\
             \"test:hello/rich@0.1.0#whoami\" = \"read-only\"\n\
             \"test:hello/rich@0.1.0#take\" = { law = \"once\", effect-key = \"data\" }\n",
        )
        .unwrap();
        let d = Description::of_component(&component("rich-service"), &manifest, "abc").unwrap();
        assert_eq!(
            (d.service.as_str(), d.version.as_str(), d.digest.as_str()),
            ("org.example.rich", "2.0.0", "abc")
        );
        assert_eq!(d.mode, Some(Mode::User));
        assert_eq!(d.interfaces.len(), 1, "the platform is left out");
        let rich = &d.interfaces[0];
        assert_eq!(rich.name, "test:hello/rich@0.1.0");
        assert_eq!(rich.short_name(), "rich");
        // Doc comments travel only in components that embed them.
        assert!(rich.wit.contains("interface rich {"), "{}", rich.wit);
        assert!(rich.wit.contains("record info {"), "{}", rich.wit);

        let (_, whoami) = d.function("rich.whoami").unwrap();
        assert_eq!(whoami.law, Some(Law::ReadOnly));
        assert_eq!(whoami.params, Some(vec![]));
        let info = "test:hello/rich@0.1.0#info";
        assert_eq!(whoami.result, Some(Ty::Named(info.into())));
        assert_eq!(
            d.types[info].kind,
            TypeKind::Record(vec![
                ("worker".into(), Ty::U64),
                ("peers".into(), Ty::List(Box::new(Ty::U64))),
                ("note".into(), Ty::Option(Box::new(Ty::String))),
            ])
        );

        // By the interface's full name too.
        let (_, paint) = d.function("test:hello/rich@0.1.0.paint").unwrap();
        assert_eq!(paint.law, None);
        let params = paint.params.as_ref().unwrap();
        assert_eq!(
            params.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(),
            ["c", "p", "s"]
        );
        assert_eq!(
            d.types["test:hello/rich@0.1.0#color"].kind,
            TypeKind::Enum(vec!["red".into(), "green".into()])
        );
        assert_eq!(
            d.types["test:hello/rich@0.1.0#perms"].kind,
            TypeKind::Flags(vec!["read".into(), "write".into()])
        );
        assert_eq!(
            d.types["test:hello/rich@0.1.0#shape"].kind,
            TypeKind::Variant(vec![
                ("none".into(), None),
                ("circle".into(), Some(Ty::F64)),
                ("named".into(), Some(Ty::String)),
            ])
        );
        assert_eq!(
            paint.result,
            Some(Ty::Result(
                Some(Box::new(Ty::Tuple(vec![Ty::U8, Ty::S64]))),
                Some(Box::new(Ty::String))
            ))
        );

        // The platform's callable is its own kind; an alias is kept.
        let (_, greeter) = d.function("rich.greeter").unwrap();
        assert_eq!(greeter.result, Some(Ty::Callable));
        assert_eq!(
            greeter.params.as_ref().unwrap()[0].ty,
            Ty::Named("test:hello/rich@0.1.0#id".into())
        );
        assert_eq!(
            d.types["test:hello/rich@0.1.0#id"].kind,
            TypeKind::Alias(Ty::U32)
        );
        let (_, take) = d.function("rich.take").unwrap();
        assert_eq!(take.law, Some(Law::Once));
        assert_eq!(take.effect_key.as_deref(), Some("data"));
        assert_eq!(take.params.as_ref().unwrap()[0].ty, Ty::Callable);
        assert_eq!(
            take.result,
            Some(Ty::Result(None, Some(Box::new(Ty::String))))
        );

        // Resources: the type, and its functions by their Component Model
        // names.
        let session = "test:hello/rich@0.1.0#session";
        assert_eq!(d.types[session].kind, TypeKind::Resource);
        let (_, ctor) = d.function("rich.[constructor]session").unwrap();
        assert_eq!(ctor.result, Some(Ty::Own(session.into())));
        let (_, greet) = d.function("rich.[method]session.greet").unwrap();
        assert_eq!(
            greet.params.as_ref().unwrap()[0].ty,
            Ty::Borrow(session.into())
        );
        let (_, merge) = d.function("rich.[static]session.merge").unwrap();
        assert_eq!(
            merge
                .params
                .as_ref()
                .unwrap()
                .iter()
                .map(|p| p.ty.clone())
                .collect::<Vec<_>>(),
            [Ty::Borrow(session.into()), Ty::Own(session.into())]
        );
        let (_, open) = d.function("rich.open").unwrap();
        assert_eq!(
            open.result,
            Some(Ty::Result(
                Some(Box::new(Ty::Own(session.into()))),
                Some(Box::new(Ty::String))
            ))
        );
        assert!(d.function("rich.nope").is_none());
        assert!(d.function("other.whoami").is_none());

        // The value form reads back as the same description.
        let value = d.to_value();
        assert_eq!(Description::from_value(&value).unwrap(), d);
        // And survives the NoxDataType encoding.
        let payload = noxerve_datatype::Payload::<()>::encode(&value, vec![]).unwrap();
        assert_eq!(payload.decode().unwrap(), value);
    }

    #[test]
    fn describes_a_program_s_functions() {
        let d = Description::of_functions(
            "org.example.program",
            "d1",
            &[
                ("manage.status".into(), Law::ReadOnly),
                ("manage.rollback".into(), Law::Once),
                ("ping".into(), Law::Idempotent),
            ],
        );
        assert_eq!(d.mode, None);
        let (_, status) = d.function("manage.status").unwrap();
        assert_eq!((status.law, &status.params), (Some(Law::ReadOnly), &None));
        assert_eq!(Description::from_value(&d.to_value()).unwrap(), d);
        assert!(Description::from_value(&noxerve_datatype::Value::Null).is_err());
    }

    /// Writes a package without checking it, as a tampered one would be.
    fn write_package(path: &Path, files: &[(&str, Vec<u8>)]) {
        let encoder = zstd::Encoder::new(std::fs::File::create(path).unwrap(), 3).unwrap();
        let mut tar = tar::Builder::new(encoder);
        for (name, data) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            tar.append_data(&mut header, name, data.as_slice()).unwrap();
        }
        tar.into_inner().unwrap().finish().unwrap();
    }

    #[test]
    fn pack_inspect_unpack_roundtrip() {
        let src = source(MANIFEST_TEXT, "service");
        let out = tempfile::tempdir().unwrap();
        let pkg = pack(src.path(), out.path()).unwrap();
        let info = inspect(&pkg).unwrap();
        assert_eq!(
            info.files,
            vec!["assets/img/logo.txt", "manifest.toml", "service.wasm"]
        );
        assert!(
            info.interfaces
                .exports
                .contains(&"test:hello/greet@0.1.0".to_string())
        );

        let dest = tempfile::tempdir().unwrap();
        unpack(&pkg, dest.path()).unwrap();
        assert_eq!(
            std::fs::read(dest.path().join("assets/img/logo.txt")).unwrap(),
            b"logo"
        );
    }

    #[test]
    fn unpacking_writes_files_and_folders_only() {
        fn tar_with(kind: tar::EntryType, path: &str, link: &str) -> Vec<u8> {
            let mut builder = tar::Builder::new(Vec::new());
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(kind);
            header.set_size(0);
            header.set_mode(if kind.is_dir() { 0o755 } else { 0o644 });
            if !link.is_empty() {
                header.set_link_name(link).unwrap();
            }
            // By hand, since the builder refuses to write `..`.
            header.as_old_mut().name[..path.len()].copy_from_slice(path.as_bytes());
            header.set_cksum();
            builder.append(&header, std::io::empty()).unwrap();
            builder.into_inner().unwrap()
        }
        let base = tempfile::tempdir().unwrap();
        let dest = base.path().join("dest");
        for (kind, path, link) in [
            (tar::EntryType::Symlink, "up", ".."),
            (tar::EntryType::Symlink, "inside", "manifest.toml"),
            (tar::EntryType::Link, "hard", "manifest.toml"),
            (tar::EntryType::Fifo, "fifo", ""),
            (tar::EntryType::Char, "tty", ""),
        ] {
            let err = unpack_tar(&tar_with(kind, path, link)[..], &dest).unwrap_err();
            assert!(matches!(err, Error::UnsafePath(_)), "{kind:?}: {err}");
            assert!(std::fs::symlink_metadata(dest.join(path)).is_err());
        }
        unpack_tar(
            &tar_with(tar::EntryType::Directory, "assets", "")[..],
            &dest,
        )
        .unwrap();
        unpack_tar(
            &tar_with(tar::EntryType::Regular, "assets/a", "")[..],
            &dest,
        )
        .unwrap();
        assert!(dest.join("assets/a").is_file());
        let err = unpack_tar(&tar_with(tar::EntryType::Regular, "../a", "")[..], &dest);
        assert!(err.is_err() && !base.path().join("a").exists());
    }

    #[test]
    fn packing_is_reproducible() {
        let src = source(MANIFEST_TEXT, "service");
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let da = inspect(&pack(src.path(), a.path()).unwrap())
            .unwrap()
            .digest;
        let db = inspect(&pack(src.path(), b.path()).unwrap())
            .unwrap()
            .digest;
        assert_eq!(da, db);
    }

    #[test]
    fn the_digest_is_the_tar_streams_whatever_the_compression() {
        let src = source(MANIFEST_TEXT, "service");
        let out = tempfile::tempdir().unwrap();
        let pkg = pack(src.path(), out.path()).unwrap();
        let mut tar = Vec::new();
        zstd::Decoder::new(std::fs::File::open(&pkg).unwrap())
            .unwrap()
            .read_to_end(&mut tar)
            .unwrap();
        let digest = inspect(&pkg).unwrap().digest;
        assert_eq!(digest, blake3::hash(&tar).to_hex().as_str());

        let other = out.path().join("level-1.nox");
        std::fs::write(&other, zstd::encode_all(tar.as_slice(), 1).unwrap()).unwrap();
        assert_ne!(std::fs::read(&other).unwrap(), std::fs::read(&pkg).unwrap());
        assert_eq!(inspect(&other).unwrap().digest, digest);
    }

    #[test]
    fn signing_writes_a_signature_next_to_the_package() {
        let src = source(MANIFEST_TEXT, "service");
        let out = tempfile::tempdir().unwrap();
        let pkg = pack(src.path(), out.path()).unwrap();
        assert_eq!(read_signature(&pkg).unwrap(), None);
        let key = signing::SigningKey::from_seed(&[4; 32]);
        let (path, signature) = sign(&pkg, &key).unwrap();
        assert_eq!(path, out.path().join("org.noxerve.hello-0.1.0.nox.sig"));
        let bytes = read_signature(&pkg).unwrap().unwrap();
        assert_eq!(bytes, signature.to_bytes());
        let digest = signing::from_hex(&inspect(&pkg).unwrap().digest).unwrap();
        assert_eq!(
            signing::Signature::check(&bytes, &digest),
            Ok(key.public_key())
        );
    }

    #[test]
    fn a_crlf_manifest_packs_as_its_lf_form() {
        let lf = source(MANIFEST_TEXT, "service");
        let crlf = source(&MANIFEST_TEXT.replace('\n', "\r\n"), "service");
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let ia = inspect(&pack(lf.path(), a.path()).unwrap()).unwrap();
        let ib = inspect(&pack(crlf.path(), b.path()).unwrap()).unwrap();
        assert_eq!(ia.digest, ib.digest);
        assert_eq!(ia.manifest, ib.manifest);
    }
}
