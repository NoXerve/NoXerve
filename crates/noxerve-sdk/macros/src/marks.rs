//! The marks `#[noxerve::service]` reads on the functions of an `impl`,
//! and the law each function's receiver states.

use proc_macro2::Span;
use syn::spanned::Spanned;

use crate::service::push;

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
pub(crate) enum Mark {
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
pub(crate) fn receiver_form(f: &syn::ImplItemFn) -> Option<syn::Error> {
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
pub(crate) fn receiver_law(f: &mut syn::ImplItemFn) -> Option<(Law, Span)> {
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
pub(crate) fn take_marks(attrs: &mut Vec<syn::Attribute>) -> syn::Result<Vec<(Mark, Span)>> {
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
