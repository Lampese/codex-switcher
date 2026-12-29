use super::{
    due_window, load_state, now_ms, update_state, AutoWarmupState, LedgerEntry, RetryBackoff,
    WarmupWindow, LIMIT_FULL_THRESHOLD,
};
use crate::{
    api::usage::{get_account_usage, warmup_account},
    auth::{get_account, load_accounts, try_lock_store},
    types::{AuthData, StoredAccount, UsageInfo},
};
use anyhow::{Context, Result};
use chrono::{DateTime, Local};
use futures::{stream, StreamExt};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs::File,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};
use tauri::{AppHandle, Emitter};

const CHECK_INTERVAL: Duration = Duration::from_secs(15);
const USAGE_MAX_AGE: Duration = Duration::from_secs(55);
static RECENT_USAGE: LazyLock<Mutex<HashMap<String, (Instant, UsageInfo)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub fn observe_usage(usage: &UsageInfo) {
    if usage.error.is_none() {
        if let Ok(mut cache) = RECENT_USAGE.lock() {
            cache.retain(|_, (at, _)| at.elapsed() <= USAGE_MAX_AGE);
            cache.insert(usage.account_id.clone(), (Instant::now(), usage.clone()));
        }
    }
}

fn recent_usage(id: &str) -> Option<UsageInfo> {
    let cache = RECENT_USAGE.lock().ok()?;
    let (at, usage) = cache.get(id)?;
    (at.elapsed() <= USAGE_MAX_AGE).then(|| usage.clone())
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Slot {
    date: String,
    time: String,
}

fn due_slot(state: &AutoWarmupState, id: &str, now: DateTime<Local>) -> Option<Slot> {
    if !state.timed_enabled {
        return None;
    }
    let time = now.format("%H:%M").to_string();
    if !state.times.contains(&time) {
        return None;
    }
    let date = now.format("%Y-%m-%d").to_string();
    let sent = state
        .timed_successes
        .get(id)
        .and_then(|slots| slots.get(&time));
    (sent != Some(&date)).then_some(Slot { date, time })
}

pub(super) fn record_success(
    id: &str,
    at: i64,
    window: Option<&WarmupWindow>,
    slot: Option<&Slot>,
) -> Result<()> {
    update_state(|state| {
        let entry = LedgerEntry::after_warmup(at, window);
        state.ledger.insert(id.to_owned(), entry);
        if let Some(slot) = slot {
            state
                .timed_successes
                .entry(id.to_owned())
                .or_default()
                .insert(slot.time.clone(), slot.date.clone());
        }
    })
}

// A manual click can come from the other process while the scheduler is
// checking eligibility. Do not block the GUI or queue a second request.
fn claim_account(id: &str) -> Result<Option<File>> {
    let key = Sha256::digest(id.as_bytes());
    try_lock_store(&format!("warmup-{key:x}.lock"))
}

pub(crate) async fn manual_warmup(account: &StoredAccount) -> Result<()> {
    let id = &account.id;
    let _claim = claim_account(id)?.context("A warm-up is already in progress for this account")?;
    let slot = due_slot(&load_state()?, id, Local::now());
    warmup_account(account).await?;
    record_success(id, now_ms(), None, slot.as_ref())
}

// All owners re-read policy and success history *after* the potentially slow
// usage request and under the same lock as manual sends.
async fn send_if_due(
    app: Option<&AppHandle>,
    usage: &UsageInfo,
    now: DateTime<Local>,
    send: impl AsyncFn(&StoredAccount) -> Result<()>,
) -> Result<bool> {
    let id = &usage.account_id;
    let Some(_claim) = claim_account(id)? else {
        return Ok(false);
    };
    let state = load_state()?;
    let window = state
        .is_enabled_for(id)
        .then(|| due_window(usage, state.ledger.get(id), now.timestamp_millis()))
        .flatten();
    let slot = due_slot(&state, id, now).filter(|_| {
        usage.error.is_none()
            && !usage
                .secondary_used_percent
                .is_some_and(|p| p >= LIMIT_FULL_THRESHOLD)
    });
    if slot.is_none() && window.is_none() {
        return Ok(false);
    }
    let Some(account) = get_account(id)? else {
        return Ok(false);
    };
    if !matches!(account.auth_data, AuthData::ChatGPT { .. }) {
        return Ok(false);
    }
    let kind = window
        .as_ref()
        .map_or("timed", |window| window.kind.as_str());
    if let Some(app) = app {
        let _ = app.emit(
            "auto-warmup-started",
            serde_json::json!({"accountId":id,"kind":kind}),
        );
    }
    let outcome = match send(&account).await {
        Ok(()) => record_success(id, now_ms(), window.as_ref(), slot.as_ref()),
        Err(error) => Err(error),
    };
    if let Some(app) = app {
        let _ = app.emit("auto-warmup-finished", serde_json::json!({
            "accountId":id, "kind":kind, "error":outcome.as_ref().err().map(ToString::to_string),
        }));
    }
    outcome.map(|_| true)
}

async fn check_account(app: Option<&AppHandle>, account: &StoredAccount) -> Result<()> {
    let usage = match recent_usage(&account.id) {
        Some(usage) => usage,
        None => {
            let usage = get_account_usage(account).await?;
            if let Some(app) = app {
                crate::tray::ingest_usage(app, vec![usage.clone()]);
            } else {
                observe_usage(&usage);
            }
            usage
        }
    };
    if usage.error.is_some() {
        anyhow::bail!("Usage unavailable");
    }
    send_if_due(app, &usage, Local::now(), warmup_account).await?;
    Ok(())
}

async fn run_cycle(app: Option<&AppHandle>, backoff: &mut RetryBackoff) -> Result<()> {
    let state = load_state()?;
    let now = Local::now();
    if !state.enabled_all
        && state.account_ids.is_empty()
        && !(state.timed_enabled && state.times.contains(&now.format("%H:%M").to_string()))
    {
        return Ok(());
    }
    let store = load_accounts()?;
    let targets: Vec<_> = store
        .accounts
        .into_iter()
        .filter(|account| {
            matches!(account.auth_data, AuthData::ChatGPT { .. })
                && (due_slot(&state, &account.id, now).is_some()
                    || (state.is_enabled_for(&account.id)
                        && !backoff.is_waiting(&account.id, Instant::now())))
        })
        .collect();
    let mut requests = stream::iter(targets)
        .map(|account| async move {
            let outcome = check_account(app, &account).await;
            (account.id, outcome)
        })
        .buffer_unordered(6);
    while let Some((id, result)) = requests.next().await {
        match result {
            Ok(()) => backoff.record_success(&id),
            Err(error) => {
                let delay = backoff.record_failure(&id, Instant::now());
                eprintln!(
                    "[AutoWarmup] {id}: {error}. Automatic retry in {}s",
                    delay.as_secs()
                );
            }
        }
    }
    Ok(())
}

// The OS releases this lease if the elected process exits, including crashes.
// The other host can take over without relying on a wall-clock timeout or UI.
fn claim_scheduler() -> Result<Option<File>> {
    try_lock_store("scheduler.lock")
}

async fn run_warmups(app: Option<&AppHandle>) {
    let mut backoff = RetryBackoff::default();
    loop {
        if let Err(error) = run_cycle(app, &mut backoff).await {
            eprintln!("[AutoWarmup] {error}");
        }
        tokio::time::sleep(CHECK_INTERVAL).await;
    }
}

pub async fn run_scheduler(app: Option<AppHandle>) {
    loop {
        match claim_scheduler() {
            Ok(Some(_owner)) => {
                // A slow warm-up should not consume another account's last minute.
                tokio::join!(run_warmups(app.as_ref()), super::redemption::run());
            }
            Ok(None) => {}
            Err(error) => eprintln!("[AutoWarmup] Could not elect scheduler: {error}"),
        }
        tokio::time::sleep(CHECK_INTERVAL).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{add_account, test_support::TestHome};
    use std::cell::Cell;

    fn fixture(now: DateTime<Local>) -> UsageInfo {
        let account = add_account(StoredAccount::new_chatgpt(
            "fixture".into(),
            None,
            None,
            None,
            "id".into(),
            "access".into(),
            "refresh".into(),
            Some("workspace".into()),
        ))
        .unwrap();
        let mut usage = UsageInfo::error(account.id, String::new());
        usage.error = None;
        usage.primary_used_percent = Some(0.0);
        usage.primary_window_minutes = Some(300);
        usage.primary_resets_at = Some(now.timestamp() + 300 * 60);
        update_state(|state| {
            state.enabled_all = true;
            state.timed_enabled = true;
            state.times = vec![now.format("%H:%M").to_string()];
        })
        .unwrap();
        usage
    }

    #[tokio::test]
    async fn automatic_and_timed_share_a_success_without_a_window_or_browser() {
        let _home = TestHome::new();
        let now = Local::now();
        let usage = fixture(now);
        let calls = Cell::new(0);
        let sender = async |_: &StoredAccount| {
            calls.set(calls.get() + 1);
            Ok(())
        };
        let first = claim_scheduler().unwrap().unwrap();
        assert!(claim_scheduler().unwrap().is_none());
        assert!(send_if_due(None, &usage, now, sender).await.unwrap());
        drop(first);
        let _restarted = claim_scheduler().unwrap().unwrap();
        assert!(!send_if_due(None, &usage, now, sender).await.unwrap());
        let state = load_state().unwrap();
        assert!(state.ledger[&usage.account_id]
            .last_auto_window_key
            .is_some());
        assert_eq!(state.timed_successes[&usage.account_id].len(), 1);
        assert_eq!(calls.get(), 1);
    }

    #[tokio::test]
    async fn failure_does_not_consume_the_slot_and_late_attempts_are_skipped() {
        let _home = TestHome::new();
        let now = Local::now();
        let usage = fixture(now);
        update_state(|state| state.enabled_all = false).unwrap();
        assert!(
            send_if_due(None, &usage, now, async |_| anyhow::bail!("temporary"))
                .await
                .is_err()
        );
        let state = load_state().unwrap();
        assert!(state.ledger.is_empty() && state.timed_successes.is_empty());
        let next = now + chrono::Duration::minutes(1);
        assert!(!send_if_due(None, &usage, next, async |_| panic!("late"))
            .await
            .unwrap());
        assert!(send_if_due(None, &usage, now, async |_| Ok(()))
            .await
            .unwrap());
        assert!(
            !send_if_due(None, &usage, now, async |_| panic!("duplicate"))
                .await
                .unwrap()
        );
        assert!(due_slot(&load_state().unwrap(), "another-account", now).is_some());
        assert!(due_slot(
            &load_state().unwrap(),
            &usage.account_id,
            now + chrono::Days::new(1)
        )
        .is_some());
    }

    #[tokio::test]
    async fn lock_weekly_limit_and_last_moment_policy_changes_prevent_requests() {
        let _home = TestHome::new();
        let now = Local::now();
        let mut usage = fixture(now);
        let claim = claim_account(&usage.account_id).unwrap().unwrap();
        assert!(!send_if_due(None, &usage, now, async |_| panic!("locked"))
            .await
            .unwrap());
        drop(claim);
        usage.secondary_used_percent = Some(100.0);
        assert!(!send_if_due(None, &usage, now, async |_| panic!("full"))
            .await
            .unwrap());
        usage.secondary_used_percent = None;
        update_state(|state| {
            state.enabled_all = false;
            state.timed_enabled = false;
        })
        .unwrap();
        assert!(
            !send_if_due(None, &usage, now, async |_| panic!("disabled"))
                .await
                .unwrap()
        );
        assert!(load_state().unwrap().ledger.is_empty());
    }
}
