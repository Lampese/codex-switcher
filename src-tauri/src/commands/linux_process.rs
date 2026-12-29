//! Linux Electron roots have no TTY. Keep argv boundaries (paths can contain
//! spaces), and never use a renderer, app-server daemon or another user's PID
//! as a desktop root for the close-and-switch flow.
use std::{fs, io, os::unix::fs::MetadataExt, path::Path};

#[derive(Debug, PartialEq)]
enum Kind {
    Active,
    Background,
    Other,
}

fn has_terminal(stat: &str) -> bool {
    // Field 7 is tty_nr. The parenthesized comm field can contain spaces and ')'.
    stat.rsplit_once(')')
        .and_then(|(_, fields)| fields.split_whitespace().nth(4))
        .and_then(|tty| tty.parse::<i32>().ok())
        .is_some_and(|tty| tty != 0)
}

fn classify(executable: &str, args: &[&str], tty: bool) -> Kind {
    let path = Path::new(executable.strip_suffix(" (deleted)").unwrap_or(executable));
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    let parent = path
        .parent()
        .and_then(Path::file_name)
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    let codex_data = args.iter().enumerate().any(|(i, arg)| {
        let value = if *arg == "--user-data-dir" {
            args.get(i + 1).copied()
        } else {
            arg.strip_prefix("--user-data-dir=")
        };
        value.is_some_and(|dir| Path::new(dir).ends_with("Codex"))
    });
    let desktop = match name {
        "ChatGPT" | "chatgpt" => parent.eq_ignore_ascii_case("chatgpt") || codex_data,
        "Codex" | "codex-desktop" => true,
        "codex" => {
            matches!(parent, "Codex" | "codex-desktop")
                || path == Path::new("/opt/codex/codex")
                || codex_data
        }
        "electron" => codex_data,
        _ => false,
    };
    if !desktop && name != "codex" {
        return Kind::Other;
    }
    let helper = args.iter().any(|arg| {
        *arg == "--type"
            || arg.starts_with("--type=")
            || matches!(*arg, "app-server" | "mcp-server")
    }) || executable.contains("/.vscode/")
        || executable.contains("/.antigravity/")
        || executable.contains("/openai.chatgpt-");
    if !helper && (desktop || tty) {
        Kind::Active
    } else {
        Kind::Background
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn find() -> io::Result<(Vec<u32>, usize)> {
    scan(
        Path::new("/proc"),
        std::process::id(),
        fs::metadata("/proc/self")?.uid(),
    )
}

#[cfg(target_os = "linux")]
pub(crate) fn owned_by_caller(pid: u32) -> bool {
    fs::metadata("/proc/self")
        .and_then(|caller| Ok(fs::metadata(format!("/proc/{pid}"))?.uid() == caller.uid()))
        .unwrap_or(false)
}

fn scan(root: &Path, own_pid: u32, uid: u32) -> io::Result<(Vec<u32>, usize)> {
    let mut active = Vec::new();
    let mut background = 0;
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        if pid == own_pid || !entry.metadata().is_ok_and(|meta| meta.uid() == uid) {
            continue;
        }
        let dir = entry.path();
        // A process may have exited between enumeration and reading its files.
        let Ok(exe) = fs::read_link(dir.join("exe")) else {
            continue;
        };
        let executable = exe.to_string_lossy();
        if !matches!(
            exe.file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.trim_end_matches(" (deleted)")),
            Some("codex" | "Codex" | "codex-desktop" | "ChatGPT" | "chatgpt" | "electron")
        ) {
            continue;
        }
        let Ok(bytes) = fs::read(dir.join("cmdline")) else {
            continue;
        };
        let command = String::from_utf8_lossy(&bytes);
        let args = command.split_terminator('\0').skip(1).collect::<Vec<_>>();
        let tty = fs::read_to_string(dir.join("stat")).is_ok_and(|stat| has_terminal(&stat));
        match classify(&executable, &args, tty) {
            Kind::Active => active.push(pid),
            Kind::Background => background += 1,
            Kind::Other => {}
        }
    }
    active.sort_unstable();
    Ok((active, background))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_roots_do_not_need_a_terminal() {
        for path in [
            "/usr/lib/chatgpt/ChatGPT",
            "/opt/ChatGPT/ChatGPT",
            "/opt/Codex/codex",
            "/usr/bin/codex-desktop",
        ] {
            assert_eq!(classify(path, &[], false), Kind::Active);
            assert_eq!(classify(path, &["--type=renderer"], true), Kind::Background);
            assert_eq!(classify(path, &["--type=zygote"], false), Kind::Background);
        }
        assert_eq!(
            classify(
                "/opt/other/ChatGPT",
                &["--user-data-dir=/home/Test User/.config/Codex"],
                false
            ),
            Kind::Active
        );
        assert_eq!(
            classify(
                "/usr/bin/electron",
                &["--user-data-dir", "/home/a/.config/Codex"],
                false
            ),
            Kind::Active
        );
        assert_eq!(classify("/opt/other/ChatGPT", &[], false), Kind::Other);
        assert_eq!(
            classify("/usr/bin/chromium", &["--user-data-dir=/tmp/Codex"], true),
            Kind::Other
        );
        assert_eq!(
            classify(
                "/usr/bin/codex-switcher",
                &["/usr/lib/chatgpt/ChatGPT"],
                true
            ),
            Kind::Other
        );
    }

    #[test]
    fn cli_and_daemon_are_distinct() {
        assert_eq!(classify("/usr/bin/codex", &[], false), Kind::Background);
        assert_eq!(
            classify("/npm/vendor/linux/codex/codex", &[], false),
            Kind::Background
        );
        assert_eq!(classify("/usr/bin/codex", &[], true), Kind::Active);
        assert_eq!(
            classify(
                "/home/a/.codex/packages/app-server-daemon/bin/codex",
                &["app-server"],
                true
            ),
            Kind::Background
        );
        assert_eq!(
            classify(
                "/home/a/.vscode/extensions/openai.chatgpt-1/codex",
                &[],
                true
            ),
            Kind::Background
        );
        assert!(has_terminal("4 (codex) S 3 1 2 35000 0"));
        assert!(!has_terminal("4 (name with ) spaces) R 3 1 2 0 1"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn reads_current_user_and_ignores_self() {
        let me = std::process::id();
        assert!(owned_by_caller(me));
        assert!(!find().unwrap().0.contains(&me));
    }

    #[test]
    fn scan_an_isolated_process_tree() {
        use std::os::unix::fs::symlink;
        let dir = std::env::temp_dir().join(format!(
            "switcher-proc-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&dir).unwrap();
        let uid = fs::metadata(&dir).unwrap().uid();
        for (pid, cmd) in [
            (14, "ChatGPT\0--type=renderer\0"),
            (19, "ChatGPT\0"),
            (99, "ChatGPT\0"),
        ] {
            let entry = dir.join(pid.to_string());
            fs::create_dir(&entry).unwrap();
            symlink("/usr/lib/chatgpt/ChatGPT", entry.join("exe")).unwrap();
            fs::write(entry.join("cmdline"), cmd).unwrap();
        }
        assert_eq!(scan(&dir, 99, uid).unwrap(), (vec![19], 1));
        assert_eq!(scan(&dir, 99, uid.wrapping_add(1)).unwrap(), (vec![], 0));
        fs::remove_dir_all(&dir).unwrap();
        assert!(scan(&dir, 99, uid).is_err());
    }
}
