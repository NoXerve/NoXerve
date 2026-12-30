//! Tests of the functions a component imports of each interface, read from
//! its own import types, on components built from modules written by hand.

use super::*;

const WIT: &str = "package test:imports@0.1.0;

interface echo-it {
    echo: func(x: u32) -> u32;
    twice: func(x: u32) -> u32;
}

interface uses-types {
    use noxerve:platform/types@0.1.0.{payload};
    get: func() -> payload;
}

world state-get {
    import noxerve:platform/state@0.1.0;
}

world types-only {
    export uses-types;
}

world both {
    import echo-it;
    export echo-it;
    export noxerve:platform/lifecycle@0.1.0;
    export noxerve:platform/callables@0.1.0;
}
";

/// A module that imports one function of `state`, `get`.
const STATE_GET: &str = r#"(module
  (import "noxerve:platform/state@0.1.0" "[method]store.get" (func (param i32 i32 i32 i32)))
  (memory (export "memory") 1)
  (func (export "cabi_realloc") (param i32 i32 i32 i32) (result i32) unreachable)
)"#;

/// A module that exports `uses-types`, whose function returns a platform
/// type, and imports nothing.
const TYPES_ONLY: &str = r#"(module
  (memory (export "memory") 1)
  (func (export "cabi_realloc") (param i32 i32 i32 i32) (result i32) unreachable)
  (func (export "test:imports/uses-types@0.1.0#get") (result i32) unreachable)
)"#;

/// A module that exports `echo-it` and imports only its `echo`.
const BOTH: &str = r#"(module
  (import "test:imports/echo-it@0.1.0" "echo" (func (param i32) (result i32)))
  (memory (export "memory") 1)
  (func (export "cabi_realloc") (param i32 i32 i32 i32) (result i32) unreachable)
  (func (export "noxerve:platform/lifecycle@0.1.0#start") (result i32) unreachable)
  (func (export "noxerve:platform/lifecycle@0.1.0#stop") unreachable)
  (func (export "noxerve:platform/callables@0.1.0#invoke")
    (param i64 i32 i32 i32 i32) (result i32) unreachable)
  (func (export "noxerve:platform/callables@0.1.0#drop") (param i64) unreachable)
  (func (export "test:imports/echo-it@0.1.0#echo") (param i32) (result i32) unreachable)
  (func (export "test:imports/echo-it@0.1.0#twice") (param i32) (result i32) unreachable)
)"#;

/// The component of the module `wat`, for `world` of [`WIT`].
fn component_of(wat: &str, world: &str) -> Vec<u8> {
    let mut resolve = wit_parser::Resolve::default();
    resolve
        .push_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../wit"))
        .unwrap();
    let pkg = resolve.push_str("imports.wit", WIT).unwrap();
    let world = resolve.select_world(&[pkg], Some(world)).unwrap();
    let mut module = wat::parse_str(wat).unwrap();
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

#[test]
fn a_component_imports_only_the_functions_its_module_calls() {
    let wasm = component_of(STATE_GET, "state-get");
    let i = ComponentInterfaces::of_component(&wasm).unwrap();
    let imported = component::import_functions(&wasm).unwrap();
    assert_eq!(
        imported["noxerve:platform/state@0.1.0"],
        ["[method]store.get"]
    );
    // `state` uses the types of `types`, which it imports for them alone.
    assert!(
        i.imports
            .contains(&"noxerve:platform/types@0.1.0".to_string())
    );
    assert_eq!(
        imported["noxerve:platform/types@0.1.0"],
        Vec::<String>::new()
    );
}

#[test]
fn an_export_that_uses_a_platform_type_imports_no_function() {
    let wasm = component_of(TYPES_ONLY, "types-only");
    let i = ComponentInterfaces::of_component(&wasm).unwrap();
    let imported = component::import_functions(&wasm).unwrap();
    assert_eq!(i.imports, ["noxerve:platform/types@0.1.0"]);
    assert_eq!(
        imported["noxerve:platform/types@0.1.0"],
        Vec::<String>::new()
    );
    assert!(
        i.functions
            .contains_key("test:imports/uses-types@0.1.0#get")
    );
}

#[test]
fn an_interface_both_imported_and_exported_lists_only_what_is_imported() {
    let wasm = component_of(BOTH, "both");
    let i = ComponentInterfaces::of_component(&wasm).unwrap();
    let imported = component::import_functions(&wasm).unwrap();
    assert!(
        i.imports
            .contains(&"test:imports/echo-it@0.1.0".to_string())
    );
    assert!(
        i.exports
            .contains(&"test:imports/echo-it@0.1.0".to_string())
    );
    // The WIT that decoding gives has both functions in the interface; the
    // component imports one.
    assert_eq!(imported["test:imports/echo-it@0.1.0"], ["echo"]);
    assert!(i.functions.contains_key("test:imports/echo-it@0.1.0#echo"));
    assert!(i.functions.contains_key("test:imports/echo-it@0.1.0#twice"));
}
