//! Usage query Tauri commands

use crate::api::usage::{
    fetch_chatgpt_account_metadata, get_account_usage, get_account_usage_passive,
    refresh_all_usage, refresh_all_usage_passive, warmup_account as send_warmup,
    ChatGptAccountMetadata,
};
use crate::auth::{
    account_auth_generation, account_for_passive_access, active_account_for_store, get_account,
    load_accounts, lock_account_store, update_account_metadata,
};
use crate::types::{AccountInfo, AuthData, StoredAccount, UsageInfo, WarmupSummary};
use futures::{stream, StreamExt};
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
};

struct CachedMetadata {
    generation: String,
    metadata: ChatGptAccountMetadata,
}

static ACCOUNT_METADATA_CACHE: LazyLock<Mutex<HashMap<String, CachedMetadata>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub(crate) fn apply_cached_account_metadata(stored: &StoredAccount, account: &mut AccountInfo) {
    let Ok(cache) = ACCOUNT_METADATA_CACHE.lock() else {
        return;
    };
    let Some(cached) = cache.get(&account.id) else {
        return;
    };
    if !account_auth_generation(stored).is_ok_and(|generation| generation == cached.generation) {
        return;
    }
    let metadata = &cached.metadata;
    if metadata.plan_type.is_some() {
        account.plan_type = metadata.plan_type.clone();
    }
    account.subscription_expires_at = metadata.subscription_expires_at;
}

fn get_usage_account(account_id: &str) -> Result<StoredAccount, String> {
    get_account(account_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("Account not found: {account_id}"))
}

/// Fetch usage for the LAN server using the saved access token.
pub async fn fetch_usage(account_id: &str) -> Result<UsageInfo, String> {
    let account = get_usage_account(account_id)?;
    get_account_usage_passive(&account)
        .await
        .map_err(|e| e.to_string())
}

/// Get usage info for a specific account
#[tauri::command]
pub async fn get_usage(
    app: tauri::AppHandle,
    account_id: String,
    report_tray: Option<bool>,
) -> Result<UsageInfo, String> {
    let account = get_usage_account(&account_id)?;
    let usage = get_account_usage(&account)
        .await
        .map_err(|e| e.to_string())?;

    // Keep the tray menu/title in sync with whichever UI fetched fresh usage.
    #[cfg(desktop)]
    if report_tray.unwrap_or(true) {
        crate::tray::ingest_usage(&app, vec![usage.clone()]);
    }
    #[cfg(not(desktop))]
    let _ = (app, report_tray);

    Ok(usage)
}

/// Refresh account metadata for a specific account.
/// Uses existing access credentials to read live ChatGPT subscription metadata.
/// For API key accounts this is a no-op.
#[tauri::command]
pub async fn refresh_account_metadata(account_id: String) -> Result<AccountInfo, String> {
    let account = get_account(&account_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("Account not found: {account_id}"))?;

    let (updated, live_metadata) = match &account.auth_data {
        AuthData::ApiKey { .. } => (account, None),
        AuthData::ChatGPT { .. } => {
            let refreshed = account_for_passive_access(&account).map_err(|e| e.to_string())?;
            let live_metadata = fetch_chatgpt_account_metadata(&refreshed)
                .await
                .map_err(|e| e.to_string())?;

            let generation = account_auth_generation(&refreshed).map_err(|e| e.to_string())?;
            let _guard = lock_account_store().await.map_err(|e| e.to_string())?;
            let saved = get_account(&account_id)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| format!("Account not found: {account_id}"))?;
            if account_auth_generation(&saved).is_ok_and(|saved| saved == generation) {
                update_account_metadata(
                    &account_id,
                    None,
                    None,
                    live_metadata.plan_type.clone(),
                    None,
                )
                .map_err(|e| e.to_string())?;
            }

            ACCOUNT_METADATA_CACHE
                .lock()
                .map_err(|_| "Account metadata cache is unavailable".to_string())?
                .insert(
                    account_id.clone(),
                    CachedMetadata {
                        generation,
                        metadata: live_metadata.clone(),
                    },
                );

            (refreshed, Some(live_metadata))
        }
    };

    let store = load_accounts().map_err(|e| e.to_string())?;
    let active = active_account_for_store(&store).ok().flatten();
    let mut info =
        AccountInfo::from_stored(&updated, active.as_ref().map(|account| account.id.as_str()));
    if let Some(metadata) = live_metadata {
        if metadata.plan_type.is_some() {
            info.plan_type = metadata.plan_type;
        }
        info.subscription_expires_at = metadata.subscription_expires_at;
    }
    Ok(info)
}

/// Refresh usage info for all accounts
#[tauri::command]
pub async fn refresh_all_accounts_usage() -> Result<Vec<UsageInfo>, String> {
    let store = load_accounts().map_err(|e| e.to_string())?;
    Ok(refresh_all_usage(&store.accounts).await)
}

pub(crate) async fn refresh_all_accounts_usage_passive() -> Result<Vec<UsageInfo>, String> {
    let store = load_accounts().map_err(|e| e.to_string())?;
    Ok(refresh_all_usage_passive(&store.accounts).await)
}

/// Send a minimal warm-up request for one account
#[tauri::command]
pub async fn warmup_account(account_id: String, passive: Option<bool>) -> Result<(), String> {
    let account = get_account(&account_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("Account not found: {account_id}"))?;

    send_warmup(&account, !passive.unwrap_or(false))
        .await
        .map_err(|e| e.to_string())?;
    record_manual_warmup(&account_id);
    Ok(())
}

/// Keep the native auto warm-up ledger aware of manual and timed warm-ups.
fn record_manual_warmup(account_id: &str) {
    if let Err(error) =
        crate::auto_warmup::record_warmup(account_id, crate::auto_warmup::now_ms(), None)
    {
        eprintln!("[AutoWarmup] Failed to record warm-up for {account_id}: {error}");
    }
}

/// Mirror the UI auto warm-up toggles into the native scheduler.
#[tauri::command]
pub fn set_auto_warmup_config(
    enabled_all: Option<bool>,
    account_ids: Option<Vec<String>>,
    ledger: Option<std::collections::HashMap<String, crate::auto_warmup::LedgerEntry>>,
) -> Result<(), String> {
    crate::auto_warmup::set_config(enabled_all, account_ids, ledger).map_err(|e| e.to_string())
}

/// Send minimal warm-up requests for all accounts
#[tauri::command]
pub async fn warmup_all_accounts() -> Result<WarmupSummary, String> {
    let store = load_accounts().map_err(|e| e.to_string())?;
    let total_accounts = store.accounts.len();
    let concurrency = total_accounts.min(10).max(1);

    let results: Vec<(String, bool)> = stream::iter(store.accounts.into_iter())
        .map(|account| async move {
            let account_id = account.id.clone();
            let failed = send_warmup(&account, true).await.is_err();
            if !failed {
                record_manual_warmup(&account_id);
            }
            (account_id, failed)
        })
        .buffer_unordered(concurrency)
        .collect()
        .await;

    let failed_account_ids = results
        .into_iter()
        .filter_map(|(account_id, failed)| failed.then_some(account_id))
        .collect::<Vec<_>>();

    let warmed_accounts = total_accounts.saturating_sub(failed_account_ids.len());
    Ok(WarmupSummary {
        total_accounts,
        warmed_accounts,
        failed_account_ids,
    })
}
