//! The interface an `impl` implements: the service's own, written in WIT
//! from the `impl`, or one written in WIT that the `impl` is checked
//! against.

use std::collections::{BTreeMap, BTreeSet};

use proc_macro2::TokenStream;
use quote::{ToTokens, quote};

use crate::service::{Function, Law, at_attribute, push, wit_name};
use crate::wit::{self, Uses, WitFunction};

/// The service's own interface, which the `impl` writes: checks that
/// `wit/<interface>.wit` is what it writes, or writes it when
/// `NOXERVE_WIT=write`. Gives its full name, and the code that rebuilds the
/// crate when `NOXERVE_WIT` changes.
pub(crate) fn own_interface(
    named: &BTreeMap<String, String>,
    docs: &[String],
    exported: &[(Function, Law)],
) -> syn::Result<(String, TokenStream)> {
    let (dir, manifest_path, manifest, world) =
        crate::manifest_and_world(named.get("world").cloned()).map_err(at_attribute)?;
    laws_in_one_place(&manifest_path, &manifest)?;
    let (package, _, version) = wit::world_parts(&world).map_err(at_attribute)?;
    let list = |key: &str| -> Vec<String> {
        manifest
            .get("interfaces")
            .and_then(|i| i.get(key))
            .and_then(|l| l.as_array())
            .map(|l| {
                l.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    };
    let (exports, imports) = (list("exports"), list("imports"));
    let own_package = format!("{package}/");
    let ours: Vec<&String> = exports
        .iter()
        .filter(|e| e.starts_with(&own_package))
        .collect();
    let interface = match (named.get("interface"), ours.as_slice()) {
        (Some(name), _) => name.clone(),
        (None, [one]) => crate::short_name(one).to_string(),
        (None, _) => {
            return Err(at_attribute(format!(
                "{} lists {} interfaces of `{package}` in [interfaces].exports; name the one \
                 this `impl` writes: `#[noxerve::service(interface = \"..\")]`",
                manifest_path.display(),
                ours.len()
            )));
        }
    };
    let full = format!("{package}/{interface}@{version}");
    if !exports.contains(&full) {
        return Err(at_attribute(format!(
            "{} does not list `{full}` in [interfaces].exports",
            manifest_path.display()
        )));
    }

    // The interface's functions, in WIT.
    let mut uses = Uses::new();
    let mut functions = Vec::new();
    let mut errors = None;
    for (f, law) in exported {
        let mut params = Vec::new();
        for (ty, name) in f.params.iter().zip(&f.names) {
            let Some(name) = name else {
                push(
                    &mut errors,
                    syn::Error::new_spanned(
                        ty,
                        "an exported function's parameters are plain names, which the \
                         interface gives them",
                    ),
                );
                continue;
            };
            match wit::wit_type(ty, &mut uses, false) {
                Ok(t) => params.push((wit_name(name), t)),
                Err(msg) => push(&mut errors, syn::Error::new_spanned(ty, msg)),
            }
        }
        let result = match &f.output {
            syn::ReturnType::Type(_, ty) if !is_unit(ty) => {
                match wit::wit_type(ty, &mut uses, false) {
                    Ok(t) => Some(t),
                    Err(msg) => {
                        push(&mut errors, syn::Error::new_spanned(ty, msg));
                        None
                    }
                }
            }
            _ => None,
        };
        functions.push(WitFunction {
            name: wit_name(&f.ident),
            asyncness: f.asyncness,
            law: match law {
                Law::ReadOnly => "read-only".into(),
                Law::Idempotent => "idempotent".into(),
                Law::Once(None) => "once".into(),
                Law::Once(Some(key)) => format!("once, with the effect key `{}`", wit_name(key)),
            },
            docs: f.docs.clone(),
            params,
            result,
        });
    }
    if let Some(e) = errors {
        return Err(e);
    }
    let others: Vec<String> = exports.iter().filter(|e| **e != full).cloned().collect();
    let text = wit::interface_file(
        &world, &interface, docs, &functions, &uses, &others, &imports,
    )
    .map_err(at_attribute)?;

    // The file in wit/: the same, or written again.
    let file = format!("wit/{interface}.wit");
    let path = dir.join(&file);
    let found = std::fs::read_to_string(&path)
        .ok()
        .map(|t| t.replace("\r\n", "\n"));
    if found.as_deref() != Some(text.as_str()) {
        if std::env::var("NOXERVE_WIT").as_deref() == Ok("write") {
            std::fs::create_dir_all(dir.join("wit"))
                .and_then(|()| std::fs::write(&path, &text))
                .map_err(|e| at_attribute(format!("cannot write {}: {e}", path.display())))?;
            return Err(at_attribute(format!(
                "wrote {file} from this `impl`; build again, without `NOXERVE_WIT`, to build \
                 with it"
            )));
        }
        let why = match &found {
            None => format!("{file} does not exist"),
            Some(found) => {
                let (mut theirs, mut ours) = (found.lines(), text.lines());
                let mut line = 1;
                loop {
                    match (theirs.next(), ours.next()) {
                        (Some(a), Some(b)) if a == b => line += 1,
                        (a, b) => {
                            let show = |l: Option<&str>| {
                                l.map_or("the end of the file".to_string(), |l| {
                                    format!("`{}`", l.trim())
                                })
                            };
                            break format!(
                                "{file} is not the WIT this `impl` writes: at line {line}, \
                                 the file has {}, and the `impl` writes {}",
                                show(a),
                                show(b)
                            );
                        }
                    }
                }
            }
        };
        return Err(at_attribute(format!(
            "{why}; write it again with `NOXERVE_WIT=write cargo build`"
        )));
    }
    let rebuild = quote! {
        const _: ::core::option::Option<&str> = ::core::option_env!("NOXERVE_WIT");
    };
    Ok((full, rebuild))
}

/// Refuses a manifest with a `[laws]` table: the laws are in the code.
fn laws_in_one_place(manifest_path: &std::path::Path, manifest: &toml::Table) -> syn::Result<()> {
    if manifest.contains_key("laws") {
        return Err(at_attribute(format!(
            "{} has a [laws] table, and this `impl` states its laws in the code: declare each law \
             in one place; with laws in the code, the manifest has no [laws] table",
            manifest_path.display()
        )));
    }
    Ok(())
}

/// `()`.
fn is_unit(ty: &syn::Type) -> bool {
    matches!(ty, syn::Type::Tuple(t) if t.elems.is_empty())
}

/// A shared interface, written in WIT and named `given`: checks that the
/// `impl` has its functions, with its parameters and results. Gives its
/// full name, and the functions whose types a typed call cannot carry.
pub(crate) fn given_interface(
    named: &BTreeMap<String, String>,
    given: &str,
    exported: &[(Function, Law)],
) -> syn::Result<(String, BTreeSet<String>)> {
    let (dir, manifest_path, manifest, _) =
        crate::manifest_and_world(named.get("world").cloned()).map_err(at_attribute)?;
    laws_in_one_place(&manifest_path, &manifest)?;
    let platform = crate::platform_wit();
    let own = dir.join("wit");
    let mut resolve = crate::platform_resolve(&platform).map_err(at_attribute)?;
    resolve
        .push_dir(&own)
        .map_err(|e| at_attribute(format!("{}: {e:#}", own.display())))?;
    let id = resolve
        .interfaces
        .iter()
        .map(|(id, _)| id)
        .find(|id| resolve.id_of(*id).as_deref() == Some(given))
        .ok_or_else(|| {
            at_attribute(format!(
                "wit/ and its deps have no interface `{given}`; name it in full, as \
                 `example:shop/cart@1.0.0`"
            ))
        })?;

    let mut errors = None;
    let functions = &resolve.interfaces[id].functions;
    let uncarried = functions
        .iter()
        .filter(|(_, f)| {
            !f.params
                .iter()
                .all(|p| crate::values::carried(&resolve, &p.ty))
                || f.result
                    .as_ref()
                    .is_some_and(|t| !crate::values::carried(&resolve, t))
        })
        .map(|(name, _)| name.clone())
        .collect();
    for (name, f) in functions {
        if name.starts_with('[') {
            push(
                &mut errors,
                at_attribute(format!(
                    "`{given}` has a resource, `{name}`: implement its `Guest` by hand, \
                     with the laws in [laws]"
                )),
            );
            continue;
        }
        let Some((ours, _)) = exported.iter().find(|(e, _)| wit_name(&e.ident) == *name) else {
            push(
                &mut errors,
                at_attribute(format!(
                    "`{given}#{name}` has no `pub` function in this `impl`"
                )),
            );
            continue;
        };
        if ours.asyncness != f.kind.is_async() {
            let (wit, rust) = if f.kind.is_async() {
                ("an `async func`", "a plain `fn`")
            } else {
                ("a plain `func`", "an `async fn`")
            };
            push(
                &mut errors,
                syn::Error::new_spanned(
                    &ours.ident,
                    format!(
                        "`{name}` is {wit} in `{given}`, and {rust} here: a function that \
                         waits on calls is `async` in both"
                    ),
                ),
            );
            continue;
        }
        if ours.params.len() != f.params.len() {
            push(
                &mut errors,
                syn::Error::new_spanned(
                    &ours.ident,
                    format!(
                        "`{name}` takes {} parameters in `{given}`, and {} here",
                        f.params.len(),
                        ours.params.len()
                    ),
                ),
            );
            continue;
        }
        let mut uses = Uses::new();
        for (ty, param) in ours.params.iter().zip(&f.params) {
            let want = wit::resolved_type(&resolve, &param.ty);
            let have = wit::wit_type(ty, &mut uses, true);
            if have.as_deref() != Ok(want.as_str()) {
                push(
                    &mut errors,
                    syn::Error::new_spanned(
                        ty,
                        format!(
                            "`{name}`'s parameter `{}` is `{want}` in `{given}`; this type is {}",
                            param.name,
                            have.map_or_else(|e| e, |t| format!("`{t}` in WIT"))
                        ),
                    ),
                );
            }
        }
        let want = f.result.as_ref().map(|t| wit::resolved_type(&resolve, t));
        let (have, span) = match &ours.output {
            syn::ReturnType::Type(_, ty) if !is_unit(ty) => (
                Some(wit::wit_type(ty, &mut uses, true)),
                ty.into_token_stream(),
            ),
            _ => (None, ours.ident.to_token_stream()),
        };
        let same = match (&have, &want) {
            (None, None) => true,
            (Some(Ok(h)), Some(w)) => h == w,
            _ => false,
        };
        if !same {
            let want = want.map_or("no result".to_string(), |w| format!("`{w}`"));
            let have = match have {
                None => "none here".to_string(),
                Some(Ok(t)) => format!("`{t}` here"),
                Some(Err(e)) => e,
            };
            push(
                &mut errors,
                syn::Error::new_spanned(
                    span,
                    format!("`{name}` returns {want} in `{given}`, and {have}"),
                ),
            );
        }
    }
    for (e, _) in exported {
        if !functions.contains_key(&wit_name(&e.ident)) {
            push(
                &mut errors,
                syn::Error::new_spanned(
                    &e.ident,
                    format!("`{given}` has no function `{}`", wit_name(&e.ident)),
                ),
            );
        }
    }
    match errors {
        Some(e) => Err(e),
        None => Ok((given.to_string(), uncarried)),
    }
}
