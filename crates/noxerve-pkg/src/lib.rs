//! NoXerve service packages.
//!
//! A package is a zstd-compressed tar archive named
//! `<id>-<version>.nox.tar.zst` with this layout:
//!
//! ```text
//! manifest.toml    what the service is, what it may do, how it scales
//! service.wasm     the WebAssembly component (path set by the manifest)
//! assets/...       optional files, read-only to the service
//! ```
//!
//! Archives are reproducible: entries are sorted and timestamps, owners and
//! permissions are normalized, so the same inputs give the same bytes and the
//! same [`Inspection::digest`].

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use std::io::Read;
use std::path::{Path, PathBuf};

/// The file name of the manifest inside a package.
pub const MANIFEST: &str = "manifest.toml";
/// The extension every package file ends with.
pub const EXTENSION: &str = ".nox.tar.zst";
/// The WIT world services are built against.
pub const DEFAULT_WORLD: &str = "noxerve:agent/service-worker@0.1.0";

/// `manifest.toml`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Manifest {
    /// Identity of the service.
    pub service: Service,
    /// What the service is allowed to do. Everything is denied by default.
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
    /// The WIT world the component implements.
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

/// `[capabilities]`. Least privilege: declared up front, granted
/// by the runtime, denied when absent.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Capabilities {
    /// Other services this one may open activity sessions to.
    #[serde(default)]
    pub services: Vec<String>,
    /// Outbound network destinations outside NoXerve (`host:port`).
    #[serde(default)]
    pub network: Vec<String>,
    /// Per-worker private storage directory.
    #[serde(default)]
    pub storage: bool,
    /// Privileged: spawn host processes (needed by a NoxCommand-style shell
    /// service). Requires operator approval at install time.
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
}

/// Packs `source_dir` (which must contain `manifest.toml` and the component)
/// into `out_dir`, returning the path of the new package.
pub fn pack(source_dir: &Path, out_dir: &Path) -> Result<PathBuf, Error> {
    let manifest_text = std::fs::read_to_string(source_dir.join(MANIFEST))
        .map_err(|e| Error::Manifest(format!("reading {MANIFEST}: {e}")))?;
    let manifest = Manifest::parse(&manifest_text)?;
    if !source_dir.join(&manifest.service.component).is_file() {
        return Err(Error::MissingComponent(manifest.service.component.clone()));
    }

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
    let mut manifest_text = None;
    for entry in archive.entries()? {
        let mut entry = entry?;
        let path = entry.path()?.to_string_lossy().into_owned();
        safe_relative(&path)?;
        if path == MANIFEST {
            let mut text = String::new();
            entry.read_to_string(&mut text)?;
            manifest_text = Some(text);
        }
        files.push(path);
    }
    files.sort();
    let manifest = Manifest::parse(
        &manifest_text.ok_or_else(|| Error::Manifest(format!("{MANIFEST} missing")))?,
    )?;
    if !files.contains(&manifest.service.component) {
        return Err(Error::MissingComponent(manifest.service.component));
    }
    Ok(Inspection {
        manifest,
        files,
        digest,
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

[capabilities]
services = ["org.noxerve.log"]

[workers]
min = 2
replicas = 3
"#;

    fn source() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(MANIFEST), MANIFEST_TEXT).unwrap();
        std::fs::write(dir.path().join("service.wasm"), b"\0asm fake component").unwrap();
        std::fs::create_dir_all(dir.path().join("assets/img")).unwrap();
        std::fs::write(dir.path().join("assets/img/logo.txt"), b"logo").unwrap();
        dir
    }

    #[test]
    fn defaults_apply() {
        let m = Manifest::parse(MANIFEST_TEXT).unwrap();
        assert_eq!(m.service.world, DEFAULT_WORLD);
        assert_eq!(m.service.component, "service.wasm");
        assert_eq!(m.limits.memory_mb, 64);
        assert!(!m.capabilities.process);
        assert_eq!(m.file_name(), "org.noxerve.hello-0.1.0.nox.tar.zst");
    }

    #[test]
    fn rejects_bad_manifests() {
        assert!(Manifest::parse("[service]\nid=\"a b\"\nname=\"x\"\nversion=\"1\"").is_err());
        assert!(
            Manifest::parse(
                "[service]\nid=\"a\"\nname=\"x\"\nversion=\"1\"\ncomponent=\"../x.wasm\""
            )
            .is_err()
        );
        assert!(
            Manifest::parse("[service]\nid=\"a\"\nname=\"x\"\nversion=\"1\"\nbogus=1").is_err()
        );
    }

    #[test]
    fn pack_inspect_unpack_roundtrip() {
        let src = source();
        let out = tempfile::tempdir().unwrap();
        let pkg = pack(src.path(), out.path()).unwrap();
        let info = inspect(&pkg).unwrap();
        assert_eq!(
            info.files,
            vec!["assets/img/logo.txt", "manifest.toml", "service.wasm"]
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
        let src = source();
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
