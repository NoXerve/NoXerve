//! NoxDataType values as the `values` interface writes them: a flat list
//! of elements in preorder, with no CBOR. A `list(n)` element is followed
//! by its n items, and a `map(n)` element by n pairs of a `text` key and a
//! value.

use std::collections::BTreeMap;

use noxerve_datatype::{CallableIndex, Value};

use super::bindings::noxerve::platform::values::Element;

/// How deep a value may be: as deep as the CBOR decoder of the wire
/// reads, so that every value a component gives can also be sent.
pub(crate) const MAX_DEPTH: usize = 256;

/// The elements of `value`, in preorder.
pub(crate) fn flatten(value: &Value) -> Vec<Element> {
    let mut out = Vec::new();
    push(value, &mut out);
    out
}

fn push(value: &Value, out: &mut Vec<Element>) {
    match value {
        Value::Null => out.push(Element::Null),
        Value::Bool(b) => out.push(Element::Boolean(*b)),
        Value::Int(i) => out.push(Element::Int(*i)),
        Value::Float(f) => out.push(Element::Float(*f)),
        Value::Text(t) => out.push(Element::Text(t.clone())),
        Value::Bytes(b) => out.push(Element::Bytes(b.clone())),
        Value::List(items) => {
            out.push(Element::List(len(items.len())));
            for item in items {
                push(item, out);
            }
        }
        Value::Map(entries) => {
            out.push(Element::Map(len(entries.len())));
            for (key, item) in entries {
                out.push(Element::Text(key.clone()));
                push(item, out);
            }
        }
        Value::Callable(i) => out.push(Element::Callable(i.0)),
    }
}

/// A count as an element carries it. No value the host holds has more items
/// than a frame has bytes.
fn len(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// A list or map whose items are still being read.
enum Open {
    List {
        items: Vec<Value>,
        left: u32,
    },
    Map {
        entries: BTreeMap<String, Value>,
        left: u32,
        key: Option<String>,
    },
}

/// The value that `elements` write, whose `callable` elements index a
/// table of `callables` entries. Refuses elements that end inside a list
/// or map, or go on after the value, a map key that is not text or comes twice, an
/// index past the table, and a value deeper than [`MAX_DEPTH`].
pub(crate) fn unflatten(elements: Vec<Element>, callables: usize) -> Result<Value, String> {
    let total = elements.len();
    let mut open: Vec<Open> = Vec::new();
    let mut done: Option<Value> = None;
    for (at, element) in elements.into_iter().enumerate() {
        if done.is_some() {
            return Err(format!("{} element(s) after the value ends", total - at));
        }
        // A map's key comes first, and is text.
        if let Some(Open::Map {
            key: key @ None, ..
        }) = open.last_mut()
        {
            let Element::Text(text) = element else {
                return Err(format!("element {at}: a map key is text"));
            };
            *key = Some(text);
            continue;
        }
        // At most as many items as elements are left, for the capacity.
        let rest = total - at - 1;
        let mut value = match element {
            Element::Null => Value::Null,
            Element::Boolean(b) => Value::Bool(b),
            Element::Int(i) => Value::Int(i),
            Element::Float(f) => Value::Float(f),
            Element::Text(t) => Value::Text(t),
            Element::Bytes(b) => Value::Bytes(b),
            Element::Callable(i) if (i as usize) < callables => Value::Callable(CallableIndex(i)),
            Element::Callable(i) => {
                return Err(format!(
                    "element {at}: callable {i}, of a value with {callables}"
                ));
            }
            Element::List(_) | Element::Map(_) if open.len() >= MAX_DEPTH => {
                return Err(format!(
                    "element {at}: the value is deeper than {MAX_DEPTH} levels"
                ));
            }
            Element::List(0) => Value::List(Vec::new()),
            Element::Map(0) => Value::Map(BTreeMap::new()),
            Element::List(n) => {
                open.push(Open::List {
                    items: Vec::with_capacity((n as usize).min(rest)),
                    left: n,
                });
                continue;
            }
            Element::Map(n) => {
                open.push(Open::Map {
                    entries: BTreeMap::new(),
                    left: n,
                    key: None,
                });
                continue;
            }
        };
        // The value goes into what is open, and closes each it fills.
        loop {
            let Some(top) = open.last_mut() else {
                done = Some(value);
                break;
            };
            let left = match top {
                Open::List { items, left } => {
                    items.push(value);
                    *left -= 1;
                    *left
                }
                Open::Map { entries, left, key } => {
                    let key = key.take().expect("a map's key comes first");
                    if entries.contains_key(&key) {
                        return Err(format!("element {at}: the map names `{key}` twice"));
                    }
                    entries.insert(key, value);
                    *left -= 1;
                    *left
                }
            };
            if left > 0 {
                break;
            }
            value = match open.pop().expect("open") {
                Open::List { items, .. } => Value::List(items),
                Open::Map { entries, .. } => Value::Map(entries),
            };
        }
    }
    match done {
        Some(value) => Ok(value),
        None if open.is_empty() => Err("no elements".into()),
        None => Err("the elements end inside a list or map".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deep(levels: usize) -> Vec<Element> {
        let mut elements = vec![Element::List(1); levels];
        elements.push(Element::Null);
        elements
    }

    #[test]
    fn a_value_goes_through_elements_and_back_unchanged() {
        let value = Value::Map(BTreeMap::from([
            ("empty".into(), Value::List(Vec::new())),
            ("none".into(), Value::Map(BTreeMap::new())),
            (
                "items".into(),
                Value::List(vec![
                    Value::Int(-3),
                    Value::Float(0.5),
                    Value::Bool(true),
                    Value::Null,
                    Value::Bytes(vec![0, 255]),
                    Value::Callable(CallableIndex(1)),
                    Value::List(vec![Value::Text("in".into())]),
                ]),
            ),
            ("last".into(), Value::Text("π".into())),
        ]));
        let elements = flatten(&value);
        assert_eq!(unflatten(elements, 2), Ok(value));
    }

    #[test]
    fn elements_that_do_not_make_one_value_are_refused() {
        let refused = |elements: Vec<Element>| unflatten(elements, 1).unwrap_err();
        assert_eq!(refused(Vec::new()), "no elements");
        assert!(refused(vec![Element::List(2), Element::Null]).contains("end inside"));
        assert!(refused(vec![Element::Null, Element::Null]).contains("after the value"));
        assert!(
            refused(vec![Element::Map(1), Element::Int(1), Element::Null]).contains("key is text")
        );
        let twice = vec![
            Element::Map(2),
            Element::Text("a".into()),
            Element::Null,
            Element::Text("a".into()),
            Element::Null,
        ];
        assert!(refused(twice).contains("twice"));
        assert!(refused(vec![Element::Callable(1)]).contains("callable 1"));
    }

    #[test]
    fn a_value_is_at_most_as_deep_as_the_wire_reads() {
        assert!(unflatten(deep(MAX_DEPTH), 0).is_ok());
        assert!(
            unflatten(deep(MAX_DEPTH + 1), 0)
                .unwrap_err()
                .contains("deeper")
        );
    }

    #[test]
    fn a_count_larger_than_the_elements_left_takes_no_memory_for_itself() {
        let refused = unflatten(vec![Element::List(u32::MAX), Element::Null], 0).unwrap_err();
        assert!(refused.contains("end inside"));
    }
}
