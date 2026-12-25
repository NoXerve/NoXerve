//! Spike: the component model's async calls in this wasmtime, with a guest
//! that the pinned Rust release's component linker built from wit-bindgen's
//! async bindings (tests/async-spike). It shows that:
//!
//! - the guest's async export and import link and run;
//! - one instance runs two calls of an export at once: both are inside,
//!   waiting on the host, before either is released;
//! - the task-group hook tells each import which incoming call it runs for.
//!
//! It runs only when `NOXERVE_ASYNC_SPIKE` names the guest component, which
//! CI builds: `cargo test --test async_spike -- --ignored`.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use tokio::sync::{Notify, oneshot};
use wasmtime::component::{Accessor, Component, Linker, TaskGroupHook, TaskGroupId};
use wasmtime::{Config, Engine, Store};

/// A wait the guest made: the group the import found running, and how to
/// release the wait.
type Wait = (Option<TaskGroupId>, Option<oneshot::Sender<u32>>);

/// What the hook and the import share.
#[derive(Default)]
struct Shared {
    /// The task group running now, as the hook last said.
    current: Mutex<Option<TaskGroupId>>,
    /// The waits the guest made, by tag.
    waits: Mutex<BTreeMap<u32, Wait>>,
    /// Told when the guest makes a wait.
    waited: Notify,
}

/// Tells `Shared` which task group runs.
struct Hook(Arc<Shared>);

impl TaskGroupHook for Hook {
    fn handle_start(&mut self, _: TaskGroupId) -> wasmtime::Result<()> {
        Ok(())
    }

    fn handle_enter(&mut self, id: TaskGroupId) -> wasmtime::Result<()> {
        *self.0.current.lock().unwrap() = Some(id);
        Ok(())
    }

    fn handle_exit(&mut self, _: TaskGroupId) -> wasmtime::Result<()> {
        *self.0.current.lock().unwrap() = None;
        Ok(())
    }

    fn handle_finish(&mut self, _: TaskGroupId) -> wasmtime::Result<()> {
        Ok(())
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the spike's guest component, named by NOXERVE_ASYNC_SPIKE"]
async fn two_calls_run_at_once_in_one_instance_and_each_import_knows_its_call() {
    let path = std::env::var("NOXERVE_ASYNC_SPIKE").expect("NOXERVE_ASYNC_SPIKE names the guest");
    let mut config = Config::new();
    config.wasm_component_model_async(true);
    let engine = Engine::new(&config).unwrap();
    let component = Component::from_file(&engine, &path).unwrap();

    let shared = Arc::new(Shared::default());
    let mut linker = Linker::<()>::new(&engine);
    let held = shared.clone();
    linker
        .instance("spike:calls/host@0.1.0")
        .unwrap()
        .func_wrap_concurrent("wait", move |_: &Accessor<()>, (tag,): (u32,)| {
            let group = *held.current.lock().unwrap();
            let (release, released) = oneshot::channel();
            held.waits
                .lock()
                .unwrap()
                .insert(tag, (group, Some(release)));
            held.waited.notify_waiters();
            Box::pin(async move { Ok((released.await.unwrap_or(0),)) })
        })
        .unwrap();
    // Whatever else the guest's standard library imports is never called.
    linker.define_unknown_imports_as_traps(&component).unwrap();

    let mut store = Store::new(&engine, ());
    store.task_group_hook(Hook(shared.clone()));
    let instance = linker
        .instantiate_async(&mut store, &component)
        .await
        .unwrap();
    let work = instance
        .get_export_index(&mut store, None, "spike:calls/work@0.1.0")
        .expect("the guest exports work");
    let run = instance
        .get_export_index(&mut store, Some(&work), "run")
        .expect("work has run");
    let run = instance
        .get_typed_func::<(u32,), (u32,)>(&mut store, &run)
        .unwrap();

    let waits = shared.clone();
    let (results, groups) = store
        .run_concurrent(async move |accessor| {
            let first = accessor
                .with(|s| run.start_call_concurrent(s, (1,)))
                .unwrap();
            let second = accessor
                .with(|s| run.start_call_concurrent(s, (2,)))
                .unwrap();
            let groups = (first.group(), second.group());
            let release = async {
                // Both calls are inside, each waiting on the host, before
                // either is released. Were the second to start only once
                // the first ended, this would wait for good.
                loop {
                    let waited = waits.waited.notified();
                    tokio::pin!(waited);
                    waited.as_mut().enable();
                    if waits.waits.lock().unwrap().len() == 2 {
                        break;
                    }
                    waited.await;
                }
                // Released in the other order: each answer is its own.
                for (tag, with) in [(2, 20), (1, 10)] {
                    let mut all = waits.waits.lock().unwrap();
                    let sender = all.get_mut(&tag).unwrap().1.take().unwrap();
                    sender.send(with).unwrap();
                }
            };
            let (a, b, ()) = tokio::join!(
                run.finish_call_concurrent(accessor, first),
                run.finish_call_concurrent(accessor, second),
                release
            );
            ((a.unwrap().0, b.unwrap().0), groups)
        })
        .await
        .unwrap();

    assert_eq!(results, (101, 201));
    let (first, second) = groups;
    assert_ne!(first, second, "each call has its own task group");
    let waits = shared.waits.lock().unwrap();
    assert_eq!(
        waits[&1].0,
        Some(first),
        "the first call's import knows its call"
    );
    assert_eq!(
        waits[&2].0,
        Some(second),
        "the second call's import knows its call"
    );
    eprintln!("both calls ran at once; each import found its own call's task group");
}
