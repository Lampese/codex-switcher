//! Auto warm-up for Claude. The rules are the ones Codex uses, see
//! `crate::auto_warmup`; only how a fresh window is recognized differs.

use anyhow::Result;
use serde::Serialize;

use crate::auto_warmup::{
    due_window, load_state_file, now_ms, update_state_file, LedgerEntry, WarmupWindow, WindowKind,
    LIMIT_FULL_THRESHOLD,
};
use crate::providers::claude::Quota;
use crate::providers::storage::claim_accounts;
use crate::types::UsageInfo;

const STATE_FILE: &str = "claude-auto-warmup.json";
pub(super) const WINDOW_MINUTES: i64 = 5 * 60;

#[derive(Debug, Clone, Serialize)]
pub struct ProviderAutoWarmup {
    pub enabled_all: bool,
    pub account_ids: Vec<String>,
}

pub fn configure(
    enabled_all: Option<bool>,
    account_ids: Option<Vec<String>>,
) -> Result<ProviderAutoWarmup> {
    claim_accounts()?;
    let state = if enabled_all.is_none() && account_ids.is_none() {
        load_state_file(STATE_FILE)?
    } else {
        update_state_file(STATE_FILE, |state| {
            state.enabled_all = enabled_all.unwrap_or(state.enabled_all);
            if let Some(account_ids) = account_ids {
                state.account_ids = account_ids;
            }
            state.clone()
        })?
    };
    Ok(ProviderAutoWarmup {
        enabled_all: state.enabled_all,
        account_ids: state.account_ids,
    })
}

/// Drop what is kept about a removed account.
pub(super) fn forget(account_id: &str) -> Result<()> {
    update_state_file(STATE_FILE, |state| {
        state.account_ids.retain(|id| id != account_id);
        state.ledger.remove(account_id);
    })
}

/// Whether the window of the last warm-up is still running, also when the quota
/// cannot be read right now.
pub(super) fn is_warmed(account_id: &str) -> bool {
    load_state_file(STATE_FILE).is_ok_and(|state| {
        warmed_until(state.ledger.get(account_id)).is_some_and(|until| until * 1000 > now_ms())
    })
}

/// No warm-up opens a window before the week is over.
pub(super) fn is_week_used_up(quota: &Quota) -> bool {
    let usage = &quota.info;
    usage.error.is_none()
        && usage
            .secondary_used_percent
            .is_some_and(|used| used >= LIMIT_FULL_THRESHOLD)
        && usage
            .secondary_resets_at
            .is_none_or(|resets_at| resets_at * 1000 > now_ms())
}

fn window_until(resets_at: i64) -> WarmupWindow {
    WarmupWindow {
        kind: WindowKind::Session,
        window_minutes: WINDOW_MINUTES,
        resets_at,
    }
}

/// Remember a warm-up, whoever asked for it, and the window it opened. Without a
/// reset time from Claude only the usual pause between two warm-ups applies.
pub(super) fn record_warmup(account_id: &str, at_ms: i64, resets_at: Option<i64>) -> Result<()> {
    let window = resets_at.map(window_until);
    update_state_file(STATE_FILE, |state| {
        state.ledger.insert(
            account_id.to_string(),
            LedgerEntry::after_warmup(at_ms, window.as_ref()),
        );
    })
}

#[cfg(test)]
pub(super) fn last_warmup(account_id: &str) -> Option<i64> {
    let state = load_state_file(STATE_FILE).unwrap();
    state.ledger.get(account_id)?.last_successful_warmup_at
}

/// When the window opened by the last warm-up ends, in seconds.
fn warmed_until(history: Option<&LedgerEntry>) -> Option<i64> {
    let key = history?.last_auto_window_key.as_deref()?;
    key.rsplit(':').next()?.parse().ok()
}

/// Codex reports an unused window as a full one. Claude reports it without a
/// reset time, or still with the previous one. A running window is never due,
/// and neither is one with missing data.
pub(super) fn is_window_closed(quota: &Quota, now_ms: i64) -> bool {
    let usage = &quota.info;
    let Some(used) = usage
        .primary_used_percent
        .filter(|_| usage.error.is_none() && quota.is_session_valid)
    else {
        return false;
    };
    match usage.primary_resets_at {
        Some(resets_at) => resets_at * 1000 <= now_ms,
        None => used == 0.0,
    }
}

fn claude_window_due(
    quota: &Quota,
    history: Option<&LedgerEntry>,
    now_ms: i64,
) -> Option<WarmupWindow> {
    if !is_window_closed(quota, now_ms)
        || warmed_until(history).is_some_and(|until| until * 1000 > now_ms)
    {
        return None;
    }
    let fresh = UsageInfo {
        primary_window_minutes: Some(WINDOW_MINUTES),
        primary_resets_at: Some(now_ms / 1000 + WINDOW_MINUTES * 60),
        // Claude can still show the numbers of a week that is over.
        secondary_used_percent: quota.info.secondary_used_percent.filter(|_| {
            quota
                .info
                .secondary_resets_at
                .is_none_or(|resets_at| resets_at * 1000 > now_ms)
        }),
        ..quota.info.clone()
    };
    due_window(&fresh, history, now_ms)
}

#[cfg(desktop)]
pub use scheduler::spawn_scheduler;

#[cfg(desktop)]
mod scheduler {
    use std::collections::HashMap;
    use std::time::{Duration, Instant};

    use tauri::{AppHandle, Emitter, Runtime};

    use super::{claude_window_due, is_window_closed, load_state_file, now_ms, STATE_FILE};
    use crate::auto_warmup::RetryBackoff;
    use crate::providers::claude;
    use crate::providers::claude::Quota;
    use crate::providers::storage::load_provider_accounts;
    use crate::providers::types::{ProviderKind, WarmupOutcome};
    use crate::types::UsageInfo;

    const CHECK_INTERVAL: Duration = Duration::from_secs(30);
    /// How long a quota is trusted while the window is closed but not due.
    const IDLE_USAGE_MAX_AGE: Duration = Duration::from_secs(10 * 60);
    const FINISHED_EVENT: &str = "provider-auto-warmup-finished";

    #[derive(Clone, serde::Serialize)]
    #[serde(rename_all = "camelCase")]
    struct FinishedPayload {
        provider: ProviderKind,
        account_id: String,
        account_name: String,
        outcome: Option<WarmupOutcome>,
        error: Option<String>,
    }

    pub fn spawn_scheduler<R: Runtime>(app: AppHandle<R>) {
        std::thread::spawn(move || {
            let mut backoff = RetryBackoff::default();
            let mut checked = HashMap::new();
            loop {
                tauri::async_runtime::block_on(run_cycle(&app, &mut backoff, &mut checked));
                std::thread::sleep(CHECK_INTERVAL);
            }
        });
    }

    /// Only an open window ends the growing pauses. Otherwise a quota that can be
    /// read before every warm-up but never after it would lead to one a minute.
    pub(super) fn pause_after(
        backoff: &mut RetryBackoff,
        account_id: &str,
        outcome: Option<WarmupOutcome>,
        now: Instant,
    ) -> Option<Duration> {
        if matches!(outcome, None | Some(WarmupOutcome::Unconfirmed)) {
            return Some(backoff.record_failure(account_id, now));
        }
        backoff.record_success(account_id);
        None
    }

    async fn run_cycle<R: Runtime>(
        app: &AppHandle<R>,
        backoff: &mut RetryBackoff,
        checked: &mut HashMap<String, (Instant, Quota)>,
    ) {
        // Without a saved account nothing of Claude is looked at, so macOS does
        // not ask people who only use Codex about Claude's keychain entries.
        let accounts = match load_provider_accounts(ProviderKind::Claude) {
            Ok(store) if store.accounts.is_empty() => return,
            Ok(store) => store.accounts,
            Err(error) => {
                eprintln!("[ClaudeAuto] {error:#}");
                return;
            }
        };
        // Also keeps the saved copies of the current sign-ins up to date.
        if let Err(error) = claude::list_accounts().await {
            eprintln!("[ClaudeAuto] {error:#}");
        }

        for account in accounts {
            let Ok(state) = load_state_file(STATE_FILE) else {
                return;
            };
            if !state.is_enabled_for(&account.id) || backoff.is_waiting(&account.id, Instant::now())
            {
                continue;
            }
            // An open window cannot be due before it ends, so nothing is asked
            // until then. Claude limits how often the quota may be read.
            let known = checked.get(&account.id).is_some_and(|(at, quota)| {
                !is_window_closed(quota, now_ms()) && quota.info.primary_resets_at.is_some()
                    || at.elapsed() < IDLE_USAGE_MAX_AGE
                        && claude_window_due(quota, state.ledger.get(&account.id), now_ms())
                            .is_none()
            });
            if known {
                continue;
            }

            let quota = claude::read_quota(&account.id)
                .await
                .unwrap_or_else(|error| Quota {
                    info: UsageInfo::error(account.id.clone(), format!("{error:#}")),
                    is_session_valid: false,
                });
            if let Some(error) = &quota.info.error {
                checked.remove(&account.id);
                let delay = backoff.record_failure(&account.id, Instant::now());
                eprintln!(
                    "[ClaudeAuto] Usage check failed for {}: {error}; next try in {}s",
                    account.name,
                    delay.as_secs()
                );
                continue;
            }
            // Read again: it may have been turned off or warmed up meanwhile.
            let Ok(state) = load_state_file(STATE_FILE) else {
                return;
            };
            let is_due = state.is_enabled_for(&account.id)
                && claude_window_due(&quota, state.ledger.get(&account.id), now_ms()).is_some();
            checked.insert(account.id.clone(), (Instant::now(), quota));
            if !is_due {
                backoff.record_success(&account.id);
                continue;
            }

            // Whatever comes of it, the quota is read again before the next try.
            checked.remove(&account.id);
            let (outcome, error) = match claude::warmup(&account.id).await {
                Ok(outcome) => (Some(outcome), None),
                Err(error) => (None, Some(format!("{error:#}"))),
            };
            if matches!(
                outcome,
                Some(WarmupOutcome::AlreadyOpen | WarmupOutcome::WeeklyLimit)
            ) {
                // Used by somebody since the look above; nothing was sent.
                backoff.record_success(&account.id);
                continue;
            }
            match pause_after(backoff, &account.id, outcome, Instant::now()) {
                None => println!("[ClaudeAuto] Warm-up sent for {}", account.name),
                Some(delay) => eprintln!(
                    "[ClaudeAuto] Warm-up for {}: {}; next look in {}s",
                    account.name,
                    error.as_deref().unwrap_or("sent, window not confirmed"),
                    delay.as_secs()
                ),
            }
            let _ = app.emit(
                FINISHED_EVENT,
                FinishedPayload {
                    provider: ProviderKind::Claude,
                    account_id: account.id,
                    account_name: account.name,
                    outcome,
                    error,
                },
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000;
    const HOUR: i64 = 3600;

    #[cfg(desktop)]
    #[test]
    fn unconfirmed_warmups_are_repeated_less_and_less_often() {
        use super::scheduler::pause_after;
        use crate::{auto_warmup::RetryBackoff, providers::types::WarmupOutcome};
        let now = std::time::Instant::now();
        let mut backoff = RetryBackoff::default();
        let mut pause =
            |outcome| pause_after(&mut backoff, "a", outcome, now).map(|pause| pause.as_secs());
        let unconfirmed = Some(WarmupOutcome::Unconfirmed);
        assert_eq!(pause(unconfirmed), Some(60));
        assert_eq!(pause(None), Some(120));
        assert_eq!(pause(unconfirmed), Some(240));
        assert_eq!(pause(Some(WarmupOutcome::Open)), None);
        assert_eq!(pause(unconfirmed), Some(60));
    }

    fn quota(used: f64, resets_at: Option<i64>, weekly: f64) -> Quota {
        let info = UsageInfo {
            primary_used_percent: Some(used),
            primary_resets_at: resets_at,
            secondary_used_percent: Some(weekly),
            secondary_resets_at: Some(NOW + 24 * HOUR),
            error: None,
            ..UsageInfo::error("a".into(), String::new())
        };
        Quota {
            info,
            is_session_valid: true,
        }
    }

    fn is_due(quota: &Quota, history: Option<&LedgerEntry>, now: i64) -> bool {
        claude_window_due(quota, history, now * 1000).is_some()
    }

    #[test]
    fn only_a_closed_window_is_due() {
        assert!(is_due(&quota(0.0, None, 40.0), None, NOW));
        assert!(is_due(&quota(80.0, Some(NOW - 60), 40.0), None, NOW));
        assert!(!is_due(&quota(0.0, Some(NOW + 5 * HOUR), 40.0), None, NOW));
        assert!(!is_due(&quota(10.0, Some(NOW + HOUR), 40.0), None, NOW));
    }

    #[test]
    fn missing_or_contradictory_data_is_never_due() {
        assert!(!is_due(&quota(12.0, None, 40.0), None, NOW));
        let mut weekly_only = quota(0.0, None, 40.0);
        weekly_only.info.primary_used_percent = None;
        assert!(!is_due(&weekly_only, None, NOW));
        let mut offline = quota(0.0, None, 40.0);
        offline.info.error = Some("offline".into());
        assert!(!is_due(&offline, None, NOW));
        let mut broken_reset = quota(0.0, None, 40.0);
        broken_reset.is_session_valid = false;
        assert!(!is_due(&broken_reset, None, NOW));
    }

    #[test]
    fn full_week_is_not_warmed_up() {
        assert!(!is_due(&quota(0.0, None, 100.0), None, NOW));
    }

    #[test]
    fn one_window_is_warmed_up_once() {
        let warmed = LedgerEntry::after_warmup(NOW * 1000, Some(&window_until(NOW + 5 * HOUR)));
        let still_null = quota(0.0, None, 40.0);
        assert!(!is_due(&still_null, Some(&warmed), NOW + 60));
        assert!(!is_due(&still_null, Some(&warmed), NOW + 2 * HOUR));
        assert!(!is_due(
            &quota(0.0, Some(NOW + 5 * HOUR), 40.0),
            Some(&warmed),
            NOW + 60
        ));
        assert!(is_due(&still_null, Some(&warmed), NOW + 5 * HOUR + 60));
    }

    #[test]
    fn manual_warmup_counts_and_survives_a_restart() {
        let _home = crate::auth::test_support::TestHome::new();
        configure(Some(true), None).unwrap();
        let now = now_ms() / 1000;
        record_warmup("a", now_ms(), Some(now + 5 * HOUR)).unwrap();
        record_warmup("unconfirmed", now_ms(), None).unwrap();
        let state = load_state_file(STATE_FILE).unwrap();
        assert!(state.is_enabled_for("a"));
        // Without a confirmed window it is tried again after the usual pause.
        let closed = quota(0.0, None, 40.0);
        let unconfirmed = state.ledger.get("unconfirmed");
        assert!(!is_due(&closed, unconfirmed, now + HOUR / 2));
        assert!(is_due(&closed, unconfirmed, now + 2 * HOUR));
        assert!(!is_due(
            &quota(0.0, None, 40.0),
            state.ledger.get("a"),
            now + 2 * HOUR
        ));
        // Codex keeps its own file.
        assert!(!crate::auto_warmup::load_state().unwrap().enabled_all);
    }
}
