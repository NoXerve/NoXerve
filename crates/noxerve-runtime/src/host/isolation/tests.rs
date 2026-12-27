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
    let host = Arc::new(Host::new(None).unwrap());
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

/// A component may use only the WebAssembly features of its API level's
/// list. One that uses another is refused when it is compiled, with an
/// error that names the level and what the validator found, at every
/// level.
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
    ];
    for level in [ApiLevel::FIRST, ApiLevel::SECOND] {
        for (module, feature) in refused {
            let e = host.compile(&component_of(module), level).unwrap_err();
            let HostError::Feature { level: l, reason } = &e else {
                panic!("{module} at level {level}: {e:?}");
            };
            assert_eq!(*l, level);
            assert!(reason.contains(feature), "{module}: {reason}");
            let message = e.to_string();
            assert!(
                message.contains(&format!("API level {level} does not allow")),
                "{message}"
            );
            assert_eq!(e.failure().kind, crate::wire::FailureKind::Invalid);
        }
        // A proposal not yet in the standard is refused too, but the
        // validator that explains refusals does not read it, so wasmtime
        // says why.
        let wide = "(func (param i64 i64 i64 i64) (result i64 i64)
            local.get 0 local.get 1 local.get 2 local.get 3 i64.add128)";
        let e = host.compile(&component_of(wide), level).unwrap_err();
        assert!(matches!(e, HostError::Wasm(_)), "{e:?}");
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
    let host = Host::new(None).unwrap();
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
    let host = Host::new(None).unwrap();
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
                    f64.div i64.reinterpret_f64))
            (core instance $i (instantiate $m))
            (func (export "add32") (param "x" u32) (result u32)
                (canon lift (core func $i "add32")))
            (func (export "div32") (param "x" u32) (param "y" u32) (result u32)
                (canon lift (core func $i "div32")))
            (func (export "add64") (param "x" u64) (result u64)
                (canon lift (core func $i "add64")))
            (func (export "div64") (param "x" u64) (param "y" u64) (result u64)
                (canon lift (core func $i "div64"))))"#,
    )
    .unwrap();
    const NAN32: u32 = 0x7fc0_0000;
    const NAN64: u64 = 0x7ff8_0000_0000_0000;
    for level in [ApiLevel::FIRST, ApiLevel::SECOND] {
        let component = host.compile(&wasm, level).unwrap();
        let engine = &host.at(level).engine;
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
        // NaNs with payloads, signalling and quiet, of either sign.
        for x in [0x7fa0_0001, 0xffc0_1234, 0x7fff_ffff] {
            let (bits,) = add32.call(&mut store, (x,)).unwrap();
            assert_eq!(bits, NAN32, "{x:#x} + 1 at level {level}: {bits:#x}");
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
    let host = Host::new(None).unwrap();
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
        assert!(matches!(e, HostError::Wasm(_)), "{e:?}");
    }
    // Tables count too, a pointer's worth for each element.
    let tables = format!(
        "(component (core module $m (table {} funcref)) (core instance (instantiate $m)))",
        (1 << 20) / std::mem::size_of::<usize>() + 1
    );
    assert!(spawn_in_one_mib(&tables).await.is_err());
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
    spawn_in_one_mib(&instances(MAX_INSTANCES, ""))
        .await
        .unwrap();
    assert!(
        spawn_in_one_mib(&instances(MAX_INSTANCES + 1, ""))
            .await
            .is_err()
    );
    spawn_in_one_mib(&instances(MAX_MEMORIES, "(memory 0)"))
        .await
        .unwrap();
    assert!(
        spawn_in_one_mib(&instances(MAX_MEMORIES + 1, "(memory 0)"))
            .await
            .is_err()
    );
    spawn_in_one_mib(&instances(MAX_TABLES, "(table 0 funcref)"))
        .await
        .unwrap();
    assert!(
        spawn_in_one_mib(&instances(MAX_TABLES + 1, "(table 0 funcref)"))
            .await
            .is_err()
    );
}
