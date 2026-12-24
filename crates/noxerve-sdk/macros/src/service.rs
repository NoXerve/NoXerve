//! `#[noxerve::service]` on a service's struct and on its `impl`.

use std::collections::BTreeMap;

use proc_macro2::{Literal, Span, TokenStream};
use quote::{ToTokens, format_ident, quote};
use syn::spanned::Spanned;

use crate::wit::{self, Uses, WitFunction};
use crate::{bindings, service_world};

/// The attribute's expansion, on a struct or an `impl`.
pub(crate) fn expand(args: TokenStream, item: TokenStream) -> TokenStream {
    match syn::parse2::<syn::Item>(item.clone()) {
        Ok(syn::Item::Struct(s)) => on_struct(args, s),
        Ok(syn::Item::Impl(i)) => on_impl(args, i),
        Ok(other) => {
            let e = syn::Error::new_spanned(
                &other,
                "`#[noxerve::service]` goes on a service's struct and on its `impl`",
            );
            with_error(other.into_token_stream(), e)
        }
        Err(e) => with_error(item, e),
    }
}

/// `item`, followed by the compile error `e`.
fn with_error(item: TokenStream, e: syn::Error) -> TokenStream {
    let e = e.to_compile_error();
    quote!(#item #e)
}

/// Adds `e` to the errors found so far.
fn push(errors: &mut Option<syn::Error>, e: syn::Error) {
    match errors {
        Some(errors) => errors.combine(e),
        None => *errors = Some(e),
    }
}

/// The attribute's arguments: `name = "value"` pairs, of the names `allowed`.
fn args(args: TokenStream, allowed: &[&str]) -> syn::Result<BTreeMap<String, String>> {
    let mut found = BTreeMap::new();
    let parser = syn::meta::parser(|meta| {
        let name = meta
            .path
            .get_ident()
            .map(ToString::to_string)
            .filter(|n| allowed.contains(&n.as_str()));
        let Some(name) = name else {
            let expected: Vec<String> = allowed.iter().map(|a| format!("`{a} = \"..\"`")).collect();
            return Err(meta.error(format!("expected {}", expected.join(" or "))));
        };
        found.insert(name, meta.value()?.parse::<syn::LitStr>()?.value());
        Ok(())
    });
    syn::parse::Parser::parse2(parser, args)?;
    Ok(found)
}

/// On the struct: the bindings and platform exports, and the value the
/// service's functions run on.
fn on_struct(arguments: TokenStream, item: syn::ItemStruct) -> TokenStream {
    let world = match args(arguments, &["world"]) {
        Ok(mut a) => a.remove("world"),
        Err(e) => return with_error(item.into_token_stream(), e),
    };
    if let Some(field) = item.fields.iter().next() {
        let (span, name) = match &field.ident {
            Some(ident) => (ident.span(), ident.to_string()),
            None => (field.span(), "0".to_string()),
        };
        let e = syn::Error::new(
            span,
            format!(
                "`{name}`: a service's struct has no fields in this version of the SDK; \
                 declare state, holds and imports in manifest.toml"
            ),
        );
        return with_error(item.into_token_stream(), e);
    }
    if !item.generics.params.is_empty() {
        let e = syn::Error::new_spanned(
            &item.generics,
            "a service's struct has no generic parameters",
        );
        return with_error(item.into_token_stream(), e);
    }
    let sw = match service_world(world) {
        Ok(sw) => sw,
        Err(msg) => {
            return with_error(
                item.into_token_stream(),
                syn::Error::new(Span::call_site(), msg),
            );
        }
    };
    let ty = &item.ident;
    let code: TokenStream = match bindings(&ty.to_string(), &sw).parse() {
        Ok(code) => code,
        Err(e) => {
            let e = syn::Error::new(Span::call_site(), format!("bad expansion: {e}"));
            return with_error(item.into_token_stream(), e);
        }
    };
    let value = match item.fields {
        syn::Fields::Unit => quote!(#ty),
        _ => quote!(#ty {}),
    };
    quote! {
        #item
        #code
        impl ::noxerve::__private::View for #ty {
            fn view() -> &'static Self {
                &#value
            }
        }
    }
}

/// A function's law, as its attribute states it.
#[derive(Clone)]
enum Law {
    ReadOnly,
    Idempotent,
    /// `once`, with the parameter that is its effect key, if any.
    Once(Option<syn::Ident>),
}

/// What an attribute in the `impl` marks a function as.
enum Mark {
    Law(Law),
    Start,
    Stop,
}

/// The marks the attribute reads, bare or under `noxerve::`.
const MARKS: [&str; 5] = ["read_only", "idempotent", "once", "start", "stop"];

/// The mark `path` names, if it names one.
fn mark_name(path: &syn::Path) -> Option<String> {
    let segments: Vec<String> = path.segments.iter().map(|s| s.ident.to_string()).collect();
    let name = match segments.as_slice() {
        [name] => name,
        [ns, name] if ns == "noxerve" => name,
        _ => return None,
    };
    MARKS.contains(&name.as_str()).then(|| name.clone())
}

fn parse_mark(name: &str, attr: &syn::Attribute) -> syn::Result<Mark> {
    let bare = matches!(attr.meta, syn::Meta::Path(_));
    match name {
        "once" if !bare => {
            let mut key = None;
            attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("key") {
                    key = Some(meta.value()?.parse::<syn::Ident>()?);
                    Ok(())
                } else {
                    Err(meta.error("expected `#[once(key = <parameter>)]`"))
                }
            })?;
            Ok(Mark::Law(Law::Once(key)))
        }
        _ if !bare => Err(syn::Error::new_spanned(
            attr,
            format!("`#[{name}]` takes no arguments"),
        )),
        "read_only" => Ok(Mark::Law(Law::ReadOnly)),
        "idempotent" => Ok(Mark::Law(Law::Idempotent)),
        "once" => Ok(Mark::Law(Law::Once(None))),
        "start" => Ok(Mark::Start),
        _ => Ok(Mark::Stop),
    }
}

/// Removes the marks from `attrs`, and returns them.
fn take_marks(attrs: &mut Vec<syn::Attribute>) -> syn::Result<Vec<(Mark, Span)>> {
    let mut marks = Vec::new();
    let mut errors = None;
    attrs.retain(|attr| {
        let Some(name) = mark_name(attr.path()) else {
            return true;
        };
        match parse_mark(&name, attr) {
            Ok(mark) => marks.push((mark, attr.span())),
            Err(e) => push(&mut errors, e),
        }
        false
    });
    match errors {
        Some(e) => Err(e),
        None => Ok(marks),
    }
}

/// A function of the `impl` that the service exports, or runs as a hook.
struct Function {
    ident: syn::Ident,
    asyncness: bool,
    /// Its parameters' types, after `&self`.
    params: Vec<syn::Type>,
    /// Its parameters' names, where a parameter is a plain name.
    names: Vec<Option<syn::Ident>>,
    output: syn::ReturnType,
    /// Its documentation, line by line.
    docs: Vec<String>,
}

impl Function {
    /// `name`, with its arguments in `args`.
    fn call(&self, ty: &syn::Ident, args: &[syn::Ident]) -> TokenStream {
        let name = &self.ident;
        let call = quote!(<#ty as ::noxerve::__private::View>::view().#name(#(#args),*));
        if self.asyncness {
            quote!(::noxerve::__private::block_on(#call))
        } else {
            call
        }
    }
}

/// Reads a function the attribute exports or runs: it takes `&self`, has
/// no generic parameters, and is not `const` or `unsafe`.
fn function(f: &syn::ImplItemFn) -> syn::Result<Function> {
    let sig = &f.sig;
    let by_ref = matches!(
        sig.receiver().map(|r| &r.kind),
        Some(syn::ReceiverKind::Reference(_, _, None))
    );
    if !by_ref {
        return Err(syn::Error::new_spanned(
            &sig.ident,
            format!("`{}` takes `&self`, the service, first", sig.ident),
        ));
    }
    if !sig.generics.params.is_empty() || sig.constness.is_some() || sig.variadic.is_some() {
        return Err(syn::Error::new_spanned(
            &sig.ident,
            format!(
                "`{}` is called through the service's interface: no generic parameters, \
                 `const` or variadic parameters",
                sig.ident
            ),
        ));
    }
    let mut params = Vec::new();
    let mut names = Vec::new();
    for arg in sig.inputs.iter().skip(1) {
        if let syn::FnArg::Typed(pt) = arg {
            params.push((*pt.ty).clone());
            names.push(match &*pt.pat {
                syn::Pat::Ident(p) => Some(p.ident.clone()),
                _ => None,
            });
        }
    }
    Ok(Function {
        ident: sig.ident.clone(),
        asyncness: sig.asyncness.is_some(),
        params,
        names,
        output: sig.output.clone(),
        docs: wit::doc_lines(&f.attrs),
    })
}

/// A Rust name as its WIT name: `left_in_all` gives `left-in-all`.
fn wit_name(ident: &syn::Ident) -> String {
    wit::kebab(&ident.to_string())
}

/// A WIT name as wit-bindgen names its module: snake case, and a Rust
/// keyword followed by `_`.
fn bindgen_ident(name: &str) -> syn::Ident {
    const KEYWORDS: &[&str] = &[
        "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum",
        "extern", "false", "fn", "for", "gen", "if", "impl", "in", "let", "loop", "match", "mod",
        "move", "mut", "pub", "ref", "return", "self", "static", "struct", "super", "trait",
        "true", "type", "unsafe", "use", "where", "while", "abstract", "become", "box", "do",
        "final", "macro", "override", "priv", "try", "typeof", "unsized", "virtual", "yield",
    ];
    let snake = name.replace('-', "_");
    if KEYWORDS.contains(&snake.as_str()) {
        format_ident!("{snake}_")
    } else {
        format_ident!("{snake}")
    }
}

/// The path of the `Guest` trait wit-bindgen generates for the exported
/// interface `full` (`example:pi/pi@0.1.0`).
fn guest_path(full: &str) -> TokenStream {
    let unversioned = full.split_once('@').map_or(full, |(n, _)| n);
    let (package, interface) = unversioned.split_once('/').unwrap_or(("", unversioned));
    let (namespace, package) = package.split_once(':').unwrap_or(("", package));
    let [namespace, package, interface] = [namespace, package, interface].map(bindgen_ident);
    quote!(self::exports::#namespace::#package::#interface::Guest)
}

/// On the `impl`: the interface's `Guest` implementation, the lifecycle
/// hooks, and the laws, kept in the component.
fn on_impl(arguments: TokenStream, mut item: syn::ItemImpl) -> TokenStream {
    let mut errors = None;
    let named = match args(arguments, &["world", "interface", "wit"]) {
        Ok(named) => named,
        Err(e) => {
            push(&mut errors, e);
            BTreeMap::new()
        }
    };
    let ty = match &*item.self_ty {
        syn::Type::Path(p) if p.qself.is_none() => p.path.get_ident().cloned(),
        _ => None,
    };
    let ty = match ty {
        Some(ty) if item.trait_.is_none() && item.generics.params.is_empty() => ty,
        _ => {
            let e = syn::Error::new_spanned(
                &item.self_ty,
                "`#[noxerve::service]` goes on `impl <Service>`, without a trait or generic parameters",
            );
            return with_error(item.into_token_stream(), e);
        }
    };

    let mut exported: Vec<(Function, Law)> = Vec::new();
    let mut start = None;
    let mut stop = None;
    for impl_item in &mut item.items {
        let syn::ImplItem::Fn(f) = impl_item else {
            continue;
        };
        let marks = match take_marks(&mut f.attrs) {
            Ok(marks) => marks,
            Err(e) => {
                push(&mut errors, e);
                continue;
            }
        };
        let is_pub = matches!(f.vis, syn::Visibility::Public(_));
        let ident = f.sig.ident.clone();
        let mut marks = marks.into_iter();
        let Some((mark, _)) = marks.next() else {
            if is_pub {
                push(
                    &mut errors,
                    syn::Error::new_spanned(
                        &ident,
                        "every exported function needs a law: add `#[read_only]`, \
                         `#[idempotent]` or `#[once]`",
                    ),
                );
            }
            continue;
        };
        if let Some((_, span)) = marks.next() {
            push(
                &mut errors,
                syn::Error::new(span, format!("`{ident}` has one law, or is one hook")),
            );
            continue;
        }
        let function = match function(f) {
            Ok(function) => function,
            Err(e) => {
                push(&mut errors, e);
                continue;
            }
        };
        match mark {
            Mark::Law(law) => {
                if !is_pub {
                    push(
                        &mut errors,
                        syn::Error::new_spanned(
                            &ident,
                            format!(
                                "a law marks an exported function: make `{ident}` `pub`, \
                                 or remove the law from this helper"
                            ),
                        ),
                    );
                    continue;
                }
                if let Law::Once(Some(key)) = &law
                    && !function.names.iter().flatten().any(|n| n == key)
                {
                    push(
                        &mut errors,
                        syn::Error::new_spanned(
                            key,
                            format!("the effect key `{key}` is not a parameter of `{ident}`"),
                        ),
                    );
                    continue;
                }
                exported.push((function, law));
            }
            Mark::Start | Mark::Stop if !function.params.is_empty() => push(
                &mut errors,
                syn::Error::new_spanned(&ident, format!("`{ident}` takes only `&self`")),
            ),
            Mark::Start => start = Some(function),
            Mark::Stop => stop = Some(function),
        }
    }
    if let Some(e) = errors {
        return with_error(item.into_token_stream(), e);
    }

    if named.contains_key("wit") {
        if named.contains_key("interface") {
            push(
                &mut errors,
                syn::Error::new(
                    Span::call_site(),
                    "`wit` names an interface written in WIT, and `interface` one the `impl` \
                     writes: give one",
                ),
            );
        }
        if let Some(hook) = start.as_ref().or(stop.as_ref()) {
            push(
                &mut errors,
                syn::Error::new_spanned(
                    &hook.ident,
                    "the hooks go in the `impl` of the service's own interface, or in its \
                     own `impl noxerve::Service`",
                ),
            );
        }
    }
    if let Some(e) = errors {
        return with_error(item.into_token_stream(), e);
    }
    let docs = wit::doc_lines(&item.attrs);

    match generate(&ty, &named, &docs, &exported, start.as_ref(), stop.as_ref()) {
        Ok(code) => quote!(#item #code),
        Err(e) => with_error(item.into_token_stream(), e),
    }
}

/// The code the attribute adds after the `impl`.
fn generate(
    ty: &syn::Ident,
    named: &BTreeMap<String, String>,
    docs: &[String],
    exported: &[(Function, Law)],
    start: Option<&Function>,
    stop: Option<&Function>,
) -> syn::Result<TokenStream> {
    // The interface, and what else the `impl` needs: written from the
    // `impl` and checked against wit/, or written in WIT and the `impl`
    // checked against it.
    let (full, extra) = match named.get("wit") {
        Some(given) => (given_interface(given, exported)?, TokenStream::new()),
        None => own_interface(named, docs, exported)?,
    };
    let full = &full;

    // The `Guest` implementation: each function forwards to the service's.
    let guest = guest_path(full);
    let methods = exported.iter().map(|(f, _)| {
        let name = &f.ident;
        let args: Vec<syn::Ident> = (0..f.params.len())
            .map(|i| format_ident!("__arg{i}"))
            .collect();
        let params = &f.params;
        let output = &f.output;
        let call = f.call(ty, &args);
        quote! {
            fn #name(#(#args: #params),*) #output {
                #call
            }
        }
    });

    // The lifecycle hooks.
    let start = start.map(|f| {
        let call = f.call(ty, &[]);
        quote! {
            fn start() -> ::core::result::Result<(), ::noxerve::Error> {
                #call
            }
        }
    });
    let stop = stop.map(|f| {
        let call = f.call(ty, &[]);
        quote! {
            fn stop() {
                #call
            }
        }
    });

    // The laws, as `[laws]` lines in a custom section of the component,
    // which `cargo noxerve pack` reads into the package's manifest.
    let mut laws = String::new();
    for (f, law) in exported {
        let key = format!("{full}#{}", wit_name(&f.ident));
        let law = match law {
            Law::ReadOnly => "\"read-only\"".to_string(),
            Law::Idempotent => "\"idempotent\"".to_string(),
            Law::Once(None) => "\"once\"".to_string(),
            Law::Once(Some(p)) => format!("{{ law = \"once\", effect-key = \"{}\" }}", wit_name(p)),
        };
        laws.push_str(&format!("{key:?} = {law}\n"));
    }
    let len = Literal::usize_unsuffixed(laws.len());
    let bytes = syn::LitByteStr::new(laws.as_bytes(), Span::call_site());
    let section = format_ident!(
        "__NOXERVE_LAWS_OF_{}_{}",
        ty.to_string().to_uppercase(),
        crate::short_name(full).replace('-', "_").to_uppercase()
    );

    // The hooks: the `impl` of the service's own interface implements
    // `noxerve::Service`, with the hooks it marks.
    let service = (!named.contains_key("wit")).then(|| {
        quote! {
            impl ::noxerve::Service for #ty {
                #start
                #stop
            }
        }
    });

    Ok(quote! {
        impl #guest for #ty {
            #(#methods)*
        }

        #service
        #extra

        #[cfg_attr(target_family = "wasm", unsafe(link_section = "noxerve:laws"))]
        #[doc(hidden)]
        pub static #section: [u8; #len] = *#bytes;
    })
}

/// The error at the attribute, with `msg`.
fn at_attribute(msg: impl std::fmt::Display) -> syn::Error {
    syn::Error::new(Span::call_site(), msg)
}

/// The service's own interface, which the `impl` writes: checks that
/// `wit/<interface>.wit` is what it writes, or writes it when
/// `NOXERVE_WIT=write`. Gives its full name, and the code that rebuilds the
/// crate when `NOXERVE_WIT` changes.
fn own_interface(
    named: &BTreeMap<String, String>,
    docs: &[String],
    exported: &[(Function, Law)],
) -> syn::Result<(String, TokenStream)> {
    let (dir, manifest_path, manifest, world) =
        crate::manifest_and_world(named.get("world").cloned()).map_err(at_attribute)?;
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

/// `()`.
fn is_unit(ty: &syn::Type) -> bool {
    matches!(ty, syn::Type::Tuple(t) if t.elems.is_empty())
}

/// A shared interface, written in WIT and named `given`: checks that the
/// `impl` has its functions, with its parameters and results. Gives its
/// full name.
fn given_interface(given: &str, exported: &[(Function, Law)]) -> syn::Result<String> {
    let dir = crate::service_dir().map_err(at_attribute)?;
    let platform = crate::platform_wit();
    let own = dir.join("wit");
    let mut resolve = wit_parser::Resolve::default();
    resolve
        .push_dir(&platform)
        .map_err(|e| at_attribute(format!("{}: {e:#}", platform.display())))?;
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
        None => Ok(given.to_string()),
    }
}
