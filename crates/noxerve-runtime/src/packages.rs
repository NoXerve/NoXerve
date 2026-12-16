//! A package store: installed `.nox` packages, addressed by the BLAKE3
//! digest of the package file, for a host that installs packages (such as
//! a service manager's daemon).
//!
//! Under the host's data directory:
//!
//! ```text
//! packages/<digest>/package.nox   the package, byte for byte
//! packages/<digest>/files/        its contents: manifest.toml, the component, assets/
//! ```
//!
//! A package is verified as `cargo noxerve inspect` verifies it (its manifest,
//! and its component against the manifest) before it is stored. A package
//! directory appears in one rename, so a reader never sees half of one, and
//! installing the same package again changes nothing.

use std::path::{Path, PathBuf};

use noxerve_pkg::Manifest;

/// What can go wrong in the package store.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// Reading or writing the store failed.
    #[error("{0}")]
    Io(#[from] std::io::Error),
    /// The package is not valid.
    #[error("{0}")]
    Package(#[from] noxerve_pkg::Error),
    /// No installed package matches.
    #[error("no installed package matches `{0}`; `PackageStore::install` installs one")]
    NotFound(String),
    /// Several installed packages match.
    #[error("`{selector}` matches several installed packages; name one by digest:\n  {}", .matches.join("\n  "))]
    Ambiguous {
        /// What was asked for.
        selector: String,
        /// The candidates, as `digest  id version`.
        matches: Vec<String>,
    },
}

/// An installed package.
#[derive(Clone, Debug)]
pub struct Installed {
    /// The BLAKE3 digest of the package file, hex.
    pub digest: String,
    /// Its manifest.
    pub manifest: Manifest,
    /// Its directory in the store.
    pub dir: PathBuf,
}

impl Installed {
    /// The package's contents: manifest, component and assets.
    pub fn files(&self) -> PathBuf {
        self.dir.join("files")
    }

    /// The component file.
    pub fn component(&self) -> PathBuf {
        self.files().join(&self.manifest.service.component)
    }

    /// The read-only assets directory, if the package has one.
    pub fn assets(&self) -> Option<PathBuf> {
        Some(self.files().join("assets")).filter(|d| d.is_dir())
    }
}

/// A package store in one data directory.
#[derive(Clone, Debug)]
pub struct PackageStore {
    root: PathBuf,
}

impl PackageStore {
    /// The store under `data_dir`.
    pub fn new(data_dir: &Path) -> Self {
        PackageStore {
            root: data_dir.join("packages"),
        }
    }

    /// Verifies `package` and stores it. Returns the installed package, and
    /// whether it is new (`false`: it was installed already).
    pub fn install(&self, package: &Path) -> Result<(Installed, bool), StoreError> {
        std::fs::create_dir_all(&self.root)?;
        // Work on a private copy, so the verified bytes are the stored ones.
        let staging = tempdir_in(&self.root)?;
        let copy = staging.join("package.nox");
        std::fs::copy(package, &copy)?;
        let result = (|| {
            let digest = noxerve_pkg::inspect(&copy)?.digest;
            if let Ok(installed) = self.get(&digest) {
                return Ok((installed, false));
            }
            noxerve_pkg::unpack(&copy, &staging.join("files"))?;
            let dir = self.root.join(&digest);
            match std::fs::rename(&staging, &dir) {
                Ok(()) => Ok((self.get(&digest)?, true)),
                // Installed meanwhile by someone else.
                Err(_) if dir.join("package.nox").is_file() => Ok((self.get(&digest)?, false)),
                Err(e) => Err(e.into()),
            }
        })();
        if staging.exists() {
            let _ = std::fs::remove_dir_all(&staging);
        }
        result
    }

    /// The installed package with this digest (`blake3:` prefix optional).
    pub fn get(&self, digest: &str) -> Result<Installed, StoreError> {
        let digest = digest.strip_prefix("blake3:").unwrap_or(digest);
        if !is_digest(digest) {
            return Err(StoreError::NotFound(digest.into()));
        }
        let dir = self.root.join(digest);
        if !dir.join("package.nox").is_file() {
            return Err(StoreError::NotFound(digest.into()));
        }
        let text = std::fs::read_to_string(dir.join("files").join(noxerve_pkg::MANIFEST))?;
        Ok(Installed {
            digest: digest.into(),
            manifest: Manifest::parse(&text)?,
            dir,
        })
    }

    /// Every installed package, by digest.
    pub fn list(&self) -> Result<Vec<Installed>, StoreError> {
        let entries = match std::fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e.into()),
        };
        let mut out = Vec::new();
        for entry in entries {
            let name = entry?.file_name().to_string_lossy().into_owned();
            if is_digest(&name)
                && let Ok(installed) = self.get(&name)
            {
                out.push(installed);
            }
        }
        out.sort_by(|a, b| a.digest.cmp(&b.digest));
        Ok(out)
    }

    /// The installed package that `selector` names: a digest (with or
    /// without `blake3:`), a unique digest prefix of at least 8 digits, or
    /// a service id with exactly one version installed.
    pub fn find(&self, selector: &str) -> Result<Installed, StoreError> {
        let hex = selector.strip_prefix("blake3:").unwrap_or(selector);
        let all = self.list()?;
        let matches: Vec<&Installed> =
            if hex.len() >= 8 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                all.iter().filter(|i| i.digest.starts_with(hex)).collect()
            } else {
                Vec::new()
            };
        let matches = if matches.is_empty() {
            all.iter()
                .filter(|i| i.manifest.service.id == selector)
                .collect()
        } else {
            matches
        };
        match matches.as_slice() {
            [] => Err(StoreError::NotFound(selector.into())),
            [one] => Ok((*one).clone()),
            many => Err(StoreError::Ambiguous {
                selector: selector.into(),
                matches: many
                    .iter()
                    .map(|i| {
                        format!(
                            "blake3:{}  {} {}",
                            i.digest, i.manifest.service.id, i.manifest.service.version
                        )
                    })
                    .collect(),
            }),
        }
    }
}

fn is_digest(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// A new, empty directory under `parent`, named so that it never looks
/// like a package.
fn tempdir_in(parent: &Path) -> std::io::Result<PathBuf> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    for attempt in 0u32..100 {
        let dir = parent.join(format!(".install-{}-{nanos}-{attempt}", std::process::id()));
        match std::fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::other("cannot create a staging directory"))
}
