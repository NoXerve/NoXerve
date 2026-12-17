//! Evolution: when a version of a service may follow another
//! (docs/protocol.md, section 8.11; docs/packages.md, "Evolution").
//!
//! During an update the two versions run side by side, so the later one
//! accepts every call the earlier one accepted, gives only results its
//! callers can read, keeps the promises of its laws, and reads the earlier
//! one's state (rule S7). This module defines that as a relation, checks
//! it, and checks the versions the two packages declare against it.
//!
//! # The relation on types
//!
//! `a ≤ b` ("a fits b") holds when the decoder of `b` accepts every value
//! of `a`, as a NoxDataType value, with the same meaning:
//!
//! - a primitive (`bool`, the integers, the floats, `char`, `string`,
//!   `callable`, `error-context`) fits only itself;
//! - `list`, `option`, `map`, a list of fixed length (of the same length)
//!   and a tuple (of the same length) fit when their parts fit, in order;
//! - a `result` fits when each side fits, a side without a payload fitting
//!   only a side without one;
//! - a record fits when each of its fields is a field of `b` that it fits,
//!   and each field of `b` that it lacks is an `option` (the decoder reads
//!   a missing `option` field as `none`);
//! - a variant fits when each of its cases is a case of `b` with a payload
//!   it fits (or no payload on both sides); an enum and flags fit when
//!   their names are among `b`'s;
//! - a handle fits a handle of the same kind (`own` or `borrow`) to the
//!   resource of the same name, its interface's version left out;
//!   `future` and `stream` fit when their payloads fit both ways;
//! - a name stands for what it names; the name itself does not count,
//!   since a value does not carry it.
//!
//! `≤` is reflexive and transitive: a preorder. Two types that fit each
//! other are *the same* for callers.
//!
//! # The relation on functions, interfaces and packages
//!
//! A function `f` *evolves to* `g` (`f ⊑ g`) when they have the same
//! parameters by name and number, each parameter of `f` fits the one of
//! `g` (calls flow from the old caller to the new function), the result of
//! `g` fits the one of `f` (results flow back), and the law of `g`
//! promises at least what the law of `f` did: `read-only` promises more
//! than `idempotent`, which promises more than `once`, and a `once`
//! function that names an effect key keeps it. An interface evolves to
//! another when each of its functions evolves to the function of the same
//! name; added functions are allowed. A package evolves to another when it
//! has the same service id, each exported interface evolves to the
//! exported interface of the same name (its version left out), and each
//! declared state is declared again with the same kind and key. Each of
//! these is a preorder, since `≤` and the order of laws are.
//!
//! So an old caller's calls still type-check against the new version, and
//! the new version's results type-check against the old caller's types:
//! that is what [`evolve`] checks and what the property tests in
//! `tests/evolution.rs` check against a model of the decoder.
//!
//! # Versions
//!
//! A [`Change`] is `same` (each evolves to the other), `compatible` (the
//! old evolves to the new, not back) or `breaking`. Versions are semantic
//! versions, and their compatibility classes are Cargo's: the major
//! version from 1.0.0 on, `0.y` below it, and `0.0.z` alone below that.
//! The later version is never lower; a compatible change needs a new
//! feature version (the minor version, or the patch version below 1.0.0);
//! a breaking change needs a new class. This holds for the service's
//! version, against the change of the whole package, and for each
//! exported interface's own version, against the change of that
//! interface; an interface without a version has the service's.

use std::collections::BTreeMap;
use std::fmt;

use semver::Version;

use crate::describe::{Description, FunctionInfo, InterfaceInfo, Ty, TypeInfo, TypeKind};
use crate::{Error, FunctionLaw, Law, Manifest, State};

/// The named types of a description, by `interface#name`.
pub type Types = BTreeMap<String, TypeInfo>;

/// How a later version relates to an earlier one, from the least change.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Change {
    /// Each evolves to the other: callers see no difference.
    Same,
    /// The earlier evolves to the later, not back: it adds.
    Compatible,
    /// The earlier does not evolve to the later: some caller breaks.
    Breaking,
}

impl Change {
    /// `same`, `compatible` or `breaking`.
    pub fn as_str(self) -> &'static str {
        match self {
            Change::Same => "same",
            Change::Compatible => "compatible",
            Change::Breaking => "breaking",
        }
    }

    /// The version step the change needs.
    pub fn needs(self) -> Step {
        match self {
            Change::Same => Step::None,
            Change::Compatible => Step::Feature,
            Change::Breaking => Step::Class,
        }
    }
}

impl fmt::Display for Change {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A step from one version to a later one, from the least.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Step {
    /// The same version.
    None,
    /// A later version in the same feature version: a fix.
    Fix,
    /// A new feature version in the same class.
    Feature,
    /// A new compatibility class.
    Class,
}

impl Step {
    /// The step from `old` to `new`, or `None` if `new` is lower.
    pub fn between(old: &Version, new: &Version) -> Option<Step> {
        if new < old {
            return None;
        }
        Some(if class(old) != class(new) {
            Step::Class
        } else if feature(new) > feature(old) {
            Step::Feature
        } else if new > old {
            Step::Fix
        } else {
            Step::None
        })
    }

    fn describe(self) -> &'static str {
        match self {
            Step::None => "the same version",
            Step::Fix => "a fix",
            Step::Feature => "a new feature version",
            Step::Class => "a new major version",
        }
    }
}

/// The compatibility class of a version, as Cargo's caret requirements
/// have it: `(major, 0, 0)` from 1.0.0 on, `(0, minor, 0)` for `0.y` with
/// `y > 0`, and `(0, 0, patch)` for `0.0.z`.
pub fn class(v: &Version) -> (u64, u64, u64) {
    match (v.major, v.minor) {
        (0, 0) => (0, 0, v.patch),
        (0, minor) => (0, minor, 0),
        (major, _) => (major, 0, 0),
    }
}

/// The feature version within a class: the minor version from 1.0.0 on,
/// the patch version for `0.y`, none for `0.0.z`.
fn feature(v: &Version) -> u64 {
    match (v.major, v.minor) {
        (0, 0) => 0,
        (0, _) => v.patch,
        _ => v.minor,
    }
}

/// One difference between two versions, at a place in the later one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Difference {
    /// `compatible` or `breaking`.
    pub change: Change,
    /// Where: an interface, a function, a parameter, a state.
    pub at: String,
    /// What changed, from the earlier version to the later.
    pub what: String,
}

impl fmt::Display for Difference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} at {}: {}", self.change, self.at, self.what)
    }
}

/// What [`evolve`] finds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Evolution {
    /// The service's versions, earlier and later.
    pub versions: (Version, Version),
    /// The change of the whole package: the greatest of its differences.
    pub change: Change,
    /// Every difference, breaking first.
    pub differences: Vec<Difference>,
    /// The version rules the later package breaks; empty when it may
    /// follow the earlier one.
    pub refusals: Vec<String>,
}

impl Evolution {
    /// Whether the later package may follow the earlier one.
    pub fn allowed(&self) -> bool {
        self.refusals.is_empty()
    }

    /// The evolution as an error when it is refused.
    pub fn into_result(self) -> Result<Evolution, Error> {
        if self.allowed() {
            Ok(self)
        } else {
            Err(Error::Evolution(self.refusals))
        }
    }
}

/// Compares two versions of a service: what changed from `old` to `new`,
/// and whether the versions they declare allow it. Fails only when a
/// version is not a semantic version.
pub fn evolve(
    old: (&Description, &Manifest),
    new: (&Description, &Manifest),
) -> Result<Evolution, Error> {
    let service_version = |m: &Manifest| {
        Version::parse(&m.service.version).map_err(|e| {
            Error::Manifest(format!(
                "version `{}` of {} is not a semantic version: {e}",
                m.service.version, m.service.id
            ))
        })
    };
    let (old_version, new_version) = (service_version(old.1)?, service_version(new.1)?);
    let mut differences = Vec::new();
    let mut refusals = Vec::new();
    if old.1.service.id != new.1.service.id {
        refusals.push(format!(
            "the previous package is another service, {}, not {}",
            old.1.service.id, new.1.service.id
        ));
    }

    let (old_interfaces, new_interfaces) = (by_name(old.0), by_name(new.0));
    for (name, old_i) in &old_interfaces {
        let Some(new_i) = new_interfaces.get(name) else {
            differences.push(Difference {
                change: Change::Breaking,
                at: old_i.name.clone(),
                what: "interface removed".into(),
            });
            continue;
        };
        let found = interface(old_i, &old.0.types, new_i, &new.0.types);
        let change = found.iter().map(|d| d.change).max().unwrap_or(Change::Same);
        let effective = |i: &InterfaceInfo, service: &Version| -> Result<Version, Error> {
            match i.name.split_once('@') {
                Some((_, v)) => Version::parse(v).map_err(|e| {
                    Error::Manifest(format!("the version of {} is not semantic: {e}", i.name))
                }),
                None => Ok(service.clone()),
            }
        };
        let (from, to) = (
            effective(old_i, &old_version)?,
            effective(new_i, &new_version)?,
        );
        let versioned = old_i.name.contains('@') || new_i.name.contains('@');
        if versioned && let Some(refusal) = version_rule(&new_i.name, &from, &to, change) {
            refusals.push(refusal);
        }
        differences.extend(found);
    }
    for (name, new_i) in &new_interfaces {
        if !old_interfaces.contains_key(name) {
            differences.push(Difference {
                change: Change::Compatible,
                at: new_i.name.clone(),
                what: "interface added".into(),
            });
        }
    }
    differences.extend(states(&old.1.state, &new.1.state));

    differences.sort_by(|a, b| b.change.cmp(&a.change).then(a.at.cmp(&b.at)));
    let change = differences
        .iter()
        .map(|d| d.change)
        .max()
        .unwrap_or(Change::Same);
    if let Some(refusal) = version_rule(&new.1.service.id, &old_version, &new_version, change) {
        refusals.insert(0, refusal);
    }
    Ok(Evolution {
        versions: (old_version, new_version),
        change,
        differences,
        refusals,
    })
}

/// A description's interfaces by name, their versions left out.
fn by_name(d: &Description) -> BTreeMap<String, &InterfaceInfo> {
    d.interfaces
        .iter()
        .map(|i| (unversioned(&i.name).to_string(), i))
        .collect()
}

/// The refusal, if the step from `old` to `new` is too small for `change`.
fn version_rule(what: &str, old: &Version, new: &Version, change: Change) -> Option<String> {
    match Step::between(old, new) {
        None => Some(format!("{what}: version {new} is lower than {old}")),
        Some(step) if step < change.needs() => Some(format!(
            "{what}: a {change} change needs {}, and {old} to {new} is {}",
            change.needs().describe(),
            step.describe()
        )),
        Some(_) => None,
    }
}

/// An interface's name without its version.
pub fn unversioned(name: &str) -> &str {
    name.split_once('@').map_or(name, |(n, _)| n)
}

/// A type's name in its description, its interface's version left out:
/// `example:hello/greet#session` for `example:hello/greet@0.1.0#session`.
fn type_name(name: &str) -> String {
    match name.split_once('#') {
        Some((interface, local)) => format!("{}#{local}", unversioned(interface)),
        None => name.to_string(),
    }
}

/// The differences from interface `old` to interface `new`, each with the
/// types of its description.
pub fn interface(
    old: &InterfaceInfo,
    old_types: &Types,
    new: &InterfaceInfo,
    new_types: &Types,
) -> Vec<Difference> {
    let short = new.short_name();
    let mut out = Vec::new();
    for f in &old.functions {
        let at = format!("{short}.{}", f.name);
        match new.functions.iter().find(|g| g.name == f.name) {
            None => out.push(Difference {
                change: Change::Breaking,
                at,
                what: "function removed".into(),
            }),
            Some(g) => out.extend(function(&at, (f, old_types), (g, new_types))),
        }
    }
    for g in &new.functions {
        if !old.functions.iter().any(|f| f.name == g.name) {
            out.push(Difference {
                change: Change::Compatible,
                at: format!("{short}.{}", g.name),
                what: "function added".into(),
            });
        }
    }
    out
}

/// The differences from function `f` to function `g`: breaking ones if
/// `f ⋢ g`, else compatible ones if `g ⋢ f`, else none.
pub fn function(
    at: &str,
    (f, f_types): (&FunctionInfo, &Types),
    (g, g_types): (&FunctionInfo, &Types),
) -> Vec<Difference> {
    let old = Side {
        types: f_types,
        new: false,
    };
    let new = Side {
        types: g_types,
        new: true,
    };
    let forward = function_le(at, (f, old), (g, new));
    if !forward.is_empty() {
        return forward
            .into_iter()
            .map(|(at, what)| Difference {
                change: Change::Breaking,
                at,
                what,
            })
            .collect();
    }
    function_le(at, (g, new), (f, old))
        .into_iter()
        .map(|(at, what)| Difference {
            change: Change::Compatible,
            at,
            what,
        })
        .collect()
}

/// One side of a comparison: its types, and whether it is the later
/// version, so that what is found reads from the earlier to the later.
#[derive(Clone, Copy)]
struct Side<'a> {
    types: &'a Types,
    new: bool,
}

/// Why `f ⋢ g`, each reason at its place; empty when `f ⊑ g`.
fn function_le(
    at: &str,
    (f, fs): (&FunctionInfo, Side<'_>),
    (g, gs): (&FunctionInfo, Side<'_>),
) -> Vec<(String, String)> {
    let mut out = Vec::new();
    if let Err(why) = law_le(&law_of(f), &law_of(g), fs.new) {
        out.push((at.to_string(), why));
    }
    // A program's own functions have no known types.
    let (Some(fp), Some(gp)) = (&f.params, &g.params) else {
        return out;
    };
    let names = |p: &[crate::describe::Param]| -> Vec<String> {
        p.iter().map(|p| p.name.clone()).collect()
    };
    if names(fp) != names(gp) {
        let (old, new) = if fs.new { (gp, fp) } else { (fp, gp) };
        out.push((
            at.to_string(),
            format!(
                "parameters ({}) became ({})",
                names(old).join(", "),
                names(new).join(", ")
            ),
        ));
        return out;
    }
    for (p, q) in fp.iter().zip(gp) {
        if let Err(why) = fits((&p.ty, fs), (&q.ty, gs)) {
            out.push((format!("{at}: parameter `{}`", p.name), why));
        }
    }
    // Results flow back: the result of `g` fits the one of `f`.
    match (&f.result, &g.result) {
        (None, None) => {}
        (Some(r), Some(s)) => {
            if let Err(why) = fits((s, gs), (r, fs)) {
                out.push((format!("{at}: result"), why));
            }
        }
        (r, s) => {
            let (old, new) = if fs.new { (s, r) } else { (r, s) };
            out.push((
                format!("{at}: result"),
                match (old, new) {
                    (None, _) => "a result added".to_string(),
                    _ => "the result removed".to_string(),
                },
            ));
        }
    }
    out
}

/// A function's law and effect key; an unknown law promises nothing.
fn law_of(f: &FunctionInfo) -> FunctionLaw {
    FunctionLaw {
        law: f.law.unwrap_or(Law::Once),
        effect_key: f.effect_key.clone(),
    }
}

/// Whether `g`'s law promises at least what `f`'s did; `flipped` when `f`
/// is the later version, for the wording.
pub fn law_le(f: &FunctionLaw, g: &FunctionLaw, flipped: bool) -> Result<(), String> {
    let (old, new) = if flipped { (g, f) } else { (f, g) };
    let describe = |l: &FunctionLaw| match &l.effect_key {
        Some(key) if l.law == Law::Once => format!("`once` with effect key `{key}`"),
        _ => format!("`{}`", l.law.as_str()),
    };
    let broken = || Err(format!("law {} became {}", describe(old), describe(new)));
    if g.law > f.law {
        return broken();
    }
    if f.law == Law::Once
        && g.law == Law::Once
        && let Some(key) = &f.effect_key
        && g.effect_key.as_ref() != Some(key)
    {
        return broken();
    }
    Ok(())
}

/// Why `a ≰ b`, at a place inside the type; `Ok` when `a` fits `b`.
fn fits(a: (&Ty, Side<'_>), b: (&Ty, Side<'_>)) -> Result<(), String> {
    fits_at("", a, b)
}

/// Whether `a` fits `b`, each with the types of its description: the
/// relation `≤` of the module documentation.
pub fn type_le(a: (&Ty, &Types), b: (&Ty, &Types)) -> Result<(), String> {
    fits(
        (
            a.0,
            Side {
                types: a.1,
                new: false,
            },
        ),
        (
            b.0,
            Side {
                types: b.1,
                new: true,
            },
        ),
    )
}

/// What a type is, its names followed.
enum Shape<'a> {
    Ty(&'a Ty),
    Record(&'a [(String, Ty)]),
    Variant(&'a [(String, Option<Ty>)]),
    Enum(&'a [String]),
    Flags(&'a [String]),
    Resource(String),
}

fn shape<'a>(mut ty: &'a Ty, types: &'a Types) -> Result<Shape<'a>, String> {
    // WIT has no recursive types, so following names ends.
    for _ in 0..=types.len() {
        let Ty::Named(name) = ty else {
            return Ok(Shape::Ty(ty));
        };
        let info = types
            .get(name)
            .ok_or_else(|| format!("unknown type `{name}`"))?;
        match &info.kind {
            TypeKind::Alias(t) => ty = t,
            TypeKind::Record(f) => return Ok(Shape::Record(f)),
            TypeKind::Variant(c) => return Ok(Shape::Variant(c)),
            TypeKind::Enum(c) => return Ok(Shape::Enum(c)),
            TypeKind::Flags(f) => return Ok(Shape::Flags(f)),
            TypeKind::Resource => return Ok(Shape::Resource(type_name(name))),
        }
    }
    Err("a type that names itself".into())
}

fn is_option(ty: &Ty, types: &Types) -> bool {
    matches!(shape(ty, types), Ok(Shape::Ty(Ty::Option(_))))
}

fn describe(shape: &Shape<'_>) -> String {
    match shape {
        Shape::Ty(t) => wit(t),
        Shape::Record(_) => "a record".into(),
        Shape::Variant(_) => "a variant".into(),
        Shape::Enum(_) => "an enum".into(),
        Shape::Flags(_) => "flags".into(),
        Shape::Resource(name) => format!("resource {name}"),
    }
}

/// A type as WIT writes it, named types by name.
fn wit(t: &Ty) -> String {
    let opt = |t: &Option<Box<Ty>>| t.as_deref().map_or("_".to_string(), wit);
    match t {
        Ty::Bool => "bool".into(),
        Ty::S8 => "s8".into(),
        Ty::U8 => "u8".into(),
        Ty::S16 => "s16".into(),
        Ty::U16 => "u16".into(),
        Ty::S32 => "s32".into(),
        Ty::U32 => "u32".into(),
        Ty::S64 => "s64".into(),
        Ty::U64 => "u64".into(),
        Ty::F32 => "f32".into(),
        Ty::F64 => "f64".into(),
        Ty::Char => "char".into(),
        Ty::String => "string".into(),
        Ty::Callable => "callable".into(),
        Ty::ErrorContext => "error-context".into(),
        Ty::List(t) => format!("list<{}>", wit(t)),
        Ty::FixedList(t, n) => format!("list<{}, {n}>", wit(t)),
        Ty::Map(k, v) => format!("map<{}, {}>", wit(k), wit(v)),
        Ty::Tuple(ts) => format!(
            "tuple<{}>",
            ts.iter().map(wit).collect::<Vec<_>>().join(", ")
        ),
        Ty::Option(t) => format!("option<{}>", wit(t)),
        Ty::Result(ok, err) => format!("result<{}, {}>", opt(ok), opt(err)),
        Ty::Own(r) => type_name(r),
        Ty::Borrow(r) => format!("borrow<{}>", type_name(r)),
        Ty::Future(t) => format!("future<{}>", opt(t)),
        Ty::Stream(t) => format!("stream<{}>", opt(t)),
        Ty::Named(n) => type_name(n),
    }
}

fn place(at: &str, part: impl fmt::Display) -> String {
    if at.is_empty() {
        part.to_string()
    } else {
        format!("{at}.{part}")
    }
}

fn fits_at(at: &str, (a, sa): (&Ty, Side<'_>), (b, sb): (&Ty, Side<'_>)) -> Result<(), String> {
    let (x, y) = (shape(a, sa.types)?, shape(b, sb.types)?);
    // What is found reads from the earlier version to the later one.
    let (gone, came) = if sa.new {
        ("added", "removed")
    } else {
        ("removed", "added")
    };
    let mismatch = || {
        let (old, new) = if sa.new { (&y, &x) } else { (&x, &y) };
        let what = format!("{} became {}", describe(old), describe(new));
        Err(if at.is_empty() {
            what
        } else {
            format!("{at}: {what}")
        })
    };
    let here = |what: String| {
        Err(if at.is_empty() {
            what
        } else {
            format!("{at}: {what}")
        })
    };
    match (&x, &y) {
        (Shape::Record(fa), Shape::Record(fb)) => {
            for (name, t) in fa.iter() {
                let Some((_, u)) = fb.iter().find(|(n, _)| n == name) else {
                    return here(format!("field `{name}` {gone}"));
                };
                fits_at(&place(at, name), (t, sa), (u, sb))?;
            }
            for (name, u) in fb.iter() {
                if !fa.iter().any(|(n, _)| n == name) && !is_option(u, sb.types) {
                    return here(format!("field `{name}` {came}, and it is not an option"));
                }
            }
            Ok(())
        }
        (Shape::Variant(ca), Shape::Variant(cb)) => {
            for (name, t) in ca.iter() {
                let Some((_, u)) = cb.iter().find(|(n, _)| n == name) else {
                    return here(format!("case `{name}` {gone}"));
                };
                match (t, u) {
                    (None, None) => {}
                    (Some(t), Some(u)) => fits_at(&place(at, name), (t, sa), (u, sb))?,
                    (Some(_), None) | (None, Some(_)) => {
                        let had = t.is_some() != sa.new;
                        return here(format!(
                            "case `{name}` {} its payload",
                            if had { "lost" } else { "gained" }
                        ));
                    }
                }
            }
            Ok(())
        }
        (Shape::Enum(na), Shape::Enum(nb)) | (Shape::Flags(na), Shape::Flags(nb)) => {
            match na.iter().find(|n| !nb.contains(n)) {
                Some(name) => here(format!("case `{name}` {gone}")),
                None => Ok(()),
            }
        }
        (Shape::Resource(r), Shape::Resource(s)) if r == s => Ok(()),
        (Shape::Ty(t), Shape::Ty(u)) => match (t, u) {
            (Ty::List(t), Ty::List(u)) | (Ty::Option(t), Ty::Option(u)) => {
                fits_at(at, (t, sa), (u, sb))
            }
            (Ty::FixedList(t, n), Ty::FixedList(u, m)) if n == m => fits_at(at, (t, sa), (u, sb)),
            (Ty::Map(k, v), Ty::Map(l, w)) => {
                fits_at(&place(at, "key"), (k, sa), (l, sb))?;
                fits_at(&place(at, "value"), (v, sa), (w, sb))
            }
            (Ty::Tuple(ts), Ty::Tuple(us)) if ts.len() == us.len() => {
                for (i, (t, u)) in ts.iter().zip(us).enumerate() {
                    fits_at(&place(at, i), (t, sa), (u, sb))?;
                }
                Ok(())
            }
            (Ty::Result(ok, err), Ty::Result(ok2, err2)) => {
                for (side, t, u) in [("ok", ok, ok2), ("err", err, err2)] {
                    match (t, u) {
                        (None, None) => {}
                        (Some(t), Some(u)) => fits_at(&place(at, side), (t, sa), (u, sb))?,
                        _ => return mismatch(),
                    }
                }
                Ok(())
            }
            (Ty::Own(r), Ty::Own(s)) | (Ty::Borrow(r), Ty::Borrow(s))
                if type_name(r) == type_name(s) =>
            {
                Ok(())
            }
            (Ty::Future(t), Ty::Future(u)) | (Ty::Stream(t), Ty::Stream(u)) => match (t, u) {
                (None, None) => Ok(()),
                // Values flow both ways through a future or a stream.
                (Some(t), Some(u)) => {
                    fits_at(at, (t, sa), (u, sb))?;
                    fits_at(at, (u, sb), (t, sa))
                }
                _ => mismatch(),
            },
            (t, u) if is_primitive(t) && t == u => Ok(()),
            _ => mismatch(),
        },
        _ => mismatch(),
    }
}

fn is_primitive(t: &Ty) -> bool {
    matches!(
        t,
        Ty::Bool
            | Ty::S8
            | Ty::U8
            | Ty::S16
            | Ty::U16
            | Ty::S32
            | Ty::U32
            | Ty::S64
            | Ty::U64
            | Ty::F32
            | Ty::F64
            | Ty::Char
            | Ty::String
            | Ty::Callable
            | Ty::ErrorContext
    )
}

/// The differences between two `[state]` declarations: each earlier state
/// is declared again with the same kind and key, so the later version
/// reads what the earlier wrote.
fn states(old: &BTreeMap<String, State>, new: &BTreeMap<String, State>) -> Vec<Difference> {
    let mut out = Vec::new();
    for (name, s) in old {
        let at = format!("state `{name}`");
        let what = match new.get(name) {
            None => "removed".to_string(),
            Some(t) if t.kind != s.kind => {
                format!("kind {} became {}", kind(s), kind(t))
            }
            Some(t) if t.key != s.key => format!(
                "key {} became {}",
                s.key.as_deref().unwrap_or("(none)"),
                t.key.as_deref().unwrap_or("(none)")
            ),
            Some(_) => continue,
        };
        out.push(Difference {
            change: Change::Breaking,
            at,
            what,
        });
    }
    for name in new.keys().filter(|n| !old.contains_key(*n)) {
        out.push(Difference {
            change: Change::Compatible,
            at: format!("state `{name}`"),
            what: "added".into(),
        });
    }
    out
}

fn kind(s: &State) -> String {
    toml::Value::try_from(s.kind)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_else(|| format!("{:?}", s.kind))
}
