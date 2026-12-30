//! The package file: packing a folder, inspecting, signing and unpacking.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};

use super::manifest::{MANIFEST, Manifest};
use super::{Error, evolution, signing};
use crate::component::Interfaces as ComponentInterfaces;
use crate::describe::Description;

pub(super) fn safe_relative(path: &str) -> Result<(), Error> {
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
    // Named first, so that a name that is not a plain file name writes
    // nothing.
    let name = manifest.file_name()?;
    let component_path = source_dir.join(&manifest.service.component);
    if !component_path.is_file() {
        return Err(Error::MissingComponent(manifest.service.component.clone()));
    }
    let component = std::fs::read(&component_path)?;
    let (manifest_text, manifest) = with_declared_laws(manifest_text, manifest, &component)?;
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
    let out = out_dir.join(name);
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

/// The manifest, with the laws the component's code declares added as its
/// `[laws]` table: the package's manifest is where a host reads them. A law
/// is declared in one place, so a manifest that has a `[laws]` table of its
/// own next to laws in the code is refused.
fn with_declared_laws(
    text: String,
    manifest: Manifest,
    component: &[u8],
) -> Result<(String, Manifest), Error> {
    let Some(laws) = crate::component::declared_laws(component)? else {
        return Ok((text, manifest));
    };
    let declared = laws
        .parse::<toml::Table>()
        .map_err(|e| Error::Component(format!("the laws the code declares: {e}")))?;
    let own = text
        .parse::<toml::Table>()
        .map_err(|e| Error::Manifest(e.to_string()))?;
    if let Some(own) = own.get("laws") {
        let twice: Vec<&str> = declared
            .keys()
            .filter(|k| own.get(k.as_str()).is_some())
            .map(String::as_str)
            .collect();
        let detail = if twice.is_empty() {
            String::new()
        } else {
            format!("; declared twice: {}", twice.join(", "))
        };
        return Err(Error::Manifest(format!(
            "the service's code declares the laws of its functions, and {MANIFEST} has a \
             [laws] table too: declare each law in one place, the code or [laws]{detail}"
        )));
    }
    let text = format!(
        "{}\n\n# The laws the service's code declares, read from its component.\n[laws]\n{laws}",
        text.trim_end()
    );
    let manifest = Manifest::parse(&text)?;
    Ok((text, manifest))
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
    inspect_component(package).map(|(inspection, _)| inspection)
}

/// Reads a package without unpacking it to disk, as [`inspect`] does, and
/// gives the bytes of its component too.
pub fn inspect_component(package: &Path) -> Result<(Inspection, Vec<u8>), Error> {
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
        .remove(&manifest.service.component)
        .ok_or_else(|| Error::MissingComponent(manifest.service.component.clone()))?;
    let interfaces = ComponentInterfaces::of_component(&component)?;
    interfaces.check(&manifest)?;
    let description = Description::of_component(&component, &manifest, &digest)?;
    let inspection = Inspection {
        description,
        manifest,
        files,
        digest,
        interfaces,
    };
    Ok((inspection, component))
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
