//! What a graph shows of a service, read from its package and from nothing
//! else: the manifest, with the laws packing read from the component into
//! it, the interfaces the component exports, and those it imports with the
//! functions it imports of each, from the type of each of its imports. A
//! component imports only what its code calls, so the imports are the
//! features it uses. Reading runs no law check and checks no signature.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use noxerve_pkg::Who;
use noxerve_pkg::component::platform_interface;

use crate::Error;

/// One service, as its package declares it.
pub(crate) struct Service {
    /// The manifest, with every law.
    pub(crate) manifest: noxerve_pkg::Manifest,
    /// The interfaces it exports outside the platform, by name.
    pub(crate) exports: Vec<Export>,
    /// The platform interfaces it exports, by short name, sorted.
    pub(crate) platform_exports: Vec<String>,
    /// Every interface it imports, by full name, sorted.
    pub(crate) imports: Vec<Import>,
    /// Whether the package holds files under `assets/`.
    pub(crate) assets: bool,
}

/// An exported interface.
pub(crate) struct Export {
    /// Its full name, `namespace:package/interface@version`.
    pub(crate) name: String,
    /// Its functions, in the order its WIT declares them.
    pub(crate) functions: Vec<Function>,
}

/// An exported function.
pub(crate) struct Function {
    /// Its name, as the component model names it: `echo`,
    /// `[method]session.greet`.
    pub(crate) name: String,
    /// Its law, with its effect key.
    pub(crate) law: String,
    /// Whether `[unchecked]` leaves its law out of the checks of packing.
    pub(crate) unchecked: bool,
    /// Who may call it, from `[access]`.
    pub(crate) access: Vec<Who>,
}

/// An imported interface.
pub(crate) struct Import {
    /// Its full name.
    pub(crate) name: String,
    /// The functions the component imports of it, in the order its WIT
    /// declares them.
    pub(crate) functions: Vec<String>,
}

impl Service {
    /// The service of the package at `path`, or of the service directory
    /// at `path`, packed as `cargo noxerve pack` packs it but without the
    /// law checks.
    pub(crate) fn load(path: &Path) -> Result<Self, Error> {
        let scratch = tempfile::tempdir()?;
        let package = if path.is_dir() {
            noxerve_pkg::pack(path, scratch.path())?
        } else {
            path.to_path_buf()
        };
        let (info, wasm) = noxerve_pkg::inspect_component(&package)?;
        let import_functions = noxerve_pkg::component::import_functions(&wasm)?;
        Ok(Self::read(info, import_functions))
    }

    fn read(
        info: noxerve_pkg::Inspection,
        import_functions: BTreeMap<String, Vec<String>>,
    ) -> Self {
        let manifest = info.manifest;
        let exports = info
            .description
            .interfaces
            .iter()
            .map(|i| Export {
                name: i.name.clone(),
                functions: i
                    .functions
                    .iter()
                    .map(|f| {
                        let key = format!("{}#{}", i.name, f.name);
                        let law = match (&f.law, &f.effect_key) {
                            (Some(law), Some(k)) => format!("{law}, effect key {k}"),
                            (Some(law), None) => law.to_string(),
                            (None, _) => "no law".to_string(),
                        };
                        Function {
                            name: f.name.clone(),
                            law,
                            unchecked: manifest.unchecked.contains_key(&key),
                            access: manifest.access_of(Some(&i.name), &f.name),
                        }
                    })
                    .collect(),
            })
            .collect();
        let interfaces = info.interfaces;
        let mut platform_exports: Vec<String> = interfaces
            .exports
            .iter()
            .filter_map(|e| platform_interface(e).map(str::to_string))
            .collect();
        platform_exports.sort();
        platform_exports.dedup();
        let names: BTreeSet<&String> = interfaces
            .imports
            .iter()
            .chain(import_functions.keys())
            .collect();
        let imports = names
            .into_iter()
            .map(|name| Import {
                name: name.clone(),
                functions: import_functions.get(name).cloned().unwrap_or_default(),
            })
            .collect();
        Self {
            exports,
            platform_exports,
            imports,
            assets: info.files.iter().any(|f| f.starts_with("assets/")),
            manifest,
        }
    }

    /// Its id, `[service].id`.
    pub(crate) fn id(&self) -> &str {
        &self.manifest.service.id
    }

    /// The interfaces of other services it imports: those neither of the
    /// platform nor of WASI. `[interfaces].imports` declares each, and is
    /// its permission to call it.
    pub(crate) fn calls(&self) -> impl Iterator<Item = &Import> {
        self.imports
            .iter()
            .filter(|i| platform_interface(&i.name).is_none() && !i.name.starts_with("wasi:"))
    }

    /// Whether it imports the platform interface `short`, such as `dynamic`.
    pub(crate) fn imports_platform(&self, short: &str) -> bool {
        self.imports
            .iter()
            .any(|i| platform_interface(&i.name) == Some(short))
    }
}

/// A function's name as a graph shows it: `session.greet` for
/// `[method]session.greet`, `session (constructor)` for
/// `[constructor]session`, `store.open (static)` for `[static]store.open`.
pub(crate) fn function_name(name: &str) -> String {
    let Some((kind, rest)) = name.strip_prefix('[').and_then(|n| n.split_once(']')) else {
        return name.to_string();
    };
    if kind.contains("constructor") {
        format!("{rest} (constructor)")
    } else if kind.contains("static") {
        format!("{rest} (static)")
    } else {
        rest.to_string()
    }
}
