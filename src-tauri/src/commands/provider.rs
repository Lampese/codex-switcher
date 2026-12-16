//! Tauri commands for Antigravity and Claude account switching

use futures::{stream, StreamExt};

use crate::providers::{
    add_provider_account, antigravity, claude, get_provider_account, load_provider_accounts,
    remove_provider_account, rename_provider_account, set_active_provider_account,
    KillProviderProcessesResult, ProviderAccountInfo, ProviderCredentials, ProviderKind,
    ProviderProcessInfo,
};
use crate::types::{UsageInfo, WarmupSummary};

#[tauri::command]
pub async fn provider_list_accounts(
    provider: ProviderKind,
) -> Result<Vec<ProviderAccountInfo>, String> {
    match provider {
        ProviderKind::Antigravity => antigravity::reconcile_active_account(),
        ProviderKind::Claude => claude::reconcile_active_account(),
    }
    let store = load_provider_accounts(provider).map_err(|e| e.to_string())?;
    let active_id = store.active_account_id.as_deref();
    Ok(store
        .accounts
        .iter()
        .map(|a| ProviderAccountInfo::from_stored(a, active_id))
        .collect())
}

#[tauri::command]
pub async fn provider_import_current(
    provider: ProviderKind,
    name: String,
) -> Result<ProviderAccountInfo, String> {
    let stored = match provider {
        ProviderKind::Antigravity => {
            antigravity::import_current_account(name).map_err(|e| e.to_string())?
        }
        ProviderKind::Claude => claude::import_current_account(name).map_err(|e| e.to_string())?,
    };
    let created = add_provider_account(provider, stored, true).map_err(|e| e.to_string())?;
    let store = load_provider_accounts(provider).map_err(|e| e.to_string())?;
    Ok(ProviderAccountInfo::from_stored(
        &created,
        store.active_account_id.as_deref(),
    ))
}

#[tauri::command]
pub async fn provider_import_file(
    provider: ProviderKind,
    path: String,
    name: String,
) -> Result<ProviderAccountInfo, String> {
    let stored = match provider {
        ProviderKind::Antigravity => {
            antigravity::import_from_file(&path, name).map_err(|e| e.to_string())?
        }
        ProviderKind::Claude => claude::import_from_file(&path, name).map_err(|e| e.to_string())?,
    };
    let created = add_provider_account(provider, stored, false).map_err(|e| e.to_string())?;
    let store = load_provider_accounts(provider).map_err(|e| e.to_string())?;
    Ok(ProviderAccountInfo::from_stored(
        &created,
        store.active_account_id.as_deref(),
    ))
}

#[tauri::command]
pub async fn provider_switch_account(
    provider: ProviderKind,
    account_id: String,
) -> Result<(), String> {
    match provider {
        ProviderKind::Antigravity => antigravity::ensure_not_running()?,
        ProviderKind::Claude => claude::ensure_not_running()?,
    }

    // Reconcile active account against live token checksum before syncing rotated tokens
    match provider {
        ProviderKind::Antigravity => {
            antigravity::reconcile_active_account();
            antigravity::sync_active_account_from_live();
        }
        ProviderKind::Claude => {
            claude::reconcile_active_account();
            claude::sync_active_account_from_live();
        }
    }

    let account = get_provider_account(provider, &account_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("Account not found: {account_id}"))?;

    match &account.credentials {
        ProviderCredentials::Antigravity { payload } => {
            antigravity::write_live_payload(payload).map_err(|e| e.to_string())?;
        }
        ProviderCredentials::Claude {
            claude_ai_oauth,
            oauth_account,
            desktop_config_fields,
            has_desktop_cookies,
            ..
        } => {
            claude::write_live_credentials(
                &account.id,
                claude_ai_oauth.as_ref(),
                oauth_account.as_ref(),
                desktop_config_fields.as_ref(),
                *has_desktop_cookies,
            )
            .map_err(|e| e.to_string())?;
        }
    }

    set_active_provider_account(provider, &account_id).map_err(|e| e.to_string())?;
    Ok(())
}

#[tauri::command]
pub async fn provider_clear_auth(provider: ProviderKind) -> Result<(), String> {
    match provider {
        ProviderKind::Antigravity => antigravity::ensure_not_running()?,
        ProviderKind::Claude => claude::ensure_not_running()?,
    }

    // Reconcile active account against live credentials and preserve any rotated
    // tokens/cookies on the matching saved account before clearing local auth.
    match provider {
        ProviderKind::Antigravity => {
            antigravity::reconcile_active_account();
            antigravity::sync_active_account_from_live();
            antigravity::clear_live_auth().map_err(|e| e.to_string())?;
        }
        ProviderKind::Claude => {
            claude::reconcile_active_account();
            claude::sync_active_account_from_live();
            claude::clear_live_auth().map_err(|e| e.to_string())?;
        }
    }

    Ok(())
}

#[tauri::command]
pub async fn provider_delete_account(
    provider: ProviderKind,
    account_id: String,
) -> Result<(), String> {
    if provider == ProviderKind::Claude {
        claude::cleanup_desktop_profile(&account_id);
    }
    remove_provider_account(provider, &account_id).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn provider_rename_account(
    provider: ProviderKind,
    account_id: String,
    new_name: String,
) -> Result<ProviderAccountInfo, String> {
    let updated =
        rename_provider_account(provider, &account_id, new_name).map_err(|e| e.to_string())?;
    let store = load_provider_accounts(provider).map_err(|e| e.to_string())?;
    Ok(ProviderAccountInfo::from_stored(
        &updated,
        store.active_account_id.as_deref(),
    ))
}

#[tauri::command]
pub async fn provider_get_usage(
    provider: ProviderKind,
    account_id: String,
) -> Result<UsageInfo, String> {
    match provider {
        ProviderKind::Antigravity => antigravity::reconcile_active_account(),
        ProviderKind::Claude => claude::reconcile_active_account(),
    }
    let account = get_provider_account(provider, &account_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("Account not found: {account_id}"))?;

    match provider {
        ProviderKind::Antigravity => antigravity::get_usage(&account)
            .await
            .map_err(|e| e.to_string()),
        ProviderKind::Claude => claude::get_usage(&account)
            .await
            .map_err(|e| e.to_string()),
    }
}

#[tauri::command]
pub async fn provider_warmup_account(
    provider: ProviderKind,
    account_id: String,
) -> Result<(), String> {
    let account = get_provider_account(provider, &account_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("Account not found: {account_id}"))?;

    match provider {
        ProviderKind::Antigravity => antigravity::warmup(&account)
            .await
            .map_err(|e| e.to_string()),
        ProviderKind::Claude => claude::warmup(&account).await.map_err(|e| e.to_string()),
    }
}

#[tauri::command]
pub async fn provider_warmup_all_accounts(
    provider: ProviderKind,
) -> Result<WarmupSummary, String> {
    let store = load_provider_accounts(provider).map_err(|e| e.to_string())?;
    let total_accounts = store.accounts.len();
    if total_accounts == 0 {
        return Ok(WarmupSummary {
            total_accounts: 0,
            warmed_accounts: 0,
            failed_account_ids: Vec::new(),
        });
    }

    let concurrency = total_accounts.min(6).max(1);
    let results: Vec<(String, Result<(), String>)> = stream::iter(store.accounts)
        .map(|account| async move {
            let id = account.id.clone();
            let res = match provider {
                ProviderKind::Antigravity => antigravity::warmup(&account)
                    .await
                    .map_err(|e| e.to_string()),
                ProviderKind::Claude => claude::warmup(&account).await.map_err(|e| e.to_string()),
            };
            (id, res)
        })
        .buffer_unordered(concurrency)
        .collect()
        .await;

    let mut warmed_accounts = 0usize;
    let mut failed_account_ids = Vec::new();
    for (id, res) in results {
        if res.is_ok() {
            warmed_accounts += 1;
        } else {
            failed_account_ids.push(id);
        }
    }

    Ok(WarmupSummary {
        total_accounts,
        warmed_accounts,
        failed_account_ids,
    })
}

#[tauri::command]
pub async fn provider_check_processes(
    provider: ProviderKind,
) -> Result<ProviderProcessInfo, String> {
    tokio::task::spawn_blocking(move || match provider {
        ProviderKind::Antigravity => antigravity::check_processes(),
        ProviderKind::Claude => claude::check_processes(),
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn provider_kill_processes(
    provider: ProviderKind,
    force_close: Option<bool>,
) -> Result<KillProviderProcessesResult, String> {
    let force = force_close.unwrap_or(false);
    tokio::task::spawn_blocking(move || match provider {
        ProviderKind::Antigravity => antigravity::kill_processes(force),
        ProviderKind::Claude => claude::kill_processes(force),
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn provider_open_app(provider: ProviderKind) -> Result<(), String> {
    tokio::task::spawn_blocking(move || match provider {
        ProviderKind::Antigravity => antigravity::open_app(),
        ProviderKind::Claude => claude::open_app(),
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())
}
