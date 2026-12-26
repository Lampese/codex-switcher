//! Reopen only desktop apps observed immediately before a force close.
//! Launch targets stay in the backend; the frontend receives a one-use token.

#[cfg(any(windows, target_os = "macos"))]
use super::BoundedCommand;
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[cfg(windows)]
#[path = "windows_window_placement.rs"]
mod windows_window_placement;
#[cfg(windows)]
use windows_window_placement::{restore_windows, WindowPlacement, WindowProcess};

#[derive(Debug, Clone, PartialEq, Eq)]
enum DesktopTarget {
    #[cfg(any(target_os = "macos", test))]
    MacBundle(String),
    #[cfg(any(windows, test))]
    WindowsExecutable(String),
    #[cfg(any(windows, test))]
    WindowsAppId(String),
}

#[derive(Clone)]
pub(super) struct CapturedDesktop {
    pid: u32,
    target: DesktopTarget,
    #[cfg(windows)]
    window_placement: Option<WindowPlacement>,
    #[cfg(windows)]
    windows_executable: String,
}

#[cfg(any(target_os = "macos", windows, test))]
impl CapturedDesktop {
    fn new(pid: u32, target: DesktopTarget) -> Self {
        Self {
            pid,
            target,
            #[cfg(windows)]
            window_placement: None,
            #[cfg(windows)]
            windows_executable: String::new(),
        }
    }
}

#[cfg(target_os = "macos")]
pub(super) fn desktop_pids(desktops: &[CapturedDesktop]) -> Vec<u32> {
    desktops.iter().map(|desktop| desktop.pid).collect()
}

pub(super) fn ensure_all_roots_supported(
    pids: &[u32],
    desktops: &[CapturedDesktop],
) -> Result<(), String> {
    let supported: std::collections::HashSet<u32> =
        desktops.iter().map(|desktop| desktop.pid).collect();
    if pids.iter().all(|pid| supported.contains(pid)) {
        Ok(())
    } else {
        Err("Running Codex processes include sessions that cannot be reopened automatically".into())
    }
}

#[cfg(test)]
pub(super) fn test_captured_desktop(pid: u32) -> CapturedDesktop {
    CapturedDesktop::new(
        pid,
        DesktopTarget::MacBundle(format!("/Applications/Codex-{pid}.app")),
    )
}

struct ReopenTicket {
    token: String,
    created_at: Instant,
    desktops: Vec<CapturedDesktop>,
}

static PENDING_REOPEN: Mutex<Vec<ReopenTicket>> = Mutex::new(Vec::new());
const TICKET_TTL: Duration = Duration::from_secs(300);

#[cfg(all(windows, not(test)))]
pub(super) fn is_desktop_install(process: &super::WindowsCodexProcess) -> bool {
    windows_desktop_executable(process)
        .is_some_and(|path| has_desktop_resources(std::path::Path::new(&path)))
}

pub(super) fn ready_desktops() -> Result<Vec<CapturedDesktop>, String> {
    let (pids, _) = super::find_codex_processes().map_err(|e| e.to_string())?;
    if pids.is_empty() {
        return Ok(Vec::new());
    }
    let desktops = capture_desktops(&pids)?;
    #[cfg(windows)]
    let desktops = desktops
        .into_iter()
        .filter(|d| {
            WindowProcess::open(d.pid, &d.windows_executable)
                .ok()
                .and_then(|process| process.capture())
                .is_some()
        })
        .collect();
    Ok(desktops)
}

pub(super) fn wait_until_ready() -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        if ready_desktops().is_ok_and(|d| !d.is_empty()) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    Err("Codex did not become ready. Check the app before trying again.".into())
}

#[derive(serde::Serialize)]
pub struct CodexReopenInfo {
    supported: bool,
    desktop_count: usize,
    active_count: usize,
}

#[tauri::command]
pub async fn get_codex_reopen_info() -> Result<CodexReopenInfo, String> {
    tokio::task::spawn_blocking(|| {
        let pids = super::find_codex_sessions()?;
        let desktops = capture_desktops(&pids)?;
        Ok(CodexReopenInfo {
            supported: cfg!(any(target_os = "macos", windows)),
            desktop_count: desktops.len(),
            active_count: pids.len(),
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

pub(super) fn capture_desktops(pids: &[u32]) -> Result<Vec<CapturedDesktop>, String> {
    let mut desktops = Vec::new();

    #[cfg(target_os = "macos")]
    {
        let names = super::read_unix_process_names().map_err(|e| e.to_string())?;
        for &pid in pids {
            let output = super::Command::new("ps")
                .args(["-p", &pid.to_string(), "-o", "command="])
                .bounded_output()
                .map_err(|e| e.to_string())?;
            if !output.status.success() {
                continue;
            }
            let command = String::from_utf8_lossy(&output.stdout);
            let name = names.get(&pid).map(String::as_str);
            if let Some(bundle) = mac_bundle_path(command.trim(), name) {
                if is_codex_bundle(&bundle) {
                    desktops.push(CapturedDesktop::new(pid, DesktopTarget::MacBundle(bundle)));
                }
            }
        }
    }

    #[cfg(windows)]
    {
        for process in super::read_windows_codex_processes().map_err(|e| e.to_string())? {
            if !pids.contains(&process.process_id) {
                continue;
            }
            if let Some(path) = windows_desktop_executable(&process) {
                let target = if path.to_ascii_lowercase().contains("\\windowsapps\\") {
                    // Packaged apps require their exact registered identity, not
                    // whichever Codex happens to be first in the Start menu.
                    windows_app_id(process.process_id, &path).map(DesktopTarget::WindowsAppId)
                } else {
                    let executable = std::path::Path::new(&path);
                    (executable.is_file() && has_desktop_resources(executable))
                        .then(|| DesktopTarget::WindowsExecutable(path.clone()))
                };
                if let Some(target) = target {
                    let mut desktop = CapturedDesktop::new(process.process_id, target);
                    desktop.windows_executable = path;
                    desktops.push(desktop);
                }
            }
        }
    }

    #[cfg(not(any(target_os = "macos", windows)))]
    let _ = (pids, &mut desktops);
    Ok(desktops)
}

#[cfg(windows)]
pub(super) fn has_desktop_resources(executable: &std::path::Path) -> bool {
    executable.parent().is_some_and(|parent| {
        parent.join("resources/app.asar").is_file() || parent.join("resources/app").is_dir()
    })
}

#[cfg(windows)]
pub(super) fn with_window_placements(mut desktops: Vec<CapturedDesktop>) -> Vec<CapturedDesktop> {
    for desktop in &mut desktops {
        desktop.window_placement = WindowProcess::open(desktop.pid, &desktop.windows_executable)
            .ok()
            .and_then(|process| process.capture());
    }
    desktops
}

#[cfg(any(target_os = "macos", test))]
fn mac_bundle_path(command: &str, name: Option<&str>) -> Option<String> {
    let suffix = match name? {
        "ChatGPT" => "/ChatGPT.app/Contents/MacOS/ChatGPT",
        "Codex" => "/Codex.app/Contents/MacOS/Codex",
        _ => return None,
    };
    if !command.starts_with('/') {
        return None;
    }
    let index = command.find(suffix)?;
    if command[index + suffix.len()..]
        .chars()
        .next()
        .is_some_and(|c| !c.is_whitespace())
    {
        return None;
    }
    Some(command[..index + suffix.find("/Contents/")?].to_string())
}

#[cfg(target_os = "macos")]
fn is_codex_bundle(bundle: &str) -> bool {
    plist::Value::from_file(std::path::Path::new(bundle).join("Contents/Info.plist"))
        .ok()
        .and_then(|value| {
            value
                .as_dictionary()?
                .get("CFBundleIdentifier")?
                .as_string()
                .map(str::to_owned)
        })
        .is_some_and(|id| id == "com.openai.codex")
}

#[cfg(any(windows, test))]
fn windows_desktop_executable(process: &super::WindowsCodexProcess) -> Option<String> {
    if !super::is_windows_codex_root_process(process)
        || super::is_ide_plugin_process(&process.command_line.to_ascii_lowercase())
    {
        return None;
    }
    let path = if process.executable_path.trim().is_empty() {
        super::windows_command_executable_path(&process.command_line)?
    } else {
        process.executable_path.trim()
    };
    let path = path.replace('/', "\\");
    let bytes = path.as_bytes();
    // Only an absolute local executable path; never a CLI name or arguments.
    if bytes.len() < 3 || !bytes[0].is_ascii_alphabetic() || &bytes[1..3] != b":\\" {
        return None;
    }
    Some(path)
}

#[cfg(windows)]
fn windows_app_id(process_id: u32, executable: &str) -> Option<String> {
    super::super::windows_native::process_app_user_model_id(process_id, executable)
        .filter(|id| valid_windows_app_id(id))
        .or_else(|| windows_app_id_with_powershell(executable))
}

#[cfg(windows)]
fn windows_app_id_with_powershell(executable: &str) -> Option<String> {
    use std::os::windows::process::CommandExt;
    // Resolve the manifest application whose executable matches this process.
    // Passing the path via the environment avoids interpreting it as PowerShell.
    let script = r#"
$ErrorActionPreference = 'Stop'
$exe = $env:CODEX_SWITCHER_REOPEN_EXE
foreach ($pkg in (Get-AppxPackage -Name 'OpenAI.Codex*')) {
  if (-not $pkg.InstallLocation) { continue }
  foreach ($app in (Get-AppxPackageManifest -Package $pkg.PackageFullName).Package.Applications.Application) {
    if (-not $app.Executable -or -not $app.Id) { continue }
    $candidate = Join-Path $pkg.InstallLocation $app.Executable
    if ([string]::Equals($candidate, $exe, [StringComparison]::OrdinalIgnoreCase)) {
      Write-Output ($pkg.PackageFamilyName + '!' + $app.Id)
      exit 0
    }
  }
}
exit 1
"#;
    let output = super::Command::new("powershell.exe")
        .creation_flags(super::CREATE_NO_WINDOW)
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .env("CODEX_SWITCHER_REOPEN_EXE", executable)
        .bounded_output()
        .ok()?;
    let id = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (output.status.success() && valid_windows_app_id(&id)).then_some(id)
}

#[cfg(any(windows, test))]
fn valid_windows_app_id(id: &str) -> bool {
    id.to_ascii_lowercase().starts_with("openai.codex")
        && id.contains("_2p2nqsd0c76g0!")
        && id.split('!').count() == 2
        && !id.ends_with('!')
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-!".contains(c))
}

fn closed_desktops(desktops: Vec<CapturedDesktop>, killed_pids: &[u32]) -> Vec<CapturedDesktop> {
    let mut targets: Vec<CapturedDesktop> = Vec::new();
    for desktop in desktops {
        if !killed_pids.contains(&desktop.pid) {
            continue;
        }
        match targets
            .iter_mut()
            .find(|other| other.target == desktop.target)
        {
            None => targets.push(desktop),
            #[cfg(windows)]
            Some(other)
                if other.window_placement.is_none() && desktop.window_placement.is_some() =>
            {
                *other = desktop;
            }
            Some(_) => {}
        }
    }
    targets
}

pub(super) fn remember_closed_desktops(
    desktops: Vec<CapturedDesktop>,
    killed_pids: &[u32],
) -> Option<String> {
    let desktops = closed_desktops(desktops, killed_pids);
    let mut pending = PENDING_REOPEN.lock().ok()?;
    pending.retain(|t| t.created_at.elapsed() < TICKET_TTL);
    if desktops.is_empty() {
        return None;
    }
    let token = uuid::Uuid::new_v4().to_string();
    pending.push(ReopenTicket {
        token: token.clone(),
        created_at: Instant::now(),
        desktops,
    });
    Some(token)
}

fn ticket_desktops(pending: &[ReopenTicket], token: &str) -> Result<Vec<CapturedDesktop>, String> {
    pending
        .iter()
        .find(|t| t.token == token && t.created_at.elapsed() < TICKET_TTL)
        .map(|t| t.desktops.clone())
        .ok_or_else(|| "The desktop reopen request expired or is no longer available".to_string())
}

#[tauri::command]
pub async fn reopen_closed_codex_desktop(
    token: String,
    keep_minimized: Option<bool>,
    recover_goals: Option<bool>,
    expected_account_id: Option<String>,
    operation_id: Option<String>,
) -> Result<(), String> {
    let _operation = super::super::lifecycle::enter(operation_id.as_deref())?;
    // Keep the account stable during Goal reactivation and desktop startup.
    let auth_guard = crate::auth::AUTH_OPERATION_LOCK.lock().await;
    let desktops = ticket_desktops(&*PENDING_REOPEN.lock().map_err(|e| e.to_string())?, &token)?;
    if let Some(expected) = expected_account_id.as_deref() {
        if !goal_account_matches(Some(expected)).await {
            return Err("The active account changed before reopening Codex.".into());
        }
    }
    if recover_goals == Some(true) {
        tokio::task::spawn_blocking(super::ensure_codex_not_running)
            .await
            .map_err(|e| e.to_string())??;
        // A tray switch can win the lock before either kind of reopen. In that
        // case launch Desktop normally but discard both Goals and queued recovery.
        let verified = goal_account_matches(expected_account_id.as_deref()).await;
        crate::commands::session_recovery::prepare_reopen_recovery(verified).await?;
    }
    tokio::task::spawn_blocking(move || {
        super::ensure_codex_not_running()?;
        for desktop in &desktops {
            if !launch_desktop(&desktop.target) {
                return Err("Could not launch Codex desktop. The account change was not undone. Open Codex manually.".into());
            }
        }
        let running = wait_for_desktops(
            &desktops,
            Duration::from_secs(20),
            ready_desktops,
        );
        let Some(running) = running else {
            return Err("Codex desktop did not appear within 20 seconds. The account change was not undone. Check the app or open it manually.".into());
        };
        PENDING_REOPEN.lock().map_err(|e| e.to_string())?.retain(|t| t.token != token);
        drop(auth_guard);
        #[cfg(windows)]
        restore_window_placements(&desktops, &running, keep_minimized.unwrap_or(false));
        #[cfg(not(windows))]
        let _ = (running, keep_minimized);
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(windows)]
fn restore_window_placements(
    desktops: &[CapturedDesktop],
    running: &[CapturedDesktop],
    keep_minimized: bool,
) {
    let placements = desktops.iter().filter_map(|desktop| {
        let placement = desktop.window_placement?;
        let reopened = running
            .iter()
            .find(|reopened| reopened.target == desktop.target)?;
        match WindowProcess::open(reopened.pid, &reopened.windows_executable) {
            Ok(process) => Some((process, placement.for_reopen(keep_minimized))),
            Err(error) => {
                eprintln!("Could not identify the reopened Codex window process: {error}");
                None
            }
        }
    });
    let pending = restore_windows(
        placements.collect(),
        Instant::now() + Duration::from_secs(5),
    );
    for pid in pending {
        eprintln!("Could not confirm restored Codex window placement for PID {pid}");
    }
}

async fn goal_account_matches(expected: Option<&str>) -> bool {
    let Some(expected) = expected else {
        return false;
    };
    match crate::commands::get_live_active_account_info().await {
        Ok(active) => active.is_some_and(|account| account.id == expected),
        Err(_) => {
            eprintln!("Could not verify the active account for conversation recovery");
            false
        }
    }
}

fn wait_for_desktops(
    expected: &[CapturedDesktop],
    timeout: Duration,
    mut inspect: impl FnMut() -> Result<Vec<CapturedDesktop>, String>,
) -> Option<Vec<CapturedDesktop>> {
    let started = Instant::now();
    loop {
        if let Ok(running) = inspect() {
            if expected.iter().all(|desktop| {
                running
                    .iter()
                    .any(|current| current.target == desktop.target)
            }) {
                return Some(running);
            }
        }
        if started.elapsed() >= timeout {
            return None;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn launch_desktop(target: &DesktopTarget) -> bool {
    match target {
        #[cfg(target_os = "macos")]
        DesktopTarget::MacBundle(bundle) => {
            is_codex_bundle(bundle)
                && super::command_succeeds(super::Command::new("open").arg("-a").arg(bundle))
        }
        #[cfg(windows)]
        DesktopTarget::WindowsExecutable(path) => {
            super::spawn_windows_codex_exe(std::path::Path::new(path))
        }
        #[cfg(windows)]
        DesktopTarget::WindowsAppId(id) => {
            use super::super::windows_native::{shell_open, ShellOpen};
            use std::os::windows::process::CommandExt;
            if !valid_windows_app_id(id) {
                return false;
            }
            match shell_open(&format!("shell:AppsFolder\\{id}")) {
                ShellOpen::Opened => true,
                // A late activation may still open Codex, so never start a second
                // one; the wait for the desktop process decides the outcome.
                ShellOpen::TimedOut => true,
                ShellOpen::Failed => super::command_succeeds(
                    super::Command::new("powershell.exe")
                        .creation_flags(super::CREATE_NO_WINDOW)
                        .args(["-NoProfile", "-NonInteractive", "-Command",
                            "$ErrorActionPreference = 'Stop'; Start-Process ('shell:AppsFolder\\' + $env:CODEX_SWITCHER_REOPEN_APP_ID)"])
                        .env("CODEX_SWITCHER_REOPEN_APP_ID", id),
                ),
            }
        }
        #[allow(unreachable_patterns)]
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "current_thread")]
    async fn reopening_waits_for_an_account_switch_in_progress() {
        let tray_switch = crate::auth::AUTH_OPERATION_LOCK.lock().await;
        let mut reopen = std::pin::pin!(reopen_closed_codex_desktop(
            "unknown".into(),
            Some(true),
            None,
            None,
            None
        ));
        assert!(tokio::time::timeout(Duration::from_millis(50), &mut reopen)
            .await
            .is_err());
        drop(tray_switch);
        // The unknown token is refused, so no real desktop is ever launched.
        assert!(reopen.await.unwrap_err().contains("expired"));
    }

    #[tokio::test]
    async fn automatic_goal_recovery_requires_a_verified_live_account() {
        let _fixture = crate::auth::test_support::TestHome::new();
        assert!(!goal_account_matches(Some("next")).await);
        assert!(!goal_account_matches(None).await);
    }

    #[test]
    fn launch_confirmation_requires_the_exact_desktop_and_handles_detection_failure() {
        let target = DesktopTarget::MacBundle("/Applications/ChatGPT.app".into());
        let expected = vec![CapturedDesktop::new(1, target.clone())];
        let running = wait_for_desktops(&expected, Duration::ZERO, || {
            Ok(vec![CapturedDesktop::new(2, target.clone())])
        })
        .unwrap();
        assert_eq!(running[0].pid, 2);
        for _ in 0..30 {
            assert!(wait_for_desktops(&expected, Duration::ZERO, || Ok(vec![])).is_none());
        }
        assert!(
            wait_for_desktops(&expected, Duration::ZERO, || Err("query failed".into())).is_none()
        );
        assert!(wait_for_desktops(&expected, Duration::ZERO, || Ok(vec![
            CapturedDesktop::new(2, DesktopTarget::MacBundle("/Other/ChatGPT.app".into()))
        ]))
        .is_none());
    }

    #[test]
    fn extracts_exact_macos_bundle_with_spaces_and_rejects_helpers() {
        assert_eq!(
            mac_bundle_path(
                "/Users/test/My Apps/ChatGPT.app/Contents/MacOS/ChatGPT --flag",
                Some("ChatGPT")
            ),
            Some("/Users/test/My Apps/ChatGPT.app".into()),
        );
        assert_eq!(
            mac_bundle_path(
                "/Applications/Codex.app/Contents/MacOS/Codex",
                Some("Codex")
            ),
            Some("/Applications/Codex.app".into())
        );
        assert_eq!(
            mac_bundle_path(
                "/Applications/ChatGPT.app/Contents/MacOS/ChatGPTHelper",
                Some("ChatGPT")
            ),
            None
        );
        assert_eq!(
            mac_bundle_path(
                "/Applications/ChatGPT.app/Contents/Resources/codex app-server",
                Some("codex")
            ),
            None
        );
        assert_eq!(mac_bundle_path("codex", Some("codex")), None);
    }

    fn windows_process(path: &str, command: &str) -> super::super::WindowsCodexProcess {
        super::super::WindowsCodexProcess {
            name: "ChatGPT.exe".into(),
            process_id: 100,
            parent_process_id: 1,
            executable_path: path.into(),
            command_line: command.into(),
            main_window_title: "Codex".into(),
        }
    }

    #[test]
    fn windows_package_requires_codex_identity_and_preserves_exact_path() {
        let path =
            r"C:\Program Files\WindowsApps\OpenAI.Codex_1.2.3.0_x64__2p2nqsd0c76g0\app\ChatGPT.exe";
        assert_eq!(
            windows_desktop_executable(&windows_process(path, "")),
            Some(path.into())
        );
        assert_eq!(
            windows_desktop_executable(&windows_process("", &format!("\"{path}\" --flag"))),
            Some(path.into())
        );
        assert_eq!(
            windows_desktop_executable(&windows_process(path, "--type=renderer")),
            None
        );
        assert_eq!(
            windows_desktop_executable(&windows_process(r"C:\Other\ChatGPT.exe", "")),
            None
        );
        assert_eq!(
            windows_desktop_executable(&windows_process(
                &path.replace("2p2nqsd0c76g0", "other"),
                ""
            )),
            None
        );
        let mut legacy = windows_process(r"C:\Users\test\Apps\Codex\Codex.exe", "");
        legacy.name = "Codex.exe".into();
        assert_eq!(
            windows_desktop_executable(&legacy),
            Some(legacy.executable_path.clone())
        );
        legacy.executable_path = r"C:\Apps\Codex\resources\codex.exe".into();
        assert_eq!(windows_desktop_executable(&legacy), None);
        legacy.executable_path = "codex.exe".into();
        assert_eq!(windows_desktop_executable(&legacy), None);
    }

    #[test]
    fn windows_app_id_rejects_other_apps_and_malformed_identifiers() {
        assert!(valid_windows_app_id("OpenAI.Codex_2p2nqsd0c76g0!App"));
        for id in [
            "OpenAI.ChatGPT_2p2nqsd0c76g0!App",
            "OpenAI.Codex_other!App",
            "OpenAI.Codex_2p2nqsd0c76g0!",
            "OpenAI.Codex_2p2nqsd0c76g0!App\n",
            "OpenAI.Codex_2p2nqsd0c76g0!App!Other",
        ] {
            assert!(!valid_windows_app_id(id));
        }
    }

    #[test]
    fn reopens_only_closed_roots_and_deduplicates_same_installation() {
        let target = DesktopTarget::MacBundle("/Applications/ChatGPT.app".into());
        let desktops = vec![
            CapturedDesktop::new(1, target.clone()),
            CapturedDesktop::new(2, target.clone()),
            CapturedDesktop::new(3, DesktopTarget::MacBundle("/Other/Codex.app".into())),
        ];
        let closed = closed_desktops(desktops, &[1, 2]);
        assert_eq!(closed.len(), 1);
        assert_eq!(closed[0].target, target);
        assert!(closed_desktops(vec![], &[1]).is_empty());
    }

    #[test]
    fn reopen_tickets_are_one_use_and_expire() {
        let mut ticket = vec![ReopenTicket {
            token: "token".into(),
            created_at: Instant::now(),
            desktops: vec![CapturedDesktop::new(
                1,
                DesktopTarget::WindowsAppId("OpenAI.Codex_2p2nqsd0c76g0!App".into()),
            )],
        }];
        assert!(ticket_desktops(&ticket, "wrong").is_err());
        assert_eq!(ticket_desktops(&ticket, "token").unwrap().len(), 1);
        assert!(ticket_desktops(&ticket, "token").is_ok());
        ticket.retain(|t| t.token != "token");
        assert!(ticket_desktops(&ticket, "token").is_err());
        let expired = vec![ReopenTicket {
            token: "expired".into(),
            created_at: Instant::now() - TICKET_TTL,
            desktops: vec![CapturedDesktop::new(
                1,
                DesktopTarget::WindowsExecutable("C:\\Codex.exe".into()),
            )],
        }];
        assert!(ticket_desktops(&expired, "expired").is_err());
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "Read-only inspection of live desktop processes; run explicitly"]
    fn inspect_live_desktop_targets() {
        let (pids, _) = super::super::find_codex_processes().unwrap();
        let desktops = capture_desktops(&pids).unwrap();
        for desktop in &desktops {
            println!("Desktop PID {}: {:?}", desktop.pid, desktop.target);
        }
        assert!(!desktops.is_empty(), "No running Codex desktop found");
    }
}
