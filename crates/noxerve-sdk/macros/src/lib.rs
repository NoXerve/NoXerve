//! The `service!` macro of the NoXerve SDK. Use it through the SDK, as
//! `noxerve::service!`; this crate exists only because procedural macros
//! must live in a crate of their own.

use std::path::{Path, PathBuf};

use proc_macro::{TokenStream, TokenTree};

/// The platform interfaces a service imports. The service's bindings use the
/// SDK's types for them, so values pass between the two without conversion.
const PLATFORM_IMPORTS: [&str; 6] = ["types", "group", "peer", "state", "dynamic", "log"];

/// The version of `noxerve:platform` this SDK is built for.
const PLATFORM_VERSION: &str = "0.1.0";

/// Generates a service's bindings and exports the service.
///
/// ```ignore
/// noxerve::service!(Hello);                           // world from manifest.toml
/// noxerve::service!(Hello, "example:hello/service");  // or named here
/// ```
///
/// The macro:
///
/// 1. generates bindings for the service's world, which must include
///    `noxerve:platform/service-worker`, from the platform WIT shipped with
///    the SDK and the service's own `wit/` directory. The platform imports
///    map to the SDK's types (`noxerve::Payload`, `noxerve::Callable`, ...);
///    the service's own interfaces are generated under `exports::...` and
///    in the crate root, as `wit_bindgen::generate!` does;
/// 2. implements the platform's `lifecycle` export with the type's
///    `noxerve::Service` implementation and the `callables` export with the
///    SDK's callables registry;
/// 3. exports the type as the component's implementation.
///
/// Without a world, the macro reads `world` from the `[service]` table of
/// the crate's `manifest.toml`, so the name is written once.
#[proc_macro]
pub fn service(input: TokenStream) -> TokenStream {
    match expand(input) {
        Ok(out) => out,
        Err(msg) => format!("::core::compile_error!({msg:?});").parse().unwrap(),
    }
}

fn expand(input: TokenStream) -> Result<TokenStream, String> {
    let (ty, world) = parse(input)?;
    let crate_dir = PathBuf::from(
        std::env::var("CARGO_MANIFEST_DIR").map_err(|_| "CARGO_MANIFEST_DIR is not set")?,
    );
    let mut tracked = Vec::new();
    let world = match world {
        Some(world) => world,
        None => {
            let manifest = crate_dir.join("manifest.toml");
            let text = std::fs::read_to_string(&manifest).map_err(|e| {
                format!(
                    "cannot read {}: {e}; name the world instead: \
                     `service!({ty}, \"package:name/world\")`",
                    manifest.display()
                )
            })?;
            tracked.push(manifest.clone());
            manifest_world(&text).ok_or_else(|| {
                format!(
                    "{} has no `world` in its [service] table; name the world instead: \
                     `service!({ty}, \"package:name/world\")`",
                    manifest.display()
                )
            })?
        }
    };

    let platform_wit = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../wit");
    let platform_wit = platform_wit.canonicalize().unwrap_or(platform_wit);
    let with: String = PLATFORM_IMPORTS
        .iter()
        .map(|i| format!("\"noxerve:platform/{i}@{PLATFORM_VERSION}\": ::noxerve::platform::{i},"))
        .collect();
    let rt = "::noxerve::__private::wit_bindgen";
    let platform = "self::exports::noxerve::platform";
    let mut out = format!(
        r#"
::noxerve::__private::wit_bindgen::generate!({{
    world: {world:?},
    path: [{platform_wit:?}, "wit"],
    with: {{ {with} }},
    generate_all,
    runtime_path: "{rt}::rt",
    bitflags_path: "{rt}::bitflags",
}});

impl {platform}::lifecycle::Guest for {ty} {{
    fn start() -> ::core::result::Result<(), ::noxerve::Error> {{
        <{ty} as ::noxerve::Service>::start()
    }}
    fn stop() {{
        <{ty} as ::noxerve::Service>::stop()
    }}
}}

impl {platform}::callables::Guest for {ty} {{
    fn invoke(
        local_id: u64,
        args: ::noxerve::Payload,
    ) -> ::core::result::Result<::noxerve::Payload, ::noxerve::Error> {{
        ::noxerve::callables::invoke(local_id, args)
    }}
    fn drop(local_id: u64) {{
        ::noxerve::callables::drop(local_id)
    }}
}}

export!({ty});
"#,
        platform_wit = platform_wit.display().to_string(),
    );
    // Rebuild when the manifest changes (wit-bindgen tracks the WIT files).
    for file in tracked {
        out.push_str(&format!(
            "const _: &[u8] = ::core::include_bytes!({:?});\n",
            file.display().to_string()
        ));
    }
    out.parse()
        .map_err(|e| format!("noxerve::service!: bad expansion: {e}"))
}

/// Splits `Type` or `Type, "world"`.
fn parse(input: TokenStream) -> Result<(String, Option<String>), String> {
    const USAGE: &str = "expected `service!(Type)` or `service!(Type, \"package:name/world\")`";
    let tokens: Vec<TokenTree> = input.into_iter().collect();
    let comma = |t: &TokenTree| matches!(t, TokenTree::Punct(p) if p.as_char() == ',');
    let (ty, rest) = match tokens.iter().position(comma) {
        Some(i) => (&tokens[..i], &tokens[i + 1..]),
        None => (&tokens[..], &[][..]),
    };
    if ty.is_empty() {
        return Err(USAGE.into());
    }
    let world = match rest {
        [] => None,
        [TokenTree::Literal(lit)] => Some(unquote(&lit.to_string()).ok_or(USAGE)?),
        [TokenTree::Literal(lit), c] if comma(c) => Some(unquote(&lit.to_string()).ok_or(USAGE)?),
        _ => return Err(USAGE.into()),
    };
    Ok((
        TokenStream::from_iter(ty.iter().cloned()).to_string(),
        world,
    ))
}

/// The text of a plain `"..."` literal.
fn unquote(lit: &str) -> Option<String> {
    let inner = lit.strip_prefix('"')?.strip_suffix('"')?;
    (!inner.contains('\\')).then(|| inner.to_string())
}

/// `world` from the `[service]` table of a manifest. A line scan is enough
/// for the one key this needs; the CLI parses the full manifest.
fn manifest_world(text: &str) -> Option<String> {
    let mut in_service = false;
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.starts_with('[') {
            in_service = line == "[service]";
        } else if in_service
            && let Some((key, value)) = line.split_once('=')
            && key.trim() == "world"
        {
            return unquote(value.trim());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::manifest_world;

    #[test]
    fn reads_the_world_from_the_service_table() {
        let manifest = r#"
[service]
id = "org.example.x"   # comment
world = "example:x/service@0.1.0"

[other]
world = "nope"
"#;
        assert_eq!(
            manifest_world(manifest).as_deref(),
            Some("example:x/service@0.1.0")
        );
        assert_eq!(manifest_world("[other]\nworld = \"a:b/c\""), None);
    }
}
