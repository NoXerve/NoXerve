//! Tests of manifests: defaults, laws, access, holds and state.

use std::path::Path;

use super::*;

mod archives;
mod components;
mod imports;

const MANIFEST_TEXT: &str = r#"
[service]
id = "org.noxerve.hello"
name = "Hello"
version = "0.1.0"
world = "test:hello/service@0.1.0"

[interfaces]
exports = ["test:hello/greet@0.1.0"]

[state.greetings]
kind = "counter"

[state.rooms]
kind = "map"
key = "room-id"

[needs]
features = ["gpu"]
at-least = { ram-mb = 4096 }

[storage]
data = { size-mb = 16 }

[workers]
min = 2
replicas = 3

[laws]
"test:hello/greet@0.1.0#echo" = "read-only"
"test:hello/greet@0.1.0#[constructor]session" = { law = "once", effect-key = "name" }
"test:hello/greet@0.1.0#[method]session.greet" = "idempotent"
"#;

const TEST_WIT: &str = r#"
package test:hello@0.1.0;

interface greet {
    echo: func(text: string) -> string;
    resource session {
        constructor(name: string) -> result<session, string>;
        greet: func() -> string;
    }
}

interface other {
    ping: func();
}

world service {
    include noxerve:platform/service-worker@0.1.0;
    export greet;
}

world service-using-other {
    include service;
    import other;
}

world bare {
    export greet;
}

world kernel-service {
    include noxerve:platform/kernel-worker@0.1.0;
    export greet;
}

world holding-service {
    include service;
    export noxerve:platform/holds@0.1.0;
}

/// Shapes, colors and sessions.
interface rich {
    use noxerve:platform/types@0.1.0.{callable};

    /// Who answered.
    record info {
        worker: u64,
        peers: list<u64>,
        note: option<string>,
    }

    variant shape {
        none,
        circle(f64),
        named(string),
    }

    enum color { red, green }

    flags perms { read, write }

    type id = u32;

    /// Says who answered.
    whoami: func() -> info;
    paint: func(c: color, p: perms, s: shape) -> result<tuple<u8, s64>, string>;
    greeter: func(id: id) -> callable;
    take: func(cb: callable, data: list<u8>) -> result<_, string>;

    resource session {
        constructor(name: string);
        greet: func() -> string;
        merge: static func(a: borrow<session>, b: session) -> session;
    }
    open: func(name: string) -> result<session, string>;
}

world rich-service {
    include noxerve:platform/service-worker@0.1.0;
    export rich;
}
"#;

/// Builds a component for one of the worlds in `TEST_WIT`, against the
/// real platform WIT.
fn component(world: &str) -> Vec<u8> {
    component_with(world, &[])
}

/// Builds a component as [`component`] does, with `section` appended to its
/// core module.
fn component_with(world: &str, section: &[u8]) -> Vec<u8> {
    let mut resolve = wit_parser::Resolve::default();
    resolve
        .push_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../wit"))
        .unwrap();
    let pkg = resolve.push_str("test.wit", TEST_WIT).unwrap();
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
    module.extend_from_slice(section);
    wit_component::ComponentEncoder::default()
        .module(&module)
        .unwrap()
        .validate(true)
        .encode()
        .unwrap()
}

/// A custom section named `name` holding `data`, as a core module encodes
/// it.
fn custom_section(name: &str, data: &[u8]) -> Vec<u8> {
    fn leb128(mut n: usize, out: &mut Vec<u8>) {
        loop {
            let byte = (n & 0x7f) as u8;
            n >>= 7;
            if n == 0 {
                out.push(byte);
                return;
            }
            out.push(byte | 0x80);
        }
    }
    let mut body = Vec::new();
    leb128(name.len(), &mut body);
    body.extend_from_slice(name.as_bytes());
    body.extend_from_slice(data);
    let mut section = vec![0];
    leb128(body.len(), &mut section);
    section.extend(body);
    section
}

fn source(manifest: &str, world: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(MANIFEST), manifest).unwrap();
    std::fs::write(dir.path().join("service.wasm"), component(world)).unwrap();
    std::fs::create_dir_all(dir.path().join("assets/img")).unwrap();
    std::fs::write(dir.path().join("assets/img/logo.txt"), b"logo").unwrap();
    dir
}

#[test]
fn defaults_apply() {
    let m = Manifest::parse(MANIFEST_TEXT).unwrap();
    assert_eq!(m.service.component, "service.wasm");
    assert_eq!(m.limits.memory_mb, 64);
    assert!(!m.capabilities.process);
    assert_eq!(m.service.mode, Mode::User);
    assert_eq!(m.service.min_level, noxerve_version::ApiLevel::FIRST);
    assert_eq!(m.service.target_level, noxerve_version::ApiLevel::FIRST);
    assert_eq!(m.state["greetings"].kind, StateKind::Counter);
    assert_eq!(m.state["rooms"].key.as_deref(), Some("room-id"));
    assert_eq!(m.storage.data, Some(Space { size_mb: 16 }));
    assert_eq!(m.storage.cache, None);
    assert_eq!(m.needs.features, vec!["gpu"]);
    assert_eq!(m.needs.at_least["ram-mb"], 4096);
    assert_eq!(m.file_name().unwrap(), "org.noxerve.hello-0.1.0.nox");
    assert_eq!(
        m.law_of(Some("test:hello/greet@0.1.0"), "echo"),
        Some(&FunctionLaw::from(Law::ReadOnly))
    );
    assert_eq!(
        m.law_of(Some("test:hello/greet@0.1.0"), "[constructor]session"),
        Some(&FunctionLaw {
            law: Law::Once,
            effect_key: Some("name".into())
        })
    );
    assert_eq!(m.law_of(None, "echo"), None);
}

#[test]
fn laws_license_repeats() {
    assert!(Law::ReadOnly.may_repeat() && Law::Idempotent.may_repeat());
    assert!(!Law::Once.may_repeat());
    for law in Law::ALL {
        assert_eq!(law.as_str().parse::<Law>(), Ok(law));
    }
}

#[test]
fn rejects_bad_laws() {
    let base = "[service]\nid=\"a\"\nname=\"x\"\nversion=\"1\"\n\
                    [interfaces]\nexports=[\"example:x/api@1.0.0\"]\n[laws]\n";
    let ok = format!("{base}\"example:x/api@1.0.0#get\" = \"read-only\"\nping = \"once\"");
    Manifest::parse(&ok).unwrap();
    for (bad, why) in [
        (
            "\"example:x/api@1.0.0#get\" = \"sometimes\"",
            "unknown law `sometimes`",
        ),
        (
            "\"example:x/api@1.0.0#get\" = { law = \"once\", retries = 3 }",
            "unknown field",
        ),
        (
            "\"example:x/api@1.0.0#get\" = { effect-key = \"id\" }",
            "missing field `law`",
        ),
        (
            "\"example:y/api@1.0.0#get\" = \"once\"",
            "not in [interfaces].exports",
        ),
        ("\"example:x/api@1.0.0#\" = \"once\"", "names no function"),
        ("\"api.get\" = \"once\"", "interface#function"),
        (
            "\"example:x/api@1.0.0#put\" = { law = \"idempotent\", effect-key = \"id\" }",
            "only a `once` function",
        ),
    ] {
        let err = Manifest::parse(&format!("{base}{bad}"))
            .unwrap_err()
            .to_string();
        assert!(err.contains(why), "{bad}: {err}");
    }
}

#[test]
fn pack_refuses_functions_without_laws() {
    let out = tempfile::tempdir().unwrap();
    let line = "\"test:hello/greet@0.1.0#echo\" = \"read-only\"\n";
    let missing = MANIFEST_TEXT.replace(line, "");
    let err = pack(source(&missing, "service").path(), out.path()).unwrap_err();
    assert!(
        err.to_string()
            .contains("exports `test:hello/greet@0.1.0#echo` without a law"),
        "{err}"
    );

    let unknown = MANIFEST_TEXT.replace(
        line,
        &format!("{line}\"test:hello/greet@0.1.0#nope\" = \"once\"\n"),
    );
    let err = pack(source(&unknown, "service").path(), out.path()).unwrap_err();
    assert!(
        err.to_string().contains(
            "declares `test:hello/greet@0.1.0#nope`, which the component does not export"
        ),
        "{err}"
    );

    let wrong_key = MANIFEST_TEXT.replace("effect-key = \"name\"", "effect-key = \"order-id\"");
    let err = pack(source(&wrong_key, "service").path(), out.path()).unwrap_err();
    assert!(
        err.to_string().contains("not one of its parameters (name)"),
        "{err}"
    );
}

/// The laws of `MANIFEST_TEXT`, as the SDK writes them into the component.
const DECLARED_LAWS: &str = "\"test:hello/greet@0.1.0#echo\" = \"read-only\"\n\
    \"test:hello/greet@0.1.0#[constructor]session\" = { law = \"once\", effect-key = \"name\" }\n";
const DECLARED_LAWS_MORE: &str =
    "\"test:hello/greet@0.1.0#[method]session.greet\" = \"idempotent\"\n";

#[test]
fn pack_reads_the_laws_the_code_declares() {
    let out = tempfile::tempdir().unwrap();
    let (without, _) = MANIFEST_TEXT.split_once("[laws]").unwrap();
    let src = source(without, "service");
    // Two sections, as two `impl`s write them: their lines are joined.
    let mut sections = custom_section(component::LAWS_SECTION, DECLARED_LAWS.as_bytes());
    sections.extend(custom_section(
        component::LAWS_SECTION,
        DECLARED_LAWS_MORE.as_bytes(),
    ));
    std::fs::write(
        src.path().join("service.wasm"),
        component_with("service", &sections),
    )
    .unwrap();
    let package = pack(src.path(), out.path()).unwrap();
    let info = inspect(&package).unwrap();
    assert_eq!(
        info.manifest.laws,
        Manifest::parse(MANIFEST_TEXT).unwrap().laws
    );

    // A component without the section packs as before.
    assert_eq!(
        component::declared_laws(&component("service")).unwrap(),
        None
    );
}

#[test]
fn pack_refuses_laws_declared_twice() {
    let out = tempfile::tempdir().unwrap();
    let src = source(MANIFEST_TEXT, "service");
    std::fs::write(
        src.path().join("service.wasm"),
        component_with(
            "service",
            &custom_section(component::LAWS_SECTION, DECLARED_LAWS.as_bytes()),
        ),
    )
    .unwrap();
    let err = pack(src.path(), out.path()).unwrap_err().to_string();
    assert!(err.contains("declare each law in one place"), "{err}");
    for twice in [
        "test:hello/greet@0.1.0#echo",
        "test:hello/greet@0.1.0#[constructor]session",
    ] {
        assert!(err.contains(twice), "{err}");
    }
}

#[test]
fn access_names_who_may_call() {
    let base = "[service]\nid=\"a\"\nname=\"x\"\nversion=\"1\"\n\
                    [interfaces]\nexports=[\"example:x/api@1.0.0\"]\n[access]\n";
    let open = Manifest::parse(base).unwrap();
    assert_eq!(
        open.access_of(Some("example:x/api@1.0.0"), "get"),
        [Who::Anyone]
    );
    let m = Manifest::parse(&format!(
        "{base}\"*\" = [\"authenticated\"]\n\
             \"example:x/api@1.0.0#get\" = [\"anyone\"]\n\
             \"example:x/api@1.0.0#purge\" = [\"group:admins\", \"subject:root\"]\n\
             \"example:x/api@1.0.0#off\" = []\n\
             ping = [\"group:ops\"]"
    ))
    .unwrap();
    let api = Some("example:x/api@1.0.0");
    assert_eq!(m.access_of(api, "get"), [Who::Anyone]);
    assert_eq!(m.access_of(api, "put"), [Who::Authenticated]);
    assert_eq!(
        m.access_of(api, "purge"),
        [Who::Group("admins".into()), Who::Subject("root".into())]
    );
    assert!(m.access_of(api, "off").is_empty());
    assert_eq!(m.access_of(None, "ping"), [Who::Group("ops".into())]);

    let ops = ["ops".to_owned()];
    assert!(Who::Anyone.admits(None));
    assert!(!Who::Authenticated.admits(None));
    assert!(Who::Authenticated.admits(Some(("alice", &[]))));
    assert!(Who::Group("ops".into()).admits(Some(("alice", &ops))));
    assert!(!Who::Group("ops".into()).admits(Some(("alice", &[]))));
    assert!(Who::Subject("alice".into()).admits(Some(("alice", &[]))));
    assert!(!Who::Subject("bob".into()).admits(Some(("alice", &ops))));
    for who in ["anyone", "authenticated", "group:ops", "subject:alice"] {
        assert_eq!(who.parse::<Who>().unwrap().to_string(), who);
    }

    for (bad, why) in [
        (
            "\"example:x/api@1.0.0#get\" = [\"everyone\"]",
            "unknown caller",
        ),
        (
            "\"example:x/api@1.0.0#get\" = [\"group:\"]",
            "names no group",
        ),
        (
            "\"example:x/api@1.0.0#get\" = [\"subject:a b\"]",
            "names no subject",
        ),
        (
            "\"example:y/api@1.0.0#get\" = [\"anyone\"]",
            "not in [interfaces].exports",
        ),
        ("\"api.get\" = [\"anyone\"]", "interface#function"),
        ("\"example:x/api@1.0.0#get\" = \"anyone\"", "invalid type"),
    ] {
        let err = Manifest::parse(&format!("{base}{bad}"))
            .unwrap_err()
            .to_string();
        assert!(err.contains(why), "{bad}: {err}");
    }
}

#[test]
fn pack_refuses_access_to_unknown_functions() {
    let out = tempfile::tempdir().unwrap();
    let known = format!(
        "{MANIFEST_TEXT}\n[access]\n\"*\" = [\"authenticated\"]\n\
             \"test:hello/greet@0.1.0#echo\" = [\"anyone\"]\n"
    );
    pack(source(&known, "service").path(), out.path()).unwrap();
    let unknown =
        format!("{MANIFEST_TEXT}\n[access]\n\"test:hello/greet@0.1.0#nope\" = [\"anyone\"]\n");
    let err = pack(source(&unknown, "service").path(), out.path()).unwrap_err();
    assert!(
        err.to_string().contains(
            "[access] names `test:hello/greet@0.1.0#nope`, which the component does not export"
        ),
        "{err}"
    );
}

#[test]
fn rejects_bad_manifests() {
    let base = "[service]\nid=\"a\"\nname=\"x\"\nversion=\"1\"\n";
    for bad in [
        "[service]\nid=\"a b\"\nname=\"x\"\nversion=\"1\"".to_string(),
        format!("{base}component=\"../x.wasm\""),
        format!("{base}bogus=1"),
        format!("{base}[interfaces]\nexports=[\"not-an-interface\"]"),
        format!("{base}[interfaces]\nimports=[\"noxerve:platform/log@0.1.0\"]"),
        format!("{base}[state.Rooms]\nkind=\"map\""),
        format!("{base}[state.rooms]\nkind=\"spreadsheet\""),
        format!("{base}[state.rooms]\nkind=\"map\"\nreplicas=2"),
        format!("{base}[state]\nfiles={{kind=\"blob\",replicas=0}}"),
        format!("{base}[state]\nfiles={{kind=\"blob\",key=\"x\"}}"),
        format!("{base}[storage]\ndata={{size-mb=0}}"),
        format!("{base}[storage]\nhome={{size-mb=1}}"),
        format!("{base}[capabilities]\nstorage=true"),
        format!("{base}[holds.Leader]\n"),
        format!("{base}[holds.leader]\nvoters=4"),
        format!("{base}[holds.leader]\nvoters=0"),
        format!("{base}[holds.leader]\nlend=true"),
        format!("{base}[holds.leader]\nscope=\"machine\"\nassign=\"runtime\"\nlend=true"),
        format!("{base}[holds.leader]\nscope=\"cluster\""),
        format!("{base}[holds.leader]\nfaults=\"byzantine\""),
        format!("{base}[holds.leader]\nper-key=true"),
        format!("{base}[holds.leader]\nfences=[\"jobs\"]"),
        format!("{base}[holds.rooms]\n[state.rooms]\nkind=\"map\""),
        format!("{base}min-level=0"),
        format!("{base}min-level=3\ntarget-level=2"),
    ] {
        assert!(Manifest::parse(&bad).is_err(), "accepted:\n{bad}");
    }
}

/// A service id names folders on every node, so it is one lowercase path
/// segment that means one file on every system.
#[test]
fn service_ids_are_names_for_every_file_system() {
    let manifest = |id: &str| format!("[service]\nid=\"{id}\"\nname=\"x\"\nversion=\"1\"\n");
    for bad in [
        "",
        "Org.Example.Shop",
        "con",
        "nul.txt",
        "com0",
        "lpt0.txt",
        "a.",
        ".",
        "..",
        "a/b",
    ] {
        assert!(Manifest::parse(&manifest(bad)).is_err(), "accepted {bad:?}");
    }
    for good in ["org.example.shop", "a", "x-1_y", "console"] {
        Manifest::parse(&manifest(good)).unwrap();
    }
}

/// `target-level` defaults to `min-level`, so `min-level` alone may name
/// a level above the first.
#[test]
fn target_level_defaults_to_min_level() {
    use noxerve_version::ApiLevel;
    let base = "[service]\nid=\"a\"\nname=\"x\"\nversion=\"1\"\n";
    let level = |n| ApiLevel::new(n).unwrap();
    let m = Manifest::parse(&format!("{base}min-level=2")).unwrap();
    assert_eq!(
        (m.service.min_level, m.service.target_level),
        (level(2), level(2))
    );
    let m = Manifest::parse(&format!("{base}min-level=2\ntarget-level=3")).unwrap();
    assert_eq!(m.service.target_level, level(3));
    let m = Manifest::parse(&format!("{base}target-level=3")).unwrap();
    assert_eq!(
        (m.service.min_level, m.service.target_level),
        (ApiLevel::FIRST, level(3))
    );
}

#[test]
fn holds_parse() {
    let base = "[service]\nid=\"a\"\nname=\"x\"\nversion=\"1\"\n";
    let m = Manifest::parse(&format!(
        "{base}[holds.leader]\n[holds.turn]\nscope = \"machine\"\nvoters = 3\nlend = true\n\
             [holds.scheduler]\nassign = \"runtime\"\nfaults = \"crash\"\n"
    ))
    .unwrap();
    assert_eq!(m.holds["leader"], Hold::default());
    assert_eq!(m.holds["leader"].scope, HoldScope::Group);
    assert_eq!(m.holds["turn"].scope, HoldScope::Machine);
    assert_eq!(m.holds["turn"].voters, Some(3));
    assert!(m.holds["turn"].lend);
    assert_eq!(m.holds["scheduler"].assign, Assign::Runtime);
    assert_eq!(m.holds["scheduler"].faults, Faults::Crash);
}

/// A service exports `holds` exactly when it declares an assigned
/// hold, and imports `hold` as any other user import.
#[test]
fn assigned_holds_need_the_holds_export() {
    let out = tempfile::tempdir().unwrap();
    let assigned = format!("{MANIFEST_TEXT}\n[holds.scheduler]\nassign = \"runtime\"\n");
    let contended = format!("{MANIFEST_TEXT}\n[holds.scheduler]\n");
    pack(source(&assigned, "holding-service").path(), out.path()).unwrap();
    pack(source(&contended, "service").path(), out.path()).unwrap();
    let err = pack(source(&assigned, "service").path(), out.path()).unwrap_err();
    assert!(
        err.to_string()
            .contains("does not export noxerve:platform/holds, which the runtime library calls for the assigned holds scheduler"),
        "{err}"
    );
    let err = pack(source(&contended, "holding-service").path(), out.path()).unwrap_err();
    assert!(
        err.to_string().contains("declares no hold with assign"),
        "{err}"
    );
}

#[test]
fn accepts_blob_state_with_replicas() {
    let base = "[service]\nid=\"a\"\nname=\"x\"\nversion=\"1\"\n";
    let m = Manifest::parse(&format!(
        "{base}[state]\nfiles = {{ kind = \"blob\", replicas = 3 }}\nmedia = {{ kind = \"blob\" }}"
    ))
    .unwrap();
    assert_eq!(m.state["files"].kind, StateKind::Blob);
    assert_eq!(m.state["files"].replicas, Some(3));
    assert_eq!(m.state["media"].replicas, None);
}

/// Writes a package without checking it, as a tampered one would be.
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
