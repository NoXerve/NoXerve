//! Tests of what keeps a hosted service apart: one service per host, and
//! the coarse clocks a guest reads.

use std::sync::Arc;

use wasmtime_wasi::clocks::WasiClocksCtxView;
use wasmtime_wasi::p2::bindings::clocks::{monotonic_clock, wall_clock};

use super::*;
use crate::host::tests::HELLO_MANIFEST;
use crate::host::{Host, sandbox};
use crate::worker::{Wasm, WorkerError};

/// The hello component's manifest, as the service `id`.
fn hello_as(id: &str) -> noxerve_pkg::Manifest {
    let text = HELLO_MANIFEST.replace("org.noxerve.example.hello", id);
    noxerve_pkg::Manifest::parse(&text).unwrap()
}

#[test]
fn a_host_runs_workers_of_one_service_only() {
    if crate::testdata::skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let host = Arc::new(crate::host::tests::test_host());
    let wasm = |id: &str, n: &str| {
        Wasm::new(
            host.clone(),
            crate::testdata::hello(),
            hello_as(id),
            "test",
            dir.path().join(n),
        )
    };
    wasm("org.example.a", "0").unwrap();
    // Another worker of the same service shares the host.
    wasm("org.example.a", "1").unwrap();
    let Err(WorkerError::Host(e)) = wasm("org.example.b", "2") else {
        panic!("a second service shares the host");
    };
    assert!(matches!(e, HostError::OtherService { .. }), "{e}");
    let message = e.to_string();
    assert!(message.contains("org.example.a") && message.contains("org.example.b"));
    assert_eq!(host.service(), Some("org.example.a"));
}

#[test]
fn a_guest_reads_time_in_steps() {
    let root = tempfile::tempdir().unwrap();
    let (mut wasi, _) = sandbox(&Default::default(), root.path(), None).unwrap();
    let mut table = wasmtime::component::ResourceTable::new();
    let mut clocks = WasiClocksCtxView {
        ctx: wasi.clocks(),
        table: &mut table,
    };
    let step = CLOCK_STEP.as_nanos() as u64;
    assert_eq!(
        monotonic_clock::Host::resolution(&mut clocks).unwrap(),
        step
    );
    let wall = wall_clock::Host::resolution(&mut clocks).unwrap();
    assert_eq!((wall.seconds, wall.nanoseconds), (0, step as u32));
    // A reading of a nanosecond clock falls on a step about once in a
    // million; a hundred of each never do.
    let mut last = 0;
    for _ in 0..100 {
        let now = monotonic_clock::Host::now(&mut clocks).unwrap();
        assert_eq!(now % step, 0, "monotonic {now}");
        assert!(now >= last);
        last = now;
        let wall = wall_clock::Host::now(&mut clocks).unwrap();
        assert_eq!(u64::from(wall.nanoseconds) % step, 0, "wall {wall:?}");
        std::thread::sleep(Duration::from_micros(37));
    }
    // It still moves.
    std::thread::sleep(CLOCK_STEP * 2);
    assert!(monotonic_clock::Host::now(&mut clocks).unwrap() > last);
}

/// The cache of compiled code is the account's alone: one that others may
/// open is made private, and a symbolic link, which could lead to a
/// directory of another account, is refused. (One of another account
/// needs a second account; see `noxerve_net::create_private_dir`.)
#[cfg(unix)]
#[test]
fn the_compiled_code_is_this_accounts_alone() {
    use std::os::unix::fs::PermissionsExt;
    let base = tempfile::tempdir().unwrap();
    let open = base.path().join("compiled");
    std::fs::create_dir(&open).unwrap();
    std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o755)).unwrap();
    Host::new(Some(&open)).unwrap();
    let mode = std::fs::symlink_metadata(&open)
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o700);

    let link = base.path().join("link");
    std::os::unix::fs::symlink(&open, &link).unwrap();
    let Err(HostError::Io(e)) = Host::new(Some(&link)) else {
        panic!("a link to the cache is taken");
    };
    assert_eq!(e.kind(), std::io::ErrorKind::PermissionDenied, "{e}");
}

/// `module`, a core module in the text format, in a component.
fn component_of(module: &str) -> Vec<u8> {
    wat::parse_str(format!("(component (core module {module}))")).unwrap()
}

/// Whether `e` is the refusal of a feature at `level`, whose reason
/// names `feature`, as an invalid component.
fn assert_feature_refused(e: &HostError, level: ApiLevel, feature: &str) {
    let HostError::Feature { level: l, reason } = e else {
        panic!("{feature} at level {level}: {e:?}");
    };
    assert_eq!(*l, level);
    assert!(reason.contains(feature), "{feature}: {reason}");
    let message = e.to_string();
    assert!(
        message.contains(&format!("API level {level} does not allow")),
        "{message}"
    );
    assert_eq!(e.failure().kind, crate::wire::FailureKind::Invalid);
}

/// A component may use only the WebAssembly features of its API level's
/// list. One that uses another, standard or not, is refused when it is
/// compiled, with an error that names the level and what the validator
/// found, at every level.
#[test]
fn a_component_using_a_feature_outside_its_level_is_refused() {
    let host = Host::new(None).unwrap();
    let refused = [
        ("(memory i64 1)", "memory64"),
        ("(memory 1 1 shared)", "threads"),
        (
            "(func (param v128 v128 v128) (result v128)
                local.get 0 local.get 1 local.get 2 f32x4.relaxed_madd)",
            "relaxed SIMD",
        ),
        ("(table 1 externref)", "gc types"),
        (
            "(type $t (func)) (func (param (ref null $t)))",
            "function references",
        ),
        ("(type (struct))", "gc feature"),
        (
            "(tag $e) (func try_table (catch_all 0) throw $e end)",
            "exceptions",
        ),
        (
            "(func (param i64 i64 i64 i64) (result i64 i64)
                local.get 0 local.get 1 local.get 2 local.get 3 i64.add128)",
            "wide arithmetic",
        ),
        ("(memory 1 (pagesize 1))", "custom page sizes"),
    ];
    // A part of the component model off the list.
    let error_context =
        wat::parse_str("(component (core func (canon error-context.drop)))").unwrap();
    for level in [ApiLevel::FIRST, ApiLevel::SECOND] {
        for (module, feature) in refused {
            let e = host.compile(&component_of(module), level).unwrap_err();
            assert_feature_refused(&e, level, feature);
        }
        let e = host.compile(&error_context, level).unwrap_err();
        assert_feature_refused(&e, level, "error-context");
    }
}

/// Each level's list, as exact bits. A wasmparser upgrade that splits a
/// flag, or adds one to a flag the list names, fails here, and the list is
/// then decided again by name (see `CORE_FEATURES`).
#[test]
fn the_feature_lists_are_pinned() {
    assert_eq!(features(ApiLevel::FIRST).bits(), 0xc_0001_9c7f);
    assert_eq!(features(ApiLevel::SECOND).bits(), 0xc_0801_9c7f);
    assert_eq!(
        features(ApiLevel::SECOND),
        features(ApiLevel::FIRST) | WasmFeatures::CM_ASYNC
    );
    for refused in [
        WasmFeatures::THREADS,
        WasmFeatures::SHARED_EVERYTHING_THREADS,
        WasmFeatures::RELAXED_SIMD,
        WasmFeatures::MEMORY64,
        WasmFeatures::GC,
        WasmFeatures::GC_TYPES,
        WasmFeatures::FUNCTION_REFERENCES,
        WasmFeatures::EXCEPTIONS,
        WasmFeatures::WIDE_ARITHMETIC,
    ] {
        assert!(
            !features(ApiLevel::SECOND).intersects(refused),
            "{refused:?}"
        );
    }
}

/// The component model's async ABI comes with level 2. A component that
/// uses it is refused at level 1, naming the feature, and compiles at
/// level 2.
#[test]
fn component_model_async_is_level_two() {
    let host = Host::new(None).unwrap();
    let wasm = wat::parse_str("(component (core func (canon backpressure.inc)))").unwrap();
    let e = host.compile(&wasm, ApiLevel::FIRST).unwrap_err();
    assert!(
        matches!(&e, HostError::Feature { level, reason }
            if *level == ApiLevel::FIRST && reason.contains("async")),
        "{e:?}"
    );
    host.compile(&wasm, ApiLevel::SECOND).unwrap();
}

/// What the list allows compiles at every level, and bytes that are no
/// WebAssembly at all are refused by wasmtime, not as a feature.
#[test]
fn a_component_within_its_level_compiles() {
    let host = crate::host::tests::test_host();
    let allowed = "(memory 1) (memory 1)
        (global i32 (i32.add (i32.const 1) (i32.const 2)))
        (table 1 funcref)
        (func $f (param v128) (result i32 i64)
            local.get 0 i32x4.extract_lane 0 i64.const 1)
        (func $g (result i32 i64) v128.const i64x2 0 0 return_call $f)
        (func (param i32) (result i32) local.get 0 i32.extend8_s)
        (func i32.const 0 i32.const 0 i32.const 0 memory.copy 1 0)";
    for level in [ApiLevel::FIRST, ApiLevel::SECOND] {
        host.compile(&component_of(allowed), level).unwrap();
        let e = host.compile(b"\0asm garbage", level).unwrap_err();
        assert!(matches!(e, HostError::Wasm(_)), "{e:?}");
    }
}

/// A float operation that makes a NaN gives the canonical NaN, whatever
/// the chip. A NaN with a payload keeps it through an addition in hardware,
/// and zero divided by zero is a negative NaN on x86, so both would differ
/// by chip without the engine's setting.
#[test]
fn a_float_operation_gives_the_canonical_nan() {
    let host = crate::host::tests::test_host();
    let wasm = wat::parse_str(
        r#"(component
            (core module $m
                (func (export "add32") (param i32) (result i32)
                    local.get 0 f32.reinterpret_i32 f32.const 1 f32.add
                    i32.reinterpret_f32)
                (func (export "div32") (param i32 i32) (result i32)
                    local.get 0 f32.reinterpret_i32 local.get 1 f32.reinterpret_i32
                    f32.div i32.reinterpret_f32)
                (func (export "add64") (param i64) (result i64)
                    local.get 0 f64.reinterpret_i64 f64.const 1 f64.add
                    i64.reinterpret_f64)
                (func (export "div64") (param i64 i64) (result i64)
                    local.get 0 f64.reinterpret_i64 local.get 1 f64.reinterpret_i64
                    f64.div i64.reinterpret_f64)
                (func (export "simd32") (param i32) (result i32)
                    local.get 0 f32.reinterpret_i32 f32x4.splat
                    f32.const 1 f32x4.splat f32x4.add
                    f32x4.extract_lane 3 i32.reinterpret_f32))
            (core instance $i (instantiate $m))
            (func (export "add32") (param "x" u32) (result u32)
                (canon lift (core func $i "add32")))
            (func (export "div32") (param "x" u32) (param "y" u32) (result u32)
                (canon lift (core func $i "div32")))
            (func (export "add64") (param "x" u64) (result u64)
                (canon lift (core func $i "add64")))
            (func (export "div64") (param "x" u64) (param "y" u64) (result u64)
                (canon lift (core func $i "div64")))
            (func (export "simd32") (param "x" u32) (result u32)
                (canon lift (core func $i "simd32"))))"#,
    )
    .unwrap();
    const NAN32: u32 = 0x7fc0_0000;
    const NAN64: u64 = 0x7ff8_0000_0000_0000;
    for level in [ApiLevel::FIRST, ApiLevel::SECOND] {
        let component = host.compile(&wasm, level).unwrap();
        let engine = &host.at(level).unwrap().engine;
        let mut store = wasmtime::Store::new(engine, ());
        store.set_epoch_deadline(1 << 40);
        let instance = wasmtime::component::Linker::<()>::new(engine)
            .instantiate(&mut store, &component)
            .unwrap();
        let add32 = instance
            .get_typed_func::<(u32,), (u32,)>(&mut store, "add32")
            .unwrap();
        let div32 = instance
            .get_typed_func::<(u32, u32), (u32,)>(&mut store, "div32")
            .unwrap();
        let add64 = instance
            .get_typed_func::<(u64,), (u64,)>(&mut store, "add64")
            .unwrap();
        let div64 = instance
            .get_typed_func::<(u64, u64), (u64,)>(&mut store, "div64")
            .unwrap();
        let simd32 = instance
            .get_typed_func::<(u32,), (u32,)>(&mut store, "simd32")
            .unwrap();
        // NaNs with payloads, signalling and quiet, of either sign.
        for x in [0x7fa0_0001, 0xffc0_1234, 0x7fff_ffff] {
            let (bits,) = add32.call(&mut store, (x,)).unwrap();
            assert_eq!(bits, NAN32, "{x:#x} + 1 at level {level}: {bits:#x}");
            // The same in each lane of a vector.
            let (bits,) = simd32.call(&mut store, (x,)).unwrap();
            assert_eq!(
                bits, NAN32,
                "{x:#x} + 1 in SIMD at level {level}: {bits:#x}"
            );
        }
        for x in [0x7ff4_0000_0000_0001, 0xfff8_0000_0000_1234] {
            let (bits,) = add64.call(&mut store, (x,)).unwrap();
            assert_eq!(bits, NAN64, "{x:#x} + 1 at level {level}: {bits:#x}");
        }
        let (bits,) = div32.call(&mut store, (0, 0)).unwrap();
        assert_eq!(bits, NAN32, "0 / 0 at level {level}: {bits:#x}");
        let (bits,) = div64.call(&mut store, (0, 0)).unwrap();
        assert_eq!(bits, NAN64, "0 / 0 at level {level}: {bits:#x}");
        // Numbers are untouched.
        let (bits,) = add32.call(&mut store, (2.5f32.to_bits(),)).unwrap();
        assert_eq!(f32::from_bits(bits), 3.5);
    }
}

/// A service of API level 2 whose workers get 1 MiB of memory.
const ONE_MIB: &str = r#"
[service]
id = "org.example.memory"
name = "Memory"
version = "0.1.0"
world = "test:memory/service@0.1.0"
min-level = 2

[limits]
memory-mb = 1
"#;

/// Hosts the component of the text `wat` as a worker with 1 MiB of memory.
async fn spawn_in_one_mib(wat: &str) -> Result<crate::host::Hosted, HostError> {
    let host = crate::host::tests::test_host();
    let root = tempfile::tempdir().unwrap();
    let manifest = noxerve_pkg::Manifest::parse(ONE_MIB).unwrap();
    let wasm = wat::parse_str(wat).unwrap();
    crate::host::tests::spawn_on(&host, root.path(), &wasm, manifest, None, None).await
}

/// The manifest's memory is the worker's, for all its memories together.
/// Memories of 640 KiB each fit in 1 MiB alone, but not two of them,
/// whether in two core instances or in one with two memories.
#[tokio::test]
async fn a_worker_cannot_exceed_its_memory_across_memories() {
    let one = "(component (core module $m (memory 10)) (core instance (instantiate $m)))";
    spawn_in_one_mib(one).await.unwrap();
    let two_instances = "(component (core module $m (memory 10))
        (core instance (instantiate $m)) (core instance (instantiate $m)))";
    let two_memories = "(component (core module $m (memory 10) (memory 10))
        (core instance (instantiate $m)))";
    for wat in [two_instances, two_memories] {
        let Err(e) = spawn_in_one_mib(wat).await else {
            panic!("2 x 640 KiB fit in 1 MiB: {wat}");
        };
        assert_wasm_error(&e, "memory minimum size of 10 pages exceeds memory limits");
    }
    // Tables count too, a pointer's worth for each element.
    let elements = (1 << 20) / std::mem::size_of::<usize>() + 1;
    let tables = format!(
        "(component (core module $m (table {elements} funcref)) (core instance (instantiate $m)))"
    );
    let Err(e) = spawn_in_one_mib(&tables).await else {
        panic!("a table over 1 MiB fits in 1 MiB");
    };
    assert_wasm_error(&e, "exceeds table limits");
}

/// Whether `e` is wasmtime's error, saying `what` in its chain of causes.
fn assert_wasm_error(e: &HostError, what: &str) {
    let HostError::Wasm(inner) = e else {
        panic!("not wasmtime's error: {e:?}");
    };
    let chain = format!("{inner:?}");
    assert!(chain.contains(what), "{what} in {chain}");
}

/// A worker's store holds at most [`MAX_INSTANCES`] core instances and
/// [`MAX_MEMORIES`] memories, however little each one takes.
#[tokio::test]
async fn a_worker_has_few_instances_and_memories() {
    let instances = |n: usize, module: &str| {
        format!(
            "(component (core module $m {module}) {})",
            "(core instance (instantiate $m))".repeat(n)
        )
    };
    for (cap, module, what) in [
        (MAX_INSTANCES, "", "instance count too high"),
        (MAX_MEMORIES, "(memory 0)", "memory count too high"),
        (MAX_TABLES, "(table 0 funcref)", "table count too high"),
    ] {
        spawn_in_one_mib(&instances(cap, module)).await.unwrap();
        let Err(e) = spawn_in_one_mib(&instances(cap + 1, module)).await else {
            panic!("{} instances of `{module}` are taken", cap + 1);
        };
        assert_wasm_error(&e, what);
    }
}

/// A guest that grows a memory or a table past its worker's budget sees
/// the growth fail, -1 as WebAssembly says, and does not trap. Growth
/// within the budget succeeds. The worker has 1 MiB, 16 pages.
#[test]
fn growth_past_the_budget_fails_without_a_trap() {
    let host = crate::host::tests::test_host();
    let wasm = wat::parse_str(
        r#"(component
            (core module $m
                (memory 4)
                (table 1 funcref)
                (func (export "grow") (param i32) (result i32)
                    local.get 0 memory.grow)
                (func (export "grow-table") (param i32) (result i32)
                    ref.null func local.get 0 table.grow 0))
            (core instance $i (instantiate $m))
            (func (export "grow") (param "pages" u32) (result s32)
                (canon lift (core func $i "grow")))
            (func (export "grow-table") (param "elements" u32) (result s32)
                (canon lift (core func $i "grow-table"))))"#,
    )
    .unwrap();
    let level = ApiLevel::SECOND;
    let component = host.compile(&wasm, level).unwrap();
    let engine = &host.at(level).unwrap().engine;
    let mut store = wasmtime::Store::new(engine, Budget::of_megabytes(1));
    store.limiter(|b| b);
    store.set_epoch_deadline(1 << 40);
    let instance = wasmtime::component::Linker::<Budget>::new(engine)
        .instantiate(&mut store, &component)
        .unwrap();
    let grow = instance
        .get_typed_func::<(u32,), (i32,)>(&mut store, "grow")
        .unwrap();
    let grow_table = instance
        .get_typed_func::<(u32,), (i32,)>(&mut store, "grow-table")
        .unwrap();
    let element = std::mem::size_of::<usize>();
    // 4 pages and one element are taken. 8 more pages fit, and 8 after
    // them would make 20.
    assert_eq!(grow.call(&mut store, (8,)).unwrap(), (4,));
    assert_eq!(grow.call(&mut store, (8,)).unwrap(), (-1,));
    // 4 pages less one element are left. 4 pages are refused, 3 fit.
    assert_eq!(grow.call(&mut store, (4,)).unwrap(), (-1,));
    assert_eq!(grow.call(&mut store, (3,)).unwrap(), (12,));
    // One page less one element is left, for table elements.
    let fit = (65536 - element) / element;
    assert_eq!(grow_table.call(&mut store, (fit as u32,)).unwrap(), (1,));
    assert_eq!(grow_table.call(&mut store, (1,)).unwrap(), (-1,));
    assert_eq!(grow.call(&mut store, (1,)).unwrap(), (-1,));
}

/// Callables given to a guest go into its resource table all together or
/// not at all. More than the table has room for leave none behind, so the
/// next callable still fits, and every reference they held is let go. The
/// worker has 1 MiB, so its table holds [`MIN_RESOURCES`] entries. That also
/// shows that a spawned worker's table is the bounded one.
#[tokio::test]
async fn callables_past_the_resource_cap_are_given_all_or_none() {
    use crate::callables::{CallableRef, Handle};
    let mut w = spawn_in_one_mib("(component (core module $m) (core instance (instantiate $m)))")
        .await
        .unwrap();
    let (counts, mut told) = tokio::sync::mpsc::unbounded_channel();
    let owner = w.mesh.me();
    let callables = |ids: std::ops::Range<u64>| -> Vec<Handle> {
        ids.map(|local_id| Handle::own_uncounted(CallableRef { owner, local_id }).counted(&counts))
            .collect()
    };
    let state = w.store.data_mut();
    let too_many = MIN_RESOURCES as u64 + 1;
    assert!(state.give_callables(callables(0..too_many)).is_err());
    let given = state
        .give_callables(callables(too_many..too_many + 1))
        .unwrap();
    assert_eq!(given.len(), 1);
    // Each reference taken was given back, but the one the guest holds.
    let mut held = std::collections::BTreeMap::<u64, i32>::new();
    while let Ok(job) = told.try_recv() {
        let crate::serve::Job::Count(local_id, delta) = job else {
            panic!("not a count");
        };
        *held.entry(local_id).or_default() += delta;
    }
    held.retain(|_, n| *n != 0);
    assert_eq!(held, std::collections::BTreeMap::from([(too_many, 1)]));
}

/// A component of 1 MiB that exports `take.take`, which takes an owned
/// callable and a number.
const TAKES_A_CALLABLE: &str = r#"(component
    (import "noxerve:platform/types@0.1.0" (instance $types
        (export "callable" (type (sub resource)))))
    (alias export $types "callable" (type $callable))
    (core module $m
        (func (export "take") (param i32 i32)))
    (core instance $i (instantiate $m))
    (func $take (param "c" (own $callable)) (param "n" u32)
        (canon lift (core func $i "take")))
    (instance $take (export "take" (func $take)))
    (export "test:take/take@0.1.0" (instance $take)))"#;

/// Callables a caller passes with a call that never starts all come back,
/// also an owned one whose argument converted before a later one failed.
/// So bad calls, more of them than the worker's resource table holds,
/// leave nothing behind, and the worker can still open a callable after
/// them.
#[tokio::test]
async fn bad_calls_with_an_owned_callable_leave_no_handle_behind() {
    use crate::callables::{CallableRef, Handle};
    use noxerve_datatype::{CallableIndex, Value};
    let host = crate::host::tests::test_host();
    let root = tempfile::tempdir().unwrap();
    let mut manifest = noxerve_pkg::Manifest::parse(ONE_MIB).unwrap();
    manifest.interfaces.exports = vec!["test:take/take@0.1.0".into()];
    let wasm = wat::parse_str(TAKES_A_CALLABLE).unwrap();
    let mut w = crate::host::tests::spawn_on(&host, root.path(), &wasm, manifest, None, None)
        .await
        .unwrap();
    let (counts, mut told) = tokio::sync::mpsc::unbounded_channel();
    let owner = w.mesh.me();
    let args = [
        Value::Callable(CallableIndex(0)),
        Value::Text("not a number".into()),
    ];
    for local_id in 0..MIN_RESOURCES as u64 + 50 {
        let handle = Handle::own_uncounted(CallableRef { owner, local_id }).counted(&counts);
        let called = w
            .call_with("take.take", &args, vec![handle], Account::Worker)
            .await;
        assert!(
            matches!(called, Err(HostError::Types { .. })),
            "call {local_id}: {called:?}"
        );
    }
    let state = w.store.data_mut();
    crate::host::types::HostCallable::new(state, 5)
        .await
        .unwrap();
    let mut held = std::collections::BTreeMap::<u64, i32>::new();
    while let Ok(job) = told.try_recv() {
        let crate::serve::Job::Count(local_id, delta) = job else {
            panic!("not a count");
        };
        *held.entry(local_id).or_default() += delta;
    }
    held.retain(|_, n| *n != 0);
    assert!(held.is_empty(), "references kept: {held:?}");
}

/// What a session is in this test. It counts the times it was dropped,
/// as a session's reference closes it on its worker when dropped.
struct Closes(Arc<std::sync::atomic::AtomicUsize>);

impl Drop for Closes {
    fn drop(&mut self) {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// A result's sessions and callables are given to the guest all together
/// or not at all. Sessions past the resource table's room are all closed,
/// and so are sessions that fit when the callables after them do not.
#[tokio::test]
async fn a_result_is_given_with_its_sessions_all_or_none() {
    use crate::callables::{CallableRef, Handle};
    use noxerve_datatype::{CallableIndex, Value};
    let mut w = spawn_in_one_mib("(component (core module $m) (core instance (instantiate $m)))")
        .await
        .unwrap();
    let owner = w.mesh.me();
    let state = w.store.data_mut();
    let closed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let closes = |n: usize| (0..n).map(|_| Closes(closed.clone())).collect::<Vec<_>>();
    let closed_now = || closed.load(std::sync::atomic::Ordering::SeqCst);

    let too_many = MIN_RESOURCES + 1;
    assert!(
        state
            .give_returned(closes(too_many), &Value::Null, Vec::new())
            .is_err()
    );
    assert_eq!(closed_now(), too_many);

    let handles = (0..MIN_RESOURCES as u64)
        .map(|local_id| Handle::own_uncounted(CallableRef { owner, local_id }))
        .collect();
    let value = Value::List(
        (0..MIN_RESOURCES as u32)
            .map(|i| Value::Callable(CallableIndex(i)))
            .collect(),
    );
    assert!(state.give_returned(closes(1), &value, handles).is_err());
    assert_eq!(closed_now(), too_many + 1);
    crate::host::types::HostCallable::new(state, 5)
        .await
        .unwrap();
}

/// What a waiting call holds in its worker's resource table, its room
/// among the callers' handles and its handles, staged as a call stages
/// them.
fn stage_waiting(
    state: &mut crate::host::WorkerState,
    account: &Account,
    handles: Vec<crate::callables::Handle>,
) -> Result<(StagedRoom, Vec<Resource<crate::callables::Handle>>), HostError> {
    let room = StagedRoom::take(&state.staging, account.clone(), handles.len())?;
    let pushed = push_all(&mut state.table, handles)
        .map_err(|_| HostError::Busy("the worker's resource table is full".into()))?;
    Ok((room, pushed))
}

/// Half of a worker's resource table is the guest's own, and callers'
/// staged handles share the other half, of which one caller alone holds
/// at most half. So a caller's calls waiting with four callables each, as
/// many as a worker runs at once, leave room for a second caller's call
/// and for every handle the guest makes itself, and its calls past its
/// share are refused as busy, a refusal that changed nothing.
#[tokio::test]
async fn one_caller_cannot_fill_a_workers_resource_table() {
    use crate::callables::{CallableRef, Handle};
    let mut w = spawn_in_one_mib("(component (core module $m) (core instance (instantiate $m)))")
        .await
        .unwrap();
    let owner = w.mesh.me();
    let state = w.store.data_mut();
    let mut next = 0;
    let mut callables = |n: u64| -> Vec<Handle> {
        next += n;
        (next - n..next)
            .map(|local_id| Handle::own_uncounted(CallableRef { owner, local_id }))
            .collect()
    };
    let ada = Account::Subject([1; 32], "ada".into());
    let bob = Account::Subject([1; 32], "bob".into());
    let part = MIN_RESOURCES / 2;
    let mut waiting = Vec::new();
    for _ in 0..crate::host::tasks::TASK_SLOTS {
        match stage_waiting(state, &ada, callables(4)) {
            Ok(call) => waiting.push(call),
            Err(HostError::Busy(_)) => {}
            Err(e) => panic!("not a refusal: {e:?}"),
        }
    }
    assert_eq!(
        waiting.len() * 4,
        part / 2,
        "one caller alone holds half of the callers' part"
    );
    let e = stage_waiting(state, &ada, callables(4)).unwrap_err();
    assert_eq!(e.failure().kind, crate::wire::FailureKind::Unavailable);
    assert!(e.failure().message.starts_with("refused: busy"), "{e}");
    waiting.push(stage_waiting(state, &bob, callables(4)).unwrap());
    // The guest's own half is whole.
    for local_id in 0..part as u64 {
        crate::host::types::HostCallable::new(state, local_id)
            .await
            .unwrap();
    }
    // Calls that end give their room back.
    for (room, pushed) in waiting.drain(..) {
        for handle in pushed {
            state.table.delete(handle).unwrap();
        }
        drop(room);
    }
    stage_waiting(state, &ada, callables(4)).unwrap();
}

/// A call and an invocation take their room among the callers' handles
/// before anything is staged, on the path every call takes, by the
/// account of their caller. While one peer's waiting calls hold its share,
/// its next call and its next invocation are refused as busy, and another
/// peer's are not crowded out. A call with more callables than the
/// worker takes in one call is refused as invalid.
#[tokio::test]
async fn calls_and_invocations_take_their_callers_room() {
    use crate::callables::{CallableRef, Handle};
    use noxerve_datatype::{CallableIndex, Value};
    let host = crate::host::tests::test_host();
    let root = tempfile::tempdir().unwrap();
    let mut manifest = noxerve_pkg::Manifest::parse(ONE_MIB).unwrap();
    manifest.interfaces.exports = vec!["test:take/take@0.1.0".into()];
    let wasm = wat::parse_str(TAKES_A_CALLABLE).unwrap();
    let mut w = crate::host::tests::spawn_on(&host, root.path(), &wasm, manifest, None, None)
        .await
        .unwrap();
    let owner = w.mesh.me();
    let handle = |local_id| Handle::own_uncounted(CallableRef { owner, local_id });
    let one = Account::Peer(noxerve_net::PeerId([1; 32]));
    let two = Account::Peer(noxerve_net::PeerId([2; 32]));
    let part = MIN_RESOURCES / 2;
    let args = [Value::Callable(CallableIndex(0)), Value::Int(1)];
    let callable = Value::Callable(CallableIndex(0));

    // The first peer's waiting calls hold its whole share.
    let held = StagedRoom::take(&w.store.data().staging, one.clone(), part / 2).unwrap();
    let called = w
        .call_with("take.take", &args, vec![handle(1)], one.clone())
        .await;
    assert!(matches!(called, Err(HostError::Busy(_))), "{called:?}");
    let invoked = w
        .invoke_as(1, &callable, vec![handle(2)], one.clone())
        .await;
    assert!(matches!(invoked, Err(HostError::Busy(_))), "{invoked:?}");

    // The second peer's call and invocation still have room.
    w.call_with("take.take", &args, vec![handle(3)], two.clone())
        .await
        .unwrap();
    let invoked = w
        .invoke_as(1, &callable, vec![handle(4)], two.clone())
        .await;
    assert!(!matches!(invoked, Err(HostError::Busy(_))), "{invoked:?}");

    // The room comes back as calls end.
    drop(held);
    w.call_with("take.take", &args, vec![handle(5)], one)
        .await
        .unwrap();

    let many = (10..10 + part as u64 / 2 + 1).map(handle).collect();
    let e = w
        .call_with("take.take", &args, many, two)
        .await
        .unwrap_err();
    assert!(matches!(e, HostError::TooManyHandles(_)), "{e:?}");
    assert_eq!(e.failure().kind, crate::wire::FailureKind::Invalid);
}

/// A worker's resource table holds a bounded number of entries, scaled to
/// its memory, and a push past it is refused as full.
#[test]
fn a_worker_holds_few_resources() {
    use wasmtime::component::ResourceTableError;
    for (memory_mb, cap) in [(1, MIN_RESOURCES), (32, 32 * RESOURCES_PER_MIB)] {
        let mut table = resource_table(memory_mb);
        for i in 0..cap {
            table.push(i).unwrap();
        }
        let refused = table.push(cap);
        assert!(
            matches!(refused, Err(ResourceTableError::Full)),
            "{memory_mb} MiB: {refused:?}"
        );
    }
}

/// A growth that the system refuses after the budget allowed it gives
/// back what it took, for each type wasmtime 51 gives such a refusal, and a
/// failure of wasmtime's own, a bare message, gives nothing back, also when
/// it follows a growth that succeeded.
#[test]
fn a_growth_the_system_refuses_is_given_back() {
    use wasmtime::ResourceLimiter;
    const MIB: usize = 1 << 20;
    // `VirtualAlloc` on Windows (sys/windows/mmap.rs), `mmap` and
    // `mprotect` on Unix with wasmtime's context (sys/unix/mmap.rs), and a
    // table's elements (vm/table.rs). 1455 is Windows's commitment limit.
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut refusals: Vec<(&str, wasmtime::Error)> = vec![
        ("io", std::io::Error::from_raw_os_error(1455).into()),
        ("oom", wasmtime::OutOfMemory::new(MIB).into()),
    ];
    #[cfg(unix)]
    refusals.push((
        "errno",
        wasmtime::Error::from(rustix::io::Errno::NOMEM)
            .context("mmap failed to allocate 0x100000 bytes"),
    ));
    for (kind, refusal) in refusals {
        let mut memory = Budget::new(2 * MIB);
        assert!(memory.memory_growing(0, 2 * MIB, None).unwrap());
        memory.memory_grow_failed(refusal).unwrap();
        assert!(
            memory.memory_growing(0, 2 * MIB, None).unwrap(),
            "{kind} was not given back"
        );
    }
    let mut table = Budget::new(2 * MIB);
    let elements = 2 * MIB / TABLE_ELEMENT;
    assert!(table.table_growing(0, elements, None).unwrap());
    table
        .table_grow_failed(wasmtime::OutOfMemory::new(2 * MIB).into())
        .unwrap();
    assert!(table.table_growing(0, elements, None).unwrap());
    // wasmtime's own failures, before or after a growth is allowed.
    for message in [
        "memory growth exceeds memory type's limits",
        "Memory maximum size exceeded",
        "overflow calculating new table size",
        "Table maximum size exceeded",
    ] {
        let mut budget = Budget::new(2 * MIB);
        // A growth allowed, which succeeded, and then a failure.
        assert!(budget.memory_growing(0, MIB, None).unwrap());
        budget
            .memory_grow_failed(wasmtime::format_err!("{message}"))
            .unwrap();
        assert!(budget.memory_growing(MIB, 2 * MIB, None).unwrap());
        assert!(
            !budget.memory_growing(2 * MIB, 2 * MIB + 1, None).unwrap(),
            "{message} gave back a growth that succeeded"
        );
    }
}
