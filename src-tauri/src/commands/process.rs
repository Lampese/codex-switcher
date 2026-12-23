//! Process detection commands

use std::process::Command;
use std::time::{Duration, Instant};

#[path = "desktop_reopen.rs"]
mod desktop_reopen;
pub use desktop_reopen::*;

#[cfg(any(unix, windows, test))]
use anyhow::Context;

#[cfg(any(unix, test))]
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
    /// Whether every detected credential consumer is idle.
    pub can_switch: bool,
    /// An independent process must be closed by the user.
    pub blocked_reason: Option<String>,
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

#[cfg(any(unix, test))]
#[cfg_attr(not(unix), allow(dead_code))]
struct UnixProcessSnapshot {
    children_by_parent: HashMap<u32, Vec<u32>>,
    commands: HashMap<u32, String>,
}

#[derive(Default)]
struct CodexProcesses {
    desktop_pids: Vec<u32>,
    background_count: usize,
    independent_auth: bool,
    #[cfg(unix)]
    snapshot: Option<UnixProcessSnapshot>,
    #[cfg(windows)]
    windows_snapshot: Vec<WindowsCodexProcess>,
}

const CODEX_RUNNING_SWITCH_BLOCKED_PREFIX: &str = "Cannot switch accounts while ";
const INDEPENDENT_AUTH_BLOCK: &str =
    "Close the running Codex terminal, background session, or IDE app-server before changing Codex credentials";

impl CodexProcesses {
    fn info(self) -> CodexProcessInfo {
        CodexProcessInfo {
            count: self.desktop_pids.len(),
            background_count: self.background_count,
            can_switch: self.desktop_pids.is_empty() && !self.independent_auth,
            blocked_reason: self
                .independent_auth
                .then(|| INDEPENDENT_AUTH_BLOCK.to_owned()),
            pids: self.desktop_pids,
        }
    }

    fn require_no_independent_auth(&self) -> Result<(), String> {
        if self.independent_auth {
            return Err(INDEPENDENT_AUTH_BLOCK.into());
        }
        Ok(())
    }
}

/// Check for running Codex processes.
#[tauri::command]
pub async fn check_codex_processes() -> Result<CodexProcessInfo, String> {
    tokio::task::spawn_blocking(find_switch_processes)
        .await
        .map_err(|e| e.to_string())?
        .map(CodexProcesses::info)
}

fn find_switch_processes() -> Result<CodexProcesses, String> {
    let scan = || find_codex_processes().map_err(|e| e.to_string());
    // The synchronous credential guard also runs inside async commands. Let
    // Tokio hand off other tasks during the retry, including on tray switches.
    let inspect =
        || recheck_independent_auth(scan, || std::thread::sleep(Duration::from_millis(200)));
    match tokio::runtime::Handle::try_current() {
        Ok(handle) if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(inspect)
        }
        // A single-thread runtime cannot hand off work. Keep its strict guard.
        Ok(_) => scan(),
        Err(_) => inspect(),
    }
}

fn recheck_independent_auth(
    mut scan: impl FnMut() -> Result<CodexProcesses, String>,
    wait: impl FnOnce(),
) -> Result<CodexProcesses, String> {
    let initial = scan()?;
    if !initial.independent_auth {
        return Ok(initial);
    }
    // A short-lived CLI can exit during preflight. Recheck once and use
    // the entire new snapshot for both blocking and Desktop targeting.
    wait();
    scan()
}

pub(crate) fn ensure_codex_not_running() -> Result<(), String> {
    let processes = find_codex_processes().map_err(|e| e.to_string())?;
    ensure_no_codex_roots(&processes.desktop_pids)
}

#[cfg(not(test))]
pub(crate) fn ensure_codex_auth_idle() -> Result<(), String> {
    let processes = find_switch_processes()?;
    processes.require_no_independent_auth()?;
    ensure_no_codex_roots(&processes.desktop_pids)
}

fn ensure_no_codex_roots(pids: &[u32]) -> Result<(), String> {
    if pids.is_empty() {
        return Ok(());
    }

    Err(format!(
        "{CODEX_RUNNING_SWITCH_BLOCKED_PREFIX}{} Codex process{} running",
        pids.len(),
        if pids.len() == 1 { " is" } else { "es are" }
    ))
}

fn find_codex_sessions() -> Result<Vec<u32>, String> {
    let processes = find_switch_processes()?;
    processes.require_no_independent_auth()?;
    Ok(processes.desktop_pids)
}

pub(super) fn ensure_no_codex_sessions() -> Result<(), String> {
    if find_codex_sessions()?.is_empty() {
        Ok(())
    } else {
        Err("A Codex session is still running; automatic switch cancelled".into())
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
    automatic_switch: Option<super::account::AutomaticSwitchSelection>,
) -> Result<KillCodexProcessesResult, String> {
    let store_guard = if automatic_switch.is_some() {
        Some(
            crate::auth::lock_account_store()
                .await
                .map_err(|error| error.to_string())?,
        )
    } else {
        None
    };
    tokio::task::spawn_blocking(move || {
        let _store_guard = store_guard;
        close_codex_processes_with(
            reopen_desktop.unwrap_or(false),
            force_close.unwrap_or(false),
            require_all_desktops.unwrap_or(false) || automatic_switch.is_some(),
            find_switch_processes,
            desktop_reopen::capture_desktops,
            || {
                automatic_switch
                    .as_ref()
                    .map_or(Ok(()), super::account::check_automatic_switch_before_close)
            },
            terminate_codex_processes,
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

fn close_codex_processes_with(
    reopen_desktop: bool,
    force_close: bool,
    require_all_desktops: bool,
    mut find_processes: impl FnMut() -> Result<CodexProcesses, String>,
    capture_desktops: impl FnOnce(&[u32]) -> Result<Vec<desktop_reopen::CapturedDesktop>, String>,
    before_terminate: impl FnOnce() -> Result<(), String>,
    terminate: impl FnOnce(
        &CodexProcesses,
        &[u32],
        Vec<desktop_reopen::CapturedDesktop>,
        bool,
    ) -> KillCodexProcessesResult,
) -> Result<KillCodexProcessesResult, String> {
    let initial = find_processes()?;
    initial.require_no_independent_auth()?;
    let pids = initial.desktop_pids;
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
    let current = find_processes()?;
    current.require_no_independent_auth()?;
    if require_all_desktops && pids != current.desktop_pids {
        return Err("Codex processes changed before closing. Try the switch again".into());
    }
    let targets: Vec<_> = pids
        .into_iter()
        .filter(|pid| current.desktop_pids.contains(pid))
        .collect();
    #[cfg(windows)]
    let desktops = if reopen_desktop && force_close {
        desktop_reopen::with_window_placements(desktops)
    } else {
        desktops
    };
    before_terminate()?;
    Ok(terminate(&current, &targets, desktops, force_close))
}

#[cfg(windows)]
fn terminate_codex_processes(
    processes: &CodexProcesses,
    pids: &[u32],
    desktops: Vec<desktop_reopen::CapturedDesktop>,
    force_close: bool,
) -> KillCodexProcessesResult {
    let mut targets = windows_close_targets(pids, &processes.windows_snapshot);
    if !force_close {
        // Give Desktop a graceful shutdown before signalling any verified helpers.
        targets.rotate_right(pids.len());
    }

    terminate_windows_desktops(
        pids.len(),
        &targets,
        desktops,
        force_close,
        close_process,
        read_windows_codex_processes,
        Duration::from_secs(8),
    )
}

#[cfg(any(windows, test))]
fn terminate_windows_desktops(
    targeted_count: usize,
    pids: &[u32],
    desktops: Vec<desktop_reopen::CapturedDesktop>,
    force_close: bool,
    mut taskkill: impl FnMut(u32, bool) -> bool,
    mut snapshot: impl FnMut() -> anyhow::Result<Vec<WindowsCodexProcess>>,
    timeout: Duration,
) -> KillCodexProcessesResult {
    for &pid in pids {
        // Even a failed taskkill request can be followed by a delayed exit.
        let _ = taskkill(pid, force_close);
    }

    let started = Instant::now();
    let mut failed_pids = pids.to_vec();
    while !failed_pids.is_empty() {
        // A closing root can lose its window and helpers before its PID exits.
        // Only a complete snapshot can confirm exit, even for a forced close.
        if let Ok(processes) = snapshot() {
            failed_pids.retain(|pid| processes.iter().any(|p| p.process_id == *pid));
        }
        if failed_pids.is_empty() || started.elapsed() >= timeout {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let killed_pids: Vec<_> = pids
        .iter()
        .copied()
        .filter(|pid| !failed_pids.contains(pid))
        .collect();
    let reopen_token = desktop_reopen::remember_closed_desktops(desktops, &killed_pids);
    KillCodexProcessesResult {
        targeted_count,
        killed_pids,
        failed_pids,
        reopen_token,
    }
}

#[cfg(unix)]
fn terminate_codex_processes(
    processes: &CodexProcesses,
    pids: &[u32],
    desktops: Vec<desktop_reopen::CapturedDesktop>,
    force_close: bool,
) -> KillCodexProcessesResult {
    let targeted_count = pids.len();
    let mut killed_pids = Vec::new();
    let mut failed_pids = Vec::new();

    let snapshot = processes.snapshot.as_ref();

    let targets = desktop_close_targets(pids, snapshot);

    #[cfg(target_os = "macos")]
    let desktop_processes = if force_close {
        HashSet::new()
    } else {
        let desktop_roots = desktop_reopen::desktop_pids(&desktops);
        desktop_close_targets(&desktop_roots, snapshot)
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

        if close_process(pid, force_close) {
            killed_pids.push(pid);
        } else {
            failed_pids.push(pid);
        }
    }

    if !force_close {
        wait_for_processes_to_exit(&targets, Duration::from_secs(8));
        killed_pids = targets
            .iter()
            .copied()
            .filter(|pid| !process_exists(*pid))
            .collect();
        failed_pids = targets
            .iter()
            .copied()
            .filter(|pid| process_exists(*pid))
            .collect();
    }

    let reopen_token = desktop_reopen::remember_closed_desktops(desktops, &killed_pids);
    KillCodexProcessesResult {
        targeted_count,
        killed_pids,
        failed_pids,
        reopen_token,
    }
}

#[cfg(target_os = "macos")]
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

#[cfg(any(unix, test))]
fn desktop_close_targets(root_pids: &[u32], snapshot: Option<&UnixProcessSnapshot>) -> Vec<u32> {
    let Some(snapshot) = snapshot else {
        return root_pids.to_vec();
    };
    let mut targets = Vec::new();
    let mut visited = HashSet::new();
    for &root in root_pids {
        let bundle = snapshot
            .commands
            .get(&root)
            .and_then(|command| desktop_bundle_path(command));
        let start = targets.len();
        let mut pending = vec![root];
        while let Some(pid) = pending.pop() {
            if !visited.insert(pid) {
                continue;
            }
            targets.push(pid);
            if let (Some(bundle), Some(children)) = (bundle, snapshot.children_by_parent.get(&pid))
            {
                // Follow only Desktop-owned branches. A shell started in the
                // built-in terminal can launch the same binary as the app.
                pending.extend(children.iter().copied().filter(|child| {
                    snapshot
                        .commands
                        .get(child)
                        .is_some_and(|command| desktop_child_role(bundle, command))
                }));
            }
        }
        targets[start..].reverse();
    }
    targets
}

#[cfg(windows)]
pub(super) fn recovery_process_targets() -> Result<HashSet<u32>, String> {
    let processes = read_windows_codex_processes().map_err(|error| error.to_string())?;
    Ok(select_windows_recovery_targets(&processes))
}

#[cfg(any(windows, test))]
fn select_windows_recovery_targets(processes: &[WindowsCodexProcess]) -> HashSet<u32> {
    let (roots, _) = classify_windows_codex_processes(processes);
    windows_close_targets(&roots, processes)
        .into_iter()
        .collect()
}

#[cfg(any(unix, test))]
fn desktop_bundle_path(command: &str) -> Option<&str> {
    command
        .trim_start()
        .trim_start_matches('"')
        .rsplit_once(".app/Contents/MacOS/")
        .map(|(bundle, _)| bundle)
}

#[cfg(any(unix, test))]
fn desktop_child_arguments(rest: &str, quoted: bool) -> Option<&str> {
    let rest = if quoted {
        rest.strip_prefix('"')?
    } else {
        rest
    };
    if rest.starts_with(char::is_whitespace) {
        rest.split_whitespace().next()
    } else {
        None
    }
}

#[cfg(any(unix, test))]
fn desktop_child_role(bundle: &str, command: &str) -> bool {
    let command = command.trim_start();
    let quoted = command.starts_with('"');
    let Some(path_and_arguments) = command
        .trim_start_matches('"')
        .strip_prefix(bundle)
        .and_then(|rest| rest.strip_prefix(".app/Contents/"))
    else {
        return false;
    };
    if let Some(rest) = path_and_arguments.strip_prefix("Resources/codex") {
        return matches!(
            desktop_child_arguments(rest, quoted),
            Some("app-server" | "exec-server")
        );
    }
    let Some((helper_bundle, executable)) = path_and_arguments
        .strip_prefix("Frameworks/")
        .and_then(|rest| rest.split_once(".app/Contents/MacOS/"))
    else {
        return false;
    };
    let name = helper_bundle.rsplit('/').next().unwrap_or_default();
    let known_name = ["Codex Helper", "Codex (", "ChatGPT Helper", "ChatGPT ("]
        .iter()
        .any(|prefix| name.starts_with(prefix));
    known_name
        && executable
            .strip_prefix(name)
            .and_then(|rest| desktop_child_arguments(rest, quoted))
            .is_some_and(|arg| {
                matches!(
                    arg,
                    "--type=renderer"
                        | "--type=utility"
                        | "--type=gpu-process"
                        | "--type=zygote"
                        | "--type=crashpad-handler"
                )
            })
}

#[cfg(target_os = "macos")]
pub(crate) fn recovery_process_targets() -> Result<Vec<u32>, String> {
    let processes = find_switch_processes()?;
    processes.require_no_independent_auth()?;
    Ok(expand_process_targets(
        &processes.desktop_pids,
        processes.snapshot.as_ref(),
    ))
}

#[cfg(unix)]
fn read_unix_process_snapshot() -> anyhow::Result<UnixProcessSnapshot> {
    let output = Command::new("ps")
        .args(["-axwwo", "pid=,ppid=,uid=,command="])
        .output()
        .context("Could not inspect running Codex processes")?;
    anyhow::ensure!(
        output.status.success(),
        "Could not inspect running Codex processes"
    );
    let uid = current_unix_uid()
        .context("Could not determine the current user for Codex process detection")?;
    parse_unix_process_snapshot(&String::from_utf8_lossy(&output.stdout), uid)
}

#[cfg(any(unix, test))]
fn parse_unix_process_snapshot(
    stdout: &str,
    current_uid: u32,
) -> anyhow::Result<UnixProcessSnapshot> {
    let mut snapshot = UnixProcessSnapshot {
        children_by_parent: HashMap::new(),
        commands: HashMap::new(),
    };

    for line in stdout.lines().filter(|line| !line.trim().is_empty()) {
        let malformed = || anyhow::anyhow!("Could not parse the running process list");
        let (pid, rest) = line
            .trim()
            .split_once(char::is_whitespace)
            .ok_or_else(malformed)?;
        let (parent, rest) = rest
            .trim_start()
            .split_once(char::is_whitespace)
            .ok_or_else(malformed)?;
        let (uid, command) = rest
            .trim_start()
            .split_once(char::is_whitespace)
            .ok_or_else(malformed)?;
        let (pid, parent, uid) = (
            pid.parse().map_err(|_| malformed())?,
            parent.parse().map_err(|_| malformed())?,
            uid.parse::<u32>().map_err(|_| malformed())?,
        );
        if uid != current_uid {
            continue;
        }
        snapshot
            .children_by_parent
            .entry(parent)
            .or_default()
            .push(pid);
        snapshot
            .commands
            .insert(pid, command.trim_start().to_owned());
    }

    anyhow::ensure!(
        !snapshot.commands.is_empty(),
        "Could not inspect running Codex processes"
    );
    Ok(snapshot)
}

fn close_process(pid: u32, force: bool) -> bool {
    #[cfg(unix)]
    {
        let killed = Command::new("/bin/kill")
            .arg(if force { "-9" } else { "-TERM" })
            .arg(pid.to_string())
            .status()
            .map(|status| status.success())
            .unwrap_or(false);
        return killed || !process_exists(pid);
    }

    #[cfg(windows)]
    {
        let session = super::windows_native::process_session_id(std::process::id());
        if !session.is_ok_and(|session| {
            super::windows_native::process_session_id(pid).ok() == Some(session)
        }) {
            return false;
        }
        let mut command = Command::new("taskkill");
        command.creation_flags(CREATE_NO_WINDOW);
        if force {
            command.arg("/F");
        }
        return command
            .args(["/PID", &pid.to_string()])
            .status()
            .map(|status| status.success())
            .unwrap_or(false);
    }

    #[allow(unreachable_code)]
    false
}

#[cfg(target_os = "macos")]
fn request_macos_codex_quit() -> bool {
    Command::new("/usr/bin/osascript")
        .args(["-e", r#"tell application id "com.openai.codex" to quit"#])
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

#[cfg(unix)]
fn wait_for_processes_to_exit(pids: &[u32], timeout: Duration) {
    let started = Instant::now();
    while pids.iter().any(|pid| process_exists(*pid)) && started.elapsed() < timeout {
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[cfg(unix)]
fn current_unix_uid() -> Option<u32> {
    Command::new("id")
        .arg("-u")
        .output()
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

#[cfg(unix)]
fn process_exists(pid: u32) -> bool {
    Command::new("ps")
        .arg("-p")
        .arg(pid.to_string())
        .args(["-o", "pid="])
        .output()
        .map(|output| {
            output.status.success()
                && String::from_utf8_lossy(&output.stdout)
                    .split_whitespace()
                    .any(|value| value == pid.to_string())
        })
        .unwrap_or(false)
}

fn find_codex_processes() -> anyhow::Result<CodexProcesses> {
    #[cfg(unix)]
    {
        let snapshot = read_unix_process_snapshot()?;
        let names = read_unix_process_names()?;
        let mut processes = classify_unix_codex_processes(&snapshot, &names);
        processes.snapshot = Some(snapshot);
        return Ok(processes);
    }

    #[cfg(windows)]
    {
        let processes = read_windows_codex_processes()?;
        let (desktop_pids, background_count) = classify_windows_codex_processes(&processes);
        let independent_auth = windows_independent_auth(&processes, &desktop_pids)
            || !select_windows_cli_pids(&processes, desktop_reopen::has_desktop_resources)
                .is_empty();
        return Ok(CodexProcesses {
            desktop_pids,
            background_count,
            independent_auth,
            windows_snapshot: processes,
        });
    }

    #[allow(unreachable_code)]
    Ok(CodexProcesses::default())
}

#[cfg(any(unix, test))]
fn classify_unix_codex_processes(
    snapshot: &UnixProcessSnapshot,
    names: &HashMap<u32, String>,
) -> CodexProcesses {
    let mut processes = CodexProcesses::default();
    for (pid, command) in &snapshot.commands {
        let name = names.get(pid).map(String::as_str);
        #[cfg(target_os = "macos")]
        let bundle = read_macos_app_bundle_identifier(command, name);
        #[cfg(not(target_os = "macos"))]
        let bundle: Option<String> = None;
        if is_macos_codex_desktop_process(command, name, bundle.as_deref()) {
            processes.desktop_pids.push(*pid);
        }
    }
    processes.desktop_pids.sort_unstable();
    let managed = desktop_close_targets(&processes.desktop_pids, Some(snapshot));
    processes.independent_auth = snapshot.commands.iter().any(|(pid, command)| {
        let exe = command
            .split_whitespace()
            .next()
            .unwrap_or("")
            .trim_matches('"');
        let is_codex = names
            .get(pid)
            .is_some_and(|name| name.eq_ignore_ascii_case("codex"))
            || exe
                .rsplit('/')
                .next()
                .is_some_and(|exe| exe.eq_ignore_ascii_case("codex"));
        let bundled_cli = processes.desktop_pids.iter().any(|root| {
            let bundle = snapshot
                .commands
                .get(root)
                .and_then(|command| desktop_bundle_path(command));
            bundle.is_some_and(|bundle| {
                command
                    .trim_start()
                    .trim_start_matches('"')
                    .strip_prefix(bundle)
                    .and_then(|rest| rest.strip_prefix(".app/Contents/Resources/codex"))
                    .is_some_and(|rest| {
                        rest.is_empty()
                            || rest.starts_with('"')
                            || rest.starts_with(char::is_whitespace)
                    })
            })
        });
        (is_codex || bundled_cli) && !managed.contains(pid)
    });
    processes
}

#[cfg(unix)]
fn read_unix_process_names() -> anyhow::Result<HashMap<u32, String>> {
    let output = Command::new("ps")
        .args(["-axo", "pid=,ucomm="])
        .output()
        .context("Could not inspect running Codex process names")?;
    anyhow::ensure!(
        output.status.success(),
        "Could not inspect running Codex process names"
    );

    let names: HashMap<_, _> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let (pid, name) = line.trim().split_once(char::is_whitespace)?;
            Some((pid.parse().ok()?, name.trim().to_owned()))
        })
        .collect();
    anyhow::ensure!(
        !names.is_empty(),
        "Could not inspect running Codex process names"
    );
    Ok(names)
}

#[cfg(any(unix, test))]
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

#[cfg(test)]
fn windows_auth_process_running(processes: &[WindowsCodexProcess]) -> bool {
    windows_independent_auth(processes, &classify_windows_codex_processes(processes).0)
}

#[cfg(any(windows, test))]
fn windows_independent_auth(processes: &[WindowsCodexProcess], desktop_pids: &[u32]) -> bool {
    let managed = windows_close_targets(desktop_pids, processes);
    processes.iter().any(|process| {
        process.name.eq_ignore_ascii_case("codex.exe")
            && !managed.contains(&process.process_id)
            && !(is_windows_legacy_desktop(&windows_process_path(process))
                && windows_first_argument(&process.command_line).is_none())
    })
}

#[cfg(any(windows, test))]
fn windows_close_targets(desktop_pids: &[u32], processes: &[WindowsCodexProcess]) -> Vec<u32> {
    let mut targets: Vec<_> = processes
        .iter()
        .filter(|child| {
            desktop_pids
                .iter()
                .filter_map(|pid| processes.iter().find(|root| root.process_id == *pid))
                .any(|root| {
                    (windows_electron_role(root, child).is_some()
                        || windows_bundled_backend(root, child))
                        && windows_has_descendant_matching(root.process_id, processes, |entry| {
                            entry.process_id == child.process_id
                        })
                })
        })
        .map(|child| child.process_id)
        .collect();
    targets.extend_from_slice(desktop_pids);
    targets
}

#[cfg(any(windows, test))]
fn windows_electron_role<'a>(
    root: &WindowsCodexProcess,
    child: &'a WindowsCodexProcess,
) -> Option<&'a str> {
    let role = windows_first_argument(&child.command_line)?.strip_prefix("--type=")?;
    let root_path = windows_process_path(root);
    (root.process_id != child.process_id
        && !root_path.is_empty()
        && root_path == windows_process_path(child)
        && matches!(
            role,
            "renderer" | "utility" | "gpu-process" | "zygote" | "crashpad-handler"
        ))
    .then_some(role)
}

#[cfg(any(windows, test))]
fn windows_bundled_backend(root: &WindowsCodexProcess, child: &WindowsCodexProcess) -> bool {
    let root_path = windows_process_path(root);
    let Some((directory, _)) = root_path.rsplit_once('\\') else {
        return false;
    };
    windows_process_path(child).strip_prefix(directory) == Some("\\resources\\codex.exe")
        && windows_backend_command(&child.command_line)
}

// Desktop passes configuration and feature overrides before the subcommand.
// Never search later arguments: a CLI prompt or option value can name a server.
#[cfg(any(windows, test))]
fn windows_backend_command(command: &str) -> bool {
    let Some(mut args) = windows_command_arguments(command) else {
        return false;
    };
    loop {
        match take_windows_argument(&mut args) {
            Some("app-server" | "exec-server") => return true,
            Some("-c" | "--config" | "--enable" | "--disable") => {
                if !take_windows_argument(&mut args)
                    .is_some_and(|value| !value.is_empty() && !value.starts_with('-'))
                {
                    return false;
                }
            }
            _ => return false,
        }
    }
}

// Only argument boundaries matter here. An odd run of backslashes escapes
// the following quote, so spaces inside a quoted config stay part of its value.
#[cfg(any(windows, test))]
fn take_windows_argument<'a>(args: &mut &'a str) -> Option<&'a str> {
    let input = args.trim_start_matches([' ', '\t']);
    let mut quoted = false;
    let mut escaped = false;
    let mut end = input.len();
    for (i, ch) in input.char_indices() {
        match ch {
            ' ' | '\t' if !quoted => {
                end = i;
                break;
            }
            '"' if !escaped => quoted = !quoted,
            _ => {}
        }
        escaped = ch == '\\' && !escaped;
    }
    if quoted || end == 0 {
        return None;
    }
    *args = &input[end..];
    let token = &input[..end];
    Some(
        token
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .unwrap_or(token),
    )
}

#[cfg(any(windows, test))]
fn windows_process_path(process: &WindowsCodexProcess) -> String {
    let path = process.executable_path.trim();
    normalize_windows_path(if path.is_empty() {
        windows_command_executable_path(&process.command_line).unwrap_or("")
    } else {
        path
    })
}

#[cfg(any(windows, test))]
fn windows_first_argument(command: &str) -> Option<&str> {
    windows_command_arguments(command)?
        .split_whitespace()
        .next()
}

#[cfg(any(windows, test))]
fn windows_command_arguments(command: &str) -> Option<&str> {
    let command = command.trim_start();
    if let Some(quoted) = command.strip_prefix('"') {
        Some(quoted.split_once('"')?.1)
    } else {
        Some(command.split_once(char::is_whitespace)?.1)
    }
}

#[cfg(any(windows, test))]
fn is_windows_legacy_desktop(path: &str) -> bool {
    path.ends_with("\\programs\\codex\\codex.exe")
        || (path.contains("\\windowsapps\\openai.codex_")
            && path.contains("__2p2nqsd0c76g0\\app\\codex.exe"))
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
$sessionId = (Get-Process -ErrorAction Stop -Id $PID).SessionId
Get-CimInstance -ErrorAction Stop -ClassName Win32_Process -Filter "SessionId = $sessionId AND (Name='Codex.exe' OR Name='ChatGPT.exe')" |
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
        .output()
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
        let path = windows_process_path(process);
        if is_ide_plugin_process(&path) {
            ignored_count += 1;
            continue;
        }

        let has_window = !process.main_window_title.trim().is_empty();
        let has_renderer =
            windows_has_descendant_matching(process.process_id, processes, |child| {
                windows_electron_role(process, child) == Some("renderer")
            });
        let has_app_server =
            windows_has_descendant_matching(process.process_id, processes, |child| {
                windows_bundled_backend(process, child)
            });
        let known_desktop =
            is_windows_legacy_desktop(&path) || is_windows_codex_package_chatgpt_process(process);
        if (has_window && known_desktop) || has_renderer || has_app_server {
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
    let path = windows_process_path(process);
    if process.command_line.trim_start().starts_with("--type=")
        || windows_first_argument(&process.command_line)
            .is_some_and(|arg| arg.starts_with("--type="))
    {
        return false;
    }

    if name == "codex.exe" {
        return !path.ends_with("\\resources\\codex.exe");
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
    use super::is_macos_codex_desktop_process;
    use super::{
        classify_windows_codex_processes, is_windows_codex_root_process,
        parse_windows_codex_processes, WindowsCodexProcess,
    };

    #[test]
    fn windows_failed_force_close_captures_desktop_after_delayed_exit() {
        let mut probes = 0;
        let result = super::terminate_windows_desktops(
            1,
            &[101],
            vec![super::desktop_reopen::test_captured_desktop(101)],
            true,
            |pid, force| {
                assert_eq!(pid, 101);
                assert!(force);
                false
            },
            || {
                probes += 1;
                Ok(if probes == 1 {
                    vec![windows_process("Codex.exe", 101, 0, "", "", "")]
                } else {
                    vec![]
                })
            },
            super::Duration::from_secs(8),
        );
        assert_eq!(probes, 2);
        assert_eq!(result.killed_pids, vec![101]);
        assert!(result.failed_pids.is_empty());
        assert!(result.reopen_token.is_some());
    }

    #[test]
    fn windows_successful_force_close_requires_verified_exit() {
        for snapshot in [
            Ok(vec![windows_process("Codex.exe", 101, 0, "", "", "")]),
            Err(anyhow::anyhow!("snapshot failed")),
        ] {
            let mut snapshot = Some(snapshot);
            let result = super::terminate_windows_desktops(
                1,
                &[101],
                vec![super::desktop_reopen::test_captured_desktop(101)],
                true,
                |_, _| true,
                || snapshot.take().unwrap(),
                super::Duration::ZERO,
            );
            assert!(result.killed_pids.is_empty());
            assert_eq!(result.failed_pids, vec![101]);
            assert!(result.reopen_token.is_none());
        }
    }

    #[test]
    fn transient_auth_blocker_uses_the_whole_fresh_snapshot() {
        let mut scans = [true, false].into_iter();
        let current = super::recheck_independent_auth(
            || {
                let independent_auth = scans.next().unwrap();
                Ok(super::CodexProcesses {
                    desktop_pids: vec![if independent_auth { 10 } else { 20 }],
                    independent_auth,
                    ..Default::default()
                })
            },
            || {},
        )
        .unwrap();
        current.require_no_independent_auth().unwrap();
        let info = current.info();
        assert_eq!(info.pids, vec![20]);
        assert!(!info.can_switch);
        assert!(info.blocked_reason.is_none());

        super::recheck_independent_auth(
            || Ok(super::CodexProcesses::default()),
            || panic!("an idle snapshot needs no delay"),
        )
        .unwrap();
    }

    #[test]
    fn persistent_auth_blocker_and_failed_scans_still_block_switching() {
        let blocked = || {
            Ok(super::CodexProcesses {
                independent_auth: true,
                ..Default::default()
            })
        };
        let mut samples = [blocked(), blocked()].into_iter();
        let current = super::recheck_independent_auth(|| samples.next().unwrap(), || {}).unwrap();
        assert_eq!(samples.len(), 0);
        assert!(current.require_no_independent_auth().is_err());
        assert!(current.info().blocked_reason.is_some());

        for mut samples in [
            vec![Err("initial scan failed".to_owned())].into_iter(),
            vec![blocked(), Err("rescan failed".to_owned())].into_iter(),
        ] {
            assert!(super::recheck_independent_auth(|| samples.next().unwrap(), || {}).is_err());
        }
    }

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
    fn terminal_and_app_servers_block_credential_writes() {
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
        for process in &processes {
            assert!(super::windows_auth_process_running(std::slice::from_ref(
                process
            )));
        }
        assert!(super::windows_auth_process_running(&[windows_process(
            "Codex.exe",
            14,
            1,
            "C:/Users/test/Codex.exe",
            r#"Codex.exe exec "explain --type=renderer""#,
            "",
        )]));
    }

    #[test]
    fn unix_desktop_can_close_only_its_bundled_processes() {
        let desktop = "10 1 100 /Applications/Codex.app/Contents/MacOS/Codex";
        let backend = "11 10 100 /Applications/Codex.app/Contents/Resources/codex app-server";
        let terminal = "12 10 100 /opt/bin/codex exec";
        let ide = "13 1 100 /home/test/.vscode/extensions/openai.chatgpt/bin/codex app-server";
        let unrelated = "14 10 100 /usr/bin/python command";
        let names = [
            (10, "Codex".into()),
            (11, "codex".into()),
            (12, "codex".into()),
        ]
        .into();
        let classify = |rows: &[&str]| {
            let snapshot = super::parse_unix_process_snapshot(&rows.join("\n"), 100).unwrap();
            let processes = super::classify_unix_codex_processes(&snapshot, &names);
            let targets = super::desktop_close_targets(&processes.desktop_pids, Some(&snapshot));
            (processes, targets)
        };
        let foreign_desktop = "20 1 200 /Applications/Codex.app/Contents/MacOS/Codex";
        let foreign_backend =
            "21 10 200 /Applications/Codex.app/Contents/Resources/codex app-server";
        let foreign_cli = "22 1 200 /usr/local/bin/codex exec";
        let (known, targets) = classify(&[
            desktop,
            backend,
            unrelated,
            foreign_desktop,
            foreign_backend,
            foreign_cli,
        ]);
        assert_eq!(known.desktop_pids, vec![10]);
        assert!(!known.independent_auth);
        assert_eq!(targets, vec![11, 10]);
        let (mixed, targets) = classify(&[desktop, backend, terminal, ide, unrelated]);
        assert!(mixed.require_no_independent_auth().is_err());
        assert!(!mixed.info().can_switch);
        assert_eq!(targets, vec![11, 10]);
        assert!(classify(&[backend]).0.independent_auth);
        assert!(super::parse_unix_process_snapshot("", 100).is_err());
        assert!(super::parse_unix_process_snapshot("10 1 ? /usr/local/bin/codex", 100).is_err());
    }

    #[test]
    fn unix_bundled_cli_from_the_desktop_terminal_is_independent() {
        let desktop = "10 1 100 /Applications/Work Tools/Codex.app/Contents/MacOS/Codex";
        let backend =
            "11 10 100 /Applications/Work Tools/Codex.app/Contents/Resources/codex app-server";
        let renderer = "12 10 100 /Applications/Work Tools/Codex.app/Contents/Frameworks/Codex Helper (Renderer).app/Contents/MacOS/Codex Helper (Renderer) --type=renderer";
        let shell = "13 10 100 /bin/zsh";
        let unrelated =
            "19 10 100 /Applications/Work Tools/Codex.app/Contents/Resources/diagnostics";
        let foreign = "20 10 200 /Applications/Work Tools/Codex.app/Contents/Resources/codex exec";
        let names = [(10, "Codex".into()), (11, "codex".into())].into();
        for (cli, blocked) in [
            ("", false),
            ("14 13 100 /Applications/Work Tools/Codex.app/Contents/Resources/codex exec", true),
            ("14 13 100 /Applications/Work Tools/Codex.app/Contents/Resources/codex", true),
            ("14 13 100 /Applications/Work Tools/Codex.app/Contents/Resources/codex app-server", true),
            ("14 10 100 /Applications/Work Tools/Codex.app/Contents/Resources/codex exec \"app-server\"", true),
        ] {
            let list = [desktop, backend, renderer, shell, unrelated, foreign, cli].join("\n");
            let snapshot = super::parse_unix_process_snapshot(&list, 100).unwrap();
            let processes = super::classify_unix_codex_processes(&snapshot, &names);
            assert_eq!(processes.independent_auth, blocked, "{cli}");
            let mut targets = super::desktop_close_targets(&processes.desktop_pids, Some(&snapshot));
            targets.sort_unstable();
            assert_eq!(targets, [10, 11, 12]);
        }
    }

    #[test]
    fn desktop_backend_is_not_independent_but_orphans_and_ide_are() {
        let app = windows_process(
            "Codex.exe",
            20,
            1,
            r"C:\Users\test\AppData\Local\Programs\Codex\Codex.exe",
            r"C:\Users\test\AppData\Local\Programs\Codex\Codex.exe",
            "Codex Desktop",
        );
        let backend = windows_process(
            "Codex.exe",
            21,
            20,
            r"C:\Users\test\AppData\Local\Programs\Codex\resources\codex.exe",
            r"C:\Users\test\AppData\Local\Programs\Codex\resources\codex.exe app-server",
            "",
        );
        let ide = windows_process(
            "Codex.exe",
            30,
            1,
            r"C:\Users\test\.vscode\extensions\openai.chatgpt\bin\codex.exe",
            r"C:\Users\test\.vscode\extensions\openai.chatgpt\bin\codex.exe app-server",
            "",
        );
        let mut renderer = app.clone();
        renderer.process_id = 22;
        renderer.parent_process_id = app.process_id;
        renderer.command_line.push_str(" --type=renderer");
        renderer.main_window_title.clear();
        let mut interactive = backend.clone();
        interactive.process_id = 23;
        interactive.command_line = r#""C:\Users\test\AppData\Local\Programs\Codex\resources\codex.exe" exec "explain --type=renderer""#.into();
        let desktop_tree = [app.clone(), backend.clone(), renderer.clone()];
        assert!(!super::windows_auth_process_running(&desktop_tree));
        assert_eq!(
            super::windows_close_targets(&[20], &desktop_tree),
            vec![21, 22, 20]
        );
        assert!(super::windows_auth_process_running(&[
            app.clone(),
            renderer,
            interactive
        ]));
        assert!(super::windows_auth_process_running(&[
            app,
            backend.clone(),
            ide
        ]));
        assert!(super::windows_auth_process_running(&[backend]));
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
    fn windows_desktop_servers_accept_global_options_but_not_cli_arguments() {
        let app = r"C:\Program Files\WindowsApps\OpenAI.Codex_1.0_x64__2p2nqsd0c76g0\app";
        let desktop = format!(r"{app}\ChatGPT.exe");
        let backend = format!(r"{app}\resources\codex.exe");
        let child = |pid, parent, args: &str| {
            windows_process(
                "codex.exe",
                pid,
                parent,
                &backend,
                &format!(r#""{backend}" {args}"#),
                "",
            )
        };
        let mut tree = vec![
            windows_process(
                "ChatGPT.exe",
                100,
                1,
                &desktop,
                &format!(r#""{desktop}""#),
                "Codex",
            ),
            windows_process(
                "ChatGPT.exe",
                101,
                100,
                &desktop,
                &format!(r#""{desktop}" --type=utility"#),
                "",
            ),
            child(
                102,
                101,
                r#"-c "setting=\"two words\"" app-server --analytics"#,
            ),
            child(
                103,
                100,
                r#"-c a=1 --enable feature -c "b = 2" exec-server"#,
            ),
        ];
        assert!(!super::windows_auth_process_running(&tree));
        assert_eq!(
            super::select_windows_recovery_targets(&tree),
            std::collections::HashSet::from([100, 101, 102, 103])
        );
        for args in [
            r#"exec "explain app-server""#,
            r#"-c "name=foo app-server bar" resume"#,
            "-c a=1 exec app-server",
            "--enable exec-server",
            "-C app-server",
            "-- app-server",
            "-c --enable app-server",
            r#"-c "unterminated app-server"#,
        ] {
            tree.push(child(104, 100, args));
            assert!(super::windows_auth_process_running(&tree), "{args}");
            assert!(!super::select_windows_recovery_targets(&tree).contains(&104));
            tree.pop();
        }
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
            windows_process("codex.exe", 201, 100, cli_path, "codex.exe resume", ""),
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

        // A terminal CLI is an independent session, never a Desktop close target.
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
    fn automatic_close_rechecks_new_independent_clients_and_rejects_changed_login() {
        for independent_client in [true, false] {
            let mut scans = 0;
            let error = super::close_codex_processes_with(
                true,
                false,
                true,
                || {
                    scans += 1;
                    Ok(super::CodexProcesses {
                        desktop_pids: vec![101],
                        independent_auth: independent_client && scans > 1,
                        ..Default::default()
                    })
                },
                |_| Ok(vec![super::desktop_reopen::test_captured_desktop(101)]),
                || {
                    assert!(!independent_client);
                    Err("Source changed before closing".into())
                },
                |_, _, _, _| {
                    panic!("A changed login or process snapshot must abort before termination")
                },
            )
            .unwrap_err();
            assert_eq!(scans, 2);
            assert!(error.contains(if independent_client {
                "IDE app-server"
            } else {
                "Source changed"
            }));
        }
    }

    #[test]
    fn automatic_close_rejects_mixed_desktop_and_terminal_sessions_before_termination() {
        let mut terminated = false;
        let err = super::close_codex_processes_with(
            true,
            false,
            true,
            || {
                Ok(super::CodexProcesses {
                    desktop_pids: vec![101, 202],
                    ..Default::default()
                })
            },
            |_| Ok(vec![super::desktop_reopen::test_captured_desktop(101)]),
            || Ok(()),
            |_, _, _, _| {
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
            || {
                Ok(super::CodexProcesses {
                    desktop_pids: vec![101],
                    ..Default::default()
                })
            },
            |_| Err("desktop inspection failed".into()),
            || Ok(()),
            |_, _, _, _| panic!("capture failure must abort automatic close"),
        )
        .unwrap_err();
        assert_eq!(err, "desktop inspection failed");

        let closed = super::close_codex_processes_with(
            true,
            false,
            true,
            || {
                Ok(super::CodexProcesses {
                    desktop_pids: vec![101, 102],
                    ..Default::default()
                })
            },
            |_| {
                Ok(vec![
                    super::desktop_reopen::test_captured_desktop(101),
                    super::desktop_reopen::test_captured_desktop(102),
                ])
            },
            || Ok(()),
            |_, pids, desktops, force| super::KillCodexProcessesResult {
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
            || {
                Ok(super::CodexProcesses {
                    desktop_pids: vec![101, 202],
                    ..Default::default()
                })
            },
            |_| Ok(vec![super::desktop_reopen::test_captured_desktop(101)]),
            || Ok(()),
            |_, pids, desktops, _| super::KillCodexProcessesResult {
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
    tokio::task::spawn_blocking(open_codex_app_blocking)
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
        .status()
        .map(|status| status.success())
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
        read_windows_codex_processes_with_powershell, windows_auth_process_running,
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
                && windows_auth_process_running(&native)
                    == windows_auth_process_running(&powershell);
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
