//! Reading a component's interfaces and checking them against the manifest.
//!
//! A component is self-describing: it carries the WIT of everything it
//! imports and exports. Packing compares that with the manifest's
//! `[interfaces]`, so the declaration and the code can never drift apart,
//! and checks that `[laws]` gives every exported function exactly one law.

use std::collections::BTreeMap;

use crate::{Error, Manifest};

/// The interface namespace every node provides.
pub const PLATFORM: &str = "noxerve:platform/";

/// The platform interfaces every service must export.
pub const REQUIRED_EXPORTS: [&str; 2] = ["lifecycle", "callables"];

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
    pub fn check(&self, manifest: &Manifest) -> Result<(), Error> {
        let mut problems = Vec::new();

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

        if problems.is_empty() {
            Ok(())
        } else {
            Err(Error::Undeclared(problems))
        }
    }
}

fn is_platform(name: &str) -> bool {
    name.starts_with(PLATFORM)
}
