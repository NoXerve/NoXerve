//! The depth of the hot paths: the modules that a hosted service's call
//! crosses on its way to the frames it causes, and the tasks it waits for
//! on the way (docs/foundations.md, "Depth and span"; design principle 16).
//!
//! A component's imports are called on one worker of a group of three, in
//! steady state: its links are open, the register's key is fenced and the
//! hold's voters are chosen. The stacks are read from the line tables of
//! the dev profile.

use std::collections::BTreeMap;

use noxerve_pkg::StateKind;

use super::*;
use crate::depth::{self, Entry, Stack, Walk};
use crate::host::tests::{Component, Peer};

/// The most modules a hot path crosses: its SDK, the WIT boundary, the host,
/// and one module of the runtime library that does the work and sends the
/// frame.
const LIMIT: usize = 4;

/// The most tasks a hot path waits for before its frames leave.
const WAITS: usize = 1;

/// The file that lists the paths deeper than [`LIMIT`], each with its
/// depth. It is read when the test runs, so that the crate's tests build
/// outside the workspace too.
const DEEP: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../.github/deep-paths.txt");

/// What a component asks of the host on a hot path.
#[derive(Clone, Copy)]
enum Op {
    Call,
    CallKey,
    CallAny,
    RegisterRead,
    RegisterWrite,
    MapWrite,
    Hold,
}

/// The hot paths: each with its name, and the modules that the service
/// crosses before the host. A service calls the SDK's `Function`s and
/// `State`, which wrap the bindings, and a hold's binding itself; the WIT
/// boundary is one module. `call` is a call sent straight to each other
/// worker, as `peer.broadcast-within` sends it: since no call names one
/// worker, it is the path a call to a named worker took.
const PATHS: &[(&str, &[&str], Op)] = &[
    ("call", &["sdk", "wit"], Op::Call),
    ("call-key", &["sdk", "wit"], Op::CallKey),
    ("call-any", &["sdk", "wit"], Op::CallAny),
    ("register-read", &["sdk", "wit"], Op::RegisterRead),
    ("register-write", &["sdk", "wit"], Op::RegisterWrite),
    ("map-write", &["sdk", "wit"], Op::MapWrite),
    ("hold", &["wit"], Op::Hold),
];

/// Runs `op` as the component `c` on worker 1. Calls give their deadline,
/// as the SDK's do.
async fn run(c: &mut Component, op: Op) -> Result<(), String> {
    let ten_seconds = 10_000_000_000;
    if let Op::Call = op {
        let all = c.broadcast_within("w.where", vec![], ten_seconds).await;
        return match all.into_iter().find_map(|(_, got)| got.err()) {
            Some(e) => Err(e),
            None => Ok(()),
        };
    }
    let to = match op {
        Op::CallKey => Some(Peer::Key(b"k")),
        Op::CallAny => Some(Peer::Any),
        _ => None,
    };
    if let Some(to) = to {
        return c
            .call_within(to, "w.where", vec![], ten_seconds)
            .await
            .map(drop);
    }
    match op {
        Op::Call | Op::CallKey | Op::CallAny => unreachable!("sent above"),
        Op::RegisterRead => c.get("sum", b"n").await.map(drop),
        Op::RegisterWrite => c.put("sum", b"n", &Value::Int(2)).await,
        Op::MapWrite => c.put("notes", b"depth", &Value::Int(1)).await,
        Op::Hold => match c.try_acquire("lead").await? {
            true => Ok(()),
            false => Err("the hold was refused".into()),
        },
    }
}

/// The stacks of each hot path.
fn measured() -> Vec<Vec<Stack>> {
    let world = World::new(1);
    let group = Group::new(1, &world);
    world.run(async move {
        for machine in 1..=3 {
            group.start(machine).await;
        }
        group.whole().await;
        let me = group.worker(1).unwrap();
        let state = [("sum", StateKind::Register), ("notes", StateKind::Map)];
        let mut c = Component::on(me.mesh(), &state);
        // Steady state: links to every worker, a fenced key, chosen voters.
        for w in me.peers().into_iter().filter(|&w| w != me.id()) {
            me.call(w, "w.where", vec![], vec![]).await.unwrap();
        }
        c.put("sum", b"n", &Value::Int(1)).await.unwrap();
        let lead = me.hold("lead").unwrap();
        lead.acquire().await.unwrap();
        lead.release().await.unwrap();
        group.world.sleep(millis(500)).await;
        let mut all = Vec::new();
        for &(name, _, op) in PATHS {
            // The tasks it started run on after it returns.
            let world = group.world.clone();
            let operation = async {
                let done = run(&mut c, op).await;
                world.sleep(millis(100)).await;
                done
            };
            let (done, stacks) = depth::measure(operation).await;
            if let Err(e) = done {
                panic!("{name} failed: {e}");
            }
            all.push(stacks);
            if matches!(op, Op::Hold) {
                c.release().await.unwrap();
            }
        }
        all
    })
}

/// `stack`, outermost first, one function a line.
fn show(stack: &Stack) -> String {
    let line = |e: &Option<Entry>| match e {
        Some(e) => format!("    {}:{}  {}", depth::short(&e.file), e.line, e.name),
        None => "    == wait ==".into(),
    };
    stack.iter().rev().map(line).collect::<Vec<_>>().join("\n")
}

/// The depths that `.github/deep-paths.txt` lists.
fn listed() -> BTreeMap<String, usize> {
    let text = std::fs::read_to_string(DEEP)
        .unwrap_or_else(|e| panic!("{DEEP}: {e}; the test reads the workspace's list"));
    let lines = text.lines().map(str::trim);
    let lines = lines.filter(|l| !l.is_empty() && !l.starts_with('#'));
    lines
        .map(|l| {
            let (name, depth) = l.split_once(' ').expect("a path and its depth");
            (name.to_string(), depth.trim().parse().expect("a depth"))
        })
        .collect()
}

/// Every hot path crosses at most [`LIMIT`] modules, or as many as
/// `.github/deep-paths.txt` lists for it, and waits for at most [`WAITS`]
/// tasks; every file on it belongs to a module.
#[test]
// Backtraces on Windows name the files of each crate relative to the
// crate, so the stack cannot be placed in the workspace there. The test
// runs on Linux and macOS, with the other tests and in its own step on
// Linux.
#[cfg_attr(
    windows,
    ignore = "backtraces on Windows name files relative to their crate"
)]
fn hot_paths_are_shallow() {
    let mut deep = listed();
    let mut failures = Vec::new();
    let mut report = vec![
        format!("Depth of the hot paths, limit {LIMIT} (docs/foundations.md, \"Depth and span\")"),
        format!(
            "{:<15} {:>5}  {:<36} {:>9}  {:>5}",
            "path", "depth", "modules", "functions", "waits"
        ),
    ];
    let show_all = std::env::var_os("NOXERVE_DEPTH_STACKS").is_some();
    for (&(name, guest, _), stacks) in PATHS.iter().zip(measured()) {
        let before = failures.len();
        if !stacks
            .iter()
            .flatten()
            .flatten()
            .any(|e| depth::role(&e.file) == Some(depth::Role::End))
        {
            failures.push(format!(
                "{name}: no frame left its own stack or a task it started, with line tables: \
                 its work is handed on where the check cannot follow it, or the build has no \
                 line tables (run it in the dev profile)"
            ));
            continue;
        }
        let mut deepest: Option<(Walk, &Stack)> = None;
        let mut waits = 0;
        for stack in &stacks {
            match depth::path(stack, depth::role) {
                Ok(walk) => {
                    waits = waits.max(walk.waits);
                    if deepest
                        .as_ref()
                        .is_none_or(|(d, _)| walk.modules.len() > d.modules.len())
                    {
                        deepest = Some((walk, stack));
                    }
                }
                Err(unknown) => {
                    for e in unknown {
                        failures.push(if e.line == 0 {
                            format!(
                                "{name}: cannot read the place of `{}` on the path: {}",
                                e.name, e.file
                            )
                        } else {
                            format!(
                                "{name}: {}:{} is on the path and in no module: add it to \
                                 MODULES in crates/noxerve-runtime/src/depth.rs",
                                depth::short(&e.file),
                                e.line
                            )
                        });
                    }
                    failures.push(show(stack));
                }
            }
        }
        let Some((walk, stack)) = deepest else {
            continue;
        };
        let modules: Vec<&str> = guest
            .iter()
            .copied()
            .chain(walk.modules.iter().copied())
            .collect();
        let depth = modules.len();
        let shown = modules.join(" > ");
        let mut note = String::new();
        match deep.remove(name) {
            Some(d) => {
                note = format!("listed at {d}");
                if depth <= LIMIT {
                    failures.push(format!(
                        "{name}: depth {depth} is within the limit: remove its line from \
                         .github/deep-paths.txt"
                    ));
                } else if depth > d {
                    failures.push(format!(
                        "{name}: depth {depth} is deeper than the {d} that \
                         .github/deep-paths.txt lists: {shown}"
                    ));
                } else if depth < d {
                    failures.push(format!(
                        "{name}: depth {depth} is less than the {d} listed: lower its line in \
                         .github/deep-paths.txt"
                    ));
                }
            }
            None if depth > LIMIT => failures.push(format!(
                "{name}: depth {depth} is over the limit of {LIMIT}: {shown}. Merge the module \
                 into the one it calls, or into its caller (design principle 16)"
            )),
            None => {}
        }
        if waits > WAITS {
            failures.push(format!(
                "{name}: waits for {waits} tasks before its frames leave, more than {WAITS}"
            ));
        }
        report.push(format!(
            "{name:<15} {depth:>5}  {shown:<36} {:>9}  {waits:>5}   {note}",
            walk.functions
        ));
        if show_all || failures.len() > before {
            report.push(show(stack));
        }
    }
    for name in deep.keys() {
        failures.push(format!(
            "{name}: no such hot path: remove its line from .github/deep-paths.txt"
        ));
    }
    println!("{}", report.join("\n"));
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}
