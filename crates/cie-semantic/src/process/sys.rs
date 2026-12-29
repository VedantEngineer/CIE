//! Minimal OS-specific wrappers for subprocess hard limits and tree termination.
//!
//! This is the ONLY module in `cie-semantic` permitted to use `unsafe`.
//! Justification (ADR-0014): `pre_exec`/`setrlimit` and process-group `kill` on Unix,
//! and Job Object creation/assignment on Windows, have no safe standard-library API.
//! Every unsafe block performs a single documented FFI call with valid pointers or
//! arguments, and no Rust invariants are broken.

#![allow(unsafe_code)]

use std::process::Child;

#[cfg(unix)]
mod imp {
    use super::super::ProcessLimits;
    use std::io;
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command};

    fn limit_bytes_or_infinity(bytes: u64) -> libc::rlim_t {
        if bytes == 0 {
            libc::RLIM_INFINITY
        } else {
            bytes.min(libc::rlim_t::MAX)
        }
    }

    pub fn configure_pre_exec(cmd: &mut Command, limits: &ProcessLimits) {
        // Safe std API: puts the child in its own process group so timeout kills
        // the whole group, not just the immediate child.
        cmd.process_group(0);

        let cpu_secs = limits.cpu_seconds.min(libc::rlim_t::MAX as u64) as libc::rlim_t;
        let mem_bytes = limit_bytes_or_infinity(limits.memory_bytes);

        // SAFETY: the closure only captures Copy integers and calls `setrlimit`,
        // which is async-signal-safe (no allocation, no locks, no Rust destructors).
        unsafe {
            cmd.pre_exec(move || {
                if cpu_secs > 0 {
                    let cpu = libc::rlimit {
                        rlim_cur: cpu_secs,
                        rlim_max: cpu_secs,
                    };
                    if libc::setrlimit(libc::RLIMIT_CPU, &cpu) != 0 {
                        return Err(io::Error::last_os_error());
                    }
                }
                if mem_bytes != libc::RLIM_INFINITY {
                    let mem = libc::rlimit {
                        rlim_cur: mem_bytes,
                        rlim_max: mem_bytes,
                    };
                    if libc::setrlimit(libc::RLIMIT_AS, &mem) != 0 {
                        return Err(io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
    }

    pub struct ChildGroupGuard;

    pub fn attach_guard(_child: &Child, _limits: &ProcessLimits) -> io::Result<ChildGroupGuard> {
        Ok(ChildGroupGuard)
    }

    pub fn kill_tree(guard: &ChildGroupGuard, child: &mut Child) {
        let _ = guard;
        if let Ok(pid) = i32::try_from(child.id()) {
            // SAFETY: kill(2) with a negative pid signals the process group; a bad
            // pid simply fails harmlessly (ESRCH) and we still fall back to child.kill().
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
            }
        }
        let _ = child.kill();
    }

    pub fn cleanup_guard(_guard: ChildGroupGuard) {
        // Process groups require no explicit teardown.
    }
}

#[cfg(windows)]
mod imp {
    use super::super::ProcessLimits;
    use std::io;
    use std::os::windows::io::AsRawHandle;
    use std::process::{Child, Command};
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOB_OBJECT_LIMIT_PROCESS_MEMORY, JOB_OBJECT_LIMIT_PROCESS_TIME,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject,
    };

    pub fn configure_pre_exec(_cmd: &mut Command, _limits: &ProcessLimits) {
        // Job Objects are assigned after spawn (assign_job); nothing to do pre-exec.
    }

    pub struct ChildGroupGuard {
        handle: HANDLE,
    }

    impl Drop for ChildGroupGuard {
        fn drop(&mut self) {
            // SAFETY: `handle` is a valid Job Object handle owned by this guard
            // and is closed exactly once on drop.
            unsafe {
                CloseHandle(self.handle);
            }
        }
    }

    pub fn attach_guard(child: &Child, limits: &ProcessLimits) -> io::Result<ChildGroupGuard> {
        // SAFETY: CreateJobObjectW with null security attributes and null name
        // returns a new unnamed kernel Job Object handle (or null on failure).
        // CreateJobObjectW takes optional SECURITY_ATTRIBUTES and LPCWSTR name; null for both.
        let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        let mut flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if limits.cpu_seconds > 0 {
            flags |= JOB_OBJECT_LIMIT_PROCESS_TIME;
            // PerProcessUserTimeLimit is in 100-nanosecond units (signed i64).
            info.BasicLimitInformation.PerProcessUserTimeLimit =
                (limits.cpu_seconds.saturating_mul(10_000_000)).min(i64::MAX as u64) as i64;
        }
        if limits.memory_bytes > 0 {
            flags |= JOB_OBJECT_LIMIT_PROCESS_MEMORY;
            info.ProcessMemoryLimit = limits.memory_bytes.min(usize::MAX as u64) as usize;
        }
        info.BasicLimitInformation.LimitFlags = flags;

        // SAFETY: `info` is a properly initialized struct whose lifetime covers the call.
        let ok = unsafe {
            SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const std::ffi::c_void,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if ok == 0 {
            let err = io::Error::last_os_error();
            // SAFETY: closing the handle we just created on the error path.
            unsafe { CloseHandle(handle) };
            return Err(err);
        }

        // SAFETY: `child` owns a valid process handle and `handle` is a valid Job Object.
        let ok = unsafe { AssignProcessToJobObject(handle, child.as_raw_handle() as HANDLE) };
        if ok == 0 {
            let err = io::Error::last_os_error();
            // SAFETY: closing the handle we just created on the error path.
            unsafe { CloseHandle(handle) };
            return Err(err);
        }

        Ok(ChildGroupGuard { handle })
    }

    pub fn kill_tree(guard: &ChildGroupGuard, child: &mut Child) {
        // SAFETY: handle is a valid Job Object handle; kills all processes in it.
        unsafe {
            TerminateJobObject(guard.handle, 1);
        }
        let _ = child.kill();
    }

    pub fn cleanup_guard(guard: ChildGroupGuard) {
        drop(guard);
    }
}

pub use imp::{ChildGroupGuard, attach_guard, configure_pre_exec, kill_tree};

pub fn close_guard(guard: ChildGroupGuard) {
    imp::cleanup_guard(guard);
}

pub fn kill_tree_best_effort_unattached(child: &mut Child) {
    let _ = child.kill();
}
