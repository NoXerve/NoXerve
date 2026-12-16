//! The storage spaces a manifest declares, at their fixed paths.
//!
//! A service never chooses a path on the node (the machine). The host
//! mounts each
//! declared space at a fixed path in the sandbox (see docs/packages.md):
//!
//! | Space | Declared by | Kept |
//! |---|---|---|
//! | [`data()`] `/data` | `[storage] data = { size-mb = .. }` | across restarts and upgrades, on this node |
//! | [`cache()`] `/cache` | `[storage] cache = { size-mb = .. }` | until the node needs the space |
//! | [`assets()`] `/assets` | the package's `assets/` directory | read-only, for this package version |
//!
//! Each function returns the path, or [`Error::Denied`] naming what the
//! manifest or package lacks, so a missing declaration shows up at the first
//! use instead of as a file error.

use std::path::Path;

use crate::Error;

/// `/data`: private to this worker, kept across restarts and upgrades on
/// this node. It does not follow the worker to another node.
pub fn data() -> Result<&'static Path, Error> {
    space(
        "/data",
        "add `data = { size-mb = .. }` to [storage] in manifest.toml",
    )
}

/// `/cache`: private to this worker, may be emptied at any time.
pub fn cache() -> Result<&'static Path, Error> {
    space(
        "/cache",
        "add `cache = { size-mb = .. }` to [storage] in manifest.toml",
    )
}

/// `/assets`: the package's `assets/` directory, read-only.
pub fn assets() -> Result<&'static Path, Error> {
    space("/assets", "add an assets/ directory to the package")
}

fn space(path: &'static str, fix: &str) -> Result<&'static Path, Error> {
    let path = Path::new(path);
    if path.is_dir() {
        Ok(path)
    } else {
        Err(Error::Denied(format!(
            "storage space {} is not mounted: {fix}",
            path.display()
        )))
    }
}
