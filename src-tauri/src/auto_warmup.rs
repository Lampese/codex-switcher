//! Host-owned warm-ups. The desktop app and codex-web share policy and
//! completion history even when every webview or browser tab is closed.
mod redemption;
mod scheduler;
pub(crate) use scheduler::manual_warmup;
pub use scheduler::{observe_usage, run_scheduler};

use std::collections::HashMap;
use std::fs;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::auth::{get_config_dir, lock_store, write_atomic};
use crate::types::UsageInfo;

const DEFAULT_SESSION_WINDOW_MINUTES: i64 = 5 * 60;
const DEFAULT_WEEKLY_WINDOW_MINUTES: i64 = 7 * 24 * 60;
const FULL_WINDOW_SLACK_MINUTES: i64 = 5;
pub(crate) const LIMIT_FULL_THRESHOLD: f64 = 99.5;
const MIN_SUCCESS_INTERVAL_MS: i64 = 60 * 60 * 1000;
const RETRY_BASE_DELAY: Duration = Duration::from_secs(60);
const RETRY_MAX_DELAY: Duration = Duration::from_secs(30 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WindowKind {
    Session,
    Weekly,
}

impl WindowKind {
    fn as_str(self) -> &'static str {
        match self {
            WindowKind::Session => "session",
            WindowKind::Weekly => "weekly",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WarmupWindow {
    pub kind: WindowKind,
    pub window_minutes: i64,
    pub resets_at: i64,
}

impl WarmupWindow {
    pub fn key(&self) -> String {
        format!(
            "{}:{}:{}",
            self.kind.as_str(),
            self.window_minutes,
            self.resets_at
        )
    }
}

/// Kept compatible with existing desktop auto-warmup.json files.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct LedgerEntry {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_successful_warmup_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_auto_window_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_auto_window_kind: Option<WindowKind>,
}

impl LedgerEntry {
    /// Manual and timed requests also count toward the success interval.
    pub fn after_warmup(at_ms: i64, window: Option<&WarmupWindow>) -> Self {
        Self {
            last_successful_warmup_at: Some(at_ms),
            last_auto_window_key: window.map(WarmupWindow::key),
            last_auto_window_kind: window.map(|window| window.kind),
        }
    }
}

/// Per-account retry delay after a failed usage check or warm-up, doubling
/// from one minute up to half an hour. A success clears it.
#[derive(Debug, Default)]
pub struct RetryBackoff {
    accounts: HashMap<String, (u32, Instant)>,
}

impl RetryBackoff {
    pub fn delay_for(failures: u32) -> Duration {
        let doublings = failures.saturating_sub(1).min(16);
        RETRY_BASE_DELAY
            .saturating_mul(1 << doublings)
            .min(RETRY_MAX_DELAY)
    }

    pub fn is_waiting(&self, account_id: &str, now: Instant) -> bool {
        self.accounts
            .get(account_id)
            .is_some_and(|(_, retry_at)| now < *retry_at)
    }

    pub fn record_failure(&mut self, account_id: &str, now: Instant) -> Duration {
        let failures = self
            .accounts
            .get(account_id)
            .map_or(1, |(failures, _)| failures.saturating_add(1));
        let delay = Self::delay_for(failures);
        self.accounts
            .insert(account_id.to_string(), (failures, now + delay));
        delay
    }

    pub fn record_success(&mut self, account_id: &str) {
        self.accounts.remove(account_id);
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AutoWarmupState {
    pub enabled_all: bool,
    pub account_ids: Vec<String>,
    pub ledger: HashMap<String, LedgerEntry>,
    pub timed_enabled: bool,
    pub times: Vec<String>,
    // Account -> HH:MM -> date in the host time zone.
    pub timed_successes: HashMap<String, HashMap<String, String>>,
    // Local account ID -> identity at explicit opt-in. Never inherited from enabled_all.
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    redeem_accounts: HashMap<String, String>,
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    redemption_attempts: HashMap<String, redemption::Attempt>,
}

impl AutoWarmupState {
    pub fn is_enabled_for(&self, account_id: &str) -> bool {
        self.enabled_all || self.account_ids.iter().any(|id| id == account_id)
    }
}

// ============================================================================
// Eligibility for an automatic request
// ============================================================================

fn window_kind(usage: &UsageInfo) -> Option<WindowKind> {
    if usage.error.is_some() {
        return None;
    }
    let has_primary = usage.primary_used_percent.is_some()
        || usage.primary_window_minutes.is_some()
        || usage.primary_resets_at.is_some();
    if has_primary {
        return Some(WindowKind::Session);
    }
    let has_secondary = usage.secondary_used_percent.is_some()
        || usage.secondary_window_minutes.is_some()
        || usage.secondary_resets_at.is_some();
    has_secondary.then_some(WindowKind::Weekly)
}

fn warmup_window(usage: &UsageInfo) -> Option<WarmupWindow> {
    match window_kind(usage)? {
        WindowKind::Session => Some(WarmupWindow {
            kind: WindowKind::Session,
            window_minutes: usage
                .primary_window_minutes
                .unwrap_or(DEFAULT_SESSION_WINDOW_MINUTES),
            resets_at: usage.primary_resets_at?,
        }),
        WindowKind::Weekly => Some(WarmupWindow {
            kind: WindowKind::Weekly,
            window_minutes: usage
                .secondary_window_minutes
                .unwrap_or(DEFAULT_WEEKLY_WINDOW_MINUTES),
            resets_at: usage.secondary_resets_at?,
        }),
    }
}

fn is_window_fresh(window: &WarmupWindow, now_ms: i64) -> bool {
    if window.window_minutes <= 0 || window.resets_at <= 0 {
        return false;
    }
    let remaining_ms = window.resets_at * 1000 - now_ms;
    let threshold_minutes = (window.window_minutes - FULL_WINDOW_SLACK_MINUTES).max(0);
    remaining_ms >= threshold_minutes * 60 * 1000
}

/// Return the window that should be warmed now, if any.
pub fn due_window(
    usage: &UsageInfo,
    history: Option<&LedgerEntry>,
    now_ms: i64,
) -> Option<WarmupWindow> {
    let window = warmup_window(usage)?;
    if window.kind == WindowKind::Session
        && usage
            .secondary_used_percent
            .is_some_and(|used| used >= LIMIT_FULL_THRESHOLD)
    {
        return None;
    }
    if !is_window_fresh(&window, now_ms) {
        return None;
    }

    let Some(history) = history else {
        return Some(window);
    };
    if history.last_auto_window_key.as_deref() == Some(window.key().as_str()) {
        return None;
    }
    if let Some(last_success) = history.last_successful_warmup_at.filter(|at| *at > 0) {
        let same_kind = history
            .last_auto_window_kind
            .is_none_or(|kind| kind == window.kind);
        if now_ms - last_success < MIN_SUCCESS_INTERVAL_MS && same_kind {
            return None;
        }
    }
    Some(window)
}

// ============================================================================
// Persistent state (~/.codex-switcher/auto-warmup.json)
// ============================================================================

const STATE_FILE: &str = "auto-warmup.json";

fn read_state(file: &str) -> Result<AutoWarmupState> {
    let path = get_config_dir()?.join(file);
    if !path.exists() {
        return Ok(AutoWarmupState::default());
    }
    let content = fs::read(&path).with_context(|| format!("Failed to read {}", path.display()))?;
    match serde_json::from_slice(&content) {
        Ok(state) => Ok(state),
        Err(error) => {
            // Preserve the evidence and fail closed. No web client can re-enable
            // a schedule just by opening the page.
            let backup = path.with_extension("json.corrupt");
            eprintln!(
                "[AutoWarmup] {} is unreadable ({error}); moved to {} and reset",
                path.display(),
                backup.display()
            );
            if let Err(error) = fs::rename(&path, &backup) {
                eprintln!("[AutoWarmup] Failed to move the unreadable state aside: {error}");
            }
            Ok(AutoWarmupState::default())
        }
    }
}

fn write_state(file: &str, state: &AutoWarmupState) -> Result<()> {
    write_atomic(
        &get_config_dir()?.join(file),
        &serde_json::to_vec_pretty(state)?,
    )
}

fn update_state<T>(change: impl FnOnce(&mut AutoWarmupState) -> T) -> Result<T> {
    update_state_file(STATE_FILE, change)
}

pub(crate) fn update_state_file<T>(
    file: &str,
    change: impl FnOnce(&mut AutoWarmupState) -> T,
) -> Result<T> {
    try_update_state_file(file, |state| Ok(change(state)))
}

fn try_update_state_file<T>(
    file: &str,
    change: impl FnOnce(&mut AutoWarmupState) -> Result<T>,
) -> Result<T> {
    let _guard = lock_store("warmup-state.lock")?;
    let mut state = read_state(file)?;
    let result = change(&mut state)?;
    write_state(file, &state)?;
    Ok(result)
}

pub fn load_state() -> Result<AutoWarmupState> {
    load_state_file(STATE_FILE)
}

pub(crate) fn load_state_file(file: &str) -> Result<AutoWarmupState> {
    let _guard = lock_store("warmup-state.lock")?;
    read_state(file)
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WarmupPolicy {
    enabled_all: bool,
    account_ids: Vec<String>,
    timed_enabled: bool,
    times: Vec<String>,
    last_success: HashMap<String, i64>,
    redeem_account_ids: Vec<String>,
    last_redemptions: HashMap<String, redemption::Report>,
    host_time: String,
    time_zone: String,
}

impl TryFrom<&AutoWarmupState> for WarmupPolicy {
    type Error = anyhow::Error;

    fn try_from(state: &AutoWarmupState) -> Result<Self> {
        let now = chrono::Local::now();
        let (redeem_account_ids, last_redemptions) =
            redemption::policy_view(state, now.timestamp_millis())?;
        Ok(Self {
            host_time: now.format("%H:%M").to_string(),
            time_zone: now.format("UTC%:z").to_string(),
            enabled_all: state.enabled_all,
            account_ids: state.account_ids.clone(),
            timed_enabled: state.timed_enabled,
            times: state.times.clone(),
            redeem_account_ids,
            last_redemptions,
            last_success: state
                .ledger
                .iter()
                .filter_map(|(id, entry)| Some((id.clone(), entry.last_successful_warmup_at?)))
                .collect(),
        })
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AccountToggle {
    account_id: String,
    enabled: bool,
}

// Patches change only the fields the user edited. A second tab cannot replay
// a stale snapshot, replace another account's selection or write completions.
#[derive(Default, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PolicyPatch {
    enabled_all: Option<bool>,
    account: Option<AccountToggle>,
    redeem: Option<AccountToggle>,
    timed_enabled: Option<bool>,
    times: Option<Vec<String>>,
    // A second window can edit the list between polling and the user's click.
    expected_times: Option<Vec<String>>,
}

fn normalized_times(times: Vec<String>) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for raw in times {
        let (hours, minutes) = raw.trim().split_once(':').context("Expected HH:MM")?;
        anyhow::ensure!(
            [hours, minutes]
                .iter()
                .all(|part| (1..=2).contains(&part.len())
                    && part.bytes().all(|b| b.is_ascii_digit())),
            "Expected HH:MM"
        );
        let time = chrono::NaiveTime::from_hms_opt(hours.parse()?, minutes.parse()?, 0)
            .context("Time must be between 00:00 and 23:59")?;
        out.push(time.format("%H:%M").to_string());
    }
    out.sort_unstable();
    out.dedup();
    Ok(out)
}

fn set_toggle(list: &mut Vec<String>, toggle: AccountToggle) {
    list.retain(|id| *id != toggle.account_id);
    if toggle.enabled {
        list.push(toggle.account_id);
    }
}

pub fn set_policy(patch: PolicyPatch) -> Result<WarmupPolicy> {
    let times = patch.times.map(normalized_times).transpose()?;
    let grant = patch.redeem.as_ref().filter(|toggle| toggle.enabled)
        .map(|toggle| {
            let account = crate::auth::get_account(&toggle.account_id)?.context("Select a saved ChatGPT account")?;
            redemption::identity(&account).context("Sign in to confirm your ChatGPT user and workspace before enabling automatic resets")
        }).transpose()?;
    if let Some(toggle) = &patch.account {
        if toggle.enabled {
            anyhow::ensure!(
                crate::auth::get_account(&toggle.account_id)?.is_some_and(|account| matches!(
                    account.auth_data,
                    crate::types::AuthData::ChatGPT { .. }
                )),
                "Select a saved ChatGPT account"
            );
        }
    }
    try_update_state_file(STATE_FILE, |state| {
        if let Some(expected) = patch.expected_times {
            anyhow::ensure!(state.times == expected, "Scheduled times changed");
        }
        if let Some(enabled) = patch.enabled_all {
            state.enabled_all = enabled;
        }
        if let Some(account) = patch.account {
            set_toggle(&mut state.account_ids, account);
        }
        if let Some(toggle) = patch.redeem {
            if let Some(identity) = grant {
                state.redeem_accounts.insert(toggle.account_id, identity);
            } else {
                state.redeem_accounts.remove(&toggle.account_id);
            }
        }
        if let Some(enabled) = patch.timed_enabled {
            state.timed_enabled = enabled;
        }
        if let Some(times) = times {
            state.times = times;
        }
        WarmupPolicy::try_from(&*state)
    })
}

pub(crate) fn forget(account_id: &str) -> Result<()> {
    update_state(|state| {
        state.account_ids.retain(|id| id != account_id);
        state.ledger.remove(account_id);
        state.redeem_accounts.remove(account_id);
        state.timed_successes.remove(account_id);
    })
}

pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW_MS: i64 = 1_800_000_000_000;
    const NOW_S: i64 = NOW_MS / 1000;

    fn usage(primary_resets_in_minutes: Option<i64>, weekly_used: f64) -> UsageInfo {
        UsageInfo {
            account_id: "a".into(),
            plan_type: Some("plus".into()),
            primary_used_percent: primary_resets_in_minutes.map(|_| 0.0),
            primary_window_minutes: primary_resets_in_minutes.map(|_| 300),
            primary_resets_at: primary_resets_in_minutes.map(|m| NOW_S + m * 60),
            secondary_used_percent: Some(weekly_used),
            secondary_window_minutes: Some(10_080),
            secondary_resets_at: Some(NOW_S + 3 * 24 * 3600),
            windows: None,
            has_credits: None,
            unlimited_credits: None,
            credits_balance: None,
            reset_credits: None,
            error: None,
        }
    }

    #[test]
    fn fresh_session_window_is_due() {
        let window = due_window(&usage(Some(300), 40.0), None, NOW_MS).unwrap();
        assert_eq!(window.kind, WindowKind::Session);
        assert_eq!(window.key(), format!("session:300:{}", NOW_S + 300 * 60));
    }

    #[test]
    fn window_inside_slack_is_still_due() {
        assert!(due_window(&usage(Some(296), 40.0), None, NOW_MS).is_some());
    }

    #[test]
    fn running_window_is_not_due() {
        assert!(due_window(&usage(Some(294), 40.0), None, NOW_MS).is_none());
    }

    #[test]
    fn full_weekly_limit_blocks_session_warmup() {
        assert!(due_window(&usage(Some(300), 99.5), None, NOW_MS).is_none());
    }

    #[test]
    fn already_warmed_window_is_not_due() {
        let fresh = usage(Some(300), 40.0);
        let window = due_window(&fresh, None, NOW_MS).unwrap();
        let entry = LedgerEntry::after_warmup(NOW_MS - 2 * MIN_SUCCESS_INTERVAL_MS, Some(&window));
        assert!(due_window(&fresh, Some(&entry), NOW_MS).is_none());
    }

    #[test]
    fn recent_manual_warmup_blocks_auto_warmup_for_an_hour() {
        let fresh = usage(Some(300), 40.0);
        let recent = LedgerEntry::after_warmup(NOW_MS - 10 * 60 * 1000, None);
        assert!(due_window(&fresh, Some(&recent), NOW_MS).is_none());

        let old = LedgerEntry::after_warmup(NOW_MS - MIN_SUCCESS_INTERVAL_MS, None);
        assert!(due_window(&fresh, Some(&old), NOW_MS).is_some());
    }

    #[test]
    fn recent_warmup_of_other_kind_does_not_block() {
        let fresh = usage(Some(300), 40.0);
        let weekly = WarmupWindow {
            kind: WindowKind::Weekly,
            window_minutes: 10_080,
            resets_at: NOW_S + 10_080 * 60,
        };
        let entry = LedgerEntry::after_warmup(NOW_MS - 60_000, Some(&weekly));
        assert!(due_window(&fresh, Some(&entry), NOW_MS).is_some());
    }

    #[test]
    fn weekly_window_is_used_when_session_window_is_missing() {
        let mut weekly_only = usage(None, 0.0);
        weekly_only.secondary_resets_at = Some(NOW_S + 10_080 * 60);
        let window = due_window(&weekly_only, None, NOW_MS).unwrap();
        assert_eq!(window.kind, WindowKind::Weekly);
    }

    #[test]
    fn errored_usage_is_never_due() {
        let mut errored = usage(Some(300), 0.0);
        errored.error = Some("API error: 500".into());
        assert!(due_window(&errored, None, NOW_MS).is_none());
    }

    #[test]
    fn ledger_entry_matches_frontend_shape() {
        let window = due_window(&usage(Some(300), 0.0), None, NOW_MS).unwrap();
        let json = serde_json::to_value(LedgerEntry::after_warmup(NOW_MS, Some(&window))).unwrap();
        assert_eq!(json["lastSuccessfulWarmupAt"], NOW_MS);
        assert_eq!(json["lastAutoWindowKind"], "session");
        assert_eq!(json["lastAutoWindowKey"], window.key());

        let manual = serde_json::to_value(LedgerEntry::after_warmup(NOW_MS, None)).unwrap();
        assert!(manual.get("lastAutoWindowKey").is_none());
    }

    fn enable_all() {
        set_policy(PolicyPatch {
            enabled_all: Some(true),
            ..Default::default()
        })
        .unwrap();
    }

    #[test]
    fn patches_preserve_legacy_policy_and_cannot_write_history() {
        let _home = crate::auth::test_support::TestHome::new();
        write_atomic(&get_config_dir().unwrap().join(STATE_FILE), br#"{"enabledAll":true,"accountIds":["b"],"ledger":{"b":{"lastSuccessfulWarmupAt":123}}}"#).unwrap();
        let state = set_policy(PolicyPatch {
            times: Some(vec!["9:5".into(), "04:02".into(), "09:05".into()]),
            timed_enabled: Some(true),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(state.times, ["04:02", "09:05"]);
        assert_eq!(state.last_success["b"], 123);
        assert_eq!(state.account_ids, ["b"]);
        assert!(state.enabled_all && state.timed_enabled);
        assert!(serde_json::from_str::<PolicyPatch>(r#"{"ledger":{}}"#).is_err());
        for invalid in ["24:00", "0:61", "-1:10", "123", "1:2:3"] {
            assert!(set_policy(PolicyPatch {
                times: Some(vec![invalid.into()]),
                ..Default::default()
            })
            .is_err());
        }
        assert_eq!(load_state().unwrap().times, ["04:02", "09:05"]);
    }

    #[test]
    fn stale_edits_cannot_replace_or_enable_another_clients_times() {
        let _home = crate::auth::test_support::TestHome::new();
        let schedule = |patch| set_policy(serde_json::from_value(patch).unwrap());
        let prior = schedule(serde_json::json!({"times":["08:15"]})).unwrap();
        let current = schedule(serde_json::json!({
            "times":["08:15","09:00"], "expectedTimes":prior.times
        }))
        .unwrap();
        for patch in [
            serde_json::json!({"times":["08:15","20:00"],"expectedTimes":prior.times}),
            serde_json::json!({"timedEnabled":true,"expectedTimes":prior.times}),
        ] {
            assert_eq!(
                schedule(patch).unwrap_err().to_string(),
                "Scheduled times changed"
            );
            let state = load_state().unwrap();
            assert_eq!(state.times, current.times);
            assert!(!state.timed_enabled);
        }
        let retried = schedule(serde_json::json!({
            "times":["08:15","09:00","20:00"],"expectedTimes":current.times
        }))
        .unwrap();
        assert_eq!(retried.times.len(), 3);
    }

    #[test]
    fn state_write_replaces_file_without_leaving_temp_files() {
        let _home = crate::auth::test_support::TestHome::new();
        enable_all();
        scheduler::record_success("a", NOW_MS, None, None).unwrap();

        let path = get_config_dir().unwrap().join(STATE_FILE);
        let leftovers: Vec<_> = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with("auto-warmup") && name != "auto-warmup.json")
            .collect();
        assert!(leftovers.is_empty(), "unexpected files: {leftovers:?}");
        assert_eq!(
            load_state().unwrap().ledger["a"].last_successful_warmup_at,
            Some(NOW_MS)
        );
    }

    #[test]
    fn torn_state_file_is_moved_aside_and_scheduler_recovers() {
        let _home = crate::auth::test_support::TestHome::new();
        let path = get_config_dir().unwrap().join(STATE_FILE);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, br#"{"enabledAll": true, "ledger": {"a": {"lastSucc"#).unwrap();

        let state = load_state().unwrap();
        assert!(!state.enabled_all);
        assert!(state.ledger.is_empty());
        assert!(!path.exists());
        assert!(path.with_extension("json.corrupt").exists());

        enable_all();
        assert!(load_state().unwrap().enabled_all);
    }

    #[test]
    fn retry_delay_doubles_and_caps() {
        assert_eq!(RetryBackoff::delay_for(1), Duration::from_secs(60));
        assert_eq!(RetryBackoff::delay_for(2), Duration::from_secs(120));
        assert_eq!(RetryBackoff::delay_for(5), Duration::from_secs(16 * 60));
        assert_eq!(RetryBackoff::delay_for(6), Duration::from_secs(30 * 60));
        assert_eq!(
            RetryBackoff::delay_for(u32::MAX),
            Duration::from_secs(30 * 60)
        );
    }

    #[test]
    fn failed_account_waits_until_retry_and_success_clears_it() {
        let start = Instant::now();
        let mut backoff = RetryBackoff::default();
        assert!(!backoff.is_waiting("a", start));

        assert_eq!(backoff.record_failure("a", start), Duration::from_secs(60));
        assert!(backoff.is_waiting("a", start + Duration::from_secs(30)));
        assert!(!backoff.is_waiting("a", start + Duration::from_secs(60)));
        assert!(!backoff.is_waiting("b", start));

        let later = start + Duration::from_secs(61);
        assert_eq!(backoff.record_failure("a", later), Duration::from_secs(120));
        assert!(backoff.is_waiting("a", later + Duration::from_secs(90)));

        backoff.record_success("a");
        assert!(!backoff.is_waiting("a", later));
        assert_eq!(backoff.record_failure("a", later), Duration::from_secs(60));
    }
}
