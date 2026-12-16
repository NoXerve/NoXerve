//! A service's description: what it exports, read from its component and
//! its manifest (docs/protocol.md, section 9.9).
//!
//! A description lists the interfaces a service exports, each with its
//! functions (parameters, result and declared law), the records, variants,
//! enums, flags and resources those functions use, and the WIT text of each
//! interface. It is what a shell shows for a service, what an AI tool turns
//! into tools, and what the runtime library reads to find the sessions in
//! the result of a call made through `dynamic`. A worker answers the reserved call `describe`
//! with it, and `dynamic.describe` returns it, as a NoxDataType value
//! ([`Description::to_value`]).
//!
//! WIT has no recursive types, so a type is described by a value that
//! nests: a primitive is its name, and a named type is a reference to an
//! entry of the description's type table, keyed `interface#name`.

use std::collections::BTreeMap;

use noxerve_datatype::Value;
use wit_component::Output as _;
use wit_parser::{Handle, Resolve, Type, TypeDefKind, TypeId, TypeOwner, WorldItem};

use crate::component::{PLATFORM, platform_interface};
use crate::{Error, Law, Manifest, Mode};

/// What a service exports.
#[derive(Clone, Debug, PartialEq)]
pub struct Description {
    /// The service id.
    pub service: String,
    /// Its version; empty when unknown, as for a program's own functions.
    pub version: String,
    /// The BLAKE3 digest of its package, hex.
    pub digest: String,
    /// The mode of a hosted service; `None` for a program's own functions,
    /// which run outside the sandbox and have no mode (`program`).
    pub mode: Option<Mode>,
    /// The interfaces it exports, outside the platform, by name.
    pub interfaces: Vec<InterfaceInfo>,
    /// The named types the functions use, by `interface#name`.
    pub types: BTreeMap<String, TypeInfo>,
}

/// One exported interface.
#[derive(Clone, Debug, PartialEq)]
pub struct InterfaceInfo {
    /// Its full name, `namespace:package/interface@version`.
    pub name: String,
    /// Its documentation, from the WIT.
    pub docs: String,
    /// Its WIT text; empty for a program's own functions.
    pub wit: String,
    /// Its functions, in the order the WIT declares them.
    pub functions: Vec<FunctionInfo>,
}

impl InterfaceInfo {
    /// The interface's short name: `greet` for `example:hello/greet@0.1.0`.
    pub fn short_name(&self) -> &str {
        short_name(&self.name)
    }
}

/// One function.
#[derive(Clone, Debug, PartialEq)]
pub struct FunctionInfo {
    /// Its name in its interface, as the Component Model names it:
    /// `echo`, `[constructor]session`, `[method]session.greet`,
    /// `[static]session.find`.
    pub name: String,
    /// Its documentation.
    pub docs: String,
    /// Its parameters; `None` when the types are unknown (a program's own
    /// function).
    pub params: Option<Vec<Param>>,
    /// Its result, if it has one.
    pub result: Option<Ty>,
    /// The law it declares, if known.
    pub law: Option<Law>,
    /// The parameter that names its effect, for a `once` function.
    pub effect_key: Option<String>,
}

/// One parameter.
#[derive(Clone, Debug, PartialEq)]
pub struct Param {
    /// Its name.
    pub name: String,
    /// Its type.
    pub ty: Ty,
}

/// A WIT type, as a description gives it.
#[derive(Clone, Debug, PartialEq)]
pub enum Ty {
    /// `bool`.
    Bool,
    /// `s8`.
    S8,
    /// `u8`.
    U8,
    /// `s16`.
    S16,
    /// `u16`.
    U16,
    /// `s32`.
    S32,
    /// `u32`.
    U32,
    /// `s64`.
    S64,
    /// `u64`.
    U64,
    /// `f32`.
    F32,
    /// `f64`.
    F64,
    /// `char`.
    Char,
    /// `string`.
    String,
    /// The platform's untyped `callable`.
    Callable,
    /// `error-context`.
    ErrorContext,
    /// `list<T>`.
    List(Box<Ty>),
    /// `list<T, n>`.
    FixedList(Box<Ty>, u32),
    /// `map<K, V>`.
    Map(Box<Ty>, Box<Ty>),
    /// `tuple<..>`.
    Tuple(Vec<Ty>),
    /// `option<T>`.
    Option(Box<Ty>),
    /// `result<T, E>`, either side possibly empty.
    Result(Option<Box<Ty>>, Option<Box<Ty>>),
    /// An owned handle to the resource of this name (`interface#name`).
    Own(String),
    /// A borrowed handle to the resource of this name.
    Borrow(String),
    /// `future<T>`.
    Future(Option<Box<Ty>>),
    /// `stream<T>`.
    Stream(Option<Box<Ty>>),
    /// The named type of this name in the description's type table.
    Named(String),
}

/// A named type.
#[derive(Clone, Debug, PartialEq)]
pub struct TypeInfo {
    /// Its documentation.
    pub docs: String,
    /// What it is.
    pub kind: TypeKind,
}

/// What a named type is.
#[derive(Clone, Debug, PartialEq)]
pub enum TypeKind {
    /// A record: its fields, in order.
    Record(Vec<(String, Ty)>),
    /// A variant: its cases, in order, each with its payload type.
    Variant(Vec<(String, Option<Ty>)>),
    /// An enum: its cases, in order.
    Enum(Vec<String>),
    /// Flags: their names, in order.
    Flags(Vec<String>),
    /// A resource. Its constructor, methods and static functions are
    /// functions of its interface.
    Resource,
    /// Another name for a type.
    Alias(Ty),
}

impl Description {
    /// Describes the component `wasm` of the package described by
    /// `manifest`, whose digest is `digest`: every interface it exports
    /// outside the platform, with the laws `[laws]` declares.
    pub fn of_component(wasm: &[u8], manifest: &Manifest, digest: &str) -> Result<Self, Error> {
        let decoded =
            wit_component::decode(wasm).map_err(|e| Error::Component(format!("{e:#}")))?;
        let wit_component::DecodedWasm::Component(resolve, world) = decoded else {
            return Err(Error::Component(
                "not a component (a WIT package was given)".into(),
            ));
        };
        let mut reader = Reader {
            resolve: &resolve,
            types: BTreeMap::new(),
        };
        let mut interfaces = Vec::new();
        for item in resolve.worlds[world].exports.values() {
            let WorldItem::Interface { id, .. } = item else {
                continue;
            };
            let Some(name) = resolve.id_of(*id) else {
                continue;
            };
            if name.starts_with(PLATFORM) {
                continue;
            }
            let iface = &resolve.interfaces[*id];
            let mut functions = Vec::new();
            for (fname, f) in &iface.functions {
                let law = manifest.law_of(Some(&name), fname);
                functions.push(FunctionInfo {
                    name: fname.clone(),
                    docs: docs(&f.docs),
                    params: Some(
                        f.params
                            .iter()
                            .map(|p| Param {
                                name: p.name.clone(),
                                ty: reader.ty(&p.ty),
                            })
                            .collect(),
                    ),
                    result: f.result.as_ref().map(|t| reader.ty(t)),
                    law: law.map(|l| l.law),
                    effect_key: law.and_then(|l| l.effect_key.clone()),
                });
            }
            let short = short_name(&name).to_string();
            let mut printer = wit_component::WitPrinter::default();
            printer
                .print_interface_outer(&resolve, *id, &short)
                .and_then(|()| {
                    printer.output.indent_start();
                    printer.print_interface(&resolve, *id)?;
                    printer.output.indent_end();
                    Ok(())
                })
                .map_err(|e| Error::Component(format!("printing {name}: {e:#}")))?;
            interfaces.push(InterfaceInfo {
                name,
                docs: docs(&iface.docs),
                wit: printer.output.to_string(),
                functions,
            });
        }
        interfaces.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(Description {
            service: manifest.service.id.clone(),
            version: manifest.service.version.clone(),
            digest: digest.to_string(),
            mode: Some(manifest.service.mode),
            interfaces,
            types: reader.types,
        })
    }

    /// Describes a worker of a program's own functions, from their names
    /// (`interface.function`) and their laws. Their types are unknown.
    pub fn of_functions(service: &str, digest: &str, functions: &[(String, Law)]) -> Self {
        let mut by_interface: BTreeMap<&str, Vec<FunctionInfo>> = BTreeMap::new();
        for (name, law) in functions {
            let (interface, function) = name.split_once('.').unwrap_or(("", name));
            by_interface
                .entry(interface)
                .or_default()
                .push(FunctionInfo {
                    name: function.to_string(),
                    docs: String::new(),
                    params: None,
                    result: None,
                    law: Some(*law),
                    effect_key: None,
                });
        }
        Description {
            service: service.to_string(),
            version: String::new(),
            digest: digest.to_string(),
            mode: None,
            interfaces: by_interface
                .into_iter()
                .map(|(name, mut functions)| {
                    functions.sort_by(|a, b| a.name.cmp(&b.name));
                    InterfaceInfo {
                        name: name.to_string(),
                        docs: String::new(),
                        wit: String::new(),
                        functions,
                    }
                })
                .collect(),
            types: BTreeMap::new(),
        }
    }

    /// The exported interface that `interface` names, by its full or its
    /// short name.
    pub fn interface(&self, interface: &str) -> Option<&InterfaceInfo> {
        self.interfaces
            .iter()
            .find(|i| i.name == interface)
            .or_else(|| self.interfaces.iter().find(|i| i.short_name() == interface))
    }

    /// The function that a call names, `interface.function` with the
    /// interface's short or full name, and its interface.
    pub fn function(&self, call: &str) -> Option<(&InterfaceInfo, &FunctionInfo)> {
        // A full name contains dots in its version, so try each exported
        // interface's names as a prefix.
        self.interfaces.iter().find_map(|i| {
            [i.name.as_str(), i.short_name()]
                .into_iter()
                .find_map(|prefix| {
                    let rest = call.strip_prefix(prefix)?.strip_prefix('.')?;
                    i.functions.iter().find(|f| f.name == rest)
                })
                .map(|f| (i, f))
        })
    }

    /// The description as a NoxDataType value (protocol.md, section 9.9).
    pub fn to_value(&self) -> Value {
        let mut map = BTreeMap::new();
        map.insert("service".into(), text(&self.service));
        if !self.version.is_empty() {
            map.insert("version".into(), text(&self.version));
        }
        map.insert("digest".into(), text(&self.digest));
        map.insert(
            "mode".into(),
            text(self.mode.map_or("program", Mode::as_str)),
        );
        map.insert(
            "interfaces".into(),
            Value::List(self.interfaces.iter().map(interface_value).collect()),
        );
        map.insert(
            "types".into(),
            Value::Map(
                self.types
                    .iter()
                    .map(|(name, t)| (name.clone(), type_info_value(t)))
                    .collect(),
            ),
        );
        Value::Map(map)
    }

    /// Reads a description from its NoxDataType value.
    pub fn from_value(value: &Value) -> Result<Self, String> {
        let map = as_map(value, "a description")?;
        let mode = match get_text(map, "mode")? {
            "program" => None,
            "user" => Some(Mode::User),
            "kernel" => Some(Mode::Kernel),
            other => return Err(format!("unknown mode `{other}`")),
        };
        let interfaces = as_list(field(map, "interfaces")?, "interfaces")?
            .iter()
            .map(interface_from)
            .collect::<Result<_, _>>()?;
        let types = match map.get("types") {
            None => BTreeMap::new(),
            Some(t) => as_map(t, "types")?
                .iter()
                .map(|(name, t)| Ok((name.clone(), type_info_from(t)?)))
                .collect::<Result<_, String>>()?,
        };
        Ok(Description {
            service: get_text(map, "service")?.to_string(),
            version: opt_text(map, "version")?.unwrap_or_default(),
            digest: get_text(map, "digest")?.to_string(),
            mode,
            interfaces,
            types,
        })
    }
}

/// `example:hello/greet@0.1.0` gives `greet`.
fn short_name(interface: &str) -> &str {
    let tail = interface.rsplit_once('/').map_or(interface, |(_, t)| t);
    tail.split_once('@').map_or(tail, |(n, _)| n)
}

fn docs(d: &wit_parser::Docs) -> String {
    d.contents.clone().unwrap_or_default()
}

/// Reads types out of a [`Resolve`], collecting the named ones.
struct Reader<'a> {
    resolve: &'a Resolve,
    types: BTreeMap<String, TypeInfo>,
}

impl Reader<'_> {
    fn ty(&mut self, t: &Type) -> Ty {
        match t {
            Type::Bool => Ty::Bool,
            Type::U8 => Ty::U8,
            Type::U16 => Ty::U16,
            Type::U32 => Ty::U32,
            Type::U64 => Ty::U64,
            Type::S8 => Ty::S8,
            Type::S16 => Ty::S16,
            Type::S32 => Ty::S32,
            Type::S64 => Ty::S64,
            Type::F32 => Ty::F32,
            Type::F64 => Ty::F64,
            Type::Char => Ty::Char,
            Type::String => Ty::String,
            Type::ErrorContext => Ty::ErrorContext,
            Type::Id(id) => self.id(*id),
        }
    }

    fn id(&mut self, id: TypeId) -> Ty {
        let def = &self.resolve.types[id];
        if def.name.is_some() {
            // Another name for a named type, as `use` makes: the original.
            if let TypeDefKind::Type(Type::Id(target)) = def.kind
                && self.resolve.types[target].name.is_some()
            {
                return self.id(target);
            }
            if matches!(def.kind, TypeDefKind::Resource) && self.is_callable(id) {
                return Ty::Callable;
            }
            let name = self.name_of(id);
            if !self.types.contains_key(&name) {
                // Reserve the name first: a resource's methods refer to it.
                self.types.insert(
                    name.clone(),
                    TypeInfo {
                        docs: docs(&def.docs),
                        kind: TypeKind::Resource,
                    },
                );
                let kind = self.kind(&def.kind);
                if let Some(info) = self.types.get_mut(&name) {
                    info.kind = kind;
                }
            }
            return Ty::Named(name);
        }
        match &def.kind {
            TypeDefKind::Handle(Handle::Own(r)) => self.handle(*r, true),
            TypeDefKind::Handle(Handle::Borrow(r)) => self.handle(*r, false),
            TypeDefKind::List(t) => Ty::List(Box::new(self.ty(t))),
            TypeDefKind::FixedLengthList(t, n) => Ty::FixedList(Box::new(self.ty(t)), *n),
            TypeDefKind::Map(k, v) => Ty::Map(Box::new(self.ty(k)), Box::new(self.ty(v))),
            TypeDefKind::Tuple(t) => Ty::Tuple(t.types.iter().map(|t| self.ty(t)).collect()),
            TypeDefKind::Option(t) => Ty::Option(Box::new(self.ty(t))),
            TypeDefKind::Result(r) => Ty::Result(
                r.ok.as_ref().map(|t| Box::new(self.ty(t))),
                r.err.as_ref().map(|t| Box::new(self.ty(t))),
            ),
            TypeDefKind::Future(t) => Ty::Future(t.as_ref().map(|t| Box::new(self.ty(t)))),
            TypeDefKind::Stream(t) => Ty::Stream(t.as_ref().map(|t| Box::new(self.ty(t)))),
            TypeDefKind::Type(t) => self.ty(t),
            // An anonymous record, variant and the like do not exist in
            // WIT; a resolved package has no unknown types.
            other => Ty::Named(format!("<{}>", other.as_str())),
        }
    }

    fn kind(&mut self, kind: &TypeDefKind) -> TypeKind {
        match kind {
            TypeDefKind::Record(r) => TypeKind::Record(
                r.fields
                    .iter()
                    .map(|f| (f.name.clone(), self.ty(&f.ty)))
                    .collect(),
            ),
            TypeDefKind::Variant(v) => TypeKind::Variant(
                v.cases
                    .iter()
                    .map(|c| (c.name.clone(), c.ty.as_ref().map(|t| self.ty(t))))
                    .collect(),
            ),
            TypeDefKind::Enum(e) => {
                TypeKind::Enum(e.cases.iter().map(|c| c.name.clone()).collect())
            }
            TypeDefKind::Flags(f) => {
                TypeKind::Flags(f.flags.iter().map(|f| f.name.clone()).collect())
            }
            TypeDefKind::Resource => TypeKind::Resource,
            TypeDefKind::Type(t) => TypeKind::Alias(self.ty(t)),
            // A named list, option, handle and the like.
            other => TypeKind::Alias(self.anonymous(other)),
        }
    }

    /// The structure of an anonymous type definition.
    fn anonymous(&mut self, kind: &TypeDefKind) -> Ty {
        match kind {
            TypeDefKind::Handle(Handle::Own(r)) => self.handle(*r, true),
            TypeDefKind::Handle(Handle::Borrow(r)) => self.handle(*r, false),
            TypeDefKind::List(t) => Ty::List(Box::new(self.ty(t))),
            TypeDefKind::FixedLengthList(t, n) => Ty::FixedList(Box::new(self.ty(t)), *n),
            TypeDefKind::Map(k, v) => Ty::Map(Box::new(self.ty(k)), Box::new(self.ty(v))),
            TypeDefKind::Tuple(t) => Ty::Tuple(t.types.iter().map(|t| self.ty(t)).collect()),
            TypeDefKind::Option(t) => Ty::Option(Box::new(self.ty(t))),
            TypeDefKind::Result(r) => Ty::Result(
                r.ok.as_ref().map(|t| Box::new(self.ty(t))),
                r.err.as_ref().map(|t| Box::new(self.ty(t))),
            ),
            TypeDefKind::Future(t) => Ty::Future(t.as_ref().map(|t| Box::new(self.ty(t)))),
            TypeDefKind::Stream(t) => Ty::Stream(t.as_ref().map(|t| Box::new(self.ty(t)))),
            other => Ty::Named(format!("<{}>", other.as_str())),
        }
    }

    fn handle(&mut self, resource: TypeId, own: bool) -> Ty {
        let resource = self.original(resource);
        if self.is_callable(resource) {
            return Ty::Callable;
        }
        let Ty::Named(name) = self.id(resource) else {
            return Ty::Callable;
        };
        if own { Ty::Own(name) } else { Ty::Borrow(name) }
    }

    /// The type another name stands for.
    fn original(&self, mut id: TypeId) -> TypeId {
        while let TypeDefKind::Type(Type::Id(target)) = self.resolve.types[id].kind {
            id = target;
        }
        id
    }

    /// Whether `id` is the platform's `callable` resource.
    fn is_callable(&self, id: TypeId) -> bool {
        let id = self.original(id);
        let def = &self.resolve.types[id];
        def.name.as_deref() == Some("callable")
            && matches!(def.owner, TypeOwner::Interface(i)
                if self.resolve.id_of(i).is_some_and(|n| platform_interface(&n) == Some("types")))
    }

    /// `interface#name`, or `world#name` for a type a world defines.
    fn name_of(&self, id: TypeId) -> String {
        let def = &self.resolve.types[id];
        let name = def.name.clone().unwrap_or_default();
        let owner = match def.owner {
            TypeOwner::Interface(i) => self
                .resolve
                .id_of(i)
                .or_else(|| self.resolve.interfaces[i].name.clone())
                .unwrap_or_default(),
            TypeOwner::World(w) => self.resolve.worlds[w].name.clone(),
            TypeOwner::None => String::new(),
        };
        format!("{owner}#{name}")
    }
}

// ----- NoxDataType form ------------------------------------------------------

fn text(s: &str) -> Value {
    Value::Text(s.to_string())
}

fn interface_value(i: &InterfaceInfo) -> Value {
    let mut map = BTreeMap::new();
    map.insert("name".into(), text(&i.name));
    if !i.docs.is_empty() {
        map.insert("docs".into(), text(&i.docs));
    }
    if !i.wit.is_empty() {
        map.insert("wit".into(), text(&i.wit));
    }
    map.insert(
        "functions".into(),
        Value::List(i.functions.iter().map(function_value).collect()),
    );
    Value::Map(map)
}

fn function_value(f: &FunctionInfo) -> Value {
    let mut map = BTreeMap::new();
    map.insert("name".into(), text(&f.name));
    if !f.docs.is_empty() {
        map.insert("docs".into(), text(&f.docs));
    }
    if let Some(params) = &f.params {
        map.insert(
            "params".into(),
            Value::List(
                params
                    .iter()
                    .map(|p| {
                        Value::Map(BTreeMap::from([
                            ("name".into(), text(&p.name)),
                            ("type".into(), ty_value(&p.ty)),
                        ]))
                    })
                    .collect(),
            ),
        );
        map.insert(
            "result".into(),
            f.result.as_ref().map_or(Value::Null, ty_value),
        );
    }
    if let Some(law) = f.law {
        map.insert("law".into(), text(law.as_str()));
    }
    if let Some(key) = &f.effect_key {
        map.insert("effect-key".into(), text(key));
    }
    Value::Map(map)
}

fn one(key: &str, value: Value) -> Value {
    Value::Map(BTreeMap::from([(key.to_string(), value)]))
}

fn opt_ty(t: &Option<Box<Ty>>) -> Value {
    t.as_deref().map_or(Value::Null, ty_value)
}

/// A type as a NoxDataType value.
pub fn ty_value(t: &Ty) -> Value {
    match t {
        Ty::Bool => text("bool"),
        Ty::S8 => text("s8"),
        Ty::U8 => text("u8"),
        Ty::S16 => text("s16"),
        Ty::U16 => text("u16"),
        Ty::S32 => text("s32"),
        Ty::U32 => text("u32"),
        Ty::S64 => text("s64"),
        Ty::U64 => text("u64"),
        Ty::F32 => text("f32"),
        Ty::F64 => text("f64"),
        Ty::Char => text("char"),
        Ty::String => text("string"),
        Ty::Callable => text("callable"),
        Ty::ErrorContext => text("error-context"),
        Ty::List(t) => one("list", ty_value(t)),
        Ty::FixedList(t, n) => one(
            "fixed-list",
            Value::Map(BTreeMap::from([
                ("type".into(), ty_value(t)),
                ("length".into(), Value::Int((*n).into())),
            ])),
        ),
        Ty::Map(k, v) => one(
            "map",
            Value::Map(BTreeMap::from([
                ("key".into(), ty_value(k)),
                ("value".into(), ty_value(v)),
            ])),
        ),
        Ty::Tuple(ts) => one("tuple", Value::List(ts.iter().map(ty_value).collect())),
        Ty::Option(t) => one("option", ty_value(t)),
        Ty::Result(ok, err) => one(
            "result",
            Value::Map(BTreeMap::from([
                ("ok".into(), opt_ty(ok)),
                ("err".into(), opt_ty(err)),
            ])),
        ),
        Ty::Own(r) => one("own", text(r)),
        Ty::Borrow(r) => one("borrow", text(r)),
        Ty::Future(t) => one("future", opt_ty(t)),
        Ty::Stream(t) => one("stream", opt_ty(t)),
        Ty::Named(n) => one("type", text(n)),
    }
}

fn type_info_value(t: &TypeInfo) -> Value {
    let mut map = BTreeMap::new();
    if !t.docs.is_empty() {
        map.insert("docs".into(), text(&t.docs));
    }
    let named = |items: &[(String, Value)]| {
        Value::List(
            items
                .iter()
                .map(|(name, v)| {
                    Value::Map(BTreeMap::from([
                        ("name".into(), text(name)),
                        ("type".into(), v.clone()),
                    ]))
                })
                .collect(),
        )
    };
    let (kind, extra) = match &t.kind {
        TypeKind::Record(fields) => (
            "record",
            Some((
                "fields",
                named(
                    &fields
                        .iter()
                        .map(|(n, t)| (n.clone(), ty_value(t)))
                        .collect::<Vec<_>>(),
                ),
            )),
        ),
        TypeKind::Variant(cases) => (
            "variant",
            Some((
                "cases",
                named(
                    &cases
                        .iter()
                        .map(|(n, t)| (n.clone(), t.as_ref().map_or(Value::Null, ty_value)))
                        .collect::<Vec<_>>(),
                ),
            )),
        ),
        TypeKind::Enum(cases) => (
            "enum",
            Some((
                "cases",
                Value::List(cases.iter().map(|c| text(c)).collect()),
            )),
        ),
        TypeKind::Flags(flags) => (
            "flags",
            Some((
                "flags",
                Value::List(flags.iter().map(|f| text(f)).collect()),
            )),
        ),
        TypeKind::Resource => ("resource", None),
        TypeKind::Alias(t) => ("alias", Some(("type", ty_value(t)))),
    };
    map.insert("kind".into(), text(kind));
    if let Some((key, value)) = extra {
        map.insert(key.into(), value);
    }
    Value::Map(map)
}

fn as_map<'a>(v: &'a Value, what: &str) -> Result<&'a BTreeMap<String, Value>, String> {
    match v {
        Value::Map(m) => Ok(m),
        _ => Err(format!("{what} is not a map")),
    }
}

fn as_list<'a>(v: &'a Value, what: &str) -> Result<&'a [Value], String> {
    match v {
        Value::List(l) => Ok(l),
        _ => Err(format!("{what} is not a list")),
    }
}

fn as_text<'a>(v: &'a Value, what: &str) -> Result<&'a str, String> {
    match v {
        Value::Text(t) => Ok(t),
        _ => Err(format!("{what} is not text")),
    }
}

fn field<'a>(map: &'a BTreeMap<String, Value>, key: &str) -> Result<&'a Value, String> {
    map.get(key).ok_or_else(|| format!("`{key}` is missing"))
}

fn get_text<'a>(map: &'a BTreeMap<String, Value>, key: &str) -> Result<&'a str, String> {
    as_text(field(map, key)?, key)
}

fn opt_text(map: &BTreeMap<String, Value>, key: &str) -> Result<Option<String>, String> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => Ok(Some(as_text(v, key)?.to_string())),
    }
}

fn interface_from(v: &Value) -> Result<InterfaceInfo, String> {
    let map = as_map(v, "an interface")?;
    Ok(InterfaceInfo {
        name: get_text(map, "name")?.to_string(),
        docs: opt_text(map, "docs")?.unwrap_or_default(),
        wit: opt_text(map, "wit")?.unwrap_or_default(),
        functions: as_list(field(map, "functions")?, "functions")?
            .iter()
            .map(function_from)
            .collect::<Result<_, _>>()?,
    })
}

fn function_from(v: &Value) -> Result<FunctionInfo, String> {
    let map = as_map(v, "a function")?;
    let params = match map.get("params") {
        None => None,
        Some(p) => Some(
            as_list(p, "params")?
                .iter()
                .map(|p| {
                    let p = as_map(p, "a parameter")?;
                    Ok(Param {
                        name: get_text(p, "name")?.to_string(),
                        ty: ty_from(field(p, "type")?)?,
                    })
                })
                .collect::<Result<_, String>>()?,
        ),
    };
    let result = match map.get("result") {
        None | Some(Value::Null) => None,
        Some(t) => Some(ty_from(t)?),
    };
    let law = opt_text(map, "law")?
        .map(|l| l.parse::<Law>())
        .transpose()?;
    Ok(FunctionInfo {
        name: get_text(map, "name")?.to_string(),
        docs: opt_text(map, "docs")?.unwrap_or_default(),
        params,
        result,
        law,
        effect_key: opt_text(map, "effect-key")?,
    })
}

fn opt_ty_from(v: &Value) -> Result<Option<Box<Ty>>, String> {
    match v {
        Value::Null => Ok(None),
        t => Ok(Some(Box::new(ty_from(t)?))),
    }
}

/// Reads a type from its NoxDataType value.
pub fn ty_from(v: &Value) -> Result<Ty, String> {
    if let Value::Text(name) = v {
        return Ok(match name.as_str() {
            "bool" => Ty::Bool,
            "s8" => Ty::S8,
            "u8" => Ty::U8,
            "s16" => Ty::S16,
            "u16" => Ty::U16,
            "s32" => Ty::S32,
            "u32" => Ty::U32,
            "s64" => Ty::S64,
            "u64" => Ty::U64,
            "f32" => Ty::F32,
            "f64" => Ty::F64,
            "char" => Ty::Char,
            "string" => Ty::String,
            "callable" => Ty::Callable,
            "error-context" => Ty::ErrorContext,
            other => return Err(format!("unknown type `{other}`")),
        });
    }
    let map = as_map(v, "a type")?;
    let [(key, inner)] = map.iter().collect::<Vec<_>>()[..] else {
        return Err("a type is a name or a map with one entry".into());
    };
    let boxed = |v: &Value| ty_from(v).map(Box::new);
    Ok(match key.as_str() {
        "list" => Ty::List(boxed(inner)?),
        "fixed-list" => {
            let m = as_map(inner, "fixed-list")?;
            let length = match field(m, "length")? {
                Value::Int(n) => u32::try_from(*n).map_err(|_| "length out of range")?,
                _ => return Err("length is not an integer".into()),
            };
            Ty::FixedList(boxed(field(m, "type")?)?, length)
        }
        "map" => {
            let m = as_map(inner, "map")?;
            Ty::Map(boxed(field(m, "key")?)?, boxed(field(m, "value")?)?)
        }
        "tuple" => Ty::Tuple(
            as_list(inner, "tuple")?
                .iter()
                .map(ty_from)
                .collect::<Result<_, _>>()?,
        ),
        "option" => Ty::Option(boxed(inner)?),
        "result" => {
            let m = as_map(inner, "result")?;
            let side = |k: &str| m.get(k).map_or(Ok(None), opt_ty_from);
            Ty::Result(side("ok")?, side("err")?)
        }
        "own" => Ty::Own(as_text(inner, "own")?.to_string()),
        "borrow" => Ty::Borrow(as_text(inner, "borrow")?.to_string()),
        "future" => Ty::Future(opt_ty_from(inner)?),
        "stream" => Ty::Stream(opt_ty_from(inner)?),
        "type" => Ty::Named(as_text(inner, "type")?.to_string()),
        other => return Err(format!("unknown type `{other}`")),
    })
}

fn named_from(v: &Value, what: &str) -> Result<Vec<(String, Value)>, String> {
    as_list(v, what)?
        .iter()
        .map(|item| {
            let m = as_map(item, what)?;
            Ok((get_text(m, "name")?.to_string(), field(m, "type")?.clone()))
        })
        .collect()
}

fn texts_from(v: &Value, what: &str) -> Result<Vec<String>, String> {
    as_list(v, what)?
        .iter()
        .map(|t| as_text(t, what).map(str::to_string))
        .collect()
}

fn type_info_from(v: &Value) -> Result<TypeInfo, String> {
    let map = as_map(v, "a type definition")?;
    let kind = match get_text(map, "kind")? {
        "record" => TypeKind::Record(
            named_from(field(map, "fields")?, "fields")?
                .into_iter()
                .map(|(n, t)| Ok((n, ty_from(&t)?)))
                .collect::<Result<_, String>>()?,
        ),
        "variant" => TypeKind::Variant(
            named_from(field(map, "cases")?, "cases")?
                .into_iter()
                .map(|(n, t)| {
                    Ok((
                        n,
                        match t {
                            Value::Null => None,
                            t => Some(ty_from(&t)?),
                        },
                    ))
                })
                .collect::<Result<_, String>>()?,
        ),
        "enum" => TypeKind::Enum(texts_from(field(map, "cases")?, "cases")?),
        "flags" => TypeKind::Flags(texts_from(field(map, "flags")?, "flags")?),
        "resource" => TypeKind::Resource,
        "alias" => TypeKind::Alias(ty_from(field(map, "type")?)?),
        other => return Err(format!("unknown kind `{other}`")),
    };
    Ok(TypeInfo {
        docs: opt_text(map, "docs")?.unwrap_or_default(),
        kind,
    })
}
