//! ChatGPT OAuth token refresh helpers

use anyhow::{Context, Result};
use base64::Engine;
use chrono::Utc;
use tokio::time::{sleep, Duration};

use super::{
    acquire_auth_operation_lock, mutate_accounts, read_current_auth, switch_to_account,
    sync_active_account_tokens,
};
use crate::types::{
    parse_chatgpt_id_token_claims, AccountsStore, AuthData, AuthDotJson, StoredAccount,
};

const DEFAULT_ISSUER: &str = "https://auth.openai.com";
const CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
const EXPIRY_SKEW_SECONDS: i64 = 60;

#[derive(Debug, serde::Deserialize)]
struct RefreshTokenResponse {
    #[serde(default)]
    id_token: Option<String>,
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
}

#[derive(Debug)]
struct TokenRefreshUpdate {
    id_token: String,
    access_token: String,
    refresh_token: String,
    id_token_error: Option<anyhow::Error>,
}

/// Ensure the account has non-expired ChatGPT OAuth tokens.
/// Returns an updated account when a refresh was performed.
pub async fn ensure_chatgpt_tokens_fresh(account: &StoredAccount) -> Result<StoredAccount> {
    if !chatgpt_tokens_need_refresh(account) {
        return Ok(account.clone());
    }

    let _auth_guard = acquire_auth_operation_lock().await?;
    ensure_chatgpt_tokens_fresh_locked(account).await
}

/// Ensure ChatGPT OAuth tokens are fresh while holding the shared auth lock.
pub(crate) async fn ensure_chatgpt_tokens_fresh_locked(
    account: &StoredAccount,
) -> Result<StoredAccount> {
    if matches!(account.auth_data, AuthData::ApiKey { .. }) {
        return Ok(account.clone());
    }

    refresh_chatgpt_tokens_locked(account, false).await
}

/// The caller just saw a 401 for this exact account snapshot.
pub async fn refresh_chatgpt_tokens(account: &StoredAccount) -> Result<StoredAccount> {
    if matches!(account.auth_data, AuthData::ApiKey { .. }) {
        return Ok(account.clone());
    }

    let _auth_guard = acquire_auth_operation_lock().await?;
    refresh_chatgpt_tokens_locked(account, true).await
}

async fn refresh_chatgpt_tokens_locked(
    account: &StoredAccount,
    rejected: bool,
) -> Result<StoredAccount> {
    let (current, is_active, live_before) = load_account_reconciling_live_auth(&account.id)?;

    // Another client may have already exchanged this single-use token. A 401
    // for an older access token is not a rejection of the new one.
    if rejected {
        if current.auth_data != account.auth_data {
            return Ok(current);
        }
    } else if !chatgpt_tokens_need_refresh(&current) {
        return Ok(current);
    }

    if is_active && crate::commands::process::ensure_codex_not_running().is_err() {
        return Ok(current);
    }

    let (current_id_token, current_refresh_token) = match &current.auth_data {
        AuthData::ChatGPT {
            id_token,
            refresh_token,
            ..
        } => (id_token.clone(), refresh_token.clone()),
        AuthData::ApiKey { .. } => return Ok(current),
    };

    if current_refresh_token.is_empty() {
        anyhow::bail!("{SIGN_IN_EXPIRED}Missing refresh token");
    }

    let refreshed = refresh_tokens_with_refresh_token(&current_refresh_token).await?;
    let next = merge_refresh_response(
        current_id_token,
        current_refresh_token,
        refreshed,
        Utc::now().timestamp(),
    );

    persist_refresh(&current, live_before, next)
}

fn persist_refresh(
    current: &StoredAccount,
    live_before: Option<AuthDotJson>,
    next: TokenRefreshUpdate,
) -> Result<StoredAccount> {
    // The old refresh token may already be invalid. Commit the replacement
    // before reporting a bad ID token or trying to sync the live login.
    let claims = parse_chatgpt_id_token_claims(&next.id_token);
    let updated = mutate_accounts(|store| {
        let account = store
            .accounts
            .iter_mut()
            .find(|account| account.id == current.id)
            .context("Account no longer exists")?;
        anyhow::ensure!(
            account.auth_data == current.auth_data,
            "Credentials changed during refresh. Please retry."
        );
        let AuthData::ChatGPT { account_id, .. } = &current.auth_data else {
            anyhow::bail!("Cannot refresh an API key account");
        };
        account.auth_data = AuthData::ChatGPT {
            id_token: next.id_token,
            access_token: next.access_token,
            refresh_token: next.refresh_token,
            account_id: claims.account_id.or_else(|| account_id.clone()),
        };
        if let Some(email) = claims.email {
            account.email = Some(email);
        }
        if let Some(plan) = claims.plan_type {
            account.plan_type = Some(plan);
        }
        if let Some(expiry) = claims.subscription_expires_at {
            account.subscription_expires_at = Some(expiry);
        }
        Ok(account.clone())
    })?;
    let mut error = next.id_token_error;
    if let Some(before) = live_before {
        mutate_accounts(|store| {
            // Recheck after the request. Codex itself does not hold our locks.
            if store.active_account_id.as_ref() != Some(&current.id) {
                return Ok(());
            }
            let sync = || -> Result<()> {
                anyhow::ensure!(
                    read_current_auth()?.as_ref() == Some(&before),
                    "Codex login changed during refresh"
                );
                switch_to_account(&updated)
            };
            if error.is_none() {
                error = sync().err();
            }
            if error.is_some() {
                // Otherwise the next reconciliation could overwrite the
                // rotated token with the stale one that is still on disk.
                store.active_account_id = None;
            }
            Ok(())
        })?;
    }
    if let Some(error) = error {
        anyhow::bail!("Refreshed credentials saved. Switch to the account again: {error}");
    }
    Ok(updated)
}

fn reconcile_active_account_from_auth(
    store: &mut AccountsStore,
    account_id: &str,
    auth: &AuthDotJson,
) -> bool {
    if store.active_account_id.as_deref() != Some(account_id) {
        return false;
    }

    sync_active_account_tokens(store, auth)
}

fn load_account_reconciling_live_auth(
    account_id: &str,
) -> Result<(StoredAccount, bool, Option<AuthDotJson>)> {
    mutate_accounts(|store| {
        let index = store
            .accounts
            .iter()
            .position(|a| a.id == account_id)
            .context("Account not found")?;
        let is_active = store.active_account_id.as_deref() == Some(account_id);
        let live = if is_active {
            read_current_auth()?
                .filter(|auth| super::live_auth_matches_account(&store.accounts[index], auth))
        } else {
            None
        };
        if let Some(auth) = &live {
            reconcile_active_account_from_auth(store, account_id, auth);
        }
        Ok((store.accounts[index].clone(), is_active, live))
    })
}

/// Build a new ChatGPT account from a refresh token.
/// This is used by slim import to recreate full credentials.
pub async fn create_chatgpt_account_from_refresh_token(
    account_name: String,
    refresh_token: String,
) -> Result<StoredAccount> {
    if refresh_token.trim().is_empty() {
        anyhow::bail!("Missing refresh token for account {account_name}");
    }

    let refreshed = refresh_tokens_with_refresh_token(&refresh_token).await?;
    let id_token = refreshed
        .id_token
        .context("Refresh response did not include id_token")?;
    let next_refresh_token = refreshed.refresh_token.unwrap_or(refresh_token);
    let claims = parse_chatgpt_id_token_claims(&id_token);

    Ok(StoredAccount::new_chatgpt(
        account_name,
        claims.email,
        claims.plan_type,
        claims.subscription_expires_at,
        id_token,
        refreshed.access_token,
        next_refresh_token,
        claims.account_id,
    ))
}

fn chatgpt_tokens_need_refresh(account: &StoredAccount) -> bool {
    match &account.auth_data {
        AuthData::ApiKey { .. } => false,
        AuthData::ChatGPT {
            id_token,
            access_token,
            ..
        } => chatgpt_tokens_need_refresh_at(id_token, access_token, Utc::now().timestamp()),
    }
}

fn chatgpt_tokens_need_refresh_at(_id_token: &str, access_token: &str, now: i64) -> bool {
    // Codex refreshes based on access-token expiration. An older ID token
    // does not require rotating a still-usable single-use refresh token.
    token_expired_or_near_expiry_at(access_token, now)
}

fn id_token_needs_refresh_at(token: &str, now: i64) -> bool {
    match parse_jwt_exp(token) {
        Some(expiry) => expiry <= now + EXPIRY_SKEW_SECONDS,
        None => true,
    }
}

fn token_expired_or_near_expiry_at(token: &str, now: i64) -> bool {
    match parse_jwt_exp(token) {
        Some(expiry) => expiry <= now + EXPIRY_SKEW_SECONDS,
        None => false,
    }
}

fn resolve_refreshed_id_token(
    current_id_token: String,
    refreshed_id_token: Option<String>,
    now: i64,
) -> Result<String> {
    match refreshed_id_token {
        Some(id_token) if id_token_needs_refresh_at(&id_token, now) => {
            anyhow::bail!("Token refresh returned an invalid or expired id_token")
        }
        Some(id_token) => Ok(id_token),
        // OAuth can return a new access token without replacing the ID token.
        // The existing claims can still identify the selected workspace.
        None => Ok(current_id_token),
    }
}

fn merge_refresh_response(
    current_id_token: String,
    current_refresh_token: String,
    refreshed: RefreshTokenResponse,
    now: i64,
) -> TokenRefreshUpdate {
    let (id_token, id_token_error) =
        match resolve_refreshed_id_token(current_id_token.clone(), refreshed.id_token, now) {
            Ok(id_token) => (id_token, None),
            Err(error) => (current_id_token, Some(error)),
        };

    TokenRefreshUpdate {
        id_token,
        access_token: refreshed.access_token,
        refresh_token: refreshed.refresh_token.unwrap_or(current_refresh_token),
        id_token_error,
    }
}

fn parse_jwt_exp(token: &str) -> Option<i64> {
    let parts: Vec<&str> = token.split('.').collect();
    if parts.len() != 3 {
        return None;
    }

    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(parts[1])
        .ok()?;
    let json: serde_json::Value = serde_json::from_slice(&payload).ok()?;
    json.get("exp").and_then(|v| v.as_i64())
}

pub(crate) const SIGN_IN_EXPIRED: &str = "Sign-in expired: ";

// Only failures of the token exchange identify a rejected refresh token.
// Never pass an upstream response body (which may contain secrets) to the UI.
fn refresh_error(status: reqwest::StatusCode, body: &str) -> String {
    let rejected = status == reqwest::StatusCode::UNAUTHORIZED
        || (status == reqwest::StatusCode::BAD_REQUEST && {
            let payload = serde_json::from_str::<serde_json::Value>(body).unwrap_or_default();
            let code = payload["error"]["code"]
                .as_str()
                .or_else(|| payload["error"].as_str());
            matches!(
                code,
                Some(
                    "invalid_grant"
                        | "refresh_token_expired"
                        | "refresh_token_invalidated"
                        | "refresh_token_reused"
                        | "refresh_token_revoked"
                )
            )
        });
    let prefix = if rejected { SIGN_IN_EXPIRED } else { "" };
    format!("{prefix}Token refresh failed: {status}")
}

async fn refresh_tokens_with_refresh_token(refresh_token: &str) -> Result<RefreshTokenResponse> {
    let client = reqwest::Client::new();
    let body = format!(
        "grant_type=refresh_token&refresh_token={}&client_id={}",
        urlencoding::encode(refresh_token),
        urlencoding::encode(CLIENT_ID),
    );

    let mut last_send_error = None;
    let mut response = None;

    for attempt in 1..=3u8 {
        match client
            .post(format!("{DEFAULT_ISSUER}/oauth/token"))
            .timeout(Duration::from_secs(10))
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(body.clone())
            .send()
            .await
        {
            Ok(resp) => {
                response = Some(resp);
                break;
            }
            Err(err) => {
                last_send_error = Some(err);
                if attempt < 3 {
                    sleep(Duration::from_millis(250 * u64::from(attempt))).await;
                }
            }
        }
    }

    let response = match response {
        Some(resp) => resp,
        None => {
            let err = last_send_error.context("Failed to send token refresh request")?;
            return Err(err.into());
        }
    };

    if !response.status().is_success() {
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        anyhow::bail!(refresh_error(status, &body));
    }

    response
        .json::<RefreshTokenResponse>()
        .await
        .context("Failed to parse token refresh response")
}

#[cfg(test)]
mod tests {
    #[test]
    fn token_rejections_are_explicit_and_never_include_response_bodies() {
        use reqwest::StatusCode as Status;
        let error = |status, body| super::refresh_error(status, body);
        for (status, body) in [
            (Status::UNAUTHORIZED, "sensitive"),
            (
                Status::BAD_REQUEST,
                r#"{"error":"invalid_grant","hint":"sensitive"}"#,
            ),
            (
                Status::BAD_REQUEST,
                r#"{"error":{"code":"refresh_token_reused"}}"#,
            ),
        ] {
            let message = error(status, body);
            assert!(message.starts_with(super::SIGN_IN_EXPIRED));
            assert!(!message.contains("sensitive"));
        }
        for status in [
            Status::TOO_MANY_REQUESTS,
            Status::INTERNAL_SERVER_ERROR,
            Status::BAD_REQUEST,
        ] {
            let message = error(status, "sensitive invalid_grant");
            assert!(!message.starts_with(super::SIGN_IN_EXPIRED));
            assert!(!message.contains("sensitive"));
        }
    }

    use super::{
        chatgpt_tokens_need_refresh, chatgpt_tokens_need_refresh_at, merge_refresh_response,
        reconcile_active_account_from_auth, resolve_refreshed_id_token, RefreshTokenResponse,
    };
    use crate::types::{AccountsStore, AuthData, AuthDotJson, StoredAccount, TokenData};
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};

    fn jwt_with_exp(exp: i64) -> String {
        let payload = URL_SAFE_NO_PAD.encode(format!(r#"{{"exp":{exp}}}"#));
        format!("header.{payload}.signature")
    }

    fn account_jwt(account_id: &str, exp: i64, signature: &str) -> String {
        let payload = URL_SAFE_NO_PAD.encode(format!(
            r#"{{"exp":{exp},"https://api.openai.com/auth":{{"chatgpt_account_id":"{account_id}"}}}}"#
        ));
        format!("header.{payload}.{signature}")
    }

    #[test]
    fn expired_id_token_does_not_force_refresh_when_access_token_is_valid() {
        let now = 1_800_000_000;
        let id_token = jwt_with_exp(now - 3_600);
        let access_token = jwt_with_exp(now + 3_600);

        assert!(!chatgpt_tokens_need_refresh_at(
            &id_token,
            &access_token,
            now
        ));
    }

    #[test]
    fn refresh_not_required_when_both_tokens_are_valid() {
        let now = 1_800_000_000;
        let id_token = jwt_with_exp(now + 3_600);
        let access_token = jwt_with_exp(now + 3_600);

        assert!(!chatgpt_tokens_need_refresh_at(
            &id_token,
            &access_token,
            now
        ));
    }

    #[test]
    fn refresh_required_when_access_token_expired() {
        let now = 1_800_000_000;
        let id_token = jwt_with_exp(now + 3_600);
        let access_token = jwt_with_exp(now - 3_600);

        assert!(chatgpt_tokens_need_refresh_at(
            &id_token,
            &access_token,
            now
        ));
    }

    #[test]
    fn existing_id_token_is_usable_when_refresh_omits_it() {
        let now = 1_800_000_000;
        let current_id_token = jwt_with_exp(now - 3_600);

        assert_eq!(
            resolve_refreshed_id_token(current_id_token.clone(), None, now).unwrap(),
            current_id_token
        );
    }

    #[test]
    fn valid_id_token_can_be_preserved_when_refresh_response_omits_it() {
        let now = 1_800_000_000;
        let current_id_token = jwt_with_exp(now + 3_600);

        let resolved = resolve_refreshed_id_token(current_id_token.clone(), None, now).unwrap();

        assert_eq!(resolved, current_id_token);
    }

    #[test]
    fn active_account_uses_fresh_tokens_from_live_auth() {
        let now = chrono::Utc::now().timestamp();
        let mut account = StoredAccount::new_chatgpt(
            "Active".into(),
            None,
            None,
            None,
            account_jwt("workspace-a", now - 3_600, "stored"),
            jwt_with_exp(now - 3_600),
            "stored-refresh".into(),
            Some("workspace-a".into()),
        );
        let local_id = account.id.clone();
        let mut store = AccountsStore {
            accounts: vec![account.clone()],
            active_account_id: Some(local_id.clone()),
            ..AccountsStore::default()
        };
        let auth = AuthDotJson {
            openai_api_key: None,
            tokens: Some(TokenData {
                id_token: account_jwt("workspace-a", now + 3_600, "live"),
                access_token: jwt_with_exp(now + 3_600),
                refresh_token: "live-refresh".into(),
                account_id: Some("workspace-a".into()),
            }),
            last_refresh: None,
        };

        assert!(chatgpt_tokens_need_refresh(&account));
        assert!(reconcile_active_account_from_auth(
            &mut store, &local_id, &auth
        ));

        account = store.accounts.remove(0);
        assert!(!chatgpt_tokens_need_refresh(&account));
        let AuthData::ChatGPT { refresh_token, .. } = account.auth_data else {
            panic!("expected ChatGPT account");
        };
        assert_eq!(refresh_token, "live-refresh");
    }

    #[test]
    fn inactive_account_does_not_use_live_auth() {
        let now = chrono::Utc::now().timestamp();
        let account = StoredAccount::new_chatgpt(
            "Inactive".into(),
            None,
            None,
            None,
            account_jwt("workspace-a", now - 3_600, "stored"),
            jwt_with_exp(now - 3_600),
            "stored-refresh".into(),
            Some("workspace-a".into()),
        );
        let local_id = account.id.clone();
        let mut store = AccountsStore {
            accounts: vec![account],
            active_account_id: Some("different-local-account".into()),
            ..AccountsStore::default()
        };
        let auth = AuthDotJson {
            openai_api_key: None,
            tokens: Some(TokenData {
                id_token: account_jwt("workspace-a", now + 3_600, "live"),
                access_token: jwt_with_exp(now + 3_600),
                refresh_token: "live-refresh".into(),
                account_id: Some("workspace-a".into()),
            }),
            last_refresh: None,
        };

        assert!(!reconcile_active_account_from_auth(
            &mut store, &local_id, &auth
        ));
        let AuthData::ChatGPT { refresh_token, .. } = &store.accounts[0].auth_data else {
            panic!("expected ChatGPT account");
        };
        assert_eq!(refresh_token, "stored-refresh");
    }

    #[test]
    fn an_external_login_during_refresh_is_not_overwritten_or_imported_on_retry() {
        use crate::auth::{
            load_accounts, read_current_auth, save_accounts, switch_to_account,
            test_support::TestHome,
        };
        let _home = TestHome::new();
        let stored = StoredAccount::new_chatgpt(
            "A".into(),
            None,
            None,
            None,
            "id".into(),
            "expired".into(),
            "consumed".into(),
            Some("shared".into()),
        );
        save_accounts(&AccountsStore {
            accounts: vec![stored.clone()],
            active_account_id: Some(stored.id.clone()),
            ..Default::default()
        })
        .unwrap();
        switch_to_account(&stored).unwrap();
        let before = read_current_auth().unwrap();
        let other = StoredAccount::new_api_key("B".into(), "external".into());
        switch_to_account(&other).unwrap();
        let changed = read_current_auth().unwrap();

        let next = super::TokenRefreshUpdate {
            id_token: "id".into(),
            access_token: "fresh".into(),
            refresh_token: "rotated".into(),
            id_token_error: None,
        };
        let err = super::persist_refresh(&stored, before, next).unwrap_err();
        assert!(err.to_string().contains("login changed"));
        assert_eq!(read_current_auth().unwrap(), changed);
        assert_eq!(load_accounts().unwrap().active_account_id, None);
        let (saved, _, _) = super::load_account_reconciling_live_auth(&stored.id).unwrap();
        assert!(
            matches!(saved.auth_data, AuthData::ChatGPT {refresh_token, ..} if refresh_token == "rotated")
        );
    }

    #[test]
    fn rotated_refresh_token_is_retained_when_id_token_is_missing() {
        let now = 1_800_000_000;
        let current_id_token = jwt_with_exp(now - 3_600);
        let refreshed = RefreshTokenResponse {
            id_token: None,
            access_token: "new-access".into(),
            refresh_token: Some("rotated-refresh".into()),
        };

        let update = merge_refresh_response(
            current_id_token.clone(),
            "old-refresh".into(),
            refreshed,
            now,
        );

        assert_eq!(update.id_token, current_id_token);
        assert_eq!(update.refresh_token, "rotated-refresh");
        assert!(update.id_token_error.is_none());
    }
}
