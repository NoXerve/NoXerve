//! Tests of reading and describing components, and of checking them
//! against their manifest.

use super::*;

#[test]
fn reads_component_interfaces() {
    let i = ComponentInterfaces::of_component(&component("service")).unwrap();
    assert!(i.exports.contains(&"test:hello/greet@0.1.0".to_string()));
    assert!(
        i.exports
            .contains(&"noxerve:platform/lifecycle@0.1.0".to_string())
    );
    assert!(
        i.imports
            .contains(&"noxerve:platform/group@0.1.0".to_string())
    );
}

#[test]
fn pack_refuses_what_the_manifest_does_not_declare() {
    let out = tempfile::tempdir().unwrap();
    let no_exports = MANIFEST_TEXT.replace("exports = [\"test:hello/greet@0.1.0\"]", "");
    let no_exports = &no_exports[..no_exports.find("[laws]").unwrap()];
    let err = pack(source(no_exports, "service").path(), out.path()).unwrap_err();
    assert!(err.to_string().contains("does not declare"), "{err}");

    let err = pack(
        source(MANIFEST_TEXT, "service-using-other").path(),
        out.path(),
    )
    .unwrap_err();
    assert!(err.to_string().contains("test:hello/other@0.1.0"), "{err}");

    let with_import = MANIFEST_TEXT.replace(
        "[interfaces]",
        "[interfaces]\nimports = [\"test:hello/other@0.1.0\"]",
    );
    pack(
        source(&with_import, "service-using-other").path(),
        out.path(),
    )
    .unwrap();

    let err = pack(source(MANIFEST_TEXT, "bare").path(), out.path()).unwrap_err();
    assert!(err.to_string().contains("service-worker"), "{err}");
}

/// A component of level 2's user world, which imports `values` and
/// `call`.
fn level_two_component() -> Vec<u8> {
    let wit = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../wit");
    let mut resolve = wit_parser::Resolve::default();
    resolve.push_dir(&wit).unwrap();
    resolve.push_dir(wit.join("level-2")).unwrap();
    let pkg = resolve
        .push_str(
            "calls.wit",
            "package test:calls@0.1.0;\nworld calls {\n    \
             include noxerve:platform/service-worker@1.2.0;\n}\n",
        )
        .unwrap();
    let world = resolve.select_world(&[pkg], Some("calls")).unwrap();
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

#[test]
fn a_package_below_level_two_cannot_import_call() {
    let i = ComponentInterfaces::of_component(&level_two_component()).unwrap();
    assert!(
        i.imports
            .contains(&"noxerve:platform/call@1.2.0".to_string())
    );
    assert!(
        i.exports
            .contains(&"noxerve:platform/lifecycle@1.2.0".to_string())
    );
    let manifest = "[service]\nid = \"org.example.calls\"\nname = \"Calls\"\n\
                    version = \"0.1.0\"\nworld = \"test:calls/calls@0.1.0\"\n\
                    [interfaces]\nexports = []\nimports = []\n";
    let err = i
        .check(&Manifest::parse(manifest).unwrap())
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("`noxerve:platform/call@1.2.0`, which needs API level 2"),
        "{err}"
    );
    assert!(err.contains("min-level is 1"), "{err}");
    let raised = manifest.replace(
        "version = \"0.1.0\"\n",
        "version = \"0.1.0\"\nmin-level = 2\n",
    );
    i.check(&Manifest::parse(&raised).unwrap()).unwrap();
    // `call` and `values` exist at level 2 only: a version of level 1
    // names nothing the platform offers.
    let mut older = i.clone();
    for name in &mut older.imports {
        for at in ["call", "values"] {
            if *name == format!("noxerve:platform/{at}@1.2.0") {
                *name = format!("noxerve:platform/{at}@0.1.0");
            }
        }
    }
    let err = older
        .check(&Manifest::parse(&raised).unwrap())
        .unwrap_err()
        .to_string();
    for at in ["call", "values"] {
        assert!(
            err.contains(&format!(
                "imports `noxerve:platform/{at}@0.1.0`, which the platform offers from API level 2 on only"
            )),
            "{err}"
        );
    }
}

#[test]
fn pack_refuses_imports_above_min_level() {
    let m = Manifest::parse(MANIFEST_TEXT).unwrap();
    let today = ComponentInterfaces::of_component(&component("service")).unwrap();
    today.check(&m).unwrap();
    // The same component, as if built against another version of the
    // platform.
    let at = |version: &str| {
        let mut i = today.clone();
        for name in i.imports.iter_mut().chain(i.exports.iter_mut()) {
            if name.starts_with(component::PLATFORM) {
                let new = name.replace("@0.1.0", &format!("@{version}"));
                *name = new;
            }
        }
        i
    };
    let err = at("1.2.0").check(&m).unwrap_err().to_string();
    assert!(err.contains("needs API level 2"), "{err}");
    let raised = MANIFEST_TEXT.replace(
        "version = \"0.1.0\"\n",
        "version = \"0.1.0\"\nmin-level = 2\ntarget-level = 2\n",
    );
    at("1.2.0")
        .check(&Manifest::parse(&raised).unwrap())
        .unwrap();
    at("1.1.0").check(&m).unwrap();
    let err = at("1.0.0").check(&m).unwrap_err().to_string();
    assert!(err.contains("no API level"), "{err}");
}

#[test]
fn only_kernel_mode_imports_kernel_interfaces() {
    let out = tempfile::tempdir().unwrap();
    let i = ComponentInterfaces::of_component(&component("kernel-service")).unwrap();
    for k in component::KERNEL_IMPORTS {
        assert!(
            i.imports.contains(&format!("noxerve:platform/{k}@0.1.0")),
            "{k} in {:?}",
            i.imports
        );
    }

    // In user mode, the default, packing refuses it and names each
    // kernel interface.
    let err = pack(source(MANIFEST_TEXT, "kernel-service").path(), out.path()).unwrap_err();
    for k in component::KERNEL_IMPORTS {
        assert!(
            err.to_string().contains(&format!(
                "imports `noxerve:platform/{k}@0.1.0`, a kernel interface, without kernel mode"
            )),
            "{err}"
        );
    }

    // Declared, it packs, and reads back in kernel mode.
    let kernel = MANIFEST_TEXT.replace(
        "world = \"test:hello/service@0.1.0\"",
        "world = \"test:hello/kernel-service@0.1.0\"\nmode = \"kernel\"",
    );
    let pkg = pack(source(&kernel, "kernel-service").path(), out.path()).unwrap();
    let info = inspect(&pkg).unwrap();
    assert_eq!(info.manifest.service.mode, Mode::Kernel);
    assert_eq!(info.description.mode, Some(Mode::Kernel));

    // A user-mode component may still run in a kernel-mode package.
    pack(source(&kernel, "service").path(), out.path()).unwrap();

    // A package whose manifest was changed after packing is refused
    // when read, so a host never installs it.
    let tampered = out.path().join("tampered.nox");
    write_package(
        &tampered,
        &[
            (MANIFEST, MANIFEST_TEXT.as_bytes().to_vec()),
            ("service.wasm", component("kernel-service")),
        ],
    );
    let err = inspect(&tampered).unwrap_err();
    assert!(err.to_string().contains("a kernel interface"), "{err}");
    let dest = tempfile::tempdir().unwrap();
    assert!(unpack(&tampered, dest.path()).is_err());
}

#[test]
fn modes_parse() {
    let base = "[service]\nid=\"a\"\nname=\"x\"\nversion=\"1\"\n";
    assert_eq!(Manifest::parse(base).unwrap().service.mode, Mode::User);
    for (text, mode) in [("user", Mode::User), ("kernel", Mode::Kernel)] {
        let m = Manifest::parse(&format!("{base}mode = \"{text}\"\n")).unwrap();
        assert_eq!(m.service.mode, mode);
        assert_eq!(mode.as_str(), text);
    }
    assert!(Manifest::parse(&format!("{base}mode = \"root\"\n")).is_err());
    // Kernel mode is a mode, not a capability.
    assert!(Manifest::parse(&format!("{base}[capabilities]\nadmin = true\n")).is_err());
}

/// The kernel interfaces are exactly what the kernel world imports
/// beyond the user world, and the user imports what the user world
/// imports.
#[test]
fn kernel_interfaces_match_the_wit() {
    let mut resolve = wit_parser::Resolve::default();
    let (pkg, _) = resolve
        .push_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../wit"))
        .unwrap();
    let imports = |world: &str| -> std::collections::BTreeSet<String> {
        let w = resolve.select_world(&[pkg], Some(world)).unwrap();
        resolve.worlds[w]
            .imports
            .values()
            .filter_map(|item| match item {
                wit_parser::WorldItem::Interface { id, .. } => resolve.id_of(*id),
                _ => None,
            })
            .map(|n| component::platform_interface(&n).unwrap().to_string())
            .collect()
    };
    let user = imports("service-worker");
    let kernel = imports("kernel-worker");
    let expected_user: std::collections::BTreeSet<String> = component::USER_IMPORTS
        .iter()
        .map(|s| s.to_string())
        .collect();
    assert_eq!(user, expected_user);
    let only_kernel: std::collections::BTreeSet<String> =
        kernel.difference(&user).cloned().collect();
    let expected_kernel: std::collections::BTreeSet<String> = component::KERNEL_IMPORTS
        .iter()
        .map(|s| s.to_string())
        .collect();
    assert_eq!(only_kernel, expected_kernel);
    assert!(component::is_kernel_interface(
        "noxerve:platform/dynamic@0.1.0"
    ));
    assert!(!component::is_kernel_interface(
        "noxerve:platform/peer@0.1.0"
    ));
    assert!(!component::is_kernel_interface("example:x/dynamic@0.1.0"));

    // At level 2 the user world imports its interfaces too, and the
    // kernel world adds the same kernel interfaces.
    let wit = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../wit");
    let mut resolve = wit_parser::Resolve::default();
    resolve.push_dir(&wit).unwrap();
    let (two, _) = resolve.push_dir(wit.join("level-2")).unwrap();
    let imports = |world: &str| -> std::collections::BTreeSet<String> {
        let w = resolve.select_world(&[two], Some(world)).unwrap();
        resolve.worlds[w]
            .imports
            .values()
            .filter_map(|item| match item {
                wit_parser::WorldItem::Interface { id, .. } => resolve.id_of(*id),
                _ => None,
            })
            .map(|n| component::platform_interface(&n).unwrap().to_string())
            .collect()
    };
    let user_two = imports("service-worker");
    let added: std::collections::BTreeSet<String> = user_two.difference(&user).cloned().collect();
    let expected_calls: std::collections::BTreeSet<String> = component::CALLS_IMPORTS
        .iter()
        .map(|s| s.to_string())
        .collect();
    assert_eq!(added, expected_calls);
    assert!(user.is_subset(&user_two));
    let kernel_two = imports("kernel-worker");
    let only_kernel: std::collections::BTreeSet<String> =
        kernel_two.difference(&user_two).cloned().collect();
    assert_eq!(only_kernel, expected_kernel);
}

#[test]
fn describes_a_component() {
    use describe::{Ty, TypeKind};
    let manifest = Manifest::parse(
        "[service]\nid = \"org.example.rich\"\nname = \"Rich\"\nversion = \"2.0.0\"\n\
             [interfaces]\nexports = [\"test:hello/rich@0.1.0\"]\n[laws]\n\
             \"test:hello/rich@0.1.0#whoami\" = \"read-only\"\n\
             \"test:hello/rich@0.1.0#take\" = { law = \"once\", effect-key = \"data\" }\n",
    )
    .unwrap();
    let d = Description::of_component(&component("rich-service"), &manifest, "abc").unwrap();
    assert_eq!(
        (d.service.as_str(), d.version.as_str(), d.digest.as_str()),
        ("org.example.rich", "2.0.0", "abc")
    );
    assert_eq!(d.mode, Some(Mode::User));
    assert_eq!(d.interfaces.len(), 1, "the platform is left out");
    let rich = &d.interfaces[0];
    assert_eq!(rich.name, "test:hello/rich@0.1.0");
    assert_eq!(rich.short_name(), "rich");
    // Doc comments travel only in components that embed them.
    assert!(rich.wit.contains("interface rich {"), "{}", rich.wit);
    assert!(rich.wit.contains("record info {"), "{}", rich.wit);

    let (_, whoami) = d.function("rich.whoami").unwrap();
    assert_eq!(whoami.law, Some(Law::ReadOnly));
    assert_eq!(whoami.params, Some(vec![]));
    let info = "test:hello/rich@0.1.0#info";
    assert_eq!(whoami.result, Some(Ty::Named(info.into())));
    assert_eq!(
        d.types[info].kind,
        TypeKind::Record(vec![
            ("worker".into(), Ty::U64),
            ("peers".into(), Ty::List(Box::new(Ty::U64))),
            ("note".into(), Ty::Option(Box::new(Ty::String))),
        ])
    );

    // By the interface's full name too.
    let (_, paint) = d.function("test:hello/rich@0.1.0.paint").unwrap();
    assert_eq!(paint.law, None);
    let params = paint.params.as_ref().unwrap();
    assert_eq!(
        params.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(),
        ["c", "p", "s"]
    );
    assert_eq!(
        d.types["test:hello/rich@0.1.0#color"].kind,
        TypeKind::Enum(vec!["red".into(), "green".into()])
    );
    assert_eq!(
        d.types["test:hello/rich@0.1.0#perms"].kind,
        TypeKind::Flags(vec!["read".into(), "write".into()])
    );
    assert_eq!(
        d.types["test:hello/rich@0.1.0#shape"].kind,
        TypeKind::Variant(vec![
            ("none".into(), None),
            ("circle".into(), Some(Ty::F64)),
            ("named".into(), Some(Ty::String)),
        ])
    );
    assert_eq!(
        paint.result,
        Some(Ty::Result(
            Some(Box::new(Ty::Tuple(vec![Ty::U8, Ty::S64]))),
            Some(Box::new(Ty::String))
        ))
    );

    // The platform's callable is its own kind; an alias is kept.
    let (_, greeter) = d.function("rich.greeter").unwrap();
    assert_eq!(greeter.result, Some(Ty::Callable));
    assert_eq!(
        greeter.params.as_ref().unwrap()[0].ty,
        Ty::Named("test:hello/rich@0.1.0#id".into())
    );
    assert_eq!(
        d.types["test:hello/rich@0.1.0#id"].kind,
        TypeKind::Alias(Ty::U32)
    );
    let (_, take) = d.function("rich.take").unwrap();
    assert_eq!(take.law, Some(Law::Once));
    assert_eq!(take.effect_key.as_deref(), Some("data"));
    assert_eq!(take.params.as_ref().unwrap()[0].ty, Ty::Callable);
    assert_eq!(
        take.result,
        Some(Ty::Result(None, Some(Box::new(Ty::String))))
    );

    // Resources: the type, and its functions by their Component Model
    // names.
    let session = "test:hello/rich@0.1.0#session";
    assert_eq!(d.types[session].kind, TypeKind::Resource);
    let (_, ctor) = d.function("rich.[constructor]session").unwrap();
    assert_eq!(ctor.result, Some(Ty::Own(session.into())));
    let (_, greet) = d.function("rich.[method]session.greet").unwrap();
    assert_eq!(
        greet.params.as_ref().unwrap()[0].ty,
        Ty::Borrow(session.into())
    );
    let (_, merge) = d.function("rich.[static]session.merge").unwrap();
    assert_eq!(
        merge
            .params
            .as_ref()
            .unwrap()
            .iter()
            .map(|p| p.ty.clone())
            .collect::<Vec<_>>(),
        [Ty::Borrow(session.into()), Ty::Own(session.into())]
    );
    let (_, open) = d.function("rich.open").unwrap();
    assert_eq!(
        open.result,
        Some(Ty::Result(
            Some(Box::new(Ty::Own(session.into()))),
            Some(Box::new(Ty::String))
        ))
    );
    assert!(d.function("rich.nope").is_none());
    assert!(d.function("other.whoami").is_none());

    // The value form reads back as the same description.
    let value = d.to_value();
    assert_eq!(Description::from_value(&value).unwrap(), d);
    // And survives the NoxDataType encoding.
    let payload = noxerve_datatype::Payload::<()>::encode(&value, vec![]).unwrap();
    assert_eq!(payload.decode().unwrap(), value);
}

#[test]
fn describes_a_program_s_functions() {
    let d = Description::of_functions(
        "org.example.program",
        "d1",
        &[
            ("manage.status".into(), Law::ReadOnly),
            ("manage.rollback".into(), Law::Once),
            ("ping".into(), Law::Idempotent),
        ],
    );
    assert_eq!(d.mode, None);
    let (_, status) = d.function("manage.status").unwrap();
    assert_eq!((status.law, &status.params), (Some(Law::ReadOnly), &None));
    assert_eq!(Description::from_value(&d.to_value()).unwrap(), d);
    assert!(Description::from_value(&noxerve_datatype::Value::Null).is_err());
}
