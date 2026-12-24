// SPDX-License-Identifier: GPL-3.0-or-later

//! The checker's process: a group of its own, so that nothing it starts
//! outlives its run. What leaves the group (`setsid`) is not held.

use std::os::unix::process::CommandExt as _;
use std::process::{Command, Stdio};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use rustix::process::{kill_process_group, test_kill_process_group, waitid, Pid, Signal, WaitId, WaitIdOptions};

const POLL: Duration = Duration::from_millis(20);
/// How long an ended group is waited for.
const GONE: Duration = Duration::from_secs(5);

#[derive(Default)]
struct Slot {
    group: Option<Pid>,
    cancelled: bool,
}

/// One run, for whoever may have to end it.
#[derive(Default)]
pub(super) struct Job(Mutex<Slot>);

impl Job {
    fn slot(&self) -> MutexGuard<'_, Slot> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Ends all of it now, or keeps it from starting.
    pub(super) fn cancel(&self) {
        let mut s = self.slot();
        s.cancelled = true;
        if let Some(g) = s.group {
            let _ = kill_process_group(g, Signal::KILL);
        }
    }

    /// Runs `cmd` with its output closed and the environment as the wake
    /// command gets it, less the wake's own names; how it ended.
    pub(super) fn run(&self, cmd: &str, timeout: Duration) -> String {
        let mut child = {
            let mut s = self.slot();
            if s.cancelled {
                return "cancelled".to_string();
            }
            let mut sh = Command::new("sh");
            sh.arg("-c").arg(cmd).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).process_group(0);
            match sh.spawn() {
                Ok(child) => {
                    s.group = Some(Pid::from_child(&child));
                    child
                }
                Err(e) => return format!("error: {e}"),
            }
        };
        let group = Pid::from_child(&child);
        let deadline = Instant::now() + timeout;
        let look = WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT;
        let ended = loop {
            match waitid(WaitId::Pid(group), look) {
                Ok(None) if Instant::now() < deadline => std::thread::sleep(POLL),
                Ok(None) => break false,
                Ok(Some(_)) | Err(_) => break true,
            }
        };
        {
            // the number is the group's own until the shell is reaped
            let mut s = self.slot();
            let _ = kill_process_group(group, Signal::KILL);
            s.group = None;
        }
        let status = child.wait();
        let until = Instant::now() + GONE;
        while test_kill_process_group(group).is_ok() && Instant::now() < until {
            std::thread::sleep(POLL);
        }
        match status {
            _ if !ended => "timeout".to_string(),
            Ok(s) => s.code().map_or_else(|| "exit signal".to_string(), |c| format!("exit {c}")),
            Err(e) => format!("error: {e}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_timeout_ends_what_the_command_started() {
        let tmp = tempfile::tempdir().expect("tmp");
        let file = tmp.path().join("pid");
        let cmd = format!("sleep 60 & echo $! > {}; wait", file.display());
        let since = Instant::now();
        assert_eq!(Job::default().run(&cmd, Duration::from_millis(500)), "timeout");
        assert!(since.elapsed() < Duration::from_secs(10));
        let pid = std::fs::read_to_string(&file).expect("it began");
        let stat = std::fs::read_to_string(format!("/proc/{}/stat", pid.trim())).unwrap_or_default();
        assert!(stat.is_empty() || stat.contains(") Z "), "{stat}");
    }

    #[test]
    fn one_cancelled_before_it_began_never_runs() {
        let job = Job::default();
        job.cancel();
        assert_eq!(job.run("true", Duration::from_secs(1)), "cancelled");
        assert_eq!(Job::default().run("exit 3", Duration::from_secs(5)), "exit 3");
    }
}
