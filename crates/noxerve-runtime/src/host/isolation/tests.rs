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
        (
            "(func (param i64 i64 i64 i64) (result i64 i64)
                local.get 0 local.get 1 local.get 2 local.get 3 i64.add128)",
            "wide arithmetic",
        ),
        ("(table 1 externref)", "gc types"),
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
            assert_eq!(e.failure().kind, crate::wire::FailureKind::Denied);
        }
    }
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
