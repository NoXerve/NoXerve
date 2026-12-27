//! What keeps a hosted service apart from the rest of its process: the
//! engine's settings, the coarse clocks its guests read, and the rule that
//! one host runs workers of one service only.
//!
//! A service's component is untrusted code. The sandbox keeps it to its own
//! linear memory, but speculative execution can still read the process
//! around it, and a fine clock turns small differences in timing into
//! bits. So a host, and the process that embeds it, serves one service:
//! what a guest could learn that way belongs to its own service. Guests
//! read time in steps of [`CLOCK_STEP`], and get no threads, so they cannot
//! build a finer clock of their own from a counter in shared memory.

use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime};

use noxerve_version::ApiLevel;
use wasmtime::wasmparser::Validator;
use wasmtime::{Config, WasmFeatures};
use wasmtime_wasi::{HostMonotonicClock, HostWallClock};

use super::HostError;

/// The step of the clocks a guest reads: 1 ms. A cache hit and a cache
/// miss differ by about 100 ns, so one reading cannot tell them apart, and
/// a guest that times memory must repeat a measurement thousands of times
/// for each bit. A service needs no finer time for its timeouts and logs.
pub const CLOCK_STEP: Duration = Duration::from_millis(1);

/// The features of core WebAssembly that a component may use, at every API
/// level: WebAssembly 2.0, and the parts of 3.0 that need no garbage
/// collector, no 64-bit memory and no threads. `docs/security.md` gives the
/// reason for each feature, in and out.
///
/// - `MUTABLE_GLOBAL`, `SATURATING_FLOAT_TO_INT`, `SIGN_EXTENSION`,
///   `MULTI_VALUE`, `BULK_MEMORY`, `REFERENCE_TYPES`, `SIMD` and `FLOATS`
///   are WebAssembly 2.0, which compilers emit for `wasm32-wasip2` today.
///   Its `externref` needs wasmtime's garbage collector, which the host
///   does not build, so `GC_TYPES` is out and a table holds `funcref` only.
/// - `EXTENDED_CONST` and `TAIL_CALL` are WebAssembly 3.0, deterministic,
///   and need nothing of the host.
/// - `MULTI_MEMORY` is WebAssembly 3.0 too, and wasmtime's adapters between
///   the components composed into one, such as a service and the NoXerve
///   linked into it, import the memories of both sides.
///
/// Floats and SIMD give the same bits on every chip, because the engine
/// makes every NaN canonical ([`config`]).
///
/// Everything else is refused: threads and shared memory, relaxed SIMD
/// (its results differ by chip), 64-bit memories, garbage collection,
/// exceptions (wasmtime has them only with its collector, so errors go
/// through return values), typed function references, and every proposal
/// not yet in the standard, such as wide arithmetic, which wasmtime
/// enables.
const CORE_FEATURES: WasmFeatures = WasmFeatures::MUTABLE_GLOBAL
    .union(WasmFeatures::SATURATING_FLOAT_TO_INT)
    .union(WasmFeatures::SIGN_EXTENSION)
    .union(WasmFeatures::MULTI_VALUE)
    .union(WasmFeatures::BULK_MEMORY)
    .union(WasmFeatures::REFERENCE_TYPES)
    .union(WasmFeatures::SIMD)
    .union(WasmFeatures::FLOATS)
    .union(WasmFeatures::EXTENDED_CONST)
    .union(WasmFeatures::TAIL_CALL)
    .union(WasmFeatures::MULTI_MEMORY);

/// Every WebAssembly feature a component may use: [`CORE_FEATURES`] and the
/// component model, with its async ABI only for `calls`, API level 2 and
/// above. Each component-model feature not named here is refused.
pub(super) fn features(calls: bool) -> WasmFeatures {
    let mut features = CORE_FEATURES | WasmFeatures::COMPONENT_MODEL;
    features.set(WasmFeatures::CM_ASYNC, calls);
    features
}

/// The engine's settings. The WebAssembly features a component may use are
/// a list, [`features`], and every other feature is off, whatever wasmtime
/// enables by default. Those that keep a guest to its own memory are set
/// here explicitly, even where they are wasmtime's defaults, so that a
/// change of default shows as a change here:
///
/// - guard regions of 32 MiB before and after each linear memory, which
///   catch an access out of bounds in hardware;
/// - traps by signal, which those guard regions need, and which the
///   bounds checks that Cranelift hardens against speculation need too;
/// - no threads and no shared memory, so a guest has no counter running
///   beside it to time with.
///
/// Every NaN that a float operation makes is the canonical one, whatever
/// the chip, so a guest computes the same bits on every node (rule D1 in
/// `docs/decisions.md`). That costs a little time in float-heavy code.
///
/// Cranelift's own hardening of heap and table bounds checks against
/// speculation (its settings `enable_heap_access_spectre_mitigation` and
/// `enable_table_access_spectre_mitigation`) can only be set through an
/// `unsafe` call, which this crate does not make; both are on by default
/// (see `docs/security.md`).
///
/// With `calls`, for API level 2 and above, components may have async
/// exports and imports: one instance runs several of its calls, and each
/// gives up the store while it waits. A level-1 component has neither. The
/// host runs every worker's calls as tasks of its store either way.
pub(super) fn config(calls: bool) -> Config {
    let mut config = Config::new();
    config.wasm_features(WasmFeatures::all(), false);
    config.wasm_features(features(calls), true);
    config.concurrency_support(true);
    config.epoch_interruption(true);
    config.signals_based_traps(true);
    config.memory_guard_size(32 << 20);
    config.guard_before_linear_memory(true);
    config.shared_memory(false);
    config.cranelift_nan_canonicalization(true);
    config
}

/// Why a component that the engine of `level` refused to compile was
/// refused: [`HostError::Feature`] if it is valid WebAssembly that uses a
/// feature outside the level's list, and wasmtime's own error otherwise.
/// Only a refused component is validated again, so a component that
/// compiles, or comes from the cache, costs nothing more.
pub(super) fn refused(wasm: &[u8], level: ApiLevel, error: wasmtime::Error) -> HostError {
    let allowed = features(level.get() >= 2);
    let Err(reason) = Validator::new_with_features(allowed).validate_all(wasm) else {
        return error.into();
    };
    if Validator::new_with_features(WasmFeatures::all())
        .validate_all(wasm)
        .is_err()
    {
        return error.into();
    }
    HostError::Feature {
        level,
        reason: reason.message().to_owned(),
    }
}

/// `d`, rounded down to a multiple of [`CLOCK_STEP`].
fn coarse(d: Duration) -> Duration {
    let step = CLOCK_STEP.as_nanos();
    let nanos = d.as_nanos() / step * step;
    Duration::from_nanos(u64::try_from(nanos).unwrap_or(u64::MAX))
}

/// The wall clock a guest reads, in steps of [`CLOCK_STEP`].
pub(super) struct CoarseWall;

impl HostWallClock for CoarseWall {
    fn resolution(&self) -> Duration {
        CLOCK_STEP
    }

    fn now(&self) -> Duration {
        // A system clock set before 1970 reads as 1970.
        let since = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
        coarse(since.unwrap_or_default())
    }
}

/// The monotonic clock a guest reads, in steps of [`CLOCK_STEP`], counted
/// from when the guest's context was made.
pub(super) struct CoarseMonotonic {
    start: Instant,
}

impl CoarseMonotonic {
    pub(super) fn new() -> Self {
        CoarseMonotonic {
            start: Instant::now(),
        }
    }
}

impl HostMonotonicClock for CoarseMonotonic {
    fn resolution(&self) -> u64 {
        CLOCK_STEP.as_nanos() as u64
    }

    fn now(&self) -> u64 {
        u64::try_from(coarse(self.start.elapsed()).as_nanos()).unwrap_or(u64::MAX)
    }
}

/// The one service whose workers a host runs: the first one it is asked
/// to run.
#[derive(Default)]
pub(super) struct OneService(OnceLock<String>);

impl OneService {
    /// Takes `service` as the host's service if it has none yet, and
    /// refuses any other once it has one.
    pub(super) fn claim(&self, service: &str) -> Result<(), HostError> {
        let held = self.0.get_or_init(|| service.to_owned());
        if held != service {
            return Err(HostError::OtherService {
                runs: held.clone(),
                refused: service.to_owned(),
            });
        }
        Ok(())
    }

    /// The service, once there is one.
    pub(super) fn get(&self) -> Option<&str> {
        self.0.get().map(String::as_str)
    }
}

#[cfg(test)]
mod tests;
