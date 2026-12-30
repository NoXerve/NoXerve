//! Tests of the graphs, on small components built from WIT: a shop that
//! calls a payment service, a quiet one that imports only logging, a
//! console in kernel mode and two services that call each other; and on
//! components of modules written by hand, which import some functions of an
//! interface and not others.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::*;

const PAY_WIT: &str = "package test:pay@1.0.0;

interface billing {
    charge: func(order: string) -> bool;
    total: func() -> u64;
}

interface kinds {
    record receipt {
        order: string,
        paid: bool,
    }
}

world service {
    include noxerve:platform/service-worker@0.1.0;
    export billing;
}
";

const SHOP_WIT: &str = "package test:shop@0.1.0;

interface orders {
    place: func(order: string) -> string;
    pending: func() -> list<string>;
}

world service {
    include noxerve:platform/service-worker@0.1.0;
    import test:pay/billing@1.0.0;
    export orders;
}

world quiet {
    import noxerve:platform/log@0.1.0;
    export noxerve:platform/lifecycle@0.1.0;
    export noxerve:platform/callables@0.1.0;
    export orders;
}

world console {
    include noxerve:platform/kernel-worker@0.1.0;
    export orders;
}

interface receipts {
    use test:pay/kinds@1.0.0.{receipt};
    last: func() -> receipt;
}

world typed {
    include noxerve:platform/service-worker@0.1.0;
    export receipts;
}
";

const RING_WIT: &str = "package test:ring@0.1.0;

interface a {
    ping: func() -> u32;
}

interface b {
    pong: func() -> u32;
}

world one {
    include noxerve:platform/service-worker@0.1.0;
    import b;
    export a;
}

world two {
    include noxerve:platform/service-worker@0.1.0;
    import a;
    export b;
}
";

const ECHO_WIT: &str = "package test:echo@0.1.0;

interface echo-it {
    echo: func(x: u32) -> u32;
    twice: func(x: u32) -> u32;
}

world both {
    import echo-it;
    export echo-it;
    export noxerve:platform/lifecycle@0.1.0;
    export noxerve:platform/callables@0.1.0;
}

world state-one {
    import noxerve:platform/state@0.1.0;
    export noxerve:platform/lifecycle@0.1.0;
    export noxerve:platform/callables@0.1.0;
}
";

/// The exports of the platform that every service has, in a module written
/// by hand, which traps in each.
const PLATFORM_EXPORTS: &str = r#"
  (memory (export "memory") 1)
  (func (export "cabi_realloc") (param i32 i32 i32 i32) (result i32) unreachable)
  (func (export "noxerve:platform/lifecycle@0.1.0#start") (result i32) unreachable)
  (func (export "noxerve:platform/lifecycle@0.1.0#stop") unreachable)
  (func (export "noxerve:platform/callables@0.1.0#invoke")
    (param i64 i32 i32 i32 i32) (result i32) unreachable)
  (func (export "noxerve:platform/callables@0.1.0#drop") (param i64) unreachable)
"#;

const PAY: &str = r#"[service]
id = "test.pay"
name = "Pay"
version = "1.0.0"
world = "test:pay/service@1.0.0"

[interfaces]
exports = ["test:pay/billing@1.0.0"]

[laws]
"test:pay/billing@1.0.0#charge" = { law = "once", effect-key = "order" }
"test:pay/billing@1.0.0#total" = "read-only"

[access]
"test:pay/billing@1.0.0#charge" = ["group:shops"]

[state.payments]
kind = "register"
"#;

const SHOP: &str = r#"[service]
id = "test.shop"
name = "Shop"
version = "0.1.0"
world = "test:shop/service@0.1.0"

[interfaces]
exports = ["test:shop/orders@0.1.0"]
imports = ["test:pay/billing@1.0.0"]

[laws]
"test:shop/orders@0.1.0#place" = "once"
"test:shop/orders@0.1.0#pending" = "read-only"

[state.orders]
kind = "map"
key = "order"

[holds.clerk]
voters = 3

[storage]
data = { size-mb = 4 }
"#;

/// The test packages, by their names in this file.
fn resolve() -> (
    wit_parser::Resolve,
    BTreeMap<&'static str, wit_parser::PackageId>,
) {
    let mut resolve = wit_parser::Resolve::default();
    resolve
        .push_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../wit"))
        .unwrap();
    let mut packages = BTreeMap::new();
    for (name, wit) in [
        ("pay", PAY_WIT),
        ("shop", SHOP_WIT),
        ("ring", RING_WIT),
        ("echo", ECHO_WIT),
    ] {
        packages.insert(name, resolve.push_str(format!("{name}.wit"), wit).unwrap());
    }
    (resolve, packages)
}

/// The component of `world` in the WIT package `package`, which imports
/// every function its world imports.
fn component(package: &str, world: &str) -> Vec<u8> {
    let (resolve, packages) = resolve();
    let world = resolve
        .select_world(&[packages[package]], Some(world))
        .unwrap();
    let module = wit_component::dummy_module(
        &resolve,
        world,
        wit_parser::ManglingAndAbi::Standard32,
        wit_component::IndexType::I32,
    );
    encode(module, &resolve, world)
}

/// The component of the module `imports`, written by hand with the
/// platform's exports, for `world` of the package `echo`: it imports only
/// what `imports` names.
fn component_of(imports: &str, exports: &str, world: &str) -> Vec<u8> {
    let (resolve, packages) = resolve();
    let world = resolve
        .select_world(&[packages["echo"]], Some(world))
        .unwrap();
    let module = wat::parse_str(format!(
        "(module\n{imports}\n{PLATFORM_EXPORTS}\n{exports}\n)"
    ))
    .unwrap();
    encode(module, &resolve, world)
}

fn encode(
    mut module: Vec<u8>,
    resolve: &wit_parser::Resolve,
    world: wit_parser::WorldId,
) -> Vec<u8> {
    wit_component::embed_component_metadata(
        &mut module,
        resolve,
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

/// A service directory of `manifest` and `wasm`.
fn source(manifest: &str, wasm: &[u8]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("manifest.toml"), manifest).unwrap();
    std::fs::write(dir.path().join("service.wasm"), wasm).unwrap();
    dir
}

fn shop() -> tempfile::TempDir {
    source(SHOP, &component("shop", "service"))
}

fn pay() -> tempfile::TempDir {
    source(PAY, &component("pay", "service"))
}

fn paths(dirs: &[&tempfile::TempDir]) -> Vec<PathBuf> {
    dirs.iter().map(|d| d.path().to_path_buf()).collect()
}

#[test]
fn draws_a_small_service() {
    let shop = shop();
    let services = read(&paths(&[&shop])).unwrap();
    let directory = Directory::of(&services);
    let svg = draw::service(&services[0], &directory);
    assert!(
        svg.starts_with("<svg xmlns=\"http://www.w3.org/2000/svg\""),
        "{svg}"
    );
    assert!(svg.ends_with("</svg>\n"), "{svg}");
    for text in [
        "Shop",
        "test.shop",
        "Who may call it",
        "every admitted caller",
        "What it exports",
        "test:shop/orders@0.1.0",
        "place",
        "once",
        "read-only",
        "What its manifest declares",
        "map, key order",
        "workers contend, 3 voters",
        "/data",
        "Services it calls",
        "test:pay/billing@1.0.0",
        "exported by a package not given",
        "charge",
    ] {
        assert!(svg.contains(text), "{text} is not in\n{svg}");
    }

    let listing = text::service(&services[0], &directory);
    assert!(
        listing.starts_with("- Shop, 0.1.0\n  - test.shop\n"),
        "{listing}"
    );
    for part in [
        "  - user mode, API level 1\n",
        "  - platform exports, callables, lifecycle\n",
        "  - What it exports\n    - test:shop/orders@0.1.0\n      - place, once\n      \
         - pending, read-only\n",
        "    - State, [state]\n      - orders, map, key order\n",
        "    - Holds, [holds]\n      - clerk, workers contend, 3 voters\n",
        "    - Storage, [storage]\n      - /data, 4 MiB, kept\n",
        "  - Services it calls\n    - test:pay/billing@1.0.0\n      \
         - exported by a package not given\n      - charge\n      - total\n",
    ] {
        assert!(listing.contains(part), "{part} is not in\n{listing}");
    }
}

#[test]
fn draws_the_calls_between_services() {
    let (shop, pay) = (shop(), pay());
    let services = read(&paths(&[&shop, &pay])).unwrap();
    assert_eq!(services[0].id(), "test.pay");
    let directory = Directory::of(&services);

    let listing = listing(&services, &directory);
    assert!(
        listing.ends_with(
            "- The calls between the services\n  \
             - test.shop calls test.pay through test:pay/billing@1.0.0\n"
        ),
        "{listing}"
    );
    // Who may call each function of the payments, from its [access].
    assert!(
        listing.contains(
            "    - anyone\n      - every admitted caller\n      \
             - total, test:pay/billing@1.0.0\n    - group:shops\n      \
             - a caller in the group shops\n      - charge, test:pay/billing@1.0.0\n"
        ),
        "{listing}"
    );
    let shop_graph = draw::service(&services[1], &directory);
    assert!(shop_graph.contains("exported by test.pay"), "{shop_graph}");

    let files = drawings(&services, &directory).unwrap();
    let names: Vec<&str> = files.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(
        names,
        ["test.pay-1.0.0.svg", "test.shop-0.1.0.svg", "system.svg"]
    );
    let system = &files[2].1;
    for text in ["Pay", "Shop", "test:pay/billing@1.0.0", "marker-end"] {
        assert!(system.contains(text), "{text} is not in\n{system}");
    }
    // The shop calls the payments, so it is drawn above them.
    let y = |name: &str| {
        let at = system.find(&format!(">{name}</text>")).unwrap();
        let start = system[..at].rfind(" y=\"").unwrap() + 4;
        let end = start + system[start..].find('"').unwrap();
        system[start..end].parse::<i32>().unwrap()
    };
    assert!(y("Shop") < y("Pay"), "{system}");
}

#[test]
fn the_same_packages_draw_the_same_bytes() {
    let (shop, pay) = (shop(), pay());
    let packed = tempfile::tempdir().unwrap();
    let shop_package = noxerve_pkg::pack(shop.path(), packed.path()).unwrap();
    let pay_package = noxerve_pkg::pack(pay.path(), packed.path()).unwrap();

    let draw_all = |inputs: Vec<PathBuf>| {
        let services = read(&inputs).unwrap();
        let directory = Directory::of(&services);
        (
            drawings(&services, &directory).unwrap(),
            listing(&services, &directory),
        )
    };
    let first = draw_all(paths(&[&shop, &pay]));
    // From the packages instead of the directories, in the other order.
    let second = draw_all(vec![pay_package.clone(), shop_package.clone()]);
    assert_eq!(first, second);

    // And as the command writes them, twice.
    let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    for out in [&a, &b] {
        run(
            &[shop_package.clone(), pay_package.clone()],
            out.path(),
            false,
        )
        .unwrap();
    }
    for (name, svg) in &first.0 {
        let written = std::fs::read_to_string(a.path().join(name)).unwrap();
        assert_eq!(&written, svg, "{name}");
        assert_eq!(
            std::fs::read(a.path().join(name)).unwrap(),
            std::fs::read(b.path().join(name)).unwrap(),
            "{name}"
        );
    }
}

#[test]
fn a_feature_shows_up_when_the_component_imports_it() {
    let shop = shop();
    let services = read(&paths(&[&shop])).unwrap();
    let directory = Directory::of(&services);
    let svg = draw::service(&services[0], &directory);
    for text in [
        "NoXerve and WASI features it imports",
        "Replicated state",
        "noxerve:platform/state@0.1.0",
        "store.open (static)",
        "store.get",
        "Holds",
        "noxerve:platform/hold@0.1.0",
        "holding.try-acquire",
        "noxerve:platform/log@0.1.0",
    ] {
        assert!(svg.contains(text), "{text} is not in\n{svg}");
    }

    // A component that imports only logging shows only logging.
    let manifest = "[service]\nid = \"test.quiet\"\nname = \"Quiet\"\nversion = \"0.1.0\"\n\
                    world = \"test:shop/quiet@0.1.0\"\n\n[interfaces]\n\
                    exports = [\"test:shop/orders@0.1.0\"]\n\n[laws]\n\
                    \"test:shop/orders@0.1.0#place\" = \"once\"\n\
                    \"test:shop/orders@0.1.0#pending\" = \"read-only\"\n";
    let quiet = source(manifest, &component("shop", "quiet"));
    let services = read(&paths(&[&quiet])).unwrap();
    let svg = draw::service(&services[0], &Directory::of(&services));
    assert!(svg.contains("noxerve:platform/log@0.1.0"), "{svg}");
    assert!(svg.contains("Logging"), "{svg}");
    for text in [
        "noxerve:platform/state@0.1.0",
        "noxerve:platform/hold@0.1.0",
        "noxerve:platform/peer@0.1.0",
        "Services it calls",
    ] {
        assert!(!svg.contains(text), "{text} is in\n{svg}");
    }
}

#[test]
fn a_kernel_service_reaches_any_service_and_the_manager() {
    let manifest = "[service]\nid = \"test.console\"\nname = \"Console\"\nversion = \"0.1.0\"\n\
                    world = \"test:shop/console@0.1.0\"\nmode = \"kernel\"\n\n[interfaces]\n\
                    exports = [\"test:shop/orders@0.1.0\"]\n\n[laws]\n\
                    \"test:shop/orders@0.1.0#place\" = \"once\"\n\
                    \"test:shop/orders@0.1.0#pending\" = \"read-only\"\n";
    let console = source(manifest, &component("shop", "console"));
    let shop = shop();
    let services = read(&paths(&[&console, &shop])).unwrap();
    let directory = Directory::of(&services);
    let svg = draw::service(&services[0], &directory);
    for text in [
        "kernel mode",
        "Calls to any service",
        "noxerve:platform/dynamic@0.1.0",
        "Managing the deployment",
        "Any service by its id",
        "The service manager",
    ] {
        assert!(svg.contains(text), "{text} is not in\n{svg}");
    }
    let listing = text::system(&services, &directory);
    assert!(
        listing.contains("  - test.console calls any service by its id through dynamic\n"),
        "{listing}"
    );
    assert!(
        listing.contains(
            "  - test.shop calls a service not given that exports test:pay/billing@1.0.0 \
             through test:pay/billing@1.0.0\n"
        ),
        "{listing}"
    );
}

#[test]
fn names_functions_as_the_wit_reads() {
    assert_eq!(facts::function_name("echo"), "echo");
    assert_eq!(
        facts::function_name("[method]session.greet"),
        "session.greet"
    );
    assert_eq!(
        facts::function_name("[constructor]session"),
        "session (constructor)"
    );
    assert_eq!(
        facts::function_name("[static]store.open"),
        "store.open (static)"
    );
}

#[test]
fn a_service_given_twice_is_refused() {
    let shop = shop();
    let err = read(&paths(&[&shop, &shop])).err().unwrap();
    assert!(
        err.to_string().contains("test.shop is given twice"),
        "{err}"
    );
}

#[test]
fn a_hostile_version_names_no_file_outside_the_folder() {
    let (shop, pay) = (shop(), pay());
    let mut services = read(&paths(&[&shop])).unwrap();
    services[0].manifest.service.version = "../../escape".into();
    let err = drawings(&services, &Directory::of(&services))
        .err()
        .unwrap();
    assert!(
        err.to_string().contains("is not a plain file name"),
        "{err}"
    );

    // Nor two graphs of one name.
    let mut services = read(&paths(&[&pay, &shop])).unwrap();
    services[0].manifest.service.id = "test.a".into();
    services[0].manifest.service.version = "b-1".into();
    services[1].manifest.service.id = "test.a-b".into();
    services[1].manifest.service.version = "1".into();
    let err = drawings(&services, &Directory::of(&services))
        .err()
        .unwrap();
    assert!(
        err.to_string()
            .contains("two graphs would be written to test.a-b-1.svg"),
        "{err}"
    );

    // Nor two whose names differ only in case, which macOS and Windows
    // take for one file.
    services[0].manifest.service.version = "B-1".into();
    let err = drawings(&services, &Directory::of(&services))
        .err()
        .unwrap();
    assert!(
        err.to_string()
            .contains("two graphs would be written to test.a-b-1.svg"),
        "{err}"
    );
}

#[test]
fn names_are_escaped_and_controls_replaced() {
    let manifest = SHOP.replace(
        "name = \"Shop\"",
        "name = \"Shop <&\\\"'> \\u0007\\u202E\\uFFFE\\uFFFF\"",
    );
    let shop = source(&manifest, &component("shop", "service"));
    let services = read(&paths(&[&shop])).unwrap();
    let directory = Directory::of(&services);
    let svg = draw::service(&services[0], &directory);
    assert!(
        svg.contains("Shop &lt;&amp;&quot;&#39;&gt; \u{fffd}\u{fffd}\u{fffd}\u{fffd}"),
        "{svg}"
    );
    assert!(!svg.contains("<&"), "{svg}");
    for c in ['\u{7}', '\u{202e}', '\u{fffe}', '\u{ffff}'] {
        assert!(!svg.contains(c), "{c:?} is in\n{svg}");
    }
    let listing = text::service(&services[0], &directory);
    assert!(
        listing.starts_with("- Shop <&\"'> \u{fffd}\u{fffd}\u{fffd}\u{fffd}, 0.1.0\n"),
        "{listing}"
    );
}

#[test]
fn two_services_that_call_each_other() {
    let one = source(
        "[service]\nid = \"test.ring.one\"\nname = \"One\"\nversion = \"0.1.0\"\n\
         world = \"test:ring/one@0.1.0\"\n[interfaces]\nexports = [\"test:ring/a@0.1.0\"]\n\
         imports = [\"test:ring/b@0.1.0\"]\n[laws]\n\"test:ring/a@0.1.0#ping\" = \"read-only\"\n",
        &component("ring", "one"),
    );
    let two = source(
        "[service]\nid = \"test.ring.two\"\nname = \"Two\"\nversion = \"0.1.0\"\n\
         world = \"test:ring/two@0.1.0\"\n[interfaces]\nexports = [\"test:ring/b@0.1.0\"]\n\
         imports = [\"test:ring/a@0.1.0\"]\n[laws]\n\"test:ring/b@0.1.0#pong\" = \"read-only\"\n",
        &component("ring", "two"),
    );
    let services = read(&paths(&[&two, &one])).unwrap();
    let directory = Directory::of(&services);
    assert!(
        text::system(&services, &directory).ends_with(
            "  - test.ring.one calls test.ring.two through test:ring/b@0.1.0\n  \
             - test.ring.two calls test.ring.one through test:ring/a@0.1.0\n"
        ),
        "{}",
        text::system(&services, &directory)
    );
    // The call that closes the cycle is dashed and goes up; the other is
    // not.
    let system = draw::system(&services, &directory);
    let edges: Vec<&str> = system
        .lines()
        .filter(|l| l.contains("marker-end=\"url(#arrow)\""))
        .collect();
    assert_eq!(edges.len(), 2, "{system}");
    assert_eq!(
        edges
            .iter()
            .filter(|l| l.contains("stroke-dasharray"))
            .count(),
        1,
        "{system}"
    );
}

#[test]
fn an_interface_both_imported_and_exported_shows_only_what_is_called() {
    let manifest = "[service]\nid = \"test.echo\"\nname = \"Echo\"\nversion = \"0.1.0\"\n\
                    world = \"test:echo/both@0.1.0\"\n[interfaces]\n\
                    exports = [\"test:echo/echo-it@0.1.0\"]\n\
                    imports = [\"test:echo/echo-it@0.1.0\"]\n[laws]\n\
                    \"test:echo/echo-it@0.1.0#echo\" = \"read-only\"\n\
                    \"test:echo/echo-it@0.1.0#twice\" = \"read-only\"\n";
    let wasm = component_of(
        r#"(import "test:echo/echo-it@0.1.0" "echo" (func (param i32) (result i32)))"#,
        r#"(func (export "test:echo/echo-it@0.1.0#echo") (param i32) (result i32) unreachable)
           (func (export "test:echo/echo-it@0.1.0#twice") (param i32) (result i32) unreachable)"#,
        "both",
    );
    let echo = source(manifest, &wasm);
    let services = read(&paths(&[&echo])).unwrap();
    let listing = text::service(&services[0], &Directory::of(&services));
    assert!(
        listing.contains(
            "    - test:echo/echo-it@0.1.0\n      - echo, read-only\n      - twice, read-only\n"
        ),
        "{listing}"
    );
    // It calls `echo` of another service that exports the interface, never
    // itself, and not `twice`.
    assert!(
        listing.ends_with(
            "  - Services it calls\n    - test:echo/echo-it@0.1.0\n      \
             - exported by a package not given\n      - echo\n"
        ),
        "{listing}"
    );
    assert!(!listing.contains("exported by test.echo"), "{listing}");
}

#[test]
fn a_module_that_calls_one_function_of_state_imports_that_one() {
    let manifest = "[service]\nid = \"test.one\"\nname = \"One\"\nversion = \"0.1.0\"\n\
                    world = \"test:echo/state-one@0.1.0\"\n[state.notes]\nkind = \"map\"\n";
    let wasm = component_of(
        r#"(import "noxerve:platform/state@0.1.0" "[method]store.get"
             (func (param i32 i32 i32 i32)))"#,
        "",
        "state-one",
    );
    let one = source(manifest, &wasm);
    let services = read(&paths(&[&one])).unwrap();
    let listing = text::service(&services[0], &Directory::of(&services));
    assert!(
        listing.contains(
            "    - Replicated state\n      - noxerve:platform/state@0.1.0\n      - store.get\n    -"
        ),
        "{listing}"
    );
    // `state` uses the types of `types`, which it imports for them alone.
    assert!(
        listing.contains("    - Types\n      - noxerve:platform/types@0.1.0\n      - types only\n"),
        "{listing}"
    );
    assert!(!listing.contains("store.put"), "{listing}");
}

#[test]
fn an_interface_imported_for_its_types_alone_is_no_call() {
    let manifest = "[service]\nid = \"test.typed\"\nname = \"Typed\"\nversion = \"0.1.0\"\n\
                    world = \"test:shop/typed@0.1.0\"\n[interfaces]\n\
                    exports = [\"test:shop/receipts@0.1.0\"]\n\
                    imports = [\"test:pay/kinds@1.0.0\"]\n[laws]\n\
                    \"test:shop/receipts@0.1.0#last\" = \"read-only\"\n";
    let typed = source(manifest, &component("shop", "typed"));
    let pay = pay();
    let services = read(&paths(&[&typed, &pay])).unwrap();
    let directory = Directory::of(&services);
    let listing = text::service(&services[1], &directory);
    assert!(
        listing.contains(
            "  - Services it calls\n    - test:pay/kinds@1.0.0\n      \
             - exported by a package not given\n      - types only\n"
        ),
        "{listing}"
    );
    assert!(
        text::system(&services, &directory)
            .ends_with("- The calls between the services\n  - none\n"),
        "{}",
        text::system(&services, &directory)
    );
}
