//! A job object of Windows that holds this process, with a limit on the
//! memory that the processes in it commit together. The limit is the
//! caller's to set and to change. A commit past it fails, and the system
//! ends no process for it. The calls into the job object API are this
//! crate's `unsafe` code, behind a safe type.

use std::io;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_JOB_MEMORY,
    JOBOBJECT_BASIC_LIMIT_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
};
use windows_sys::Win32::System::ProcessStatus::{
    K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

/// A job object without a name, which holds this process and limits what
/// its processes commit together. Processes that this one starts are in it
/// too. Dropped, the handle closes, and the process stays in the job, at
/// its last limit, until it ends.
#[derive(Debug)]
pub struct ProcessJob(HANDLE);

// SAFETY: a handle of a job object may be used from any thread, and the
// calls on it are the system's, which order them.
unsafe impl Send for ProcessJob {}
// SAFETY: as above; no call through `&ProcessJob` touches memory of its own.
unsafe impl Sync for ProcessJob {}

impl Drop for ProcessJob {
    fn drop(&mut self) {
        // SAFETY: the handle was opened by this process and is closed once.
        unsafe { CloseHandle(self.0) };
    }
}

fn check(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

impl ProcessJob {
    /// Puts this process in a new job object whose limit is `bytes`, set
    /// before the process is in it. The job nests in any job the process
    /// is in already, and the tightest limit holds; a job that refuses
    /// nested ones refuses this.
    pub fn join(bytes: u64) -> io::Result<Self> {
        // SAFETY: no attributes and no name, so the job is a new one that
        // only this handle reaches.
        let handle = unsafe { CreateJobObjectW(null(), null()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        let job = ProcessJob(handle);
        job.set_limit(bytes)?;
        // SAFETY: the job's handle is open, and the process pseudo-handle
        // needs no closing.
        check(unsafe { AssignProcessToJobObject(job.0, GetCurrentProcess()) }).map_err(|e| {
            io::Error::new(
                e.kind(),
                format!(
                    "this process could not be put in a job object of its own, which a job it \
                     is in already may refuse: {e}"
                ),
            )
        })?;
        Ok(job)
    }

    /// Sets the limit on what the job's processes commit together to
    /// `bytes`, or to the most the system takes.
    pub fn set_limit(&self, bytes: u64) -> io::Result<()> {
        let info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION {
            BasicLimitInformation: JOBOBJECT_BASIC_LIMIT_INFORMATION {
                LimitFlags: JOB_OBJECT_LIMIT_JOB_MEMORY,
                ..Default::default()
            },
            JobMemoryLimit: usize::try_from(bytes).unwrap_or(usize::MAX),
            ..Default::default()
        };
        // SAFETY: `info` is the structure the class names, with its size.
        check(unsafe {
            SetInformationJobObject(
                self.0,
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        })
    }

    /// The limit on what the job's processes commit together, in bytes.
    pub fn limit(&self) -> io::Result<u64> {
        Ok(self.info()?.JobMemoryLimit as u64)
    }

    /// What this process commits now, in bytes, which counts against its
    /// job.
    pub fn committed() -> io::Result<u64> {
        let mut counters = PROCESS_MEMORY_COUNTERS_EX::default();
        let size = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
        // SAFETY: the extended counters are given with their own size,
        // which the call reads to know which structure it fills, and the
        // process pseudo-handle needs no closing.
        check(unsafe {
            K32GetProcessMemoryInfo(
                GetCurrentProcess(),
                (&raw mut counters).cast::<PROCESS_MEMORY_COUNTERS>(),
                size,
            )
        })?;
        Ok(counters.PrivateUsage as u64)
    }

    fn info(&self) -> io::Result<JOBOBJECT_EXTENDED_LIMIT_INFORMATION> {
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        // SAFETY: `info` is the structure the class names, with its size,
        // and the length written back is not asked for.
        check(unsafe {
            QueryInformationJobObject(
                self.0,
                JobObjectExtendedLimitInformation,
                (&raw mut info).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                null_mut(),
            )
        })?;
        Ok(info)
    }
}
