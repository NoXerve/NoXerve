//! A package store: installed `.nox` packages, addressed by their digest
//! (the BLAKE3 hash of the package's tar stream), for a host that installs
//! packages (such as a service manager's daemon).
//!
//! Under the host's data directory:
//!
//! ```text
//! packages/<digest>/package.nox       the package, byte for byte
//! packages/<digest>/package.nox.sig   its signature, if it has one
//! packages/<digest>/files/            its contents: manifest.toml, the component, assets/
//! packages/revocations/<epoch>.nxv    the revocation lists the store accepted
//! ```
//!
//! A package is verified as `cargo noxerve inspect` verifies it (its manifest,
//! and its component against the manifest) before it is stored. A package
//! directory appears in one rename, so a reader never sees half of one, and
//! installing the same package again changes nothing.
//!
//! # Signatures and revocations
//!
//! The store's [`InstallPolicy`] decides which packages it installs and
//! hands out. With [`InstallPolicy::Signed`], the default for a host that
//! configures a trust set, only a package that a publisher of the trust set
//! signed, and that the newest revocation list revokes neither by digest
//! nor by publisher, is installed, found or listed; anything else is
//! refused. [`InstallPolicy::AllowUnsigned`] is for development.
//!
//! The newest revocation list is the accepted list with the largest epoch.
//! The store keeps it on disk before [`PackageStore::accept_revocations`]
//! returns, so a restart never goes back to an older one. A host that
//! cannot reach a newer list keeps checking against the newest it has:
//! nothing waits for a list, and no list grows old with time.

use std::path::{Path, PathBuf};

use noxerve_pkg::Manifest;
use noxerve_pkg::signing::{
    Accepted, Digest, PackageTrust, PublicKey, Refusal, Revocations, Signature, SignedRevocations,
    from_hex,
};
use noxerve_version::ApiLevel;

use crate::storage::{Files, Storage};

const PACKAGE: &str = "package.nox";
const SIGNATURE: &str = "package.nox.sig";
const REVOCATIONS: &str = "revocations";
const LIST_EXTENSION: &str = "nxv";

/// What can go wrong in the package store.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// Reading or writing the store failed.
    #[error("{0}")]
    Io(#[from] std::io::Error),
    /// The package is not valid.
    #[error("{0}")]
    Package(#[from] noxerve_pkg::Error),
    /// The store's policy refuses the package: it is unsigned, its
    /// signature does not hold, its publisher is not trusted, or it is
    /// revoked.
    #[error("package blake3:{digest} refused: {refusal}")]
    Refused {
        /// The package's digest, hex.
        digest: String,
        /// Why.
        refusal: Refusal,
    },
    /// A revocation list was refused.
    #[error("revocation list refused: {0}")]
    Revocations(Refusal),
    /// No installed package matches.
    #[error("no installed package matches `{0}`; `PackageStore::install` installs one")]
    NotFound(String),
    /// The package needs a newer API level than this node serves.
    #[error("{0}")]
    Level(String),
    /// Several installed packages match.
    #[error("`{selector}` matches several installed packages; name one by digest:\n  {}", .matches.join("\n  "))]
    Ambiguous {
        /// What was asked for.
        selector: String,
        /// The candidates, as `digest  id version`.
        matches: Vec<String>,
    },
}

/// Which packages a [`PackageStore`] installs and hands out.
#[derive(Clone, Debug)]
pub enum InstallPolicy {
    /// Only packages signed by a publisher of the trust set, and revoked
    /// neither by digest nor by publisher in the newest revocation list.
    /// It fails closed: an unsigned package is refused, and a trust set
    /// without publishers trusts no package.
    Signed(PackageTrust),
    /// Signed and unsigned packages, for development. A package's
    /// signature, if it has one, must still be a valid signature of that
    /// package, but no trust set says whose signatures count, and the
    /// store accepts no revocation list.
    AllowUnsigned,
}

/// An installed package.
#[derive(Clone, Debug)]
pub struct Installed {
    /// The package's digest, hex.
    pub digest: String,
    /// Its manifest.
    pub manifest: Manifest,
    /// The public key of the publisher who signed it, if it is signed.
    pub publisher: Option<PublicKey>,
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

/// An installed package and the bytes of its signature file, if it has one.
type Loaded = (Installed, Option<Vec<u8>>);

/// A package store in one data directory.
#[derive(Clone, Debug)]
pub struct PackageStore {
    root: PathBuf,
    policy: InstallPolicy,
}

impl PackageStore {
    /// The store under `data_dir`, with this policy.
    pub fn new(data_dir: &Path, policy: InstallPolicy) -> Self {
        PackageStore {
            root: data_dir.join("packages"),
            policy,
        }
    }

    /// The store's policy.
    pub fn policy(&self) -> &InstallPolicy {
        &self.policy
    }

    /// Verifies `package` and its signature, the file next to it
    /// (`<package>.sig`) if there is one, and stores both. Returns the
    /// installed package, and whether it is new (`false`: it was installed
    /// already). A package whose `min-level` is above the newest API level
    /// this node serves is refused, so the store holds only packages the
    /// node can run.
    pub fn install(&self, package: &Path) -> Result<(Installed, bool), StoreError> {
        let signature = noxerve_pkg::read_signature(package)?;
        self.install_signed(package, signature.as_deref())
    }

    /// Verifies `package` with `signature`, the bytes of its signature
    /// file, and stores both. A package installed already keeps its files;
    /// it takes the new signature if that one is admitted.
    pub fn install_signed(
        &self,
        package: &Path,
        signature: Option<&[u8]>,
    ) -> Result<(Installed, bool), StoreError> {
        // The account's own: another could put packages, or links, in it.
        noxerve_net::create_private_dir(&self.root)?;
        // Work on a private copy, so the verified bytes are the stored ones.
        let staging = tempdir_in(&self.root)?;
        let copy = staging.join(PACKAGE);
        std::fs::copy(package, &copy)?;
        let result = (|| {
            let inspection = noxerve_pkg::inspect(&copy)?;
            if let Some(why) = too_new(&inspection.manifest) {
                return Err(StoreError::Level(why));
            }
            let digest = inspection.digest;
            let newest = self.newest_revocations()?;
            self.admit(newest.as_ref(), &digest, signature)?;
            let dir = self.root.join(&digest);
            if dir.join(PACKAGE).is_file() {
                return self.installed_already(&digest, signature);
            }
            noxerve_pkg::unpack(&copy, &staging.join("files"))?;
            if let Some(signature) = signature {
                std::fs::write(staging.join(SIGNATURE), signature)?;
            }
            match std::fs::rename(&staging, &dir) {
                Ok(()) => Ok((self.get(&digest)?, true)),
                // Installed meanwhile by someone else.
                Err(_) if dir.join(PACKAGE).is_file() => self.installed_already(&digest, signature),
                Err(e) => Err(e.into()),
            }
        })();
        if staging.exists() {
            let _ = std::fs::remove_dir_all(&staging);
        }
        result
    }

    /// A package installed before: it takes the signature that admitted it
    /// now.
    fn installed_already(
        &self,
        digest: &str,
        signature: Option<&[u8]>,
    ) -> Result<(Installed, bool), StoreError> {
        if let Some(signature) = signature {
            Files.write(&self.root.join(digest).join(SIGNATURE), signature)?;
        }
        Ok((self.get(digest)?, false))
    }

    /// The installed package with this digest (`blake3:` prefix optional),
    /// if the store's policy admits it.
    pub fn get(&self, digest: &str) -> Result<Installed, StoreError> {
        let newest = self.newest_revocations()?;
        let (installed, signature) = self.load(digest)?;
        self.admit(newest.as_ref(), &installed.digest, signature.as_deref())?;
        Ok(installed)
    }

    /// An installed package and its signature, whatever the policy.
    fn load(&self, digest: &str) -> Result<Loaded, StoreError> {
        let digest = digest.strip_prefix("blake3:").unwrap_or(digest);
        if !is_digest(digest) {
            return Err(StoreError::NotFound(digest.into()));
        }
        let dir = self.root.join(digest);
        if !dir.join(PACKAGE).is_file() {
            return Err(StoreError::NotFound(digest.into()));
        }
        let text = std::fs::read_to_string(dir.join("files").join(noxerve_pkg::MANIFEST))?;
        let signature = noxerve_pkg::read_signature(&dir.join(PACKAGE))?;
        let publisher = signature
            .as_deref()
            .and_then(|s| Signature::from_bytes(s).ok())
            .map(|s| s.publisher);
        let installed = Installed {
            digest: digest.into(),
            manifest: Manifest::parse(&text)?,
            publisher,
            dir,
        };
        Ok((installed, signature))
    }

    /// Whether the policy admits the package `digest` with `signature`,
    /// given the newest revocation list.
    fn admit(
        &self,
        newest: Option<&SignedRevocations>,
        digest: &str,
        signature: Option<&[u8]>,
    ) -> Result<Option<PublicKey>, StoreError> {
        let bytes: Digest = from_hex(digest).ok_or_else(|| StoreError::NotFound(digest.into()))?;
        let admitted = match &self.policy {
            InstallPolicy::Signed(trust) => trust
                .check(newest.map(|l| &l.list), &bytes, signature)
                .map(Some),
            InstallPolicy::AllowUnsigned => {
                signature.map(|s| Signature::check(s, &bytes)).transpose()
            }
        };
        admitted.map_err(|refusal| StoreError::Refused {
            digest: digest.into(),
            refusal,
        })
    }

    /// Every installed package that the store's policy admits, by digest.
    pub fn list(&self) -> Result<Vec<Installed>, StoreError> {
        let newest = self.newest_revocations()?;
        let mut out = Vec::new();
        for (installed, signature) in self.load_all()? {
            if self
                .admit(newest.as_ref(), &installed.digest, signature.as_deref())
                .is_ok()
            {
                out.push(installed);
            }
        }
        Ok(out)
    }

    /// Every installed package and its signature, whatever the policy.
    fn load_all(&self) -> Result<Vec<Loaded>, StoreError> {
        let entries = match std::fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e.into()),
        };
        let mut out = Vec::new();
        for entry in entries {
            let name = entry?.file_name().to_string_lossy().into_owned();
            if is_digest(&name)
                && let Ok(loaded) = self.load(&name)
            {
                out.push(loaded);
            }
        }
        out.sort_by(|a, b| a.0.digest.cmp(&b.0.digest));
        Ok(out)
    }

    /// The installed package that `selector` names: a digest (with or
    /// without `blake3:`), a unique digest prefix of at least 8 digits, or
    /// a service id with exactly one version installed. Only packages that
    /// the store's policy admits are found.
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

    /// The newest revocation list the store accepted, if any: of the lists
    /// it keeps, the one with the largest epoch whose signer is still a
    /// revocation key of its trust set. None without a trust set.
    pub fn revocations(&self) -> Result<Option<Revocations>, StoreError> {
        Ok(self.newest_revocations()?.map(|l| l.list))
    }

    fn newest_revocations(&self) -> Result<Option<SignedRevocations>, StoreError> {
        let InstallPolicy::Signed(trust) = &self.policy else {
            return Ok(None);
        };
        let lists = self.stored_revocations()?;
        Ok(trust.newest(&lists).cloned())
    }

    fn stored_revocations(&self) -> Result<Vec<SignedRevocations>, StoreError> {
        let entries = match std::fs::read_dir(self.root.join(REVOCATIONS)) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e.into()),
        };
        let mut out = Vec::new();
        for entry in entries {
            let path = entry?.path();
            if path.extension().is_some_and(|e| e == LIST_EXTENSION)
                && let Ok(list) = SignedRevocations::from_bytes(&std::fs::read(&path)?)
            {
                out.push(list);
            }
        }
        Ok(out)
    }

    /// Takes in a revocation list, the bytes of a list file, from wherever
    /// the host got it. The store accepts it if a revocation key of its
    /// trust set signed it, that key is not revoked, and its epoch is
    /// larger than the newest list's; it then keeps it on disk before it
    /// returns. Returns the installed packages that the list revokes and
    /// the store admitted until now, which the host should stop running.
    /// Receiving the newest list again changes nothing.
    pub fn accept_revocations(&self, bytes: &[u8]) -> Result<Vec<Installed>, StoreError> {
        let untrusted = PackageTrust::default();
        let trust = match &self.policy {
            InstallPolicy::Signed(trust) => trust,
            InstallPolicy::AllowUnsigned => &untrusted,
        };
        let current = self.newest_revocations()?;
        let list = match trust.accept(current.as_ref(), bytes) {
            Ok(Accepted::Newer(list)) => list,
            Ok(Accepted::Same) => return Ok(Vec::new()),
            Err(refusal) => return Err(StoreError::Revocations(refusal)),
        };
        let path = self
            .root
            .join(REVOCATIONS)
            .join(format!("{:020}.{LIST_EXTENSION}", list.list.epoch));
        Files.write(&path, list.to_bytes())?;
        let mut revoked = Vec::new();
        for (installed, signature) in self.load_all()? {
            let digest = &installed.digest;
            if self
                .admit(current.as_ref(), digest, signature.as_deref())
                .is_ok()
                && self
                    .admit(Some(&list), digest, signature.as_deref())
                    .is_err()
            {
                revoked.push(installed);
            }
        }
        Ok(revoked)
    }
}

fn is_digest(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// A new, empty directory under `parent`, named so that it never looks
/// like a package.
fn tempdir_in(parent: &Path) -> std::io::Result<PathBuf> {
    for _ in 0u32..100 {
        let dir = parent.join(format!(
            ".install-{}-{}",
            std::process::id(),
            crate::serve::next_temp()
        ));
        match std::fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::other("cannot create a staging directory"))
}

/// Why a package whose manifest is `manifest` cannot run on this node:
/// its `min-level` is above the newest API level the node serves.
pub(crate) fn too_new(manifest: &Manifest) -> Option<String> {
    let min = manifest.service.min_level;
    (min > ApiLevel::NEWEST).then(|| {
        format!(
            "{} needs API level {min}, and this node serves levels up to {}",
            manifest.service.id,
            ApiLevel::NEWEST
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use noxerve_pkg::signing::SigningKey;
    const HELLO_MANIFEST: &str = include_str!("../testdata/hello.toml");

    /// The hello package, packed into `dir`, with `version`.
    fn pack(dir: &Path, version: &str) -> PathBuf {
        let src = dir.join(format!("src-{version}"));
        std::fs::create_dir_all(&src).unwrap();
        let manifest =
            HELLO_MANIFEST.replace("version = \"0.1.0\"", &format!("version = \"{version}\""));
        std::fs::write(src.join("manifest.toml"), manifest).unwrap();
        std::fs::write(src.join("service.wasm"), crate::testdata::hello()).unwrap();
        noxerve_pkg::pack(&src, &dir.join("dist")).unwrap()
    }

    struct Keys {
        publisher: SigningKey,
        revoker: SigningKey,
        stranger: SigningKey,
    }

    fn keys() -> Keys {
        Keys {
            publisher: SigningKey::from_seed(&[1; 32]),
            revoker: SigningKey::from_seed(&[2; 32]),
            stranger: SigningKey::from_seed(&[3; 32]),
        }
    }

    fn signed_store(dir: &Path, k: &Keys) -> PackageStore {
        let trust = PackageTrust::new([k.publisher.public_key()], [k.revoker.public_key()]);
        PackageStore::new(&dir.join("host"), InstallPolicy::Signed(trust))
    }

    fn refusal(e: StoreError) -> &'static str {
        match e {
            StoreError::Refused { refusal, .. } | StoreError::Revocations(refusal) => {
                refusal.name()
            }
            other => panic!("not a refusal: {other}"),
        }
    }

    fn digest(installed: &Installed) -> Digest {
        from_hex(&installed.digest).unwrap()
    }

    /// A package that needs a newer API level than this node serves is
    /// refused at install, and nothing of it is stored.
    #[test]
    fn a_package_above_the_nodes_level_is_not_stored() {
        if crate::testdata::skip() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        std::fs::create_dir_all(&src).unwrap();
        let newer = ApiLevel::NEWEST.get() + 1;
        let manifest = HELLO_MANIFEST.replace(
            "version = \"0.1.0\"",
            &format!("version = \"0.1.0\"\nmin-level = {newer}"),
        );
        assert_ne!(manifest, HELLO_MANIFEST);
        std::fs::write(src.join("manifest.toml"), manifest).unwrap();
        std::fs::write(src.join("service.wasm"), crate::testdata::hello()).unwrap();
        let package = noxerve_pkg::pack(&src, &dir.path().join("dist")).unwrap();
        let store = PackageStore::new(&dir.path().join("host"), InstallPolicy::AllowUnsigned);
        let r = store.install(&package);
        assert!(matches!(r, Err(StoreError::Level(_))), "{:?}", r.err());
        assert!(store.list().unwrap().is_empty());
    }

    /// The store is the account's alone: one that others may open is made
    /// private, and a symbolic link in its place is refused.
    #[cfg(unix)]
    #[test]
    fn the_store_is_this_accounts_alone() {
        if crate::testdata::skip() {
            return;
        }
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let package = pack(dir.path(), "0.1.0");
        let open = dir.path().join("open");
        std::fs::create_dir_all(open.join("packages")).unwrap();
        let mode = |path: &Path| {
            let meta = std::fs::symlink_metadata(path).unwrap();
            meta.permissions().mode() & 0o777
        };
        std::fs::set_permissions(
            open.join("packages"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        PackageStore::new(&open, InstallPolicy::AllowUnsigned)
            .install(&package)
            .unwrap();
        assert_eq!(mode(&open.join("packages")), 0o700);

        let linked = dir.path().join("linked");
        std::fs::create_dir(&linked).unwrap();
        std::os::unix::fs::symlink(open.join("packages"), linked.join("packages")).unwrap();
        let store = PackageStore::new(&linked, InstallPolicy::AllowUnsigned);
        let Err(StoreError::Io(e)) = store.install(&package) else {
            panic!("a link to the store is taken");
        };
        assert_eq!(e.kind(), std::io::ErrorKind::PermissionDenied, "{e}");
    }

    #[test]
    fn a_trust_set_admits_only_its_publishers_packages() {
        if crate::testdata::skip() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let k = keys();
        let store = signed_store(dir.path(), &k);
        let package = pack(dir.path(), "0.1.0");

        // Unsigned: refused, and nothing is stored.
        assert_eq!(refusal(store.install(&package).unwrap_err()), "unsigned");
        assert!(store.list().unwrap().is_empty());

        // Signed by a stranger: refused.
        noxerve_pkg::sign(&package, &k.stranger).unwrap();
        assert_eq!(
            refusal(store.install(&package).unwrap_err()),
            "unknown-publisher"
        );

        // A changed signature: refused.
        let (sig, _) = noxerve_pkg::sign(&package, &k.publisher).unwrap();
        let mut bytes = std::fs::read(&sig).unwrap();
        bytes[100] ^= 1;
        assert_eq!(
            refusal(store.install_signed(&package, Some(&bytes)).unwrap_err()),
            "bad-signature"
        );

        // Signed by the publisher: installed, with its signature.
        let (installed, new) = store.install(&package).unwrap();
        assert!(new);
        assert_eq!(installed.publisher, Some(k.publisher.public_key()));
        assert!(installed.dir.join(SIGNATURE).is_file());
        assert_eq!(
            store.find("org.noxerve.example.hello").unwrap().digest,
            installed.digest
        );
        let (_, again) = store.install(&package).unwrap();
        assert!(!again);

        // Another package's signature: refused.
        let other = pack(dir.path(), "0.2.0");
        assert_eq!(
            refusal(
                store
                    .install_signed(&other, Some(&std::fs::read(&sig).unwrap()))
                    .unwrap_err()
            ),
            "wrong-package"
        );

        // A trust set without publishers trusts nothing, also what is
        // installed already.
        let closed = PackageStore::new(
            &dir.path().join("host"),
            InstallPolicy::Signed(PackageTrust::default()),
        );
        assert_eq!(
            refusal(closed.get(&installed.digest).unwrap_err()),
            "unknown-publisher"
        );
        assert!(closed.list().unwrap().is_empty());
    }

    #[test]
    fn development_stores_take_unsigned_packages_but_not_broken_signatures() {
        if crate::testdata::skip() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let k = keys();
        let store = PackageStore::new(&dir.path().join("host"), InstallPolicy::AllowUnsigned);
        let package = pack(dir.path(), "0.1.0");
        let (installed, _) = store.install(&package).unwrap();
        assert_eq!(installed.publisher, None);
        assert!(store.revocations().unwrap().is_none());

        let other = pack(dir.path(), "0.2.0");
        let (sig, _) = noxerve_pkg::sign(&other, &k.stranger).unwrap();
        let (installed, _) = store.install(&other).unwrap();
        assert_eq!(installed.publisher, Some(k.stranger.public_key()));
        assert_eq!(
            refusal(
                store
                    .install_signed(&package, Some(&std::fs::read(&sig).unwrap()))
                    .unwrap_err()
            ),
            "wrong-package"
        );

        // No trust set, so no revocation list is accepted.
        let list = Revocations::new(1).sign(&k.revoker);
        assert_eq!(
            refusal(store.accept_revocations(list.to_bytes()).unwrap_err()),
            "unknown-revoker"
        );
    }

    #[test]
    fn a_package_installed_unsigned_takes_a_signature_later() {
        if crate::testdata::skip() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let k = keys();
        let package = pack(dir.path(), "0.1.0");
        let dev = PackageStore::new(&dir.path().join("host"), InstallPolicy::AllowUnsigned);
        let (installed, _) = dev.install(&package).unwrap();
        let store = signed_store(dir.path(), &k);
        assert_eq!(
            refusal(store.get(&installed.digest).unwrap_err()),
            "unsigned"
        );
        noxerve_pkg::sign(&package, &k.publisher).unwrap();
        let (signed, new) = store.install(&package).unwrap();
        assert!(!new);
        assert_eq!(signed.publisher, Some(k.publisher.public_key()));
        assert!(store.get(&installed.digest).is_ok());
    }

    #[test]
    fn revocation_lists_revoke_packages_and_publishers_and_only_go_forward() {
        if crate::testdata::skip() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let k = keys();
        let store = signed_store(dir.path(), &k);
        let a = pack(dir.path(), "0.1.0");
        let b = pack(dir.path(), "0.2.0");
        noxerve_pkg::sign(&a, &k.publisher).unwrap();
        noxerve_pkg::sign(&b, &k.publisher).unwrap();
        let (ia, _) = store.install(&a).unwrap();
        let (ib, _) = store.install(&b).unwrap();
        assert_eq!(store.list().unwrap().len(), 2);

        // Epoch 1 revokes package a: the store names it, and stops handing
        // it out.
        let one = Revocations::new(1).digests([digest(&ia)]).sign(&k.revoker);
        let revoked = store.accept_revocations(one.to_bytes()).unwrap();
        assert_eq!(
            revoked.iter().map(|i| &i.digest).collect::<Vec<_>>(),
            [&ia.digest]
        );
        assert_eq!(
            refusal(store.get(&ia.digest).unwrap_err()),
            "package-revoked"
        );
        assert_eq!(refusal(store.install(&a).unwrap_err()), "package-revoked");
        assert_eq!(store.list().unwrap().len(), 1);
        // The same list again changes nothing.
        assert!(store.accept_revocations(one.to_bytes()).unwrap().is_empty());

        // A store opened again on the same directory keeps the list.
        let reopened = signed_store(dir.path(), &k);
        assert_eq!(reopened.revocations().unwrap().unwrap().epoch, 1);

        // Epoch 2 lets a back in, and revokes the publisher instead.
        let two = Revocations::new(2)
            .keys([k.publisher.public_key()])
            .sign(&k.revoker);
        let revoked = store.accept_revocations(two.to_bytes()).unwrap();
        assert_eq!(
            revoked.iter().map(|i| &i.digest).collect::<Vec<_>>(),
            [&ib.digest]
        );
        assert_eq!(
            refusal(store.get(&ia.digest).unwrap_err()),
            "publisher-revoked"
        );
        assert!(store.list().unwrap().is_empty());

        // Older lists, rival lists and lists by others are refused.
        assert_eq!(
            refusal(store.accept_revocations(one.to_bytes()).unwrap_err()),
            "stale"
        );
        let rival = Revocations::new(2).sign(&k.revoker);
        assert_eq!(
            refusal(store.accept_revocations(rival.to_bytes()).unwrap_err()),
            "conflict"
        );
        let foreign = Revocations::new(9).sign(&k.publisher);
        assert_eq!(
            refusal(store.accept_revocations(foreign.to_bytes()).unwrap_err()),
            "unknown-revoker"
        );
        assert_eq!(
            refusal(store.accept_revocations(&[0; 10]).unwrap_err()),
            "malformed"
        );
        assert_eq!(store.revocations().unwrap().unwrap().epoch, 2);

        // When the trust set drops the revocation key, its lists no longer
        // count.
        let trust = PackageTrust::new([k.publisher.public_key()], [k.stranger.public_key()]);
        let changed = PackageStore::new(&dir.path().join("host"), InstallPolicy::Signed(trust));
        assert!(changed.revocations().unwrap().is_none());
        assert_eq!(changed.list().unwrap().len(), 2);
    }
}
