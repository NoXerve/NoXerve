//! `#[noxerve::service]` on a service's struct and on its `impl`.

use std::collections::{BTreeMap, BTreeSet};

use proc_macro2::{Literal, Span, TokenStream};
use quote::{ToTokens, format_ident, quote, quote_spanned};
use syn::spanned::Spanned;

use crate::interface::{given_interface, own_interface};
use crate::wit;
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
pub(crate) fn push(errors: &mut Option<syn::Error>, e: syn::Error) {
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

/// The standard library's types with interior mutability, by name.
const INTERIOR: [&str; 9] = [
    "Cell",
    "RefCell",
    "UnsafeCell",
    "OnceCell",
    "LazyCell",
    "Mutex",
    "RwLock",
    "OnceLock",
    "LazyLock",
];

/// The crates whose cells, locks and atomics [`INTERIOR`] names.
const STANDARD: [&str; 3] = ["std", "core", "alloc"];

/// The first type with interior mutability that `ty` names, itself or in
/// its generic arguments, as it is written: a cell, a lock or an atomic
/// of the standard library. A bare name, such as `Cell`, counts as the
/// standard library's, as `use std::cell::Cell` brings it in; a path
/// counts only if it begins with `std`, `core` or `alloc`, so a type of
/// the service's own named `Cell` is left alone when its path is written.
/// The macro sees only names, so an alias or a wrapper type goes unseen.
fn interior(ty: &syn::Type) -> Option<String> {
    match ty {
        syn::Type::Path(p) if p.qself.is_none() => {
            let segments = &p.path.segments;
            let last = segments.last()?;
            let name = last.ident.to_string();
            let bare = segments.len() == 1 && p.path.leading_colon.is_none();
            let standard = bare || STANDARD.contains(&segments[0].ident.to_string().as_str());
            if standard && (INTERIOR.contains(&name.as_str()) || name.starts_with("Atomic")) {
                return Some(name);
            }
            segments.iter().find_map(|segment| {
                let syn::PathArguments::AngleBracketed(args) = &segment.arguments else {
                    return None;
                };
                args.args.iter().find_map(|arg| match arg {
                    syn::GenericArgument::Type(t) => interior(t),
                    _ => None,
                })
            })
        }
        syn::Type::Reference(r) => interior(&r.elem),
        syn::Type::Array(a) => interior(&a.elem),
        syn::Type::Slice(s) => interior(&s.elem),
        syn::Type::Paren(p) => interior(&p.elem),
        syn::Type::Group(g) => interior(&g.elem),
        syn::Type::Tuple(t) => t.elems.iter().find_map(interior),
        _ => None,
    }
}

/// On the struct: the view a service's functions run with, the bindings
/// and the platform exports.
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
        if let Some(cell) = interior(&field.ty) {
            let e = syn::Error::new_spanned(
                &field.ty,
                format!(
                    "`{name}`: `{cell}` is interior mutability, which would let one call \
                     change what another call sees; a worker runs several calls at once, \
                     each as if the others ran on other workers, so keep what calls share \
                     in declared state"
                ),
            );
            return with_error(item.into_token_stream(), e);
        }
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
        Err(msg) => return with_error(item.into_token_stream(), at_attribute(msg)),
    };
    let ty = &item.ident;
    let parse = |code: String| -> syn::Result<TokenStream> {
        code.parse()
            .map_err(|e| at_attribute(format!("bad expansion: {e}")))
    };

    // The second form: laws in [laws], and a `Guest` written by hand for
    // the struct itself.
    if sw.manifest.contains_key("laws") {
        // Its functions have no grade, since its laws are in [laws], so
        // state and holds open with every operation.
        let opens = quote! {
            #[allow(dead_code)]
            impl #ty {
                /// Opens the state object declared as `[state.<name>]`.
                /// Fails with `Error::NotFound` when the manifest does not
                /// declare it.
                pub fn state(
                    name: &str,
                ) -> ::core::result::Result<::noxerve::State, ::noxerve::Error> {
                    ::noxerve::State::<::noxerve::law::Changes>::__open(name)
                }

                /// Opens the hold declared as `[holds.<name>]`, of the
                /// instance `key` for a hold declared per key.
                pub fn holding(
                    name: &str,
                    key: ::core::option::Option<&[u8]>,
                ) -> ::core::result::Result<::noxerve::interim::hold::Holding, ::noxerve::Error> {
                    ::noxerve::interim::hold::Holding::__open(name, key)
                }
            }
        };
        return match parse(bindings(&ty.to_string(), &sw)) {
            Ok(code) => quote!(#item #opens #code),
            Err(e) => with_error(item.into_token_stream(), e),
        };
    }

    if sw.items.platform_exports.iter().any(|e| e == "holds") {
        let e = at_attribute(
            "a service whose laws are in its code has no `holds` export in this version of the \
             SDK; implement `noxerve::interim::Holds` with its laws in [laws] and its `Guest` by hand",
        );
        return with_error(item.into_token_stream(), e);
    }
    let exports = exports_type(ty);
    let hooks = format_ident!("__{}Hooks", ty);
    let code = match parse(bindings(&exports.to_string(), &sw)) {
        Ok(code) => code,
        Err(e) => return with_error(item.into_token_stream(), e),
    };
    let attrs = &item.attrs;
    let vis = &item.vis;
    let law = quote!(::noxerve::law::Law);
    let scope = quote!(::noxerve::__private::CallScope);
    let start = quote!(::noxerve::law::Start);
    quote! {
        #(#attrs)*
        #vis struct #ty<'call, G: #law = ::noxerve::law::Reads> {
            __scope: &'call #scope,
            __law: ::core::marker::PhantomData<fn() -> G>,
        }

        impl<'call, G: #law> ::core::clone::Clone for #ty<'call, G> {
            fn clone(&self) -> Self {
                *self
            }
        }

        impl<'call, G: #law> ::core::marker::Copy for #ty<'call, G> {}

        // A call is made from a view, and checked against its grade.
        impl<'call, G: #law> ::noxerve::calls::OfGrade for #ty<'call, G> {
            type Grade = G;
        }

        #[allow(dead_code)]
        impl<'call, G: #law> #ty<'call, G> {
            #[doc(hidden)]
            pub fn __noxerve_view(scope: &'call #scope) -> Self {
                Self { __scope: scope, __law: ::core::marker::PhantomData }
            }

            /// Opens the state object declared as `[state.<name>]` in the
            /// manifest, with this function's grade. A function that takes
            /// `&self` reads it, and one that takes `&mut self` also writes
            /// it. Fails with `Error::NotFound` when the manifest does not
            /// declare it.
            pub fn state(
                &self,
                name: &str,
            ) -> ::core::result::Result<::noxerve::State<G>, ::noxerve::Error> {
                ::noxerve::State::<G>::__open(name)
            }
        }

        #[doc(hidden)]
        #[allow(dead_code)]
        struct #exports;

        // The hooks' defaults; an `impl` with `#[start]` or `#[stop]`
        // gives the view methods of the same names, which come first.
        // Both run on the view of the grade `Start`, whose calls have no
        // deadline to inherit.
        #[doc(hidden)]
        #[allow(dead_code)]
        trait #hooks {
            fn __noxerve_start(
                &self,
            ) -> impl ::core::future::Future<Output = ::core::result::Result<(), ::noxerve::Error>>
            {
                async { ::core::result::Result::Ok(()) }
            }
            fn __noxerve_stop(&self) {}
        }

        impl<'call> #hooks for #ty<'call, #start> {}

        impl ::noxerve::Service for #exports {
            async fn start() -> ::core::result::Result<(), ::noxerve::Error> {
                let scope = #scope::new();
                let view = <#ty<'_, #start>>::__noxerve_view(&scope);
                view.__noxerve_start().await
            }

            fn stop() {
                let scope = #scope::new();
                let view = <#ty<'_, #start>>::__noxerve_view(&scope);
                view.__noxerve_stop()
            }
        }

        #code
    }
}

/// The type the generated exports are implemented for, beside the view.
fn exports_type(ty: &syn::Ident) -> syn::Ident {
    format_ident!("__{}Exports", ty)
}

/// A function's law, as its receiver states it. `&self` reads, and
/// `&mut self` changes something.
#[derive(Clone)]
pub(crate) enum Law {
    /// `&self`, the manifest's `read-only`.
    Reads,
    /// `&mut self`, the manifest's `once`. NoXerve runs each call at most
    /// once today; exactly once, under an effect key derived from the
    /// call's place in its call tree, is planned.
    Changes,
    /// `&mut self` with `#[once(key = <parameter>)]`, the manifest's `once`
    /// with that parameter, in WIT, as its effect key. Each value of the
    /// key runs once while its record is kept. It stays until NoXerve
    /// derives an effect key for every change.
    Keyed(String),
}

/// What an attribute in the `impl` marks a function as, one of the
/// `lifecycle` hooks or a function with an effect key.
enum Mark {
    Start,
    Stop,
    /// `#[once(key = <parameter>)]` on a function that takes `&mut self`.
    Key(syn::Ident),
}

/// The marks the attribute reads, bare or under `noxerve::`. They are the
/// hooks, `#[once(key = ..)]`, and the law attributes of earlier versions of
/// the SDK, which it refuses with what to write instead.
const MARKS: [&str; 5] = ["start", "stop", "read_only", "idempotent", "once"];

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
    match name {
        "read_only" => Err(syn::Error::new_spanned(
            attr,
            "`#[read_only]` is gone, since a function that reads takes `&self` and needs no attribute",
        )),
        "idempotent" => Err(syn::Error::new_spanned(
            attr,
            "`#[idempotent]` is gone, since a function that changes something takes `&mut self`; \
             its calls run at most once, and lose the retries and hedges `idempotent` gave, until \
             NoXerve derives an effect key for every change (step 6 of docs/sdk-next.md)",
        )),
        "once" if !matches!(attr.meta, syn::Meta::Path(_)) => {
            let mut key = None;
            attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("key") {
                    key = Some(meta.value()?.parse::<syn::Ident>()?);
                    Ok(())
                } else {
                    Err(meta.error("expected `#[once(key = <parameter>)]`"))
                }
            })?;
            key.map(Mark::Key).ok_or_else(|| {
                syn::Error::new_spanned(attr, "expected `#[once(key = <parameter>)]`")
            })
        }
        "once" => Err(syn::Error::new_spanned(
            attr,
            "`#[once]` is gone, since a function that changes something takes `&mut self`; its \
             calls run at most once today, and exactly once, under an effect key NoXerve derives, \
             is planned; until then `#[once(key = <parameter>)]` names an effect key",
        )),
        _ if !matches!(attr.meta, syn::Meta::Path(_)) => Err(syn::Error::new_spanned(
            attr,
            format!("`#[{name}]` takes no arguments"),
        )),
        "start" => Ok(Mark::Start),
        _ => Ok(Mark::Stop),
    }
}

/// An error for a receiver that is not written `&self` or `&mut self`,
/// such as `self: &mut Self` or `self` by value, since only those two forms
/// state a law.
fn receiver_form(f: &syn::ImplItemFn) -> Option<syn::Error> {
    let syn::FnArg::Receiver(receiver) = f.sig.inputs.first()? else {
        return None;
    };
    let ident = &f.sig.ident;
    match receiver.kind {
        syn::ReceiverKind::Reference(..) => None,
        _ => Some(syn::Error::new_spanned(
            receiver,
            format!(
                "`{ident}` takes `&self` if it reads, or `&mut self` if it changes something, \
                 written so, since the receiver states the law"
            ),
        )),
    }
}

/// The law `f`'s receiver states, and where it states it (the `mut` of
/// `&mut self`); and `f` with
/// its receiver made `&self`. The macro gives each call a view of its own,
/// so no other call shares it, and the grade of that view, not the
/// borrow, says what the function may do. A function that changes calls,
/// spreads and joins with its view shared, as a function that reads does.
/// `None` for a function without a `&self` or `&mut self` receiver.
fn receiver_law(f: &mut syn::ImplItemFn) -> Option<(Law, Span)> {
    let syn::FnArg::Receiver(receiver) = f.sig.inputs.first_mut()? else {
        return None;
    };
    let span = receiver.span();
    let syn::ReceiverKind::Reference(_, _, mutability) = &mut receiver.kind else {
        return None;
    };
    Some(match mutability.take() {
        Some(token) => (Law::Changes, token.span),
        None => (Law::Reads, span),
    })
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
            Ok(mark) => marks.push((mark, attr.path().span())),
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
pub(crate) struct Function {
    pub(crate) ident: syn::Ident,
    pub(crate) asyncness: bool,
    /// Its parameters' types, after `&self`.
    pub(crate) params: Vec<syn::Type>,
    /// Its parameters' names, where a parameter is a plain name.
    pub(crate) names: Vec<Option<syn::Ident>>,
    pub(crate) output: syn::ReturnType,
    /// Its documentation, line by line.
    pub(crate) docs: Vec<String>,
}

impl Function {
    /// The call of the function from its export: on a view of its law,
    /// which borrows a scope that ends with the call. An `async` function
    /// is an async export, which may wait on the calls it makes.
    fn call(&self, ty: &syn::Ident, law_ty: &TokenStream, args: &[syn::Ident]) -> TokenStream {
        let name = &self.ident;
        let body = body_name(name);
        let wait = self.asyncness.then(|| quote!(.await));
        let call = quote!(__view.#body(#(#args),*) #wait);
        quote! {
            let __scope = ::noxerve::__private::CallScope::new();
            let __view = <#ty<'_, #law_ty>>::__noxerve_view(&__scope);
            #call
        }
    }
}

/// Reads a function the attribute exports or runs, after
/// [`receiver_law`]: it takes `&self`, has no generic parameters, and is
/// not `const` or `unsafe`.
fn function(f: &syn::ImplItemFn) -> syn::Result<Function> {
    let sig = &f.sig;
    let by_ref = matches!(
        sig.receiver().map(|r| &r.kind),
        Some(syn::ReceiverKind::Reference(_, _, None))
    );
    if !by_ref {
        return Err(syn::Error::new_spanned(
            &sig.ident,
            format!(
                "`{}` takes `&self` first if it reads, or `&mut self` if it changes something",
                sig.ident
            ),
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
pub(crate) fn wit_name(ident: &syn::Ident) -> String {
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

/// The law's type, which is the grade of the view a function runs with.
fn law_type(law: &Law) -> TokenStream {
    match law {
        Law::Reads => quote!(::noxerve::law::Reads),
        Law::Changes | Law::Keyed(_) => quote!(::noxerve::law::Changes),
    }
}

/// The name of the function that holds an exported function's or a hook's
/// body, on the view of its grade.
fn body_name(ident: &syn::Ident) -> syn::Ident {
    format_ident!("__noxerve_{}", ident)
}

/// On the `impl`: the functions, on the view of each one's grade; the
/// interface's `Guest` implementation; and the laws, kept in the component.
///
/// An exported function's body runs on the view of its own law, and the
/// export runs it there. The `pub` method of its name is on every view
/// whose law may call it (`noxerve::law::CallableFrom`), and gives a typed
/// `Call` of the function. A helper is on every view, and a helper with a
/// law on the views of the laws that may do what it does.
fn on_impl(arguments: TokenStream, item: syn::ItemImpl) -> TokenStream {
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
            return syn::Error::new_spanned(
                &item.self_ty,
                "`#[noxerve::service]` goes on `impl <Service>`, without a trait or generic \
                 parameters",
            )
            .to_compile_error();
        }
    };

    let law_bound = quote!(::noxerve::law::Law);
    let mut on_every_view: Vec<TokenStream> = Vec::new();
    let mut on_own_view: Vec<TokenStream> = Vec::new();
    let mut exported: Vec<(Function, Law)> = Vec::new();
    let mut stubs: Vec<(syn::ImplItemFn, Law)> = Vec::new();
    for impl_item in item.items {
        let mut f = match impl_item {
            syn::ImplItem::Fn(f) => f,
            other => {
                on_every_view.push(other.into_token_stream());
                continue;
            }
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
        if let Some(e) = receiver_form(&f) {
            push(&mut errors, e);
            continue;
        }
        if ident == "state" {
            push(
                &mut errors,
                syn::Error::new_spanned(
                    &ident,
                    "`self.state(name)` opens declared state, so a function of the service has \
                     another name",
                ),
            );
            continue;
        }
        let mut marks = marks.into_iter();
        let mark = marks.next();
        if let Some((_, span)) = marks.next() {
            push(
                &mut errors,
                syn::Error::new(span, format!("`{ident}` is one hook")),
            );
            continue;
        }
        let Some((mark, _)) = mark else {
            match (receiver_law(&mut f), is_pub) {
                (None, true) => push(
                    &mut errors,
                    syn::Error::new_spanned(
                        &ident,
                        format!(
                            "`{ident}` takes `&self` first if it reads, or `&mut self` if it \
                             changes something"
                        ),
                    ),
                ),
                // A helper that reads, or one without a receiver, is on every
                // view.
                (None | Some((Law::Reads, _)), false) => on_every_view.push(f.into_token_stream()),
                // A helper that changes is on the views that may change, so
                // that a function that reads cannot call it. The bound is at
                // the receiver, so that an error names it.
                (Some((Law::Changes, span)), false) => {
                    let bound = quote_spanned!(span=> G: ::noxerve::law::MayChange);
                    match syn::parse2::<syn::WherePredicate>(bound) {
                        Ok(p) => f.sig.generics.make_where_clause().predicates.push(p),
                        Err(e) => push(&mut errors, e),
                    }
                    on_every_view.push(f.into_token_stream());
                }
                (Some((law, _)), true) => {
                    let function = match function(&f) {
                        Ok(function) => function,
                        Err(e) => {
                            push(&mut errors, e);
                            continue;
                        }
                    };
                    let law_ty = law_type(&law);
                    stubs.push((f.clone(), law.clone()));
                    on_own_view.push(body(f, &ty, &law_ty));
                    exported.push((function, law));
                }
            }
            continue;
        };
        // An effect key, on an exported function that changes something.
        if let Mark::Key(key) = mark {
            match (receiver_law(&mut f), is_pub) {
                (Some((Law::Changes, _)), true) => {}
                _ => {
                    push(
                        &mut errors,
                        syn::Error::new_spanned(
                            &key,
                            format!(
                                "`#[once(key = ..)]` names the effect key of an exported \
                                 function that changes something, so `{ident}` would be `pub` \
                                 and take `&mut self`"
                            ),
                        ),
                    );
                    continue;
                }
            }
            let function = match function(&f) {
                Ok(function) => function,
                Err(e) => {
                    push(&mut errors, e);
                    continue;
                }
            };
            if !function.names.iter().flatten().any(|n| *n == key) {
                push(
                    &mut errors,
                    syn::Error::new_spanned(
                        &key,
                        format!("the effect key `{key}` is not a parameter of `{ident}`"),
                    ),
                );
                continue;
            }
            let law = Law::Keyed(wit_name(&key));
            let law_ty = law_type(&law);
            stubs.push((f.clone(), law.clone()));
            on_own_view.push(body(f, &ty, &law_ty));
            exported.push((function, law));
            continue;
        }
        let hook = match mark {
            Mark::Start => "start",
            _ => "stop",
        };
        // A hook runs on every worker, on the view of `start`, which reads.
        match receiver_law(&mut f) {
            Some((Law::Reads, _)) => {}
            Some((Law::Changes, span)) => {
                push(
                    &mut errors,
                    syn::Error::new(
                        span,
                        format!(
                            "`{ident}` takes `&self`, since every worker runs a hook, and a \
                             change made there would take effect once per worker; make one-time \
                             setup a function that takes `&mut self`"
                        ),
                    ),
                );
                continue;
            }
            None => {
                push(
                    &mut errors,
                    syn::Error::new_spanned(
                        &ident,
                        format!(
                            "`{ident}` is a hook, and takes `&self`, since every worker runs it"
                        ),
                    ),
                );
                continue;
            }
        }
        let function = match function(&f) {
            Ok(function) => function,
            Err(e) => {
                push(&mut errors, e);
                continue;
            }
        };
        if !function.params.is_empty() {
            push(
                &mut errors,
                syn::Error::new_spanned(&ident, format!("`{ident}` takes only `&self`")),
            );
            continue;
        }
        match hook {
            // `start` may wait on the calls it makes, so it is async,
            // whether it is written so or not.
            "start" => f.sig.asyncness = Some(Default::default()),
            _ if function.asyncness => {
                push(
                    &mut errors,
                    syn::Error::new_spanned(
                        &ident,
                        format!("`{ident}` does not wait: `#[stop]` is a plain `fn`"),
                    ),
                );
                continue;
            }
            _ => {}
        }
        f.sig.ident = format_ident!("__noxerve_{hook}");
        f.vis = syn::Visibility::Inherited;
        on_own_view.push(quote! {
            impl<'call> #ty<'call, ::noxerve::law::Start> {
                #f
            }
        });
    }
    if named.contains_key("wit") && named.contains_key("interface") {
        push(
            &mut errors,
            at_attribute(
                "`wit` names an interface written in WIT, and `interface` one the `impl` writes: \
                 give one",
            ),
        );
    }
    if let Some(e) = errors {
        return e.to_compile_error();
    }
    let docs = wit::doc_lines(&item.attrs);
    let (full, uncarried, generated) = match generate(&ty, &named, &docs, &exported) {
        Ok(generated) => generated,
        Err(e) => return e.to_compile_error(),
    };
    let interface = crate::short_name(&full);
    // A function whose types a typed call cannot carry, such as resources,
    // has no call: it is called through the second form's handles.
    let stubs = stubs
        .iter()
        .zip(&exported)
        .filter(|(_, (function, _))| !uncarried.contains(&wit_name(&function.ident)))
        .map(|((f, law), (function, _))| stub(f, function, law, interface));
    let attrs = &item.attrs;
    quote! {
        #(#attrs)*
        impl<'call, G: #law_bound> #ty<'call, G> {
            #(#on_every_view)*
        }

        // The calls of the exported functions, on every view whose law may
        // call them.
        #[allow(dead_code)]
        impl<'call, G: #law_bound> #ty<'call, G> {
            #(#stubs)*
        }

        #(#on_own_view)*

        #generated
    }
}

/// The call of an exported function: on every view whose law may call
/// it, the method of its name gives a `Call` of the function, which runs
/// it on a worker NoXerve chooses, this one among them. A call from
/// `start`'s view has no deadline until `.within(d)` gives it one.
fn stub(f: &syn::ImplItemFn, function: &Function, law: &Law, interface: &str) -> TokenStream {
    let docs = f.attrs.iter().filter(|a| a.path().is_ident("doc"));
    let vis = &f.vis;
    let name = &f.sig.ident;
    let law_ty = law_type(law);
    let args: Vec<syn::Ident> = (0..function.params.len())
        .map(|i| format_ident!("__arg{i}"))
        .collect();
    let params = &function.params;
    let call_name = format!("{interface}.{}", wit_name(name));
    let (result, flat) = call_result(&function.output);
    let decode = if flat {
        quote!(::noxerve::calls::decode_flat::<#result>)
    } else {
        quote!(::noxerve::calls::decode::<#result>)
    };
    quote! {
        #(#docs)*
        #vis fn #name(
            &self,
            #(#args: #params),*
        ) -> ::noxerve::calls::Call<'call, #law_ty, #result, <G as ::noxerve::law::Law>::Bound>
        where
            #law_ty: ::noxerve::law::CallableFrom<G>,
        {
            let __args = ::noxerve::calls::args([
                #(::noxerve::value::ToValue::to_value(&#args)),*
            ]);
            ::noxerve::calls::Call::__new(self, #call_name, __args, #decode)
        }
    }
}

/// What awaiting a call of a function that returns `output` gives, and
/// whether its result is flattened: a function that returns
/// `Result<T, Error>` (`noxerve::Result<T>`) gives `T`, and its error is
/// the call's.
fn call_result(output: &syn::ReturnType) -> (TokenStream, bool) {
    let syn::ReturnType::Type(_, ty) = output else {
        return (quote!(()), false);
    };
    if let syn::Type::Path(p) = &**ty
        && let Some(last) = p.path.segments.last()
        && last.ident == "Result"
        && let syn::PathArguments::AngleBracketed(a) = &last.arguments
    {
        let types: Vec<&syn::Type> = a
            .args
            .iter()
            .filter_map(|a| match a {
                syn::GenericArgument::Type(t) => Some(t),
                _ => None,
            })
            .collect();
        let is_error = |t: &syn::Type| matches!(t, syn::Type::Path(p) if p.path.segments.last().is_some_and(|s| s.ident == "Error"));
        match types.as_slice() {
            [t] => return (t.to_token_stream(), true),
            [t, e] if is_error(e) => return (t.to_token_stream(), true),
            _ => {}
        }
    }
    (ty.to_token_stream(), false)
}

/// An exported function's body, on the view of its law.
fn body(mut f: syn::ImplItemFn, ty: &syn::Ident, law_ty: &TokenStream) -> TokenStream {
    f.sig.ident = body_name(&f.sig.ident);
    f.vis = syn::Visibility::Inherited;
    f.attrs.retain(|a| !a.path().is_ident("doc"));
    quote! {
        impl<'call> #ty<'call, #law_ty> {
            #f
        }
    }
}

/// The code the attribute adds after the `impl`.
fn generate(
    ty: &syn::Ident,
    named: &BTreeMap<String, String>,
    docs: &[String],
    exported: &[(Function, Law)],
) -> syn::Result<(String, BTreeSet<String>, TokenStream)> {
    // The interface, and what else the `impl` needs: written from the
    // `impl` and checked against wit/, or written in WIT and the `impl`
    // checked against it.
    let (full, uncarried, extra) = match named.get("wit") {
        Some(given) => {
            let (full, uncarried) = given_interface(named, given, exported)?;
            (full, uncarried, TokenStream::new())
        }
        None => {
            let (full, extra) = own_interface(named, docs, exported)?;
            (full, BTreeSet::new(), extra)
        }
    };
    let full = &full;

    // The `Guest` implementation: each function runs its body on the view
    // of its law.
    let guest = guest_path(full);
    let exports = exports_type(ty);
    let methods = exported.iter().map(|(f, law)| {
        let name = &f.ident;
        let args: Vec<syn::Ident> = (0..f.params.len())
            .map(|i| format_ident!("__arg{i}"))
            .collect();
        let params = &f.params;
        let output = &f.output;
        let call = f.call(ty, &law_type(law), &args);
        let asyncness = f.asyncness.then(|| quote!(async));
        quote! {
            #asyncness fn #name(#(#args: #params),*) #output {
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
            Law::Reads => "\"read-only\"".to_string(),
            Law::Changes => "\"once\"".to_string(),
            Law::Keyed(key) => format!("{{ law = \"once\", effect-key = \"{key}\" }}"),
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

    let code = quote! {
        impl #guest for #exports {
            #(#methods)*
        }

        #extra

        #[cfg_attr(target_family = "wasm", unsafe(link_section = "noxerve:laws"))]
        #[doc(hidden)]
        pub static #section: [u8; #len] = *#bytes;
    };
    Ok((full.clone(), uncarried, code))
}

/// The error at the attribute, with `msg`.
pub(crate) fn at_attribute(msg: impl std::fmt::Display) -> syn::Error {
    syn::Error::new(Span::call_site(), msg)
}

#[cfg(test)]
mod tests {
    use super::interior;

    fn of(ty: &str) -> Option<String> {
        interior(&syn::parse_str(ty).unwrap())
    }

    #[test]
    fn interior_matches_the_standard_cells_and_locks_only() {
        assert_eq!(of("Cell<u64>").as_deref(), Some("Cell"));
        assert_eq!(of("std::cell::RefCell<u64>").as_deref(), Some("RefCell"));
        assert_eq!(of("::core::cell::Cell<u8>").as_deref(), Some("Cell"));
        assert_eq!(of("Arc<std::sync::Mutex<u8>>").as_deref(), Some("Mutex"));
        assert_eq!(
            of("std::sync::atomic::AtomicU64").as_deref(),
            Some("AtomicU64")
        );
        assert_eq!(of("Vec<(u8, AtomicBool)>").as_deref(), Some("AtomicBool"));
        // A type of the service's own, by its path, is not the standard
        // library's.
        assert_eq!(of("crate::Cell<u64>"), None);
        assert_eq!(of("shapes::Mutex"), None);
        assert_eq!(of("Vec<my::RefCell>"), None);
        assert_eq!(of("u64"), None);
    }
}
