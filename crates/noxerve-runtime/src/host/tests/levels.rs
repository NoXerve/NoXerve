//! What a component sees at each API level. Level 2's interfaces, and
//! component-model async, are only in the workers of a package whose
//! `min-level` is 2 or more.

use std::collections::BTreeSet;

use noxerve_version::ApiLevel;

use super::*;

/// A component of the world `world` of `wit`, which may use the platform's
/// interfaces of both levels.
fn component(wit: &str, world: &str) -> Vec<u8> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../wit");
    let mut resolve = wit_parser::Resolve::default();
    resolve.push_dir(&root).unwrap();
    resolve.push_dir(root.join("level-2")).unwrap();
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

const LEVEL_TWO: &str = "package test:two@0.1.0;
world user {
    include noxerve:platform/service-worker@1.2.0;
}
world kernel {
    include noxerve:platform/kernel-worker@1.2.0;
}
";

/// The platform interfaces a component imports.
fn platform_imports(host: &Host, component: &wasmtime::component::Component) -> BTreeSet<String> {
    component
        .component_type()
        .imports(&host.second.engine)
        .map(|(name, _)| name.to_string())
        .filter(|name| name.starts_with("noxerve:platform/"))
        .collect()
}

#[test]
fn a_component_at_level_two_links_every_interface_of_level_two() {
    if crate::testdata::skip() {
        return;
    }
    let host = Host::new(None).unwrap();
    let user = host
        .compile(&component(LEVEL_TWO, "user"), ApiLevel::SECOND)
        .unwrap();
    let imports = platform_imports(&host, &user);
    for name in [
        "noxerve:platform/values@1.2.0",
        "noxerve:platform/call@1.2.0",
        "noxerve:platform/group@0.1.0",
        "noxerve:platform/peer@0.1.0",
        "noxerve:platform/state@0.1.0",
        "noxerve:platform/hold@0.1.0",
        "noxerve:platform/log@0.1.0",
    ] {
        assert!(imports.contains(name), "{name} in {imports:?}");
    }
    host.second.user.instantiate_pre(&user).unwrap();
    let kernel = host
        .compile(&component(LEVEL_TWO, "kernel"), ApiLevel::SECOND)
        .unwrap();
    let imports = platform_imports(&host, &kernel);
    for name in [
        "noxerve:platform/dynamic@0.1.0",
        "noxerve:platform/manage@0.1.0",
    ] {
        assert!(imports.contains(name), "{name} in {imports:?}");
    }
    host.second.kernel.instantiate_pre(&kernel).unwrap();
    // The user world has no kernel interface, at level 2 as at level 1.
    assert!(host.second.user.instantiate_pre(&kernel).is_err());
}

#[test]
fn a_component_of_a_level_one_package_cannot_use_level_two() {
    if crate::testdata::skip() {
        return;
    }
    let host = Host::new(None).unwrap();
    let wasm = component(LEVEL_TWO, "user");
    // Refused at load, naming the interface and the level it needs.
    let refused = host.compile(&wasm, ApiLevel::FIRST).unwrap_err();
    assert!(
        matches!(&refused, HostError::Level(m)
            if m.contains("needs API level 2") && m.contains("min-level is 1")),
        "{refused:?}"
    );
    // Level 1's engine has no component-model async, so it could not
    // compile the component either.
    assert!(wasmtime::component::Component::new(&host.first.engine, &wasm).is_err());
}

#[tokio::test]
async fn sends_outside_any_call_leave_no_count_behind() {
    if crate::testdata::skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let mut w = hello(dir.path()).await;
    let state = w.store.data_mut();
    // A hook runs outside any call. Each call it sends is under a new
    // root, which no later send repeats, so nothing of it is kept.
    for i in 0..100 {
        let args = [Value::Int(i % 3)];
        let (_, root, attempt) = state.begin("greet.hello", &args);
        assert!(root.is_some());
        assert_eq!(attempt, 0);
    }
    assert_eq!(state.groups.lock().unwrap().outside_attempts(), 0);
    // `lifecycle.start` runs outside any job too, under its own root: its
    // sends are counted while it runs, and forgotten when it ends.
    let (pedigree, _root) = state.mesh.begin(None, "lifecycle.start", &[]);
    state.set_outside(tasks::Context {
        pedigree: Some(pedigree),
        ..Default::default()
    });
    let args = [Value::Int(1)];
    assert_eq!(state.begin("greet.hello", &args).2, 0);
    assert_eq!(state.begin("greet.hello", &args).2, 1);
    assert_eq!(state.groups.lock().unwrap().outside_attempts(), 1);
    state.set_outside(tasks::Context::default());
    assert_eq!(state.groups.lock().unwrap().outside_attempts(), 0);
}
