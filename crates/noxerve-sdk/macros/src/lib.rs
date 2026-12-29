//! The `#[service]` and `#[laws]` macros of the NoXerve SDK. Use them
//! through the SDK, as `#[noxerve::service]` and `#[noxerve::laws(...)]`; this crate
//! exists only because procedural macros must live in a crate of their own.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use proc_macro::{Delimiter, TokenStream, TokenTree};

/// The platform interfaces a service may import, with their versions:
/// those of level 2's user world, `service-worker@1.2.0`, which keeps
/// level 1's, and the kernel interfaces of `kernel-worker`. The service's
/// bindings use the SDK's types for those its world imports, so values
/// pass between the two without conversion.
const PLATFORM_IMPORTS: [(&str, &str); 10] = [
    ("types", PLATFORM_VERSION),
    ("group", PLATFORM_VERSION),
    ("peer", PLATFORM_VERSION),
    ("state", PLATFORM_VERSION),
    ("hold", PLATFORM_VERSION),
    ("log", PLATFORM_VERSION),
    ("dynamic", PLATFORM_VERSION),
    ("manage", PLATFORM_VERSION),
    ("values", LEVEL_TWO),
    ("call", LEVEL_TWO),
];

/// The version of level 1's `noxerve:platform` interfaces, which level 2
/// keeps.
const PLATFORM_VERSION: &str = "0.1.0";

/// The version of level 2's `noxerve:platform`, whose world a service
/// built with this SDK includes: the SDK builds level 2 only.
const LEVEL_TWO: &str = "1.2.0";

mod interface;
mod marks;
mod service;
mod values;
mod wit;

/// Declares a service: on its struct, and on the `impl` of its functions.
///
/// ```ignore
/// #[noxerve::service]
/// struct Pi;
///
/// #[noxerve::service]
/// impl Pi {
///     /// How many of a chunk's points fall inside the quarter circle.
///     pub fn hits(&self, chunk: u64) -> u64 { /* .. */ }
/// }
/// ```
///
/// **On the struct**, the attribute:
///
/// 1. generates bindings for the service's world, which must include
///    level 2's `noxerve:platform/service-worker@1.2.0`, from the platform
///    WIT shipped with the SDK and the service's own `wit/` directory; the
///    manifest declares `min-level = 2`, since the SDK builds level 2
///    only. The platform imports
///    map to the SDK's types (`noxerve::Payload`, `noxerve::Callable`, ...);
///    the service's own interfaces are generated under `exports::...` and
///    in the crate root, as `wit_bindgen::generate!` does;
/// 2. implements the platform's `lifecycle` export with the type's
///    `noxerve::Service` implementation and the `callables` export with the
///    SDK's callables registry;
/// 3. if the world exports `noxerve:platform/holds`, for the holds the
///    runtime library assigns, implements it with the type's
///    `noxerve::interim::Holds` implementation;
/// 4. exports the type as the component's implementation.
///
/// It reads `world` from the `[service]` table of the crate's
/// `manifest.toml`, unless `#[noxerve::service(world = "..")]` names it. The
/// struct has no fields: state, holds and imports are declared in the
/// manifest. A struct whose manifest keeps a `[laws]` table also gets
/// `state(name)` and `holding(name, key)`, which open declared state and
/// holds with every operation, since its functions have no grade.
///
/// **On the `impl`**, the attribute implements an exported interface with
/// the `impl`'s `pub` functions. Each states its law by its receiver. A
/// function that takes `&self` reads, and one that takes `&mut self`
/// changes something, and NoXerve runs each of its calls at most once
/// today, with exactly once by default planned. Until then, a function
/// that takes `&mut self` and is marked `#[once(key = <parameter>)]` runs
/// once for each value of that parameter, its effect key, while the
/// key's record is kept. The laws go into the component, in a custom
/// section that `cargo noxerve pack` reads into the package's manifest, as
/// `read-only`, `once`, or `once` with its `effect-key`; the manifest then
/// has no `[laws]` table. Each function's `self` opens declared state with
/// `self.state(name)`, which only a function that changes may write. The
/// view's primitives, `state`, `invoke` and `manage`, are methods of the
/// trait `noxerve::View`, which the attribute brings into scope, so every
/// name on `self` is the service's, and a function of any name keeps it in
/// the interface. A function may be `async`, and is
/// then an `async func` of the interface, which may wait on the calls it
/// makes, and one instance runs several of its calls at once. Functions
/// marked `#[start]` and `#[stop]` are the `lifecycle` hooks, which take
/// `&self`, since every worker runs them. `start` reads and may wait, and
/// the calls it makes, which have no deadline to inherit, each give
/// `.within(d)`, and `stop` does not wait.
///
/// The interface is the service's own, written from the `impl`: its
/// functions, parameters, results and doc comments, in the package of the
/// service's world, under the name `[interfaces].exports` lists in that
/// package (`#[noxerve::service(interface = "..")]` picks one of several).
/// The attribute checks that `wit/<interface>.wit` is the WIT it writes,
/// and `NOXERVE_WIT=write cargo build` writes it. An interface that several
/// services share is written in WIT instead, and
/// `#[noxerve::service(wit = "example:shop/cart@1.0.0")]` checks the `impl`
/// against it.
///
/// A service whose manifest keeps a `[laws]` table implements the
/// interface's `Guest` trait by hand instead. The attribute on its struct
/// then checks that every exported function has exactly one law there, and
/// generates a handle typed by the law for every plain function of an
/// exported interface, `functions::<interface>::<FUNCTION>`, for calls to
/// other workers.
#[proc_macro_attribute]
pub fn service(args: TokenStream, item: TokenStream) -> TokenStream {
    service::expand(args.into(), item.into()).into()
}

/// A service's manifest and world, as the attribute reads them.
struct ServiceWorld {
    /// The service's directory, which holds `manifest.toml` and `wit/`.
    dir: PathBuf,
    /// The path of `manifest.toml`.
    manifest_path: PathBuf,
    /// Its contents.
    manifest: toml::Table,
    /// The platform WIT shipped with the SDK.
    platform_wit: PathBuf,
    /// The world's name.
    world: String,
    /// What the world imports and exports.
    items: WorldItems,
}

/// The service's directory: the nearest directory, from the file the
/// attribute is in up to its crate's directory, that holds a
/// `manifest.toml`; the crate's directory if none does.
fn service_dir() -> Result<PathBuf, String> {
    let crate_dir = PathBuf::from(
        std::env::var("CARGO_MANIFEST_DIR").map_err(|_| "CARGO_MANIFEST_DIR is not set")?,
    );
    let canonical = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    let stop = canonical(&crate_dir);
    if let Some(source) = proc_macro::Span::call_site().local_file() {
        let source = canonical(&source);
        let mut dir = source.parent();
        while let Some(d) = dir {
            if d.join("manifest.toml").is_file() {
                return Ok(d.to_path_buf());
            }
            if d == stop {
                break;
            }
            dir = d.parent();
        }
    }
    Ok(crate_dir)
}

/// The service's directory, its manifest's path and contents, and the
/// world the manifest names, or `world`.
fn manifest_and_world(
    world: Option<String>,
) -> Result<(PathBuf, PathBuf, toml::Table, String), String> {
    let crate_dir = service_dir()?;
    let manifest_path = crate_dir.join("manifest.toml");
    let text = std::fs::read_to_string(&manifest_path).map_err(|e| {
        format!(
            "cannot read {}: {e}; a service declares its world there",
            manifest_path.display()
        )
    })?;
    let manifest: toml::Table = text
        .parse()
        .map_err(|e| format!("{}: {e}", manifest_path.display()))?;
    let world = match world {
        Some(world) => world,
        None => manifest_world(&manifest).ok_or_else(|| {
            format!(
                "{} has no `world` in its [service] table; name the world instead: \
                 `#[noxerve::service(world = \"package:name/world\")]`",
                manifest_path.display()
            )
        })?,
    };
    Ok((crate_dir, manifest_path, manifest, world))
}

/// The platform WIT shipped with the SDK: level 1's package, and level
/// 2's in `level-2/`.
fn platform_wit() -> PathBuf {
    let platform_wit = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../wit");
    platform_wit.canonicalize().unwrap_or(platform_wit)
}

/// The packages of the platform WIT, level 1's and level 2's, in a
/// `Resolve` that a service's own WIT is then pushed onto.
fn platform_resolve(platform: &Path) -> Result<wit_parser::Resolve, String> {
    let mut resolve = wit_parser::Resolve::default();
    for dir in [platform.to_path_buf(), platform.join("level-2")] {
        resolve
            .push_dir(&dir)
            .map_err(|e| format!("{}: {e:#}", dir.display()))?;
    }
    Ok(resolve)
}

/// The refusal of a manifest that does not declare level 2 or above, if
/// it does not: the SDK builds level 2 only.
fn level_two(manifest: &toml::Table) -> Option<String> {
    let level = manifest
        .get("service")
        .and_then(|s| s.get("min-level"))
        .and_then(|l| l.as_integer());
    (!level.is_some_and(|l| l >= 2)).then(|| {
        format!(
            "the service's manifest.toml declares no `min-level` of 2 or more: this SDK builds \
             components of platform level 2 only; declare `min-level = 2` in [service], and \
             include `noxerve:platform/service-worker@{LEVEL_TWO}` in the world"
        )
    })
}

/// Reads the crate's manifest and the world it names, or `world`.
fn service_world(world: Option<String>) -> Result<ServiceWorld, String> {
    let (crate_dir, manifest_path, manifest, world) = manifest_and_world(world)?;
    let platform_wit = platform_wit();
    let items = world_items(&platform_wit, &crate_dir.join("wit"), &world).map_err(|e| {
        format!(
            "{e}\n(a service whose interface is written from its impl writes its WIT with \
             `NOXERVE_WIT=write cargo build`)"
        )
    })?;
    Ok(ServiceWorld {
        dir: crate_dir,
        manifest_path,
        manifest,
        platform_wit,
        world,
        items,
    })
}

/// The code the attribute adds to a service's struct `ty`: its bindings,
/// its platform exports and, for a manifest with a `[laws]` table, the law
/// check and the function handles.
fn bindings(ty: &str, sw: &ServiceWorld) -> String {
    let ServiceWorld {
        dir,
        manifest_path,
        manifest,
        platform_wit,
        world,
        items:
            WorldItems {
                exported,
                imported,
                platform_exports,
            },
    } = sw;
    let with: String = PLATFORM_IMPORTS
        .iter()
        .filter(|(i, _)| imported.iter().any(|m| m == i))
        .map(|(i, version)| {
            format!("\"noxerve:platform/{i}@{version}\": ::noxerve::__private::platform::{i},")
        })
        .collect();
    let rt = "::noxerve::__private::wit_bindgen";
    let one = "self::exports::noxerve::platform0_1_0";
    let two = "self::exports::noxerve::platform1_2_0";
    let mut out = format!(
        r#"
::noxerve::__private::wit_bindgen::generate!({{
    world: {world:?},
    path: [{platform_wit:?}, {level_two:?}, {own_wit:?}],
    with: {{ {with} }},
    generate_all,
    runtime_path: "{rt}::rt",
    bitflags_path: "{rt}::rt::bitflags",
}});

impl {two}::lifecycle::Guest for {ty} {{
    async fn start() -> ::core::result::Result<(), ::noxerve::Error> {{
        <{ty} as ::noxerve::Service>::start().await
    }}
    fn stop() {{
        <{ty} as ::noxerve::Service>::stop()
    }}
}}

impl {two}::callables::Guest for {ty} {{
    async fn invoke(
        local_id: u64,
        args: ::noxerve::__private::platform::values::Value,
    ) -> ::core::result::Result<::noxerve::__private::platform::values::Value, ::noxerve::Error> {{
        ::noxerve::callables::invoke_value(local_id, args).await
    }}
    fn drop(local_id: u64) {{
        ::noxerve::callables::drop(local_id)
    }}
}}

export!({ty});
"#,
        platform_wit = platform_wit.display().to_string(),
        level_two = platform_wit.join("level-2").display().to_string(),
        own_wit = dir.join("wit").display().to_string(),
    );
    if let Some(msg) = level_two(manifest) {
        out.push_str(&format!("::core::compile_error!({msg:?});\n"));
    }
    if platform_exports.iter().any(|e| e == "holds") {
        out.push_str(&format!(
            r#"
impl {one}::holds::Guest for {ty} {{
    fn held(
        name: ::std::string::String,
        key: ::core::option::Option<::std::vec::Vec<u8>>,
        token: ::noxerve::interim::hold::Token,
    ) {{
        <{ty} as ::noxerve::interim::Holds>::held(name, key, token)
    }}
    fn lost(
        name: ::std::string::String,
        key: ::core::option::Option<::std::vec::Vec<u8>>,
        token: ::noxerve::interim::hold::Token,
    ) {{
        <{ty} as ::noxerve::interim::Holds>::lost(name, key, token)
    }}
}}
"#
        ));
    }
    // A manifest with a `[laws]` table goes with a `Guest` written by hand:
    // check the laws here, and give it handles typed by them. Problems with
    // the laws do not stop the bindings, so that the law error is the only
    // one.
    if let Some(table) = manifest.get("laws") {
        let (laws, problems) = check_laws(exported, Some(table));
        out.push_str(&functions_module(exported, &laws));
        if !problems.is_empty() {
            let msg = laws_error(manifest_path, &problems);
            out.push_str(&format!("::core::compile_error!({msg:?});\n"));
        }
    } else {
        // Typed calls carry the WIT's records, variants, enums and flags.
        out.push_str(&values::conversions(platform_wit, &dir.join("wit"), world));
    }
    // Rebuild when the manifest changes (wit-bindgen tracks the WIT files).
    out.push_str(&format!(
        "const _: &[u8] = ::core::include_bytes!({:?});\n",
        manifest_path.display().to_string()
    ));
    out
}

/// A function the service's world exports, outside the platform.
#[derive(Clone, Debug, PartialEq)]
struct Exported {
    /// The interface's full and short names (`example:hello/greet@0.1.0`,
    /// `greet`), or `None` for a function the world exports directly.
    interface: Option<(String, String)>,
    /// The function's name in the interface: `echo`,
    /// `[constructor]session`, `[method]session.greet`.
    name: String,
    /// Its parameters' names.
    params: Vec<String>,
}

impl Exported {
    /// Its key in `[laws]`.
    fn key(&self) -> String {
        match &self.interface {
            Some((full, _)) => format!("{full}#{}", self.name),
            None => self.name.clone(),
        }
    }
}

/// What a world imports and exports, as the macro needs it.
struct WorldItems {
    /// The functions the world exports, outside the platform.
    exported: Vec<Exported>,
    /// The platform interfaces it imports, by short name.
    imported: Vec<String>,
    /// The platform interfaces it exports, by short name.
    platform_exports: Vec<String>,
}

/// The items of `world`, from the platform WIT and the service's own
/// `wit/` directory.
fn world_items(platform: &Path, own: &Path, world: &str) -> Result<WorldItems, String> {
    let mut resolve = platform_resolve(platform)?;
    let (pkg, _) = resolve
        .push_dir(own)
        .map_err(|e| format!("{}: {e:#}", own.display()))?;
    let world = resolve
        .select_world(&[pkg], Some(world))
        .map_err(|e| format!("world `{world}`: {e:#}"))?;
    let mut out = Vec::new();
    let mut platform_exports = Vec::new();
    let params = |f: &wit_parser::Function| f.params.iter().map(|p| p.name.clone()).collect();
    for (key, item) in &resolve.worlds[world].exports {
        match item {
            wit_parser::WorldItem::Interface { id, .. } => {
                let Some(full) = resolve.id_of(*id) else {
                    continue;
                };
                if full.starts_with("noxerve:platform/") {
                    platform_exports.push(short_name(&full).to_string());
                    continue;
                }
                let short = short_name(&full).to_string();
                for (name, f) in &resolve.interfaces[*id].functions {
                    out.push(Exported {
                        interface: Some((full.clone(), short.clone())),
                        name: name.clone(),
                        params: params(f),
                    });
                }
            }
            wit_parser::WorldItem::Function(f) => out.push(Exported {
                interface: None,
                name: resolve.name_world_key(key),
                params: params(f),
            }),
            wit_parser::WorldItem::Type { .. } => {}
        }
    }
    let imported = resolve.worlds[world]
        .imports
        .values()
        .filter_map(|item| match item {
            wit_parser::WorldItem::Interface { id, .. } => resolve.id_of(*id),
            _ => None,
        })
        .filter(|full| full.starts_with("noxerve:platform/"))
        .map(|full| short_name(&full).to_string())
        .collect();
    Ok(WorldItems {
        exported: out,
        imported,
        platform_exports,
    })
}

/// `example:hello/greet@0.1.0` -> `greet`.
fn short_name(interface: &str) -> &str {
    let tail = interface.rsplit_once('/').map_or(interface, |(_, t)| t);
    tail.split_once('@').map_or(tail, |(n, _)| n)
}

/// The laws.
const LAWS: [&str; 3] = ["read-only", "idempotent", "once"];

/// How [`check_laws`] marks a `once` function that names an effect key.
const KEYED: &str = "once, with an effect key";

/// Checks `[laws]` against the exported functions: each has exactly one
/// known law, every law names an exported function, and an effect key
/// names a parameter of a `once` function. Returns each function's law by
/// key, for the functions whose law is valid, and every problem found.
fn check_laws(
    exported: &[Exported],
    laws: Option<&toml::Value>,
) -> (BTreeMap<String, String>, Vec<String>) {
    let empty = toml::Table::new();
    let table = match laws {
        None => &empty,
        Some(toml::Value::Table(t)) => t,
        Some(_) => return (BTreeMap::new(), vec!["[laws] is not a table".into()]),
    };
    let mut problems = Vec::new();
    let mut found = BTreeMap::new();
    for f in exported {
        let key = f.key();
        let Some(entry) = table.get(&key) else {
            problems.push(format!("`{key}` has no law"));
            continue;
        };
        let (law, effect_key) = match entry {
            toml::Value::String(law) => (Some(law.as_str()), None),
            toml::Value::Table(t) => {
                if let Some(other) = t
                    .keys()
                    .find(|k| !["law", "effect-key"].contains(&k.as_str()))
                {
                    problems.push(format!(
                        "`{key}`: unknown key `{other}`; expected `law` and `effect-key`"
                    ));
                }
                (
                    t.get("law").and_then(|l| l.as_str()),
                    t.get("effect-key").and_then(|k| k.as_str()),
                )
            }
            _ => (None, None),
        };
        match law {
            Some(law) if LAWS.contains(&law) => {
                let mut keyed = false;
                if let Some(param) = effect_key {
                    if law != "once" {
                        problems.push(format!(
                            "`{key}`: only a `once` function names an effect key"
                        ));
                    } else if !f.params.iter().any(|p| p == param) {
                        problems.push(format!(
                            "`{key}`: effect-key `{param}` is not one of its parameters"
                        ));
                    } else {
                        keyed = true;
                    }
                }
                found.insert(
                    key,
                    if keyed { KEYED.to_string() } else { law.to_string() },
                );
            }
            Some(law) => problems.push(format!(
                "`{key}`: unknown law `{law}`; expected \"read-only\", \"idempotent\" or \"once\""
            )),
            None => problems.push(format!(
                "`{key}`: a law is \"read-only\", \"idempotent\", \"once\" or {{ law = .., effect-key = .. }}"
            )),
        }
    }
    for key in table.keys() {
        if !exported.iter().any(|f| f.key() == *key) {
            problems.push(format!(
                "`{key}` is in [laws], but the world exports no such function"
            ));
        }
    }
    (found, problems)
}

/// The compile error for problems in `[laws]`.
fn laws_error(manifest: &Path, problems: &[String]) -> String {
    format!(
        "every exported function declares one law in the [laws] table of {}:\n  {}\n\
         a law is \"read-only\" (changes nothing), \"idempotent\" (running it twice \
         has the effect of running it once) or \"once\" (never repeated), for example:\n  \
         [laws]\n  \"example:notes/notes@0.1.0#get\" = \"read-only\"",
        manifest.display(),
        problems.join("\n  ")
    )
}

/// `functions::<interface>::<FUNCTION>`: a handle typed by its law for
/// every plain function of an exported interface.
fn functions_module(exported: &[Exported], laws: &BTreeMap<String, String>) -> String {
    let mut by_interface: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for f in exported {
        let Some((full, short)) = &f.interface else {
            continue;
        };
        // Constructors, methods and static functions of resources are
        // called through sessions, not by name.
        if f.name.starts_with('[') {
            continue;
        }
        let law = match laws.get(&f.key()).map(String::as_str) {
            Some("read-only") => "Reads",
            Some("idempotent") => "Idempotent",
            Some(KEYED) => "Keyed",
            _ => "Changes",
        };
        let call_name = format!("{short}.{}", f.name);
        by_interface.entry(short).or_default().push(format!(
            "    #[doc = \"`{full}#{name}`, declared `{law_name}`.\"]\n    \
             pub const {konst}: ::noxerve::Function<::noxerve::law::{law}> = \
             ::noxerve::__private::function({call_name:?});\n",
            name = f.name,
            law_name = laws.get(&f.key()).map_or("once", String::as_str),
            konst = f.name.replace('-', "_").to_uppercase(),
        ));
    }
    if by_interface.is_empty() {
        return String::new();
    }
    let mut out = String::from(
        "/// Handles to this service's exported functions, typed by the laws its\n\
         /// manifest declares, for calls to other workers of the service.\n\
         #[allow(dead_code)]\npub mod functions {\n",
    );
    for (short, consts) in by_interface {
        out.push_str(&format!(
            "/// The functions of the `{short}` interface.\npub mod {} {{\n{}}}\n",
            module_name(short),
            consts.concat()
        ));
    }
    out.push_str("}\n");
    out
}

/// A WIT name as a Rust module name.
fn module_name(name: &str) -> String {
    const KEYWORDS: &[&str] = &[
        "as", "async", "await", "break", "const", "continue", "dyn", "else", "enum", "extern",
        "false", "fn", "for", "gen", "if", "impl", "in", "let", "loop", "match", "mod", "move",
        "mut", "pub", "ref", "return", "static", "struct", "trait", "true", "type", "unsafe",
        "use", "where", "while", "abstract", "become", "box", "do", "final", "macro", "override",
        "priv", "try", "typeof", "unsized", "virtual", "yield",
    ];
    let snake = name.replace('-', "_");
    if KEYWORDS.contains(&snake.as_str()) {
        format!("r#{snake}")
    } else {
        snake
    }
}

/// `world` from the `[service]` table of a manifest.
fn manifest_world(manifest: &toml::Table) -> Option<String> {
    manifest
        .get("service")?
        .get("world")?
        .as_str()
        .map(str::to_string)
}

/// Declares the laws of a combiner, and generates a test of each.
///
/// ```ignore
/// #[derive(Clone, Debug, Default, PartialEq)]
/// #[noxerve::laws(associative, commutative, identity = Mean::default(), tested_by = means)]
/// struct Mean { sum: i64, count: u64 }
/// ```
///
/// The type implements `noxerve::algebra::Combine` itself. The attribute
/// takes the laws it obeys:
///
/// * `associative` (required): `(a ⊕ b) ⊕ c == a ⊕ (b ⊕ c)`;
/// * `commutative`: `a ⊕ b == b ⊕ a`;
/// * `idempotent`: `a ⊕ a == a`;
/// * `identity = <expression>`: the neutral value;
/// * `tested_by = <function>` (required): a function that returns sample
///   values, a `Vec` of the type.
///
/// It implements the matching law traits of `noxerve::algebra`, and adds a
/// `#[test]` that checks every declared law on every pair and triple of the
/// samples. A declaration without `tested_by` does not compile, so no law
/// is declared without its test. The type must implement `Clone`,
/// `PartialEq` and `Debug`, and have no generic parameters.
#[proc_macro_attribute]
pub fn laws(args: TokenStream, item: TokenStream) -> TokenStream {
    match expand_laws(args, item.clone()) {
        Ok(out) => out,
        Err(msg) => {
            let mut out = item;
            out.extend(
                format!("::core::compile_error!({msg:?});")
                    .parse::<TokenStream>()
                    .unwrap(),
            );
            out
        }
    }
}

/// What `#[laws(...)]` declares.
#[derive(Debug, Default, PartialEq)]
struct Declared {
    associative: bool,
    commutative: bool,
    idempotent: bool,
    identity: Option<String>,
    tested_by: Option<String>,
}

fn parse_laws(args: TokenStream) -> Result<Declared, String> {
    const USAGE: &str = "expected `#[noxerve::laws(associative, commutative, idempotent, \
                         identity = <expression>, tested_by = <function>)]`";
    let mut declared = Declared::default();
    let tokens: Vec<TokenTree> = args.into_iter().collect();
    for arg in tokens.split(|t| matches!(t, TokenTree::Punct(p) if p.as_char() == ',')) {
        let (name, value) = match arg {
            [] => continue,
            [TokenTree::Ident(name)] => (name.to_string(), None),
            [TokenTree::Ident(name), TokenTree::Punct(eq), value @ ..]
                if eq.as_char() == '=' && !value.is_empty() =>
            {
                (
                    name.to_string(),
                    Some(TokenStream::from_iter(value.iter().cloned()).to_string()),
                )
            }
            _ => return Err(USAGE.into()),
        };
        match (name.as_str(), value) {
            ("associative", None) => declared.associative = true,
            ("commutative", None) => declared.commutative = true,
            ("idempotent", None) => declared.idempotent = true,
            ("identity", Some(e)) => declared.identity = Some(e),
            ("tested_by", Some(f)) => declared.tested_by = Some(f),
            (other, _) => return Err(format!("unknown law `{other}`; {USAGE}")),
        }
    }
    if declared.tested_by.is_none() {
        return Err(
            "`#[noxerve::laws]` needs `tested_by = <function>`: a function returning sample \
             values on which every declared law is tested; a law without a test is not declared"
                .into(),
        );
    }
    if !declared.associative {
        return Err(
            "`#[noxerve::laws]` needs `associative`: every law of a combiner assumes that \
             parts may be grouped in any way"
                .into(),
        );
    }
    Ok(declared)
}

/// The name of the type an item declares, refusing generic parameters.
fn item_name(item: TokenStream) -> Result<String, String> {
    let mut tokens = item.into_iter().peekable();
    while let Some(t) = tokens.next() {
        match t {
            // Attributes and `pub(crate)`.
            TokenTree::Punct(p) if p.as_char() == '#' => {
                tokens.next();
            }
            TokenTree::Group(g) if g.delimiter() == Delimiter::Parenthesis => {}
            TokenTree::Ident(kw)
                if ["struct", "enum", "union"].contains(&kw.to_string().as_str()) =>
            {
                let Some(TokenTree::Ident(name)) = tokens.next() else {
                    break;
                };
                if matches!(tokens.peek(), Some(TokenTree::Punct(p)) if p.as_char() == '<') {
                    return Err(format!(
                        "`#[noxerve::laws]` takes a type without generic parameters; `{name}` has some"
                    ));
                }
                return Ok(name.to_string());
            }
            _ => {}
        }
    }
    Err("`#[noxerve::laws]` goes on a struct or an enum".into())
}

fn expand_laws(args: TokenStream, item: TokenStream) -> Result<TokenStream, String> {
    let declared = parse_laws(args)?;
    let ty = item_name(item.clone())?;
    let mut out = String::new();
    let mut checks = String::new();
    let alg = "::noxerve::algebra";
    out.push_str(&format!(
        "impl ::noxerve::__private::Declared for {ty} {{}}\n"
    ));
    for (law, on) in [
        ("Associative", declared.associative),
        ("Commutative", declared.commutative),
        ("Idempotent", declared.idempotent),
    ] {
        if on {
            out.push_str(&format!("impl {alg}::{law} for {ty} {{}}\n"));
            checks.push_str(&format!(
                "{alg}::check::{}::<{ty}>(&samples);\n",
                law.to_lowercase()
            ));
        }
    }
    if let Some(e) = &declared.identity {
        out.push_str(&format!(
            "impl {alg}::Identity for {ty} {{ fn identity() -> Self {{ {e} }} }}\n"
        ));
        checks.push_str(&format!("{alg}::check::identity::<{ty}>(&samples);\n"));
    }
    let tested_by = declared.tested_by.as_deref().unwrap_or_default();
    out.push_str(&format!(
        "#[cfg(test)]\n#[test]\n#[allow(non_snake_case)]\nfn __noxerve_laws_of_{ty}() {{\n\
         let samples: ::std::vec::Vec<{ty}> = {tested_by}();\n\
         assert!(!samples.is_empty(), \"`{tested_by}` returns no samples\");\n{checks}}}\n"
    ));
    let mut item = item;
    item.extend(
        out.parse::<TokenStream>()
            .map_err(|e| format!("noxerve::laws: bad expansion: {e}"))?,
    );
    Ok(item)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_world_from_the_service_table() {
        let manifest: toml::Table = r#"
[service]
id = "org.example.x"   # comment
world = "example:x/service@0.1.0"

[other]
world = "nope"
"#
        .parse()
        .unwrap();
        assert_eq!(
            manifest_world(&manifest).as_deref(),
            Some("example:x/service@0.1.0")
        );
        let other: toml::Table = "[other]\nworld = \"a:b/c\"".parse().unwrap();
        assert_eq!(manifest_world(&other), None);
    }

    #[test]
    fn builds_level_two_and_above_only() {
        let at = |text: &str| level_two(&text.parse().unwrap());
        assert!(at("[service]\nid = \"x\"").is_some());
        assert!(at("[service]\nmin-level = 1").is_some());
        assert!(at("[service]\nmin-level = 2").is_none());
        assert!(at("[service]\nmin-level = 3").is_none());
    }

    fn hello_world() -> WorldItems {
        let wit = Path::new(env!("CARGO_MANIFEST_DIR"));
        world_items(
            &wit.join("../../../wit"),
            &wit.join("../../../examples/hello/wit"),
            "example:hello/service@0.1.0",
        )
        .unwrap()
    }

    fn hello() -> Vec<Exported> {
        hello_world().exported
    }

    #[test]
    fn maps_only_the_platform_interfaces_the_world_imports() {
        // The hello service is in user mode: its world imports level 2's
        // user world, and no kernel interface.
        let WorldItems {
            imported,
            platform_exports: exported,
            ..
        } = hello_world();
        for i in [
            "types", "group", "peer", "state", "hold", "log", "values", "call",
        ] {
            assert!(imported.iter().any(|m| m == i), "{i}: {imported:?}");
        }
        assert!(!imported.iter().any(|m| m == "dynamic" || m == "manage"));
        // It declares an assigned hold, so it exports `holds`.
        for e in ["lifecycle", "callables", "holds"] {
            assert!(exported.iter().any(|m| m == e), "{e}: {exported:?}");
        }
    }

    fn laws(text: &str) -> toml::Value {
        let table: toml::Table = text.parse().unwrap();
        table["laws"].clone()
    }

    #[test]
    fn lists_the_exported_functions() {
        let keys: Vec<String> = hello().iter().map(Exported::key).collect();
        for f in [
            "echo",
            "relay",
            "[constructor]session",
            "[method]session.greet",
        ] {
            assert!(
                keys.contains(&format!("example:hello/greet@0.1.0#{f}")),
                "{f}: {keys:?}"
            );
        }
        assert!(!keys.iter().any(|k| k.starts_with("noxerve:platform/")));
    }

    #[test]
    fn every_function_needs_a_law() {
        let exported = hello();
        let all: String = exported
            .iter()
            .map(|f| format!("\"{}\" = \"idempotent\"\n", f.key()))
            .collect();
        let (found, problems) = check_laws(&exported, Some(&laws(&format!("[laws]\n{all}"))));
        assert_eq!((found.len(), problems.len()), (exported.len(), 0));

        let (_, problems) = check_laws(&exported, None);
        assert_eq!(problems.len(), exported.len());
        assert!(problems.contains(&"`example:hello/greet@0.1.0#echo` has no law".to_string()));

        let echo = "\"example:hello/greet@0.1.0#echo\" = \"idempotent\"\n";
        for (replace, why) in [
            (
                "\"example:hello/greet@0.1.0#echo\" = \"maybe\"\n",
                "unknown law `maybe`",
            ),
            (
                "\"example:hello/greet@0.1.0#echo\" = { law = \"once\", effect-key = \"id\" }\n",
                "effect-key `id` is not one of its parameters",
            ),
            (
                "\"example:hello/greet@0.1.0#echo\" = { law = \"read-only\", effect-key = \"text\" }\n",
                "only a `once` function",
            ),
            (
                "\"example:hello/greet@0.1.0#echo\" = \"once\"\n\"example:hello/greet@0.1.0#shout\" = \"once\"\n",
                "`example:hello/greet@0.1.0#shout` is in [laws], but the world exports no such function",
            ),
        ] {
            let text = format!("[laws]\n{}", all.replace(echo, replace));
            let (found, problems) = check_laws(&exported, Some(&laws(&text)));
            assert!(found.len() >= exported.len() - 1);
            assert!(
                problems.iter().any(|p| p.contains(why)),
                "{why}: {problems:?}"
            );
        }
        let keyed = all.replace(
            echo,
            "\"example:hello/greet@0.1.0#echo\" = { law = \"once\", effect-key = \"text\" }\n",
        );
        let (found, problems) = check_laws(&exported, Some(&laws(&format!("[laws]\n{keyed}"))));
        assert!(problems.is_empty(), "{problems:?}");
        // A keyed `once` function's handle may be retried.
        let module = functions_module(&exported, &found);
        assert!(
            module.contains("pub const ECHO: ::noxerve::Function<::noxerve::law::Keyed>"),
            "{module}"
        );
    }

    #[test]
    fn generates_handles_typed_by_law() {
        let exported = hello();
        let mut found = BTreeMap::new();
        for f in &exported {
            found.insert(f.key(), "once".to_string());
        }
        found.insert("example:hello/greet@0.1.0#echo".into(), "read-only".into());
        let module = functions_module(&exported, &found);
        assert!(module.contains("pub mod greet {"), "{module}");
        assert!(
            module.contains(
                "pub const ECHO: ::noxerve::Function<::noxerve::law::Reads> = \
                 ::noxerve::__private::function(\"greet.echo\");"
            ),
            "{module}"
        );
        assert!(module.contains("pub const RELAY: ::noxerve::Function<::noxerve::law::Changes>"));
        assert!(!module.contains("session"), "{module}");
        assert_eq!(module_name("type"), "r#type");
        assert_eq!(module_name("my-api"), "my_api");
    }
}
