//! The host boundary, `wit/host` (`noxerve:host`), against the code it is
//! drawn from: each method of the driver's interfaces, and of those under
//! them, goes to one function of the WIT or says why nothing crosses, and
//! every function of the WIT comes from a method. A method added or
//! removed on either side fails this test until the map says where it
//! goes.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use wit_parser::{Resolve, TypeDefKind, WorldItem};

/// Where a method of the driver's interfaces goes in `noxerve:host`.
enum To {
    /// A function of `noxerve:host`: `interface.function`, or
    /// `interface.resource.method`.
    Wit(&'static str),
    /// Nothing crosses the boundary, for this reason.
    Stays(&'static str),
}

use To::{Stays, Wit};

/// One block of the code: its file, the line that opens it, and each
/// of its methods with where it goes.
struct Block {
    file: &'static str,
    opens: &'static str,
    methods: &'static [(&'static str, To)],
}

const DRIVER: &str = "crates/noxerve-runtime/src/driver.rs";
const NET: &str = "crates/noxerve-net/src/lib.rs";
const COMPILED: &str = "the host compiles the worker, NoXerve linked in, before it runs it";
const TASKS: &str = "a worker's tasks run inside its own store; nothing crosses";

const MAP: &[Block] = &[
    Block {
        file: DRIVER,
        opens: "pub(crate) trait Platform:",
        methods: &[
            ("now", Wit("clock.now")),
            ("sleep_until", Wit("clock.wait-until")),
            ("sleep", Wit("clock.wait-for")),
            (
                "storage",
                Stays("the files interface is the storage itself"),
            ),
            (
                "starts",
                Stays("the starts of one worker are its own; files.lock keeps out a second start"),
            ),
            ("random", Wit("random.seed")),
        ],
    },
    Block {
        file: DRIVER,
        opens: "pub(crate) trait Link:",
        methods: &[
            ("listen", Wit("link.listen")),
            (
                "listen_on",
                Stays(
                    "the program binds the socket and the host listens on it; a worker never holds one",
                ),
            ),
            ("connect", Wit("link.dial")),
        ],
    },
    Block {
        file: DRIVER,
        opens: "pub(crate) trait Engine:",
        methods: &[("compile", Stays(COMPILED))],
    },
    Block {
        file: DRIVER,
        opens: "pub(crate) trait Executor:",
        methods: &[("spawn", Stays(TASKS)), ("block", Stays(TASKS))],
    },
    Block {
        file: "crates/noxerve-runtime/src/storage.rs",
        opens: "pub(crate) trait Storage:",
        methods: &[
            ("read", Wit("files.read")),
            ("write", Wit("files.write")),
            ("append", Wit("files.append")),
            ("remove", Wit("files.remove")),
            ("rename", Wit("files.rename")),
            ("list", Wit("files.read-dir")),
            ("lock", Wit("files.lock")),
            (
                "close",
                Stays("a start's storage refuses changes once it ends, inside NoXerve"),
            ),
        ],
    },
    Block {
        file: NET,
        opens: "pub trait Listener:",
        methods: &[
            ("local_addr", Wit("link.listener.local-addr")),
            ("accept", Wit("link.listener.accept")),
            ("release", Wit("link.listener.release")),
        ],
    },
    Block {
        file: NET,
        opens: "pub trait Connection:",
        methods: &[
            ("peer_id", Wit("link.connection.peer")),
            ("send", Wit("link.connection.send")),
            ("recv", Wit("link.connection.recv")),
            ("close", Wit("link.connection.close")),
            ("abort", Wit("link.connection.abort")),
            ("export", Wit("link.connection.export")),
            ("local_peer", Wit("link.connection.local-peer")),
        ],
    },
    Block {
        file: "crates/noxerve-net/src/peer.rs",
        opens: "impl PeerKey {",
        methods: &[
            ("generate", Wit("keys.key.generate")),
            ("load", Wit("keys.key.open")),
            (
                "load_or_generate",
                Stays("keys.key.open, then keys.key.generate"),
            ),
            ("save", Stays("keys.key.generate keeps the key it makes")),
            (
                "from_pkcs8_der",
                Stays("the host reads key files; a worker never"),
            ),
            ("to_pkcs8_der", Stays("a key's bytes never reach a worker")),
            ("to_pkcs8_pem", Stays("a key's bytes never reach a worker")),
            ("public_key", Wit("keys.key.public-key")),
            ("peer_id", Stays("computed from keys.key.public-key")),
            ("sign", Wit("keys.key.sign")),
        ],
    },
    Block {
        file: "crates/noxerve-runtime/src/host/guest.rs",
        opens: "impl log::Host for WorkerState {",
        methods: &[("write", Wit("log.write"))],
    },
];

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The methods of the block that the line `opens` begins, up to the first
/// line that is `}` alone: each line indented by four spaces that declares
/// a function.
fn methods(file: &str, opens: &str) -> BTreeSet<String> {
    let text = std::fs::read_to_string(repo().join(file)).unwrap();
    let mut lines = text.lines().skip_while(|l| !l.starts_with(opens));
    assert!(
        lines.next().is_some(),
        "{file}: no line begins with `{opens}`"
    );
    lines
        .take_while(|l| *l != "}")
        .filter_map(|l| function(l.strip_prefix("    ")?))
        .collect()
}

/// The name of the function that `line` declares, past its visibility
/// (`pub`, `pub(crate)`, `pub(in path)`) and qualifiers (`const`,
/// `async`, `unsafe`, `extern "C"`), in any order.
fn function(line: &str) -> Option<String> {
    let mut l = line;
    loop {
        let rest = if let Some(rest) = l.strip_prefix("pub(") {
            rest.split_once(')')?.1
        } else if let Some(rest) = ["pub ", "const ", "async ", "unsafe ", "extern "]
            .iter()
            .find_map(|q| l.strip_prefix(q))
        {
            rest
        } else if let Some(abi) = l.strip_prefix('"') {
            // The ABI of `extern "C"`.
            abi.split_once('"')?.1
        } else {
            break;
        };
        l = rest.trim_start();
    }
    let name = l.strip_prefix("fn ")?;
    let end = name.find(['(', '<'])?;
    Some(name[..end].trim().to_string())
}

#[test]
fn every_form_of_a_method_is_seen() {
    for (line, name) in [
        ("fn a(&self)", "a"),
        ("pub fn b<T>(x: T)", "b"),
        ("pub(crate) fn c()", "c"),
        ("pub(in crate::x) async fn d()", "d"),
        ("pub(super) const unsafe fn e()", "e"),
        ("async unsafe fn f()", "f"),
        ("pub unsafe extern \"C\" fn g()", "g"),
        ("extern fn h()", "h"),
    ] {
        assert_eq!(function(line).as_deref(), Some(name), "{line}");
    }
    for line in [
        "let fn_ = 1;",
        "// fn x()",
        "type Fn = ();",
        "pub struct F;",
    ] {
        assert_eq!(function(line), None, "{line}");
    }
}

/// `noxerve:host`, parsed, and its world.
fn host() -> (Resolve, wit_parser::WorldId) {
    let mut resolve = Resolve::default();
    let (pkg, _) = resolve.push_dir(repo().join("wit/host")).unwrap();
    let name = &resolve.packages[pkg].name;
    assert_eq!(
        (name.namespace.as_str(), name.name.as_str()),
        ("noxerve", "host")
    );
    let version = name.version.as_ref().expect("a version");
    assert_eq!(version.major, 0, "noxerve:host is unstable: 0.x");
    let world = resolve.select_world(&[pkg], Some("noxerve")).unwrap();
    (resolve, world)
}

/// Every function the world imports, as `interface.function` or
/// `interface.resource.method`.
fn wit_functions(resolve: &Resolve, world: wit_parser::WorldId) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for item in resolve.worlds[world].imports.values() {
        let WorldItem::Interface { id, .. } = item else {
            continue;
        };
        let interface = &resolve.interfaces[*id];
        let name = interface.name.clone().unwrap();
        for f in interface.functions.values() {
            // `[method]connection.send`, `[static]key.open`: drop the kind.
            let plain = f.name.rsplit(']').next().unwrap();
            out.insert(format!("{name}.{plain}"));
        }
    }
    out
}

#[test]
fn the_host_wit_parses_as_an_unstable_package() {
    let (resolve, world) = host();
    let functions = wit_functions(&resolve, world);
    assert!(functions.contains("clock.now"), "{functions:?}");
    assert!(functions.contains("link.connection.send"), "{functions:?}");
}

#[test]
fn every_method_goes_to_the_host_wit_or_says_why_not() {
    for block in MAP {
        let found = methods(block.file, block.opens);
        let mapped: BTreeSet<String> = block.methods.iter().map(|(m, _)| m.to_string()).collect();
        assert_eq!(
            found, mapped,
            "{} `{}`: the methods in the code (left) and in the map of tests/host_wit.rs (right)",
            block.file, block.opens
        );
    }
    let (resolve, world) = host();
    let wit = wit_functions(&resolve, world);
    let targets: BTreeSet<String> = MAP
        .iter()
        .flat_map(|b| b.methods.iter())
        .filter_map(|(method, to)| match to {
            Wit(f) => Some(f.to_string()),
            Stays(why) => {
                assert!(!why.is_empty(), "{method}: say why nothing crosses");
                None
            }
        })
        .collect();
    assert_eq!(
        wit, targets,
        "the functions of wit/host (left) and those the map sends methods to (right)"
    );
}

/// Each case of `LinkError` is a case of `link-error`, by the same name.
#[test]
fn link_errors_match() {
    let text = std::fs::read_to_string(repo().join(NET)).unwrap();
    let code: BTreeSet<String> = text
        .lines()
        .skip_while(|l| !l.starts_with("pub enum LinkError {"))
        .skip(1)
        .take_while(|l| *l != "}")
        .filter_map(|l| {
            let name = l.strip_prefix("    ")?;
            let end = name.find(|c: char| !c.is_ascii_alphanumeric())?;
            let name = &name[..end];
            name.starts_with(|c: char| c.is_ascii_uppercase())
                .then(|| kebab(name))
        })
        .collect();
    let (resolve, _) = host();
    let wit: BTreeSet<String> = resolve
        .types
        .iter()
        .find(|(_, t)| t.name.as_deref() == Some("link-error"))
        .map(|(_, t)| match &t.kind {
            TypeDefKind::Variant(v) => v.cases.iter().map(|c| c.name.clone()).collect(),
            other => panic!("link-error is a {other:?}"),
        })
        .unwrap();
    assert_eq!(code, wit, "LinkError (left) and link-error (right)");
}

/// `PeerMismatch` → `peer-mismatch`.
fn kebab(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars() {
        if c.is_ascii_uppercase() && !out.is_empty() {
            out.push('-');
        }
        out.push(c.to_ascii_lowercase());
    }
    out
}
