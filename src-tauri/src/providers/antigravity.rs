//! Quota and warm-up of the account signed in to Antigravity.
//!
//! Everything goes through Google's own `agy`, unmodified and in headless mode,
//! which is the use by other programs that Google's terms permit. This app must
//! never read, keep or send an Antigravity sign-in, nor call a Google server
//! itself. `agy` runs for a click, while the tab is open, and for auto warm-up
//! once the user has switched it on.

pub mod app;
pub mod auto;

use std::fs;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::LazyLock;
use std::time::Duration;

use anyhow::{bail, ensure, Context, Result};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::Value;
use tokio::process::{Child, Command};
use tokio::sync::Mutex;

use super::storage::claim_accounts;
use crate::types::{UsageInfo, UsageWindow};

const MESSAGE: &str = "Reply with the single word: ok";
/// Paid credits stay untouched, whatever the user has set for their own sessions.
const NO_CREDITS: &str = r#"{"useG1Credits": false}"#;
/// These would make `agy` use another sign-in or bill a cloud project.
const OTHER_SIGN_INS: &[&str] = &[
    "AGY_ADC_AUTH",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "GOOGLE_APPLICATION_CREDENTIALS",
    "GOOGLE_CLOUD_LOCATION",
    "GOOGLE_CLOUD_PROJECT",
    "GOOGLE_CLOUD_QUOTA_PROJECT",
    "GOOGLE_GEMINI_BASE_URL",
];
const FULL: f64 = 1.0 - 1e-7;
const FIVE_HOURS: i64 = 5 * 60 * 60;
/// A window opened by a message this short ago may not show up in the quota yet.
const RESEND_AFTER_SECS: i64 = 5 * 60;

/// Pause between two readings that tell a reset that moves from one that stands.
const PAIR_GAP_SECS: i64 = 10;

/// Movement since an older reading proves nothing: a window may have been opened
/// in between.
const PAIR_MAX_SECS: i64 = 2 * 60;

const SWITCHED_OFF: &str = "it was switched off";

/// A window that opens gets the last reading if it is not older than this.
const FRESH_SECS: i64 = 5 * 60;
/// Nothing reads the quota in the background, so the menu bar soon lets go of it.
const SIGNED_OUT: &str = "Sign in to Antigravity first";
const SHOWN_SECS: i64 = 10 * 60;

/// The last reading, also while `agy` runs.
static LAST: std::sync::Mutex<Option<AntigravityQuota>> = std::sync::Mutex::new(None);

/// One click at a time, with what the last ones left behind.
static STATE: LazyLock<Mutex<State>> = LazyLock::new(Default::default);
/// Cleared when the timer is switched off.
static IS_TIMER_ON: AtomicBool = AtomicBool::new(false);

#[derive(Default)]
struct State {
    /// Account, group and time of each message sent.
    sent: Vec<(String, Group, i64)>,
    last: Option<AntigravityQuota>,
    /// When reading the quota last failed.
    failed_at: Option<i64>,
}

/// The sign-in a run of `agy` used, from its own log.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SignIn {
    email: String,
    /// A personal Google plan, with no cloud project to bill.
    is_personal: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Group {
    Gemini,
    Partner,
}

impl Group {
    fn label(self) -> &'static str {
        match self {
            Group::Gemini => "Gemini",
            Group::Partner => "Claude & GPT",
        }
    }

    fn result(self, outcome: GroupOutcome, detail: Option<String>) -> GroupWarmup {
        GroupWarmup {
            id: self,
            group: self.label(),
            outcome,
            detail,
        }
    }
}

/// The quota as `agy usage` tells it.
#[derive(Debug, Clone, Serialize)]
pub struct AntigravityQuota {
    /// Whose quota it is, if `agy` said so.
    email: Option<String>,
    /// Unix seconds, taken before the quota was read.
    read_at: i64,
    windows: Vec<UsageWindow>,
    /// How long that took. Google looked at the quota some time in between.
    #[serde(skip)]
    took: i64,
    #[serde(skip)]
    sign_in: Option<SignIn>,
    #[serde(skip)]
    buckets: Vec<Bucket>,
}

#[derive(Debug, Clone)]
struct Bucket {
    group: Group,
    is_weekly: bool,
    remaining: f64,
    resets_at: Option<i64>,
    /// Names the models that count, in lower case.
    description: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Window {
    Open,
    Closed,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GroupOutcome {
    Started,
    AlreadyOpen,
    /// The message was sent, but the quota does not show an open window.
    Unconfirmed,
    /// Nothing was sent.
    Skipped,
    Failed,
}

#[derive(Debug, Clone, Serialize)]
pub struct GroupWarmup {
    #[serde(skip)]
    id: Group,
    group: &'static str,
    outcome: GroupOutcome,
    detail: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AntigravityWarmup {
    quota: AntigravityQuota,
    groups: Vec<GroupWarmup>,
    /// Nobody is signed in any more, so the quota is an old one.
    #[serde(skip)]
    is_signed_out: bool,
}

/// Whether `agy` is installed. Looks at the disk only and does not run it.
pub fn is_installed() -> bool {
    find_agy().is_some()
}

/// Read the quota. One that is not `is_asked` for by a click takes a recent reading
/// if there is one, also that of a run it has waited for.
pub async fn read_quota(is_asked: bool) -> Result<AntigravityQuota> {
    read_with(Agy::installed, is_asked).await
}

async fn read_with(agy: impl FnOnce() -> Result<Agy>, is_asked: bool) -> Result<AntigravityQuota> {
    let recent = || {
        let last = LAST.lock().unwrap_or_else(|error| error.into_inner());
        let age = |last: &AntigravityQuota| Utc::now().timestamp() - last.read_at;
        last.clone()
            .filter(|last| !is_asked && age(last) < FRESH_SECS)
    };
    if let Some(last) = recent() {
        return Ok(last);
    }
    let mut state = STATE.lock().await;
    if let Some(last) = recent() {
        return Ok(last);
    }
    let now = Utc::now().timestamp();
    // Opening the tray again and again must not ask Google each time.
    if !is_asked && state.failed_at.is_some_and(|at| now - at < FRESH_SECS) {
        bail!("Could not read the usage a moment ago. Select ↻ to try again");
    }
    let result = agy()?.read(&mut state).await;
    match &result {
        Ok(quota) => state.remember(quota),
        Err(error) if is_signed_out(error) => state.forget(),
        Err(_) => {}
    }
    result
}

/// Send one short message to Gemini if its 5-hour window is closed, and to
/// Antigravity's Claude and GPT models only `with_partner`: there a message costs
/// about 1 % of the weekly quota. `email`, the account on the screen, has to be
/// still the one signed in.
pub async fn warmup(email: &str, with_partner: bool) -> Result<AntigravityWarmup> {
    let is_wanted = |group| group == Group::Gemini || with_partner;
    warmup_wanted(Agy::installed, email, &is_wanted).await
}

/// The same at a set time, for `email`, whom the timer was switched on for. It may
/// have to wait first, so what the user wants is asked again before each step.
pub async fn warmup_on_time(email: &str) -> Result<AntigravityWarmup> {
    timed(Agy::installed, email).await
}

/// Keeps a timed warm-up that has not sent yet from doing so.
pub fn stop_timed() {
    IS_TIMER_ON.store(false, Ordering::SeqCst);
}

async fn timed(agy: impl FnOnce() -> Result<Agy>, email: &str) -> Result<AntigravityWarmup> {
    IS_TIMER_ON.store(true, Ordering::SeqCst);
    let is_wanted = |group| {
        IS_TIMER_ON.load(Ordering::SeqCst)
            && (group == Group::Gemini || auto::is_partner_wanted(email))
    };
    warmup_wanted(agy, email, &is_wanted).await
}

async fn warmup_wanted(
    agy: impl FnOnce() -> Result<Agy>,
    email: &str,
    is_wanted: &(dyn Fn(Group) -> bool + Sync),
) -> Result<AntigravityWarmup> {
    claim_accounts()?;
    let mut state = STATE.lock().await;
    let mut groups = vec![Group::Gemini, Group::Partner];
    groups.retain(|group| is_wanted(*group));
    ensure!(!groups.is_empty(), SWITCHED_OFF);
    let result = agy()?.warmup(&mut state, email, &groups, is_wanted).await;
    state.take(&result);
    result
}

fn find_agy() -> Option<PathBuf> {
    let name = if cfg!(windows) { "agy.exe" } else { "agy" };
    let mut folders: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();
    // An app started from the Dock does not get the terminal's PATH.
    if let Some(home) = dirs::home_dir() {
        folders.push(home.join(".local").join("bin"));
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|_| cfg!(windows)) {
        folders.push(PathBuf::from(local).join("agy").join("bin"));
    }
    if cfg!(unix) {
        folders.extend(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from));
    }
    let is_usable = |file: &PathBuf| file.is_absolute() && file.is_file();
    folders
        .into_iter()
        .map(|folder| folder.join(name))
        .find(is_usable)
}

#[derive(Clone)]
struct Agy {
    file: PathBuf,
    /// How long a new window gets to show up in the quota.
    settle: Duration,
    /// Pause before a second reading.
    pair_gap: i64,
    time_limit: Duration,
}

/// What one run of `agy` left behind.
struct Run {
    is_ok: bool,
    stdout: String,
    stderr: String,
    sign_in: Option<SignIn>,
}

/// An empty folder to run in, so that the agent finds no files of the user.
struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Result<Self> {
        let folder =
            std::env::temp_dir().join(format!("codex-switcher-agy-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&folder)?;
        let workspace = Self(folder);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&workspace.0, fs::Permissions::from_mode(0o700))?;
        }
        fs::create_dir(workspace.0.join("empty"))?;
        Ok(workspace)
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Agy {
    fn installed() -> Result<Self> {
        Ok(Self {
            file: find_agy().context("Google's Antigravity CLI (agy) is not installed")?,
            settle: Duration::from_secs(20),
            pair_gap: PAIR_GAP_SECS,
            time_limit: Duration::from_secs(90),
        })
    }

    async fn run(&self, args: &[&str]) -> Result<Run> {
        let workspace = Workspace::new()?;
        let file = |name: &str| workspace.0.join(name);
        let mut command = Command::new(&self.file);
        command
            .arg("--log-file")
            .arg(file("log"))
            .args(args)
            .current_dir(file("empty"))
            .stdin(Stdio::null())
            // Files, because a helper that stays behind would keep a pipe open.
            .stdout(fs::File::create(file("stdout"))?)
            .stderr(fs::File::create(file("stderr"))?)
            .kill_on_drop(true);
        for name in OTHER_SIGN_INS {
            command.env_remove(name);
        }
        #[cfg(unix)]
        command.process_group(0);
        #[cfg(windows)]
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW

        let mut child = command.spawn().context("agy could not be started")?;
        let Ok(status) = tokio::time::timeout(self.time_limit, child.wait()).await else {
            stop(&mut child).await;
            bail!("agy did not finish in time and was stopped");
        };
        let is_ok = status?.success();
        let text = |name: &str| {
            let bytes = fs::read(file(name)).unwrap_or_default();
            String::from_utf8_lossy(&bytes).into_owned()
        };
        Ok(Run {
            is_ok,
            stdout: text("stdout"),
            stderr: text("stderr"),
            sign_in: sign_in_from_log(&text("log")),
        })
    }

    /// Reads the quota and notes a failure, so that nothing asks again unasked soon.
    async fn read(&self, state: &mut State) -> Result<AntigravityQuota> {
        let quota = self.quota().await;
        state.failed_at = quota.is_err().then(|| Utc::now().timestamp());
        quota
    }

    async fn quota(&self) -> Result<AntigravityQuota> {
        let read_at = Utc::now().timestamp();
        let run = self.run(&["usage", "--json"]).await?;
        if !is_answer(&run) {
            bail!(explain(&run));
        }
        let buckets = parse_buckets(&run.stdout)?;
        Ok(AntigravityQuota {
            email: run.sign_in.as_ref().map(|sign_in| sign_in.email.clone()),
            sign_in: run.sign_in,
            read_at,
            took: Utc::now().timestamp() - read_at,
            windows: buckets.iter().map(Bucket::shown).collect(),
            buckets,
        })
    }

    async fn warmup(
        &self,
        state: &mut State,
        shown: &str,
        wanted: &[Group],
        // Asked again before each step, as settings can change meanwhile.
        is_wanted: &(dyn Fn(Group) -> bool + Sync),
    ) -> Result<AntigravityWarmup> {
        let is_any_wanted = || wanted.iter().any(|group| is_wanted(*group));
        // A click right after "Read quota" would come too soon to compare the two.
        if let Some(last) = &state.last {
            let ready_at = last.read_at + last.took + self.pair_gap;
            let wait = (ready_at - Utc::now().timestamp()).clamp(0, self.pair_gap);
            tokio::time::sleep(Duration::from_secs(wait as u64)).await;
            ensure!(is_any_wanted(), SWITCHED_OFF);
        }
        let mut before = self.read(state).await?;
        let sign_in = before
            .sign_in
            .clone()
            .context("agy did not say which account is signed in, so nothing was sent")?;
        if sign_in.email != shown {
            // The user has not seen this account yet, so its click is still to come.
            return Ok(AntigravityWarmup {
                quota: before,
                groups: Vec::new(),
                is_signed_out: false,
            });
        }
        ensure!(
            sign_in.is_personal,
            "Only a personal Google plan is warmed up, so nothing was sent"
        );
        let email = &sign_in.email;
        state
            .sent
            .retain(|(_, _, at)| before.read_at - at < RESEND_AFTER_SECS);

        let mut earlier = state.last.clone();
        let needs_second_look = wanted.iter().any(|group| {
            let is_full = |bucket: &Bucket| bucket.remaining >= FULL;
            before.window(*group, earlier.as_ref()) == Window::Unknown
                && before.bucket(*group, false).is_some_and(is_full)
        });
        if needs_second_look && is_any_wanted() {
            // The last reading was too long ago to tell, or there was none.
            tokio::time::sleep(Duration::from_secs(self.pair_gap as u64)).await;
            ensure!(is_any_wanted(), SWITCHED_OFF);
            earlier = Some(std::mem::replace(&mut before, self.read(state).await?));
            ensure!(
                before.sign_in.as_ref() == Some(&sign_in),
                "The account in Antigravity changed meanwhile, so nothing was sent"
            );
        }

        let mut groups = Vec::new();
        let mut closed = Vec::new();
        for &group in wanted {
            let mut sent = state.sent.iter();
            let was_sent = sent.any(|(to, of, _)| to == email && *of == group);
            let reason = match before.window(group, earlier.as_ref()) {
                Window::Open => {
                    groups.push(group.result(GroupOutcome::AlreadyOpen, None));
                    continue;
                }
                _ if was_sent => "a message was sent a moment ago",
                Window::Unknown => "the quota does not show clearly that its window is closed",
                Window::Closed if !before.has_weekly_quota(group) => "no weekly quota is left",
                Window::Closed => {
                    closed.push(group);
                    continue;
                }
            };
            groups.push(group.result(GroupOutcome::Skipped, Some(reason.to_string())));
        }
        let stopped =
            |group: Group| group.result(GroupOutcome::Skipped, Some(SWITCHED_OFF.to_string()));
        if !closed.iter().any(|group| is_wanted(*group)) {
            groups.extend(closed.into_iter().map(stopped));
            return Ok(AntigravityWarmup {
                quota: before,
                groups,
                is_signed_out: false,
            });
        }

        let models = self.run(&["models"]).await?;
        ensure!(models.is_ok, explain(&models));
        ensure!(
            models.sign_in.as_ref() == Some(&sign_in),
            "The account in Antigravity changed meanwhile, so nothing was sent"
        );

        let mut accepted = Vec::new();
        // Set once it is not certain any more which account is signed in.
        let mut is_unsure = false;
        let mut is_signed_out = false;
        for group in closed {
            if !is_wanted(group) {
                groups.push(stopped(group));
                continue;
            }
            let mut fail = |detail: String| {
                groups.push(group.result(GroupOutcome::Failed, Some(detail)));
            };
            if is_unsure {
                fail("not sent after the problem before".to_string());
                continue;
            }
            let description = before
                .bucket(group, false)
                .map(|it| it.description.as_str());
            let model = cheapest_model(group, description.unwrap_or_default(), &models.stdout);
            let Some(model) = model else {
                fail("agy lists no model for it".to_string());
                continue;
            };
            // Noted first: a run that breaks off may have sent the message.
            let now = Utc::now().timestamp();
            state.sent.push((email.clone(), group, now));
            match self.send(&model).await {
                // The log can still name the account.
                Ok(run) if !is_answer(&run) && explain(&run) == SIGNED_OUT => {
                    is_unsure = true;
                    is_signed_out = true;
                    fail(SIGNED_OUT.to_string());
                }
                Ok(run) if run.sign_in.as_ref() != Some(&sign_in) => {
                    is_unsure = true;
                    fail(
                        "the account may have changed, so the message may have gone to another one"
                            .to_string(),
                    );
                }
                Ok(run) if is_answer(&run) => accepted.push((group, now)),
                Ok(run) => fail(explain(&run)),
                Err(error) => {
                    is_unsure = true;
                    fail(format!("{error:#}"));
                }
            }
        }

        let mut after = None;
        if !accepted.is_empty() && !is_unsure {
            tokio::time::sleep(self.settle).await;
            let quota = match accepted.iter().any(|(group, _)| is_wanted(*group)) {
                true => self.quota().await.map(Some),
                false => Ok(None),
            };
            is_signed_out = quota.as_ref().is_err_and(self::is_signed_out);
            let quota = quota.ok().flatten();
            after = quota.filter(|after| after.sign_in.as_ref() == Some(&sign_in));
        }
        for (group, sent_at) in accepted {
            let is_ours = after.as_ref().is_some_and(|after| {
                let resets_at = after.bucket(group, false).and_then(|it| it.resets_at);
                // An older window was open all along, only the quota was late.
                after.window(group, Some(&before)) == Window::Open
                    && resets_at.is_some_and(|at| at - FIVE_HOURS >= sent_at - 30)
            });
            let outcome = if is_ours {
                GroupOutcome::Started
            } else {
                GroupOutcome::Unconfirmed
            };
            groups.push(group.result(outcome, None));
        }
        Ok(AntigravityWarmup {
            quota: after.unwrap_or(before),
            groups,
            is_signed_out,
        })
    }

    async fn send(&self, model: &str) -> Result<Run> {
        // Plan mode cannot change files.
        self.run(&[
            "-p",
            MESSAGE,
            "--model",
            model,
            "--mode",
            "plan",
            "--settings",
            NO_CREDITS,
            "--print-timeout",
            "60s",
            "--output-format",
            "json",
        ])
        .await
    }
}

/// Stop `agy` together with the helpers it started.
async fn stop(child: &mut Child) {
    #[cfg(unix)]
    if let Some(pid) = child.id() {
        // Not the `kill` program: some on Linux end their caller's group instead.
        unsafe { libc::killpg(pid as libc::pid_t, libc::SIGKILL) };
    }
    #[cfg(windows)]
    if let Some(pid) = child.id() {
        let mut command = Command::new("taskkill");
        command
            .args(["/F", "/T", "/PID", &pid.to_string()])
            .creation_flags(0x0800_0000);
        let _ = command.output().await;
    }
    let _ = child.kill().await;
}

/// Reads `applyAuthResult: email=…, authMethod=consumer, quotaProject=`.
fn sign_in_from_log(log: &str) -> Option<SignIn> {
    let (_, rest) = log.rsplit_once("applyAuthResult: ")?;
    let field = |name: &str| {
        let mut fields = rest.lines().next()?.split(',');
        fields.find_map(|field| field.trim().strip_prefix(name))
    };
    let email = field("email=").filter(|email| email.contains('@'))?;
    let project = field("quotaProject=").map(|project| project.trim_matches('"'));
    Some(SignIn {
        email: email.to_lowercase(),
        is_personal: field("authMethod=") == Some("consumer") && project == Some(""),
    })
}

fn explain(run: &Run) -> String {
    let answer = serde_json::from_str::<Value>(run.stdout.trim()).ok();
    let error = answer.as_ref().and_then(|answer| answer["error"].as_str());
    let text = format!("{} {}", error.unwrap_or_default(), run.stderr.trim());
    let lower = text.to_lowercase();
    if lower.contains("sign in") || lower.contains("authentication required") {
        return SIGNED_OUT.to_string();
    }
    if lower.contains("unexpected argument") || lower.contains("unknown command") {
        return "This version of agy is too old. Run: agy update".to_string();
    }
    // Its own words may hold a token or a private link, and this gets shown and saved.
    "agy failed. Run agy in a terminal to see why".to_string()
}

fn is_answer(run: &Run) -> bool {
    let answer = serde_json::from_str::<Value>(run.stdout.trim()).ok();
    run.is_ok && answer.is_some_and(|answer| answer["status"] == "SUCCESS")
}

fn parse_buckets(stdout: &str) -> Result<Vec<Bucket>> {
    let answer: Value =
        serde_json::from_str(stdout.trim()).context("The quota from agy could not be read")?;
    ensure!(
        answer["status"] == "SUCCESS",
        "agy could not read the quota"
    );
    let groups = answer["command"]["data"]["groups"].as_array();
    let mut found = Vec::new();
    for group in groups.context("agy returned no quota")? {
        let name = group["name"].as_str().unwrap_or_default().to_lowercase();
        let description = group["description"].as_str().unwrap_or_default();
        for bucket in group["buckets"].as_array().into_iter().flatten() {
            let id = bucket["id"].as_str().unwrap_or_default();
            let group = if id.starts_with("gemini-") || name.starts_with("gemini") {
                Group::Gemini
            } else if id.starts_with("3p-") || name.starts_with("claude") {
                Group::Partner
            } else {
                continue;
            };
            let is_weekly = match bucket["window"].as_str() {
                Some("5h") => false,
                Some("weekly") => true,
                _ => continue,
            };
            // A value that cannot be read leaves the window unknown.
            let Some(remaining) = bucket["remaining_fraction"].as_f64() else {
                continue;
            };
            let resets_at = match &bucket["reset_time"] {
                Value::Null => None,
                Value::String(text) if text.is_empty() => None,
                value => match value
                    .as_str()
                    .and_then(|text| DateTime::parse_from_rfc3339(text).ok())
                {
                    // A window that has not started may show the year 1970.
                    Some(time) => Some(time.timestamp()).filter(|at| *at > 0),
                    None => continue,
                },
            };
            let remaining = remaining.clamp(0.0, 1.0);
            found.push(Bucket {
                group,
                is_weekly,
                remaining,
                resets_at,
                description: description.to_lowercase(),
            });
        }
    }
    ensure!(
        !found.is_empty(),
        "agy returned no quota that is known here"
    );
    Ok(found)
}

impl Bucket {
    fn shown(&self) -> UsageWindow {
        let (window, minutes) = if self.is_weekly {
            ("Weekly", 7 * 24 * 60)
        } else {
            ("5h", 5 * 60)
        };
        UsageWindow {
            id: format!("{}-{window}", self.group.label()),
            label: format!("{} ({window})", self.group.label()),
            used_percent: (1.0 - self.remaining) * 100.0,
            window_minutes: Some(minutes),
            resets_at: self.resets_at,
        }
    }
}

/// The last reading of Gemini's quota for the menu bar, unless it is old.
pub fn last_usage() -> Option<UsageInfo> {
    let last = LAST.lock().unwrap_or_else(|error| error.into_inner());
    let last = last.as_ref()?;
    let now = Utc::now().timestamp();
    (now - last.read_at < SHOWN_SECS).then(|| last.usage().only_current(now, true))
}

fn is_signed_out(error: &anyhow::Error) -> bool {
    error.to_string() == SIGNED_OUT
}

impl State {
    fn remember(&mut self, quota: &AntigravityQuota) {
        self.last = Some(quota.clone());
        *LAST.lock().unwrap_or_else(|error| error.into_inner()) = Some(quota.clone());
    }

    /// The last reading belongs to nobody any more.
    fn forget(&mut self) {
        self.last = None;
        *LAST.lock().unwrap_or_else(|error| error.into_inner()) = None;
    }

    fn take(&mut self, result: &Result<AntigravityWarmup>) {
        match result {
            Ok(done) if !done.is_signed_out => self.remember(&done.quota),
            Err(error) if !is_signed_out(error) => {}
            _ => self.forget(),
        }
    }
}

impl AntigravityQuota {
    fn usage(&self) -> UsageInfo {
        let session = self.bucket(Group::Gemini, false).map(Bucket::shown);
        let week = self.bucket(Group::Gemini, true).map(Bucket::shown);
        UsageInfo {
            account_id: "antigravity".to_string(),
            plan_type: None,
            primary_used_percent: session.as_ref().map(|it| it.used_percent),
            primary_window_minutes: session.as_ref().and_then(|it| it.window_minutes),
            primary_resets_at: session.and_then(|it| it.resets_at),
            secondary_used_percent: week.as_ref().map(|it| it.used_percent),
            secondary_window_minutes: week.as_ref().and_then(|it| it.window_minutes),
            secondary_resets_at: week.and_then(|it| it.resets_at),
            windows: None,
            has_credits: None,
            unlimited_credits: None,
            credits_balance: None,
            reset_credits: None,
            error: None,
        }
    }

    fn bucket(&self, group: Group, is_weekly: bool) -> Option<&Bucket> {
        let mut buckets = self.buckets.iter();
        buckets.find(|bucket| bucket.group == group && bucket.is_weekly == is_weekly)
    }

    fn has_weekly_quota(&self, group: Group) -> bool {
        self.bucket(group, true)
            .is_some_and(|bucket| bucket.remaining > 0.0)
    }

    /// Whether the group's 5-hour window runs. A closed one can show a reset five
    /// hours from now that moves along with the clock. A window that was just
    /// opened looks the same, so that takes an `earlier` reading to tell.
    fn window(&self, group: Group, earlier: Option<&AntigravityQuota>) -> Window {
        let Some(bucket) = self.bucket(group, false) else {
            return Window::Unknown;
        };
        let is_full = bucket.remaining >= FULL;
        let Some(resets_at) = bucket.resets_at.filter(|at| *at > self.read_at) else {
            return if is_full {
                Window::Closed
            } else {
                Window::Unknown
            };
        };
        if !is_full || resets_at < self.read_at + FIVE_HOURS - 60 {
            return Window::Open;
        }
        let Some(earlier) = earlier.filter(|earlier| earlier.sign_in == self.sign_in) else {
            return Window::Unknown;
        };
        let elapsed = self.read_at - earlier.read_at;
        let Some(before) = earlier
            .bucket(group, false)
            .filter(|before| before.remaining >= FULL)
            .filter(|_| elapsed >= earlier.took + PAIR_GAP_SECS)
        else {
            return Window::Unknown;
        };
        // One that was opened since the earlier reading can have moved as far as the
        // clock by chance. It began before this reading, a closed one never does.
        let start = resets_at - FIVE_HOURS;
        let may_be_new =
            elapsed > PAIR_MAX_SECS || (earlier.read_at..self.read_at - 2).contains(&start);
        match before.resets_at {
            // Closed windows of this group show no reset, and now there is one.
            None => Window::Open,
            Some(at) => match resets_at - at {
                -1..=1 => Window::Open,
                // Moved with the clock, as far as the length of both readings tells.
                moved if (-earlier.took - 1..=self.took + 1).contains(&(moved - elapsed)) => {
                    if may_be_new {
                        Window::Unknown
                    } else {
                        Window::Closed
                    }
                }
                moved if (0..elapsed).contains(&moved) => Window::Open,
                _ => Window::Unknown,
            },
        }
    }
}

/// The model from `agy models` that should use the least quota. Only those that
/// the group's own description names count: others would not open its window.
fn cheapest_model(group: Group, description: &str, list: &str) -> Option<String> {
    const FAMILIES: &[&str] = &["gemini", "claude", "gpt"];
    const NOT_TEXT: &[&str] = &["image", "banana", "audio", "tts", "live", "embedding"];
    fn words(text: &str) -> Vec<&str> {
        let words = text.split(|c: char| !c.is_ascii_alphanumeric());
        words.filter(|word| !word.is_empty()).collect()
    }
    let (_, names) = description.split_once(':')?;
    // "Claude Sonnet 5.5" is claude-sonnet-5-5-low, "Gemini Neon" is gemini-4-neon-low.
    let mut named: Vec<Vec<&str>> = names.split(',').map(words).collect();
    for name in &mut named {
        name.retain(|word| !FAMILIES.contains(word));
    }
    named.retain(|name| !name.is_empty());

    list.lines()
        .filter_map(|line| line.split_whitespace().next())
        .filter(|slug| match group {
            Group::Gemini => slug.starts_with("gemini-"),
            Group::Partner => slug.starts_with("claude-") || slug.starts_with("gpt-"),
        })
        .map(|slug| (slug, words(slug)))
        .filter(|(_, parts)| {
            let is_named = |name: &Vec<&str>| parts.windows(name.len()).any(|it| it == name);
            named.iter().any(is_named) && !parts.iter().any(|part| NOT_TEXT.contains(part))
        })
        .min_by_key(|(_, parts)| {
            let has = |words: &[&str]| parts.iter().any(|part| words.contains(part));
            let is_large = has(&["opus", "pro", "high", "xhigh", "max"]);
            let is_small = has(&["hydrogen", "sonnet", "haiku", "flash", "mini"]);
            (is_large, !is_small, !has(&["low"]))
        })
        .map(|(slug, _)| slug.to_string())
}

/// A pretended `agy`: these tests contact nobody.
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// Answers with the files in its own folder: `usage-1`, `usage-2` and so on
    /// (the last one stays), `account-usage` and `account-send` name the account.
    /// With `sign-out` nobody is signed in any more once a message was sent.
    const SCRIPT: &str = r#"#!/bin/sh
dir=$(dirname "$0")
log=$2
shift 2
echo "$1 $*" >> "$dir/calls"
account() { cat "$dir/account-$1" 2>/dev/null || echo a@example.com; }
say() { echo "server_oauth.go:12] applyAuthResult: email=$(account "$1"), authMethod=$(cat "$dir/method" 2>/dev/null || echo consumer), quotaProject=$(cat "$dir/project" 2>/dev/null)" > "$log"; }
case "$1" in
usage)
  n=$(grep -c '^usage' "$dir/calls")
  while [ ! -f "$dir/usage-$n" ]; do n=$((n - 1)); done
  [ -f "$dir/sign-out" ] && grep -q '^-p' "$dir/calls" && { echo '{"status":"ERROR","error":"Please sign in"}'; exit "$(cat "$dir/sign-out")"; }
  say "usage-$n"; cat "$dir/usage-$n" ;;
models)
  say models
  [ -f "$dir/slow-models" ] && sleep 1
  printf 'gemini-4-neon-low   A\ngemini-3-flash-low   B\ngemini-4-hydrogen-low   C\nclaude-opus-5-5-low   D\nclaude-sonnet-5-5-low   E\n' ;;
-p)
  say send
  [ -f "$dir/refuse-sign-in" ] && { echo '{"status":"ERROR","error":"authentication required"}'; exit "$(cat "$dir/refuse-sign-in")"; }
  [ -f "$dir/slow-send" ] && sleep 1
  [ -f "$dir/hang" ] && { sleep 60 & echo $! > "$dir/helper"; wait; }
  [ -f "$dir/refuse" ] && case "$*" in *"$(cat "$dir/refuse")"*) true ;; *) false ;; esac && { echo '{"status":"ERROR","error":"quota"}'; exit 1; }
  echo '{"status":"SUCCESS","response":"ok"}' ;;
esac
"#;

    pub(super) struct Fake {
        workspace: Workspace,
        pub(super) agy: Agy,
        state: State,
    }

    impl Fake {
        /// The quota that `agy` would tell with this answer.
        pub(super) fn parsed(answer: &Value) -> AntigravityQuota {
            let mut quota = reading(0, None);
            quota.buckets = parse_buckets(&answer.to_string()).unwrap();
            quota
        }

        pub(super) fn new(quotas: &[Value]) -> Self {
            let workspace = Workspace::new().unwrap();
            let file = workspace.0.join("agy");
            fs::write(&file, SCRIPT).unwrap();
            fs::set_permissions(&file, fs::Permissions::from_mode(0o700)).unwrap();
            let agy = Agy {
                file,
                settle: Duration::ZERO,
                pair_gap: 0,
                time_limit: Duration::from_secs(20),
            };
            let fake = Self {
                workspace,
                agy,
                state: State::default(),
            };
            for (n, quota) in quotas.iter().enumerate() {
                fake.set(&format!("usage-{}", n + 1), &quota.to_string());
            }
            fake
        }

        pub(super) fn set(&self, name: &str, text: &str) {
            fs::write(self.workspace.0.join(name), text).unwrap();
        }

        pub(super) fn calls(&self, kind: &str) -> usize {
            let calls = fs::read_to_string(self.workspace.0.join("calls")).unwrap_or_default();
            calls.lines().filter(|call| call.starts_with(kind)).count()
        }

        async fn try_warmup(&mut self) -> Result<AntigravityWarmup> {
            self.agy
                .warmup(
                    &mut self.state,
                    "a@example.com",
                    &[Group::Gemini, Group::Partner],
                    &|_| true,
                )
                .await
        }

        async fn warmup(&mut self) -> Vec<GroupOutcome> {
            let done = self.try_warmup().await.unwrap();
            done.groups.iter().map(|group| group.outcome).collect()
        }
    }

    pub(super) fn at(seconds: i64) -> Value {
        (Utc::now() + chrono::Duration::seconds(seconds))
            .to_rfc3339()
            .into()
    }

    /// Both groups with this 5-hour window and weekly quota.
    pub(super) fn quota(left: Value, reset: Value, weekly: f64) -> Value {
        let buckets = |id: &str| {
            serde_json::json!([
                { "id": format!("{id}-5h"), "window": "5h", "remaining_fraction": left, "reset_time": reset },
                { "id": format!("{id}-weekly"), "window": "weekly", "remaining_fraction": weekly },
            ])
        };
        serde_json::json!({ "status": "SUCCESS", "command": { "name": "usage", "data": { "groups": [
            { "name": "Gemini Models", "description": "Models within this group: Gemini Neon, Gemini Hydrogen", "buckets": buckets("gemini") },
            { "name": "Claude and GPT models", "description": "Models within this group: Claude Opus 5.5, Claude Sonnet 5.5", "buckets": buckets("3p") },
        ]}}})
    }

    pub(super) fn closed() -> Value {
        quota(1.into(), "1970-01-01T00:00:00Z".into(), 0.8)
    }

    #[tokio::test]
    async fn closed_windows_get_one_message_each() {
        let mut fake = Fake::new(&[closed(), quota(0.99.into(), at(18_000), 0.8)]);
        assert_eq!(fake.warmup().await, [GroupOutcome::Started; 2]);
        assert_eq!(fake.warmup().await, [GroupOutcome::AlreadyOpen; 2]);
        assert_eq!(
            (fake.calls("-p"), fake.calls("usage"), fake.calls("models")),
            (2, 3, 1)
        );

        let calls = fs::read_to_string(fake.workspace.0.join("calls")).unwrap();
        assert!(calls.contains("--model gemini-4-hydrogen-low --mode plan"));
        assert!(calls.contains("--model claude-sonnet-5-5-low --mode plan"));
        assert_eq!(
            calls
                .matches(r#"--settings {"useG1Credits": false}"#)
                .count(),
            2
        );
    }

    /// A reading of a full window with this reset, both `ago` seconds back.
    fn reading(ago: i64, resets_in: Option<i64>) -> AntigravityQuota {
        let now = 1_800_000_000 - ago;
        let mut buckets = parse_buckets(&closed().to_string()).unwrap();
        for bucket in buckets.iter_mut().filter(|bucket| !bucket.is_weekly) {
            bucket.resets_at = resets_in.map(|seconds| now + seconds);
        }
        let sign_in = sign_in_from_log(
            "x applyAuthResult: email=a@example.com, authMethod=consumer, quotaProject=",
        );
        AntigravityQuota {
            email: None,
            read_at: now,
            took: 9,
            windows: Vec::new(),
            sign_in,
            buckets,
        }
    }

    #[test]
    fn just_opened_window_is_not_taken_for_a_closed_one() {
        let state = |now: Option<i64>, earlier: Option<(i64, Option<i64>)>| {
            let earlier = earlier.map(|(ago, resets_in)| reading(ago, resets_in));
            reading(0, now).window(Group::Gemini, earlier.as_ref())
        };
        assert_eq!(state(None, None), Window::Closed);
        assert_eq!(state(Some(17_000), None), Window::Open);
        // Opened 30 seconds ago, or closed with a moving reset: one look cannot tell.
        assert_eq!(state(Some(17_970), None), Window::Unknown);
        assert_eq!(
            state(Some(17_970), Some((5, Some(17_975)))),
            Window::Unknown
        );
        // The reset stands, moves along, appeared, or belongs to a later start.
        assert_eq!(state(Some(17_970), Some((20, Some(17_990)))), Window::Open);
        assert_eq!(state(Some(17_970), Some((19, Some(17_989)))), Window::Open);
        // Too soon after a reading that took nine seconds.
        assert_eq!(
            state(Some(17_970), Some((10, Some(17_980)))),
            Window::Unknown
        );
        assert_eq!(
            state(Some(18_000), Some((18, Some(18_000)))),
            Window::Unknown
        );
        assert_eq!(
            state(Some(18_000), Some((20, Some(18_000)))),
            Window::Closed
        );
        assert_eq!(state(Some(17_970), Some((60, None))), Window::Open);
        assert_eq!(state(Some(17_970), Some((600, Some(18_000)))), Window::Open);

        // As measured: a closed window's reset is five hours from some moment
        // during the nine seconds that the reading took.
        assert_eq!(
            state(Some(18_003), Some((60, Some(18_008)))),
            Window::Closed
        );
        assert_eq!(
            state(Some(18_008), Some((60, Some(18_001)))),
            Window::Closed
        );
        // One that our message opened 25 seconds before the last reading.
        assert_eq!(state(Some(17_975), Some((60, Some(18_008)))), Window::Open);

        // Opened 38 seconds ago, after a stale reset that was 38 seconds old as well.
        assert_eq!(
            state(Some(17_962), Some((910, Some(17_962)))),
            Window::Unknown
        );
        // Even one that seems to begin with this reading, if the last one is old.
        assert_eq!(
            state(Some(17_999), Some((300, Some(18_003)))),
            Window::Unknown
        );
        // A stale reset that starts to move waits for one more look.
        assert_eq!(
            state(Some(18_004), Some((20, Some(17_962)))),
            Window::Unknown
        );
        // The next look tells: it stands, or it moves on.
        assert_eq!(state(Some(17_946), Some((20, Some(17_966)))), Window::Open);
        assert_eq!(
            state(Some(18_004), Some((20, Some(18_003)))),
            Window::Closed
        );

        let mut other = reading(20, Some(18_000));
        other.sign_in.as_mut().unwrap().email = "b@example.com".into();
        let window = reading(0, Some(18_000)).window(Group::Gemini, Some(&other));
        assert_eq!(window, Window::Unknown);
    }

    #[test]
    fn only_text_models_of_the_group_are_chosen() {
        let gemini = "models within this group: gemini neon, gemini hydrogen, orchestrator (neon)";
        let partner = "models within this group: claude opus 5.5, claude sonnet 5.5";
        let choose = |group, description, list| cheapest_model(group, description, list);
        let list = "claude-sonnet-4-5-low  A\nclaude-opus-5-5-low  B\nclaude-sonnet-5-5-medium  C";
        let chosen = choose(Group::Partner, partner, list);
        assert_eq!(chosen.as_deref(), Some("claude-sonnet-5-5-medium"));
        let list = "gemini-3-flash-low\ngemini-4-hydrogen-image-low\ngemini-4-neon-low";
        let chosen = choose(Group::Gemini, gemini, list);
        assert_eq!(chosen.as_deref(), Some("gemini-4-neon-low"));
        assert_eq!(choose(Group::Gemini, "", list), None);
    }

    #[tokio::test]
    async fn click_right_after_a_reading_waits_and_sends_nothing_to_an_open_window() {
        let mut fake = Fake::new(&[quota(1.into(), at(17_970), 0.8)]);
        fake.agy.pair_gap = PAIR_GAP_SECS;
        let mut seen = fake.agy.quota().await.unwrap();
        // Read a moment ago; two more seconds make it comparable.
        seen.read_at -= PAIR_GAP_SECS - 2;
        fake.state.last = Some(seen);
        assert_eq!(fake.warmup().await, [GroupOutcome::AlreadyOpen; 2]);
        assert_eq!(fake.calls("-p"), 0);
    }

    #[tokio::test]
    async fn window_opened_between_two_looks_gets_no_message() {
        // It stands from now on, though it moved as far as the clock since then.
        let mut fake = Fake::new(&[quota(1.into(), at(17_962), 0.8)]);
        fake.agy.pair_gap = PAIR_GAP_SECS;
        let mut stale = Fake::parsed(&quota(1.into(), at(17_962 - 910), 0.8));
        stale.read_at = Utc::now().timestamp() - 910;
        fake.state.last = Some(stale);
        assert_eq!(fake.warmup().await, [GroupOutcome::AlreadyOpen; 2]);
        assert_eq!((fake.calls("-p"), fake.calls("usage")), (0, 2));
    }

    #[tokio::test]
    async fn sign_out_during_a_message_stops_the_next_one() {
        for exit_code in ["1", "0"] {
            let mut fake = Fake::new(&[quota(1.into(), Value::Null, 0.8)]);
            fake.set("refuse-sign-in", exit_code);
            let done = fake.try_warmup().await.unwrap();
            assert!(done.is_signed_out);
            assert_eq!(fake.calls("-p"), 1);
            let outcomes: Vec<_> = done.groups.iter().map(|group| group.outcome).collect();
            assert_eq!(outcomes, [GroupOutcome::Failed; 2]);
            assert_eq!(done.groups[0].detail.as_deref(), Some(SIGNED_OUT));
        }
    }

    #[test]
    fn words_of_agy_are_not_passed_on() {
        let run = |stdout: &str, stderr: &str| Run {
            is_ok: false,
            stdout: stdout.to_string(),
            stderr: stderr.to_string(),
            sign_in: None,
        };
        let secret = "Authorization: Bearer made-up https://example.com/?code=made-up";
        let in_json = serde_json::json!({ "error": secret }).to_string();
        for run in [run("", secret), run(&in_json, ""), run("", "")] {
            assert_eq!(
                explain(&run),
                "agy failed. Run agy in a terminal to see why"
            );
        }
        assert!(explain(&run("", "Please sign in")).starts_with("Sign in"));
    }

    #[tokio::test]
    async fn just_opened_window_gets_no_message_after_a_restart() {
        let opened = quota(1.into(), at(17_970), 0.8);
        let mut fake = Fake::new(&[opened]);
        fake.agy.pair_gap = PAIR_GAP_SECS;
        // The app knows no earlier reading, so it takes two.
        assert_eq!(fake.warmup().await, [GroupOutcome::AlreadyOpen; 2]);
        assert_eq!((fake.calls("-p"), fake.calls("usage")), (0, 2));
    }

    #[tokio::test]
    async fn claude_and_gpt_get_a_message_only_when_asked_for() {
        let mut fake = Fake::new(&[closed(), quota(0.99.into(), at(18_000), 0.8)]);
        let done = fake
            .agy
            .warmup(&mut fake.state, "a@example.com", &[Group::Gemini], &|_| {
                true
            });
        let done = done.await.unwrap();
        assert_eq!(done.groups.len(), 1);
        assert_eq!(done.groups[0].group, Group::Gemini.label());
        assert_eq!(done.groups[0].outcome, GroupOutcome::Started);
        assert_eq!(fake.calls("-p"), 1);
        let calls = fs::read_to_string(fake.workspace.0.join("calls")).unwrap();
        assert!(!calls.contains("claude"));
    }

    #[tokio::test]
    async fn unconfirmed_window_gets_no_second_message_right_away() {
        let mut fake = Fake::new(&[closed()]);
        assert_eq!(fake.warmup().await, [GroupOutcome::Unconfirmed; 2]);
        assert_eq!(fake.warmup().await, [GroupOutcome::Skipped; 2]);
        assert_eq!(fake.calls("-p"), 2);
    }

    #[tokio::test]
    async fn nothing_is_sent_when_the_quota_leaves_a_doubt() {
        for doubtful in [
            quota(1.into(), "soon".into(), 0.8),
            quota(1.into(), 5.into(), 0.8),
            quota("all".into(), Value::Null, 0.8),
            quota(0.5.into(), Value::Null, 0.8),
            quota(1.into(), Value::Null, 0.0),
        ] {
            let mut fake = Fake::new(&[doubtful]);
            assert_eq!(fake.warmup().await, [GroupOutcome::Skipped; 2]);
            assert_eq!((fake.calls("-p"), fake.calls("models")), (0, 0));
        }
        let mut fake = Fake::new(&[closed()]);
        fake.set("account-usage-1", "nobody");
        assert!(fake.try_warmup().await.is_err());
        assert_eq!(fake.calls("-p"), 0);
    }

    #[tokio::test]
    async fn changed_account_stops_the_warmup() {
        let mut fake = Fake::new(&[closed()]);
        fake.set("account-models", "b@example.com");
        assert!(fake.try_warmup().await.is_err());
        assert_eq!(fake.calls("-p"), 0);

        // The one on the screen is not the one signed in.
        let mut fake = Fake::new(&[closed()]);
        for run in ["usage-1", "models", "send"] {
            fake.set(&format!("account-{run}"), "b@example.com");
        }
        let done = fake.try_warmup().await.unwrap();
        assert!(done.groups.is_empty() && done.quota.email.as_deref() == Some("b@example.com"));
        assert_eq!((fake.calls("-p"), fake.calls("models")), (0, 0));

        // The same account in a way that may be billed.
        for (file, text) in [("method", "gcp"), ("project", "my-project")] {
            let mut fake = Fake::new(&[closed()]);
            fake.set(file, text);
            assert!(fake.try_warmup().await.is_err());
            assert_eq!((fake.calls("-p"), fake.calls("models")), (0, 0));
        }

        // After the last check: only the first message can go to the other one.
        let mut fake = Fake::new(&[closed()]);
        fake.set("account-send", "b@example.com");
        assert_eq!(fake.warmup().await, [GroupOutcome::Failed; 2]);
        assert_eq!((fake.calls("-p"), fake.calls("usage")), (1, 1));

        // The other account's open window confirms nothing.
        let mut fake = Fake::new(&[closed(), quota(0.9.into(), at(9_000), 0.8)]);
        fake.set("account-usage-2", "b@example.com");
        assert_eq!(fake.warmup().await, [GroupOutcome::Unconfirmed; 2]);
    }

    #[tokio::test]
    async fn refused_or_stuck_message_is_reported_and_helpers_are_stopped() {
        // Refused stays refused, even if the window is open afterwards.
        let mut fake = Fake::new(&[closed(), quota(0.9.into(), at(18_000), 0.8)]);
        fake.set("refuse", "gemini-");
        let expected = [GroupOutcome::Failed, GroupOutcome::Started];
        assert_eq!(fake.warmup().await, expected);
        assert_eq!((fake.calls("-p"), fake.calls("usage")), (2, 2));

        // A window from before the message was not started by it.
        let mut fake = Fake::new(&[closed(), quota(0.9.into(), at(17_800), 0.8)]);
        assert_eq!(fake.warmup().await, [GroupOutcome::Unconfirmed; 2]);

        let mut fake = Fake::new(&[closed()]);
        fake.set("hang", "");
        fake.agy.time_limit = Duration::from_secs(2);
        assert_eq!(fake.warmup().await, [GroupOutcome::Failed; 2]);
        assert_eq!((fake.calls("-p"), fake.calls("usage")), (1, 1));
        let helper = fs::read_to_string(fake.workspace.0.join("helper")).unwrap();
        let helper: libc::pid_t = helper.trim().parse().unwrap();
        // It counts as alive until the system has cleared it away.
        for _ in 0..100 {
            if unsafe { libc::kill(helper, 0) } != 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the helper is still running");
    }
}
