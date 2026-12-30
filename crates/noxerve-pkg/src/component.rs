//! Reading a component's interfaces and checking them against the manifest.
//!
//! A component is self-describing: it carries the WIT of everything it
//! imports and exports. Packing compares that with the manifest's
//! `[interfaces]`, so the declaration and the code can never drift apart,
//! checks that `[laws]` gives every exported function exactly one law, and
//! that only a kernel-mode service imports a kernel interface.

use std::collections::BTreeMap;

use noxerve_version::ApiLevel;

use crate::{Error, Manifest, Mode};

/// The interface namespace every node provides.
pub const PLATFORM: &str = "noxerve:platform/";

/// The platform interfaces every service must export.
pub const REQUIRED_EXPORTS: [&str; 2] = ["lifecycle", "callables"];

/// The platform interface a service exports, next to its world, when its
/// manifest declares a hold that the runtime library assigns: the runtime
/// library tells the worker through it when it holds such a hold and when
/// it lost it.
pub const HOLDS_EXPORT: &str = "holds";

/// The platform interfaces of the user world, `service-worker`, that a
/// service may import.
pub const USER_IMPORTS: [&str; 6] = ["types", "group", "peer", "state", "hold", "log"];

/// The platform interfaces that API level 2's user world,
/// `service-worker@1.2.0`, imports beyond level 1's: values as elements,
/// and calls from async exports. A service imports them only if its
/// manifest's `min-level` is 2 or more.
pub const CALLS_IMPORTS: [&str; 2] = ["values", "call"];

/// The platform interfaces that only the kernel world, `kernel-worker`,
/// imports. A component imports them only if its manifest declares
/// `mode = "kernel"`, and its host links them only if its host program
/// granted it kernel mode.
pub const KERNEL_IMPORTS: [&str; 2] = ["dynamic", "manage"];

/// The custom section in which a service's code declares the laws of its
/// functions, as lines of a `[laws]` table. The SDK's
/// `#[noxerve::service]` writes it; packing reads it into the package's
/// manifest.
pub const LAWS_SECTION: &str = "noxerve:laws";

/// The `[laws]` lines the component's code declares, from every
/// [`LAWS_SECTION`] custom section of its core modules, in order. `None`
/// when its code declares no law.
pub fn declared_laws(wasm: &[u8]) -> Result<Option<String>, Error> {
    let mut laws: Option<String> = None;
    for payload in wasmparser::Parser::new(0).parse_all(wasm) {
        let payload = payload.map_err(|e| Error::Component(e.to_string()))?;
        if let wasmparser::Payload::CustomSection(section) = payload
            && section.name() == LAWS_SECTION
        {
            let text = std::str::from_utf8(section.data()).map_err(|_| {
                Error::Component(format!("the {LAWS_SECTION} custom section is not UTF-8"))
            })?;
            laws.get_or_insert_with(String::new).push_str(text);
        }
    }
    Ok(laws)
}

/// The interface's name inside `noxerve:platform`, without the version:
/// `noxerve:platform/dynamic@0.1.0` gives `dynamic`. `None` outside the
/// platform.
pub fn platform_interface(name: &str) -> Option<&str> {
    let rest = name.strip_prefix(PLATFORM)?;
    Some(rest.split_once('@').map_or(rest, |(n, _)| n))
}

/// The API level that `name`, an interface of the platform with its
/// version, belongs to: `noxerve:platform/log@0.1.0` gives level 1.
/// `None` outside the platform or without a version, `Some(None)` for a
/// version of the platform that is no level.
pub fn platform_level(name: &str) -> Option<Option<ApiLevel>> {
    let (_, version) = name.strip_prefix(PLATFORM)?.split_once('@')?;
    Some(ApiLevel::of_platform_version(version))
}

/// Whether `name` (`namespace:package/interface@version`) is a kernel
/// interface of the platform.
pub fn is_kernel_interface(name: &str) -> bool {
    platform_interface(name).is_some_and(|i| KERNEL_IMPORTS.contains(&i))
}

/// The interfaces a component imports and exports, by fully qualified name
/// (`namespace:package/interface@version`), sorted.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Interfaces {
    /// What the component needs from the node or from other services.
    pub imports: Vec<String>,
    /// What the component provides.
    pub exports: Vec<String>,
    /// Every function the component exports outside the platform, keyed
    /// as `[laws]` keys it (`interface#function`, or the function's own
    /// name when the world exports it directly), with the names of its
    /// parameters.
    pub functions: BTreeMap<String, Vec<String>>,
}

impl Interfaces {
    /// Reads the interfaces of a WebAssembly component.
    pub fn of_component(wasm: &[u8]) -> Result<Self, Error> {
        let decoded =
            wit_component::decode(wasm).map_err(|e| Error::Component(format!("{e:#}")))?;
        let wit_component::DecodedWasm::Component(resolve, world) = decoded else {
            return Err(Error::Component(
                "not a component (a WIT package was given)".into(),
            ));
        };
        let world = &resolve.worlds[world];
        let names =
            |items: &mut dyn Iterator<Item = (&wit_parser::WorldKey, &wit_parser::WorldItem)>| {
                let mut out: Vec<String> = items
                    .filter_map(|(key, item)| match item {
                        wit_parser::WorldItem::Interface { id, .. } => resolve.id_of(*id),
                        wit_parser::WorldItem::Function(_) => Some(resolve.name_world_key(key)),
                        wit_parser::WorldItem::Type { .. } => None,
                    })
                    .collect();
                out.sort();
                out.dedup();
                out
            };
        let mut functions = BTreeMap::new();
        let params = |f: &wit_parser::Function| -> Vec<String> {
            f.params.iter().map(|p| p.name.clone()).collect()
        };
        for (key, item) in &world.exports {
            match item {
                wit_parser::WorldItem::Interface { id, .. } => {
                    let Some(name) = resolve.id_of(*id) else {
                        continue;
                    };
                    if is_platform(&name) {
                        continue;
                    }
                    for (function, f) in &resolve.interfaces[*id].functions {
                        functions.insert(format!("{name}#{function}"), params(f));
                    }
                }
                wit_parser::WorldItem::Function(f) => {
                    functions.insert(resolve.name_world_key(key), params(f));
                }
                wit_parser::WorldItem::Type { .. } => {}
            }
        }
        Ok(Self {
            imports: names(&mut world.imports.iter()),
            exports: names(&mut world.exports.iter()),
            functions,
        })
    }

    /// Checks these interfaces against what the manifest declares.
    ///
    /// * The component must export the platform's `lifecycle` and `callables`.
    /// * Its own exports must be exactly `[interfaces].exports`.
    /// * Every import of another service must be in `[interfaces].imports`,
    ///   which doubles as the permission list.
    /// * Network sockets (`wasi:sockets`) need `[capabilities].network`.
    /// * Every exported function has a law in `[laws]`, every law names an
    ///   exported function, and an effect key names one of its parameters.
    /// * Every `[access]` entry but `*` names an exported function.
    /// * Every combiner combines with an exported function of two
    ///   parameters whose law is `read-only`, and every `[unchecked]`
    ///   entry names a combiner or an exported function the packer checks.
    /// * Every platform interface it imports or exports is of an API level
    ///   no higher than `[service] min-level`.
    /// * Platform imports are those of the user world, and the kernel
    ///   interfaces only with `[service] mode = "kernel"`; the platform
    ///   exports are `lifecycle` and `callables`, and `holds` exactly when
    ///   `[holds]` declares a hold with `assign = "runtime"`.
    pub fn check(&self, manifest: &Manifest) -> Result<(), Error> {
        let mut problems = Vec::new();

        for i in &self.imports {
            let Some(name) = platform_interface(i) else {
                continue;
            };
            if KERNEL_IMPORTS.contains(&name) {
                if manifest.service.mode != Mode::Kernel {
                    problems.push(format!(
                        "imports `{i}`, a kernel interface, without kernel mode; declare \
                         `mode = \"kernel\"` in [service], which its host must also grant"
                    ));
                }
            } else if CALLS_IMPORTS.contains(&name) {
                // They exist from level 2 on only: an older version names
                // no interface of the platform.
                let level = platform_level(i).flatten();
                if level.is_none_or(|l| l < ApiLevel::SECOND) {
                    problems.push(format!(
                        "imports `{i}`, which the platform offers from API level 2 on only"
                    ));
                }
            } else if !USER_IMPORTS.contains(&name) {
                problems.push(format!(
                    "imports `{i}`, which the platform's worlds do not offer"
                ));
            }
        }
        let min = manifest.service.min_level;
        for name in self.imports.iter().chain(&self.exports) {
            match platform_level(name) {
                Some(None) => problems.push(format!(
                    "uses `{name}`, a version of the platform that is no API level"
                )),
                Some(Some(level)) if level > min => problems.push(format!(
                    "uses `{name}`, which needs API level {level}; [service] min-level is {min}"
                )),
                _ => {}
            }
        }
        let assigned: Vec<&String> = manifest
            .holds
            .iter()
            .filter(|(_, h)| h.assign == crate::Assign::Runtime)
            .map(|(name, _)| name)
            .collect();
        for e in &self.exports {
            match platform_interface(e) {
                Some(name) if REQUIRED_EXPORTS.contains(&name) => {}
                Some(HOLDS_EXPORT) if !assigned.is_empty() => {}
                Some(HOLDS_EXPORT) => problems.push(format!(
                    "exports `{e}`, but [holds] declares no hold with assign = \"runtime\""
                )),
                Some(_) => problems.push(format!(
                    "exports `{e}`; a service exports only lifecycle, callables and holds \
                     of the platform"
                )),
                None => {}
            }
        }
        let holds_prefix = format!("{PLATFORM}{HOLDS_EXPORT}@");
        if !assigned.is_empty() && !self.exports.iter().any(|e| e.starts_with(&holds_prefix)) {
            problems.push(format!(
                "does not export {PLATFORM}{HOLDS_EXPORT}, which the runtime library calls \
                 for the assigned holds {}",
                assigned
                    .iter()
                    .map(|n| n.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }

        for required in REQUIRED_EXPORTS {
            let prefix = format!("{PLATFORM}{required}@");
            if !self.exports.iter().any(|e| e.starts_with(&prefix)) {
                problems.push(format!(
                    "does not export {PLATFORM}{required} (include the world noxerve:platform/service-worker)"
                ));
            }
        }

        let declared = &manifest.interfaces.exports;
        for e in self.exports.iter().filter(|e| !is_platform(e)) {
            if !declared.contains(e) {
                problems.push(format!(
                    "exports `{e}`, which [interfaces].exports does not declare"
                ));
            }
        }
        for d in declared {
            if !self.exports.contains(d) {
                problems.push(format!(
                    "[interfaces].exports declares `{d}`, which the component does not export"
                ));
            }
        }

        for i in &self.imports {
            if is_platform(i) {
                continue;
            }
            if i.starts_with("wasi:sockets/") {
                if manifest.capabilities.network.is_empty() {
                    problems.push(format!("imports `{i}`, which needs [capabilities].network"));
                }
            } else if !i.starts_with("wasi:") && !manifest.interfaces.imports.contains(i) {
                problems.push(format!(
                    "imports `{i}`, which [interfaces].imports does not declare"
                ));
            }
        }

        for (function, params) in &self.functions {
            match manifest.laws.get(function) {
                None => problems.push(format!(
                    "exports `{function}` without a law; declare it in [laws] as \
                     \"read-only\", \"idempotent\" or \"once\""
                )),
                Some(law) => {
                    if let Some(key) = &law.effect_key
                        && !params.contains(key)
                    {
                        problems.push(format!(
                            "[laws] `{function}` names effect-key `{key}`, which is not one \
                             of its parameters ({})",
                            params.join(", ")
                        ));
                    }
                }
            }
        }
        for function in manifest.laws.keys() {
            if !self.functions.contains_key(function) {
                problems.push(format!(
                    "[laws] declares `{function}`, which the component does not export"
                ));
            }
        }
        for function in manifest.access.keys() {
            if function != crate::ACCESS_DEFAULT && !self.functions.contains_key(function) {
                problems.push(format!(
                    "[access] names `{function}`, which the component does not export"
                ));
            }
        }
        crate::combiner::check_functions(manifest, &self.functions, &mut problems);

        if problems.is_empty() {
            Ok(())
        } else {
            Err(Error::Undeclared(problems))
        }
    }
}

/// The functions the component `wasm` imports of each interface it
/// imports, keyed by the interface's full name, in the order the import's
/// own type lists them. A component built from a module imports only the
/// functions the module calls, so these are what its code uses; an
/// interface imported for its types alone lists none, and a function the
/// world imports directly is keyed by its own name and lists itself. An
/// import named by `implements` is keyed by the interface it implements, so
/// two such imports of one interface list their functions together.
///
/// The WIT that decoding gives merges an interface the component both
/// imports and exports into one, with the functions of both, so these are
/// read from the type of each of the component's own imports instead. The
/// validator types them; the bodies of functions are not validated, and
/// packing never calls this.
pub fn import_functions(wasm: &[u8]) -> Result<BTreeMap<String, Vec<String>>, Error> {
    use wasmparser::component_types::ComponentEntityType;
    use wasmparser::{Payload, ValidPayload};
    let invalid = |e: wasmparser::BinaryReaderError| Error::Component(e.to_string());
    let mut validator = wasmparser::Validator::new_with_features(wasmparser::WasmFeatures::all());
    // How deep in the modules and components nested in the component the
    // validator is, and the names of the component's own imports, each with
    // the interface it is keyed by.
    let mut nested = 0usize;
    let mut imports = Vec::new();
    let mut types = None;
    for payload in wasmparser::Parser::new(0).parse_all(wasm) {
        let payload = payload.map_err(invalid)?;
        match validator.payload(&payload).map_err(invalid)? {
            ValidPayload::Ok | ValidPayload::Func(..) => {}
            ValidPayload::Parser(_) => nested += 1,
            ValidPayload::End(t) if nested == 0 => types = Some(t),
            ValidPayload::End(_) => nested -= 1,
        }
        if let Payload::ComponentImportSection(reader) = payload
            && nested == 0
        {
            for import in reader {
                let name = import.map_err(invalid)?.name;
                let interface = name
                    .full_implements()
                    .unwrap_or_else(|| name.full_name())
                    .into_owned();
                imports.push((name.name, interface));
            }
        }
    }
    let types = types.ok_or_else(|| Error::Component("the component has no end".into()))?;
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (name, interface) in imports {
        let Some(item) = types.component_item_for_import(name) else {
            continue;
        };
        let functions: Vec<String> = match item.ty {
            ComponentEntityType::Instance(id) => types[id]
                .exports
                .iter()
                .filter(|(_, e)| matches!(e.ty, ComponentEntityType::Func(_)))
                .map(|(f, _)| f.clone())
                .collect(),
            ComponentEntityType::Func(_) => vec![name.to_string()],
            _ => continue,
        };
        let list = out.entry(interface).or_default();
        for f in functions {
            if !list.contains(&f) {
                list.push(f);
            }
        }
    }
    Ok(out)
}

fn is_platform(name: &str) -> bool {
    name.starts_with(PLATFORM)
}
