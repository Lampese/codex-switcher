//! OAuth login Tauri commands

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::oneshot;

use crate::auth::oauth_server::{start_oauth_login, wait_for_oauth_login, OAuthLoginResult};
use crate::auth::{
    add_account, check_live_auth_replaceable, finish_pending_auth_write, get_codex_auth_file,
    live_auth_generation, live_auth_owner, load_accounts, lock_account_store, read_current_auth,
    save_accounts, stage_auth_write,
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
        let live = read_current_auth().map_err(|e| e.to_string())?;
        if relogin_is_active(&store, id, live.as_ref())? {
            ensure_active_relogin_safe()?;
            ensure_live_auth_is_not_another_login(account, live.as_ref())?;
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
    live: Option<&AuthDotJson>,
) -> Result<(), String> {
    match live {
        Some(live)
            if !crate::auth::live_auth_matches_account(account, live)
                || has_different_subject(account, live) => Err(
            "Codex is signed in to a different account. Switch to another account in Switcher first, then re-login to this one."
                .into(),
        ),
        _ => Ok(()),
    }
}

/// A team can reassign an email, so matching emails do not prove the same user.
fn has_different_subject(account: &StoredAccount, live: &AuthDotJson) -> bool {
    let (AuthData::ChatGPT { id_token, .. }, Some(tokens)) = (&account.auth_data, &live.tokens)
    else {
        return false;
    };
    let subject = |token: &str| {
        parse_chatgpt_id_token_claims(token)
            .subject
            .filter(|subject| !subject.is_empty())
    };
    matches!((subject(id_token), subject(&tokens.id_token)), (Some(a), Some(b)) if a != b)
}

/// Match both the user and workspace; workspace IDs alone can be shared by a team.
fn validate_relogin_identity(old: &StoredAccount, new: &StoredAccount) -> Result<(), String> {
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
    let old_workspace = old_claims.account_id.as_ref().or(old_id.as_ref());
    let new_workspace = new_claims.account_id.as_ref().or(new_id.as_ref());
    let same_user = match (old_claims.subject.as_deref(), new_claims.subject.as_deref()) {
        (Some(a), Some(b)) if !a.is_empty() && !b.is_empty() => a == b,
        _ => match (old.email.as_deref(), new.email.as_deref()) {
            (Some(a), Some(b)) if !a.trim().is_empty() && !b.trim().is_empty() => {
                a.eq_ignore_ascii_case(b)
            }
            _ => false,
        },
    };
    if !same_user || old_workspace.is_none_or(|id| id.is_empty()) || old_workspace != new_workspace
    {
        return Err("Login does not match this account and workspace. Sign in with the original account and select the same workspace.".into());
    }
    Ok(())
}

fn relogin_is_active(
    store: &crate::types::AccountsStore,
    id: &str,
    live: Option<&AuthDotJson>,
) -> Result<bool, String> {
    let selected = store.active_account_id.as_deref() == Some(id);
    let Some(auth) = live else {
        return Ok(selected);
    };
    let owns_login = live_auth_owner(store, auth)
        .map_err(|_| "Codex is signed in to a different account or the login is ambiguous")?
        .is_some_and(|a| a.id == id);
    if selected && !owns_login {
        return Err("Codex is signed in to a different account".into());
    }
    Ok(owns_login)
}

fn save_relogin(id: &str, new: StoredAccount) -> Result<StoredAccount, String> {
    save_relogin_with_check(id, new, ensure_active_relogin_safe)
}

fn save_relogin_with_check(
    id: &str,
    new: StoredAccount,
    check_active: impl FnOnce() -> Result<(), String>,
) -> Result<StoredAccount, String> {
    let mut store = load_accounts().map_err(|e| e.to_string())?;
    if store.pending_auth_write.is_some() {
        return Err("Finish the pending account change before re-logging in".into());
    }
    let live = read_current_auth()
        .map_err(|e| format!("Could not read Codex auth; saved account was not changed: {e}"))?;
    let active = relogin_is_active(&store, id, live.as_ref())?;
    let account = store
        .accounts
        .iter_mut()
        .find(|a| a.id == id)
        .ok_or("Account no longer exists")?;
    validate_relogin_identity(account, &new)?;
    if active {
        check_active()?;
        ensure_live_auth_is_not_another_login(account, live.as_ref())?;
    }
    account.codex_login = new.codex_login;
    account.codex_auth_mode = new.codex_auth_mode;
    account.auth_last_refresh = new.auth_last_refresh;
    account.auth_data = new.auth_data;
    account.email = new.email;
    account.plan_type = new.plan_type;
    account.subscription_expires_at = new.subscription_expires_at;
    let updated = account.clone();
    if active {
        let path = get_codex_auth_file().map_err(|e| e.to_string())?;
        check_live_auth_replaceable(&path, live.as_ref()).map_err(|e| format!("{e:#}"))?;
        let generation = live_auth_generation(live.as_ref()).map_err(|e| e.to_string())?;
        stage_auth_write(&mut store, id, &path, generation, true).map_err(|e| e.to_string())?;
        finish_pending_auth_write(&mut store).map_err(|e| format!("{e:#}"))?;
    } else {
        save_accounts(&store).map_err(|e| e.to_string())?;
    }
    Ok(updated)
}

/// Keep cancellation reachable while awaiting the browser and the auth lock.
#[tauri::command]
pub async fn complete_login() -> Result<AccountInfo, String> {
    complete_login_queued(&tokio::sync::Mutex::new(())).await
}

/// Take `queue` only for saving, never while waiting for the browser.
pub(crate) async fn complete_login_queued(
    queue: &tokio::sync::Mutex<()>,
) -> Result<AccountInfo, String> {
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
        if cancelled.load(Ordering::Relaxed) {
            return Err("OAuth login cancelled".into());
        }
        let _auth_guard = lock_account_store().await.map_err(|e| e.to_string())?;
        if cancelled.load(Ordering::Relaxed) {
            return Err("OAuth login cancelled".into());
        }
        let stored = if let Some(id) = reauth_account_id {
            save_relogin(&id, account)?
        } else {
            add_account(account).map_err(|e| e.to_string())?
        };
        let store = load_accounts().map_err(|e| e.to_string())?;
        Ok(AccountInfo::from_stored(
            &stored,
            store.active_account_id.as_deref(),
        ))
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
