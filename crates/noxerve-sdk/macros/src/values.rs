//! Conversions of a service's WIT types to and from NoxDataType values:
//! `ToValue` and `FromValue` for the records, variants, enums and flags of
//! the interfaces in its world, as the host converts them, so that typed
//! calls can carry them. And which WIT types a typed call can carry.

use std::path::Path;

use heck::{ToShoutySnakeCase, ToSnakeCase, ToUpperCamelCase};
use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use wit_parser::{Resolve, Type, TypeDefKind, TypeId, TypeOwner, WorldItem};

/// Whether a typed call can carry `ty`: values, lists, options, results,
/// tuples of up to 12, and the records, variants, enums and flags of the
/// service's own WIT made of those; the platform's `failure`, and level
/// 1's `error`. Not resources,
/// streams or futures, nor the platform's other types.
pub(crate) fn carried(resolve: &Resolve, ty: &Type) -> bool {
    match ty {
        Type::Id(id) => carried_def(resolve, *id),
        Type::ErrorContext => false,
        _ => true,
    }
}

fn carried_def(resolve: &Resolve, id: TypeId) -> bool {
    let def = &resolve.types[id];
    if is_platform(resolve, def.owner) {
        return matches!(def.name.as_deref(), Some("failure" | "error"))
            || matches!(&def.kind, TypeDefKind::Type(t) if carried(resolve, t));
    }
    match &def.kind {
        TypeDefKind::Type(t) | TypeDefKind::List(t) | TypeDefKind::Option(t) => carried(resolve, t),
        TypeDefKind::Tuple(t) => t.types.len() <= 12 && t.types.iter().all(|t| carried(resolve, t)),
        TypeDefKind::Result(r) => {
            r.ok.as_ref().is_none_or(|t| carried(resolve, t))
                && r.err.as_ref().is_none_or(|t| carried(resolve, t))
        }
        TypeDefKind::Record(r) => r.fields.iter().all(|f| carried(resolve, &f.ty)),
        TypeDefKind::Variant(v) => v
            .cases
            .iter()
            .all(|c| c.ty.as_ref().is_none_or(|t| carried(resolve, t))),
        TypeDefKind::Enum(_) | TypeDefKind::Flags(_) => true,
        _ => false,
    }
}

/// Whether `owner` is the platform's package, whose types the SDK
/// converts itself.
fn is_platform(resolve: &Resolve, owner: TypeOwner) -> bool {
    let package = match owner {
        TypeOwner::Interface(i) => resolve.interfaces[i].package,
        TypeOwner::World(w) => resolve.worlds[w].package,
        TypeOwner::None => None,
    };
    package.is_some_and(|p| {
        let name = &resolve.packages[p].name;
        name.namespace == "noxerve" && name.name == "platform"
    })
}

/// The conversions of the types of the world `world`, as code beside the
/// bindings that `wit_bindgen::generate!` writes for it. Nothing when the
/// WIT does not parse: the bindings report that.
pub(crate) fn conversions(platform: &Path, own: &Path, world: &str) -> String {
    let Ok(mut resolve) = crate::platform_resolve(platform) else {
        return String::new();
    };
    let Ok((package, _)) = resolve.push_dir(own) else {
        return String::new();
    };
    let Ok(world) = resolve.select_world(&[package], Some(world)) else {
        return String::new();
    };
    let mut out = TokenStream::new();
    let w = &resolve.worlds[world];
    let interfaces = w
        .imports
        .values()
        .map(|item| (item, false))
        .chain(w.exports.values().map(|item| (item, true)));
    for (item, exported) in interfaces {
        match item {
            WorldItem::Interface { id, .. } => {
                let iface = &resolve.interfaces[*id];
                let Some(package) = iface.package else {
                    continue;
                };
                let (Some(name), false) = (
                    &iface.name,
                    is_platform(&resolve, TypeOwner::Interface(*id)),
                ) else {
                    continue;
                };
                let package = &resolve.packages[package].name;
                let mut module = vec!["self".to_string()];
                if exported {
                    module.push("exports".into());
                }
                module.extend([&package.namespace, &package.name, name].map(|n| rust_ident(n)));
                for (_, ty) in &iface.types {
                    if resolve.types[*ty].owner == TypeOwner::Interface(*id) {
                        out.extend(conversion(&resolve, *ty, &module));
                    }
                }
            }
            WorldItem::Type { id, .. } if !exported => {
                out.extend(conversion(&resolve, *id, &["self".to_string()]));
            }
            _ => {}
        }
    }
    out.to_string()
}

/// `ToValue` and `FromValue` for the type `id`, which the bindings define in
/// `module`, if it is a record, variant, enum or flags a call can carry.
fn conversion(resolve: &Resolve, id: TypeId, module: &[String]) -> TokenStream {
    let def = &resolve.types[id];
    let Some(name) = &def.name else {
        return TokenStream::new();
    };
    if !matches!(
        def.kind,
        TypeDefKind::Record(_)
            | TypeDefKind::Variant(_)
            | TypeDefKind::Enum(_)
            | TypeDefKind::Flags(_)
    ) || !carried_def(resolve, id)
    {
        return TokenStream::new();
    }
    let path: syn::Path =
        match syn::parse_str(&format!("{}::{}", module.join("::"), type_name(name))) {
            Ok(path) => path,
            Err(_) => return TokenStream::new(),
        };
    let v = quote!(::noxerve::value);
    let d = quote!(::noxerve::value::__derive);
    let res = quote!(::core::result::Result<::noxerve::Value, ::noxerve::Error>);
    let (to, from) = match &def.kind {
        TypeDefKind::Record(r) => {
            let names: Vec<&str> = r.fields.iter().map(|f| f.name.as_str()).collect();
            let idents: Vec<syn::Ident> = names
                .iter()
                .map(|n| format_ident!("{}", rust_ident(n)))
                .collect();
            let what = format!("record `{name}`");
            (
                quote! {
                    #d::record(::std::vec![#((#names, #v::ToValue::to_value(&self.#idents))),*])
                },
                quote! {
                    let mut __fields = #d::fields(value, #what)?;
                    let __value = #path { #(#idents: #d::field(&mut __fields, #names)?),* };
                    #d::no_other_fields(__fields, &[#(#names),*])?;
                    ::core::result::Result::Ok(__value)
                },
            )
        }
        TypeDefKind::Variant(variant) => {
            let names: Vec<&str> = variant.cases.iter().map(|c| c.name.as_str()).collect();
            let mut to = Vec::new();
            let mut from = Vec::new();
            for c in &variant.cases {
                let case = format_ident!("{}", type_name(&c.name));
                let n = c.name.as_str();
                if c.ty.is_some() {
                    to.push(quote!(#path::#case(__p) => #d::case(#n, ::core::option::Option::Some(#v::ToValue::to_value(__p)))));
                    from.push(quote!(#n => ::core::result::Result::Ok(#path::#case(#d::payload(#n, __payload)?))));
                } else {
                    to.push(quote!(#path::#case => #d::case(#n, ::core::option::Option::None)));
                    from.push(quote!(#n => {
                        #d::no_payload(#n, __payload)?;
                        ::core::result::Result::Ok(#path::#case)
                    }));
                }
            }
            let what = format!("variant `{name}`");
            (
                quote!(match self { #(#to,)* }),
                quote! {
                    let (__name, __payload) = #d::which(value, #what)?;
                    match __name.as_str() {
                        #(#from,)*
                        __other => ::core::result::Result::Err(#d::no_case(__other, &[#(#names),*])),
                    }
                },
            )
        }
        TypeDefKind::Enum(e) => {
            let names: Vec<&str> = e.cases.iter().map(|c| c.name.as_str()).collect();
            let cases: Vec<syn::Ident> = names
                .iter()
                .map(|n| format_ident!("{}", type_name(n)))
                .collect();
            let what = format!("enum `{name}`");
            (
                quote!(match self { #(#path::#cases => #d::case(#names, ::core::option::Option::None),)* }),
                quote! {
                    let (__name, __payload) = #d::which(value, #what)?;
                    #d::no_payload(&__name, __payload)?;
                    match __name.as_str() {
                        #(#names => ::core::result::Result::Ok(#path::#cases),)*
                        __other => ::core::result::Result::Err(#d::no_case(__other, &[#(#names),*])),
                    }
                },
            )
        }
        TypeDefKind::Flags(f) => {
            let names: Vec<&str> = f.flags.iter().map(|f| f.name.as_str()).collect();
            let consts: Vec<syn::Ident> = names
                .iter()
                .map(|n| format_ident!("{}", n.to_shouty_snake_case()))
                .collect();
            let what = format!("flags `{name}`");
            (
                quote! {
                    let mut __set = ::std::vec::Vec::new();
                    #(if self.contains(#path::#consts) { __set.push(#names); })*
                    ::core::result::Result::Ok(#d::flags(__set))
                },
                quote! {
                    let mut __set = #path::empty();
                    for __name in #d::flag_names(value, #what)? {
                        match __name.as_str() {
                            #(#names => __set |= #path::#consts,)*
                            __other => return ::core::result::Result::Err(#d::no_case(__other, &[#(#names),*])),
                        }
                    }
                    ::core::result::Result::Ok(__set)
                },
            )
        }
        _ => return TokenStream::new(),
    };
    quote! {
        impl #v::ToValue for #path {
            fn to_value(&self) -> #res {
                #to
            }
        }

        impl #v::FromValue for #path {
            fn from_value(value: ::noxerve::Value) -> ::core::result::Result<Self, ::noxerve::Error> {
                #from
            }
        }
    }
}

/// A WIT name as `wit_bindgen` names a type or a case in Rust.
fn type_name(name: &str) -> String {
    match name {
        "guest" => "Guest_".to_string(),
        s => s.to_upper_camel_case(),
    }
}

/// A WIT name as `wit_bindgen` names a module or a field in Rust.
fn rust_ident(name: &str) -> String {
    const KEYWORDS: &[&str] = &[
        "as", "break", "const", "continue", "crate", "else", "enum", "extern", "false", "fn",
        "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref",
        "return", "self", "static", "struct", "super", "trait", "true", "type", "unsafe", "use",
        "where", "while", "async", "await", "dyn", "abstract", "become", "box", "do", "final",
        "macro", "override", "priv", "typeof", "unsized", "virtual", "yield", "try",
    ];
    if KEYWORDS.contains(&name) {
        format!("{name}_")
    } else {
        name.to_snake_case()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_follow_wit_bindgen() {
        assert_eq!(type_name("shop-item"), "ShopItem");
        assert_eq!(type_name("guest"), "Guest_");
        assert_eq!(rust_ident("unit-price"), "unit_price");
        assert_eq!(rust_ident("type"), "type_");
    }

    #[test]
    fn records_variants_enums_and_flags_convert() {
        let dir = std::env::temp_dir().join(format!("noxerve-values-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("cart.wit"),
            "package example:shared@0.1.0;\n\
             interface cart {\n\
                 record shop-item { name: string, count: u32, note: option<string> }\n\
                 variant change { added(shop-item), removed(string), cleared }\n\
                 enum size { small, large }\n\
                 flags tags { gift, rush }\n\
                 resource basket { constructor(); }\n\
                 record held { basket: basket }\n\
             }\n\
             world service { export cart; }\n",
        )
        .unwrap();
        let code = conversions(&crate::platform_wit(), &dir, "example:shared/service@0.1.0");
        std::fs::remove_dir_all(&dir).unwrap();
        for ty in ["ShopItem", "Change", "Size", "Tags"] {
            let path = format!("self :: exports :: example :: shared :: cart :: {ty}");
            assert!(
                code.contains(&format!("ToValue for {path}")),
                "{ty}: {code}"
            );
            assert!(
                code.contains(&format!("FromValue for {path}")),
                "{ty}: {code}"
            );
        }
        assert!(
            !code.contains("Held"),
            "a record with a resource is not carried: {code}"
        );
    }
}
