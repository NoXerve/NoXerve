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

use wasmtime::{Config, WasmFeatures};
use wasmtime_wasi::{HostMonotonicClock, HostWallClock};

use super::HostError;

/// The step of the clocks a guest reads: 1 ms. A cache hit and a cache
/// miss differ by about 100 ns, so one reading cannot tell them apart, and
/// a guest that times memory must repeat a measurement thousands of times
/// for each bit. A service needs no finer time for its timeouts and logs.
pub const CLOCK_STEP: Duration = Duration::from_millis(1);

/// The engine's settings. Those that keep a guest to its own memory are
/// set here explicitly, even where they are wasmtime's defaults, so that a
/// change of default shows as a change here:
///
/// - guard regions of 32 MiB before and after each linear memory, which
///   catch an access out of bounds in hardware;
/// - traps by signal, which those guard regions need, and which the
///   bounds checks that Cranelift hardens against speculation need too;
/// - no threads and no shared memory, so a guest has no counter running
///   beside it to time with.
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
    config.wasm_component_model(true);
    config.wasm_component_model_async(calls);
    config.concurrency_support(true);
    config.epoch_interruption(true);
    config.signals_based_traps(true);
    config.memory_guard_size(32 << 20);
    config.guard_before_linear_memory(true);
    config.wasm_features(
        WasmFeatures::THREADS | WasmFeatures::SHARED_EVERYTHING_THREADS,
        false,
    );
    config.shared_memory(false);
    config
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
