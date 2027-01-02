//! Cross-platform Unix process helpers.
//!
//! Centralizes non-reaping `waitid(..., WEXITED | WNOHANG | WNOWAIT)` polling so
//! all process-group termination paths share one implementation that compiles on
//! macOS as well as Linux/BSD targets (unlike `nix 0.29`'s `nix::sys::wait::waitid`,
//! which is gated out on `target_os = "macos"`).

/// Result of a non-reaping `waitid(..., WEXITED | WNOHANG | WNOWAIT)` poll.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChildWaitState {
    /// The child is still running (or `waitid` was interrupted by `EINTR`).
    StillAlive,
    /// The child has exited and remains unreaped so `wait()` / `try_wait()` can
    /// still collect its exit status and its PID/PGID cannot be reused yet.
    Exited,
    /// The child does not exist, was already reaped, or cannot be waited on.
    Gone,
}

/// Polls whether `pid_raw` has exited without reaping it (`WNOWAIT`).
///
/// Keeping an exited leader unreaped prevents the OS from reusing its PID/PGID
/// before the caller sends `SIGKILL` to `-pgid`, and lets `child.wait()` /
/// `child.try_wait()` collect the exit status afterwards.
///
/// Uses `rustix::process::waitid`, which calls `libc::waitid` on macOS/BSD and
/// the `waitid` syscall on Linux without requiring `unsafe` code here.
pub fn poll_child_exited_nowait(pid_raw: i32) -> ChildWaitState {
    use rustix::io::Errno;
    use rustix::process::{Pid, WaitId, WaitIdOptions, waitid};

    if pid_raw <= 0 {
        return ChildWaitState::Gone;
    }

    let Some(pid) = Pid::from_raw(pid_raw) else {
        return ChildWaitState::Gone;
    };

    match waitid(
        WaitId::Pid(pid),
        WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT,
    ) {
        Ok(None) => ChildWaitState::StillAlive,
        Ok(Some(_)) => ChildWaitState::Exited,
        Err(Errno::INTR) => ChildWaitState::StillAlive,
        Err(_) => ChildWaitState::Gone,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    use std::thread;
    use std::time::{Duration, Instant};

    #[test]
    fn poll_reports_still_alive_for_running_child() {
        let mut child = Command::new("sleep")
            .arg("5")
            .spawn()
            .expect("spawn sleep child");
        let pid = i32::try_from(child.id()).expect("child pid fits in i32");

        let state = poll_child_exited_nowait(pid);
        assert_eq!(state, ChildWaitState::StillAlive);

        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn poll_reports_exited_without_reaping_child() {
        let mut child = Command::new("true").spawn().expect("spawn true child");
        let pid = i32::try_from(child.id()).expect("child pid fits in i32");

        let deadline = Instant::now() + Duration::from_secs(2);
        let state = loop {
            let current = poll_child_exited_nowait(pid);
            if current != ChildWaitState::StillAlive || Instant::now() >= deadline {
                break current;
            }
            thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(state, ChildWaitState::Exited);

        // Repeated probes remain Exited because WNOWAIT does not reap.
        assert_eq!(poll_child_exited_nowait(pid), ChildWaitState::Exited);

        // Child exit status must still be collectible via try_wait().
        let status = child
            .try_wait()
            .expect("try_wait succeeds")
            .expect("unreaped child status is still available");
        assert!(status.success());

        // Once reaped, waitid reports Gone.
        assert_eq!(poll_child_exited_nowait(pid), ChildWaitState::Gone);
    }

    #[test]
    fn poll_reports_gone_for_invalid_or_nonexistent_pid() {
        assert_eq!(poll_child_exited_nowait(0), ChildWaitState::Gone);
        assert_eq!(poll_child_exited_nowait(-1), ChildWaitState::Gone);
        assert_eq!(poll_child_exited_nowait(i32::MAX), ChildWaitState::Gone);
    }
}
