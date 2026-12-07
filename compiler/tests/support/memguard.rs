//! Memory-budget guard for heavy integration tests (v0.5 M23D fifth slice).
//!
//! Project rule: no test may drain the machine. Heavy bootstrap builds must
//! leave at least 20% of physical memory for the system, and every child
//! process tree is hard-capped at the remaining budget so a runaway allocation
//! fails with an ordinary process error instead of taking the host down.
//!
//! * `budget_for(need_mb, label)` returns the usable budget in MiB, or `None`
//!   after printing an explicit skip line when the machine cannot host the
//!   requested peak without breaking the reserve.
//! * `output_limited(command, cap_mb)` runs a command with that cap
//!   (Windows: Job Object `ProcessMemoryLimit`/`JobMemoryLimit`; Linux:
//!   `RLIMIT_AS` via `pre_exec`).
//!
//! The guard is best-effort about pre-existing load: it measures *available*
//! physical memory at call time. Callers must still serialise heavy builds.

use std::io;
use std::process::{Command, Output};

/// Physical memory that must stay available to the system.
pub const SYSTEM_RESERVE_PERCENT: u64 = 20;

pub fn total_memory_mb() -> Option<u64> {
    platform::total_memory_mb()
}

pub fn available_memory_mb() -> Option<u64> {
    platform::available_memory_mb()
}

/// Usable test budget in MiB: available memory minus the reserve.
pub fn memory_budget_mb() -> Option<u64> {
    let total = total_memory_mb()?;
    let available = available_memory_mb()?;
    let reserve = total.saturating_mul(SYSTEM_RESERVE_PERCENT) / 100;
    let budget = available.saturating_sub(reserve);
    if budget == 0 {
        None
    } else {
        Some(budget)
    }
}

/// Budget for a build that needs roughly `need_mb`. Returns `None` and prints
/// a skip line when the machine cannot provide it while keeping the reserve.
#[allow(dead_code)]
pub fn budget_for(need_mb: u64, label: &str) -> Option<u64> {
    let budget = memory_budget_mb()?;
    if budget < need_mb {
        eprintln!(
            "skipped {label}: usable memory budget {budget} MiB below required {need_mb} MiB \
             (system reserve {}%)",
            SYSTEM_RESERVE_PERCENT
        );
        return None;
    }
    Some(budget)
}

/// Run a command under a hard memory cap (MiB) on the whole process tree.
pub fn output_limited(command: &mut Command, cap_mb: u64) -> io::Result<Output> {
    platform::output_limited(command, cap_mb)
}

#[cfg(windows)]
mod platform {
    use std::ffi::c_void;
    use std::io;
    use std::os::windows::io::AsRawHandle;
    use std::process::{Command, Output, Stdio};

    #[repr(C)]
    struct MemoryStatusEx {
        length: u32,
        memory_load: u32,
        total_phys: u64,
        avail_phys: u64,
        total_page_file: u64,
        avail_page_file: u64,
        total_virtual: u64,
        avail_virtual: u64,
        avail_extended_virtual: u64,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GlobalMemoryStatusEx(status: *mut MemoryStatusEx) -> i32;
        fn CreateJobObjectW(attributes: *mut c_void, name: *const u16) -> *mut c_void;
        fn SetInformationJobObject(
            job: *mut c_void,
            class: u32,
            info: *const c_void,
            length: u32,
        ) -> i32;
        fn AssignProcessToJobObject(job: *mut c_void, process: *mut c_void) -> i32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }

    #[repr(C)]
    struct IoCounters {
        read_operations: u64,
        write_operations: u64,
        other_operations: u64,
        read_bytes: u64,
        write_bytes: u64,
        other_bytes: u64,
    }

    /// `JOBOBJECT_EXTENDED_LIMIT_INFORMATION` on x64 (144 bytes).
    #[repr(C)]
    struct JobExtendedLimit {
        per_process_time: i64,
        per_job_time: i64,
        limit_flags: u32,
        minimum_working_set: usize,
        maximum_working_set: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
        io_counters: IoCounters,
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory: usize,
        peak_job_memory: usize,
    }

    const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION: u32 = 9;
    const JOB_OBJECT_LIMIT_PROCESS_MEMORY: u32 = 0x100;
    const JOB_OBJECT_LIMIT_JOB_MEMORY: u32 = 0x200;

    fn status() -> Option<MemoryStatusEx> {
        let mut status = MemoryStatusEx {
            length: std::mem::size_of::<MemoryStatusEx>() as u32,
            memory_load: 0,
            total_phys: 0,
            avail_phys: 0,
            total_page_file: 0,
            avail_page_file: 0,
            total_virtual: 0,
            avail_virtual: 0,
            avail_extended_virtual: 0,
        };
        // SAFETY: `status` is a valid, correctly sized out-parameter.
        let ok = unsafe { GlobalMemoryStatusEx(&mut status) };
        if ok == 0 {
            None
        } else {
            Some(status)
        }
    }

    pub fn total_memory_mb() -> Option<u64> {
        status().map(|s| s.total_phys / (1024 * 1024))
    }

    pub fn available_memory_mb() -> Option<u64> {
        status().map(|s| s.avail_phys / (1024 * 1024))
    }

    pub fn output_limited(command: &mut Command, cap_mb: u64) -> io::Result<Output> {
        let cap = cap_mb.saturating_mul(1024 * 1024);
        // SAFETY: all handles are created and closed within this function; the
        // job is kept alive until the child has exited.
        unsafe {
            let job = CreateJobObjectW(std::ptr::null_mut(), std::ptr::null());
            if job.is_null() {
                return command.output();
            }
            let limit = JobExtendedLimit {
                per_process_time: 0,
                per_job_time: 0,
                limit_flags: JOB_OBJECT_LIMIT_PROCESS_MEMORY | JOB_OBJECT_LIMIT_JOB_MEMORY,
                minimum_working_set: 0,
                maximum_working_set: 0,
                active_process_limit: 0,
                affinity: 0,
                priority_class: 0,
                scheduling_class: 0,
                io_counters: IoCounters {
                    read_operations: 0,
                    write_operations: 0,
                    other_operations: 0,
                    read_bytes: 0,
                    write_bytes: 0,
                    other_bytes: 0,
                },
                process_memory_limit: cap as usize,
                job_memory_limit: cap as usize,
                peak_process_memory: 0,
                peak_job_memory: 0,
            };
            let configured = SetInformationJobObject(
                job,
                JOB_OBJECT_EXTENDED_LIMIT_INFORMATION,
                &limit as *const JobExtendedLimit as *const c_void,
                std::mem::size_of::<JobExtendedLimit>() as u32,
            ) != 0;
            command.stdout(Stdio::piped()).stderr(Stdio::piped());
            let child = command.spawn()?;
            // Assign after spawn: the compiler allocates its first large
            // buffers well after process start, so the cap still covers the
            // heavy phases and every descendant (`tess-link`).
            if configured {
                AssignProcessToJobObject(job, child.as_raw_handle() as *mut c_void);
            }
            let result = child.wait_with_output();
            CloseHandle(job);
            result
        }
    }
}

#[cfg(unix)]
mod platform {
    use std::io;
    use std::process::{Command, Output};

    #[cfg(target_os = "linux")]
    #[repr(C)]
    struct Rlimit {
        current: u64,
        maximum: u64,
    }

    #[cfg(target_os = "linux")]
    extern "C" {
        fn setrlimit(resource: i32, limit: *const Rlimit) -> i32;
    }

    #[cfg(target_os = "linux")]
    const RLIMIT_AS: i32 = 9;

    pub fn total_memory_mb() -> Option<u64> {
        meminfo_kb("MemTotal:")
    }

    pub fn available_memory_mb() -> Option<u64> {
        meminfo_kb("MemAvailable:").or_else(|| {
            // Older kernels: approximate with free + reclaimable caches.
            let free = meminfo_kb("MemFree:")?;
            let cached = meminfo_kb("Cached:").unwrap_or(0);
            let buffers = meminfo_kb("Buffers:").unwrap_or(0);
            Some(free + cached + buffers)
        })
    }

    fn meminfo_kb(key: &str) -> Option<u64> {
        #[cfg(target_os = "linux")]
        {
            let text = std::fs::read_to_string("/proc/meminfo").ok()?;
            for line in text.lines() {
                if let Some(rest) = line.strip_prefix(key) {
                    let kb: u64 = rest.split_whitespace().next()?.parse().ok()?;
                    return Some(kb / 1024);
                }
            }
            None
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = key;
            None
        }
    }

    pub fn output_limited(command: &mut Command, cap_mb: u64) -> io::Result<Output> {
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::process::CommandExt;
            let cap = cap_mb.saturating_mul(1024 * 1024);
            // SAFETY: the closure only calls `setrlimit`, which is
            // async-signal-safe, before `exec`.
            unsafe {
                command.pre_exec(move || {
                    let limit = Rlimit {
                        current: cap,
                        maximum: cap,
                    };
                    setrlimit(RLIMIT_AS, &limit);
                    Ok(())
                });
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = cap_mb;
        }
        command.output()
    }
}
