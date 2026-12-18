//! Random values of a type, and a model of the runtime library's decoder.

use std::collections::BTreeMap;

use noxerve_datatype::Value;
use noxerve_pkg::describe::{Ty, TypeKind};
use noxerve_pkg::evolution::Types;

use super::types::Rng;

pub(super) fn resolve<'a>(mut ty: &'a Ty, types: &'a Types) -> Result<&'a Ty, &'a TypeKind> {
    loop {
        let Ty::Named(n) = ty else { return Ok(ty) };
        match &types[n].kind {
            TypeKind::Alias(t) => ty = t,
            kind => return Err(kind),
        }
    }
}

fn int_range(t: &Ty) -> Option<(i64, i64)> {
    Some(match t {
        Ty::U8 => (0, 255),
        Ty::S8 => (-128, 127),
        Ty::U16 => (0, 65535),
        Ty::S16 => (-32768, 32767),
        Ty::U32 => (0, u32::MAX as i64),
        Ty::S32 => (i32::MIN as i64, i32::MAX as i64),
        Ty::U64 | Ty::S64 => (i64::MIN, i64::MAX),
        _ => return None,
    })
}

/// A value of `ty`, as a caller of a function with that type sends it.
pub(super) fn value(ty: &Ty, types: &Types, rng: &mut Rng) -> Value {
    match resolve(ty, types) {
        Err(TypeKind::Record(fields)) => {
            let mut map = BTreeMap::new();
            for (n, t) in fields {
                // A caller may leave out an option field.
                if matches!(resolve(t, types), Ok(Ty::Option(_))) && rng.chance(3) {
                    continue;
                }
                map.insert(n.clone(), value(t, types, rng));
            }
            Value::Map(map)
        }
        Err(TypeKind::Variant(cases)) => {
            let (name, payload) = &cases[rng.below(cases.len())];
            match payload {
                None => Value::Text(name.clone()),
                Some(t) => Value::Map(BTreeMap::from([(name.clone(), value(t, types, rng))])),
            }
        }
        Err(TypeKind::Enum(names)) => Value::Text(names[rng.below(names.len())].clone()),
        Err(TypeKind::Flags(names)) => Value::List(
            names
                .iter()
                .filter(|_| rng.chance(2))
                .map(|n| Value::Text(n.clone()))
                .collect(),
        ),
        Err(TypeKind::Resource) => Value::Text("session:1".into()),
        Err(TypeKind::Alias(_)) => unreachable!("resolved"),
        Ok(t) => match t {
            Ty::Bool => Value::Bool(rng.chance(2)),
            Ty::F32 | Ty::F64 => Value::Float((rng.next() % 1000) as f64 / 8.0),
            Ty::Char => Value::Text(['x', 'é', '1'][rng.below(3)].to_string()),
            Ty::String => Value::Text(["", "hi", "a b"][rng.below(3)].to_string()),
            Ty::List(e) if matches!(resolve(e, types), Ok(Ty::U8)) => {
                Value::Bytes((0..rng.below(3) + 1).map(|i| i as u8).collect())
            }
            Ty::List(e) => Value::List((0..rng.below(3)).map(|_| value(e, types, rng)).collect()),
            Ty::Tuple(ts) => Value::List(ts.iter().map(|t| value(t, types, rng)).collect()),
            Ty::Option(t) => {
                if rng.chance(3) {
                    Value::Null
                } else {
                    value(t, types, rng)
                }
            }
            Ty::Result(ok, err) => {
                let (name, side) = if rng.chance(2) {
                    ("ok", ok)
                } else {
                    ("err", err)
                };
                match side {
                    None => Value::Text(name.into()),
                    Some(t) => Value::Map(BTreeMap::from([(name.into(), value(t, types, rng))])),
                }
            }
            Ty::Own(_) | Ty::Borrow(_) => Value::Text("session:1".into()),
            t => {
                let (lo, hi) = int_range(t).expect("an integer");
                let span = (hi as i128 - lo as i128 + 1) as u128;
                Value::Int((lo as i128 + (rng.next() as u128 % span) as i128) as i64)
            }
        },
    }
}

/// A case, as `"name"` or `{"name": payload}`.
fn case(v: &Value) -> Option<(&str, Option<&Value>)> {
    match v {
        Value::Text(n) => Some((n, None)),
        Value::Map(m) if m.len() == 1 => m.iter().next().map(|(n, p)| (n.as_str(), Some(p))),
        _ => None,
    }
}

/// The runtime library's decoder of arguments (noxerve-runtime,
/// `values.rs`, `to_val`), followed by its encoder of results
/// (`from_val`): the value `v` becomes as type `ty`, or `None` if refused.
pub(super) fn decode(v: &Value, ty: &Ty, types: &Types) -> Option<Value> {
    match resolve(ty, types) {
        Err(TypeKind::Record(fields)) => {
            let Value::Map(m) = v else { return None };
            if m.keys().any(|k| !fields.iter().any(|(n, _)| n == k)) {
                return None;
            }
            let mut out = BTreeMap::new();
            for (n, t) in fields {
                let field = match m.get(n) {
                    Some(v) => decode(v, t, types)?,
                    None if matches!(resolve(t, types), Ok(Ty::Option(_))) => Value::Null,
                    None => return None,
                };
                out.insert(n.clone(), field);
            }
            Some(Value::Map(out))
        }
        Err(TypeKind::Variant(cases)) => {
            let (name, payload) = case(v)?;
            let (_, t) = cases.iter().find(|(n, _)| n == name)?;
            match (t, payload) {
                (None, None | Some(Value::Null)) => Some(Value::Text(name.into())),
                (Some(t), Some(p)) => Some(Value::Map(BTreeMap::from([(
                    name.to_string(),
                    decode(p, t, types)?,
                )]))),
                _ => None,
            }
        }
        Err(TypeKind::Enum(names)) => match v {
            Value::Text(n) if names.contains(n) => Some(v.clone()),
            _ => None,
        },
        Err(TypeKind::Flags(names)) => match v {
            Value::List(items)
                if items
                    .iter()
                    .all(|i| matches!(i, Value::Text(n) if names.contains(n))) =>
            {
                Some(v.clone())
            }
            _ => None,
        },
        Err(TypeKind::Resource) => matches!(v, Value::Text(_)).then(|| v.clone()),
        Err(TypeKind::Alias(_)) => unreachable!("resolved"),
        Ok(t) => match (t, v) {
            (Ty::Bool, Value::Bool(_)) => Some(v.clone()),
            (Ty::F32 | Ty::F64, Value::Float(_) | Value::Int(_)) => Some(Value::Float(match v {
                Value::Float(f) => *f,
                Value::Int(i) => *i as f64,
                _ => unreachable!(),
            })),
            (Ty::Char, Value::Text(s)) if s.chars().count() == 1 => Some(v.clone()),
            (Ty::String, Value::Text(_)) => Some(v.clone()),
            (Ty::List(e), Value::Bytes(b)) if matches!(resolve(e, types), Ok(Ty::U8)) => {
                Some(if b.is_empty() {
                    Value::List(vec![])
                } else {
                    v.clone()
                })
            }
            (Ty::List(e), Value::List(items)) => {
                let items: Vec<Value> = items
                    .iter()
                    .map(|i| decode(i, e, types))
                    .collect::<Option<_>>()?;
                let bytes = !items.is_empty()
                    && matches!(resolve(e, types), Ok(Ty::U8))
                    && items.iter().all(|i| matches!(i, Value::Int(_)));
                Some(if bytes {
                    Value::Bytes(
                        items
                            .iter()
                            .map(|i| match i {
                                Value::Int(b) => *b as u8,
                                _ => 0,
                            })
                            .collect(),
                    )
                } else {
                    Value::List(items)
                })
            }
            (Ty::Tuple(ts), Value::List(items)) if ts.len() == items.len() => Some(Value::List(
                items
                    .iter()
                    .zip(ts)
                    .map(|(i, t)| decode(i, t, types))
                    .collect::<Option<_>>()?,
            )),
            (Ty::Option(_), Value::Null) => Some(Value::Null),
            (Ty::Option(t), v) => decode(v, t, types),
            (Ty::Result(ok, err), v) => {
                let (name, payload) = case(v)?;
                let side = match name {
                    "ok" => ok,
                    "err" => err,
                    _ => return None,
                };
                let payload = match (side, payload) {
                    (None, None | Some(Value::Null)) => Value::Null,
                    (Some(t), Some(p)) => decode(p, t, types)?,
                    _ => return None,
                };
                Some(Value::Map(BTreeMap::from([(name.to_string(), payload)])))
            }
            (Ty::Own(_) | Ty::Borrow(_), Value::Text(_)) => Some(v.clone()),
            (t, Value::Int(i)) => {
                let (lo, hi) = int_range(t)?;
                (lo..=hi).contains(i).then(|| v.clone())
            }
            _ => None,
        },
    }
}

/// A value with the map entries that hold nothing left out: a missing
/// `option` field and one that is `none` mean the same.
pub(super) fn meaning(v: Value) -> Value {
    match v {
        Value::Map(m) => Value::Map(
            m.into_iter()
                .filter(|(_, v)| *v != Value::Null)
                .map(|(k, v)| (k, meaning(v)))
                .collect(),
        ),
        Value::List(items) => Value::List(items.into_iter().map(meaning).collect()),
        v => v,
    }
}
