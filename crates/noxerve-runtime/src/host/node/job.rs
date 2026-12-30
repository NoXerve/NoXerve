//! What this process's live leases hold, and the layer of the system that
//! holds the process to it, a job object on Windows. Its limit is the
//! operator's allowance for the state of the process that does not grow
//! with its workers, beside what the process's leases hold, which count
//! what the host commits of its own for each worker. The leases decide,
//! and the job only enforces what they grant. Its limit rises as a lease is
//! taken, before its worker runs, and falls as a lease is dropped, once its
//! worker's store is gone.

use std::sync::{Mutex, MutexGuard, PoisonError};

#[cfg(windows)]
use noxerve_net::ProcessJob as Job;

use super::super::HostError;
use super::invalid;

/// This process's part of the node's memory.
struct Process {
    /// What its live leases hold, in MiB.
    held: u64,
    /// The job that holds it, with the operator's allowance in MiB.
    job: Option<(Job, u64)>,
}

/// The job is the process's, so what its leases hold is counted once for
/// the process, by every host in it.
static PROCESS: Mutex<Process> = Mutex::new(Process { held: 0, job: None });

fn process() -> MutexGuard<'static, Process> {
    PROCESS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Job objects are Windows's, so elsewhere none is ever made.
#[cfg(not(windows))]
enum Job {}

#[cfg(not(windows))]
impl Job {
    fn join(_bytes: u64) -> std::io::Result<Self> {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "job objects are Windows's, and this system has none",
        ))
    }

    fn set_limit(&self, _bytes: u64) -> std::io::Result<()> {
        match *self {}
    }
}

/// The limit of a process whose live leases hold `held` MiB, beside the
/// operator's allowance of `allowance` MiB, in bytes. It is the one rule of
/// the layer on every system, what the leases grant and the allowance.
/// Linux's cgroup holds the node's processes to the most that rule gives
/// over the node, the cap with the operator's allowance.
fn limit(allowance: u64, held: u64) -> u64 {
    allowance.saturating_add(held).saturating_mul(1 << 20)
}

/// Puts this process in a job object whose limit is `allowance` MiB beside
/// what its live leases hold. A process is put in one, and a later call
/// with another allowance is refused.
pub(super) fn join(allowance: u64) -> Result<(), HostError> {
    let mut process = process();
    match &process.job {
        Some((_, given)) if *given == allowance => return Ok(()),
        Some((_, given)) => {
            return Err(invalid(format!(
                "this process's job allows {given} MiB beside its leases, and was given \
                 {allowance} MiB; an allowance is given once"
            )));
        }
        None => {}
    }
    let job = Job::join(limit(allowance, process.held))?;
    process.job = Some((job, allowance));
    Ok(())
}

/// Counts `mb` MiB more that this process's leases hold, and raises its
/// job's limit to match, or refuses and counts nothing if the system does
/// not raise it.
pub(super) fn took(mb: u64) -> Result<(), HostError> {
    let mut process = process();
    let held = process.held.saturating_add(mb);
    #[cfg(test)]
    if REFUSE.replace(false) {
        return Err(invalid("the test refused to raise the limit".into()));
    }
    if let Some((job, allowance)) = &process.job {
        job.set_limit(limit(*allowance, held))?;
    }
    process.held = held;
    Ok(())
}

#[cfg(test)]
thread_local! {
    /// Whether the next raise on this thread fails, as the system's would,
    /// for a test of what a refused start leaves.
    static REFUSE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Has the next raise of the limit on this thread fail.
#[cfg(test)]
pub(super) fn refuse_next() {
    REFUSE.set(true);
}

/// What this process's live leases hold, in MiB.
#[cfg(all(test, windows))]
pub(super) fn held() -> u64 {
    process().held
}

/// Counts `mb` MiB fewer that this process's leases hold, and lowers its
/// job's limit to match. If the system does not lower it, the limit stays
/// above what the leases grant, and the leases still hold the cap.
pub(super) fn freed(mb: u64) {
    let mut process = process();
    process.held = process.held.saturating_sub(mb);
    if let Some((job, allowance)) = &process.job {
        let _ = job.set_limit(limit(*allowance, process.held));
    }
}

/// The limit of this process's job, in bytes, if it is in one.
#[cfg(all(test, windows))]
pub(super) fn limit_now() -> Option<u64> {
    let process = process();
    process.job.as_ref().map(|(job, _)| job.limit().unwrap())
}

/// What this process commits now, in bytes, which counts against its job.
#[cfg(all(test, windows))]
pub(super) fn committed() -> u64 {
    Job::committed().unwrap()
}

/// Sets the limit of this process's job to `bytes`, whatever its leases
/// hold, for a test of what the system does with it.
#[cfg(all(test, windows))]
pub(super) fn set_raw(bytes: u64) -> std::io::Result<()> {
    let process = process();
    match &process.job {
        Some((job, _)) => job.set_limit(bytes),
        None => Ok(()),
    }
}
