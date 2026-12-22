//! How a stack is read as a path, on fixed stacks: those of a call and of a
//! `register` read as the hosted worker makes them, with a layer or a
//! function more.

use super::*;

/// An entry of `file`, under the runtime library's own files.
fn at(file: &str, line: u32, name: &str) -> Option<Entry> {
    Some(Entry {
        file: format!("{SRC}{file}"),
        line,
        name: name.into(),
    })
}

/// The stack of a `peer.call`, innermost first.
fn call() -> Stack {
    vec![
        at("wire.rs", 1567, "encode"),
        at("mesh/post.rs", 437, "post_then"),
        at("mesh/post.rs", 431, "post"),
        at("mesh.rs", 2042, "post_presenting"),
        at("mesh.rs", 2007, "{async_fn#0}"),
        at("mesh.rs", 2099, "{async_fn#0}"),
        at("mesh/relay.rs", 556, "{async_fn#0}"),
        at("mesh/routing.rs", 334, "{async_fn#0}"),
        at("mesh.rs", 1717, "{async_fn#0}"),
        at("host/guest.rs", 258, "{async_fn#0}"),
        at("host/tests.rs", 60, "{async_fn#0}"),
    ]
}

/// The stack of a `register` read: its frame leaves from a task.
fn register_read() -> Stack {
    vec![
        at("wire.rs", 1567, "encode"),
        at("mesh/post.rs", 437, "post_then"),
        at("mesh/post.rs", 431, "post"),
        at("mesh/post.rs", 397, "post"),
        at("mesh/post.rs", 379, "{async_fn#0}"),
        at("mesh/post.rs", 309, "{async_block#0}"),
        None,
        at("driver.rs", 352, "spawn"),
        at("mesh/post.rs", 308, "send_frame"),
        at("mesh/post.rs", 302, "send_state"),
        at("replicas.rs", 1025, "{closure#0}"),
        at("replicas.rs", 1039, "{async_fn#0}"),
        at("replicas.rs", 954, "{async_fn#0}"),
        at("replicas.rs", 731, "{async_fn#0}"),
        at("host/guest.rs", 350, "{async_fn#0}"),
    ]
}

fn walk(stack: &Stack) -> Walk {
    path(stack, role).expect("every file has a role")
}

#[test]
fn a_call_crosses_the_host_and_the_mesh() {
    let w = walk(&call());
    assert_eq!(w.layers, ["host", "mesh"]);
    assert_eq!((w.functions, w.waits), (9, 0));
}

#[test]
fn a_task_that_a_path_starts_is_a_wait_in_the_same_layer() {
    let w = walk(&register_read());
    assert_eq!(w.layers, ["host", "replicas", "mesh"]);
    // The closure of `run_on` and the block of `send_frame` are theirs.
    assert_eq!((w.functions, w.waits), (10, 1));
}

/// A module that only passes the call on: a file in no layer fails, and as
/// a layer of its own it is one more.
#[test]
fn a_layer_that_passes_a_call_on_is_counted() {
    let mut planted = call();
    planted.insert(9, at("calls.rs", 12, "{async_fn#0}"));
    let unknown = path(&planted, role).unwrap_err();
    assert_eq!(unknown, [at("calls.rs", 12, "{async_fn#0}").unwrap()]);

    let declared = |file: &str| match short(file) {
        "calls.rs" => Some(Role::Layer("calls")),
        _ => role(file),
    };
    let w = path(&planted, declared).unwrap();
    assert_eq!(w.layers, ["host", "calls", "mesh"]);
}

/// A function that passes the call on inside a layer adds no layer.
#[test]
fn a_function_that_passes_a_call_on_inside_its_layer_is_not() {
    let mut planted = call();
    planted.insert(8, at("mesh.rs", 1700, "{async_fn#0}"));
    let w = walk(&planted);
    assert_eq!(w.layers, ["host", "mesh"]);
    assert_eq!(w.functions, 10);
}

/// A path that goes back to a layer it came from counts it again.
#[test]
fn a_layer_entered_again_counts_again() {
    let mut back = call();
    back.insert(6, at("host/guest.rs", 100, "answer"));
    assert_eq!(walk(&back).layers, ["host", "mesh", "host", "mesh"]);
}

/// The stack of a frame encoded under [`measure`] is kept, with its file
/// and line, and so is that of a task the operation starts.
#[test]
// Backtraces on Windows name the files of each crate relative to the
// crate, so the stack cannot be placed in the workspace there; CI reads it
// on Linux.
#[cfg_attr(
    windows,
    ignore = "backtraces on Windows name files relative to their crate"
)]
fn an_operation_keeps_the_stacks_of_its_frames() {
    let frame = crate::wire::Frame::Release(crate::wire::Release {
        export: 1,
        count: 1,
    });
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let ((), stacks) = runtime.block_on(measure(async move {
        crate::wire::encode(&frame).unwrap();
        let later = frame.clone();
        traced(async move {
            crate::wire::encode(&later).unwrap();
        })
        .await;
    }));
    assert_eq!(stacks.len(), 2, "{stacks:#?}");
    let first = stacks[0][0].as_ref().unwrap();
    assert_eq!(first.file, format!("{SRC}wire.rs"));
    assert!(
        stacks[0]
            .iter()
            .flatten()
            .any(|e| e.file == format!("{SRC}depth/tests.rs"))
    );
    assert!(stacks[1].contains(&None), "{:#?}", stacks[1]);
}
