//! Tauri commands for account switching of providers besides Codex

use futures::{stream, StreamExt};
use tauri::{AppHandle, Emitter};

use crate::providers::claude::auto::ProviderAutoWarmup;
use crate::providers::{
    claude, load_provider_accounts, rename_provider_account, KillProviderProcessesResult,
    ProviderAccountInfo, ProviderKind, ProviderProcessInfo, WarmupOutcome,
};
use crate::types::{UsageInfo, WarmupSummary};

/// The tab of the only app with saved accounts, `None` when there are several or
/// none. Looks at our own files only, so that macOS does not ask people who only
/// use Codex about Claude's keychain entries. Antigravity's account is not saved
/// here, so the window says whether its tab is in use.
#[tauri::command]
pub fn get_only_app_tab(uses_antigravity: Option<bool>) -> Option<&'static str> {
    let has_codex = !crate::auth::load_accounts().ok()?.accounts.is_empty();
    let has_claude = !load_provider_accounts(ProviderKind::Claude)
        .ok()?
        .accounts
        .is_empty();
    match (has_codex, has_claude) {
        (true, false) => Some("codex"),
        (false, true) => Some("claude"),
        (false, false) if uses_antigravity == Some(true) => Some("antigravity"),
        _ => None,
    }
}

#[tauri::command]
pub async fn provider_list_accounts(
    app: AppHandle,
    provider: ProviderKind,
) -> Result<Vec<ProviderAccountInfo>, String> {
    match provider {
        ProviderKind::Claude => {
            let accounts = claude::list_accounts()
                .await
                .map_err(|e| format!("{e:#}"))?;
            #[cfg(desktop)]
            crate::tray::show_claude_accounts(&app, &accounts);
            #[cfg(not(desktop))]
            let _ = app;
            Ok(accounts)
        }
    }
}

#[tauri::command]
pub async fn provider_import_current(
    provider: ProviderKind,
    name: String,
    is_desktop_expected: Option<bool>,
) -> Result<ProviderAccountInfo, String> {
    match provider {
        ProviderKind::Claude => {
            claude::import_current_account(name, is_desktop_expected == Some(true))
                .await
                .map_err(|e| format!("{e:#}"))
        }
    }
}

#[tauri::command]
pub async fn provider_import_file(
    provider: ProviderKind,
    path: String,
    name: String,
) -> Result<ProviderAccountInfo, String> {
    match provider {
        ProviderKind::Claude => claude::import_from_file(&path, name)
            .await
            .map_err(|e| format!("{e:#}")),
    }
}

#[derive(serde::Serialize)]
pub struct ProviderWarmupSummary {
    #[serde(flatten)]
    summary: WarmupSummary,
    /// Sent, but the provider did not say that a window is open.
    unconfirmed_accounts: usize,
    /// Nothing was sent: the window was open already, the week is used up, or the
    /// account has no Claude Code.
    skipped_accounts: usize,
}

/// Switch to an account, with the Claude Code chats of the other ones if
/// `carry_chats`. The text returned, if any, says what did not work.
#[tauri::command]
pub async fn provider_switch_account(
    provider: ProviderKind,
    account_id: String,
    carry_chats: bool,
) -> Result<Option<String>, String> {
    match provider {
        ProviderKind::Claude => claude::switch_account(account_id, carry_chats)
            .await
            .map_err(|e| format!("{e:#}")),
    }
}

#[tauri::command]
pub async fn provider_clear_auth(provider: ProviderKind) -> Result<(), String> {
    match provider {
        ProviderKind::Claude => claude::clear_live_auth()
            .await
            .map_err(|e| format!("{e:#}")),
    }
}

#[tauri::command]
pub async fn provider_delete_account(
    app: AppHandle,
    provider: ProviderKind,
    account_id: String,
) -> Result<(), String> {
    match provider {
        ProviderKind::Claude => {
            claude::delete_account(&account_id)
                .await
                .map_err(|e| format!("{e:#}"))?;
            if let Ok(config) = claude::auto::configure(None, None) {
                let _ = app.emit("provider-auto-warmup-changed", &config);
            }
            Ok(())
        }
    }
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
    app: AppHandle,
    provider: ProviderKind,
    account_id: String,
) -> Result<UsageInfo, String> {
    match provider {
        ProviderKind::Claude => {
            let usage = claude::get_usage(&account_id)
                .await
                .map_err(|e| format!("{e:#}"))?;
            #[cfg(desktop)]
            crate::tray::refresh_claude_title(&app, &account_id);
            #[cfg(not(desktop))]
            let _ = app;
            Ok(usage)
        }
    }
}

#[tauri::command]
pub async fn provider_warmup_account(
    provider: ProviderKind,
    account_id: String,
) -> Result<WarmupOutcome, String> {
    match provider {
        ProviderKind::Claude => claude::warmup(&account_id)
            .await
            .map_err(|e| format!("{e:#}")),
    }
}

/// Read or change auto warm-up of a provider. `None` leaves a value as it is.
#[tauri::command]
pub async fn provider_auto_warmup(
    app: AppHandle,
    provider: ProviderKind,
    enabled_all: Option<bool>,
    account_ids: Option<Vec<String>>,
) -> Result<ProviderAutoWarmup, String> {
    let is_change = enabled_all.is_some() || account_ids.is_some();
    let config = match provider {
        ProviderKind::Claude => claude::auto::configure(enabled_all, account_ids),
    }
    .map_err(|e| format!("{e:#}"))?;
    if is_change {
        // The main window and the tray both show it.
        let _ = app.emit("provider-auto-warmup-changed", &config);
    }
    Ok(config)
}

#[tauri::command]
pub async fn provider_warmup_all_accounts(
    provider: ProviderKind,
) -> Result<ProviderWarmupSummary, String> {
    let store = load_provider_accounts(provider).map_err(|e| e.to_string())?;
    let total_accounts = store.accounts.len();
    if total_accounts == 0 {
        return Ok(ProviderWarmupSummary {
            summary: WarmupSummary {
                total_accounts: 0,
                warmed_accounts: 0,
                failed_account_ids: Vec::new(),
            },
            unconfirmed_accounts: 0,
            skipped_accounts: 0,
        });
    }

    let concurrency = total_accounts.min(6).max(1);
    let results: Vec<(String, Result<WarmupOutcome, String>)> = stream::iter(store.accounts)
        .map(|account| async move {
            let id = account.id.clone();
            let res = match provider {
                ProviderKind::Claude => claude::warmup(&account.id)
                    .await
                    .map_err(|e| format!("{e:#}")),
            };
            (id, res)
        })
        .buffer_unordered(concurrency)
        .collect()
        .await;

    let mut warmed_accounts = 0usize;
    let mut unconfirmed_accounts = 0usize;
    let mut skipped_accounts = 0usize;
    let mut failed_account_ids = Vec::new();
    for (id, res) in results {
        match res {
            Ok(WarmupOutcome::AlreadyOpen | WarmupOutcome::WeeklyLimit) => skipped_accounts += 1,
            Ok(outcome) => {
                warmed_accounts += 1;
                unconfirmed_accounts += usize::from(outcome == WarmupOutcome::Unconfirmed);
            }
            Err(error) if error.contains(claude::NO_CLAUDE_CODE) => skipped_accounts += 1,
            Err(_) => failed_account_ids.push(id),
        }
    }

    Ok(ProviderWarmupSummary {
        summary: WarmupSummary {
            total_accounts,
            warmed_accounts,
            failed_account_ids,
        },
        unconfirmed_accounts,
        skipped_accounts,
    })
}

#[tauri::command]
pub async fn provider_check_processes(
    provider: ProviderKind,
) -> Result<ProviderProcessInfo, String> {
    tokio::task::spawn_blocking(move || match provider {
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
        ProviderKind::Claude => claude::kill_processes(force),
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn provider_open_app(
    provider: ProviderKind,
    is_intact_required: bool,
) -> Result<(), String> {
    match provider {
        ProviderKind::Claude => claude::open_app(is_intact_required)
            .await
            .map_err(|e| format!("{e:#}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_app_that_is_alone_with_accounts_decides_the_tab() {
        let _home = crate::auth::test_support::TestHome::new();
        assert_eq!(get_only_app_tab(None), None);
        assert_eq!(get_only_app_tab(Some(true)), Some("antigravity"));

        let dir = crate::auth::get_config_dir().unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        let claude = r#"{"version":1,"accounts":[{"id":"0b0f1a52-6a43-4c5c-9b0e-3f0a5f1c2d3e",
            "provider":"claude","name":"a","email":null,"plan_type":null,
            "credentials":{"type":"claude","account_uuid":"a","organization_uuid":"o"},
            "created_at":"2026-12-13T18:00:00Z","last_used_at":null}]}"#;
        let store = dir.join("claude_accounts.json");
        std::fs::write(&store, claude).unwrap();
        assert_eq!(get_only_app_tab(Some(true)), Some("claude"));

        crate::auth::add_account(crate::types::StoredAccount::new_api_key(
            "b".to_string(),
            "key".to_string(),
        ))
        .unwrap();
        assert_eq!(get_only_app_tab(Some(true)), None);
        std::fs::remove_file(store).unwrap();
        assert_eq!(get_only_app_tab(Some(true)), Some("codex"));
    }
}
