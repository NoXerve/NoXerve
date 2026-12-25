//! The package store, `state/store/`, and NoXerve's releases,
//! `state/platform/`: every package once, by digest, and a pointer to the
//! release of NoXerve a node loads.
//!
//! A package, NoXerve's own included, is kept once, immutable, under the
//! hash of its tar stream. NoXerve's releases are numbered generations,
//! each a file that names one digest; `current` and `previous` are files
//! that name a generation, replaced by an atomic rename. They are files,
//! not symbolic links, because the store refuses links and Windows makes
//! them only with a privilege. A node boots from `current`, and from
//! `previous` if that fails, without asking anyone.

use std::path::{Path, PathBuf};

use crate::{Error, hex_digest, join};

/// The hash that names packages in the store, and the folder its digests
/// are under, so that the scheme can change later.
pub const HASH: &str = "blake3";

/// The package store: `state/store/`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Store {
    root: PathBuf,
}

impl Store {
    pub(crate) fn new(root: PathBuf) -> Self {
        Self { root }
    }

    /// `state/store/`.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// `blake3/<digest>/`: everything of the package with `digest`, a
    /// BLAKE3 digest in 64 lowercase hexadecimal digits.
    pub fn package_dir(&self, digest: &str) -> Result<PathBuf, Error> {
        Ok(join(&self.root, &[HASH, hex_digest(digest)?]))
    }

    /// `blake3/<digest>/package`: the package, byte for byte.
    pub fn package(&self, digest: &str) -> Result<PathBuf, Error> {
        Ok(self.package_dir(digest)?.join("package"))
    }

    /// `blake3/<digest>/package.sig`: its signature.
    pub fn signature(&self, digest: &str) -> Result<PathBuf, Error> {
        Ok(self.package_dir(digest)?.join("package.sig"))
    }

    /// `blake3/<digest>/files/`: its contents, unpacked and read-only: the
    /// manifest, the component and its assets.
    pub fn files(&self, digest: &str) -> Result<PathBuf, Error> {
        Ok(self.package_dir(digest)?.join("files"))
    }

    /// `blake3/<digest>/files/assets/`: what a worker of the package sees
    /// as `/assets`.
    pub fn assets(&self, digest: &str) -> Result<PathBuf, Error> {
        Ok(self.files(digest)?.join("assets"))
    }

    /// `revocations/`: the revocation lists the store accepted.
    pub fn revocations(&self) -> PathBuf {
        self.root.join("revocations")
    }

    /// `revocations/<epoch>`: the revocation list of `epoch`.
    pub fn revocation_list(&self, epoch: u64) -> PathBuf {
        self.revocations().join(epoch.to_string())
    }

    /// `roots/`: one file per reason to keep a digest (the current and
    /// previous releases of NoXerve, the packages of the current and
    /// previous deployment, packages installed and not yet applied).
    /// Whatever no root names may be removed.
    pub fn roots(&self) -> PathBuf {
        self.root.join("roots")
    }
}

/// NoXerve's releases on a node: `state/platform/`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Generations {
    root: PathBuf,
}

impl Generations {
    pub(crate) fn new(root: PathBuf) -> Self {
        Self { root }
    }

    /// `state/platform/`.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// `generations/<n>`: a file that names the digest of one release of
    /// NoXerve in the store.
    pub fn generation(&self, n: u64) -> PathBuf {
        join(&self.root, &["generations", n.to_string().as_str()])
    }

    /// `current`: a file that names the generation to load.
    pub fn current(&self) -> PathBuf {
        self.root.join("current")
    }

    /// `previous`: a file that names the generation to load if `current`
    /// fails to start.
    pub fn previous(&self) -> PathBuf {
        self.root.join("previous")
    }
}
