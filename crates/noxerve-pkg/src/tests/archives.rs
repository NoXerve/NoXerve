//! Tests of the package file: packing, unpacking, the digest and the
//! signature next to it.

use std::io::Read;

use super::*;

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
