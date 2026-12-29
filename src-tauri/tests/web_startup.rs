use std::{process::Stdio, time::Duration};
#[cfg(unix)]
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::{process::Command, time::timeout};

fn server(home: &std::path::Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_codex-web"));
    command
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("CODEX_HOME", home.join(".codex"))
        .env_remove("CODEX_SWITCHER_WEB_HOST")
        .env_remove("CODEX_SWITCHER_WEB_TOKEN")
        .env("CODEX_SWITCHER_WEB_PORT", "0")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    command
}

// The live server starts the scheduler. HOME isolates it on Unix. Windows
// resolves the profile through Known Folders, independently of USERPROFILE.
// Test the router in-process with TestHome there to avoid reading real schedules.
#[cfg(unix)]
#[tokio::test]
async fn default_listener_is_loopback_and_startup_logs_omit_the_token() {
    let home = tempfile::tempdir().unwrap();
    let mut child = server(home.path())
        .env("CODEX_SWITCHER_WEB_TOKEN", "fixture-secret")
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let startup = timeout(Duration::from_secs(5), async {
        let first = lines.next_line().await.unwrap().unwrap();
        let second = lines.next_line().await.unwrap().unwrap();
        format!("{first}\n{second}")
    })
    .await
    .unwrap();
    child.kill().await.unwrap();
    assert!(startup.contains("http://127.0.0.1:"));
    assert!(!startup.contains("fixture-secret"));
}

#[tokio::test]
async fn missing_token_fails_before_attempting_a_remote_bind() {
    let home = tempfile::tempdir().unwrap();
    let output = timeout(
        Duration::from_secs(5),
        server(home.path())
            .env("CODEX_SWITCHER_WEB_HOST", "192.0.2.123")
            .output(),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("CODEX_SWITCHER_WEB_TOKEN"));
}
