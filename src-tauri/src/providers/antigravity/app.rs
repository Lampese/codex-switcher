//! Antigravity's desktop app: whether it runs, closing it and opening it. Nothing
//! here looks at the sign-in or reaches Google.

#[cfg(unix)]
use std::process::Command;
#[cfg(any(target_os = "macos", windows))]
use std::time::Duration;

use anyhow::{bail, Result};

use crate::providers::types::ProviderProcessInfo;

/// It may ask about running work first.
#[cfg(any(target_os = "macos", windows))]
const QUIT_WAIT: Duration = Duration::from_secs(60);
#[cfg(any(target_os = "macos", windows))]
const FORCE_WAIT: Duration = Duration::from_secs(5);

pub fn check_processes() -> Result<ProviderProcessInfo> {
    let pids = find_processes()?;
    Ok(ProviderProcessInfo {
        count: pids.len(),
        background_count: 0,
        can_switch: pids.is_empty(),
        pids,
    })
}

#[cfg(unix)]
fn find_processes() -> Result<Vec<u32>> {
    // Only this user's, and without arguments: they can contain the same path.
    let output = Command::new("ps").args(["xo", "pid=,comm="]).output()?;
    if !output.status.success() {
        bail!("Could not list the running programs");
    }
    Ok(app_pids(&String::from_utf8_lossy(&output.stdout)))
}

/// The app itself in a list of `ps`, without its helpers.
#[cfg(unix)]
fn app_pids(list: &str) -> Vec<u32> {
    let app_pid = |line: &str| {
        let (pid, program) = line.trim().split_once(' ')?;
        let is_app = program.ends_with("/Antigravity.app/Contents/MacOS/Antigravity");
        is_app.then(|| pid.parse().ok()).flatten()
    };
    list.lines().filter_map(app_pid).collect()
}

#[cfg(windows)]
fn find_processes() -> Result<Vec<u32>> {
    let mut found = find_installed()?;
    found.retain(|it| is_app_command(&it.command_line));
    Ok(found.iter().map(|process| process.process_id).collect())
}

/// The scripts left without the app. While it runs, they belong to it.
#[cfg(windows)]
fn find_left_scripts() -> Result<Vec<u32>> {
    let mut found = find_installed()?;
    if found.iter().any(|it| is_app_command(&it.command_line)) {
        return Ok(Vec::new());
    }
    found.retain(|it| is_script_command(&it.command_line));
    Ok(found.iter().map(|process| process.process_id).collect())
}

/// Every process of the installed app's program.
#[cfg(windows)]
fn find_installed() -> Result<Vec<crate::commands::windows_native::NativeProcess>> {
    let installed = installed_apps();
    let mut found = crate::commands::windows_native::processes_named(&["antigravity.exe"])?;
    found.retain(|it| is_installed(&it.executable_path, &installed));
    Ok(found)
}

/// Where the installer puts the app, for this user or for all.
#[cfg(windows)]
fn installed_apps() -> Vec<String> {
    let folder = |name: &str| std::env::var(name).ok();
    let local = folder("LOCALAPPDATA");
    let folders = [
        local.as_ref().map(|local| format!(r"{local}\Programs")),
        local.clone(),
        folder("ProgramFiles"),
    ];
    let app = |folder: String| format!(r"{folder}\Antigravity\Antigravity.exe");
    folders.into_iter().flatten().map(app).collect()
}

/// Another program can have the same name.
#[cfg(any(windows, test))]
fn is_installed(path: &str, installed: &[String]) -> bool {
    let path = path.trim_start_matches(r"\\?\");
    installed.iter().any(|it| it.eq_ignore_ascii_case(path))
}

/// The app itself, and not one of Chromium's helpers or a script.
#[cfg(any(windows, test))]
fn is_app_command(command: &str) -> bool {
    !command.contains("--type=") && !is_script_command(command)
}

/// A Node script that Antigravity runs with its own program.
#[cfg(any(windows, test))]
fn is_script_command(command: &str) -> bool {
    // shortcut: knows them by `--import`, look at the parents if others show up.
    command
        .split([' ', '='])
        .any(|argument| argument.trim_matches('"') == "--import")
}

#[cfg(windows)]
fn taskkill(pids: &[u32], force: bool) {
    use std::os::windows::process::CommandExt;
    let _ = std::process::Command::new("taskkill")
        .args(force.then_some("/F"))
        .args(
            pids.iter()
                .flat_map(|pid| ["/PID".to_string(), pid.to_string()]),
        )
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .status();
}

/// Ask the app to quit, or end it when `force` is set.
pub fn close(#[cfg_attr(target_os = "linux", allow(unused_variables))] force: bool) -> Result<()> {
    let pids = find_processes()?;
    // On Windows its scripts can be left without it.
    if pids.is_empty() && !(cfg!(windows) && force) {
        return Ok(());
    }
    #[cfg(target_os = "macos")]
    let mut request = if force {
        let mut kill = Command::new("/bin/kill");
        kill.arg("-9").args(pids.iter().map(u32::to_string)).spawn()
    } else {
        // Not waited for: it only returns once Antigravity has answered.
        let quit = r#"tell application id "com.google.antigravity" to quit"#;
        Command::new("/usr/bin/osascript")
            .args(["-e", quit])
            .spawn()
    }?;
    #[cfg(windows)]
    for pid in pids {
        // Ending the main process ends the others, and then their numbers may be
        // another program's.
        if !find_processes()?.contains(&pid) {
            continue;
        }
        // Without /F it is a plain close request, which the app may answer with a question.
        taskkill(&[pid], force);
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    bail!("Closing Antigravity is supported on macOS and Windows");

    #[cfg(any(target_os = "macos", windows))]
    {
        let start = std::time::Instant::now();
        let wait = if force { FORCE_WAIT } else { QUIT_WAIT };
        while start.elapsed() < wait && !find_processes()?.is_empty() {
            std::thread::sleep(Duration::from_millis(300));
        }
        // The scripts end with the app only when it quits by itself.
        #[cfg(windows)]
        if force {
            let start = std::time::Instant::now();
            loop {
                let scripts = find_left_scripts()?;
                if scripts.is_empty() {
                    break;
                }
                if start.elapsed() >= FORCE_WAIT {
                    bail!("Antigravity closed, but some of its background processes still run. Try again");
                }
                taskkill(&scripts, true);
                std::thread::sleep(Duration::from_millis(300));
            }
        }
        #[cfg(target_os = "macos")]
        {
            let _ = request.kill();
            let _ = request.wait();
        }
        Ok(())
    }
}

pub fn open() -> Result<()> {
    #[cfg(target_os = "macos")]
    if Command::new("open")
        .args(["-b", "com.google.antigravity"])
        .status()?
        .success()
    {
        return Ok(());
    }
    #[cfg(windows)]
    if let Some(app) = installed_apps()
        .iter()
        .find(|app| std::path::Path::new(app).is_file())
    {
        std::process::Command::new(app).spawn()?;
        return Ok(());
    }
    bail!("Antigravity is not installed or could not be opened")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn only_the_app_itself_counts_as_running() {
        let list = "\
 4820 /Applications/Antigravity.app/Contents/MacOS/Antigravity
 4821 /Users/a b/Applications/Antigravity.app/Contents/MacOS/Antigravity
 4826 /Applications/Antigravity.app/Contents/Frameworks/Antigravity Helper.app/Contents/MacOS/Antigravity Helper
 4920 /Applications/Antigravity.app/Contents/Resources/bin/language_server
 4921 /Users/a/TestAntigravity.app/Contents/MacOS/codex-switcher
 4922 /usr/bin/rsync
";
        assert_eq!(app_pids(list), [4820, 4821]);
    }

    #[cfg(unix)]
    #[test]
    fn arguments_of_other_programs_are_not_looked_at() {
        let path = "--exclude=/Applications/Antigravity.app/Contents/MacOS/Antigravity";
        let mut other = Command::new("/bin/sh")
            .args(["-c", "read line", path])
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let found = find_processes();
        other.kill().unwrap();
        other.wait().unwrap();
        assert!(!found.unwrap().contains(&other.id()));
    }

    #[test]
    fn a_windows_program_of_the_same_name_is_not_the_app() {
        let app = r"C:\Users\a\AppData\Local\Programs\Antigravity\Antigravity.exe";
        let installed = [app.to_string()];
        let is_app =
            |path: &str, command: &str| is_installed(path, &installed) && is_app_command(command);
        assert!(is_app(app, app));
        assert!(is_app(&app.to_lowercase(), ""));
        assert!(!is_app(app, &format!("{app} --type=renderer")));
        for script in ["main.mjs", "launch.mjs"] {
            let command =
                format!(r#""{app}" --import file:///C:/a/register_loader.js C:\a\{script}"#);
            assert!(!is_app(app, &command), "{command}");
            assert!(is_script_command(&command), "{command}");
        }
        assert!(is_app(app, &format!(r#""{app}" C:\work\my--import"#)));
        assert!(!is_script_command(&format!("{app} --type=renderer")));
        assert!(!is_app(r"C:\Tools\Antigravity.exe", ""));
        assert!(!is_app("", ""));
    }
}
