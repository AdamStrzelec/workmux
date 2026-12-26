//! Ends the processes of a finding.

use std::time::Duration;

use anyhow::Result;

use super::Process;
use super::policy::Finding;

const TERM_WAIT: Duration = Duration::from_secs(10);

/// Ask the finding's processes to exit and kill the ones that do not. Returns
/// `false` when the main process was already gone.
///
/// `processes` is the scan the finding comes from. A process whose start time
/// no longer matches it is left alone.
pub fn close(finding: &Finding, processes: &[Process]) -> Result<bool> {
    close_tree(
        finding.pid,
        &finding.started,
        &finding.pids,
        processes,
        TERM_WAIT,
    )
}

/// The same for the process `pid` and the ones in `pids`. They are killed when
/// they still run after `term_wait`.
#[cfg(target_os = "linux")]
pub fn close_tree(
    pid: u32,
    started: &str,
    pids: &[u32],
    processes: &[Process],
    term_wait: Duration,
) -> Result<bool> {
    linux::close_tree(pid, started, pids, processes, term_wait)
}

#[cfg(not(target_os = "linux"))]
pub fn close_tree(
    _pid: u32,
    _started: &str,
    _pids: &[u32],
    _processes: &[Process],
    _term_wait: Duration,
) -> Result<bool> {
    anyhow::bail!("workmux cleanup supports only Linux for now")
}

#[cfg(target_os = "linux")]
mod linux {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::time::{Duration, Instant};

    use anyhow::{Context, Result, bail};

    use super::super::{Process, system};

    const KILL_WAIT: Duration = Duration::from_secs(3);

    /// A process that cannot turn into another one when its PID is reused.
    struct Handle {
        pid: u32,
        fd: OwnedFd,
    }

    pub fn close_tree(
        main_pid: u32,
        started: &str,
        pids: &[u32],
        processes: &[Process],
        term_wait: Duration,
    ) -> Result<bool> {
        let Some(main) = open(main_pid, started)? else {
            return Ok(false);
        };
        let mut handles = vec![main];
        for pid in pids.iter().filter(|pid| **pid != main_pid) {
            if let Some(process) = processes.iter().find(|p| p.pid == *pid)
                && let Some(handle) = open(*pid, &process.started)?
            {
                handles.push(handle);
            }
        }

        for (signal, wait) in [(libc::SIGTERM, term_wait), (libc::SIGKILL, KILL_WAIT)] {
            for handle in &handles {
                send(handle, signal)?;
            }
            wait_for_exit(&mut handles, wait);
            if handles.is_empty() {
                return Ok(true);
            }
        }
        let pids: Vec<String> = handles.iter().map(|h| h.pid.to_string()).collect();
        bail!("still running after SIGKILL: {}", pids.join(", "))
    }

    /// `None` when the process is gone or its PID belongs to another one.
    fn open(pid: u32, started: &str) -> Result<Option<Handle>> {
        let raw = libc::pid_t::try_from(pid)?;
        // SAFETY: pidfd_open takes two integers and returns a new descriptor.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, raw, 0) };
        if fd < 0 {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::ESRCH) {
                return Ok(None);
            }
            return Err(error).with_context(|| format!("cannot open process {pid}"));
        }
        // SAFETY: `fd` was just returned by the kernel and is owned by nobody.
        let fd = unsafe { OwnedFd::from_raw_fd(libc::c_int::try_from(fd)?) };
        // Checked after opening: from here on the descriptor means this process.
        Ok((system::started(pid).as_deref() == Some(started)).then_some(Handle { pid, fd }))
    }

    fn send(handle: &Handle, signal: libc::c_int) -> Result<()> {
        // SAFETY: the descriptor is open and a null siginfo is allowed.
        let status = unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                handle.fd.as_raw_fd(),
                signal,
                std::ptr::null::<libc::siginfo_t>(),
                0,
            )
        };
        if status < 0 {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::ESRCH) {
                return Err(error).with_context(|| format!("cannot signal process {}", handle.pid));
            }
        }
        Ok(())
    }

    /// Drop the handles of processes that exit within `wait`.
    fn wait_for_exit(handles: &mut Vec<Handle>, wait: Duration) {
        let deadline = Instant::now() + wait;
        while !handles.is_empty() {
            let left = deadline.saturating_duration_since(Instant::now());
            let mut fds: Vec<libc::pollfd> = handles
                .iter()
                .map(|handle| libc::pollfd {
                    fd: handle.fd.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                })
                .collect();
            let timeout = libc::c_int::try_from(left.as_millis()).unwrap_or(libc::c_int::MAX);
            // SAFETY: `fds` is a valid array of its own length.
            unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) };
            // A process descriptor becomes readable when the process exits.
            let mut exited = fds.iter().map(|fd| fd.revents != 0);
            handles.retain(|_| !exited.next().unwrap_or(false));
            if left.is_zero() {
                break;
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::super::super::policy::{Finding, Verdict, test_finding};
        use super::super::close;
        use super::*;
        use std::process::{Child, Command, Stdio};

        /// Start `script`, wait for it to print a line, and describe it.
        fn start(script: &str) -> (Child, Finding, Vec<Process>) {
            use std::io::{BufRead, BufReader};
            let mut child = Command::new("bash")
                .args(["-c", script])
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let mut line = String::new();
            BufReader::new(child.stdout.take().unwrap())
                .read_line(&mut line)
                .unwrap();
            let processes = system::processes().unwrap();
            let mut finding = test_finding(Verdict::Close, child.id());
            finding.started = system::started(child.id()).unwrap();
            finding.pids = processes
                .iter()
                .filter(|p| p.pid == child.id() || p.parent == child.id())
                .map(|p| p.pid)
                .collect();
            (child, finding, processes)
        }

        #[test]
        fn closes_the_process_and_its_children() {
            let (mut child, finding, processes) = start("sleep 60 & echo ready; wait");
            assert_eq!(finding.pids.len(), 2);

            assert!(close(&finding, &processes).unwrap());

            child.wait().unwrap();
            assert!(
                finding
                    .pids
                    .iter()
                    .all(|pid| system::started(*pid).is_none())
            );
        }

        #[test]
        fn leaves_a_process_with_another_start_time_alone() {
            let (mut child, mut finding, processes) = start("echo ready; sleep 60; true");
            finding.started = "0".into();

            assert!(!close(&finding, &processes).unwrap());

            assert!(child.try_wait().unwrap().is_none());
            child.kill().unwrap();
            child.wait().unwrap();
        }

        #[test]
        fn waiting_ends_for_a_process_that_ignores_the_signal() {
            let (mut child, finding, _) =
                start("trap '' TERM; echo ready; while :; do sleep 1; done");
            let handle = open(finding.pid, &finding.started).unwrap().unwrap();
            let mut handles = vec![handle];
            send(&handles[0], libc::SIGTERM).unwrap();
            wait_for_exit(&mut handles, Duration::from_millis(200));
            assert_eq!(handles.len(), 1);

            send(&handles[0], libc::SIGKILL).unwrap();
            wait_for_exit(&mut handles, KILL_WAIT);
            assert!(handles.is_empty());
            child.wait().unwrap();
        }

        #[test]
        fn exited_process_is_reported_as_gone() {
            let (mut child, finding, processes) = start("echo ready; sleep 60; true");
            child.kill().unwrap();
            child.wait().unwrap();
            assert!(!close(&finding, &processes).unwrap());
        }
    }
}
