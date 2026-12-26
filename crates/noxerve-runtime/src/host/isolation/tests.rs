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
