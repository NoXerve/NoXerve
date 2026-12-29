//! Law checks at pack time: `cargo noxerve pack` runs the packed component
//! against the laws its package declares, and refuses to pack when it
//! breaks one (docs/sdk-next.md, "Law checks at pack time").
//!
//! The component runs as a group of one worker of NoXerve's own runtime
//! library, in wasmtime, as a node runs it: its declared state is that
//! worker's, its calls go through that worker's call path, and calls to
//! other workers or other services find none. The worker listens on a
//! loopback address only, admits no peer, and the component has no
//! sockets. This module only draws inputs, calls the component and
//! compares what comes back: every decision about the call is the
//! runtime library's.
//!
//! - [`draw`]: the inputs, from a seed;
//! - [`functions`]: `read-only` and `idempotent` functions;
//! - [`combiners`]: the laws of `[combiners]`;
//! - [`same`]: when two outcomes are the same, and how one is shown.

mod combiners;
mod draw;
mod functions;
mod same;

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use noxerve_pkg::describe::Ty;
use noxerve_pkg::{Law, Manifest, StateKind, unchecked_combiner};
use noxerve_runtime::host::Host;
use noxerve_runtime::kernel::{Kernel, Services};
use noxerve_runtime::{Decision, FailureKind, Value, Wasm, Worker};

use crate::Error;
use same::Outcome;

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
    /// The component breaks the law: the refusal, which shows the inputs.
    Broken(String),
    /// The scratch worker could not run it, as one that needs another
    /// worker or another service: why.
    Unknown(String),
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
    /// Each one the scratch worker could not check, with why.
    pub(crate) not_checked: Vec<(String, String)>,
    /// Each one `[unchecked]` leaves out, with its reason.
    pub(crate) unchecked: Vec<(String, String)>,
}

impl Report {
    /// The seed, as a refusal and the report show it.
    pub(crate) fn seed_hex(&self) -> String {
        noxerve_pkg::signing::hex(&self.seed)
    }
}

/// The scratch worker that runs the component.
pub(crate) struct Scratch {
    worker: Worker,
    maps: Vec<String>,
    calls: u64,
}

impl Scratch {
    async fn start(
        wasm: &[u8],
        manifest: &Manifest,
        digest: &str,
        root: &Path,
    ) -> Result<Self, Error> {
        std::fs::create_dir_all(root)?;
        let host = Arc::new(Host::new(None)?);
        let mut hosted = Wasm::new(host, wasm, manifest.clone(), digest, root)?;
        if manifest.service.mode == noxerve_pkg::Mode::Kernel {
            // A deployment of no other service.
            hosted = hosted.kernel(Kernel::new(Services::new(Vec::new())));
        }
        let mut builder = Worker::builder(manifest.service.id.clone())
            .admit(|_| Decision::Deny("a scratch worker of the law checks admits no peer".into()))
            .wasm(hosted);
        if manifest.workers.placement == noxerve_pkg::Placement::PerNode {
            builder = builder.node("scratch");
        }
        let worker = builder.start().await?;
        worker.view_complete().await;
        let maps = manifest
            .state
            .iter()
            .filter(|(_, s)| s.kind == StateKind::Map)
            .map(|(name, _)| name.clone())
            .collect();
        Ok(Scratch {
            worker,
            maps,
            calls: 0,
        })
    }

    /// Calls `f` with `args` on the scratch worker. An outcome that says
    /// the worker could not run it, as one that waits on other workers,
    /// is [`Check::Unknown`].
    pub(crate) async fn call(&mut self, f: &Function, args: &[Value]) -> Result<Outcome, Check> {
        self.calls += 1;
        let id = self.worker.id();
        match self
            .worker
            .call(id, &f.call, args.to_vec(), Vec::new())
            .await
        {
            Ok(reply) => Ok(Outcome::Value(reply.value)),
            Err(e)
                if matches!(
                    e.kind,
                    FailureKind::Unavailable | FailureKind::Timeout | FailureKind::Denied
                ) =>
            {
                Err(Check::Unknown(format!(
                    "the scratch worker could not run it ({}): {}",
                    e.kind, e.message
                )))
            }
            Err(e) => Ok(Outcome::Failed(e.kind, e.message)),
        }
    }

    /// Every entry of every declared `map`, by map.
    pub(crate) async fn maps(&self) -> Result<BTreeMap<String, Vec<(Vec<u8>, Value)>>, Check> {
        let failed = |e: noxerve_runtime::Failure| {
            Check::Unknown(format!("the scratch worker could not read its state: {e}"))
        };
        let mut out = BTreeMap::new();
        for name in &self.maps {
            let store = self.worker.map(name).map_err(failed)?;
            let mut entries = Vec::new();
            let mut after: Option<Vec<u8>> = None;
            loop {
                let page = store
                    .keys(b"", after.as_deref(), 256)
                    .await
                    .map_err(failed)?;
                for key in page.keys {
                    if let Some(reply) = store.get(&key).await.map_err(failed)? {
                        entries.push((key, reply.value));
                    }
                }
                match page.next {
                    Some(next) => after = Some(next),
                    None => break,
                }
            }
            out.insert(name.clone(), entries);
        }
        Ok(out)
    }
}

/// Checks the component of `package` against the laws its manifest
/// declares. A refusal names the law, the function and the inputs.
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
    let mut walked = Vec::new();
    for f in all.values().filter(|f| f.law != Law::Once) {
        if let Some(reason) = manifest.unchecked.get(&f.key) {
            report.unchecked.push((f.key.clone(), reason.clone()));
        } else if f.call.contains('[') || !f.params.iter().all(|t| any.can_draw(t)) {
            report.not_checked.push((
                f.key.clone(),
                "it is a resource's function, or takes a handle, a callable or a stream, \
                 none of which exists before a call"
                    .into(),
            ));
        } else {
            walked.push(f);
        }
    }
    let mut declared = Vec::new();
    for (name, c) in &manifest.combiners {
        match (
            manifest.unchecked.get(&unchecked_combiner(name)),
            all.get(&c.combine),
        ) {
            (Some(reason), _) => report
                .unchecked
                .push((unchecked_combiner(name), reason.clone())),
            (None, Some(f)) => declared.push((name, c, f)),
            (None, None) => report.not_checked.push((
                unchecked_combiner(name),
                format!("`{}` is no function of an exported interface", c.combine),
            )),
        }
    }
    if walked.is_empty() && declared.is_empty() {
        return Ok(report);
    }

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let refusal = runtime.block_on(async {
        let root = scratch.path().join("worker");
        let mut s = Scratch::start(&wasm, &manifest, &info.digest, &root).await?;
        let mut broken = functions::check(&mut s, &walked, &any, &mut report).await;
        for (name, c, f) in declared {
            if broken.is_some() {
                break;
            }
            broken = combiners::check(&mut s, name, c, f, types, &mut report).await;
        }
        report.calls = s.calls;
        s.worker.shutdown().await;
        Ok::<_, Error>(broken)
    })?;
    match refusal {
        None => Ok(report),
        Some(text) => Err(format!(
            "the component breaks a law it declares (law checks, seed {}):\n  {text}\n\
             If the law holds and the check cannot show it, [unchecked] takes the \
             function, or `combiners.<name>`, with the written reason.",
            report.seed_hex()
        )
        .into()),
    }
}
