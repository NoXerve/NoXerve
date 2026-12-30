//! Law checks at pack time. `cargo noxerve pack` runs the packed component
//! against the laws its package declares, and refuses to pack when it
//! breaks one, or when a law cannot be checked and `[unchecked]` gives no
//! reason for it (docs/sdk-next.md, "Law checks at pack time").
//!
//! The component runs as a group of one worker with NoXerve linked in, in
//! wasmtime, as a node runs it. Its declared state is that worker's, its
//! calls go through that worker's call path, and calls to other workers or
//! other services find none. The worker listens on a loopback address
//! only, admits no peer, and the component has no sockets. This module
//! only draws inputs, calls the component, reads its state and compares
//! what comes back, and every decision about a call is NoXerve's.
//!
//! - [`draw`] makes the inputs, from a seed;
//! - [`functions`] checks `read-only` and `idempotent` functions;
//! - [`combiners`] checks the laws of `[combiners]`;
//! - [`state`] reads what a service shows of its state;
//! - [`same`] says when two outcomes are the same, and shows one.

mod combiners;
mod draw;
mod functions;
mod same;
mod state;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use noxerve_pkg::describe::Ty;
use noxerve_pkg::{Law, Manifest, unchecked_combiner};
use noxerve_runtime::host::{Host, NodeMemory};
use noxerve_runtime::kernel::{Kernel, Services};
use noxerve_runtime::{CALL_DEADLINE, Decision, Value, Wasm, Worker};

use crate::Error;
use same::{Answer, Outcome};

/// One exported function, as the checks call it.
pub(crate) struct Function {
    /// Its key in `[laws]`, `interface#function`.
    pub(crate) key: String,
    /// The name a call gives it, `interface.function` with the
    /// interface's short name.
    pub(crate) call: String,
    /// Its parameters' types.
    pub(crate) params: Vec<Ty>,
    /// Its result's type.
    pub(crate) result: Option<Ty>,
    /// Its law.
    pub(crate) law: Law,
}

/// Why one check did not end well.
pub(crate) enum Check {
    /// The component breaks the law. The refusal shows the inputs.
    Broken(String),
    /// The check cannot tell whether the law holds, and why. Its function
    /// or combiner leaves the walk, and the others go on.
    Unknown(String),
    /// A call of the function or combiner `.0` ended in a way another try
    /// might not, a deadline passed or the worker unavailable, and why.
    /// The worker may still be busy with it, so the walk stops there.
    Stuck(String, String),
}

/// What the checks did.
#[derive(Default)]
pub(crate) struct Report {
    /// The seed every input was drawn from.
    pub(crate) seed: [u8; 32],
    /// The calls made.
    pub(crate) calls: u64,
    /// Each function or combiner checked, with what was checked.
    pub(crate) checked: Vec<(String, String)>,
    /// Each combiner that declares no laws, so that nothing is checked.
    pub(crate) no_laws: Vec<String>,
    /// Each function or combiner the checks could not check, with why.
    /// Packing refuses unless this is empty.
    pub(crate) not_checked: Vec<(String, String)>,
    /// Each one `[unchecked]` leaves out, with its reason.
    pub(crate) unchecked: Vec<(String, String)>,
}

impl Report {
    /// The seed, as a refusal and the report show it.
    pub(crate) fn seed_hex(&self) -> String {
        noxerve_pkg::signing::hex(&self.seed)
    }

    /// Whether `what` has been reported on.
    fn reported(&self, what: &str) -> bool {
        self.checked
            .iter()
            .chain(&self.not_checked)
            .any(|(w, _)| w == what)
    }
}

/// The worker that runs the component for the checks.
pub(crate) struct Scratch {
    worker: Worker,
    observer: state::Observer,
    /// The keys a register is read at.
    pub(crate) keys: BTreeSet<Vec<u8>>,
    calls: u64,
}

impl Scratch {
    /// Starts the component on a worker of its own. Its `lifecycle.start`
    /// has the deadline of a call to end in.
    async fn start(
        wasm: &[u8],
        manifest: &Manifest,
        digest: &str,
        root: &Path,
    ) -> Result<Self, Error> {
        let failed = |e: &dyn std::fmt::Display| -> Error {
            format!("the law checks could not start the component on a worker of their own: {e}")
                .into()
        };
        std::fs::create_dir_all(root)?;
        // A node of its own, with room for this one worker.
        let memory = NodeMemory::open(
            root.join("node-memory"),
            NodeMemory::lease_mb(manifest.limits.memory_mb),
        )
        .map_err(|e| failed(&e))?;
        let host = Host::new(None)
            .and_then(|h| h.node_memory(memory, "law-checks", 1))
            .map_err(|e| failed(&e))?;
        let host = Arc::new(host);
        let mut hosted =
            Wasm::new(host, wasm, manifest.clone(), digest, root).map_err(|e| failed(&e))?;
        if manifest.service.mode == noxerve_pkg::Mode::Kernel {
            // A deployment of no other service.
            hosted = hosted.kernel(Kernel::new(Services::new(Vec::new())));
        }
        let mut builder = Worker::builder(manifest.service.id.clone())
            .admit(|_| Decision::Deny("a worker of the law checks admits no peer".into()))
            .wasm(hosted);
        if manifest.workers.placement == noxerve_pkg::Placement::PerNode {
            builder = builder.node("scratch");
        }
        let started = tokio::time::timeout(CALL_DEADLINE, async {
            let worker = builder.start().await?;
            worker.view_complete().await;
            Ok::<_, noxerve_runtime::WorkerError>(worker)
        })
        .await;
        let worker = match started {
            Ok(Ok(worker)) => worker,
            Ok(Err(e)) => return Err(failed(&e)),
            Err(_) => {
                return Err(failed(&format!(
                    "its `lifecycle.start` did not end within the deadline of a call, \
                     {CALL_DEADLINE:?}"
                )));
            }
        };
        let observer = state::Observer::new(manifest, root).map_err(|e| failed(&e))?;
        Ok(Scratch {
            worker,
            observer,
            keys: BTreeSet::new(),
            calls: 0,
        })
    }

    /// Calls `f` with `args`. A failure that another try might not give,
    /// as NoXerve's own [`noxerve_runtime::Failure::is_retryable`] tells,
    /// is [`Check::Stuck`]; any other is an outcome, compared as one.
    pub(crate) async fn call(&mut self, f: &Function, args: &[Value]) -> Result<Outcome, Check> {
        self.calls += 1;
        let id = self.worker.id();
        match self
            .worker
            .call(id, &f.call, args.to_vec(), Vec::new())
            .await
        {
            Ok(reply) => Ok(Outcome::Value(Answer {
                value: reply.value,
                callables: reply.callables.iter().map(|c| c.name()).collect(),
            })),
            Err(e) if e.is_retryable() => Err(Check::Stuck(
                f.key.clone(),
                format!(
                    "the worker of the checks could not run it ({}): {}",
                    e.kind, e.message
                ),
            )),
            Err(e) => Ok(Outcome::Failed(e.kind, e.message)),
        }
    }

    /// What the service shows of its state now.
    pub(crate) async fn state(&self) -> Result<state::State, Check> {
        self.observer.observe(&self.worker, &self.keys).await
    }
}

/// Checks the component of `package` against the laws its manifest
/// declares. A refusal names the law, the function and the inputs, or
/// each function and combiner that could not be checked.
pub(crate) fn check(package: &Path) -> Result<Report, Error> {
    let scratch = tempfile::tempdir()?;
    let files = scratch.path().join("files");
    let info = noxerve_pkg::unpack(package, &files)?;
    let manifest = info.manifest;
    let wasm = std::fs::read(files.join(&manifest.service.component))?;
    let mut report = Report {
        seed: *blake3::hash(&wasm).as_bytes(),
        ..Report::default()
    };

    let mut all = BTreeMap::new();
    for interface in &info.description.interfaces {
        for f in &interface.functions {
            let (Some(params), Some(law)) = (&f.params, f.law) else {
                continue;
            };
            let key = format!("{}#{}", interface.name, f.name);
            all.insert(
                key.clone(),
                Function {
                    key,
                    call: format!("{}.{}", interface.short_name(), f.name),
                    params: params.iter().map(|p| p.ty.clone()).collect(),
                    result: f.result.clone(),
                    law,
                },
            );
        }
    }
    let types = &info.description.types;
    let any = draw::Values {
        types,
        floats: draw::Floats::Any,
    };
    // A combiner's shape is checked first, so that `[unchecked]` leaves
    // out only what cannot be checked, never what is wrong.
    let mut declared = Vec::new();
    for (name, c) in &manifest.combiners {
        let f = combiners::shape(name, c, &all, types)?;
        if let Some(reason) = manifest.unchecked.get(&unchecked_combiner(name)) {
            report
                .unchecked
                .push((unchecked_combiner(name), reason.clone()));
        } else if c.laws.is_empty() {
            report.no_laws.push(unchecked_combiner(name));
        } else {
            declared.push((name, c, f));
        }
    }
    let mut walked = Vec::new();
    for f in all.values().filter(|f| f.law != Law::Once) {
        if let Some(reason) = manifest.unchecked.get(&f.key) {
            report.unchecked.push((f.key.clone(), reason.clone()));
        } else if f.call.contains('[') {
            report.not_checked.push((
                f.key.clone(),
                "it is a resource's function, and the checks make no resource, since a \
                 resource is made by its constructor, which is `once`"
                    .into(),
            ));
        } else if !f.params.iter().all(|t| any.can_draw(t)) {
            report.not_checked.push((
                f.key.clone(),
                "it takes a handle, a callable or a stream, none of which exists before a call"
                    .into(),
            ));
        } else {
            walked.push(f);
        }
    }

    if !walked.is_empty() || !declared.is_empty() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()?;
        let refusal = runtime.block_on(async {
            let root = scratch.path().join("worker");
            let mut s = Scratch::start(&wasm, &manifest, &info.digest, &root).await?;
            let mut ended = functions::check(&mut s, &walked, &any, &mut report).await;
            for (name, c, f) in declared.iter().copied() {
                if ended.is_some() {
                    break;
                }
                ended = combiners::check(&mut s, name, c, f, types, &mut report).await;
            }
            report.calls = s.calls;
            // A call that never ends keeps its worker from stopping, so a
            // worker with one is left to end with the process.
            let stuck = matches!(ended, Some(Check::Stuck(..)));
            if !stuck {
                s.worker.shutdown().await;
            }
            Ok::<_, Error>((ended, stuck))
        });
        let refusal = match refusal {
            Ok((ended, false)) => ended,
            // A start that did not end is left the same way.
            other => {
                runtime.shutdown_background();
                other?.0
            }
        };
        match refusal {
            None => {}
            Some(Check::Broken(text)) => {
                return Err(format!(
                    "the component breaks a law it declares (law checks, seed {}):\n  {text}\n\
                     If the law holds and the check cannot show it, [unchecked] takes the \
                     function, or `combiners.<name>`, with the written reason.",
                    report.seed_hex()
                )
                .into());
            }
            Some(Check::Stuck(what, why)) => {
                report.not_checked.push((what.clone(), why));
                let rest = walked
                    .iter()
                    .map(|f| f.key.clone())
                    .chain(declared.iter().map(|(name, ..)| unchecked_combiner(name)));
                let rest: Vec<String> = rest.filter(|w| !report.reported(w)).collect();
                for w in rest {
                    report.not_checked.push((
                        w,
                        format!("the checks stopped at `{what}` before they were done with it"),
                    ));
                }
            }
            // Each check takes an unknown verdict as its function's or
            // combiner's own, and ends no walk with one.
            Some(Check::Unknown(why)) => report.not_checked.push(("the checks".into(), why)),
        }
    }
    if report.not_checked.is_empty() {
        return Ok(report);
    }
    let mut text = format!(
        "the law checks could not check every law the component declares (seed {}):",
        report.seed_hex()
    );
    for (what, why) in &report.not_checked {
        text.push_str(&format!("\n  {what}: {why}"));
    }
    text.push_str(
        "\n[unchecked] is the one way to leave a law out: it takes the function, or \
         `combiners.<name>`, with the written reason why its law holds.",
    );
    Err(text.into())
}
