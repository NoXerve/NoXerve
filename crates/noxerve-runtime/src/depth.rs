//! The depth of the hot paths (docs/foundations.md, "Depth and span"):
//! the stacks from which an operation's frames are encoded, and the layers
//! of the runtime library that each one crosses. Only tests build it.
//!
//! [`measure`] runs an operation and keeps the stack of every frame that it
//! encodes, from its own code or from a task that it starts: such a task
//! continues the stack of the code that started it, and the path waits
//! there. [`path`] reads one stack as layers, through a map from files to
//! layers.

use std::cell::RefCell;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

#[cfg(test)]
mod tests;

/// One function on a stack: its file, relative to the workspace, its line,
/// and its name as the line tables give it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Entry {
    pub(crate) file: String,
    pub(crate) line: u32,
    pub(crate) name: String,
}

/// A stack from the encoding of a frame up to the operation, innermost
/// first. `None` marks a wait: the entries after it are those of the code
/// that started the task whose entries come before it.
pub(crate) type Stack = Vec<Option<Entry>>;

/// What one operation, and the tasks that it starts, keep.
struct Mark {
    /// The stack of the code that started this task, beginning with its wait.
    parent: Arc<Stack>,
    stacks: Arc<Mutex<Vec<Stack>>>,
}

impl Mark {
    fn child(&self, parent: Stack) -> Mark {
        Mark {
            parent: Arc::new(parent),
            stacks: self.stacks.clone(),
        }
    }
}

thread_local! {
    static MARK: RefCell<Option<Mark>> = const { RefCell::new(None) };
}

/// The file of this file, relative to the workspace.
const HERE: &str = "crates/noxerve-runtime/src/depth.rs";

/// The workspace's own functions on the stack of the caller, innermost
/// first, between this file's entries.
fn here() -> Vec<Entry> {
    let crate_dir = env!("CARGO_MANIFEST_DIR").replace('\\', "/");
    let root = crate_dir.trim_end_matches("crates/noxerve-runtime");
    let trace = format!("{:#}", std::backtrace::Backtrace::force_capture());
    let mut all = Vec::new();
    let mut name = String::new();
    for line in trace.lines() {
        let line = line.trim_start();
        let Some(at) = line.strip_prefix("at ") else {
            name = match line.split_once(": ") {
                Some((n, rest)) if n.chars().all(|c| c.is_ascii_digit()) => rest,
                _ => line,
            }
            .to_string();
            continue;
        };
        let at = at.replace('\\', "/");
        let Some(file) = at.strip_prefix(root) else {
            continue;
        };
        let mut parts = file.rsplitn(3, ':');
        let (_, line, file) = (parts.next(), parts.next(), parts.next());
        if let (Some(file), Some(Ok(line))) = (file, line.map(str::parse)) {
            all.push(Entry {
                file: file.to_string(),
                line,
                name: std::mem::take(&mut name),
            });
        }
    }
    // This file's own entries are the capture, innermost, and the poll of
    // the operation or task, outermost.
    all.into_iter()
        .skip_while(|e| e.file == HERE)
        .take_while(|e| e.file != HERE)
        .collect()
}

/// Called where a frame is encoded: keeps the stack, if an operation is
/// measured.
pub(crate) fn encoded() {
    MARK.with(|m| {
        if let Some(mark) = &*m.borrow() {
            let mut stack: Stack = here().into_iter().map(Some).collect();
            stack.extend(mark.parent.iter().cloned());
            mark.stacks.lock().expect("stacks lock").push(stack);
        }
    });
}

/// A task that the driver starts: it continues the stack of the code that
/// starts it, if an operation is measured.
pub(crate) fn traced<F: Future<Output = ()> + Send + 'static>(task: F) -> Traced<F> {
    let mark = MARK.with(|m| {
        m.borrow().as_ref().map(|mark| {
            let mut parent: Stack = vec![None];
            parent.extend(here().into_iter().map(Some));
            parent.extend(mark.parent.iter().cloned());
            mark.child(parent)
        })
    });
    Traced {
        mark: mark.map(Arc::new),
        task: Box::pin(task),
    }
}

/// A future polled under a mark.
pub(crate) struct Traced<F> {
    mark: Option<Arc<Mark>>,
    task: Pin<Box<F>>,
}

impl<F: Future> Future for Traced<F> {
    type Output = F::Output;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<F::Output> {
        let mark = self.mark.as_ref().map(|m| Mark {
            parent: m.parent.clone(),
            stacks: m.stacks.clone(),
        });
        let before = MARK.with(|m| std::mem::replace(&mut *m.borrow_mut(), mark));
        let polled = self.task.as_mut().poll(cx);
        MARK.with(|m| *m.borrow_mut() = before);
        polled
    }
}

/// Runs `operation`, and gives the stacks of the frames that it encoded.
pub(crate) async fn measure<F: Future>(operation: F) -> (F::Output, Vec<Stack>) {
    let stacks = Arc::new(Mutex::new(Vec::new()));
    let mark = Mark {
        parent: Arc::new(Vec::new()),
        stacks: stacks.clone(),
    };
    let out = Traced {
        mark: Some(Arc::new(mark)),
        task: Box::pin(operation),
    }
    .await;
    let stacks = std::mem::take(&mut *stacks.lock().expect("stacks lock"));
    (out, stacks)
}

/// What a file is on a path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Role {
    /// A layer of the runtime library, by its name.
    Layer(&'static str),
    /// Where the path ends: the frame's encoding.
    End,
    /// Code that runs paths but is none of them, such as the driver.
    Aside,
}

/// One stack, read as a path from the operation down to its frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Walk {
    /// The layers crossed, outermost first; a layer entered again counts
    /// again.
    pub(crate) layers: Vec<&'static str>,
    /// The functions of the layers, innermost first.
    pub(crate) functions: usize,
    /// The tasks started on the way.
    pub(crate) waits: usize,
}

/// Whether `file` is code of a test: the caller of a path, standing in for
/// a service.
fn is_test(file: &str) -> bool {
    file.contains("/tests/") || file.ends_with("/tests.rs")
}

/// Whether `name` is a closure's or an `async` block's, by its last segment
/// before any generic arguments.
fn is_block(name: &str) -> bool {
    let head = name.split('<').next().unwrap_or(name);
    let last = head.rsplit("::").next().unwrap_or(head);
    last.starts_with('{') && (last.contains("closure") || last.contains("async_block"))
}

/// Reads `stack` as a path, with `role` for each file. Fails with the
/// entries whose file has no role.
pub(crate) fn path(stack: &Stack, role: impl Fn(&str) -> Option<Role>) -> Result<Walk, Vec<Entry>> {
    let mut inner: Vec<&'static str> = Vec::new();
    let mut functions = 0;
    let mut waits = 0;
    let mut unknown = Vec::new();
    let mut ended = false;
    let mut last: Option<&Entry> = None;
    for item in stack {
        let Some(entry) = item else {
            waits += 1;
            continue;
        };
        if is_test(&entry.file) {
            continue;
        }
        match role(&entry.file) {
            None => unknown.push(entry.clone()),
            Some(Role::End) => ended = true,
            Some(Role::Aside) => {}
            Some(Role::Layer(_)) if !ended => {}
            Some(Role::Layer(layer)) => {
                // A closure or block belongs to the function around it,
                // which follows it in the same file.
                if !last.is_some_and(|l| l.file == entry.file && is_block(&l.name)) {
                    functions += 1;
                }
                if inner.last() != Some(&layer) {
                    inner.push(layer);
                }
                last = Some(entry);
            }
        }
    }
    if !unknown.is_empty() {
        return Err(unknown);
    }
    inner.reverse();
    Ok(Walk {
        layers: inner,
        functions,
        waits,
    })
}

/// The layers of the runtime library on the hot paths, by file. A file on a
/// path that is not here fails the check, so that a module that passes a
/// call on is a layer as soon as a path crosses it.
const LAYERS: &[(&str, &[&str])] = &[
    ("host", &["host/guest.rs", "host/holds.rs"]),
    ("replicas", &["replicas.rs"]),
    ("hold", &["hold.rs", "hold/send.rs"]),
    (
        "mesh",
        &[
            "mesh.rs",
            "mesh/post.rs",
            "mesh/relay.rs",
            "mesh/routing.rs",
        ],
    ),
];

/// The runtime library's own files, relative to the workspace.
const SRC: &str = "crates/noxerve-runtime/src/";

/// What `file` is on a hot path, if anything.
pub(crate) fn role(file: &str) -> Option<Role> {
    let local = file.strip_prefix(SRC)?;
    match local {
        "wire.rs" => Some(Role::End),
        // The executor, the clock and the world: they run every path.
        "driver.rs" | "sim.rs" => Some(Role::Aside),
        _ => LAYERS
            .iter()
            .find(|(_, files)| files.contains(&local))
            .map(|&(layer, _)| Role::Layer(layer)),
    }
}

/// `file` without the runtime library's own prefix, for reports.
pub(crate) fn short(file: &str) -> &str {
    file.strip_prefix(SRC).unwrap_or(file)
}
