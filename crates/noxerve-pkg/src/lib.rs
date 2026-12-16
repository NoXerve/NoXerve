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
//! permissions are normalized, so the same inputs give the same bytes and the
//! same [`Inspection::digest`].

#![forbid(unsafe_code)]

pub mod component;

pub use component::Interfaces as ComponentInterfaces;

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
    /// world, which includes `noxerve:platform/service-worker`.
    #[serde(default = "default_world")]
    pub world: String,
    /// Path of the component inside the package.
    #[serde(default = "default_component")]
    pub component: String,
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
    /// work with the same key land on the same workers.
    #[serde(default)]
    pub key: Option<String>,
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
    /// Mutual exclusion; needs a reachable majority.
    Lock,
    /// A FIFO queue; needs a reachable majority.
    Queue,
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
    /// Privileged: spawn host processes (needed by a NoxCommand-style shell
    /// service). Requires operator approval at install time.
    #[serde(default)]
    pub process: bool,
    /// Privileged: administer services (install, start and stop services,
    /// describe and call any service). Needed by NoxShell.
    #[serde(default)]
    pub admin: bool,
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
}

impl Default for Workers {
    fn default() -> Self {
        Self {
            min: 1,
            max: None,
            replicas: 3,
        }
    }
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
        Ok(())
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
    /// The parsed manifest.
    pub manifest: Manifest,
    /// Every file in the archive, sorted.
    pub files: Vec<String>,
    /// BLAKE3 digest of the compressed archive, hex.
    pub digest: String,
    /// The component's imported and exported interfaces.
    pub interfaces: ComponentInterfaces,
}

/// Packs `source_dir` (which must contain `manifest.toml` and the component)
/// into `out_dir`, returning the path of the new package. Refuses a
/// component whose interfaces differ from the manifest's declaration.
pub fn pack(source_dir: &Path, out_dir: &Path) -> Result<PathBuf, Error> {
    let manifest_text = std::fs::read_to_string(source_dir.join(MANIFEST))
        .map_err(|e| Error::Manifest(format!("reading {MANIFEST}: {e}")))?;
    let manifest = Manifest::parse(&manifest_text)?;
    let component_path = source_dir.join(&manifest.service.component);
    if !component_path.is_file() {
        return Err(Error::MissingComponent(manifest.service.component.clone()));
    }
    ComponentInterfaces::of_component(&std::fs::read(&component_path)?)?.check(&manifest)?;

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
        let data = std::fs::read(source_dir.join(rel))?;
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
    Ok(out)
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
    let digest = blake3::hash(&bytes).to_hex().to_string();
    let mut archive = tar::Archive::new(zstd::Decoder::new(bytes.as_slice())?);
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
    Ok(Inspection {
        manifest,
        files,
        digest,
        interfaces,
    })
}

/// Unpacks a package into `dest`, refusing paths that escape it.
pub fn unpack(package: &Path, dest: &Path) -> Result<Inspection, Error> {
    let inspection = inspect(package)?;
    let bytes = std::fs::read(package)?;
    let mut archive = tar::Archive::new(zstd::Decoder::new(bytes.as_slice())?);
    std::fs::create_dir_all(dest)?;
    for entry in archive.entries()? {
        let mut entry = entry?;
        if !entry.unpack_in(dest)? {
            return Err(Error::UnsafePath(
                entry.path()?.to_string_lossy().into_owned(),
            ));
        }
    }
    Ok(inspection)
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
        assert!(!m.capabilities.process && !m.capabilities.admin);
        assert_eq!(m.state["greetings"].kind, StateKind::Counter);
        assert_eq!(m.state["rooms"].key.as_deref(), Some("room-id"));
        assert_eq!(m.storage.data, Some(Space { size_mb: 16 }));
        assert_eq!(m.storage.cache, None);
        assert_eq!(m.needs.features, vec!["gpu"]);
        assert_eq!(m.needs.at_least["ram-mb"], 4096);
        assert_eq!(m.file_name(), "org.noxerve.hello-0.1.0.nox");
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
            format!("{base}[storage]\ndata={{size-mb=0}}"),
            format!("{base}[storage]\nhome={{size-mb=1}}"),
            format!("{base}[capabilities]\nstorage=true"),
        ] {
            assert!(Manifest::parse(&bad).is_err(), "accepted:\n{bad}");
        }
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
        let err = pack(source(&no_exports, "service").path(), out.path()).unwrap_err();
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
}
