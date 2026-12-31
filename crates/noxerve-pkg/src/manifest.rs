//! The manifest, `manifest.toml`: what the service is, what it needs and
//! may do, how it scales, and the checks all of it passes.

use std::collections::BTreeMap;

use noxerve_version::ApiLevel;
use serde::{Deserialize, Serialize};

use super::access::Who;
use super::archive::safe_relative;
use super::combiner::Combiner;
use super::law::{FunctionLaw, Law};
use super::state::{Assign, Hold, HoldScope, State, StateKind, Storage};
use super::{Error, component};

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
    /// The combiners the service declares, by name, with their laws
    /// (`[combiners.<name>]`), which packing checks on the component.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub combiners: BTreeMap<String, Combiner>,
    /// The law checks packing leaves out, each with its written reason
    /// (`[unchecked]`), keyed as `[laws]` is, or `combiners.<name>`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub unchecked: BTreeMap<String, String>,
}

/// The `[access]` key that applies to every function without an entry of
/// its own.
pub const ACCESS_DEFAULT: &str = "*";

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
    /// The oldest API level the service runs at: the packer refuses a
    /// component that imports the platform above it, and a node whose
    /// level is below it refuses to load it. Default 1, the level of
    /// `noxerve:platform@0.1.0`.
    #[serde(default = "first_level")]
    pub min_level: ApiLevel,
    /// The API level whose behaviour the service was built and tested for;
    /// at least `min-level`. Default `min-level`: [`Manifest::parse`] sets
    /// it, since serde's default cannot read another field.
    #[serde(default = "first_level")]
    pub target_level: ApiLevel,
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

/// The most replicas that `[workers] replicas` may declare: a message about
/// a key keeps room to name that many, so that a later version of a package
/// may declare more than an earlier one without an entry that has become too
/// large.
pub const MAX_REPLICAS: u32 = 64;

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

fn first_level() -> ApiLevel {
    ApiLevel::FIRST
}

fn sixty_four() -> u32 {
    64
}

impl Manifest {
    /// Parses and validates a manifest.
    pub fn parse(text: &str) -> Result<Self, Error> {
        let parse_error = |e: toml::de::Error| Error::Manifest(e.to_string());
        let mut m: Manifest = toml::from_str(text).map_err(parse_error)?;
        let table: toml::Table = toml::from_str(text).map_err(parse_error)?;
        let target_given = table
            .get("service")
            .and_then(|s| s.get("target-level"))
            .is_some();
        if !target_given {
            m.service.target_level = m.service.min_level;
        }
        m.validate()?;
        Ok(m)
    }

    /// Checks fields that serde cannot.
    pub fn validate(&self) -> Result<(), Error> {
        let s = &self.service;
        // The id names the service's folders on every node, so it follows
        // the node's rule for names in paths.
        if let Err(e) = noxerve_layout::check_name("service id", &s.id) {
            return Err(Error::Manifest(format!("invalid service id: {e}")));
        }
        if s.version.is_empty() {
            return Err(Error::Manifest("version must not be empty".into()));
        }
        if s.target_level < s.min_level {
            return Err(Error::Manifest(format!(
                "target-level {} is below min-level {}",
                s.target_level, s.min_level
            )));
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
        if !(1..=MAX_REPLICAS).contains(&self.workers.replicas) {
            return Err(Error::Manifest(format!(
                "workers.replicas must be from 1 to {MAX_REPLICAS}"
            )));
        }
        for (key, law) in &self.laws {
            self.check_law(key, law)?;
        }
        for key in self.access.keys() {
            if key != ACCESS_DEFAULT {
                self.check_function_key("access", key)?;
            }
        }
        for (name, c) in &self.combiners {
            self.check_function_key(&format!("combiners.{name}"), &c.combine)?;
        }
        for key in self.unchecked.keys() {
            if !key.starts_with("combiners.") {
                self.check_function_key("unchecked", key)?;
            }
        }
        super::combiner::check_manifest(self).map_err(Error::Manifest)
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

    /// Checks one `[laws]` entry against the manifest alone; [`pack`](crate::pack) also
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

    /// The canonical package file name, `<id>-<version>.nox`, as
    /// [`Manifest::file_name_with`] builds it.
    pub fn file_name(&self) -> Result<String, Error> {
        self.file_name_with(EXTENSION)
    }

    /// The name of a file made from this manifest, `<id>-<version>`
    /// followed by `extension` (such as `.nox` for the package, or `.svg`
    /// for its graph). Every file name NoXerve builds from a manifest is
    /// built here, and is refused unless the id and the version each keep
    /// it one plain file name, of letters, digits, `.`, `_`, `+` and `-`,
    /// not starting with `.`. The version is not checked as a semantic
    /// version, and a hostile one could otherwise name a file outside the
    /// folder it is written to.
    pub fn file_name_with(&self, extension: &str) -> Result<String, Error> {
        let s = &self.service;
        plain_part("service id", &s.id)?;
        plain_part("version", &s.version)?;
        Ok(format!("{}-{}{extension}", s.id, s.version))
    }
}

/// Refuses `text`, the `what` of a manifest, as a part of a file name
/// unless it keeps the name one plain path segment that means the same
/// file on every system. It must not be empty, and must hold only ASCII
/// letters, digits, `.`, `_`, `+` and `-`, so it has no separator of
/// either kind, no NUL, no space and no colon (a drive or a stream on
/// Windows). It must not start with `.`, so it is never `.` or `..`. The
/// name ends with its extension, so never with the `.` or space that
/// Windows drops, and the part before its first `.` either holds the `-`
/// after the id, which no Windows device name has, or is the id's own,
/// which the manifest's rule for ids keeps from being one.
fn plain_part(what: &str, text: &str) -> Result<(), Error> {
    let plain = !text.is_empty()
        && !text.starts_with('.')
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._+-".contains(c));
    if plain {
        Ok(())
    } else {
        Err(Error::Manifest(format!(
            "the {what} `{}` is not a plain file name, and it names the files made from \
             the manifest, `<id>-<version>.nox` among them, so it may hold only letters, \
             digits, `.`, `_`, `+` and `-`, and may not start with `.`",
            text.escape_debug()
        )))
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
