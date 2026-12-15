//! Reading a component's interfaces and checking them against the manifest.
//!
//! A component is self-describing: it carries the WIT of everything it
//! imports and exports. Packing compares that with the manifest's
//! `[interfaces]`, so the declaration and the code can never drift apart.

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
        Ok(Self {
            imports: names(&mut world.imports.iter()),
            exports: names(&mut world.exports.iter()),
        })
    }

    /// Checks these interfaces against what the manifest declares.
    ///
    /// * The component must export the platform's `lifecycle` and `callables`.
    /// * Its own exports must be exactly `[interfaces].exports`.
    /// * Every import of another service must be in `[interfaces].imports`,
    ///   which doubles as the permission list.
    /// * Network sockets (`wasi:sockets`) need `[capabilities].network`.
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
