//! A service's own interface, written in WIT from its `impl`: the
//! interface is written once, in Rust, and the WIT in `wit/` is checked to
//! be what the code would write.

use std::collections::BTreeSet;

/// The platform types a generated interface uses, by WIT name.
pub(crate) type Uses = BTreeSet<&'static str>;

/// The WIT name of a Rust name: `left_in_all` and `LeftInAll` give
/// `left-in-all`.
pub(crate) fn kebab(name: &str) -> String {
    let name = name.strip_prefix("r#").unwrap_or(name);
    let mut out = String::new();
    for (i, c) in name.chars().enumerate() {
        if c == '_' {
            out.push('-');
        } else if c.is_uppercase() {
            if i > 0 && !out.ends_with('-') {
                out.push('-');
            }
            out.extend(c.to_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

/// The WIT type of a Rust type, as wit-bindgen maps WIT types to Rust.
/// With `named`, a type the SDK does not know, such as a record's, is
/// the WIT type of its name; without, it has no WIT type.
pub(crate) fn wit_type(ty: &syn::Type, uses: &mut Uses, named: bool) -> Result<String, String> {
    let unsupported = || {
        format!(
            "`{}` has no WIT type the SDK writes: write the interface in WIT and name it, \
             `#[noxerve::service(wit = \"..\")]`",
            quote::ToTokens::to_token_stream(ty)
        )
    };
    match ty {
        syn::Type::Tuple(t) if t.elems.is_empty() => Err("`()` is not a value in WIT".into()),
        syn::Type::Tuple(t) => {
            let elems: Result<Vec<String>, String> =
                t.elems.iter().map(|e| wit_type(e, uses, named)).collect();
            Ok(format!("tuple<{}>", elems?.join(", ")))
        }
        syn::Type::Paren(p) => wit_type(&p.elem, uses, named),
        syn::Type::Path(p) if p.qself.is_none() => {
            let last = p.path.segments.last().ok_or_else(unsupported)?;
            let args: Vec<&syn::Type> = match &last.arguments {
                syn::PathArguments::None => Vec::new(),
                syn::PathArguments::AngleBracketed(a) => a
                    .args
                    .iter()
                    .filter_map(|a| match a {
                        syn::GenericArgument::Type(t) => Some(t),
                        _ => None,
                    })
                    .collect(),
                syn::PathArguments::Parenthesized(_) => return Err(unsupported()),
            };
            let name = last.ident.to_string();
            let primitive = match name.as_str() {
                "u8" | "u16" | "u32" | "u64" | "f32" | "f64" | "bool" | "char" => {
                    Some(name.clone())
                }
                "i8" | "i16" | "i32" | "i64" => Some(format!("s{}", &name[1..])),
                "String" => Some("string".into()),
                "WorkerId" => Some("u64".into()),
                _ => None,
            };
            match (primitive, name.as_str(), args.as_slice()) {
                (Some(p), _, []) => Ok(p),
                (None, "Error", []) => {
                    uses.insert("failure");
                    Ok("failure".into())
                }
                (None, "Callable", []) => {
                    uses.insert("callable");
                    Ok("callable".into())
                }
                (None, "Vec", [t]) => Ok(format!("list<{}>", wit_type(t, uses, named)?)),
                (None, "Option", [t]) => Ok(format!("option<{}>", wit_type(t, uses, named)?)),
                (None, "Result", [t]) => {
                    uses.insert("failure");
                    Ok(format!("result<{}, failure>", ok_type(t, uses, named)?))
                }
                (None, "Result", [t, e]) => Ok(format!(
                    "result<{}, {}>",
                    ok_type(t, uses, named)?,
                    wit_type(e, uses, named)?
                )),
                (None, _, []) if named => Ok(kebab(&name)),
                _ => Err(unsupported()),
            }
        }
        _ => Err(unsupported()),
    }
}

/// The ok type of a WIT `result`: `_` for `()`.
fn ok_type(ty: &syn::Type, uses: &mut Uses, named: bool) -> Result<String, String> {
    match ty {
        syn::Type::Tuple(t) if t.elems.is_empty() => Ok("_".into()),
        _ => wit_type(ty, uses, named),
    }
}

/// A type of a `Resolve`, written as [`wit_type`] writes the Rust type
/// that wit-bindgen gives it.
pub(crate) fn resolved_type(resolve: &wit_parser::Resolve, ty: &wit_parser::Type) -> String {
    use wit_parser::{Type, TypeDefKind};
    let id = match ty {
        Type::Bool => return "bool".into(),
        Type::U8 => return "u8".into(),
        Type::U16 => return "u16".into(),
        Type::U32 => return "u32".into(),
        Type::U64 => return "u64".into(),
        Type::S8 => return "s8".into(),
        Type::S16 => return "s16".into(),
        Type::S32 => return "s32".into(),
        Type::S64 => return "s64".into(),
        Type::F32 => return "f32".into(),
        Type::F64 => return "f64".into(),
        Type::Char => return "char".into(),
        Type::String => return "string".into(),
        Type::ErrorContext => return "error-context".into(),
        Type::Id(id) => *id,
    };
    let def = &resolve.types[id];
    let inner = |t: &Type| resolved_type(resolve, t);
    let ok = |t: &Option<Type>| t.as_ref().map_or("_".to_string(), inner);
    match &def.kind {
        // An alias, a `use` among them, is the type it names.
        TypeDefKind::Type(t) => inner(t),
        _ if def.name.is_some() => def.name.clone().unwrap_or_default(),
        TypeDefKind::List(t) => format!("list<{}>", inner(t)),
        TypeDefKind::Option(t) => format!("option<{}>", inner(t)),
        TypeDefKind::Result(r) => format!("result<{}, {}>", ok(&r.ok), ok(&r.err)),
        TypeDefKind::Tuple(t) => {
            let types: Vec<String> = t.types.iter().map(inner).collect();
            format!("tuple<{}>", types.join(", "))
        }
        TypeDefKind::Handle(wit_parser::Handle::Own(r)) => resolved_type(resolve, &Type::Id(*r)),
        TypeDefKind::Handle(wit_parser::Handle::Borrow(r)) => {
            format!("borrow<{}>", resolved_type(resolve, &Type::Id(*r)))
        }
        other => format!("{other:?}"),
    }
}

/// The lines of a doc comment, from `///` attributes.
pub(crate) fn doc_lines(attrs: &[syn::Attribute]) -> Vec<String> {
    attrs
        .iter()
        .filter(|a| a.path().is_ident("doc"))
        .filter_map(|a| match &a.meta {
            syn::Meta::NameValue(nv) => match &nv.value {
                syn::Expr::Lit(syn::ExprLit {
                    lit: syn::Lit::Str(s),
                    ..
                }) => Some(s.value()),
                _ => None,
            },
            _ => None,
        })
        .map(|line| {
            line.strip_prefix(' ')
                .unwrap_or(&line)
                .trim_end()
                .to_string()
        })
        .collect()
}

/// One function of a generated interface.
pub(crate) struct WitFunction {
    /// Its WIT name.
    pub name: String,
    /// Whether it is `async`: an `async fn`, which may wait on the calls
    /// it makes, is an `async func`.
    pub asyncness: bool,
    /// Its law, as `[laws]` names it, which the WIT shows in its
    /// documentation, for readers.
    pub law: String,
    /// Its documentation, line by line.
    pub docs: Vec<String>,
    /// Its parameters: WIT name and type.
    pub params: Vec<(String, String)>,
    /// Its result type, if it returns a value.
    pub result: Option<String>,
}

/// A world's name in its parts: `example:pi/service@0.1.0` gives
/// `example:pi`, `service` and `0.1.0`.
pub(crate) fn world_parts(world: &str) -> Result<(&str, &str, &str), String> {
    let (package, rest) = world.split_once('/').ok_or_else(|| {
        format!("`{world}` is not a world name such as `example:pi/service@0.1.0`")
    })?;
    let (name, version) = rest
        .split_once('@')
        .ok_or_else(|| format!("`{world}` has no version; name it as `{package}/{rest}@0.1.0`"))?;
    Ok((package, name, version))
}

/// The WIT file of a service's own interface: the package of `world`
/// (`example:pi/service@0.1.0`), the interface `interface`, and the world,
/// which includes the user world, exports the interface and the service's
/// other exports, and imports its imports, all as the manifest lists them.
pub(crate) fn interface_file(
    world: &str,
    interface: &str,
    docs: &[String],
    functions: &[WitFunction],
    uses: &Uses,
    other_exports: &[String],
    imports: &[String],
) -> Result<String, String> {
    let (package, world_name, version) = world_parts(world)?;
    let mut out = String::new();
    out.push_str(
        "// Written by #[noxerve::service] from the service's impl. Change the\n\
         // code, not this file; `NOXERVE_WIT=write cargo build` writes it again.\n",
    );
    out.push_str(&format!("package {package}@{version};\n\n"));
    for line in docs {
        out.push_str(&doc_line("", line));
    }
    out.push_str(&format!("interface {interface} {{\n"));
    // A platform type comes from its interface: `failure` from level 2's
    // `call`, the others from level 1's `types`.
    let (call, types): (Vec<&str>, Vec<&str>) = uses.iter().copied().partition(|u| *u == "failure");
    if !types.is_empty() {
        out.push_str(&format!(
            "    use noxerve:platform/types@{}.{{{}}};\n",
            crate::PLATFORM_VERSION,
            types.join(", ")
        ));
    }
    if !call.is_empty() {
        out.push_str(&format!(
            "    use noxerve:platform/call@{}.{{{}}};\n",
            crate::LEVEL_TWO,
            call.join(", ")
        ));
    }
    for (i, f) in functions.iter().enumerate() {
        if i > 0 || !uses.is_empty() {
            out.push('\n');
        }
        out.push_str(&doc_line("    ", &format!("Law: {}.", f.law)));
        if !f.docs.is_empty() {
            out.push_str("    ///\n");
        }
        for line in &f.docs {
            out.push_str(&doc_line("    ", line));
        }
        let params: Vec<String> = f.params.iter().map(|(n, t)| format!("{n}: {t}")).collect();
        let result = f
            .result
            .as_ref()
            .map(|r| format!(" -> {r}"))
            .unwrap_or_default();
        out.push_str(&format!(
            "    {}: {}func({}){result};\n",
            f.name,
            if f.asyncness { "async " } else { "" },
            params.join(", ")
        ));
    }
    out.push_str("}\n\n");
    out.push_str(&format!(
        "world {world_name} {{\n    include noxerve:platform/service-worker@{};\n",
        crate::LEVEL_TWO
    ));
    for import in imports {
        out.push_str(&format!("    import {import};\n"));
    }
    for export in other_exports {
        out.push_str(&format!("    export {export};\n"));
    }
    out.push_str(&format!("    export {interface};\n}}\n"));
    Ok(out)
}

/// One `///` line, indented.
fn doc_line(indent: &str, line: &str) -> String {
    if line.is_empty() {
        format!("{indent}///\n")
    } else {
        format!("{indent}/// {line}\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wit(ty: &str) -> Result<String, String> {
        let ty: syn::Type = syn::parse_str(ty).unwrap();
        wit_type(&ty, &mut Uses::new(), false)
    }

    #[test]
    fn names_are_kebab_case() {
        assert_eq!(kebab("left_in_all"), "left-in-all");
        assert_eq!(kebab("ShopFront"), "shop-front");
        assert_eq!(kebab("Pi"), "pi");
        assert_eq!(kebab("r#type"), "type");
    }

    #[test]
    fn maps_rust_types_as_wit_bindgen_does() {
        for (rust, want) in [
            ("u64", "u64"),
            ("i32", "s32"),
            ("String", "string"),
            ("Vec<u8>", "list<u8>"),
            ("Option<Vec<String>>", "option<list<string>>"),
            ("noxerve::Result<String>", "result<string, failure>"),
            ("Result<u8, Error>", "result<u8, failure>"),
            ("Result<(), String>", "result<_, string>"),
            ("(u32, bool)", "tuple<u32, bool>"),
            ("Callable", "callable"),
        ] {
            assert_eq!(wit(rust).as_deref(), Ok(want), "{rust}");
        }
        assert!(wit("HashMap<String, u64>").unwrap_err().contains("wit = "));
        assert!(wit("&str").is_err());
        let ty: syn::Type = syn::parse_str("Vec<ShopItem>").unwrap();
        assert_eq!(
            wit_type(&ty, &mut Uses::new(), true).as_deref(),
            Ok("list<shop-item>")
        );
    }

    #[test]
    fn writes_an_interface_and_its_world() {
        let mut uses = Uses::new();
        uses.insert("failure");
        uses.insert("callable");
        let functions = [
            WitFunction {
                name: "hits".into(),
                asyncness: false,
                law: "read-only".into(),
                docs: vec!["How many.".into()],
                params: vec![("chunk".into(), "u64".into())],
                result: Some("u64".into()),
            },
            WitFunction {
                name: "reset".into(),
                asyncness: true,
                law: "once".into(),
                docs: vec![],
                params: vec![],
                result: None,
            },
        ];
        let text = interface_file(
            "example:pi/service@0.1.0",
            "pi",
            &["Pi.".into()],
            &functions,
            &uses,
            &["noxerve:platform/holds@0.1.0".into()],
            &[],
        )
        .unwrap();
        let want = "\
// Written by #[noxerve::service] from the service's impl. Change the
// code, not this file; `NOXERVE_WIT=write cargo build` writes it again.
package example:pi@0.1.0;

/// Pi.
interface pi {
    use noxerve:platform/types@0.1.0.{callable};
    use noxerve:platform/call@1.2.0.{failure};

    /// Law: read-only.
    ///
    /// How many.
    hits: func(chunk: u64) -> u64;

    /// Law: once.
    reset: async func();
}

world service {
    include noxerve:platform/service-worker@1.2.0;
    export noxerve:platform/holds@0.1.0;
    export pi;
}
";
        assert_eq!(text, want);
        let platform = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../wit");
        let mut resolve = crate::platform_resolve(&platform).unwrap();
        let pkg = resolve.push_str("pi.wit", &text).unwrap();
        resolve.select_world(&[pkg], Some("service")).unwrap();
    }
}
