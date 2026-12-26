//! Process detection commands

use std::process::Command;
use std::time::{Duration, Instant};

trait BoundedCommand {
    fn bounded_output(&mut self) -> std::io::Result<std::process::Output>;
}
impl BoundedCommand for Command {
    fn bounded_output(&mut self) -> std::io::Result<std::process::Output> {
        bounded_output(self)
    }
}

pub(super) fn bounded_output(command: &mut Command) -> std::io::Result<std::process::Output> {
    use std::io::Read;
    use std::process::Stdio;
    // Drain both streams while waiting. A descendant inheriting the pipe must
    // not keep the caller blocked after its parent exits.
    fn drain(
        mut stream: impl Read + Send + 'static,
    ) -> std::sync::mpsc::Receiver<std::io::Result<Vec<u8>>> {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut bytes = vec![];
            let result = stream.read_to_end(&mut bytes).map(|_| bytes);
            let _ = tx.send(result);
        });
        rx
    }
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stdout = drain(child.stdout.take().unwrap());
    let stderr = drain(child.stderr.take().unwrap());
    let deadline = Instant::now() + Duration::from_secs(10);
    let timeout = || std::io::Error::new(std::io::ErrorKind::TimedOut, "System command timed out");
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            return Err(timeout());
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let remaining = || deadline.saturating_duration_since(Instant::now());
    Ok(std::process::Output {
        status,
        stdout: stdout.recv_timeout(remaining()).map_err(|_| timeout())??,
        stderr: stderr.recv_timeout(remaining()).map_err(|_| timeout())??,
    })
}

#[path = "desktop_reopen.rs"]
mod desktop_reopen;
pub use desktop_reopen::*;

#[cfg(any(windows, test))]
use anyhow::Context;

#[cfg(unix)]
use std::collections::HashMap;

#[cfg(any(unix, windows, test))]
use std::collections::HashSet;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x08000000;

#[cfg(any(windows, test))]
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "PascalCase")]
struct WindowsCodexProcess {
    name: String,
    process_id: u32,
    parent_process_id: u32,
    #[serde(default)]
    command_line: String,
    #[serde(default)]
    executable_path: String,
    #[serde(default)]
    main_window_title: String,
}

/// Information about running Codex processes
#[derive(Debug, Clone, serde::Serialize)]
pub struct CodexProcessInfo {
    /// Number of active Codex app instances
    pub count: usize,
    /// Number of ignored background/stale Codex-related processes
    pub background_count: usize,
    /// Whether switching is allowed (no active Codex app instances)
    pub can_switch: bool,
    /// Process IDs of active Codex app instances
    pub pids: Vec<u32>,
}

/// Summary of a close operation for active Codex processes.
#[derive(Debug, Clone, serde::Serialize)]
pub struct KillCodexProcessesResult {
    /// Number of active Codex sessions targeted before expanding child processes.
    pub targeted_count: usize,
    /// Process IDs that were successfully force-signalled or observed closed.
    pub killed_pids: Vec<u32>,
    /// Process IDs that could not be terminated.
    pub failed_pids: Vec<u32>,
    pub reopen_token: Option<String>,
}

#[cfg(unix)]
struct UnixProcessSnapshot {
    children_by_parent: HashMap<u32, Vec<u32>>,
    uid_by_pid: HashMap<u32, u32>,
}

const CODEX_RUNNING_SWITCH_BLOCKED_PREFIX: &str = "Cannot switch accounts while ";

/// Check for running Codex processes
#[tauri::command]
pub async fn check_codex_processes() -> Result<CodexProcessInfo, String> {
    let (pids, bg_count) = tokio::task::spawn_blocking(find_codex_processes)
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
    let count = pids.len();

    Ok(CodexProcessInfo {
        count,
        background_count: bg_count,
        can_switch: count == 0,
        pids,
    })
}

pub(crate) fn ensure_codex_not_running() -> Result<(), String> {
    let (pids, _) = find_codex_processes().map_err(|e| e.to_string())?;

    if pids.is_empty() {
        return Ok(());
    }

    Err(format!(
        "{CODEX_RUNNING_SWITCH_BLOCKED_PREFIX}{} Codex process{} running",
        pids.len(),
        if pids.len() == 1 { " is" } else { "es are" }
    ))
}

/// Every session an automatic switch must not disturb. Windows does not count
/// terminal CLI sessions as active, so they are added here.
fn find_codex_sessions() -> Result<Vec<u32>, String> {
    #[cfg(windows)]
    {
        let processes = read_windows_codex_processes().map_err(|e| e.to_string())?;
        let (mut pids, _) = classify_windows_codex_processes(&processes);
        pids.extend(select_windows_cli_pids(
            &processes,
            desktop_reopen::has_desktop_resources,
        ));
        pids.sort_unstable();
        pids.dedup();
        return Ok(pids);
    }

    #[allow(unreachable_code)]
    find_codex_processes()
        .map(|(pids, _)| pids)
        .map_err(|e| e.to_string())
}

#[cfg(all(windows, not(test)))]
pub(super) fn ensure_no_windows_terminal() -> Result<(), String> {
    let processes = read_windows_codex_processes().map_err(|e| e.to_string())?;
    if !select_windows_cli_pids(&processes, desktop_reopen::has_desktop_resources).is_empty() {
        return Err(
            "Close Codex terminal sessions before switching. Codex Desktop was left open.".into(),
        );
    }
    Ok(())
}

pub(super) fn ensure_no_codex_sessions() -> Result<(), String> {
    if find_codex_sessions()?.is_empty() {
        Ok(())
    } else {
        Err("A Codex session is still running. Switch cancelled".into())
    }
}

pub(crate) fn is_codex_running_switch_block(error: &str) -> bool {
    error.starts_with(CODEX_RUNNING_SWITCH_BLOCKED_PREFIX)
}

/// Close active Codex processes that currently block account switching.
/// Graceful close is the default; force close must be explicitly requested.
#[tauri::command]
pub async fn kill_codex_processes(
    reopen_desktop: Option<bool>,
    force_close: Option<bool>,
    require_all_desktops: Option<bool>,
    operation_id: Option<String>,
) -> Result<KillCodexProcessesResult, String> {
    let _operation = super::lifecycle::enter(operation_id.as_deref())?;
    tokio::task::spawn_blocking(move || {
        close_codex_processes_blocking(
            reopen_desktop.unwrap_or(false),
            force_close.unwrap_or(false),
            require_all_desktops.unwrap_or(false),
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

fn close_codex_processes_blocking(
    reopen_desktop: bool,
    force_close: bool,
    require_all_desktops: bool,
) -> Result<KillCodexProcessesResult, String> {
    close_codex_processes_with(
        reopen_desktop,
        force_close,
        require_all_desktops,
        || {
            if require_all_desktops {
                return find_codex_sessions();
            }
            find_codex_processes()
                .map(|(pids, _)| pids)
                .map_err(|e| e.to_string())
        },
        desktop_reopen::capture_desktops,
        |pids, desktops, force| terminate_codex_processes(pids, desktops, force, reopen_desktop),
    )
}

fn close_codex_processes_with(
    reopen_desktop: bool,
    force_close: bool,
    require_all_desktops: bool,
    find_roots: impl FnOnce() -> Result<Vec<u32>, String>,
    capture_desktops: impl FnOnce(&[u32]) -> Result<Vec<desktop_reopen::CapturedDesktop>, String>,
    terminate: impl FnOnce(
        &[u32],
        Vec<desktop_reopen::CapturedDesktop>,
        bool,
    ) -> KillCodexProcessesResult,
) -> Result<KillCodexProcessesResult, String> {
    let pids = find_roots()?;
    let desktops = if require_all_desktops {
        if pids.is_empty() {
            Vec::new()
        } else {
            let captured = capture_desktops(&pids)?;
            desktop_reopen::ensure_all_roots_supported(&pids, &captured)?;
            captured
        }
    } else if reopen_desktop || (cfg!(target_os = "macos") && !force_close) {
        // Capture exact desktop identities before termination. Detection failure must
        // never prevent the existing manual close-only flow.
        capture_desktops(&pids).unwrap_or_default()
    } else {
        Vec::new()
    };
    #[cfg(windows)]
    let desktops = if reopen_desktop && force_close {
        desktop_reopen::with_window_placements(desktops)
    } else {
        desktops
    };
    let mut result = terminate(&pids, desktops, force_close);
    if !reopen_desktop {
        result.reopen_token = None;
    }
    Ok(result)
}

fn terminate_codex_processes(
    pids: &[u32],
    desktops: Vec<desktop_reopen::CapturedDesktop>,
    force_close: bool,
    reopen: bool,
) -> KillCodexProcessesResult {
    let targeted_count = pids.len();

    #[cfg(target_os = "macos")]
    let mut admin_targets: Vec<u32> = Vec::new();

    #[cfg(unix)]
    let snapshot = read_unix_process_snapshot();
    #[cfg(unix)]
    if snapshot.is_none() {
        return KillCodexProcessesResult {
            targeted_count,
            killed_pids: vec![],
            failed_pids: pids.to_vec(),
            reopen_token: None,
        };
    }

    #[cfg(unix)]
    let targets = expand_process_targets(pids, snapshot.as_ref());

    #[cfg(windows)]
    let targets = expand_process_targets(pids);

    #[cfg(target_os = "macos")]
    let current_uid = current_unix_uid();

    #[cfg(target_os = "macos")]
    let desktop_processes = if force_close {
        HashSet::new()
    } else {
        let desktop_roots = desktop_reopen::desktop_pids(&desktops);
        expand_process_targets(&desktop_roots, snapshot.as_ref())
            .into_iter()
            .collect::<HashSet<_>>()
    };

    #[cfg(target_os = "macos")]
    if !force_close && !desktop_processes.is_empty() {
        let _ = request_macos_codex_quit();
    }

    for pid in targets.iter().copied() {
        #[cfg(target_os = "macos")]
        if !force_close && desktop_processes.contains(&pid) {
            continue;
        }

        #[cfg(target_os = "macos")]
        if snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.uid_by_pid.get(&pid).copied())
            .zip(current_uid)
            .is_some_and(|(owner_uid, current_uid)| owner_uid != current_uid)
        {
            admin_targets.push(pid);
            continue;
        }

        let _sent = close_process(pid, force_close);
        #[cfg(target_os = "macos")]
        if !_sent {
            admin_targets.push(pid);
        }
    }

    #[cfg(target_os = "macos")]
    if !admin_targets.is_empty() {
        admin_targets.sort_unstable();
        admin_targets.dedup();
        let _ = close_processes_with_admin_privileges(&admin_targets, force_close);
    }

    // A successful signal is not proof of exit. Classify each PID once after waiting.
    wait_for_processes_to_exit(&targets, Duration::from_secs(8), process_exists);
    let (failed_pids, killed_pids): (Vec<_>, Vec<_>) =
        targets.into_iter().partition(|pid| process_exists(*pid));

    let reopen_token = if reopen {
        desktop_reopen::remember_closed_desktops(desktops, &killed_pids)
    } else {
        None
    };
    KillCodexProcessesResult {
        targeted_count,
        killed_pids,
        failed_pids,
        reopen_token,
    }
}

#[cfg(unix)]
fn expand_process_targets(root_pids: &[u32], snapshot: Option<&UnixProcessSnapshot>) -> Vec<u32> {
    let mut targets = Vec::new();
    let mut visited = HashSet::new();

    if let Some(snapshot) = snapshot {
        for root_pid in root_pids {
            let mut stack = snapshot
                .children_by_parent
                .get(root_pid)
                .cloned()
                .unwrap_or_default();
            while let Some(pid) = stack.pop() {
                if !visited.insert(pid) {
                    continue;
                }
                targets.push(pid);

                if let Some(children) = snapshot.children_by_parent.get(&pid) {
                    stack.extend(children.iter().copied());
                }
            }
        }
    }

    for root_pid in root_pids {
        if visited.insert(*root_pid) {
            targets.push(*root_pid);
        }
    }

    targets
}

#[cfg(target_os = "macos")]
pub(crate) fn recovery_process_targets() -> Result<Vec<u32>, String> {
    let (roots, _) = find_codex_processes().map_err(|error| error.to_string())?;
    let snapshot =
        read_unix_process_snapshot().ok_or("Could not inspect Codex processes before recovery")?;
    Ok(expand_process_targets(&roots, Some(&snapshot)))
}

#[cfg(windows)]
pub(super) fn recovery_process_targets() -> Result<HashSet<u32>, String> {
    let processes = read_windows_codex_processes().map_err(|error| error.to_string())?;
    Ok(select_windows_recovery_targets(&processes))
}

#[cfg(any(windows, test))]
fn select_windows_recovery_targets(processes: &[WindowsCodexProcess]) -> HashSet<u32> {
    let (roots, _) = classify_windows_codex_processes(processes);
    let mut targets: HashSet<_> = roots.iter().copied().collect();
    for root_pid in roots {
        // Closing the Desktop root also stops its app-server descendants.
        windows_has_descendant_matching(root_pid, processes, |child| {
            targets.insert(child.process_id);
            false
        });
    }
    targets
}

#[cfg(windows)]
fn expand_process_targets(root_pids: &[u32]) -> Vec<u32> {
    root_pids.to_vec()
}

#[cfg(unix)]
fn read_unix_process_snapshot() -> Option<UnixProcessSnapshot> {
    let output = Command::new("ps")
        .args(["-axo", "pid=,ppid=,uid="])
        .bounded_output()
        .ok()?;

    if !output.status.success() || output.stdout.is_empty() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut children_by_parent = HashMap::new();
    let mut uid_by_pid = HashMap::new();

    for line in stdout.lines() {
        let mut parts = line.split_whitespace();
        let Some(pid_str) = parts.next() else {
            continue;
        };
        let Some(ppid_str) = parts.next() else {
            continue;
        };
        let Some(uid_str) = parts.next() else {
            continue;
        };
        let (Ok(pid), Ok(ppid), Ok(uid)) = (
            pid_str.parse::<u32>(),
            ppid_str.parse::<u32>(),
            uid_str.parse::<u32>(),
        ) else {
            continue;
        };

        children_by_parent
            .entry(ppid)
            .or_insert_with(Vec::new)
            .push(pid);
        uid_by_pid.insert(pid, uid);
    }

    if uid_by_pid.is_empty() {
        return None;
    }
    Some(UnixProcessSnapshot {
        children_by_parent,
        uid_by_pid,
    })
}

fn close_process(pid: u32, force: bool) -> bool {
    #[cfg(unix)]
    {
        let killed = Command::new("/bin/kill")
            .arg(if force { "-9" } else { "-TERM" })
            .arg(pid.to_string())
            .bounded_output()
            .map(|output| output.status.success())
            .unwrap_or(false);
        return killed || !process_exists(pid);
    }

    #[cfg(windows)]
    {
        let mut command = Command::new("taskkill");
        command.creation_flags(CREATE_NO_WINDOW);
        if force {
            command.arg("/F");
        }
        let killed = command
            .args(["/T", "/PID", &pid.to_string()])
            .bounded_output()
            .map(|output| output.status.success())
            .unwrap_or(false);
        return killed || !process_exists(pid);
    }

    #[allow(unreachable_code)]
    false
}

#[cfg(target_os = "macos")]
fn close_processes_with_admin_privileges(pids: &[u32], force: bool) -> bool {
    if pids.is_empty() {
        return true;
    }

    let pid_args = pids
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(" ");
    let signal = if force { "-9" } else { "-TERM" };
    let action = if force { "force close" } else { "close" };
    let script = format!(
        r#"do shell script "for pid in {pid_args}; do /bin/kill {signal} \"$pid\" 2>/dev/null || true; done" with administrator privileges with prompt "Codex Switcher needs permission to {action} sudo/root Codex processes.""#
    );

    Command::new("/usr/bin/osascript")
        .arg("-e")
        .arg(script)
        .bounded_output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

#[cfg(target_os = "macos")]
fn request_macos_codex_quit() -> bool {
    Command::new("/usr/bin/osascript")
        .args(["-e", r#"tell application id "com.openai.codex" to quit"#])
        .bounded_output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

fn wait_for_processes_to_exit(
    pids: &[u32],
    timeout: Duration,
    exists: impl Fn(u32) -> bool,
) -> bool {
    let started = Instant::now();
    while pids.iter().any(|pid| exists(*pid)) {
        if started.elapsed() >= timeout {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    true
}

#[cfg(target_os = "macos")]
fn current_unix_uid() -> Option<u32> {
    Command::new("id")
        .arg("-u")
        .bounded_output()
        .ok()
        .and_then(|output| {
            if output.status.success() {
                String::from_utf8_lossy(&output.stdout)
                    .trim()
                    .parse::<u32>()
                    .ok()
            } else {
                None
            }
        })
}

fn process_exists(pid: u32) -> bool {
    #[cfg(unix)]
    {
        // Signal zero checks liveness without sending a signal. A permission
        // error still means that the process may be running.
        let Ok(pid) = libc::pid_t::try_from(pid) else {
            return true;
        };
        return pid <= 0
            || unsafe { libc::kill(pid, 0) } == 0
            || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH);
    }

    #[cfg(windows)]
    {
        return super::windows_native::process_exists(pid);
    }

    #[allow(unreachable_code)]
    false
}

/// Find all running codex processes. Returns (active_pids, background_count)
fn find_codex_processes() -> anyhow::Result<(Vec<u32>, usize)> {
    #[cfg(unix)]
    {
        let mut pids = Vec::new();
        let mut bg_count = 0;
        let process_names = read_unix_process_names()?;

        // Include TTY so we can distinguish interactive CLI sessions from
        // background helper processes such as lingering app-server instances.
        let output = Command::new("ps")
            .args(["-axo", "pid=,tty=,command="])
            .bounded_output();

        {
            let output = output?;
            anyhow::ensure!(
                output.status.success() && !output.stdout.is_empty(),
                "Could not inspect running processes"
            );
            let stdout = String::from_utf8_lossy(&output.stdout);
            for line in stdout.lines() {
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }

                let mut parts = line.split_whitespace();
                let Some(pid_str) = parts.next() else {
                    continue;
                };
                let Some(tty) = parts.next() else {
                    continue;
                };
                let command = parts.collect::<Vec<_>>().join(" ");
                if command.is_empty() {
                    continue;
                }

                let Ok(pid) = pid_str.parse::<u32>() else {
                    continue;
                };

                let lowercase_command = command.to_ascii_lowercase();
                let is_switcher = lowercase_command.contains("codex-switcher");

                if is_switcher {
                    continue;
                }

                // macOS app bundle paths can contain spaces (`Codex Helper.app`), so
                // splitting on whitespace can turn helper processes into false
                // positives for the main `Codex` app. Detect by full command shape
                // instead of relying on the first token.
                let first_token = command.split_whitespace().next().unwrap_or("");
                let is_codex_cli = first_token == "codex" || first_token.ends_with("/codex");
                let process_name = process_names.get(&pid).map(String::as_str);
                #[cfg(target_os = "macos")]
                let bundle_identifier = read_macos_app_bundle_identifier(&command, process_name);
                #[cfg(not(target_os = "macos"))]
                let bundle_identifier: Option<String> = None;
                let is_codex_desktop = is_macos_codex_desktop_process(
                    &command,
                    process_name,
                    bundle_identifier.as_deref(),
                );

                if !is_codex_cli && !is_codex_desktop {
                    continue;
                }

                if pid == std::process::id() || pids.contains(&pid) {
                    continue;
                }

                let is_ide_plugin = is_ide_plugin_process(&lowercase_command);
                let is_app_server = lowercase_command.contains("codex app-server");
                let has_tty = tty != "??" && tty != "?";

                if is_ide_plugin || is_app_server {
                    bg_count += 1;
                    continue;
                }

                if is_codex_desktop || has_tty {
                    pids.push(pid);
                } else {
                    // Headless or orphaned codex processes should not block switching.
                    bg_count += 1;
                }
            }
        }

        pids.sort_unstable();
        pids.dedup();

        return Ok((pids, bg_count));
    }

    #[cfg(windows)]
    {
        return find_windows_codex_processes();
    }

    #[allow(unreachable_code)]
    Ok((Vec::new(), 0))
}

#[cfg(unix)]
fn read_unix_process_names() -> anyhow::Result<HashMap<u32, String>> {
    let output = Command::new("ps")
        .args(["-axo", "pid=,ucomm="])
        .bounded_output()?;
    anyhow::ensure!(
        output.status.success() && !output.stdout.is_empty(),
        "Could not read process names"
    );
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let mut parts = line.trim().splitn(2, char::is_whitespace);
            let pid = parts.next()?.parse::<u32>().ok()?;
            let name = parts.next()?.trim();
            (!name.is_empty()).then(|| (pid, name.to_string()))
        })
        .collect())
}

#[cfg(unix)]
fn is_macos_codex_desktop_process(
    command: &str,
    process_name: Option<&str>,
    bundle_identifier: Option<&str>,
) -> bool {
    #[cfg(not(target_os = "macos"))]
    let _ = bundle_identifier;

    const LEGACY_EXECUTABLE_SUFFIX: &str = "/Codex.app/Contents/MacOS/Codex";
    #[cfg(target_os = "macos")]
    const CURRENT_EXECUTABLE_SUFFIX: &str = "/ChatGPT.app/Contents/MacOS/ChatGPT";
    #[cfg(target_os = "macos")]
    const CODEX_BUNDLE_IDENTIFIER: &str = "com.openai.codex";

    let executable_suffix = match process_name {
        Some("Codex") => LEGACY_EXECUTABLE_SUFFIX,
        #[cfg(target_os = "macos")]
        Some("ChatGPT") if bundle_identifier == Some(CODEX_BUNDLE_IDENTIFIER) => {
            CURRENT_EXECUTABLE_SUFFIX
        }
        _ => return false,
    };

    command.find(executable_suffix).is_some_and(|index| {
        command[index + executable_suffix.len()..]
            .chars()
            .next()
            .is_none_or(char::is_whitespace)
    })
}

#[cfg(target_os = "macos")]
fn read_macos_app_bundle_identifier(command: &str, process_name: Option<&str>) -> Option<String> {
    const APP_BUNDLE_SUFFIX: &str = "/ChatGPT.app";
    const EXECUTABLE_SUFFIX: &str = "/ChatGPT.app/Contents/MacOS/ChatGPT";

    if process_name != Some("ChatGPT") {
        return None;
    }

    let executable_index = command.find(EXECUTABLE_SUFFIX)?;
    let executable_end = executable_index + EXECUTABLE_SUFFIX.len();
    if command[executable_end..]
        .chars()
        .next()
        .is_some_and(|character| !character.is_whitespace())
    {
        return None;
    }

    let bundle_end = executable_index + APP_BUNDLE_SUFFIX.len();
    let info_plist = std::path::Path::new(&command[..bundle_end]).join("Contents/Info.plist");
    let value = plist::Value::from_file(info_plist).ok()?;

    value
        .as_dictionary()?
        .get("CFBundleIdentifier")?
        .as_string()
        .map(str::to_owned)
}

#[cfg(windows)]
fn find_windows_codex_processes() -> anyhow::Result<(Vec<u32>, usize)> {
    Ok(classify_windows_codex_processes(
        &read_windows_codex_processes()?,
    ))
}

// The post-switch cleanup must never touch regular Codex CLI or desktop app PIDs.
#[cfg(all(windows, not(test)))]
pub(super) fn find_windows_ide_codex_helper_pids() -> anyhow::Result<Vec<u32>> {
    Ok(select_windows_ide_codex_helper_pids(
        &read_windows_codex_processes()?,
    ))
}

#[cfg(any(windows, test))]
fn select_windows_ide_codex_helper_pids(processes: &[WindowsCodexProcess]) -> Vec<u32> {
    let mut pids: Vec<u32> = processes
        .iter()
        .filter(|process| process.name.eq_ignore_ascii_case("codex.exe"))
        .filter(|process| {
            let command = normalize_windows_path(&process.command_line);
            is_ide_plugin_process(&command)
                && command
                    .split_whitespace()
                    .any(|arg| arg.trim_matches('"').eq_ignore_ascii_case("app-server"))
        })
        .map(|process| process.process_id)
        .collect();
    pids.sort_unstable();
    pids.dedup();
    pids
}

#[cfg(windows)]
fn read_windows_codex_processes() -> anyhow::Result<Vec<WindowsCodexProcess>> {
    match read_windows_codex_processes_native() {
        Some(processes) => Ok(processes),
        None => read_windows_codex_processes_with_powershell(),
    }
}

// The badge polls this every few seconds, so avoid starting hidden PowerShell for it.
// `None` (an unreadable process or an incomplete walk) leaves the decision to WMI,
// so the native query never returns a partial list.
#[cfg(windows)]
fn read_windows_codex_processes_native() -> Option<Vec<WindowsCodexProcess>> {
    let processes = super::windows_native::processes_named(&["Codex.exe", "ChatGPT.exe"]).ok()?;
    Some(
        processes
            .into_iter()
            .map(|process| WindowsCodexProcess {
                name: process.name,
                process_id: process.process_id,
                parent_process_id: process.parent_process_id,
                command_line: process.command_line,
                executable_path: process.executable_path,
                main_window_title: process.main_window_title,
            })
            .collect(),
    )
}

// Fallback for read_windows_codex_processes_native.
#[cfg(windows)]
fn read_windows_codex_processes_with_powershell() -> anyhow::Result<Vec<WindowsCodexProcess>> {
    // tasklist counts every Electron helper (`--type=gpu-process`, crashpad, renderer, etc.),
    // which inflates the badge and incorrectly blocks switching. Both queries read the command
    // line so only live top-level app instances are counted.
    const POWERSHELL_SCRIPT: &str = r#"
$windowTitles = @{}
Get-Process -Name Codex,ChatGPT -ErrorAction SilentlyContinue | ForEach-Object {
  $windowTitles[[uint32]$_.Id] = $_.MainWindowTitle
}

# Restrict WMI query on the server instead of enumerating all processes.
Get-CimInstance -ClassName Win32_Process -Filter "Name='Codex.exe' OR Name='ChatGPT.exe'" |
  ForEach-Object {
    [PSCustomObject]@{
      Name = $_.Name
      ProcessId = [uint32]$_.ProcessId
      ParentProcessId = [uint32]$_.ParentProcessId
      CommandLine = if ($_.CommandLine) { $_.CommandLine } else { '' }
      ExecutablePath = if ($_.ExecutablePath) { $_.ExecutablePath } else { '' }
      MainWindowTitle = if ($windowTitles.ContainsKey([uint32]$_.ProcessId)) {
        [string]$windowTitles[[uint32]$_.ProcessId]
      } else {
        ''
      }
    }
  } |
  ConvertTo-Json -Compress
"#;

    let output = Command::new("powershell.exe")
        .creation_flags(CREATE_NO_WINDOW)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            POWERSHELL_SCRIPT,
        ])
        .bounded_output()
        .context("failed to query Windows process list")?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        anyhow::bail!("PowerShell process query failed: {}", stderr.trim());
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_windows_codex_processes(&stdout)
}

#[cfg(windows)]
pub(super) fn running_windows_cli_paths() -> Vec<std::path::PathBuf> {
    read_windows_codex_processes()
        .unwrap_or_default()
        .into_iter()
        .filter(|process| {
            process.name.eq_ignore_ascii_case("codex.exe")
                && process
                    .command_line
                    .split_whitespace()
                    .any(|arg| matches!(arg, "app-server" | "exec-server"))
        })
        .map(|process| std::path::PathBuf::from(process.executable_path))
        .collect()
}

#[cfg(any(windows, test))]
fn classify_windows_codex_processes(processes: &[WindowsCodexProcess]) -> (Vec<u32>, usize) {
    let mut active_pids = Vec::new();
    let mut ignored_count = 0;

    for process in processes
        .iter()
        .filter(|process| is_windows_codex_root_process(process))
    {
        let command = process.command_line.to_ascii_lowercase();
        if is_ide_plugin_process(&command) {
            ignored_count += 1;
            continue;
        }

        let has_window = !process.main_window_title.trim().is_empty();
        let has_renderer =
            windows_has_descendant_matching(process.process_id, processes, |child| {
                child
                    .command_line
                    .to_ascii_lowercase()
                    .contains("--type=renderer")
            });
        let has_app_server =
            windows_has_descendant_matching(process.process_id, processes, |child| {
                let command = normalize_windows_path(&child.command_line);
                command.contains("resources\\codex.exe") && command.contains("app-server")
            });

        #[cfg(all(windows, not(test)))]
        let starting = !has_window
            && !has_renderer
            && !has_app_server
            && desktop_reopen::is_desktop_install(process)
            && super::windows_native::recently_started(process.process_id);
        #[cfg(any(not(windows), test))]
        let starting = false;
        if has_window || has_renderer || has_app_server || starting {
            active_pids.push(process.process_id);
        } else {
            // Ignore stale helper trees left behind after the window has already closed.
            ignored_count += 1;
        }
    }

    active_pids.sort_unstable();
    active_pids.dedup();

    (active_pids, ignored_count)
}

// A CLI has no window to tell it from a stale desktop root, so anything that is
// not a desktop install, an IDE helper or a background server counts as a CLI.
// Judge by executable path: the command line can hold prompt text and folders.
#[cfg(any(windows, test))]
fn select_windows_cli_pids(
    processes: &[WindowsCodexProcess],
    has_desktop_resources: impl Fn(&std::path::Path) -> bool,
) -> Vec<u32> {
    processes
        .iter()
        .filter(|process| process.name.eq_ignore_ascii_case("codex.exe"))
        .filter(|process| {
            let executable = match process.executable_path.trim() {
                "" => windows_command_executable_path(&process.command_line).unwrap_or(""),
                path => path,
            };
            let path = normalize_windows_path(executable);
            !is_ide_plugin_process(&path)
                && !path.contains("resources\\codex.exe")
                && !path.contains("\\windowsapps\\openai.codex_")
                && !has_desktop_resources(std::path::Path::new(executable))
                && !is_windows_codex_server_command(&process.command_line)
        })
        .map(|process| process.process_id)
        .collect()
}

// Prompts with spaces are quoted, so only look at the text outside quotes.
// shortcut: `-C app-server` still reads as a server; parse options if that matters.
#[cfg(any(windows, test))]
fn is_windows_codex_server_command(command: &str) -> bool {
    command
        .replace("\\\"", "")
        .split('"')
        .step_by(2)
        .flat_map(str::split_whitespace)
        .any(|arg| matches!(arg, "app-server" | "exec-server"))
}

#[cfg(any(windows, test))]
fn parse_windows_codex_processes(stdout: &str) -> anyhow::Result<Vec<WindowsCodexProcess>> {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }

    let value: serde_json::Value =
        serde_json::from_str(trimmed).context("failed to parse Windows process JSON")?;

    match value {
        serde_json::Value::Array(values) => values
            .into_iter()
            .map(|value| {
                serde_json::from_value(value)
                    .context("failed to deserialize Windows Codex process entry")
            })
            .collect(),
        value => Ok(vec![serde_json::from_value(value)
            .context("failed to deserialize Windows Codex process entry")?]),
    }
}

#[cfg(any(windows, test))]
fn is_windows_codex_root_process(process: &WindowsCodexProcess) -> bool {
    let name = process.name.to_ascii_lowercase();
    let command = normalize_windows_path(&process.command_line);

    if command.contains("codex-switcher") || command.contains("--type=") {
        return false;
    }

    if name == "codex.exe" {
        let executable_path = normalize_windows_path(&process.executable_path);
        return !command.contains("resources\\codex.exe")
            && !executable_path.contains("resources\\codex.exe");
    }

    name == "chatgpt.exe" && is_windows_codex_package_chatgpt_process(process)
}

#[cfg(any(windows, test))]
fn is_windows_codex_package_chatgpt_process(process: &WindowsCodexProcess) -> bool {
    let executable_path = process.executable_path.trim();
    if !executable_path.is_empty() {
        return is_windows_codex_package_chatgpt_path(executable_path);
    }

    windows_command_executable_path(&process.command_line)
        .is_some_and(is_windows_codex_package_chatgpt_path)
}

#[cfg(any(windows, test))]
fn is_windows_codex_package_chatgpt_path(path: &str) -> bool {
    let normalized = normalize_windows_path(path.trim().trim_matches('"'));
    let Some(package_path) = normalized.strip_suffix("\\app\\chatgpt.exe") else {
        return false;
    };
    let mut components = package_path.rsplit('\\');
    let Some(package_name) = components.next() else {
        return false;
    };
    let Some(package_parent) = components.next() else {
        return false;
    };

    package_parent == "windowsapps"
        && package_name.starts_with("openai.codex_")
        && package_name.ends_with("__2p2nqsd0c76g0")
}

#[cfg(any(windows, test))]
fn windows_command_executable_path(command: &str) -> Option<&str> {
    let command = command.trim_start();
    if let Some(quoted) = command.strip_prefix('"') {
        return quoted
            .split_once('"')
            .map(|(path, _)| path)
            .filter(|path| !path.is_empty());
    }

    command.split_whitespace().next()
}

#[cfg(any(windows, test))]
fn normalize_windows_path(value: &str) -> String {
    value.replace('/', "\\").to_ascii_lowercase()
}

#[cfg(any(unix, windows, test))]
fn is_ide_plugin_process(command: &str) -> bool {
    command.contains(".antigravity")
        || command.contains("openai.chatgpt")
        || command.contains(".vscode")
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use super::is_macos_codex_desktop_process;
    use super::{
        classify_windows_codex_processes, is_windows_codex_root_process,
        parse_windows_codex_processes, WindowsCodexProcess,
    };

    fn windows_process(
        name: &str,
        process_id: u32,
        parent_process_id: u32,
        executable_path: &str,
        command_line: &str,
        main_window_title: &str,
    ) -> WindowsCodexProcess {
        WindowsCodexProcess {
            name: name.to_string(),
            process_id,
            parent_process_id,
            command_line: command_line.to_string(),
            executable_path: executable_path.to_string(),
            main_window_title: main_window_title.to_string(),
        }
    }

    #[cfg(unix)]
    #[test]
    fn detects_only_the_legacy_macos_codex_desktop_root_process() {
        assert!(is_macos_codex_desktop_process(
            "/Applications/Codex.app/Contents/MacOS/Codex",
            Some("Codex"),
            None
        ));
        assert!(is_macos_codex_desktop_process(
            "/Users/test/Applications With Spaces/Codex.app/Contents/MacOS/Codex --flag",
            Some("Codex"),
            None
        ));
        assert!(!is_macos_codex_desktop_process(
            "/Applications/Codex.app/Contents/Frameworks/Codex Framework.framework/Helpers/Codex (Service).app/Contents/MacOS/Codex (Service) --type=gpu-process",
            Some("Codex (Service)"),
            None
        ));
        assert!(!is_macos_codex_desktop_process(
            "/Applications/Codex.app/Contents/Frameworks/Codex Framework.framework/Helpers/Codex (Renderer).app/Contents/MacOS/Codex (Renderer) --type=renderer",
            Some("Codex (Renderer)"),
            None
        ));
        assert!(!is_macos_codex_desktop_process(
            "/Applications/Codex.app/Contents/Resources/codex app-server",
            Some("codex"),
            None
        ));
        assert!(!is_macos_codex_desktop_process(
            "/Applications/Codex.app/Contents/Frameworks/Codex Framework.framework/Helpers/Codex (Renderer).app/Contents/MacOS/Codex (Renderer) --app-executable /Applications/Codex.app/Contents/MacOS/Codex --type=renderer",
            Some("Codex (Renderer)"),
            None
        ));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn detects_only_the_current_macos_codex_desktop_root_process() {
        assert!(is_macos_codex_desktop_process(
            "/Applications/ChatGPT.app/Contents/MacOS/ChatGPT",
            Some("ChatGPT"),
            Some("com.openai.codex")
        ));
        assert!(is_macos_codex_desktop_process(
            "/Users/test/Applications With Spaces/ChatGPT.app/Contents/MacOS/ChatGPT --flag",
            Some("ChatGPT"),
            Some("com.openai.codex")
        ));
        assert!(!is_macos_codex_desktop_process(
            "/Applications/ChatGPT.app/Contents/MacOS/ChatGPT",
            Some("ChatGPT"),
            Some("com.openai.chat")
        ));
        assert!(!is_macos_codex_desktop_process(
            "/Applications/ChatGPT.app/Contents/MacOS/ChatGPT",
            Some("ChatGPT"),
            None
        ));
        assert!(!is_macos_codex_desktop_process(
            "/Applications/ChatGPT.app/Contents/MacOS/ChatGPT",
            Some("Codex"),
            Some("com.openai.codex")
        ));
        assert!(!is_macos_codex_desktop_process(
            "/Applications/ChatGPT.app/Contents/Frameworks/Codex Framework.framework/Helpers/Codex (Renderer).app/Contents/MacOS/Codex (Renderer) --app-executable /Applications/ChatGPT.app/Contents/MacOS/ChatGPT --type=renderer",
            Some("Codex (Renderer)"),
            Some("com.openai.codex")
        ));
    }

    #[test]
    fn parses_legacy_and_current_windows_process_snapshots() {
        let processes = parse_windows_codex_processes(
            r#"[
                {"Name":"Codex.exe","ProcessId":10,"ParentProcessId":1,"CommandLine":"Codex.exe","MainWindowTitle":"Codex"},
                {"Name":"ChatGPT.exe","ProcessId":20,"ParentProcessId":1,"CommandLine":"ChatGPT.exe","ExecutablePath":"C:\\Program Files\\WindowsApps\\OpenAI.Codex_26.707.3748.0_x64__2p2nqsd0c76g0\\app\\ChatGPT.exe","MainWindowTitle":"Codex"}
            ]"#,
        )
        .expect("legacy and current process snapshots should parse");

        assert_eq!(processes.len(), 2);
        assert_eq!(processes[0].name, "Codex.exe");
        assert!(processes[0].executable_path.is_empty());
        assert_eq!(processes[1].name, "ChatGPT.exe");
        assert!(processes[1].executable_path.ends_with(r"\app\ChatGPT.exe"));
    }

    #[test]
    fn parses_single_windows_process_snapshot() {
        let processes = parse_windows_codex_processes(
            r#"{"Name":"Codex.exe","ProcessId":10,"ParentProcessId":1,"CommandLine":"Codex.exe","MainWindowTitle":"Codex"}"#,
        )
        .expect("single process snapshot should parse");

        assert_eq!(processes.len(), 1);
        assert_eq!(processes[0].process_id, 10);
    }

    #[test]
    fn windows_root_detection_supports_legacy_and_current_packages() {
        let legacy_root = windows_process(
            "Codex.exe",
            10,
            1,
            r"C:\Users\test\AppData\Local\Programs\Codex\Codex.exe",
            r#""C:\Users\test\AppData\Local\Programs\Codex\Codex.exe""#,
            "Codex",
        );
        let current_root = windows_process(
            "ChatGPT.exe",
            20,
            1,
            r"C:\Program Files\WindowsApps\OpenAI.Codex_26.707.3748.0_x64__2p2nqsd0c76g0\app\ChatGPT.exe",
            r#""C:\Program Files\WindowsApps\OpenAI.Codex_26.707.3748.0_x64__2p2nqsd0c76g0\app\ChatGPT.exe""#,
            "Codex",
        );
        let current_root_from_command = windows_process(
            "ChatGPT.exe",
            21,
            1,
            "",
            r#""D:\WindowsApps\OpenAI.Codex_26.707.9999.0_arm64__2p2nqsd0c76g0\app\ChatGPT.exe" --flag"#,
            "Codex",
        );

        assert!(is_windows_codex_root_process(&legacy_root));
        assert!(is_windows_codex_root_process(&current_root));
        assert!(is_windows_codex_root_process(&current_root_from_command));
    }

    #[test]
    fn windows_root_detection_rejects_helpers_backends_and_unrelated_chatgpt() {
        let bundled_backend = windows_process(
            "Codex.exe",
            30,
            20,
            r"C:\Program Files\WindowsApps\OpenAI.Codex_26.707.3748.0_x64__2p2nqsd0c76g0\app\resources\codex.exe",
            "",
            "",
        );
        let packaged_renderer = windows_process(
            "ChatGPT.exe",
            31,
            20,
            r"C:\Program Files\WindowsApps\OpenAI.Codex_26.707.3748.0_x64__2p2nqsd0c76g0\app\ChatGPT.exe",
            r#""C:\Program Files\WindowsApps\OpenAI.Codex_26.707.3748.0_x64__2p2nqsd0c76g0\app\ChatGPT.exe" --type=renderer"#,
            "",
        );
        let unrelated_chatgpt = windows_process(
            "ChatGPT.exe",
            32,
            1,
            r"C:\Program Files\WindowsApps\OpenAI.ChatGPT_26.707.3748.0_x64__2p2nqsd0c76g0\app\ChatGPT.exe",
            r#""C:\Program Files\WindowsApps\OpenAI.ChatGPT_26.707.3748.0_x64__2p2nqsd0c76g0\app\ChatGPT.exe""#,
            "ChatGPT",
        );
        let wrong_publisher = windows_process(
            "ChatGPT.exe",
            33,
            1,
            r"C:\Program Files\WindowsApps\OpenAI.Codex_26.707.3748.0_x64__notcodex\app\ChatGPT.exe",
            "",
            "Codex",
        );
        let lookalike_outside_windows_apps = windows_process(
            "ChatGPT.exe",
            34,
            1,
            r"C:\Temp\OpenAI.Codex_26.707.3748.0_x64__2p2nqsd0c76g0\app\ChatGPT.exe",
            "",
            "Codex",
        );
        let spoofed_argument = windows_process(
            "ChatGPT.exe",
            35,
            1,
            "",
            r#""C:\Program Files\ChatGPT\ChatGPT.exe" --inspect "C:\Program Files\WindowsApps\OpenAI.Codex_26.707.3748.0_x64__2p2nqsd0c76g0\app\ChatGPT.exe""#,
            "ChatGPT",
        );

        assert!(!is_windows_codex_root_process(&bundled_backend));
        assert!(!is_windows_codex_root_process(&packaged_renderer));
        assert!(!is_windows_codex_root_process(&unrelated_chatgpt));
        assert!(!is_windows_codex_root_process(&wrong_publisher));
        assert!(!is_windows_codex_root_process(
            &lookalike_outside_windows_apps
        ));
        assert!(!is_windows_codex_root_process(&spoofed_argument));
    }

    #[test]
    fn classifies_legacy_and_current_windows_trees_by_root_pid() {
        let processes = vec![
            windows_process(
                "Codex.exe",
                100,
                1,
                r"C:\Users\test\AppData\Local\Programs\Codex\Codex.exe",
                r#""C:\Users\test\AppData\Local\Programs\Codex\Codex.exe""#,
                "",
            ),
            windows_process(
                "Codex.exe",
                101,
                100,
                r"C:\Users\test\AppData\Local\Programs\Codex\Codex.exe",
                r#""C:\Users\test\AppData\Local\Programs\Codex\Codex.exe" --type=renderer"#,
                "",
            ),
            windows_process(
                "ChatGPT.exe",
                200,
                1,
                r"C:\Program Files\WindowsApps\OpenAI.Codex_26.707.3748.0_x64__2p2nqsd0c76g0\app\ChatGPT.exe",
                r#""C:\Program Files\WindowsApps\OpenAI.Codex_26.707.3748.0_x64__2p2nqsd0c76g0\app\ChatGPT.exe""#,
                "",
            ),
            windows_process(
                "Codex.exe",
                201,
                200,
                r"C:\Program Files\WindowsApps\OpenAI.Codex_26.707.3748.0_x64__2p2nqsd0c76g0\app\resources\codex.exe",
                r#""C:\Program Files\WindowsApps\OpenAI.Codex_26.707.3748.0_x64__2p2nqsd0c76g0\app\resources\codex.exe" app-server"#,
                "",
            ),
        ];

        assert_eq!(
            classify_windows_codex_processes(&processes),
            (vec![100, 200], 0)
        );
    }

    #[test]
    fn post_switch_only_restarts_identified_windows_ide_app_servers() {
        let processes = vec![
            windows_process(
                "Codex.exe",
                10,
                1,
                r"C:\Users\test\codex.exe",
                r#""C:\Users\test\codex.exe" continue"#,
                "",
            ),
            windows_process(
                "Codex.exe",
                11,
                1,
                r"C:\Users\test\.vscode\extensions\openai.chatgpt\bin\codex.exe",
                r#""C:\Users\test\.vscode\extensions\openai.chatgpt\bin\codex.exe" app-server"#,
                "",
            ),
            windows_process(
                "Codex.exe",
                12,
                1,
                r"C:\Users\test\.antigravity\extensions\openai.chatgpt\codex.exe",
                r#""C:\Users\test\.antigravity\extensions\openai.chatgpt\codex.exe" app-server --analytics-default-enabled"#,
                "",
            ),
            windows_process(
                "Codex.exe",
                13,
                1,
                r"C:\Users\test\codex.exe",
                r#""C:\Users\test\codex.exe" app-server"#,
                "",
            ),
        ];
        assert_eq!(
            super::select_windows_ide_codex_helper_pids(&processes),
            vec![11, 12]
        );
    }

    #[test]
    fn ignores_stale_legacy_and_current_windows_roots() {
        let processes = vec![
            windows_process(
                "Codex.exe",
                100,
                1,
                r"C:\Users\test\AppData\Local\Programs\Codex\Codex.exe",
                r#""C:\Users\test\AppData\Local\Programs\Codex\Codex.exe""#,
                "",
            ),
            windows_process(
                "ChatGPT.exe",
                200,
                1,
                r"C:\Program Files\WindowsApps\OpenAI.Codex_26.707.3748.0_x64__2p2nqsd0c76g0\app\ChatGPT.exe",
                r#""C:\Program Files\WindowsApps\OpenAI.Codex_26.707.3748.0_x64__2p2nqsd0c76g0\app\ChatGPT.exe""#,
                "",
            ),
        ];

        assert_eq!(classify_windows_codex_processes(&processes), (vec![], 2));
    }

    #[test]
    fn windows_recovery_targets_only_the_desktop_tree() {
        let app = r"C:\Program Files\WindowsApps\OpenAI.Codex_1.0_x64__2p2nqsd0c76g0\app";
        let desktop_path = format!(r"{app}\ChatGPT.exe");
        let server_path = format!(r"{app}\resources\codex.exe");
        let server_command = format!(r#""{server_path}" app-server"#);
        let cli_path = r"C:\npm\codex.exe";
        let ide_path = r"C:\Users\test\.vscode\extensions\openai.chatgpt-1\bin\codex.exe";
        let ide_command = format!(r#""{ide_path}" app-server"#);
        let processes = [
            windows_process("ChatGPT.exe", 100, 1, &desktop_path, &desktop_path, "Codex"),
            windows_process("codex.exe", 101, 100, &server_path, &server_command, ""),
            windows_process("codex.exe", 200, 2, cli_path, "codex.exe resume", ""),
            windows_process("codex.exe", 300, 3, ide_path, &ide_command, ""),
        ];
        assert_eq!(
            super::select_windows_recovery_targets(&processes),
            std::collections::HashSet::from([100, 101])
        );
    }

    #[test]
    fn automatic_switch_counts_windows_terminal_cli_sessions() {
        let desktop_path = r"C:\Users\test\AppData\Local\Programs\Codex\Codex.exe";
        let desktop = windows_process("Codex.exe", 100, 1, desktop_path, desktop_path, "Codex");
        let stale = windows_process("Codex.exe", 101, 1, desktop_path, desktop_path, "");
        let packaged_path =
            r"C:\Program Files\WindowsApps\OpenAI.Codex_1.0_x64__2p2nqsd0c76g0\app\Codex.exe";
        let packaged = windows_process("Codex.exe", 102, 1, packaged_path, packaged_path, "");
        let cli_path = r"C:\npm\node_modules\@openai\codex\vendor\codex\codex.exe";
        let cli = windows_process("codex.exe", 200, 2, cli_path, "codex.exe resume", "");
        let server = windows_process("codex.exe", 201, 2, cli_path, "codex.exe app-server", "");
        let ide_path = r"C:\Users\test\.vscode\extensions\openai.chatgpt-1\bin\codex.exe";
        let ide = windows_process("codex.exe", 202, 2, ide_path, ide_path, "");
        let is_desktop = |path: &std::path::Path| path == std::path::Path::new(desktop_path);

        // The CLI alone does not block a manual switch, but must block an automatic one.
        assert_eq!(
            classify_windows_codex_processes(&[cli.clone()]),
            (vec![], 1)
        );
        assert_eq!(
            super::select_windows_cli_pids(&[cli.clone()], is_desktop),
            vec![200]
        );
        assert_eq!(
            super::select_windows_cli_pids(
                &[desktop, stale, packaged, cli, server, ide],
                is_desktop
            ),
            vec![200]
        );

        // Prompt text and folder names never hide a CLI.
        for command in [
            r#""C:\npm\codex.exe" "debug app-server startup""#,
            r#""C:\npm\codex.exe" "explain \" app-server \" here""#,
            r#"codex.exe -C C:\git\codex-switcher "fix .vscode settings""#,
        ] {
            let cli = windows_process("codex.exe", 300, 2, cli_path, command, "");
            assert_eq!(
                super::select_windows_cli_pids(&[cli], is_desktop),
                vec![300],
                "{command}"
            );
        }
        let server_command = r#""C:\npm\codex.exe" -c "a = 1" app-server --analytics"#;
        let server = windows_process("codex.exe", 301, 2, cli_path, server_command, "");
        assert!(super::select_windows_cli_pids(&[server], is_desktop).is_empty());
    }

    #[test]
    fn windows_codex_shortcut_filter_excludes_switcher() {
        assert!(super::is_windows_codex_shortcut_name("Codex.lnk"));
        assert!(super::is_windows_codex_shortcut_name("OpenAI Codex.lnk"));
        assert!(!super::is_windows_codex_shortcut_name("Codex Switcher.lnk"));
        assert!(!super::is_windows_codex_shortcut_name("codex-switcher.lnk"));
        assert!(!super::is_windows_codex_shortcut_name("Codex.txt"));
    }

    #[test]
    fn stress_close_modes_with_injected_processes() {
        for i in 0..100 {
            let force = i % 2 == 0;
            let result = super::close_codex_processes_with(
                false,
                force,
                false,
                || Ok(vec![101]),
                |_| Ok(vec![]),
                |pids, _, mode| {
                    assert_eq!(mode, force);
                    super::KillCodexProcessesResult {
                        targeted_count: pids.len(),
                        killed_pids: pids.to_vec(),
                        failed_pids: vec![],
                        reopen_token: Some("unused".into()),
                    }
                },
            )
            .unwrap();
            assert_eq!(result.killed_pids, vec![101]);
            assert!(result.reopen_token.is_none());
        }
        for _ in 0..30 {
            assert!(!super::wait_for_processes_to_exit(
                &[101],
                std::time::Duration::ZERO,
                |_| true
            ));
        }
    }

    #[test]
    fn automatic_close_rejects_mixed_desktop_and_terminal_sessions_before_termination() {
        let mut terminated = false;
        let err = super::close_codex_processes_with(
            true,
            false,
            true,
            || Ok(vec![101, 202]),
            |_| Ok(vec![super::desktop_reopen::test_captured_desktop(101)]),
            |_, _, _| {
                terminated = true;
                panic!("mixed sessions must not terminate any process")
            },
        )
        .unwrap_err();
        assert!(err.contains("cannot be reopened automatically"));
        assert!(!terminated);

        let err = super::close_codex_processes_with(
            true,
            false,
            true,
            || Ok(vec![101]),
            |_| Err("desktop inspection failed".into()),
            |_, _, _| panic!("capture failure must abort automatic close"),
        )
        .unwrap_err();
        assert_eq!(err, "desktop inspection failed");

        let closed = super::close_codex_processes_with(
            true,
            false,
            true,
            || Ok(vec![101, 102]),
            |_| {
                Ok(vec![
                    super::desktop_reopen::test_captured_desktop(101),
                    super::desktop_reopen::test_captured_desktop(102),
                ])
            },
            |pids, desktops, force| super::KillCodexProcessesResult {
                targeted_count: pids.len(),
                killed_pids: pids.to_vec(),
                failed_pids: if force { vec![1] } else { vec![] },
                reopen_token: (desktops.len() == 2).then(|| "token".into()),
            },
        )
        .unwrap();
        assert_eq!(closed.killed_pids, vec![101, 102]);
        assert_eq!(closed.reopen_token.as_deref(), Some("token"));

        let manual = super::close_codex_processes_with(
            true,
            false,
            false,
            || Ok(vec![101, 202]),
            |_| Ok(vec![super::desktop_reopen::test_captured_desktop(101)]),
            |pids, desktops, _| super::KillCodexProcessesResult {
                targeted_count: pids.len(),
                killed_pids: pids.to_vec(),
                failed_pids: vec![],
                reopen_token: (desktops.len() == 1).then(|| "manual-token".into()),
            },
        )
        .unwrap();
        assert_eq!(manual.killed_pids, vec![101, 202]);
        assert_eq!(manual.reopen_token.as_deref(), Some("manual-token"));
    }
}

#[cfg(any(windows, test))]
fn windows_has_descendant_matching<F>(
    root_pid: u32,
    processes: &[WindowsCodexProcess],
    mut predicate: F,
) -> bool
where
    F: FnMut(&WindowsCodexProcess) -> bool,
{
    let mut queue = vec![root_pid];
    let mut visited = HashSet::new();

    while let Some(parent_pid) = queue.pop() {
        for process in processes
            .iter()
            .filter(|process| process.parent_process_id == parent_pid)
        {
            if !visited.insert(process.process_id) {
                continue;
            }

            if predicate(process) {
                return true;
            }

            queue.push(process.process_id);
        }
    }

    false
}

/// Open the Codex desktop app if it is installed.
#[tauri::command]
pub async fn open_codex_app() -> Result<(), String> {
    let _operation = super::lifecycle::enter(None)?;
    let _auth = crate::auth::AUTH_OPERATION_LOCK.lock().await;
    tokio::task::spawn_blocking(|| {
        if desktop_reopen::ready_desktops()?.is_empty() {
            if find_codex_processes()
                .map_err(|e| e.to_string())?
                .0
                .is_empty()
            {
                open_codex_app_blocking()?;
            }
            desktop_reopen::wait_until_ready()?;
        }
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
}

fn open_codex_app_blocking() -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        if command_succeeds(Command::new("open").args(["-b", "com.openai.codex"])) {
            return Ok(());
        }

        if command_succeeds(Command::new("open").args(["-a", "Codex"])) {
            return Ok(());
        }

        return Err("Codex app is not installed or could not be opened".to_string());
    }

    #[cfg(windows)]
    {
        if open_windows_registered_app() {
            return Ok(());
        }

        if let Some(path) = find_windows_codex_app() {
            if spawn_windows_codex_exe(&path) {
                return Ok(());
            }
        }

        for shortcut in find_windows_codex_shortcuts() {
            if open_windows_shortcut(&shortcut) {
                return Ok(());
            }
        }

        return Err("Codex app is not installed or could not be opened".to_string());
    }

    #[allow(unreachable_code)]
    Err("Opening Codex app is only supported on macOS and Windows".to_string())
}

fn command_succeeds(command: &mut Command) -> bool {
    command
        .bounded_output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

#[cfg(windows)]
fn find_windows_codex_app() -> Option<std::path::PathBuf> {
    let mut candidates = Vec::new();

    for key in ["LOCALAPPDATA", "ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(base) = std::env::var_os(key) {
            let base = std::path::PathBuf::from(base);
            candidates.push(base.join("Programs").join("Codex").join("Codex.exe"));
            candidates.push(base.join("Programs").join("codex").join("Codex.exe"));
            candidates.push(base.join("Codex").join("Codex.exe"));
            candidates.push(base.join("OpenAI").join("Codex").join("Codex.exe"));
            candidates.push(
                base.join("OpenAI")
                    .join("Codex")
                    .join("bin")
                    .join("codex.exe"),
            );
            candidates.push(base.join("OpenAI Codex").join("Codex.exe"));
            candidates.push(base.join("Codex Desktop").join("Codex.exe"));
        }
    }

    candidates.extend(find_windows_codex_apps_in_programs());
    candidates.extend(find_windows_codex_apps_in_package_cache());

    candidates
        .into_iter()
        .find(|path| path.is_file() && looks_like_windows_desktop_app(path))
}

#[cfg(windows)]
fn looks_like_windows_desktop_app(path: &std::path::Path) -> bool {
    let Some(parent) = path.parent() else {
        return false;
    };

    if is_windows_openai_codex_bin(path) {
        return true;
    }

    parent.join("resources").join("app.asar").is_file()
        || parent.join("resources").join("app").is_dir()
        || parent.join("resources").is_dir()
}

#[cfg(windows)]
fn is_windows_openai_codex_bin(path: &std::path::Path) -> bool {
    let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };

    if !file_name.eq_ignore_ascii_case("codex.exe") {
        return false;
    }

    let normalized = path
        .to_string_lossy()
        .replace('/', "\\")
        .to_ascii_lowercase();
    normalized.contains("\\openai\\codex\\bin\\codex.exe")
}

#[cfg(windows)]
fn spawn_windows_codex_exe(path: &std::path::Path) -> bool {
    let mut command = Command::new(path);
    command.creation_flags(CREATE_NO_WINDOW);
    if let Some(parent) = path.parent() {
        command.current_dir(parent);
    }
    command.spawn().is_ok()
}

#[cfg(windows)]
fn open_windows_registered_app() -> bool {
    let script = r#"
$ErrorActionPreference = 'Stop'
$app = Get-StartApps |
  Where-Object {
    $name = [string]$_.Name
    $appId = [string]$_.AppID
    $text = ($name + ' ' + $appId).ToLowerInvariant()
    $isSwitcher = $text.Contains('codex switcher') -or $text.Contains('codex-switcher') -or $text.Contains('lampese')
    $isCodex = $name -eq 'Codex' -or $name -eq 'OpenAI Codex' -or $appId -like 'OpenAI.Codex*' -or ($text.Contains('openai') -and $text.Contains('codex'))
    $isCodex -and -not $isSwitcher
  } |
  Sort-Object @{ Expression = {
    if ($_.Name -eq 'Codex') { 0 }
    elseif ($_.Name -eq 'OpenAI Codex') { 1 }
    elseif ($_.AppID -like 'OpenAI.Codex*') { 2 }
    else { 3 }
  } }, Name |
  Select-Object -First 1
if ($null -eq $app) { exit 1 }
Start-Process ("shell:AppsFolder\" + $app.AppID)
"#;

    let mut command = Command::new("powershell.exe");
    command.creation_flags(CREATE_NO_WINDOW);
    command.args(["-NoProfile", "-NonInteractive", "-Command", script]);
    command_succeeds(&mut command)
}

#[cfg(windows)]
fn find_windows_codex_shortcuts() -> Vec<std::path::PathBuf> {
    let mut candidates = Vec::new();

    for key in ["APPDATA", "ProgramData"] {
        if let Some(base) = std::env::var_os(key) {
            let programs = std::path::PathBuf::from(base)
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs");
            candidates.push(programs.join("Codex.lnk"));
            candidates.push(programs.join("OpenAI").join("Codex.lnk"));
            collect_windows_codex_shortcuts(&programs, &mut candidates, 0);
        }
    }

    candidates
        .into_iter()
        .filter(|path| path.is_file())
        .collect()
}

#[cfg(windows)]
fn open_windows_shortcut(path: &std::path::Path) -> bool {
    let mut command = Command::new("cmd.exe");
    command.creation_flags(CREATE_NO_WINDOW);
    command.arg("/C").arg("start").arg("").arg(path);
    command_succeeds(&mut command)
}

#[cfg(windows)]
fn find_windows_codex_apps_in_programs() -> Vec<std::path::PathBuf> {
    let mut candidates = Vec::new();

    let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") else {
        return candidates;
    };

    let programs = std::path::PathBuf::from(local_app_data).join("Programs");
    collect_windows_codex_apps(&programs, &mut candidates, 0);
    candidates
}

#[cfg(windows)]
fn find_windows_codex_apps_in_package_cache() -> Vec<std::path::PathBuf> {
    let mut candidates = Vec::new();

    let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") else {
        return candidates;
    };

    let packages = std::path::PathBuf::from(local_app_data).join("Packages");
    let Ok(entries) = std::fs::read_dir(packages) else {
        return candidates;
    };

    for entry in entries.flatten() {
        let path = entry.path();
        let Some(dir_name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };

        if !dir_name.to_ascii_lowercase().starts_with("openai.codex_") {
            continue;
        }

        candidates.push(
            path.join("LocalCache")
                .join("Local")
                .join("OpenAI")
                .join("Codex")
                .join("bin")
                .join("codex.exe"),
        );
    }

    candidates
}

#[cfg(windows)]
fn collect_windows_codex_apps(
    dir: &std::path::Path,
    candidates: &mut Vec<std::path::PathBuf>,
    depth: usize,
) {
    if depth > 2 {
        return;
    }

    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };

    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_windows_codex_apps(&path, candidates, depth + 1);
            continue;
        }

        let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };

        if file_name.eq_ignore_ascii_case("Codex.exe") {
            candidates.push(path);
        }
    }
}

#[cfg(windows)]
fn collect_windows_codex_shortcuts(
    dir: &std::path::Path,
    candidates: &mut Vec<std::path::PathBuf>,
    depth: usize,
) {
    if depth > 3 {
        return;
    }

    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };

    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_windows_codex_shortcuts(&path, candidates, depth + 1);
            continue;
        }

        let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };

        if is_windows_codex_shortcut_name(file_name) {
            candidates.push(path);
        }
    }
}

#[cfg(any(windows, test))]
fn is_windows_codex_shortcut_name(file_name: &str) -> bool {
    if !file_name
        .rsplit_once('.')
        .is_some_and(|(_, extension)| extension.eq_ignore_ascii_case("lnk"))
    {
        return false;
    }

    let shortcut_name = file_name
        .rsplit_once('.')
        .map(|(name, _)| name)
        .unwrap_or(file_name)
        .to_ascii_lowercase();

    if shortcut_name.contains("codex switcher")
        || shortcut_name.contains("codex-switcher")
        || shortcut_name.contains("switcher")
    {
        return false;
    }

    shortcut_name == "codex"
        || shortcut_name.starts_with("codex ")
        || shortcut_name.contains("openai codex")
        || (shortcut_name.contains("openai") && shortcut_name.contains("codex"))
}

#[cfg(all(test, windows))]
mod native_parity_tests {
    use super::{
        classify_windows_codex_processes, read_windows_codex_processes_native,
        read_windows_codex_processes_with_powershell, select_windows_ide_codex_helper_pids,
        WindowsCodexProcess,
    };

    fn fields(
        processes: &[WindowsCodexProcess],
    ) -> Vec<(u32, u32, String, String, String, String)> {
        let mut fields: Vec<_> = processes
            .iter()
            .map(|process| {
                (
                    process.process_id,
                    process.parent_process_id,
                    process.name.to_ascii_lowercase(),
                    process.command_line.clone(),
                    process.executable_path.to_ascii_lowercase(),
                    process.main_window_title.clone(),
                )
            })
            .collect();
        fields.sort();
        fields
    }

    // Run with the Codex desktop app open and idle:
    // cargo test native_process_query_matches_powershell -- --ignored
    #[test]
    #[ignore = "reads the live process list; run manually on Windows"]
    fn native_process_query_matches_powershell() {
        // Helpers and window titles can change between the two queries, so retry
        // a few times before calling a difference real.
        let mut last = None;
        for _ in 0..3 {
            let native = read_windows_codex_processes_native().expect("native query fell back");
            let powershell = read_windows_codex_processes_with_powershell().unwrap();
            let same = fields(&native) == fields(&powershell)
                && classify_windows_codex_processes(&native)
                    == classify_windows_codex_processes(&powershell)
                && select_windows_ide_codex_helper_pids(&native)
                    == select_windows_ide_codex_helper_pids(&powershell);
            if same {
                let (active, _) = classify_windows_codex_processes(&native);
                assert!(
                    !active.is_empty(),
                    "no active Codex window found; open the Codex desktop app first"
                );
                return;
            }
            last = Some((fields(&native), fields(&powershell)));
        }
        let (native, powershell) = last.unwrap();
        assert_eq!(native, powershell, "native and PowerShell queries differ");
    }
}
