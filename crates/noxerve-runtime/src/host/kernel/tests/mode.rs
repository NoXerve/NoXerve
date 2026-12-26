//! Tests of who gets kernel mode: a component whose manifest declares it
//! and whose host grants it, and no other.

use super::*;
use crate::host::bindings::platform::manage;

#[tokio::test]
async fn kernel_mode_needs_the_manifest_and_the_grant() {
    if crate::testdata::skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let grant = || Kernel::new(Services::default());
    // Declared but not granted.
    let r = spawn_with(dir.path(), kernel_manifest(CONSOLE), None).await;
    assert!(matches!(r, Err(HostError::KernelMode(_))));
    // Granted but not declared.
    let user = Manifest::parse(HELLO_MANIFEST).unwrap();
    let r = spawn_with(dir.path(), user.clone(), Some(grant())).await;
    assert!(matches!(r, Err(HostError::KernelMode(_))));
    // Neither: user mode, and the kernel interfaces refuse.
    let mut hosted = spawn_with(dir.path(), user, None).await.unwrap();
    let s = hosted.store.data_mut();
    let r = dynamic::Host::services(s).await.unwrap();
    assert!(matches!(r, Err(WitError::Denied(_))));
    let r = manage::Host::status(s).await.unwrap();
    assert!(matches!(r, Err(WitError::Denied(_))));
}

/// A component of the world `world` of `wit`, which can use the
/// platform's interfaces.
fn component(wit: &str, world: &str) -> Vec<u8> {
    let mut resolve = wit_parser::Resolve::default();
    resolve
        .push_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../wit"))
        .unwrap();
    let pkg = resolve.push_str("test.wit", wit).unwrap();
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

const SHELL_WIT: &str = "package test:shell@0.1.0;
world shell {
    include noxerve:platform/kernel-worker@0.1.0;
}
";

const SHELL_MANIFEST: &str = r#"[service]
id = "org.example.shell"
name = "Shell"
version = "0.1.0"
world = "test:shell/shell@0.1.0"

[interfaces]
exports = []
imports = []
"#;

#[tokio::test]
async fn only_the_kernel_linker_has_the_kernel_interfaces() {
    if crate::testdata::skip() {
        return;
    }
    let host = Host::new(None).unwrap();
    let shell = host
        .compile(
            &component(SHELL_WIT, "shell"),
            noxerve_version::ApiLevel::FIRST,
        )
        .unwrap();
    let user = host
        .first
        .user
        .instantiate_pre(&shell)
        .map(|_| ())
        .unwrap_err();
    assert!(user.to_string().contains("dynamic"), "{user:#}");
    host.first.kernel.instantiate_pre(&shell).unwrap();

    // The check before linking names the reason.
    let manifest = Manifest::parse(SHELL_MANIFEST).unwrap();
    let r = check_mode(&host.first.engine, &shell, &manifest, false);
    assert!(
        matches!(&r, Err(HostError::KernelMode(m)) if m.contains("kernel interfaces, without kernel mode")),
        "{r:?}"
    );
    let declared = SHELL_MANIFEST.replace("[service]\n", "[service]\nmode = \"kernel\"\n");
    let manifest = Manifest::parse(&declared).unwrap();
    check_mode(&host.first.engine, &shell, &manifest, true).unwrap();
    assert!(check_mode(&host.first.engine, &shell, &manifest, false).is_err());
}

/// Writes a package of `files` as it is, without the checks of `pack`.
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
fn the_package_store_refuses_undeclared_kernel_imports() {
    if crate::testdata::skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let store = crate::packages::PackageStore::new(
        dir.path(),
        crate::packages::InstallPolicy::AllowUnsigned,
    );
    let shell = component(SHELL_WIT, "shell");
    let package = dir.path().join("shell.nox");
    write_package(
        &package,
        &[
            ("manifest.toml", SHELL_MANIFEST.as_bytes().to_vec()),
            ("service.wasm", shell.clone()),
        ],
    );
    let refused = store.install(&package).unwrap_err().to_string();
    assert!(
        refused.contains("a kernel interface, without kernel mode"),
        "{refused}"
    );

    let declared = SHELL_MANIFEST.replace("[service]\n", "[service]\nmode = \"kernel\"\n");
    write_package(
        &package,
        &[
            ("manifest.toml", declared.into_bytes()),
            ("service.wasm", shell),
        ],
    );
    let (installed, _) = store.install(&package).unwrap();
    assert_eq!(installed.manifest.service.mode, noxerve_pkg::Mode::Kernel);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_worker_starts_in_kernel_mode_only_with_both() {
    if crate::testdata::skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    // A host runs one service: the console and the hello service get one
    // each.
    let console_host = Arc::new(Host::new(None).unwrap());
    let hello_host = Arc::new(Host::new(None).unwrap());
    let wasm = |manifest: Manifest, root: &str| {
        let host = match manifest.service.id.as_str() {
            CONSOLE => &console_host,
            _ => &hello_host,
        };
        Wasm::new(
            host.clone(),
            crate::testdata::hello(),
            manifest,
            "test",
            dir.path().join(root),
        )
        .unwrap()
    };
    let grant = || Kernel::new(Services::default());
    let w = Worker::builder("")
        .admit_any()
        .wasm(wasm(kernel_manifest(CONSOLE), "a").kernel(grant()))
        .start()
        .await
        .unwrap();
    assert_eq!(w.service(), CONSOLE);
    assert!(
        Worker::builder("")
            .admit_any()
            .wasm(wasm(kernel_manifest(CONSOLE), "b"))
            .start()
            .await
            .is_err()
    );
    let user = Manifest::parse(HELLO_MANIFEST).unwrap();
    assert!(
        Worker::builder("")
            .admit_any()
            .wasm(wasm(user, "c").kernel(grant()))
            .start()
            .await
            .is_err()
    );
}
