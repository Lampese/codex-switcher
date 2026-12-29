//! OAuth login Tauri commands

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::oneshot;

use crate::auth::oauth_server::{start_oauth_login, wait_for_oauth_login, OAuthLoginResult};
use crate::auth::{
    acquire_auth_operation_lock, load_accounts, mutate_accounts_with_auth, read_current_auth,
    switch_to_account,
};
use crate::types::{
    parse_chatgpt_id_token_claims, AccountInfo, AuthData, AuthDotJson, OAuthLoginInfo,
    StoredAccount,
};

struct PendingOAuth {
    rx: Option<oneshot::Receiver<anyhow::Result<OAuthLoginResult>>>,
    cancelled: Arc<AtomicBool>,
    reauth_account_id: Option<String>,
}

static OAUTH_START_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static PENDING_OAUTH: Mutex<Option<PendingOAuth>> = Mutex::new(None);

/// Start an add-account or targeted re-login flow.
#[tauri::command]
pub async fn start_login(
    account_name: String,
    reauth_account_id: Option<String>,
) -> Result<OAuthLoginInfo, String> {
    let _start_guard = OAUTH_START_LOCK.lock().await;
    if let Some(id) = &reauth_account_id {
        let store = load_accounts().map_err(|e| e.to_string())?;
        let account = store
            .accounts
            .iter()
            .find(|a| &a.id == id)
            .ok_or("Account no longer exists")?;
        if !matches!(account.auth_data, AuthData::ChatGPT { .. }) {
            return Err("Only ChatGPT accounts support re-login".into());
        }
        if store.active_account_id.as_ref() == Some(id) {
            ensure_active_relogin_safe()?;
            ensure_live_auth_is_not_another_login(account)?;
        }
    }

    if let Some(previous) = PENDING_OAUTH.lock().unwrap().take() {
        previous.cancelled.store(true, Ordering::Relaxed);
    }
    let (info, rx, cancelled) = start_oauth_login(account_name.trim().to_string())
        .await
        .map_err(|e| e.to_string())?;
    *PENDING_OAUTH.lock().unwrap() = Some(PendingOAuth {
        rx: Some(rx),
        cancelled,
        reauth_account_id,
    });
    Ok(info)
}

fn ensure_active_relogin_safe() -> Result<(), String> {
    super::process::ensure_no_codex_sessions().map_err(|_| {
        "Close Codex or switch to another account before re-logging in to the active account."
            .into()
    })
}

/// Codex may be signed in to an account Switcher does not know about. Renewing
/// the active account rewrites auth.json, so never replace such a login.
fn ensure_live_auth_is_not_another_login(
    account: &StoredAccount,
) -> Result<Option<AuthDotJson>, String> {
    let live = read_current_auth()
        .map_err(|e| format!("Could not read Codex auth; saved account was not changed: {e}"))?;
    match &live {
        Some(live) if !crate::auth::live_auth_matches_account(account, live) => Err(
            "Codex is signed in to a different account. Switch to another account in Switcher first, then re-login to this one."
                .into(),
        ),
        _ => Ok(live),
    }
}

/// Match both the user and workspace; workspace IDs alone can be shared by a team.
pub(super) fn validate_relogin_identity(
    old: &StoredAccount,
    new: &StoredAccount,
) -> Result<(), String> {
    let (
        AuthData::ChatGPT {
            id_token: old_token,
            account_id: old_id,
            ..
        },
        AuthData::ChatGPT {
            id_token: new_token,
            account_id: new_id,
            ..
        },
    ) = (&old.auth_data, &new.auth_data)
    else {
        return Err("Only ChatGPT accounts support re-login".into());
    };
    let old_claims = parse_chatgpt_id_token_claims(old_token);
    let new_claims = parse_chatgpt_id_token_claims(new_token);
    let workspace = |claim: Option<String>, stored: &Option<String>| match (claim, stored) {
        (Some(id), Some(other)) if &id != other => None,
        (claim, _) => claim
            .or_else(|| stored.clone())
            .filter(|id| !id.trim().is_empty()),
    };
    let old_workspace = workspace(old_claims.account_id, old_id);
    let new_workspace = workspace(new_claims.account_id, new_id);
    let same_user = match (old_claims.subject.as_deref(), new_claims.subject.as_deref()) {
        (Some(a), Some(b)) => !a.trim().is_empty() && a == b,
        _ => match (
            old_claims.email.as_ref().or(old.email.as_ref()),
            new_claims.email.as_ref().or(new.email.as_ref()),
        ) {
            (Some(a), Some(b)) => !a.trim().is_empty() && a.eq_ignore_ascii_case(b),
            _ => false,
        },
    };
    if !same_user || old_workspace.is_none() || old_workspace != new_workspace {
        return Err("Login does not match this account and workspace. Sign in with the original account and select the same workspace.".into());
    }
    Ok(())
}

fn save_relogin(id: &str, new: StoredAccount) -> Result<StoredAccount, String> {
    save_relogin_with_check(id, new, ensure_active_relogin_safe)
}

fn save_relogin_with_check(
    id: &str,
    new: StoredAccount,
    check_active: impl FnOnce() -> Result<(), String>,
) -> Result<StoredAccount, String> {
    save_checked(id, new, None, check_active)
}

pub(super) fn replace_confirmed(
    previous: &StoredAccount,
    new: StoredAccount,
) -> Result<StoredAccount, String> {
    save_checked(
        &previous.id,
        new,
        Some(previous),
        ensure_active_relogin_safe,
    )
}

fn save_checked(
    id: &str,
    new: StoredAccount,
    expected: Option<&StoredAccount>,
    check_active: impl FnOnce() -> Result<(), String>,
) -> Result<StoredAccount, String> {
    let mut live_auth_updated = false;
    mutate_accounts_with_auth(|store| {
        let active = store.active_account_id.as_deref() == Some(id);
        let account = store
            .accounts
            .iter_mut()
            .find(|a| a.id == id)
            .ok_or_else(|| anyhow::anyhow!("Account no longer exists"))?;
        if let Some(expected) = expected {
            anyhow::ensure!(account.name == expected.name && account.auth_data == expected.auth_data,
                "The saved account changed. Add the account again.");
        }
        validate_relogin_identity(account, &new).map_err(anyhow::Error::msg)?;
        let before = if active {
            check_active().map_err(anyhow::Error::msg)?;
            ensure_live_auth_is_not_another_login(account).map_err(anyhow::Error::msg)?
        } else {
            None
        };
        account.auth_data = new.auth_data;
        account.email = new.email;
        account.plan_type = new.plan_type;
        account.subscription_expires_at = new.subscription_expires_at;
        Ok((account.clone(), active, before))
    }, |(account, active, before)| {
        if *active {
            anyhow::ensure!(read_current_auth()? == *before, "Codex login changed during re-login");
            switch_to_account(account).map_err(|e| {
                anyhow::anyhow!("Could not update Codex auth; saved account was not changed: {e}")
            })?;
            live_auth_updated = true;
        }
        Ok(())
    })
    .map(|(account, _, _)| account)
    .map_err(|e| {
        if live_auth_updated {
            format!("Codex login renewed, but saving the account failed: {e}. Refresh usage to sync it again.")
        } else {
            e.to_string()
        }
    })
}

/// Keep cancellation reachable while awaiting the browser and the auth lock.
#[tauri::command]
pub async fn complete_login() -> Result<super::AccountAddition, String> {
    complete_login_queued(&tokio::sync::Mutex::new(())).await
}

/// Take `queue` only for saving, never while waiting for the browser.
pub(crate) async fn complete_login_queued(
    queue: &tokio::sync::Mutex<()>,
) -> Result<super::AccountAddition, String> {
    let (rx, cancelled, reauth_account_id) = {
        let mut pending = PENDING_OAUTH.lock().unwrap();
        let pending = pending.as_mut().ok_or("No pending OAuth login")?;
        (
            pending
                .rx
                .take()
                .ok_or("OAuth login is already being completed")?,
            pending.cancelled.clone(),
            pending.reauth_account_id.clone(),
        )
    };
    let result = async {
        let account = wait_for_oauth_login(rx).await.map_err(|e| e.to_string())?;
        let _queued = queue.lock().await;
        // Cancellation while queued must not wait for another process's refresh
        // or touch the filesystem. Check again after acquiring the auth lock.
        if cancelled.load(Ordering::Relaxed) {
            return Err("OAuth login cancelled".into());
        }
        let _auth_guard = acquire_auth_operation_lock()
            .await
            .map_err(|e| e.to_string())?;
        if cancelled.load(Ordering::Relaxed) {
            return Err("OAuth login cancelled".into());
        }
        let stored = if let Some(id) = reauth_account_id {
            save_relogin(&id, account)?
        } else {
            return super::replacement::add_or_confirm(account, false);
        };
        let store = load_accounts().map_err(|e| e.to_string())?;
        Ok(super::AccountAddition::Saved(AccountInfo::from_stored(
            &stored,
            store.active_account_id.as_deref(),
        )))
    }
    .await;
    let mut pending = PENDING_OAUTH.lock().unwrap();
    if pending
        .as_ref()
        .is_some_and(|p| Arc::ptr_eq(&p.cancelled, &cancelled))
    {
        pending.take();
    }
    result
}

#[tauri::command]
pub async fn cancel_login() -> Result<(), String> {
    let _start_guard = OAUTH_START_LOCK.lock().await;
    if let Some(pending) = PENDING_OAUTH.lock().unwrap().take() {
        pending.cancelled.store(true, Ordering::Relaxed);
    }
    Ok(())
}

#[cfg(test)]
#[path = "oauth_tests.rs"]
mod tests;
