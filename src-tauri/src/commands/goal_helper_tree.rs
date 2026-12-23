//! Confine the temporary Goal server and its launcher to one lifetime.
use std::io;
use std::time::Duration;
use tokio::process::{Child, Command};

pub(super) use platform::Tree;

pub(super) const EXIT_WARNING: &str =
    "Could not confirm Codex app server exit. Check the process before reopening Desktop.";

#[cfg(test)]
pub(super) static HELPER_TEST: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub(super) async fn spawn(command: &mut Command) -> io::Result<(Child, Tree)> {
    #[cfg(unix)]
    let servers = platform::servers().await?;
    platform::spawn(
        command,
        #[cfg(unix)]
        servers,
    )
}

pub(super) async fn finish(child: &mut Child, tree: &Tree) -> Result<(), String> {
    let cleanup = async {
        if tree.active()? {
            tree.terminate()?;
        }
        child.wait().await?;
        while tree.active()? {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        #[cfg(unix)]
        if !platform::servers().await?.is_subset(&tree.servers) {
            return Err(io::Error::other("Another app-server is still running"));
        }
        Ok::<_, io::Error>(())
    };
    match tokio::time::timeout(Duration::from_secs(5), cleanup).await {
        Ok(Ok(())) => Ok(()),
        _ => Err(EXIT_WARNING.into()),
    }
}

#[cfg(unix)]
mod platform {
    use super::*;

    use std::collections::HashSet;

    pub(crate) struct Tree {
        group: libc::pid_t,
        pub(super) servers: HashSet<u32>,
    }

    // A launcher can use setsid to escape its private group. Compare full-width
    // snapshots so existing IDE servers are left alone. Never signal a PID
    // discovered here: a new server might also belong to another client.
    pub(super) async fn servers() -> io::Result<HashSet<u32>> {
        let output = tokio::time::timeout(
            Duration::from_secs(2),
            Command::new("/bin/ps")
                .args(["-axww", "-o", "uid=,pid=,command="])
                .kill_on_drop(true)
                .output(),
        )
        .await
        .map_err(|_| io::Error::other("Server scan timed out"))??;
        let invalid = || io::Error::other("Could not verify running servers");
        if !output.status.success() {
            return Err(invalid());
        }

        let uid = unsafe { libc::geteuid() };
        let mut found_self = false;
        let mut servers = HashSet::new();
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            let mut words = line.split_whitespace();
            let mut number = || {
                words
                    .next()
                    .and_then(|s| s.parse::<u32>().ok())
                    .ok_or_else(invalid)
            };
            if number()? != uid {
                continue;
            }
            let pid = number()?;
            found_self |= pid == std::process::id();
            let executable = words.next().ok_or_else(invalid)?;
            if executable == "app-server" || words.any(|word| word == "app-server") {
                servers.insert(pid);
            }
        }
        found_self.then_some(servers).ok_or_else(invalid)
    }

    pub(super) fn spawn(command: &mut Command, servers: HashSet<u32>) -> io::Result<(Child, Tree)> {
        let child = command.process_group(0).spawn()?;
        let group = child
            .id()
            .ok_or_else(|| io::Error::other("Missing helper PID"))?;
        Ok((
            child,
            Tree {
                group: group as libc::pid_t,
                servers,
            },
        ))
    }

    impl Tree {
        fn signal(&self, signal: libc::c_int) -> io::Result<bool> {
            // process_group(0) makes this child the leader of a new private group.
            if unsafe { libc::killpg(self.group, signal) } == 0 {
                return Ok(true);
            }
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::ESRCH) {
                Ok(false)
            } else {
                Err(error)
            }
        }

        pub(super) fn active(&self) -> io::Result<bool> {
            self.signal(0)
        }

        pub(super) fn terminate(&self) -> io::Result<()> {
            self.signal(libc::SIGKILL).map(|_| ())
        }
    }
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::ptr::null;
    use windows_sys::Win32::{
        Foundation::INVALID_HANDLE_VALUE,
        System::{
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD,
                THREADENTRY32,
            },
            JobObjects::*,
            Threading::{
                GetProcessIdOfThread, OpenThread, ResumeThread, CREATE_NO_WINDOW, CREATE_SUSPENDED,
                THREAD_QUERY_LIMITED_INFORMATION, THREAD_SUSPEND_RESUME,
            },
        },
    };

    pub(crate) struct Tree(OwnedHandle);

    pub(crate) fn spawn(command: &mut Command) -> io::Result<(Child, Tree)> {
        // Start suspended: a fast wrapper could otherwise spawn before job assignment.
        let job = unsafe { CreateJobObjectW(null(), null()) };
        if job.is_null() {
            return Err(io::Error::last_os_error());
        }
        let tree = Tree(unsafe { OwnedHandle::from_raw_handle(job) });
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if unsafe {
            SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of_val(&limits) as u32,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let child = command
            .creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED)
            .kill_on_drop(true)
            .spawn()?;
        let handle = child
            .raw_handle()
            .ok_or_else(|| io::Error::other("Missing helper handle"))?;
        if unsafe { AssignProcessToJobObject(job, handle) } == 0 {
            return Err(io::Error::last_os_error());
        }
        resume(
            child
                .id()
                .ok_or_else(|| io::Error::other("Missing helper PID"))?,
        )?;
        Ok((child, tree))
    }

    // Tokio exposes the process handle but not the initial thread handle.
    fn resume(pid: u32) -> io::Result<()> {
        let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
        if snapshot == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let snapshot = unsafe { OwnedHandle::from_raw_handle(snapshot) };
        let mut entry = THREADENTRY32 {
            dwSize: size_of::<THREADENTRY32>() as u32,
            ..Default::default()
        };
        let mut found = unsafe { Thread32First(snapshot.as_raw_handle(), &mut entry) };
        while found != 0 {
            if entry.th32OwnerProcessID == pid {
                let thread = unsafe {
                    OpenThread(
                        THREAD_SUSPEND_RESUME | THREAD_QUERY_LIMITED_INFORMATION,
                        0,
                        entry.th32ThreadID,
                    )
                };
                if thread.is_null() {
                    return Err(io::Error::last_os_error());
                }
                let thread = unsafe { OwnedHandle::from_raw_handle(thread) };
                if unsafe { GetProcessIdOfThread(thread.as_raw_handle()) } != pid
                    || unsafe { ResumeThread(thread.as_raw_handle()) } != 1
                {
                    return Err(io::Error::other("Could not resume helper"));
                }
                return Ok(());
            }
            found = unsafe { Thread32Next(snapshot.as_raw_handle(), &mut entry) };
        }
        Err(io::Error::other("Missing helper thread"))
    }

    impl Tree {
        pub(super) fn active(&self) -> io::Result<bool> {
            let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
            if unsafe {
                QueryInformationJobObject(
                    self.0.as_raw_handle(),
                    JobObjectBasicAccountingInformation,
                    (&raw mut info).cast(),
                    size_of_val(&info) as u32,
                    std::ptr::null_mut(),
                )
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(info.ActiveProcesses != 0)
        }

        pub(super) fn terminate(&self) -> io::Result<()> {
            if unsafe { TerminateJobObject(self.0.as_raw_handle(), 1) } == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disposable_goal_wrapper() {
        if std::env::var_os("SWITCHER_TEST_GOAL_WRAPPER").is_none() {
            return;
        }
        // Simulate a launcher which exits without waiting and leaves no open pipes.
        let _server = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("stalled_goal_helper")
            .env("SWITCHER_TEST_STALLED_HELPER", "1")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
    }

    #[tokio::test]
    async fn wrapper_exit_does_not_prove_server_exit() {
        let _guard = HELPER_TEST.lock().await;
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .arg("disposable_goal_wrapper")
            .env("SWITCHER_TEST_GOAL_WRAPPER", "1")
            .kill_on_drop(true)
            .stdout(std::process::Stdio::null());
        let (mut wrapper, tree) = spawn(&mut command).await.unwrap();
        assert!(wrapper.wait().await.unwrap().success());
        assert!(tree.active().unwrap());
        finish(&mut wrapper, &tree).await.unwrap();
        assert!(!tree.active().unwrap());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn escaped_server_blocks_reopen_without_being_signalled() {
        let _guard = HELPER_TEST.lock().await;
        let (mut wrapper, tree) = spawn(&mut Command::new("/bin/true")).await.unwrap();
        assert!(wrapper.wait().await.unwrap().success());
        assert!(!tree.active().unwrap());

        // A separate process group models the server after its wrapper has
        // exited. Retain a direct handle to reap this test process ourselves.
        let mut server = Command::new("/bin/sh")
            .args(["-c", "read line", "app-server"])
            .stdin(std::process::Stdio::piped())
            .kill_on_drop(true)
            .process_group(0)
            .spawn()
            .unwrap();
        assert!(finish(&mut wrapper, &tree).await.is_err());
        assert!(server.try_wait().unwrap().is_none());
        server.kill().await.unwrap();
    }
}
