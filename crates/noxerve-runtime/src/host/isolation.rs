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
use wasmtime::component::{Resource, ResourceTable, ResourceTableError};
use wasmtime::wasmparser::Validator;
use wasmtime::{Config, WasmFeatures};
use wasmtime_wasi::{HostMonotonicClock, HostWallClock};

use super::HostError;
use super::room::{Ask, Binds, Past, Rule};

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

/// Whether components of API level `level` have async exports and
/// imports, which the level's list decides. The linkers, the engine a
/// level compiles under and the tasks of a worker's store all ask here.
pub(super) fn calls(level: ApiLevel) -> bool {
    features(level).contains(WasmFeatures::CM_ASYNC)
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
/// `docs/decisions.md`). That costs time in float-heavy and SIMD code,
/// which is not yet measured.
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

/// Why the engine of `level` refused to compile a component. Every
/// feature off the level's list is refused alike, standard or not, as
/// [`HostError::Feature`]. That is the error whenever the component fails
/// under the level's list and is valid with every feature the parser
/// knows. Anything else is wasmtime's own error. Only a refused component
/// is validated again, so a component that compiles, or comes from the
/// cache, costs nothing more.
/// Before compiling, `Host::compile` reads the component's interfaces in
/// `check_imports`, through `noxerve_pkg::ComponentInterfaces`, whose
/// decoder (wit-parser's) validates the whole component with every
/// feature. So the second validator here, with every feature too, parses
/// nothing that the host has not parsed already.
pub(super) fn refused(wasm: &[u8], level: ApiLevel, error: wasmtime::Error) -> HostError {
    let Err(reason) = Validator::new_with_features(features(level)).validate_all(wasm) else {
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

/// The entries a worker's resource table may hold at once for each MiB of
/// its memory. They are the host's side of the worker's handles, such as
/// streams, sessions and callables. This bounds how many there are, not how
/// much each one holds, so a stream's buffer is not counted against the
/// worker's memory (the Limits item of `docs/security.md`).
pub(super) const RESOURCES_PER_MIB: usize = 64;

/// The fewest resources a worker may hold, whatever its memory.
pub(super) const MIN_RESOURCES: usize = 256;

/// Pushes `items` into `table` all together, or none of them. If the
/// table fills partway, the entries already pushed are taken out again and
/// dropped with the rest, so the guest is never left holding handles it
/// was never given, and what they hold (such as a reference to a remote
/// callable) is let go. Each place in the host that hands a guest several
/// resources at once pushes them through here. They are the callables of
/// a payload, an answer or a call's arguments, a result's sessions, and
/// the preopened directories. wasmtime-wasi's own imports push one
/// resource per call, except the socket calls that give several streams,
/// which never succeed since a worker has no network sockets.
pub(crate) fn push_all<T: Send + 'static>(
    table: &mut ResourceTable,
    items: Vec<T>,
) -> Result<Vec<Resource<T>>, ResourceTableError> {
    let mut pushed = Vec::with_capacity(items.len());
    for item in items {
        match table.push(item) {
            Ok(r) => pushed.push(r),
            Err(e) => {
                for r in pushed {
                    let _ = table.delete(r);
                }
                return Err(e);
            }
        }
    }
    Ok(pushed)
}

/// The resource table of a worker whose manifest gives it `memory_mb` MiB.
/// It holds at most [`RESOURCES_PER_MIB`] entries for each MiB, and
/// [`MIN_RESOURCES`] at least, so the host-side state behind a worker's
/// handles stays bounded with its memory. A push past it fails as
/// `ResourceTableError::Full`.
pub(super) fn resource_table(memory_mb: u32) -> ResourceTable {
    let mut table = ResourceTable::new();
    table.set_max_capacity(resource_cap(memory_mb));
    table
}

/// How many entries the resource table of a worker with `memory_mb` MiB
/// holds ([`resource_table`]).
pub(super) fn resource_cap(memory_mb: u32) -> usize {
    (memory_mb as usize)
        .saturating_mul(RESOURCES_PER_MIB)
        .max(MIN_RESOURCES)
}

/// The fewest entries of the callers' part that one account may hold,
/// however many accounts have calls staged.
pub(super) const MIN_SHARE: usize = 8;

/// Who a call's staged handles count against. One rule holds for every
/// caller. It is the subject of the caller's credential under the issuer
/// that signed it, if the call presented one, and otherwise the peer that
/// its link proved. A call that came on no link, from the worker's own
/// code or its program, counts as the worker's.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Account {
    /// A credential's subject, under its issuer's key.
    Subject([u8; 32], String),
    /// A peer, as its link proved it.
    Peer(noxerve_net::PeerId),
    /// The worker itself.
    Worker,
}

/// The account of a call made by `caller`, on a link from `peer`.
pub(crate) fn account_of(
    caller: Option<&crate::credentials::Caller>,
    peer: Option<noxerve_net::PeerId>,
) -> Account {
    match (caller, peer) {
        (Some(c), _) => Account::Subject(c.issuer, c.subject.clone()),
        (None, Some(p)) => Account::Peer(p),
        (None, None) => Account::Worker,
    }
}

/// A part of a worker that accounts share, such as the callers' part of
/// a resource table ([`Staging`]) or the budget for the copies of calls
/// that wait for another run of their effect key. One rule holds for every
/// such part, the rule of room ([`super::room::Rule`]) with every weight
/// 1, since the host has no weights of callers yet, and shares that always
/// bind and keep room for one account more. An account may hold at most
/// the part divided by one more than the number of accounts that hold
/// some, its own included, and never less than [`MIN_SHARE`]. So one
/// account alone holds at most half of it. An account that holds some
/// already does not take the last [`MIN_SHARE`] of it, so an account that
/// holds none always has room for that many.
#[derive(Debug)]
pub(crate) struct Shares<A> {
    part: usize,
    held: std::collections::BTreeMap<A, usize>,
    total: usize,
}

impl<A: Ord + Clone> Shares<A> {
    /// The shares of `part`, none held.
    pub(crate) fn of(part: usize) -> Self {
        Shares {
            part,
            held: Default::default(),
            total: 0,
        }
    }

    /// The rule of room over the part.
    fn rule(&self) -> Rule {
        Rule {
            part: self.part as u64,
            floor: MIN_SHARE as u64,
            kept: MIN_SHARE as u64,
            newcomer: 1,
            binds: Binds::Always,
        }
    }

    /// Takes `n` of the part for `account`, or says which bound it would
    /// pass.
    pub(crate) fn take(&mut self, account: &A, n: usize) -> Result<(), Past> {
        let mine = self.held.get(account).copied().unwrap_or(0);
        let others = self.held.keys().filter(|a| *a != account).count();
        let ask = Ask {
            n: n as u64,
            mine: mine as u64,
            weight: 1,
            others: others as u64,
            total: self.total as u64,
        };
        self.rule().admits(ask)?;
        if n == 0 {
            return Ok(());
        }
        *self.held.entry(account.clone()).or_default() += n;
        self.total += n;
        Ok(())
    }

    /// How much of the part is held, by every account.
    #[cfg(test)]
    pub(crate) fn total(&self) -> usize {
        self.total
    }

    /// Gives back `n` of the part that `account` held.
    pub(crate) fn give_back(&mut self, account: &A, n: usize) {
        if let Some(mine) = self.held.get_mut(account) {
            *mine -= n.min(*mine);
            if *mine == 0 {
                self.held.remove(account);
            }
        }
        self.total -= n.min(self.total);
    }
}

/// The handles that callers' calls have staged in a worker's resource
/// table, by account. Half of the table is the guest's own, for the
/// handles it makes itself (its callables, hold tokens, files and
/// streams), and callers' staged handles share the other half, by the
/// rule of [`Shares`]. A call that would go past any of its limits is
/// refused as busy before anything is staged, and its room comes back as
/// calls end. A call with more callables than half of the callers' part
/// could never be staged, and is refused as invalid.
#[derive(Debug)]
pub(super) struct Staging(Shares<Account>);

impl Staging {
    /// The staging of a worker whose manifest gives it `memory_mb` MiB.
    pub(super) fn of_megabytes(memory_mb: u32) -> Self {
        let cap = resource_cap(memory_mb);
        let part = cap - cap / 2;
        Staging(Shares::of(part))
    }

    /// Takes room for `n` handles of a call of `account`, or refuses.
    fn take(&mut self, account: &Account, n: usize) -> Result<(), HostError> {
        self.0.take(account, n).map_err(|past| match past {
            Past::Never(most) => HostError::TooManyHandles(most as usize),
            Past::Room { room, .. } => HostError::Busy(format!(
                "the worker holds as many handles from callers as it takes ({room})"
            )),
            Past::Share(share) => HostError::Busy(format!(
                "this caller has as many handles staged on the worker as its share ({share})"
            )),
        })
    }

    /// Gives back the room of `n` handles of `account`.
    fn give_back(&mut self, account: &Account, n: usize) {
        self.0.give_back(account, n);
    }
}

/// The room a call's staged handles take in [`Staging`], given back when
/// the call ends or its task is dropped.
#[derive(Debug)]
pub(super) struct StagedRoom {
    staging: std::sync::Arc<std::sync::Mutex<Staging>>,
    account: Account,
    n: usize,
}

impl StagedRoom {
    /// Takes room for `n` handles of a call of `account`, or refuses with
    /// [`HostError::Busy`].
    pub(super) fn take(
        staging: &std::sync::Arc<std::sync::Mutex<Staging>>,
        account: Account,
        n: usize,
    ) -> Result<Self, HostError> {
        staging.lock().expect("staging lock").take(&account, n)?;
        Ok(StagedRoom {
            staging: staging.clone(),
            account,
            n,
        })
    }
}

impl Drop for StagedRoom {
    fn drop(&mut self) {
        if let Ok(mut s) = self.staging.lock() {
            s.give_back(&self.account, self.n);
        }
    }
}

/// The bytes a table element takes in wasmtime, a pointer's worth, which a
/// worker's budget counts for each element of each table.
const TABLE_ELEMENT: usize = std::mem::size_of::<usize>();

/// What a worker's store may hold in total. It is the memory its manifest
/// gives the worker (`[limits] memory-mb`), counted over every linear memory
/// and every table of every core instance in the store, and the caps on
/// instances, memories and tables above. The store's resource table is
/// bounded apart ([`resource_table`]). wasmtime's own `StoreLimits`
/// limits each memory alone, so several memories or core instances could
/// together take many times the manifest's memory.
///
/// A store only ever grows, and the instance it serves is dropped with it,
/// so the budget only counts what was granted. A growth that the system
/// refuses after it was allowed, as a job object's limit does, is given
/// back, so a refused growth never shrinks the budget for good. Any other
/// failure of a growth stays counted, which errs toward refusing.
#[derive(Debug)]
pub(super) struct Budget {
    left: usize,
    /// What the last growth allowed took, which a refusal by the system
    /// gives back.
    pending: usize,
}

impl Budget {
    /// A budget of `bytes` for one worker's store.
    pub(super) fn new(bytes: usize) -> Self {
        Budget {
            left: bytes,
            pending: 0,
        }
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
                self.pending = bytes;
                true
            }
            None => false,
        }
    }

    /// Gives back what the last growth took if the system refused it, which
    /// it does only after the growth was allowed. A growth that failed
    /// before it was asked for, past its type's limits, gives back nothing,
    /// and what a growth that succeeded took is never given back.
    fn refused(&mut self, error: &wasmtime::Error) {
        let pending = std::mem::take(&mut self.pending);
        if by_the_system(error) {
            self.left = self.left.saturating_add(pending);
        }
    }
}

/// Whether `error` is the system's refusal of memory, as wasmtime 51 gives
/// it after a growth was allowed. On Windows that is an `io::Error` from
/// `VirtualAlloc`, on Unix the `rustix` error of `mmap` or `mprotect`, and
/// for a table's elements an allocation that failed. Every other failure
/// of a growth is a bare message of wasmtime's own.
fn by_the_system(error: &wasmtime::Error) -> bool {
    #[cfg(unix)]
    if error.is::<rustix::io::Errno>() {
        return true;
    }
    error.is::<std::io::Error>() || error.is::<wasmtime::OutOfMemory>()
}

impl wasmtime::ResourceLimiter for Budget {
    fn memory_growing(
        &mut self,
        current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        self.pending = 0;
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
        self.pending = 0;
        if maximum.is_some_and(|m| desired > m) {
            return Ok(false);
        }
        let elements = desired.saturating_sub(current);
        Ok(self.take(elements.saturating_mul(TABLE_ELEMENT)))
    }

    fn memory_grow_failed(&mut self, error: wasmtime::Error) -> wasmtime::Result<()> {
        self.refused(&error);
        Ok(())
    }

    fn table_grow_failed(&mut self, error: wasmtime::Error) -> wasmtime::Result<()> {
        self.refused(&error);
        Ok(())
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

/// `d`, rounded down to a multiple of [`CLOCK_STEP`]. Every time that
/// reaches a guest goes through it, file times included.
pub(crate) fn coarse(d: Duration) -> Duration {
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
