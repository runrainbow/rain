//! The system calls the driver makes itself (the only module of the driver
//! allowed `unsafe` Rust): who it runs as, for its private cache and `rain
//! dev` folders; whether a process is still there, to clean up after `rain
//! dev` sessions that ended, and whether it's this user's (both were the interpreter's until it was
//! removed); and stopping a process group, for `rain mcp`'s cancelled and
//! timed-out tool calls.

#![allow(unsafe_code)]

/// The effective user id.
pub fn current_uid() -> u32 {
    // SAFETY: geteuid has no preconditions and can't fail.
    unsafe { libc::geteuid() }
}

/// Whether a process with this id exists (another user's too).
pub fn process_exists(pid: i32) -> bool {
    if pid <= 0 {
        return false;
    }
    // SAFETY: kill with signal 0 sends nothing; it only checks the id.
    let r = unsafe { libc::kill(pid, 0) };
    r == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// Whether a process with this id exists and is this user's (one this
/// process may signal): `rain mcp` asks it of the `rain dev` named in
/// `.rain/dev-api.json` before sending it the token.
pub fn process_is_ours(pid: i32) -> bool {
    if pid <= 0 {
        return false;
    }
    // SAFETY: kill with signal 0 sends nothing; it only checks the id.
    unsafe { libc::kill(pid, 0) == 0 }
}

/// Sends SIGKILL to every process in the group `pgid` (a child started
/// with `process_group(0)`, whose id is its group's). Only for a child
/// that hasn't been waited for yet, so the id can't have been reused.
pub fn kill_group(pgid: u32) {
    let Ok(pgid) = i32::try_from(pgid) else {
        return;
    };
    if pgid <= 1 {
        return;
    }
    // SAFETY: killpg has no memory preconditions; a group that's gone
    // already makes it fail with ESRCH, which is ignored.
    unsafe {
        libc::killpg(pgid, libc::SIGKILL);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn this_process_exists() {
        assert!(super::process_exists(std::process::id() as i32));
        assert!(!super::process_exists(0));
        assert!(super::process_is_ours(std::process::id() as i32));
        assert!(!super::process_is_ours(0));
        // launchd or init: there, but not this user's (unless root).
        if super::current_uid() != 0 {
            assert!(!super::process_is_ours(1));
        }
    }
}
