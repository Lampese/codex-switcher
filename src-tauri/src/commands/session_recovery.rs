//! Snapshot and continue Codex sessions stopped by a usage limit.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::SystemTime;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};

#[path = "goal_helper_tree.rs"]
mod goal_helper_tree;

const ACTIVE_WINDOW_SECS: u64 = 24 * 60 * 60;
const MAX_SESSIONS: usize = 32;
const RECOVERY_BUDGET: std::time::Duration = std::time::Duration::from_secs(120);
const CONTINUE_PROMPT: &str = "Continue the previous task.";

#[derive(Debug, Clone)]
struct StoppedSession {
    id: String,
    path: PathBuf,
    running: Option<super::running_recovery::RunningTurn>,
}

impl StoppedSession {
    fn needs_recovery(&self) -> bool {
        has_usage_limit_failure(&self.path)
            || self.running.as_ref().is_some_and(|snapshot| {
                super::running_recovery::still_interrupted(&self.path, snapshot)
            })
    }

    fn should_check_goal(&self) -> bool {
        match quota_stopped_turn(&self.path) {
            Some(turn) => turn == QuotaTurn::Goal,
            None => self.running.as_ref().is_some_and(|snapshot| {
                snapshot.goal && super::running_recovery::still_interrupted(&self.path, snapshot)
            }),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct RecoveryReceipt {
    offset: u64,
    prompt: String,
    queued: bool,
    #[serde(default)]
    queue_error: Option<String>,
}

enum GoalRecovery {
    Open(GoalReopen),
    Skip,
    Failed(String),
}

#[derive(Clone, Copy)]
struct GoalReopen {
    offset: u64,
    active_confirmed: bool,
}

impl GoalReopen {
    fn unconfirmed(self) -> &'static str {
        if self.active_confirmed {
            "Codex reported the Goal active before reopening. A Goal turn could not be verified. Open the conversation to check."
        } else {
            "Switcher could not verify the saved Goal status or a new Goal turn. Open the conversation to check."
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum GoalLookup {
    Message,
    Unavailable,
    Unsupported,
    Skip,
    Active,
    Reactivate,
}

enum RecoveryConfirmation {
    Started,
    Unconfirmed(&'static str),
}

#[derive(Debug, PartialEq, Eq)]
enum GoalTurnEvidence {
    Pending,
    Unattributed,
    Started,
}

#[derive(Default)]
struct PendingRecovery {
    skipped: Vec<String>,
    sessions: Vec<StoppedSession>,
    goals: HashMap<String, GoalRecovery>,
}

static PENDING_RECOVERY: LazyLock<Mutex<PendingRecovery>> =
    LazyLock::new(|| Mutex::new(PendingRecovery::default()));
static STOP_RECOVERY: std::sync::LazyLock<tokio::sync::watch::Sender<bool>> =
    std::sync::LazyLock::new(|| tokio::sync::watch::channel(false).0);

#[tauri::command]
pub fn stop_codex_session_recovery() {
    STOP_RECOVERY.send_replace(true);
}

static RECOVERY_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Debug, Clone, Serialize, Default)]
pub struct SessionRecoveryReport {
    pub resumed: Vec<String>,
    pub skipped: Vec<String>,
    pub failed: Vec<RecoveryNotice>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unconfirmed: Vec<RecoveryNotice>,
    pub timed_out: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct RecoveryNotice {
    pub session_id: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct RecoveryProgress {
    pub completed: usize,
    pub total: usize,
    pub current_session_id: Option<String>,
}

#[tauri::command]
pub async fn prepare_codex_session_recovery() -> Result<usize, String> {
    #[cfg(not(windows))]
    let sessions = {
        let open = super::running_recovery::open_rollouts().await?;
        find_recoverable_sessions(&open)
    };
    #[cfg(windows)]
    let sessions = tokio::task::spawn_blocking(find_windows_recoverable_sessions)
        .await
        .map_err(|error| error.to_string())??;
    store_pending_sessions(sessions)
}

#[cfg(test)]
fn prepare_sessions(open: &std::collections::HashSet<PathBuf>) -> Result<usize, String> {
    store_pending_sessions(find_recoverable_sessions(open))
}

fn store_pending_sessions(sessions: Vec<StoppedSession>) -> Result<usize, String> {
    let count = sessions.len();
    let _guard = RECOVERY_LOCK
        .try_lock()
        .map_err(|_| "Conversation recovery is already running")?;
    STOP_RECOVERY.send_replace(false);
    *PENDING_RECOVERY.lock().map_err(|error| error.to_string())? = PendingRecovery {
        sessions,
        ..Default::default()
    };
    Ok(count)
}

#[tauri::command]
pub async fn cancel_codex_session_recovery() -> Result<(), String> {
    let _guard = RECOVERY_LOCK.lock().await;
    *PENDING_RECOVERY.lock().map_err(|error| error.to_string())? = PendingRecovery::default();
    Ok(())
}

#[tauri::command]
pub async fn resume_codex_session_recovery(
    on_progress: tauri::ipc::Channel<RecoveryProgress>,
) -> Result<SessionRecoveryReport, String> {
    resume_pending_sessions(|progress| {
        let _ = on_progress.send(progress);
    })
    .await
}

async fn resume_pending_sessions(
    on_progress: impl Fn(RecoveryProgress),
) -> Result<SessionRecoveryReport, String> {
    let _guard = RECOVERY_LOCK.lock().await;
    let PendingRecovery {
        sessions,
        goals,
        skipped,
    } = std::mem::take(&mut *PENDING_RECOVERY.lock().map_err(|error| error.to_string())?);
    if !skipped.is_empty() {
        return Ok(SessionRecoveryReport {
            skipped,
            ..Default::default()
        });
    }
    let home = crate::auth::get_codex_home().map_err(|error| error.to_string())?;
    Ok(recover_sessions(
        sessions,
        goals,
        &home,
        &codex_binary(),
        open_desktop_thread,
        on_progress,
        RECOVERY_BUDGET,
    )
    .await)
}

async fn until_stopped<T>(
    stop: &mut tokio::sync::watch::Receiver<bool>,
    attempt: impl std::future::Future<Output = T>,
) -> Option<T> {
    tokio::select! {
        biased;
        _ = stop.wait_for(|requested| *requested) => None,
        result = attempt => Some(result),
    }
}

async fn recover_sessions<F, Fut>(
    mut sessions: Vec<StoppedSession>,
    mut goals: HashMap<String, GoalRecovery>,
    home: &Path,
    binary: &Path,
    open_thread: F,
    on_progress: impl Fn(RecoveryProgress),
    budget: std::time::Duration,
) -> SessionRecoveryReport
where
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = Result<(), String>>,
{
    let mut stop = STOP_RECOVERY.subscribe();
    let mut report = SessionRecoveryReport::default();
    // Waiting for two Goal turns can consume the entire shared deadline.
    sessions.sort_by_key(|session| matches!(goals.get(&session.id), Some(GoalRecovery::Open(_))));
    let deadline = tokio::time::Instant::now() + budget;
    let total = sessions.len();
    for (index, session) in sessions.into_iter().enumerate() {
        let goal = match goals.remove(&session.id) {
            Some(GoalRecovery::Open(goal)) => Some(goal),
            Some(GoalRecovery::Skip) => {
                report.skipped.push(session.id);
                continue;
            }
            Some(GoalRecovery::Failed(reason)) => {
                report.failed.push(RecoveryNotice {
                    session_id: session.id,
                    reason,
                });
                continue;
            }
            None => None,
        };
        if tokio::time::Instant::now() >= deadline {
            report.timed_out = true;
            if let Some(goal) = goal {
                report.unconfirmed.push(RecoveryNotice {
                    session_id: session.id,
                    reason: goal.unconfirmed().into(),
                });
            } else {
                report.failed.push(RecoveryNotice {
                    session_id: session.id,
                    reason: "Not attempted: the recovery time limit was reached. Open this conversation to inspect its state and any pending queue.".into(),
                });
            }
            continue;
        }
        on_progress(RecoveryProgress {
            completed: index,
            total,
            current_session_id: Some(session.id.clone()),
        });
        // Goal recovery can already have started when Desktop reopens.
        if goal.is_none() && !session.needs_recovery() {
            report.skipped.push(session.id);
        } else {
            // Dropping an overdue attempt keeps its receipt and kills any CLI child.
            let attempt = tokio::time::timeout_at(deadline, async {
                if let Some(goal) = goal {
                    resume_goal_session(&session, goal, &open_thread).await
                } else {
                    resume_session(&session, home, binary, &open_thread, 60)
                        .await
                        .map(|()| RecoveryConfirmation::Started)
                }
            });
            let Some(result) = until_stopped(&mut stop, attempt).await else {
                report.unconfirmed.push(RecoveryNotice {
                    session_id: session.id,
                    reason: "Recovery stopped. Check the conversation before retrying. Queued messages may still start.".into(),
                });
                continue;
            };
            match result {
                Ok(Ok(RecoveryConfirmation::Started)) => report.resumed.push(session.id),
                Ok(Ok(RecoveryConfirmation::Unconfirmed(reason))) => {
                    report.unconfirmed.push(RecoveryNotice {
                        session_id: session.id,
                        reason: reason.into(),
                    })
                }
                Ok(Err(reason)) => report.failed.push(RecoveryNotice {
                    session_id: session.id,
                    reason,
                }),
                Err(_) => {
                    report.timed_out = true;
                    if let Some(goal) = goal {
                        report.unconfirmed.push(RecoveryNotice {
                            session_id: session.id,
                            reason: goal.unconfirmed().into(),
                        });
                    } else {
                        report.failed.push(RecoveryNotice {
                            session_id: session.id,
                            reason: "The recovery time limit was reached before this turn was confirmed. A continuation may still be queued; open the conversation to inspect it. Its receipt is kept to prevent duplicate messages.".into(),
                        });
                    }
                }
            }
        }
        on_progress(RecoveryProgress {
            completed: index + 1,
            total,
            current_session_id: None,
        });
    }
    on_progress(RecoveryProgress {
        completed: total,
        total,
        current_session_id: None,
    });
    report
}

#[tauri::command]
pub async fn open_codex_recovery_conversation(session_id: String) -> Result<(), String> {
    let id =
        uuid::Uuid::parse_str(&session_id).map_err(|_| "Invalid conversation ID".to_string())?;
    open_desktop_thread(id.to_string()).await
}

fn codex_binary() -> PathBuf {
    if let Some(binary) = std::env::var_os("CODEX_BIN") {
        return binary.into();
    }
    #[cfg(windows)]
    if let Some(local_data) = dirs::data_local_dir() {
        if let Some(binary) =
            super::windows_cli::resolve(&local_data, &super::process::running_windows_cli_paths())
        {
            return binary;
        }
    }
    // Finder-launched apps do not inherit the interactive shell's PATH.
    #[cfg(target_os = "macos")]
    for bundle in ["/Applications/ChatGPT.app", "/Applications/Codex.app"] {
        for relative in [
            "Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS/codex",
            "Contents/Resources/codex",
        ] {
            let binary = Path::new(bundle).join(relative);
            if binary.is_file() {
                return binary;
            }
        }
    }
    "codex".into()
}

// Run while Desktop is closed so it can acquire the rollout writer on launch.
pub(super) async fn prepare_reopen_recovery(verified_account: bool) -> Result<(), String> {
    let _guard = RECOVERY_LOCK.lock().await;
    if !verified_account {
        // Discard all recovery work, keeping only the IDs for the one-shot report.
        let mut pending = PENDING_RECOVERY.lock().map_err(|e| e.to_string())?;
        pending.skipped = pending
            .sessions
            .drain(..)
            .map(|session| session.id)
            .collect();
        pending.goals.clear();
        return Ok(());
    }
    let mut candidates = PENDING_RECOVERY
        .lock()
        .map_err(|e| e.to_string())?
        .sessions
        .clone();
    // Recheck the last turn after close, off the async worker: a rollout can
    // change after preparation and may contain a whole conversation.
    let (candidates, home, mut goals) = tokio::task::spawn_blocking(move || {
        candidates.retain(StoppedSession::should_check_goal);
        let home = crate::auth::get_codex_home().map_err(|e| e.to_string())?;
        let goals = goal_fallbacks(&candidates, &home);
        Ok::<_, String>((candidates, home, goals))
    })
    .await
    .map_err(|e| e.to_string())??;
    if candidates.is_empty() {
        return Ok(());
    }
    reactivate_goals(&candidates, &home, &mut goals).await?;
    PENDING_RECOVERY.lock().map_err(|e| e.to_string())?.goals = goals;
    Ok(())
}

// Every candidate is Goal-attributed, even quota interruptions without a
// running snapshot. A lookup failure must never route one to codex queue.
fn goal_fallbacks(candidates: &[StoppedSession], home: &Path) -> HashMap<String, GoalRecovery> {
    candidates
        .iter()
        .map(|session| {
            let outcome = goal_reopen_offset(session, home)
                .map(|offset| {
                    GoalRecovery::Open(GoalReopen {
                        offset,
                        active_confirmed: false,
                    })
                })
                .unwrap_or_else(GoalRecovery::Failed);
            (session.id.clone(), outcome)
        })
        .collect()
}

fn goal_reopen_offset(session: &StoppedSession, home: &Path) -> Result<u64, String> {
    let length = fs::metadata(&session.path)
        .map_err(|_| "Could not read the conversation log for Goal recovery")?
        .len();
    let receipt = recovery_receipt_path(home, &session.id);
    if load_pending_receipt(&receipt, &session.path, length)?.is_some() {
        return Err("An earlier recovery message may still be queued. Open the conversation to check its queue before resuming the Goal.".into());
    }
    Ok(length)
}

async fn reactivate_goals(
    candidates: &[StoppedSession],
    home: &Path,
    outcomes: &mut HashMap<String, GoalRecovery>,
) -> Result<(), String> {
    let mut command = goal_helper_tree::command(codex_binary());
    command
        .arg("app-server")
        .env("CODEX_HOME", home)
        .kill_on_drop(true)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    let Ok((mut child, tree)) = goal_helper_tree::spawn(&mut command).await else {
        eprintln!("Could not start Codex app server for Goal recovery");
        return Ok(());
    };
    run_goal_helper(
        &mut child,
        tree,
        candidates,
        home,
        outcomes,
        std::time::Duration::from_secs(15),
    )
    .await
}

async fn run_goal_helper(
    child: &mut tokio::process::Child,
    tree: goal_helper_tree::Tree,
    candidates: &[StoppedSession],
    home: &Path,
    outcomes: &mut HashMap<String, GoalRecovery>,
    budget: std::time::Duration,
) -> Result<(), String> {
    // Keep ownership outside the deadline so cancellation cannot leave a
    // rollout writer racing Desktop startup.
    let result = tokio::time::timeout(budget, async {
        let mut stdin = child.stdin.take().ok_or("Codex app server has no stdin")?;
        let stdout = child
            .stdout
            .take()
            .ok_or("Codex app server has no stdout")?;
        let mut lines = tokio::io::BufReader::new(stdout).lines();
        reactivate_goals_on_server(candidates, home, outcomes, &mut stdin, &mut lines).await?;
        drop(stdin);
        while lines
            .next_line()
            .await
            .map_err(|_| "Could not read Codex app server output")?
            .is_some()
        {}
        child
            .wait()
            .await
            .map_err(|_| "Could not wait for Codex app server")?;
        Ok::<_, String>(())
    })
    .await;
    // Always clean up, even after timeout or a premature EOF. Unlike a Windows
    // job, a Unix group cannot prevent a launcher from detaching before exec.
    goal_helper_tree::finish(child, &tree).await?;
    match result {
        Ok(Ok(())) => return Ok(()),
        Ok(Err(reason)) => eprintln!("Goal recovery helper stopped: {reason}"),
        Err(_) => eprintln!("Goal recovery helper timed out"),
    }
    #[cfg(unix)]
    if goal_helper_tree::possible_wrapper(&tree) {
        // A clean snapshot alone cannot exclude a delayed app-server launch.
        return Err(goal_helper_tree::EXIT_WARNING.into());
    }
    Ok(())
}

async fn reactivate_goals_on_server(
    candidates: &[StoppedSession],
    home: &Path,
    outcomes: &mut HashMap<String, GoalRecovery>,
    stdin: &mut (impl AsyncWrite + Unpin),
    lines: &mut tokio::io::Lines<impl AsyncBufRead + Unpin>,
) -> Result<(), String> {
    let initialized = goal_rpc(
        stdin,
        lines,
        0,
        "initialize",
        serde_json::json!({
            "clientInfo": {"name": "codex-switcher", "version": env!("CARGO_PKG_VERSION")},
            "capabilities": {"experimentalApi": true}
        }),
    )
    .await?;
    if initialized.get("result").is_none() {
        // A responding but incompatible server leaves the existing fallbacks intact.
        eprintln!("Codex app server rejected Goal recovery initialization");
        return Ok(());
    }
    stdin
        .write_all(b"{\"method\":\"initialized\"}\n")
        .await
        .map_err(|_| "Could not initialize Codex app server")?;

    for (index, session) in candidates.iter().enumerate() {
        if matches!(outcomes.get(&session.id), Some(GoalRecovery::Failed(_))) {
            continue;
        }
        let id = 1 + index * 2;
        let response = goal_rpc(
            stdin,
            lines,
            id,
            "thread/goal/get",
            serde_json::json!({"threadId": session.id}),
        )
        .await?;
        let lookup = goal_lookup(&response);
        match lookup {
            GoalLookup::Message => {
                if outcomes.contains_key(&session.id) {
                    outcomes.insert(session.id.clone(), GoalRecovery::Skip);
                }
                continue;
            }
            GoalLookup::Unavailable => continue,
            GoalLookup::Unsupported => break,
            GoalLookup::Skip => {
                outcomes.insert(session.id.clone(), GoalRecovery::Skip);
                continue;
            }
            GoalLookup::Active | GoalLookup::Reactivate => {}
        };
        let offset = match goal_reopen_offset(session, home) {
            Ok(offset) => offset,
            Err(reason) => {
                outcomes.insert(session.id.clone(), GoalRecovery::Failed(reason));
                continue;
            }
        };
        if lookup == GoalLookup::Reactivate {
            outcomes.insert(session.id.clone(), GoalRecovery::Failed(
                "Codex may have applied the Goal update, but Switcher could not verify it. Open the conversation to check.".into(),
            ));
            let updated = goal_rpc(
                stdin,
                lines,
                id + 1,
                "thread/goal/set",
                serde_json::json!({"threadId": session.id, "status": "active"}),
            )
            .await?;
            if updated["result"]["goal"]["status"] != "active" {
                if updated.get("error").is_some() {
                    outcomes.insert(session.id.clone(), GoalRecovery::Failed(
                        "Codex returned an error while reactivating the quota-limited Goal. Open the conversation to check.".into(),
                    ));
                }
                continue;
            }
        }
        outcomes.insert(
            session.id.clone(),
            GoalRecovery::Open(GoalReopen {
                offset,
                active_confirmed: true,
            }),
        );
    }
    Ok(())
}

fn goal_lookup(response: &Value) -> GoalLookup {
    let error = &response["error"];
    let message = error["message"].as_str().unwrap_or_default();
    if error["code"] == -32601
        || (error["code"] == -32600
            && message.contains("thread/goal/get")
            && (message.contains("unknown variant") || message.contains("unknown method")))
        || message == "goals feature is disabled"
    {
        return GoalLookup::Unsupported;
    }
    let Some(goal) = response.pointer("/result/goal") else {
        return GoalLookup::Unavailable;
    };
    match goal["status"].as_str() {
        Some("usageLimited") => GoalLookup::Reactivate,
        Some("active") => GoalLookup::Active,
        Some("complete") => GoalLookup::Message,
        Some(_) => GoalLookup::Skip,
        None if goal.is_null() => GoalLookup::Message,
        None => GoalLookup::Unavailable,
    }
}

async fn goal_rpc(
    stdin: &mut (impl AsyncWrite + Unpin),
    lines: &mut tokio::io::Lines<impl AsyncBufRead + Unpin>,
    id: usize,
    method: &str,
    params: Value,
) -> Result<Value, String> {
    let request = serde_json::json!({"id": id, "method": method, "params": params});
    stdin
        .write_all(format!("{request}\n").as_bytes())
        .await
        .map_err(|_| format!("Could not send {method} to Codex app server"))?;
    while let Some(line) = lines
        .next_line()
        .await
        .map_err(|_| format!("Could not read {method} response from Codex app server"))?
    {
        if let Ok(response) = serde_json::from_str::<Value>(&line) {
            if response["id"].as_u64() == Some(id as u64)
                && (response.get("result").is_some() || response["error"]["code"].is_i64())
            {
                return Ok(response);
            }
        }
    }
    Err(format!("Codex app server exited during {method}"))
}

async fn open_desktop_thread(id: String) -> Result<(), String> {
    let url = format!("codex://threads/{id}");
    // Ask the shell for the registered handler directly; PowerShell remains the fallback.
    #[cfg(windows)]
    {
        use super::windows_native::{shell_open, ShellOpen};
        let target = url.clone();
        // shell_open has its own timeout. After one, the chat may still open late,
        // so report it instead of starting the PowerShell fallback as a second launch.
        match tokio::task::spawn_blocking(move || shell_open(&target)).await {
            Ok(ShellOpen::Opened) => return Ok(()),
            Ok(ShellOpen::TimedOut) => return Err("Opening the conversation timed out".into()),
            Ok(ShellOpen::Failed) | Err(_) => {}
        }
    }
    #[cfg(target_os = "macos")]
    let mut command = tokio::process::Command::new("open");
    #[cfg(windows)]
    let mut command = {
        let mut command = tokio::process::Command::new("powershell.exe");
        command.creation_flags(0x08000000);
        command.args(["-NoProfile", "-NonInteractive", "-Command",
            "$ErrorActionPreference = 'Stop'; Start-Process -FilePath $env:CODEX_SWITCHER_THREAD_URL"]);
        command.env("CODEX_SWITCHER_THREAD_URL", &url);
        command
    };
    #[cfg(not(any(target_os = "macos", windows)))]
    let mut command = tokio::process::Command::new("xdg-open");
    // Explorer's exit status does not reliably report URL activation. On Windows,
    // use the registered protocol handler via Start-Process and verify delivery below.
    #[cfg(not(windows))]
    command.arg(url);
    let output = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        command.kill_on_drop(true).output(),
    )
    .await
    .map_err(|_| "Opening the conversation timed out".to_string())?
    .map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err("Could not open the conversation in Codex desktop".into());
    }
    Ok(())
}

async fn resume_goal_session<F, Fut>(
    session: &StoppedSession,
    goal: GoalReopen,
    open_thread: F,
) -> Result<RecoveryConfirmation, String>
where
    F: FnOnce(String) -> Fut,
    Fut: std::future::Future<Output = Result<(), String>>,
{
    if read_goal_turn(&session.path, goal.offset)? == GoalTurnEvidence::Started {
        return Ok(RecoveryConfirmation::Started);
    }
    open_thread(session.id.clone()).await?;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(60);
    let mut first_unattributed_turn = None;
    loop {
        let now = tokio::time::Instant::now();
        match read_goal_turn(&session.path, goal.offset)? {
            GoalTurnEvidence::Started => return Ok(RecoveryConfirmation::Started),
            GoalTurnEvidence::Unattributed => {
                // Older Codex rollouts cannot prove what started the turn.
                let observed_at = *first_unattributed_turn.get_or_insert(now);
                if now.duration_since(observed_at) >= std::time::Duration::from_secs(5) {
                    return Ok(RecoveryConfirmation::Unconfirmed(goal.unconfirmed()));
                }
            }
            GoalTurnEvidence::Pending => {}
        }
        if now >= deadline {
            return Ok(RecoveryConfirmation::Unconfirmed(goal.unconfirmed()));
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
}

fn read_goal_turn(path: &Path, offset: u64) -> Result<GoalTurnEvidence, String> {
    let mut file = fs::File::open(path).map_err(|error| error.to_string())?;
    if file.metadata().map_err(|error| error.to_string())?.len() < offset {
        return Err("Session log changed before a resumed Goal turn could be confirmed".into());
    }
    file.seek(SeekFrom::Start(offset))
        .map_err(|error| error.to_string())?;
    let mut started = false;
    let mut saw_unattributed = false;
    for line in BufReader::new(file).lines() {
        let line = line.map_err(|error| error.to_string())?;
        let Ok(value) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if value["type"] != "event_msg" {
            continue;
        }
        let payload = &value["payload"];
        match payload["type"].as_str() {
            Some("task_started" | "turn_started") => {
                if started {
                    return Ok(GoalTurnEvidence::Started);
                }
                let trigger = payload["turn_attribution"]["turn_trigger"].as_str();
                started = trigger == Some("goal");
                saw_unattributed |= trigger.is_none();
            }
            Some("error" | "turn_failed" | "turn_aborted") if started => {
                return Err("The recovery Goal turn failed or was stopped. Check the conversation in Codex.".into());
            }
            Some("task_complete") if started => {
                return if payload["error"].is_null() {
                    Ok(GoalTurnEvidence::Started)
                } else {
                    Err("The recovery Goal turn failed. Check the conversation in Codex.".into())
                };
            }
            _ => {}
        }
    }
    Ok(if started {
        GoalTurnEvidence::Started
    } else if saw_unattributed {
        GoalTurnEvidence::Unattributed
    } else {
        GoalTurnEvidence::Pending
    })
}

async fn resume_session<F, Fut>(
    session: &StoppedSession,
    home: &Path,
    binary: &Path,
    open_thread: F,
    wait_seconds: u64,
) -> Result<(), String>
where
    F: FnOnce(String) -> Fut,
    Fut: std::future::Future<Output = Result<(), String>>,
{
    // A timed-out delivery may still be queued. Keep a receipt across Switcher
    // restarts so retrying opens that chat instead of submitting a duplicate.
    let receipt = recovery_receipt_path(home, &session.id);
    fs::create_dir_all(home.join("switcher-recovery")).map_err(|error| error.to_string())?;
    let length = fs::metadata(&session.path)
        .map_err(|error| error.to_string())?
        .len();
    let pending = load_pending_receipt(&receipt, &session.path, length)?;
    let needs_queue = pending.is_none();
    let mut delivery = pending.unwrap_or_else(|| RecoveryReceipt {
        offset: length,
        prompt: format!(
            "{CONTINUE_PROMPT}\n\n[Codex Switcher recovery: {}]",
            uuid::Uuid::new_v4()
        ),
        queued: false,
        queue_error: None,
    });
    if needs_queue {
        save_receipt(&receipt, &delivery)?;
        let mut command = tokio::process::Command::new(binary);
        #[cfg(windows)]
        command.creation_flags(0x08000000);
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            command
                .env("CODEX_HOME", home)
                .kill_on_drop(true)
                .args([
                    "queue",
                    "--thread",
                    &session.id,
                    "--message",
                    &delivery.prompt,
                ])
                .output(),
        )
        .await;
        match result {
            Ok(Ok(output)) if output.status.success() => {
                delivery.queued = true;
                save_receipt(&receipt, &delivery)?;
            }
            Ok(Err(error)) => {
                let _ = fs::remove_file(&receipt);
                return Err(format!("Could not run Codex CLI: {error}"));
            }
            // Keep only safe process diagnostics, not potentially sensitive CLI output.
            Ok(Ok(output)) => {
                delivery.queue_error = Some(format!("Codex CLI exited with {}", output.status));
                save_receipt(&receipt, &delivery)?;
            }
            Err(_) => {
                delivery.queue_error = Some("Codex CLI timed out after 10 seconds".into());
                save_receipt(&receipt, &delivery)?;
            }
        }
    }

    // Queue only persists a message. Loading the desktop chat starts its queue.
    open_thread(session.id.clone()).await?;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(wait_seconds);
    loop {
        if let Some(result) = read_resume_result(&session.path, &delivery)? {
            let _ = fs::remove_file(&receipt);
            return result;
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(if delivery.queued {
                "Continuation is queued, but its turn was not confirmed. Open this chat in Codex to inspect its queue; retrying will not submit another message".into()
            } else {
                format!("Queue delivery is unknown. {}. Open this chat and inspect its queue. If the recovery message is absent, remove {} before retrying; automatic resubmission is suppressed to avoid duplicates", delivery.queue_error.as_deref().unwrap_or("The previous attempt did not retain its CLI failure details"), receipt.display())
            });
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
}

fn recovery_receipt_path(home: &Path, id: &str) -> PathBuf {
    home.join("switcher-recovery").join(format!("{id}.offset"))
}

fn load_pending_receipt(
    receipt: &Path,
    rollout: &Path,
    length: u64,
) -> Result<Option<RecoveryReceipt>, String> {
    let previous = match fs::read_to_string(receipt) {
        Ok(value) => serde_json::from_str::<RecoveryReceipt>(&value)
            .map_err(|_| format!("Unreadable recovery receipt at {}. Inspect the chat's queue before removing this receipt to retry", receipt.display()))?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    if previous.offset > length {
        return Err(
            "Session log changed; inspect the conversation before retrying recovery".into(),
        );
    }
    Ok(read_resume_result(rollout, &previous)?
        .is_none()
        .then_some(previous))
}

fn save_receipt(path: &Path, receipt: &RecoveryReceipt) -> Result<(), String> {
    fs::write(
        path,
        serde_json::to_vec(receipt).map_err(|error| error.to_string())?,
    )
    .map_err(|error| error.to_string())
}

fn read_resume_result(
    path: &Path,
    receipt: &RecoveryReceipt,
) -> Result<Option<Result<(), String>>, String> {
    let mut file = fs::File::open(path).map_err(|error| error.to_string())?;
    file.seek(SeekFrom::Start(receipt.offset))
        .map_err(|error| error.to_string())?;
    let mut started = false;
    let mut matched = false;
    let mut turn_id: Option<String> = None;
    for line in BufReader::new(file).lines() {
        let line = line.map_err(|error| error.to_string())?;
        let Ok(value) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let payload = &value["payload"];
        if started && value["type"] == "response_item" && payload["role"] == "user" {
            let message_turn =
                payload["internal_chat_message_metadata_passthrough"]["turn_id"].as_str();
            if message_turn.is_none() || message_turn == turn_id.as_deref() {
                matched |= payload["content"].as_array().is_some_and(|items| {
                    items
                        .iter()
                        .any(|item| item["text"].as_str() == Some(&receipt.prompt))
                });
            }
        }
        if value["type"] != "event_msg" {
            continue;
        }
        match payload["type"].as_str() {
            Some("task_started" | "turn_started") => {
                if matched {
                    return Ok(Some(Ok(())));
                }
                started = true;
                turn_id = payload["turn_id"].as_str().map(str::to_owned);
            }
            Some("user_message") if started => {
                matched |= payload["message"].as_str() == Some(&receipt.prompt)
            }
            Some("task_complete" | "turn_failed" | "turn_aborted") => {
                if matched {
                    return Ok(Some(
                        if payload["error"].is_null() && payload["type"] == "task_complete" {
                            Ok(())
                        } else {
                            Err("The recovery turn started but failed or was stopped; check the conversation in Codex".into())
                        },
                    ));
                }
                started = false;
            }
            Some("error") if matched => {
                return Ok(Some(Err(
                    "The recovery turn reported an error; check the conversation in Codex".into(),
                )))
            }
            _ => {}
        }
    }
    Ok(matched.then_some(Ok(())))
}

#[cfg(test)]
fn find_quota_stopped_sessions() -> Vec<StoppedSession> {
    find_recoverable_sessions(&std::collections::HashSet::new())
}

#[cfg(any(not(windows), test))]
fn find_recoverable_sessions(open: &std::collections::HashSet<PathBuf>) -> Vec<StoppedSession> {
    scan_recoverable_sessions(|path| {
        open.contains(path)
            .then(|| super::running_recovery::capture(path))
            .flatten()
    })
}

#[cfg(windows)]
fn find_windows_recoverable_sessions() -> Result<Vec<StoppedSession>, String> {
    let owners = super::process::recovery_process_targets()?;
    find_windows_recoverable_sessions_for(&owners)
}

#[cfg(windows)]
fn find_windows_recoverable_sessions_for(
    owners: &std::collections::HashSet<u32>,
) -> Result<Vec<StoppedSession>, String> {
    let mut query_budget = std::time::Duration::from_secs(5);
    let mut inventory_error = None;
    let sessions = scan_recoverable_sessions(|path| {
        if owners.is_empty() {
            return None;
        }
        // Check the log first so idle conversations do not require a Win32 query.
        let running = super::running_recovery::capture(path)?;
        // Only ownership queries count: reading large finished logs must not block a switch.
        if query_budget.is_zero() {
            inventory_error
                .get_or_insert_with(|| "Inspecting running Windows Codex chats timed out".into());
            return None;
        }
        let started = std::time::Instant::now();
        let owned_by = super::running_recovery::windows_rollout_owners(path);
        query_budget = query_budget.saturating_sub(started.elapsed());
        match owned_by {
            Ok(pids) => pids
                .iter()
                .any(|pid| owners.contains(pid))
                .then_some(running),
            Err(error) => {
                inventory_error.get_or_insert_with(|| {
                    format!("Could not verify which Codex process owns a running chat: {error}")
                });
                None
            }
        }
    });
    match inventory_error {
        Some(error) => Err(error),
        None => Ok(sessions),
    }
}

fn scan_recoverable_sessions(
    capture_running: impl FnMut(&Path) -> Option<super::running_recovery::RunningTurn>,
) -> Vec<StoppedSession> {
    let Ok(home) = crate::auth::get_codex_home() else {
        return Vec::new();
    };
    scan_session_dir(&home.join("sessions"), capture_running)
}

fn scan_session_dir(
    root: &Path,
    mut capture_running: impl FnMut(&Path) -> Option<super::running_recovery::RunningTurn>,
) -> Vec<StoppedSession> {
    let now = SystemTime::now();
    let mut rollouts = Vec::new();
    collect_recent_rollouts(root, &now, &mut rollouts);
    rollouts.sort_by(|(left, _), (right, _)| right.cmp(left));
    rollouts
        .into_iter()
        .filter_map(|(_, path)| {
            let id = session_id(&path)?;
            let running = capture_running(&path);
            if running.is_none() && !has_usage_limit_failure(&path) {
                return None;
            }
            Some(StoppedSession { id, path, running })
        })
        .take(MAX_SESSIONS)
        .collect()
}

fn collect_recent_rollouts(
    root: &Path,
    now: &SystemTime,
    rollouts: &mut Vec<(SystemTime, PathBuf)>,
) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_recent_rollouts(&path, now, rollouts);
        } else if path.extension().and_then(|value| value.to_str()) == Some("jsonl") {
            if let Some(modified) = recent_modified(&path, now) {
                rollouts.push((modified, path));
            }
        }
    }
}

fn recent_modified(path: &Path, now: &SystemTime) -> Option<SystemTime> {
    let modified = fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .ok()?;
    let recent = |time: &SystemTime| matches!(now.duration_since(*time), Ok(age) if age.as_secs() <= ACTIVE_WINDOW_SECS);
    if recent(&modified) {
        return Some(modified);
    }
    // Windows may keep the old modified time until Codex closes a resumed chat's log.
    // Elsewhere the modified time is reliable, so old logs are not opened.
    if !cfg!(any(windows, test)) {
        return None;
    }
    // Events can be written while scanning, but a far-future time is a wrong clock.
    last_event_time(path)
        .filter(|time| *time <= *now + std::time::Duration::from_secs(60))
        .map(|time| time.min(*now))
        .filter(recent)
}

fn last_event_time(path: &Path) -> Option<SystemTime> {
    // shortcut: a final record over 64 KB is not seen; read further back if that matters.
    const TAIL_BYTES: u64 = 64 * 1024;
    let mut file = fs::File::open(path).ok()?;
    let start = file.metadata().ok()?.len().saturating_sub(TAIL_BYTES);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut tail = Vec::new();
    file.take(TAIL_BYTES).read_to_end(&mut tail).ok()?;
    tail.rsplit(|byte| *byte == b'\n').find_map(|line| {
        let value: Value = serde_json::from_slice(line).ok()?;
        let time = chrono::DateTime::parse_from_rfc3339(value["timestamp"].as_str()?).ok()?;
        Some(time.into())
    })
}

fn session_id(path: &Path) -> Option<String> {
    let file = fs::File::open(path).ok()?;
    let line = BufReader::new(file).lines().next()?.ok()?;
    let value: Value = serde_json::from_str(&line).ok()?;
    if value.get("type")?.as_str()? != "session_meta" {
        return None;
    }
    let payload = value.get("payload")?;
    // Internal agents have their own rollouts but are controlled by their parent chat.
    if payload.get("source").is_some_and(|source| {
        source.get("subagent").is_some() || source.as_str() == Some("subagent")
    }) || payload
        .get("agent_path")
        .and_then(Value::as_str)
        .is_some_and(|path| path != "/root" && !path.is_empty())
    {
        return None;
    }
    let id = payload.get("id")?.as_str()?;
    uuid::Uuid::parse_str(id).ok()?;
    Some(id.to_owned())
}

fn has_usage_limit_failure(path: &Path) -> bool {
    quota_stopped_turn(path).is_some()
}

#[derive(PartialEq)]
enum QuotaTurn {
    Ordinary,
    Goal,
}

fn quota_stopped_turn(path: &Path) -> Option<QuotaTurn> {
    let file = fs::File::open(path).ok()?;
    let mut read_failed = false;
    let blocked =
        quota_stopped_turn_lines(BufReader::new(file).lines().map_while(|line| match line {
            Ok(line) => Some(line),
            Err(_) => {
                read_failed = true;
                None
            }
        }));
    blocked.filter(|_| !read_failed)
}

fn quota_stopped_turn_lines<I>(lines: I) -> Option<QuotaTurn>
where
    I: IntoIterator<Item = String>,
{
    let mut quota_stopped = false;
    let mut turn = QuotaTurn::Ordinary;
    for line in lines {
        let Ok(value) = serde_json::from_str::<Value>(&line) else {
            // A partial record may contain a later resume or completion.
            turn = QuotaTurn::Ordinary;
            quota_stopped = false;
            continue;
        };
        let payload = &value["payload"];
        if value["type"] == "response_item"
            && payload["type"] == "message"
            && payload["role"] == "user"
        {
            quota_stopped = false;
        }
        // Never match error text quoted in messages, tool results, or metadata.
        if value.get("type").and_then(Value::as_str) != Some("event_msg") {
            continue;
        }
        match payload["type"].as_str() {
            Some("task_started" | "turn_started") => {
                turn = if payload["turn_attribution"]["turn_trigger"] == "goal" {
                    QuotaTurn::Goal
                } else {
                    QuotaTurn::Ordinary
                };
                quota_stopped = false;
            }
            Some("user_message" | "turn_aborted") => {
                quota_stopped = false;
            }
            Some("task_complete" | "turn_failed") => {
                quota_stopped = is_usage_limit_error(&payload["error"]);
            }
            Some("error") => {
                quota_stopped = is_usage_limit_error(payload);
            }
            _ => {}
        }
    }
    quota_stopped.then_some(turn)
}

fn is_usage_limit_error(error: &Value) -> bool {
    // Prefer the structured code: the displayed message varies by plan/workspace.
    matches!(
        error.get("codex_error_info").and_then(Value::as_str),
        Some("usage_limit_exceeded")
    ) || error
        .get("message")
        .and_then(Value::as_str)
        .is_some_and(|message| {
            message.trim().starts_with("You've hit your usage limit.")
                || message.trim().starts_with("You’ve hit your usage limit.")
        })
}

#[cfg(test)]
mod tests {
    #[test]
    fn checks_recent_rollouts_newest_first_before_selecting_candidates() {
        let _fixture = crate::auth::test_support::TestHome::new();
        let root = crate::auth::get_codex_home().unwrap().join("sessions");
        std::fs::create_dir_all(&root).unwrap();
        let now = std::time::SystemTime::now();
        for (name, minutes_ago) in [("newest", 1), ("older", 3), ("middle", 2)] {
            let path = root.join(format!("{name}.jsonl"));
            let metadata = json!({"type":"session_meta", "payload":{"id":uuid::Uuid::new_v4()}});
            std::fs::write(&path, format!("{metadata}\n")).unwrap();
            std::fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(now - std::time::Duration::from_secs(60 * minutes_ago))
                .unwrap();
        }
        let mut checked = Vec::new();
        let candidates = super::scan_session_dir(&root, |path| {
            checked.push(path.file_stem().unwrap().to_str().unwrap().to_owned());
            None
        });
        assert!(candidates.is_empty());
        assert_eq!(checked, ["newest", "middle", "older"]);
    }

    #[test]
    fn resumed_chats_with_an_old_modified_time_are_still_checked() {
        let _fixture = crate::auth::test_support::TestHome::new();
        let root = crate::auth::get_codex_home().unwrap().join("sessions");
        std::fs::create_dir_all(&root).unwrap();
        let two_days_ago =
            std::time::SystemTime::now() - std::time::Duration::from_secs(48 * 60 * 60);
        for (name, last_event) in [
            ("resumed", std::time::SystemTime::now()),
            ("finished", two_days_ago),
            (
                "wrong-clock",
                std::time::SystemTime::now() + std::time::Duration::from_secs(60 * 60),
            ),
        ] {
            let path = root.join(format!("{name}.jsonl"));
            let metadata = json!({"type":"session_meta", "payload":{"id":uuid::Uuid::new_v4()}});
            let time = chrono::DateTime::<chrono::Utc>::from(last_event).to_rfc3339();
            let started =
                json!({"timestamp":time, "type":"event_msg", "payload":{"type":"task_started"}});
            let padding = "x".repeat(70 * 1024);
            // The last record is still being written.
            std::fs::write(
                &path,
                format!("{metadata}\n{padding}\n{started}\n{{\"timestamp\":"),
            )
            .unwrap();
            std::fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(two_days_ago)
                .unwrap();
        }
        let mut checked = Vec::new();
        super::scan_session_dir(&root, |path| {
            checked.push(path.file_stem().unwrap().to_str().unwrap().to_owned());
            None
        });
        assert_eq!(checked, ["resumed"]);
    }

    #[cfg(windows)]
    #[test]
    fn windows_recovers_owned_running_chats_and_quota_failures() {
        let _fixture = crate::auth::test_support::TestHome::new();
        let root = crate::auth::get_codex_home().unwrap().join("sessions");
        std::fs::create_dir_all(&root).unwrap();
        let mut held_files = Vec::new();
        let mut expected = Vec::new();
        for (name, keep_open, payload) in [
            (
                "goal",
                true,
                event(json!({"type":"task_started", "turn_attribution":{"turn_trigger":"goal"}})),
            ),
            ("chat", true, event(json!({"type":"task_started"}))),
            ("unowned", false, event(json!({"type":"task_started"}))),
            ("completed", true, event(json!({"type":"task_complete"}))),
            ("quota", false, quota_failure()),
        ] {
            let path = root.join(format!("{name}.jsonl"));
            let id = uuid::Uuid::new_v4().to_string();
            let metadata = json!({"type":"session_meta", "payload":{"id":id}});
            std::fs::write(&path, format!("{metadata}\n{payload}\n")).unwrap();
            if keep_open {
                held_files.push(
                    std::fs::OpenOptions::new()
                        .append(true)
                        .open(&path)
                        .unwrap(),
                );
            }
            if matches!(name, "goal" | "chat" | "quota") {
                expected.push((id, keep_open));
            }
        }
        let sessions =
            super::find_windows_recoverable_sessions_for(&std::collections::HashSet::from([
                std::process::id(),
            ]))
            .unwrap();
        let mut found: Vec<_> = sessions
            .into_iter()
            .map(|session| (session.id, session.running.is_some()))
            .collect();
        found.sort_unstable();
        expected.sort_unstable();
        assert_eq!(found, expected);
        drop(held_files);
    }

    fn has_usage_limit_failure_lines(lines: impl IntoIterator<Item = String>) -> bool {
        super::quota_stopped_turn_lines(lines).is_some()
    }

    #[test]
    fn quota_recovery_checks_only_the_last_turn_for_goal_attribution() {
        let _fixture = crate::auth::test_support::TestHome::new();
        let home = crate::auth::get_codex_home().unwrap();
        std::fs::create_dir_all(&home).unwrap();
        let session = super::StoppedSession {
            id: uuid::Uuid::new_v4().to_string(),
            path: home.join("quota.jsonl"),
            running: None,
        };
        let goal =
            event(json!({"type":"task_started", "turn_attribution":{"turn_trigger":"goal"}}));
        let ordinary =
            event(json!({"type":"turn_started", "turn_attribution":{"turn_trigger":"composer"}}));
        let failure = quota_failure();
        for (log, check_goal) in [
            (format!("{goal}\n{ordinary}\n{failure}"), false),
            (format!("{ordinary}\n{goal}\n{failure}"), true),
            (failure, false),
        ] {
            std::fs::write(&session.path, log).unwrap();
            assert!(session.needs_recovery());
            assert_eq!(session.should_check_goal(), check_goal);
        }
    }

    use serde_json::{json, Value};

    #[test]
    fn goal_recovery_includes_an_owned_running_turn_without_a_quota_error() {
        let _fixture = crate::auth::test_support::TestHome::new();
        let home = crate::auth::get_codex_home().unwrap();
        std::fs::create_dir_all(&home).unwrap();
        let path = home.join("running.jsonl");
        let started =
            event(json!({"type":"task_started", "turn_attribution":{"turn_trigger":"goal"}}));
        std::fs::write(&path, format!("{started}\n")).unwrap();
        let running = super::super::running_recovery::capture(&path).unwrap();
        let session = super::StoppedSession {
            id: uuid::Uuid::new_v4().to_string(),
            path: path.clone(),
            running: Some(running),
        };
        assert!(session.should_check_goal());
        let unresolved = super::goal_fallbacks(std::slice::from_ref(&session), &home);
        assert!(matches!(
            unresolved.get(&session.id),
            Some(super::GoalRecovery::Open(goal)) if !goal.active_confirmed
        ));
        std::fs::create_dir_all(home.join("switcher-recovery")).unwrap();
        super::save_receipt(
            &super::recovery_receipt_path(&home, &session.id),
            &super::RecoveryReceipt {
                offset: 0,
                prompt: "Pending recovery".into(),
                queued: true,
                queue_error: None,
            },
        )
        .unwrap();
        let unresolved = super::goal_fallbacks(std::slice::from_ref(&session), &home);
        assert!(matches!(
            unresolved.get(&session.id),
            Some(super::GoalRecovery::Failed(reason)) if reason.contains("still be queued")
        ));
        let stopped = event(json!({"type":"turn_aborted"}));
        std::fs::write(&path, format!("{started}\n{stopped}\n")).unwrap();
        assert!(!session.should_check_goal());

        let ordinary =
            event(json!({"type":"task_started", "turn_attribution":{"turn_trigger":"composer"}}));
        std::fs::write(&path, format!("{ordinary}\n")).unwrap();
        let ordinary_session = super::StoppedSession {
            running: super::super::running_recovery::capture(&path),
            ..session
        };
        assert!(ordinary_session.needs_recovery());
        assert!(
            !ordinary_session.should_check_goal(),
            "an ordinary turn must ignore any saved Goal"
        );
    }

    #[test]
    fn goal_lookup_keeps_completed_chats_and_lookup_errors_on_message_recovery() {
        use super::{goal_lookup, GoalLookup};

        for response in [
            json!({"result": {"goal": null}}),
            json!({"result": {"goal": {"status": "complete"}}}),
        ] {
            assert_eq!(goal_lookup(&response), GoalLookup::Message);
        }
        assert_eq!(
            goal_lookup(&json!({"error": {"code": -32600, "message": "failed to load Goal data"}})),
            GoalLookup::Unavailable
        );
        for status in ["paused", "blocked", "budgetLimited"] {
            assert_eq!(
                goal_lookup(&json!({"result": {"goal": {"status": status}}})),
                GoalLookup::Skip
            );
        }
        assert_eq!(
            goal_lookup(&json!({"result": {"goal": {"status": "usageLimited"}}})),
            GoalLookup::Reactivate
        );
        assert_eq!(
            goal_lookup(
                &json!({"error": {"code": -32600, "message": "Invalid request: unknown variant `thread/goal/get`"}})
            ),
            GoalLookup::Unsupported
        );
    }

    #[test]
    fn goal_recovery_requires_a_goal_attributed_turn_after_the_snapshot() {
        use super::{read_goal_turn, GoalTurnEvidence};

        let _fixture = crate::auth::test_support::TestHome::new();
        let home = crate::auth::get_codex_home().unwrap();
        std::fs::create_dir_all(&home).unwrap();
        let path = home.join("session.jsonl");
        let old =
            event(json!({"type": "task_started", "turn_attribution": {"turn_trigger": "goal"}}));
        let user =
            event(json!({"type": "task_started", "turn_attribution": {"turn_trigger": "user"}}));
        let goal =
            event(json!({"type": "task_started", "turn_attribution": {"turn_trigger": "goal"}}));
        let legacy = event(json!({"type": "task_started"}));
        let offset = (old.len() + 1) as u64;
        std::fs::write(&path, format!("{old}\n{user}\n")).unwrap();
        assert_eq!(
            read_goal_turn(&path, offset).unwrap(),
            GoalTurnEvidence::Pending
        );
        std::fs::write(&path, format!("{old}\n{user}\n{legacy}\n")).unwrap();
        assert_eq!(
            read_goal_turn(&path, offset).unwrap(),
            GoalTurnEvidence::Unattributed
        );
        std::fs::write(&path, format!("{old}\n{user}\n{legacy}\n{goal}\n")).unwrap();
        assert_eq!(
            read_goal_turn(&path, offset).unwrap(),
            GoalTurnEvidence::Started
        );
        let error = quota_failure();
        std::fs::write(&path, format!("{old}\n{user}\n{goal}\n{error}\n")).unwrap();
        assert!(read_goal_turn(&path, offset).is_err());
    }

    #[tokio::test]
    async fn stress_recovery_interrupts_in_flight_without_dispatching_next() {
        for _ in 0..30 {
            let (tx, mut stop) = tokio::sync::watch::channel(false);
            let mut attempts = 0;
            let first = super::until_stopped(&mut stop, async {
                attempts += 1;
                tx.send_replace(true);
                std::future::pending::<()>().await
            });
            assert!(
                tokio::time::timeout(std::time::Duration::from_secs(1), first)
                    .await
                    .unwrap()
                    .is_none()
            );
            assert!(super::until_stopped(&mut stop, async {
                attempts += 1;
            })
            .await
            .is_none());
            assert_eq!(attempts, 1);
        }
    }

    #[tokio::test]
    async fn mismatched_account_discards_pending_sessions_without_blocking_reopen() {
        let _fixture = crate::auth::test_support::TestHome::new();
        let home = crate::auth::get_codex_home().unwrap();
        let session = super::StoppedSession {
            id: uuid::Uuid::new_v4().to_string(),
            path: home.join("session.jsonl"),
            running: None,
        };
        let mut other = session.clone();
        other.id = uuid::Uuid::new_v4().to_string();
        let ids = [session.id.clone(), other.id.clone()];
        assert_eq!(
            super::store_pending_sessions(vec![session, other]).unwrap(),
            2
        );
        super::prepare_reopen_recovery(false).await.unwrap();
        assert!(super::PENDING_RECOVERY.lock().unwrap().sessions.is_empty());
        let report = super::resume_pending_sessions(|_| {}).await.unwrap();
        assert_eq!(report.skipped, ids);
        assert!(report.resumed.is_empty());
        assert!(super::resume_pending_sessions(|_| {})
            .await
            .unwrap()
            .skipped
            .is_empty());
    }

    #[tokio::test]
    async fn ordinary_chats_are_attempted_before_waiting_for_goal_confirmation() {
        let _fixture = crate::auth::test_support::TestHome::new();
        let home = crate::auth::get_codex_home().unwrap();
        std::fs::create_dir_all(&home).unwrap();
        let sessions = ["first", "second", "ordinary"].map(|id| {
            let path = home.join(format!("{id}.jsonl"));
            std::fs::write(&path, quota_failure()).unwrap();
            super::StoppedSession {
                id: id.into(),
                path,
                running: None,
            }
        });
        let goals = ["first", "second"]
            .map(|id| {
                (
                    id.into(),
                    super::GoalRecovery::Open(super::GoalReopen {
                        offset: 0,
                        active_confirmed: false,
                    }),
                )
            })
            .into_iter()
            .collect();
        let attempts = std::cell::RefCell::new(Vec::new());
        let report = super::recover_sessions(
            sessions.into(),
            goals,
            &home,
            &home.join("missing-codex.exe"),
            |_| async { Ok(()) },
            |progress| {
                if let Some(id) = progress.current_session_id {
                    attempts.borrow_mut().push(id);
                }
            },
            std::time::Duration::from_millis(100),
        )
        .await;
        assert_eq!(attempts.borrow().first().unwrap(), "ordinary");
        assert_eq!(report.unconfirmed.len(), 2);
        assert!(report.timed_out);
    }

    #[tokio::test]
    async fn quota_goals_with_unavailable_or_unreached_lookups_never_queue() {
        use tokio::io::AsyncBufReadExt;
        let _fixture = crate::auth::test_support::TestHome::new();
        let home = crate::auth::get_codex_home().unwrap();
        std::fs::create_dir_all(&home).unwrap();
        let started =
            event(json!({"type":"task_started", "turn_attribution":{"turn_trigger":"goal"}}));
        let sessions = ["unavailable", "unsupported", "unreached"].map(|id| {
            let session = super::StoppedSession {
                id: id.into(),
                path: home.join(format!("{id}.jsonl")),
                running: None,
            };
            std::fs::write(&session.path, format!("{started}\n{}", quota_failure())).unwrap();
            assert!(session.should_check_goal());
            session
        });
        let mut outcomes = super::goal_fallbacks(&sessions, &home);
        let replies = br#"{"id":0,"result":{}}
{"id":1,"error":{"code":-32600}}
{"id":3,"error":{"code":-32601}}
"#;
        super::reactivate_goals_on_server(
            &sessions,
            &home,
            &mut outcomes,
            &mut tokio::io::sink(),
            &mut replies.as_slice().lines(),
        )
        .await
        .unwrap();
        let opened = std::cell::RefCell::new(Vec::new());
        let report = super::recover_sessions(
            sessions.to_vec(),
            outcomes,
            &home,
            &home.join("missing-cli"),
            |id| {
                opened.borrow_mut().push(id);
                async { Ok(()) }
            },
            |_| {},
            std::time::Duration::from_millis(100),
        )
        .await;
        assert_eq!(opened.into_inner(), ["unavailable"]);
        assert_eq!(
            report
                .unconfirmed
                .iter()
                .map(|notice| notice.session_id.as_str())
                .collect::<Vec<_>>(),
            ["unavailable", "unsupported", "unreached"]
        );
        assert!(report.failed.is_empty());
        assert!(!home.join("switcher-recovery").exists());
    }

    #[test]
    fn stalled_goal_helper() {
        if std::env::var_os("SWITCHER_TEST_STALLED_HELPER").is_some() {
            std::thread::sleep(std::time::Duration::from_secs(30));
        }
    }

    #[tokio::test]
    async fn explicit_initialization_rejection_is_not_a_transport_failure() {
        use tokio::io::AsyncBufReadExt;
        let reply = b"{\"id\":0,\"error\":{\"code\":-32601}}\n";
        super::reactivate_goals_on_server(
            &[],
            std::path::Path::new("."),
            &mut Default::default(),
            &mut tokio::io::sink(),
            &mut reply.as_slice().lines(),
        )
        .await
        .unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn clean_snapshot_after_wrapper_eof_cannot_rule_out_a_delayed_launch() {
        use std::process::Stdio;
        use tokio::process::Command;
        let _guard = super::goal_helper_tree::HELPER_TEST.lock().await;
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", "read line"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        let (mut wrapper, tree) = super::goal_helper_tree::spawn(&mut command).await.unwrap();

        // Hold a detached launcher at a barrier before it would exec the server.
        // It has no server argument and does not keep the wrapper's pipes open.
        let mut launcher = Command::new("/bin/sh")
            .args(["-c", "read line"])
            .stdin(Stdio::piped())
            .kill_on_drop(true)
            .process_group(0)
            .spawn()
            .unwrap();
        let permission = super::run_goal_helper(
            &mut wrapper,
            tree,
            &[],
            std::path::Path::new("."),
            &mut Default::default(),
            std::time::Duration::from_secs(2),
        )
        .await;
        assert_eq!(
            permission.unwrap_err(),
            super::goal_helper_tree::EXIT_WARNING
        );
        assert!(wrapper.try_wait().unwrap().is_some());
        assert!(launcher.try_wait().unwrap().is_none());
        launcher.kill().await.unwrap();
    }

    #[tokio::test]
    async fn helper_is_reaped_after_error_and_timeout() {
        use std::process::Stdio;
        let _guard = super::goal_helper_tree::HELPER_TEST.lock().await;
        for (pipe_stdin, wrapper) in [(false, false), (true, false), (false, true), (true, true)] {
            let mut command = tokio::process::Command::new(std::env::current_exe().unwrap());
            command
                .arg("stalled_goal_helper")
                .env("SWITCHER_TEST_STALLED_HELPER", "1")
                .stdin(if pipe_stdin {
                    Stdio::piped()
                } else {
                    Stdio::null()
                })
                .stdout(Stdio::piped())
                .kill_on_drop(true);
            #[cfg(unix)]
            let (mut child, tree) = if wrapper {
                super::goal_helper_tree::spawn(&mut command).await.unwrap()
            } else {
                super::goal_helper_tree::spawn_direct_test(&mut command).unwrap()
            };
            #[cfg(windows)]
            let (mut child, tree) = super::goal_helper_tree::spawn(&mut command).await.unwrap();
            let permission = super::run_goal_helper(
                &mut child,
                tree,
                &[],
                std::path::Path::new("."),
                &mut Default::default(),
                std::time::Duration::from_millis(100),
            )
            .await;
            assert!(child.try_wait().unwrap().is_some());
            if cfg!(unix) && wrapper {
                assert_eq!(
                    permission.unwrap_err(),
                    super::goal_helper_tree::EXIT_WARNING
                );
            } else {
                permission.unwrap();
            }
        }
    }

    #[tokio::test]
    async fn lost_goal_update_response_never_falls_back_to_a_second_continuation() {
        use super::{reactivate_goals_on_server, GoalRecovery, StoppedSession};
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let _fixture = crate::auth::test_support::TestHome::new();
        let home = crate::auth::get_codex_home().unwrap();
        std::fs::create_dir_all(&home).unwrap();
        let path = home.join("session.jsonl");
        std::fs::write(&path, quota_failure()).unwrap();
        let sessions = ["complete", "limited", "unread"].map(|id| StoppedSession {
            id: id.into(),
            path: path.clone(),
            running: None,
        });
        let (client, server) = tokio::io::duplex(4096);
        let (client_reader, mut client_writer) = tokio::io::split(client);
        let mut client_lines = BufReader::new(client_reader).lines();
        let (server_reader, mut server_writer) = tokio::io::split(server);
        let mut server_lines = BufReader::new(server_reader).lines();
        let mut outcomes = std::collections::HashMap::new();
        let driver = reactivate_goals_on_server(
            &sessions,
            &home,
            &mut outcomes,
            &mut client_writer,
            &mut client_lines,
        );
        let server = async move {
            for (method, result) in [
                ("initialize", Some(json!({}))),
                ("initialized", None),
                (
                    "thread/goal/get",
                    Some(json!({"goal":{"status":"complete"}})),
                ),
                (
                    "thread/goal/get",
                    Some(json!({"goal":{"status":"usageLimited"}})),
                ),
                ("thread/goal/set", None),
            ] {
                let line = server_lines.next_line().await.unwrap().unwrap();
                let request: Value = serde_json::from_str(&line).unwrap();
                assert_eq!(request["method"], method);
                if let Some(result) = result {
                    let response = json!({"id": request["id"], "result": result});
                    server_writer
                        .write_all(format!("{response}\n").as_bytes())
                        .await
                        .unwrap();
                }
                if method == "thread/goal/set" {
                    assert_eq!(
                        request["params"],
                        json!({"threadId": "limited", "status": "active"})
                    );
                }
            }
        };
        let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(3), async {
            tokio::join!(driver, server)
        })
        .await
        .unwrap();
        assert!(result.is_err());
        assert_eq!(outcomes.len(), 1);
        assert!(matches!(
            outcomes.get("limited"),
            Some(GoalRecovery::Failed(reason)) if reason.contains("may have applied")
        ));
    }

    #[tokio::test]
    async fn goal_recovery_keeps_the_message_queue_empty() {
        let _fixture = crate::auth::test_support::TestHome::new();
        let home = crate::auth::get_codex_home().unwrap();
        std::fs::create_dir_all(&home).unwrap();
        let path = home.join("session.jsonl");
        let failure = format!("{}\n", quota_failure());
        std::fs::write(&path, &failure).unwrap();
        let id = uuid::Uuid::new_v4().to_string();
        let sessions = vec![super::StoppedSession {
            id: id.clone(),
            path: path.clone(),
            running: None,
        }];
        let goals = [(
            id.clone(),
            super::GoalRecovery::Open(super::GoalReopen {
                offset: failure.len() as u64,
                active_confirmed: true,
            }),
        )]
        .into_iter()
        .collect();
        let report = super::recover_sessions(
            sessions,
            goals,
            &home,
            &home.join("missing-codex.exe"),
            |_| {
                let mut log = std::fs::OpenOptions::new()
                    .append(true)
                    .open(&path)
                    .unwrap();
                let turn = event(
                    json!({"type":"task_started", "turn_attribution":{"turn_trigger":"goal"}}),
                );
                std::io::Write::write_all(&mut log, format!("{turn}\n").as_bytes()).unwrap();
                async { Ok(()) }
            },
            |_| {},
            std::time::Duration::from_secs(2),
        )
        .await;
        assert_eq!(report.resumed, vec![id]);
        assert!(report.failed.is_empty());
        assert!(!home.join("switcher-recovery").exists());
    }

    #[tokio::test]
    async fn missing_cli_does_not_open_a_chat_or_leave_a_pending_receipt() {
        let _fixture = crate::auth::test_support::TestHome::new();
        let home = crate::auth::get_codex_home().unwrap();
        std::fs::create_dir_all(&home).unwrap();
        let session = super::StoppedSession {
            id: uuid::Uuid::new_v4().to_string(),
            path: home.join("rollout.jsonl"),
            running: None,
        };
        std::fs::write(&session.path, quota_failure()).unwrap();
        let error = super::resume_session(
            &session,
            &home,
            &home.join("missing-codex.exe"),
            |_| async { panic!("must not open a chat when CLI launch fails") },
            0,
        )
        .await
        .unwrap_err();
        assert!(error.contains("Could not run Codex CLI"));
        assert!(!home
            .join("switcher-recovery")
            .join(format!("{}.offset", session.id))
            .exists());
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "Read-only smoke test for a Windows PC with Codex desktop installed"]
    fn installed_windows_cli_supports_recovery_queue() {
        let binary = super::codex_binary();
        assert!(
            binary.is_absolute() && binary.is_file(),
            "CLI was not discovered: {}",
            binary.display()
        );
        let output = std::process::Command::new(&binary)
            .args(["queue", "--help"])
            .output()
            .unwrap();
        assert!(output.status.success());
        let help = String::from_utf8_lossy(&output.stdout);
        assert!(help.contains("--thread") && help.contains("--message"));
        println!("Recovery CLI resolved successfully: {}", binary.display());
    }

    fn event(payload: Value) -> String {
        json!({"type": "event_msg", "payload": payload}).to_string()
    }

    fn quota_failure() -> String {
        event(json!({"type": "task_complete", "error": {
            "message": "You've hit your usage limit. Review your workspace's usage settings to continue.",
            "codex_error_info": "usage_limit_exceeded"
        }}))
    }

    #[test]
    fn recovery_excludes_internal_agents_but_keeps_user_forks() {
        let _home = crate::auth::test_support::TestHome::new();
        let root = crate::auth::get_codex_home().unwrap().join("sessions");
        std::fs::create_dir_all(&root).unwrap();
        for (n, extra, expected) in [
            (
                0,
                json!({"source":{"subagent":{"thread_spawn":{"parent_thread_id":"parent"}}}}),
                false,
            ),
            (1, json!({"source":"subagent"}), false),
            (
                2,
                json!({"source":"cli", "agent_path":"/root/verify_auto_switch"}),
                false,
            ),
            (3, json!({"source":"cli", "agent_path":"/root"}), true),
            (
                4,
                json!({"source":"cli", "forked_from_id":"parent", "parent_thread_id":"parent"}),
                true,
            ),
            (5, json!({}), true),
        ] {
            let id = uuid::Uuid::new_v4().to_string();
            let mut payload = extra;
            payload["id"] = json!(id);
            let path = root.join(format!("{n}.jsonl"));
            std::fs::write(
                &path,
                format!(
                    "{}\n{}\n",
                    json!({"type":"session_meta","payload":payload}),
                    quota_failure()
                ),
            )
            .unwrap();
            assert_eq!(super::session_id(&path).is_some(), expected);
        }
        assert_eq!(super::find_quota_stopped_sessions().len(), 3);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn failed_queue_preserves_exit_status_without_cli_output_on_retry() {
        let (_fixture, session, home, binary) = delivery_fixture();
        std::fs::write(&binary, "#!/bin/sh\necho private-token >&2\nexit 7\n").unwrap();
        for _ in 0..2 {
            let error = super::resume_session(&session, &home, &binary, |_| async { Ok(()) }, 0)
                .await
                .unwrap_err();
            assert!(error.contains("exit status: 7"));
            assert!(!error.contains("private-token"));
        }
        let legacy: super::RecoveryReceipt =
            serde_json::from_value(json!({"offset":0,"prompt":"Continue", "queued":false}))
                .unwrap();
        assert!(legacy.queue_error.is_none());
    }

    #[test]
    fn detects_quota_failure_even_when_recorded_as_task_complete() {
        assert!(has_usage_limit_failure_lines([
            event(json!({"type": "task_started"})),
            quota_failure(),
            event(json!({"type": "token_count"}))
        ]));
    }

    #[test]
    fn recognizes_structured_code_and_message_fallback() {
        for error in [
            json!({"codex_error_info": "usage_limit_exceeded", "message": "Localized message"}),
            json!({"message": "You've hit your usage limit. Review your workspace's usage settings to continue."}),
            json!({"message": "You’ve hit your usage limit. Try again later."}),
        ] {
            for kind in ["task_complete", "turn_failed"] {
                assert!(has_usage_limit_failure_lines([event(
                    json!({"type": kind, "error": error})
                )]));
            }
            let mut payload = error;
            payload["type"] = json!("error");
            assert!(has_usage_limit_failure_lines([event(payload)]));
        }
    }

    #[test]
    fn skips_active_completed_cancelled_and_unrelated_failures() {
        for payload in [
            json!({"type": "task_started"}),
            json!({"type": "turn_started"}),
            json!({"type": "user_message", "message": "Continue"}),
            json!({"type": "task_complete", "error": null}),
            json!({"type": "turn_aborted"}),
            json!({"type": "turn_failed", "error": {"message": "Network error"}}),
            json!({"type": "error", "message": "Rate limit exceeded"}),
        ] {
            assert!(!has_usage_limit_failure_lines([event(payload.clone())]));
            assert!(!has_usage_limit_failure_lines([
                quota_failure(),
                event(payload)
            ]));
        }
    }

    #[test]
    fn ignores_quoted_error_text_and_tool_output() {
        let message =
            "You've hit your usage limit. Review your workspace's usage settings to continue.";
        for record in [
            json!({"type": "response_item", "payload": {"type": "message", "role": "user", "content": message}}),
            json!({"type": "event_msg", "payload": {"type": "agent_message", "message": message}}),
            json!({"type": "event_msg", "payload": {"type": "item_completed", "item": {"aggregated_output": message}}}),
            json!({"type": "response_item", "payload": {"type": "error", "message": message}}),
        ] {
            assert!(!has_usage_limit_failure_lines([record.to_string()]));
        }
    }

    #[test]
    fn latest_failure_wins_and_partial_record_fails_closed() {
        assert!(has_usage_limit_failure_lines([
            quota_failure(),
            event(json!({"type": "task_started"})),
            quota_failure()
        ]));
        assert!(!has_usage_limit_failure_lines([
            quota_failure(),
            "{partial".into()
        ]));
        assert!(!has_usage_limit_failure_lines([
            quota_failure(),
            json!({"type": "response_item", "payload": {"type": "message", "role": "user", "content": "Continue"}}).to_string()
        ]));
    }

    #[cfg(unix)]
    fn delivery_fixture() -> (
        crate::auth::test_support::TestHome,
        super::StoppedSession,
        std::path::PathBuf,
        std::path::PathBuf,
    ) {
        use std::os::unix::fs::PermissionsExt;
        let fixture = crate::auth::test_support::TestHome::new();
        let home = crate::auth::get_codex_home().unwrap();
        std::fs::create_dir_all(&home).unwrap();
        let id = uuid::Uuid::new_v4().to_string();
        let path = home.join("rollout.jsonl");
        std::fs::write(
            &path,
            format!(
                "{}\n{}\n",
                json!({"type":"session_meta","payload":{"id":id}}),
                quota_failure()
            ),
        )
        .unwrap();
        let binary = home.join("fake-codex");
        std::fs::write(&binary, "#!/bin/sh\n[ \"$1\" = queue ] || exit 1\nprintf 'queued\\n' >> \"$CODEX_HOME/queue-calls\"\nprintf '%s' \"$5\" > \"$CODEX_HOME/queued-prompt\"\n").unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
        (
            fixture,
            super::StoppedSession {
                id,
                path,
                running: None,
            },
            home,
            binary,
        )
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn queue_acceptance_is_not_success_and_retry_does_not_duplicate() {
        let (_fixture, session, home, binary) = delivery_fixture();
        let result = super::resume_session(&session, &home, &binary, |_| async { Ok(()) }, 0).await;
        assert!(result.unwrap_err().contains("turn was not confirmed"));
        let path = session.path.clone();
        let prompt_path = home.join("queued-prompt");
        super::resume_session(
            &session,
            &home,
            &binary,
            move |_| async move {
                use std::io::Write;
                writeln!(
                    std::fs::OpenOptions::new().append(true).open(path).unwrap(),
                    "{}\n{}",
                    event(json!({"type":"task_started"})),
                    event(json!({"type":"user_message", "message":std::fs::read_to_string(prompt_path).unwrap()}))
                )
                .unwrap();
                Ok(())
            },
            0,
        )
        .await
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(home.join("queue-calls")).unwrap(),
            "queued\n"
        );
        assert!(!home
            .join("switcher-recovery")
            .join(format!("{}.offset", session.id))
            .exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn waits_for_desktop_start_and_surfaces_immediate_failure() {
        let (_fixture, session, home, binary) = delivery_fixture();
        let path = session.path.clone();
        let prompt_path = home.join("queued-prompt");
        let result = super::resume_session(
            &session,
            &home,
            &binary,
            move |_| async move {
                tokio::spawn(async move {
                    use std::io::Write;
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                    let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
                    writeln!(
                        file,
                        "{}\n{}\n{}",
                        event(json!({"type":"task_started"})),
                        event(json!({"type":"user_message", "message":std::fs::read_to_string(prompt_path).unwrap()})),
                        quota_failure()
                    )
                    .unwrap();
                });
                Ok(())
            },
            2,
        )
        .await;
        assert!(result.unwrap_err().contains("failed or was stopped"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn failed_opener_retains_receipt_and_old_started_event_is_ignored() {
        let (_fixture, session, home, binary) = delivery_fixture();
        std::fs::write(
            &session.path,
            format!(
                "{}\n{}\n",
                event(json!({"type":"task_started"})),
                quota_failure()
            ),
        )
        .unwrap();
        let result = super::resume_session(
            &session,
            &home,
            &binary,
            |_| async { Err("No URL handler".into()) },
            0,
        )
        .await;
        assert_eq!(result.unwrap_err(), "No URL handler");
        let result = super::resume_session(&session, &home, &binary, |_| async { Ok(()) }, 0).await;
        assert!(result.unwrap_err().contains("turn was not confirmed"));
        assert_eq!(
            std::fs::read_to_string(home.join("queue-calls")).unwrap(),
            "queued\n"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cli_failure_does_not_open_chat_or_leave_receipt() {
        let (_fixture, session, home, binary) = delivery_fixture();
        std::fs::remove_file(&binary).unwrap();
        let result = super::resume_session(
            &session,
            &home,
            &binary,
            |_| async { panic!("must not open") },
            0,
        )
        .await;
        assert!(result.unwrap_err().contains("Could not run Codex CLI"));
        assert!(!home
            .join("switcher-recovery")
            .join(format!("{}.offset", session.id))
            .exists());
    }

    #[cfg(unix)]
    #[test]
    fn unrelated_turns_and_quoted_markers_do_not_confirm_recovery() {
        let (_fixture, session, _home, _binary) = delivery_fixture();
        let receipt = super::RecoveryReceipt {
            offset: 0,
            prompt: "unique recovery message".into(),
            queued: true,
            queue_error: None,
        };
        for records in [
            vec![event(json!({"type":"task_started","turn_id":"other"})), event(json!({"type":"user_message","message":"Please list the workspace files instead."}))],
            vec![event(json!({"type":"task_started","turn_id":"other"})), json!({"type":"response_item","payload":{"role":"assistant","content":[{"text":receipt.prompt}]}}).to_string()],
            vec![event(json!({"type":"task_started","turn_id":"other"})), json!({"type":"response_item","payload":{"role":"user","content":[{"text":receipt.prompt}],"internal_chat_message_metadata_passthrough":{"turn_id":"old"}}}).to_string()],
        ] {
            std::fs::write(&session.path, records.join("\n")).unwrap();
            assert!(super::read_resume_result(&session.path, &receipt).unwrap().is_none());
        }
        std::fs::write(&session.path, format!("{}\n{}", event(json!({"type":"task_started","turn_id":"ours"})), json!({"type":"response_item","payload":{"role":"user","content":[{"type":"input_text","text":receipt.prompt}],"internal_chat_message_metadata_passthrough":{"turn_id":"ours"}}}))).unwrap();
        assert!(super::read_resume_result(&session.path, &receipt)
            .unwrap()
            .unwrap()
            .is_ok());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn timeout_before_insertion_is_unknown_and_retry_does_not_duplicate() {
        let (_fixture, session, home, binary) = delivery_fixture();
        std::fs::write(
            &binary,
            "#!/bin/sh\nprintf 'attempt\\n' >> \"$CODEX_HOME/attempts\"\nexec sleep 30\n",
        )
        .unwrap();
        let error = super::resume_session(&session, &home, &binary, |_| async { Ok(()) }, 0)
            .await
            .unwrap_err();
        assert!(error.contains("delivery is unknown"));
        assert!(!error.contains("is queued"));
        assert!(error.contains("inspect its queue"));
        assert!(error.contains("timed out after 10 seconds"));
        let error = super::resume_session(&session, &home, &binary, |_| async { Ok(()) }, 0)
            .await
            .unwrap_err();
        assert!(error.contains("delivery is unknown"));
        assert!(error.contains("timed out after 10 seconds"));
        assert_eq!(
            std::fs::read_to_string(home.join("attempts")).unwrap(),
            "attempt\n"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn nonzero_exit_can_still_have_queued_and_consumed_the_message() {
        let (_fixture, session, home, binary) = delivery_fixture();
        let script = std::fs::read_to_string(&binary).unwrap();
        std::fs::write(&binary, format!("{script}exit 1\n")).unwrap();
        let path = session.path.clone();
        let prompt_path = home.join("queued-prompt");
        super::resume_session(&session, &home, &binary, move |_| async move {
            use std::io::Write;
            let mut file=std::fs::OpenOptions::new().append(true).open(path).unwrap();
            writeln!(file, "{}\n{}", event(json!({"type":"task_started"})), event(json!({"type":"user_message","message":std::fs::read_to_string(prompt_path).unwrap()}))).unwrap();
            Ok(())
        }, 0).await.unwrap();
    }

    #[tokio::test]
    async fn snapshot_filters_old_invalid_and_completed_logs_and_cancel_is_one_shot() {
        use std::io::Write;
        let _fixture = crate::auth::test_support::TestHome::new();
        let root = crate::auth::get_codex_home()
            .unwrap()
            .join("sessions/2026/10/18");
        std::fs::create_dir_all(&root).unwrap();
        let now = std::time::SystemTime::now();
        for n in 0..35 {
            let path = root.join(format!("rollout-{n}.jsonl"));
            let id = uuid::Uuid::new_v4().to_string();
            std::fs::write(
                &path,
                format!(
                    "{}\n{}\n",
                    json!({"type":"session_meta","payload":{"id":id}}),
                    quota_failure()
                ),
            )
            .unwrap();
            std::fs::OpenOptions::new()
                .write(true)
                .open(path)
                .unwrap()
                .set_times(
                    std::fs::FileTimes::new().set_modified(now - std::time::Duration::from_secs(n)),
                )
                .unwrap();
        }
        for (name, id, tail, age) in [
            (
                "old",
                uuid::Uuid::new_v4().to_string(),
                quota_failure(),
                25 * 3600,
            ),
            ("invalid", "../not-a-session".into(), quota_failure(), 0),
            (
                "completed",
                uuid::Uuid::new_v4().to_string(),
                event(json!({"type":"task_complete"})),
                0,
            ),
        ] {
            let path = root.join(format!("{name}.jsonl"));
            std::fs::write(
                &path,
                format!(
                    "{}\n{}\n",
                    json!({"type":"session_meta","payload":{"id":id}}),
                    tail
                ),
            )
            .unwrap();
            std::fs::OpenOptions::new()
                .write(true)
                .open(path)
                .unwrap()
                .set_times(
                    std::fs::FileTimes::new()
                        .set_modified(now - std::time::Duration::from_secs(age)),
                )
                .unwrap();
        }
        let found = super::find_quota_stopped_sessions();
        assert_eq!(found.len(), 32);
        assert_eq!(found[0].path.file_name().unwrap(), "rollout-0.jsonl");
        assert_eq!(found[31].path.file_name().unwrap(), "rollout-31.jsonl");
        assert_eq!(super::prepare_sessions(&Default::default()).unwrap(), 32);
        super::cancel_codex_session_recovery().await.unwrap();
        let report = super::resume_pending_sessions(|_| {}).await.unwrap();
        assert!(report.resumed.is_empty() && report.failed.is_empty() && report.skipped.is_empty());
        assert_eq!(super::prepare_sessions(&Default::default()).unwrap(), 32);
        for session in found {
            writeln!(
                std::fs::OpenOptions::new()
                    .append(true)
                    .open(session.path)
                    .unwrap(),
                "{}",
                event(json!({"type":"task_started"}))
            )
            .unwrap();
        }
        let report = super::resume_pending_sessions(|_| {}).await.unwrap();
        assert_eq!(report.skipped.len(), 32);
        assert!(report.resumed.is_empty() && report.failed.is_empty());
        assert!(super::resume_pending_sessions(|_| {})
            .await
            .unwrap()
            .skipped
            .is_empty());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn recovers_quota_and_owned_running_chats_together() {
        use std::io::Write;
        let (_fixture, _, home, binary) = delivery_fixture();
        let root = home.join("sessions");
        std::fs::create_dir_all(&root).unwrap();
        let mut open = std::collections::HashSet::new();
        let mut expected = Vec::new();
        for n in 0..8 {
            let id = uuid::Uuid::new_v4().to_string();
            let path = root.join(format!("{id}.jsonl"));
            let tail = match n {
                0 => quota_failure(),
                4 => event(json!({"type":"task_complete"})),
                5 => format!(
                    "{}\n{}",
                    event(json!({"type":"task_started"})),
                    json!({"type":"response_item","payload":{"type":"function_call","name":"request_user_input","call_id":"question"}})
                ),
                _ => event(json!({"type":"task_started"})),
            };
            std::fs::write(&path, format!("{}\n{tail}\n", json!({"type":"session_meta","payload":{"id":id,"agent_path":if n == 7 {"/root/child"} else {"/root"}}}))).unwrap();
            if n != 6 {
                open.insert(path);
            }
            if n < 4 {
                expected.push(id);
            }
        }
        let sessions = super::find_recoverable_sessions(&open);
        assert_eq!(
            sessions.len(),
            4,
            "quota plus three running chats, excluding idle, waiting, stale and child chats"
        );
        let report = super::recover_sessions(
            sessions,
            std::collections::HashMap::new(),
            &home,
            &binary,
            |id| {
                let path = root.join(format!("{id}.jsonl"));
                let prompt = std::fs::read_to_string(home.join("queued-prompt")).unwrap();
                async move {
                    let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
                    writeln!(
                        file,
                        "{}\n{}",
                        event(json!({"type":"task_started"})),
                        event(json!({"type":"user_message","message":prompt}))
                    )
                    .unwrap();
                    Ok(())
                }
            },
            |_| {},
            std::time::Duration::from_secs(5),
        )
        .await;
        assert!(report.failed.is_empty(), "{:?}", report.failed);
        assert!(report.skipped.is_empty());
        expected.sort();
        let mut resumed = report.resumed;
        resumed.sort();
        assert_eq!(resumed, expected);
        assert_eq!(
            std::fs::read_to_string(home.join("queue-calls"))
                .unwrap()
                .lines()
                .count(),
            4
        );
        // A second snapshot cannot enqueue continuations for old unfinished logs.
        assert!(super::find_recoverable_sessions(&Default::default()).is_empty());
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    #[ignore = "Read-only inspection of the running desktop; no queue or restart"]
    async fn live_running_snapshot() {
        let open = super::super::running_recovery::open_rollouts()
            .await
            .unwrap();
        let root = dirs::home_dir().unwrap().join(".codex/sessions");
        let sessions = super::scan_session_dir(&root, |path| {
            open.contains(path)
                .then(|| super::super::running_recovery::capture(path))
                .flatten()
        });
        let running = sessions
            .iter()
            .filter(|session| session.running.is_some())
            .count();
        println!(
            "Open rollout files: {}; recoverable running chats: {running}",
            open.len()
        );
        assert!(running > 0, "Run while a desktop chat is working");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn batch_deadline_reports_every_session_and_retains_pending_receipt() {
        use std::cell::RefCell;
        use std::io::Write;
        let (_fixture, first, home, binary) = delivery_fixture();
        let second = super::StoppedSession {
            id: uuid::Uuid::new_v4().to_string(),
            path: home.join("second.jsonl"),
            running: None,
        };
        let third = super::StoppedSession {
            id: uuid::Uuid::new_v4().to_string(),
            path: home.join("third.jsonl"),
            running: None,
        };
        std::fs::copy(&first.path, &second.path).unwrap();
        std::fs::copy(&first.path, &third.path).unwrap();
        let progress = RefCell::new(Vec::new());
        let report = super::recover_sessions(
            vec![first.clone(), second.clone(), third.clone()],
            std::collections::HashMap::new(),
            &home,
            &binary,
            |id| {
                if id == first.id {
                    let prompt = std::fs::read_to_string(home.join("queued-prompt")).unwrap();
                    let mut file = std::fs::OpenOptions::new()
                        .append(true)
                        .open(&first.path)
                        .unwrap();
                    writeln!(
                        file,
                        "{}\n{}",
                        event(json!({"type":"task_started"})),
                        event(json!({"type":"user_message","message":prompt}))
                    )
                    .unwrap();
                }
                async { Ok(()) }
            },
            |update| progress.borrow_mut().push(update),
            std::time::Duration::from_secs(3),
        )
        .await;
        assert!(report.timed_out);
        assert_eq!(report.resumed, vec![first.id]);
        assert_eq!(report.failed.len(), 2);
        assert_eq!(report.failed[0].session_id, second.id);
        assert!(report.failed[0].reason.contains("may still be queued"));
        assert_eq!(report.failed[1].session_id, third.id);
        assert!(report.failed[1].reason.starts_with("Not attempted"));
        assert_eq!(progress.borrow().last().unwrap().completed, 3);
        assert!(progress.borrow().iter().any(|p| p.completed == 1
            && p.total == 3
            && p.current_session_id == Some(second.id.clone())));
        assert!(home
            .join("switcher-recovery")
            .join(format!("{}.offset", second.id))
            .exists());
        assert!(!home
            .join("switcher-recovery")
            .join(format!("{}.offset", third.id))
            .exists());
        assert_eq!(
            std::fs::read_to_string(home.join("queue-calls")).unwrap(),
            "queued\nqueued\n"
        );
        // The interrupted attempt can finish on retry without queueing again.
        super::resume_session(
            &second,
            &home,
            &binary,
            |_| async {
                let prompt = std::fs::read_to_string(home.join("queued-prompt")).unwrap();
                let mut file = std::fs::OpenOptions::new()
                    .append(true)
                    .open(&second.path)
                    .unwrap();
                writeln!(
                    file,
                    "{}\n{}",
                    event(json!({"type":"task_started"})),
                    event(json!({"type":"user_message","message":prompt}))
                )
                .unwrap();
                Ok(())
            },
            0,
        )
        .await
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(home.join("queue-calls")).unwrap(),
            "queued\nqueued\n"
        );
    }

    #[tokio::test]
    async fn open_conversation_rejects_invalid_ids() {
        assert_eq!(
            super::open_codex_recovery_conversation("../not-a-chat?command=run".into())
                .await
                .unwrap_err(),
            "Invalid conversation ID"
        );
    }

    // Explicit opt-in: sends one continuation to the named local test session
    // using the real CLI and OS URL handler. Never run against an arbitrary chat.
    #[tokio::test]
    #[ignore = "requires a running Codex desktop and an explicitly selected test session"]
    async fn live_desktop_recovery() {
        let path = std::path::PathBuf::from(
            std::env::var("CODEX_RECOVERY_E2E_ROLLOUT").expect("test rollout path"),
        );
        let home =
            std::path::PathBuf::from(std::env::var("CODEX_RECOVERY_E2E_HOME").expect("Codex home"));
        let id = super::session_id(&path).expect("valid session UUID");
        assert!(
            super::has_usage_limit_failure(&path),
            "test session must be quota stopped"
        );
        super::resume_session(
            &super::StoppedSession {
                id,
                path,
                running: None,
            },
            &home,
            &super::codex_binary(),
            super::open_desktop_thread,
            60,
        )
        .await
        .unwrap();
    }
}
