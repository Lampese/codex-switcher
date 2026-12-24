//! Confine the temporary Goal server and its launcher to one lifetime.
use std::io;
use std::time::Duration;
use tokio::process::{Child, Command};

pub(super) use platform::Tree;

pub(super) const EXIT_WARNING: &str =
    "Could not confirm Codex app server exit. Check the process before reopening Desktop.";

#[cfg(test)]
pub(super) static HELPER_TEST: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub(super) fn command(binary: std::path::PathBuf) -> Command {
    #[cfg(unix)]
    let binary = platform::resolve(binary, std::env::var_os("PATH"));
    Command::new(binary)
}

pub(super) async fn spawn(command: &mut Command) -> io::Result<(Child, Tree)> {
    #[cfg(unix)]
    return spawn_under(command, std::path::Path::new("/")).await;
    #[cfg(windows)]
    platform::spawn(command)
}

#[cfg(unix)]
async fn spawn_under(command: &mut Command, root: &std::path::Path) -> io::Result<(Child, Tree)> {
    let binary = std::path::Path::new(command.as_std().get_program());
    let servers = if platform::native_codex(binary, root) {
        None
    } else {
        Some(platform::servers().await?)
    };
    platform::spawn(command, servers)
}

#[cfg(unix)]
pub(super) fn possible_wrapper(tree: &Tree) -> bool {
    tree.servers.is_some()
}

#[cfg(all(test, unix))]
pub(super) fn spawn_direct_test(command: &mut Command) -> io::Result<(Child, Tree)> {
    platform::spawn(command, None)
}

pub(super) async fn finish(child: &mut Child, tree: &Tree) -> Result<(), String> {
    let cleanup = async {
        #[cfg(unix)]
        {
            // Reap the leader before probing the group. macOS may report
            // EPERM for a group containing only zombies.
            if child.try_wait()?.is_none() {
                child.start_kill()?;
            }
            child.wait().await?;
            let mut signal = libc::SIGKILL;
            platform::wait_for_group(|| {
                // Signal once, then use liveness probes only.
                tree.signal(std::mem::take(&mut signal))
            })
            .await?;
            if let Some(before) = &tree.servers {
                if !platform::servers().await?.is_subset(before) {
                    return Err(io::Error::other("Another app-server is still running"));
                }
            }
        }
        #[cfg(windows)]
        {
            if tree.active()? {
                tree.terminate()?;
            }
            child.wait().await?;
            while tree.active()? {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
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
    use std::io::Read;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};

    // Resolve PATH once so we inspect the same executable that we launch.
    pub(super) fn resolve(binary: PathBuf, path: Option<std::ffi::OsString>) -> PathBuf {
        if binary.components().count() == 1 {
            if let Some(path) = path {
                for dir in std::env::split_paths(&path) {
                    let candidate = dir.join(&binary);
                    if candidate
                        .metadata()
                        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
                    {
                        return candidate;
                    }
                }
            }
        }
        binary
    }

    // Trust the managed installation locations, never a basename alone. Resolve
    // symlinks before matching so a link out of the installation stays guarded.
    fn managed_installation(path: &Path) -> bool {
        let Some(path) = path.to_str() else {
            return false;
        };
        if matches!(
            path.strip_prefix("Applications/Codex.app/")
                .or_else(|| path.strip_prefix("Applications/ChatGPT.app/")),
            Some(
                "Contents/Resources/codex"
                    | "Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS/codex"
            )
        ) {
            return true;
        }
        ["opt/homebrew", "usr/local", "home/linuxbrew/.linuxbrew"]
            .iter()
            .any(|prefix| {
                let Some((version, executable)) = path
                    .strip_prefix(*prefix)
                    .and_then(|rest| rest.strip_prefix("/Caskroom/codex/"))
                    .and_then(|rest| rest.split_once('/'))
                else {
                    return false;
                };
                !version.is_empty()
                    && matches!(
                        executable,
                        "bin/codex"
                            | "codex-aarch64-apple-darwin"
                            | "codex-x86_64-apple-darwin"
                            | "codex-aarch64-unknown-linux-musl"
                            | "codex-x86_64-unknown-linux-musl"
                    )
            })
    }

    pub(super) fn native_codex(binary: &Path, root: &Path) -> bool {
        if binary.components().count() == 1 {
            return false;
        }
        let Ok(path) = binary.canonicalize() else {
            return false;
        };
        if !path.strip_prefix(root).is_ok_and(managed_installation) || !path.is_file() {
            return false;
        }
        let mut magic = [0; 4];
        if std::fs::File::open(path)
            .and_then(|mut f| f.read_exact(&mut magic))
            .is_err()
        {
            return false;
        }
        #[cfg(target_os = "macos")]
        return matches!(
            u32::from_be_bytes(magic),
            0xcffaedfe | 0xcafebabe | 0xcafebabf
        );
        #[cfg(not(target_os = "macos"))]
        return magic == *b"\x7fELF";
    }

    pub(super) async fn wait_for_group(
        mut probe: impl FnMut() -> io::Result<bool>,
    ) -> io::Result<()> {
        loop {
            match probe() {
                Ok(false) => return Ok(()),
                Ok(true) => (),
                Err(e) if e.raw_os_error() == Some(libc::EPERM) => (),
                Err(e) => return Err(e),
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    pub(crate) struct Tree {
        group: libc::pid_t,
        pub(super) servers: Option<HashSet<u32>>,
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

    pub(super) fn spawn(
        command: &mut Command,
        servers: Option<HashSet<u32>>,
    ) -> io::Result<(Child, Tree)> {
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
        pub(super) fn signal(&self, signal: libc::c_int) -> io::Result<bool> {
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

        #[cfg(test)]
        pub(super) fn active(&self) -> io::Result<bool> {
            self.signal(0)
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

    #[cfg(unix)]
    #[tokio::test]
    async fn retry_zombie_permission_denial_but_never_assume_exit() {
        let denied = || Err(io::Error::from_raw_os_error(libc::EPERM));
        let mut probes = [denied(), Ok(false)].into_iter();
        platform::wait_for_group(|| probes.next().unwrap())
            .await
            .unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(70), platform::wait_for_group(denied))
                .await
                .is_err()
        );
    }

    #[cfg(unix)]
    #[test]
    fn native_codex_requires_a_resolved_native_executable() {
        use std::fs;
        use std::os::unix::fs::{symlink, PermissionsExt};
        let dir = std::env::temp_dir().join(format!("switcher-cli-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let root = dir.canonicalize().unwrap();
        let bundle = root.join("Applications/Codex.app/Contents/Resources");
        fs::create_dir_all(&bundle).unwrap();
        let cli = bundle.join("codex");
        fs::write(&cli, b"#!/bin/sh\n").unwrap();
        fs::set_permissions(&cli, fs::Permissions::from_mode(0o700)).unwrap();
        let resolved = platform::resolve("codex".into(), Some(bundle.clone().into_os_string()));
        assert_eq!(resolved, cli);
        assert!(!platform::native_codex(&cli, &root));
        fs::remove_file(&cli).unwrap();
        symlink("/bin/sh", &cli).unwrap();
        assert!(!platform::native_codex(&cli, &root));
        fs::remove_file(&cli).unwrap();
        fs::copy("/bin/sh", &cli).unwrap();
        assert!(platform::native_codex(&resolved, &root));
        let external = root.join("codex");
        fs::rename(&cli, &external).unwrap();
        assert!(!platform::native_codex(&external, &root));
        symlink(&external, &cli).unwrap();
        assert!(!platform::native_codex(&cli, &root));
        fs::remove_file(&cli).unwrap();
        fs::remove_file(external).unwrap();
        for folder in bundle.ancestors().take_while(|p| *p != root) {
            fs::remove_dir(folder).unwrap();
        }
        fs::remove_dir(dir).unwrap();
    }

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
    #[test]
    fn disposable_direct_server() {
        if std::env::var_os("SWITCHER_TEST_DIRECT_SERVER").is_some() {
            let mut line = String::new();
            std::io::stdin().read_line(&mut line).unwrap();
            assert_eq!(line.trim(), "done");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn direct_helper_ignores_an_unrelated_server_starting_during_recovery() {
        use std::process::Stdio;
        use tokio::io::AsyncWriteExt;

        let _guard = HELPER_TEST.lock().await;
        // Mirror the cask's PATH symlink without copying the test executable.
        let exe = std::env::current_exe().unwrap();
        let dir = exe.with_file_name(format!("switcher-release-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let root = dir.canonicalize().unwrap();
        let cask = root.join("opt/homebrew/Caskroom/codex/0.106.0");
        std::fs::create_dir_all(&cask).unwrap();
        let release = cask.join(if cfg!(target_os = "macos") {
            "codex-aarch64-apple-darwin"
        } else {
            "codex-x86_64-unknown-linux-musl"
        });
        let cli = dir.join("codex");
        std::fs::hard_link(&exe, &release).unwrap();
        std::os::unix::fs::symlink(&release, &cli).unwrap();
        let resolved = platform::resolve("codex".into(), Some(dir.clone().into_os_string()));
        let mut command = command(resolved);
        command
            .arg("disposable_direct_server")
            .env("SWITCHER_TEST_DIRECT_SERVER", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .kill_on_drop(true);
        assert!(!platform::native_codex(&cli, std::path::Path::new("/")));
        let (mut direct, tree) = spawn_under(&mut command, &root).await.unwrap();
        assert!(!possible_wrapper(&tree));
        let mut server = Command::new("/bin/sh")
            .args(["-c", "read line", "app-server"])
            .stdin(Stdio::piped())
            .kill_on_drop(true)
            .process_group(0)
            .spawn()
            .unwrap();
        direct
            .stdin
            .take()
            .unwrap()
            .write_all(b"done\n")
            .await
            .unwrap();
        assert!(direct.wait().await.unwrap().success());
        // macOS kills a program whose file is gone before it was checked.
        std::fs::remove_file(cli).unwrap();
        std::fs::remove_file(release).unwrap();
        for folder in cask.ancestors().take_while(|p| *p != root) {
            std::fs::remove_dir(folder).unwrap();
        }
        std::fs::remove_dir(dir).unwrap();
        finish(&mut direct, &tree).await.unwrap();
        assert!(server.try_wait().unwrap().is_none());
        server.kill().await.unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn escaped_server_blocks_reopen_without_being_signalled() {
        let _guard = HELPER_TEST.lock().await;
        let (mut wrapper, tree) = spawn(Command::new("/bin/sh").args(["-c", "exit 0"]))
            .await
            .unwrap();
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
