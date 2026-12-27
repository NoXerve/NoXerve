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

/// The features of core WebAssembly that a component may use at every API
/// level. They are WebAssembly 2.0 and the parts of 3.0 that need no
/// garbage collector, no 64-bit memory and no threads. `docs/security.md`
/// gives the reason for each feature, in and out.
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
/// Floats and SIMD give the same bits on every chip because the engine
/// makes every NaN canonical ([`config`]).
///
/// Everything else is refused. That is threads and shared memory, relaxed
/// SIMD (its results differ by chip), 64-bit memories, garbage collection,
/// exceptions (wasmtime has them only with its collector, so errors go
/// through return values), typed function references, and every proposal
/// not yet in the standard, such as wide arithmetic, which wasmtime
/// enables.
///
/// The test `the_feature_lists_are_pinned` holds each level's list to its
/// exact bits. A wasmparser upgrade that splits a flag or adds one to a
/// flag named here changes those bits, so CI fails instead of a level
/// changing silently. Whoever makes that upgrade decides each new flag here
/// by name and then updates the bits.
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

/// The finished standard that a refused component is validated against a
/// second time, to tell a feature off the list from bytes that are no valid
/// WebAssembly. It is WebAssembly 3.0, whose `GC_TYPES` comes with it, and
/// the component model with its async ABI, so that parser code for
/// proposals still in progress never runs on a package's bytes.
const STANDARD: WasmFeatures = WasmFeatures::WASM3
    .union(WasmFeatures::COMPONENT_MODEL)
    .union(WasmFeatures::CM_ASYNC);

/// Every WebAssembly feature a component of API level `level` may use. It
/// is [`CORE_FEATURES`] and the component model, whose async ABI comes
/// with level 2. Each component-model feature not named here is refused.
/// The engines, the linkers and the error for a refused component all take
/// a level's features from here.
pub(super) fn features(level: ApiLevel) -> WasmFeatures {
    let mut features = CORE_FEATURES | WasmFeatures::COMPONENT_MODEL;
    features.set(WasmFeatures::CM_ASYNC, level >= ApiLevel::SECOND);
    features
}

/// The engine's settings for API level `level`. The WebAssembly features a
/// component may use are a list, [`features`], and every other feature is
/// off, whatever wasmtime enables by default. The settings that keep a
/// guest to its own memory are set here explicitly, even where they are
/// wasmtime's defaults, so that a change of default shows as a change here.
///
/// - Guard regions of 32 MiB before and after each linear memory catch an
///   access out of bounds in hardware.
/// - Traps come by signal, which those guard regions need, and which the
///   bounds checks that Cranelift hardens against speculation need too.
/// - There are no threads and no shared memory, so a guest has no counter
///   running beside it to time with.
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
/// From level 2, components may have async exports and imports. One
/// instance runs several of its calls, and each gives up the store while it
/// waits. A level-1 component has neither. The host runs every worker's
/// calls as tasks of its store either way.
pub(super) fn config(level: ApiLevel) -> Config {
    let mut config = Config::new();
    config.wasm_features(WasmFeatures::all(), false);
    config.wasm_features(features(level), true);
    config.concurrency_support(true);
    config.epoch_interruption(true);
    config.signals_based_traps(true);
    config.memory_guard_size(32 << 20);
    config.guard_before_linear_memory(true);
    config.shared_memory(false);
    config.cranelift_nan_canonicalization(true);
    config
}

/// Why the engine of `level` refused to compile a component. It is
/// [`HostError::Feature`] if the component is valid under the finished
/// standard ([`STANDARD`]) and uses a feature off the level's list, and
/// wasmtime's own error otherwise. Only a refused component is validated
/// again, so a component that compiles, or comes from the cache, costs
/// nothing more.
pub(super) fn refused(wasm: &[u8], level: ApiLevel, error: wasmtime::Error) -> HostError {
    let Err(reason) = Validator::new_with_features(features(level)).validate_all(wasm) else {
        return error.into();
    };
    if Validator::new_with_features(STANDARD)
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

/// The most core instances a worker's store may hold. A component built
/// for `wasm32-wasip2` instantiates a few core modules (its own and the
/// shim and fixup modules of `wit-component`), and wasmtime's adapters
/// between composed components add one more each. So 64 leaves room for a
/// service composed of a dozen or more components, the NoXerve library
/// among them, and is far below wasmtime's default of 10,000.
pub(super) const MAX_INSTANCES: usize = 64;

/// The most linear memories a worker's store may hold. A component defines
/// one, and adapters define none. Each memory takes a 4 GiB reservation of
/// address space and its guard regions, so the count stays low.
pub(super) const MAX_MEMORIES: usize = 16;

/// The most tables a worker's store may hold. A component built for
/// `wasm32-wasip2` defines two at most (its own and the shim's).
pub(super) const MAX_TABLES: usize = 32;

/// The bytes a table element takes in wasmtime, a pointer's worth, which a
/// worker's budget counts for each element of each table.
const TABLE_ELEMENT: usize = std::mem::size_of::<usize>();

/// What a worker's store may hold in total. It is the memory its manifest
/// gives the worker (`[limits] memory-mb`), counted over every linear memory
/// and every table of every core instance in the store, and the caps on
/// instances, memories and tables above. wasmtime's own `StoreLimits`
/// limits each memory alone, so several memories or core instances could
/// together take many times the manifest's memory.
///
/// A store only ever grows, and the instance it serves is dropped with it,
/// so the budget only counts down. A growth that fails after it was allowed
/// stays counted, which errs toward refusing.
#[derive(Debug)]
pub(super) struct Budget {
    left: usize,
}

impl Budget {
    /// A budget of `bytes` for one worker's store.
    pub(super) fn new(bytes: usize) -> Self {
        Budget { left: bytes }
    }

    /// A budget of `memory_mb` MiB, as a manifest gives it.
    pub(super) fn of_megabytes(memory_mb: u32) -> Self {
        Self::new((memory_mb as usize).saturating_mul(1 << 20))
    }

    /// Takes `bytes` from the budget if it has them.
    fn take(&mut self, bytes: usize) -> bool {
        match self.left.checked_sub(bytes) {
            Some(left) => {
                self.left = left;
                true
            }
            None => false,
        }
    }
}

impl wasmtime::ResourceLimiter for Budget {
    fn memory_growing(
        &mut self,
        current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        // A growth past the memory's own maximum fails anyway, so it is
        // refused before it is counted.
        if maximum.is_some_and(|m| desired > m) {
            return Ok(false);
        }
        Ok(self.take(desired.saturating_sub(current)))
    }

    fn table_growing(
        &mut self,
        current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        if maximum.is_some_and(|m| desired > m) {
            return Ok(false);
        }
        let elements = desired.saturating_sub(current);
        Ok(self.take(elements.saturating_mul(TABLE_ELEMENT)))
    }

    fn instances(&self) -> usize {
        MAX_INSTANCES
    }

    fn memories(&self) -> usize {
        MAX_MEMORIES
    }

    fn tables(&self) -> usize {
        MAX_TABLES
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
