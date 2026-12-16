//! Component values (`Val`) to and from NoxDataType values, guided by the
//! function's WIT types.
//!
//! | WIT | NoxDataType |
//! |---|---|
//! | `bool` | `Bool` |
//! | integers | `Int` (a `u64` above `i64::MAX` does not fit) |
//! | `f32`, `f64` | `Float` (an `Int` is accepted as an argument) |
//! | `char`, `string` | `Text` |
//! | `list<u8>` | `Bytes` (a `List` of integers is accepted as an argument) |
//! | `list<T>`, `tuple<..>` | `List` |
//! | `record` | `Map` by field name; a missing `option` field is `none` |
//! | `option<T>` | `Null`, or the value itself |
//! | `variant` | `Text` (the case) for a case without payload, else `Map` `{case: payload}` |
//! | `enum` | `Text` |
//! | `result<T, E>` | `Map` `{"ok": T}` or `{"err": E}`, `Null` without a payload |
//! | `flags` | `List` of `Text` |
//! | `callable` | `Callable` |
//! | a session (`own`, `borrow`) | `Text`, `session:<n>`, for a client connected to the worker |

use std::collections::BTreeMap;

use noxerve_datatype::Value;
use wasmtime::component::types::{Case, Field};
use wasmtime::component::{ResourceAny, Type, Val};

/// A converter for arguments of handle types (`own<T>`, `borrow<T>`).
pub(crate) type Handles<'a> = dyn FnMut(&Value, &Type) -> Result<Val, String> + 'a;

/// Converts an argument to the component value of type `ty`. `handles`
/// converts the arguments of handle types, or refuses them.
pub(crate) fn to_val(value: &Value, ty: &Type, handles: &mut Handles<'_>) -> Result<Val, String> {
    let mismatch = || format!("expected {}, got {}", type_name(ty), describe(value));
    Ok(match ty {
        Type::Bool => match value {
            Value::Bool(b) => Val::Bool(*b),
            _ => return Err(mismatch()),
        },
        Type::S8 => Val::S8(int(value, ty)?),
        Type::U8 => Val::U8(int(value, ty)?),
        Type::S16 => Val::S16(int(value, ty)?),
        Type::U16 => Val::U16(int(value, ty)?),
        Type::S32 => Val::S32(int(value, ty)?),
        Type::U32 => Val::U32(int(value, ty)?),
        Type::S64 => Val::S64(int(value, ty)?),
        Type::U64 => Val::U64(int(value, ty)?),
        Type::Float32 => Val::Float32(float(value).ok_or_else(mismatch)? as f32),
        Type::Float64 => Val::Float64(float(value).ok_or_else(mismatch)?),
        Type::Char => match value {
            Value::Text(s) if s.chars().count() == 1 => Val::Char(s.chars().next().unwrap_or(' ')),
            _ => return Err(mismatch()),
        },
        Type::String => match value {
            Value::Text(s) => Val::String(s.clone()),
            _ => return Err(mismatch()),
        },
        Type::List(list) => {
            let elem = list.ty();
            match value {
                Value::Bytes(bytes) if elem == Type::U8 => {
                    Val::List(bytes.iter().map(|b| Val::U8(*b)).collect())
                }
                Value::List(items) => Val::List(
                    items
                        .iter()
                        .map(|v| to_val(v, &elem, handles))
                        .collect::<Result<_, _>>()?,
                ),
                _ => return Err(mismatch()),
            }
        }
        Type::FixedLengthList(list) => {
            let elem = list.ty();
            match value {
                Value::List(items) if items.len() == list.len() as usize => Val::FixedLengthList(
                    items
                        .iter()
                        .map(|v| to_val(v, &elem, handles))
                        .collect::<Result<_, _>>()?,
                ),
                _ => return Err(mismatch()),
            }
        }
        Type::Map(map) => match value {
            Value::Map(entries) if map.key() == Type::String => Val::Map(
                entries
                    .iter()
                    .map(|(k, v)| Ok((Val::String(k.clone()), to_val(v, &map.value(), handles)?)))
                    .collect::<Result<_, String>>()?,
            ),
            _ => return Err(mismatch()),
        },
        Type::Record(record) => match value {
            Value::Map(entries) => Val::Record(fields(entries, record.fields(), handles)?),
            _ => return Err(mismatch()),
        },
        Type::Tuple(tuple) => match value {
            Value::List(items) if items.len() == tuple.types().len() => Val::Tuple(
                items
                    .iter()
                    .zip(tuple.types())
                    .map(|(v, t)| to_val(v, &t, handles))
                    .collect::<Result<_, _>>()?,
            ),
            _ => return Err(mismatch()),
        },
        Type::Variant(variant) => {
            let (name, payload) = case(value).ok_or_else(mismatch)?;
            let found: Option<Case<'_>> = variant.cases().find(|c| c.name == name);
            let Some(found) = found else {
                let names: Vec<_> = variant.cases().map(|c| c.name.to_string()).collect();
                return Err(format!(
                    "no case `{name}`; the cases are {}",
                    names.join(", ")
                ));
            };
            let payload = match (found.ty, payload) {
                (None, None | Some(Value::Null)) => None,
                (Some(t), Some(p)) => Some(Box::new(to_val(p, &t, handles)?)),
                (Some(t), None) => return Err(format!("case `{name}` needs a {}", type_name(&t))),
                (None, Some(_)) => return Err(format!("case `{name}` has no payload")),
            };
            Val::Variant(name.to_string(), payload)
        }
        Type::Enum(e) => match value {
            Value::Text(name) if e.names().any(|n| n == name) => Val::Enum(name.clone()),
            Value::Text(name) => {
                let names: Vec<_> = e.names().collect();
                return Err(format!(
                    "no case `{name}`; the cases are {}",
                    names.join(", ")
                ));
            }
            _ => return Err(mismatch()),
        },
        Type::Option(option) => match value {
            Value::Null => Val::Option(None),
            v => Val::Option(Some(Box::new(to_val(v, &option.ty(), handles)?))),
        },
        Type::Result(result) => {
            let (name, payload) = case(value).ok_or_else(mismatch)?;
            let side = match name {
                "ok" => result.ok(),
                "err" => result.err(),
                _ => {
                    return Err(format!(
                        "expected {{\"ok\": ..}} or {{\"err\": ..}}, got `{name}`"
                    ));
                }
            };
            let payload = match (side, payload) {
                (None, None | Some(Value::Null)) => None,
                (Some(t), Some(p)) => Some(Box::new(to_val(p, &t, handles)?)),
                (Some(t), None) => return Err(format!("`{name}` needs a {}", type_name(&t))),
                (None, Some(_)) => return Err(format!("`{name}` has no payload")),
            };
            Val::Result(if name == "ok" {
                Ok(payload)
            } else {
                Err(payload)
            })
        }
        Type::Flags(flags) => match value {
            Value::List(items) => Val::Flags(
                items
                    .iter()
                    .map(|v| match v {
                        Value::Text(f) if flags.names().any(|n| n == f) => Ok(f.clone()),
                        other => Err(format!("not a flag: {}", describe(other))),
                    })
                    .collect::<Result<_, _>>()?,
            ),
            _ => return Err(mismatch()),
        },
        Type::Own(_) | Type::Borrow(_) => handles(value, ty)?,
        Type::Future(_) | Type::Stream(_) | Type::ErrorContext => {
            return Err(format!("{} cannot be passed as an argument", type_name(ty)));
        }
    })
}

/// Converts a result to a value. `resource` converts each resource handle
/// in it, or refuses it.
pub(crate) fn from_val(
    val: Val,
    resource: &mut dyn FnMut(ResourceAny) -> Result<Value, String>,
) -> Result<Value, String> {
    Ok(match val {
        Val::Bool(b) => Value::Bool(b),
        Val::S8(i) => Value::Int(i.into()),
        Val::U8(i) => Value::Int(i.into()),
        Val::S16(i) => Value::Int(i.into()),
        Val::U16(i) => Value::Int(i.into()),
        Val::S32(i) => Value::Int(i.into()),
        Val::U32(i) => Value::Int(i.into()),
        Val::S64(i) => Value::Int(i),
        Val::U64(i) => Value::Int(
            i.try_into()
                .map_err(|_| format!("{i} is too large for a NoxDataType integer"))?,
        ),
        Val::Float32(f) => Value::Float(f.into()),
        Val::Float64(f) => Value::Float(f),
        Val::Char(c) => Value::Text(c.to_string()),
        Val::String(s) => Value::Text(s),
        Val::List(items) if !items.is_empty() && items.iter().all(|v| matches!(v, Val::U8(_))) => {
            Value::Bytes(
                items
                    .into_iter()
                    .map(|v| if let Val::U8(b) = v { b } else { 0 })
                    .collect(),
            )
        }
        Val::List(items) | Val::Tuple(items) | Val::FixedLengthList(items) => Value::List(
            items
                .into_iter()
                .map(|v| from_val(v, resource))
                .collect::<Result<_, _>>()?,
        ),
        Val::Map(entries) => {
            let all_text = entries.iter().all(|(k, _)| matches!(k, Val::String(_)));
            if all_text {
                let mut map = BTreeMap::new();
                for (k, v) in entries {
                    if let Val::String(k) = k {
                        map.insert(k, from_val(v, resource)?);
                    }
                }
                Value::Map(map)
            } else {
                Value::List(
                    entries
                        .into_iter()
                        .map(|(k, v)| {
                            Ok(Value::List(vec![
                                from_val(k, resource)?,
                                from_val(v, resource)?,
                            ]))
                        })
                        .collect::<Result<_, String>>()?,
                )
            }
        }
        Val::Record(fields) => Value::Map(
            fields
                .into_iter()
                .map(|(k, v)| Ok((k, from_val(v, resource)?)))
                .collect::<Result<_, String>>()?,
        ),
        Val::Variant(name, None) | Val::Enum(name) => Value::Text(name),
        Val::Variant(name, Some(payload)) => {
            Value::Map(BTreeMap::from([(name, from_val(*payload, resource)?)]))
        }
        Val::Option(None) => Value::Null,
        Val::Option(Some(v)) => from_val(*v, resource)?,
        Val::Result(result) => {
            let (name, payload) = match result {
                Ok(p) => ("ok", p),
                Err(p) => ("err", p),
            };
            let payload = match payload {
                Some(p) => from_val(*p, resource)?,
                None => Value::Null,
            };
            Value::Map(BTreeMap::from([(name.to_string(), payload)]))
        }
        Val::Flags(names) => Value::List(names.into_iter().map(Value::Text).collect()),
        Val::Resource(any) => resource(any)?,
        Val::Future(_) | Val::Stream(_) | Val::ErrorContext(_) => {
            return Err("futures and streams cannot be returned here".into());
        }
    })
}

/// The fields of a record, from a map keyed by field name.
fn fields<'a>(
    entries: &BTreeMap<String, Value>,
    declared: impl Iterator<Item = Field<'a>>,
    handles: &mut Handles<'_>,
) -> Result<Vec<(String, Val)>, String> {
    let mut out = Vec::new();
    let mut known = Vec::new();
    for field in declared {
        known.push(field.name);
        let val = match entries.get(field.name) {
            Some(v) => {
                to_val(v, &field.ty, handles).map_err(|e| format!("field `{}`: {e}", field.name))?
            }
            None if matches!(field.ty, Type::Option(_)) => Val::Option(None),
            None => return Err(format!("missing field `{}`", field.name)),
        };
        out.push((field.name.to_string(), val));
    }
    if let Some(extra) = entries.keys().find(|k| !known.contains(&k.as_str())) {
        return Err(format!(
            "no field `{extra}`; the fields are {}",
            known.join(", ")
        ));
    }
    Ok(out)
}

/// A case written as `"name"` or `{"name": payload}`.
fn case(value: &Value) -> Option<(&str, Option<&Value>)> {
    match value {
        Value::Text(name) => Some((name, None)),
        Value::Map(entries) if entries.len() == 1 => {
            let (name, payload) = entries.iter().next()?;
            Some((name, Some(payload)))
        }
        _ => None,
    }
}

fn int<T: TryFrom<i64>>(value: &Value, ty: &Type) -> Result<T, String> {
    let i = match value {
        Value::Int(i) => *i,
        Value::Float(f) if f.fract() == 0.0 && f.abs() < 9.0e15 => *f as i64,
        other => {
            return Err(format!(
                "expected {}, got {}",
                type_name(ty),
                describe(other)
            ));
        }
    };
    T::try_from(i).map_err(|_| format!("{i} does not fit {}", type_name(ty)))
}

fn float(value: &Value) -> Option<f64> {
    match value {
        Value::Float(f) => Some(*f),
        Value::Int(i) => Some(*i as f64),
        _ => None,
    }
}

fn type_name(ty: &Type) -> &'static str {
    match ty {
        Type::Bool => "bool",
        Type::S8 => "s8",
        Type::U8 => "u8",
        Type::S16 => "s16",
        Type::U16 => "u16",
        Type::S32 => "s32",
        Type::U32 => "u32",
        Type::S64 => "s64",
        Type::U64 => "u64",
        Type::Float32 => "f32",
        Type::Float64 => "f64",
        Type::Char => "char",
        Type::String => "string",
        Type::List(_) => "list",
        Type::FixedLengthList(_) => "fixed-length list",
        Type::Map(_) => "map",
        Type::Record(_) => "record",
        Type::Tuple(_) => "tuple",
        Type::Variant(_) => "variant",
        Type::Enum(_) => "enum",
        Type::Option(_) => "option",
        Type::Result(_) => "result",
        Type::Flags(_) => "flags",
        Type::Own(_) | Type::Borrow(_) => "handle",
        Type::Future(_) => "future",
        Type::Stream(_) => "stream",
        Type::ErrorContext => "error-context",
    }
}

fn describe(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Int(_) => "an integer",
        Value::Float(_) => "a number",
        Value::Text(_) => "text",
        Value::Bytes(_) => "bytes",
        Value::List(_) => "a list",
        Value::Map(_) => "a map",
        Value::Callable(_) => "a callable",
    }
}
