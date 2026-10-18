//! ChatGPT OAuth token refresh helpers

use anyhow::{Context, Result};
use chrono::Utc;
use std::time::Duration;

use super::{
    account_refresh_fingerprint, adopt_live_tokens, ensure_auth_consumers_stopped,
    finish_pending_auth_write, live_auth_generation, live_auth_matches_account,
    live_generation_unresolved, load_accounts, lock_account_store, read_current_auth,
    reconcile_saved_account, refresh_fingerprint, save_accounts, stage_auth_write,
};
use crate::types::{
    jwt_timestamp, parse_chatgpt_id_token_claims, AccountsStore, AuthData, RefreshAttempt,
    StoredAccount,
};

const DEFAULT_ISSUER: &str = "https://auth.openai.com";
const CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
const EXPIRY_SKEW_SECONDS: i64 = 60;

#[derive(serde::Deserialize)]
struct RefreshTokenResponse {
    #[serde(default)]
    id_token: Option<String>,
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
}

struct TokenRefreshUpdate {
    id_token: String,
    access_token: String,
    refresh_token: String,
    id_token_error: Option<anyhow::Error>,
}

pub(crate) fn check_refresh_attempt(store: &AccountsStore, account: &StoredAccount) -> Result<()> {
    if let Some(attempt) = account_refresh_fingerprint(account)
        .and_then(|fingerprint| store.refresh_attempts.get(&fingerprint))
    {
        return Err(refresh_attempt_error(*attempt));
    }
    Ok(())
}

fn refresh_attempt_error(attempt: RefreshAttempt) -> anyhow::Error {
    match attempt {
        RefreshAttempt::Uncertain => anyhow::anyhow!(
            "Refresh outcome is uncertain. Switcher paused retries for this saved login"
        ),
        RefreshAttempt::Superseded => {
            anyhow::anyhow!("Saved refresh_token_superseded. Sign in again in Switcher")
        }
        RefreshAttempt::Reused => anyhow::anyhow!("Token refresh failed: refresh_token_reused"),
        RefreshAttempt::Expired => anyhow::anyhow!("Token refresh failed: refresh_token_expired"),
        RefreshAttempt::Invalidated => {
            anyhow::anyhow!("Token refresh failed: refresh_token_invalidated")
        }
        RefreshAttempt::InvalidGrant => anyhow::anyhow!("Token refresh failed: invalid_grant"),
    }
}

/// Read usable access credentials for polling. This path cannot write or refresh.
pub(crate) fn account_for_passive_access(account: &StoredAccount) -> Result<StoredAccount> {
    let store = load_accounts()?;
    let mut current = store
        .accounts
        .iter()
        .find(|candidate| candidate.id == account.id)
        .context("Account not found")?
        .clone();
    if matches!(current.auth_data, AuthData::ApiKey { .. }) {
        return Ok(current);
    }
    if store.pending_auth_write.as_ref().is_some_and(|pending| {
        pending.account_id == current.id || store.active_account_id.as_deref() == Some(&current.id)
    }) {
        anyhow::bail!(
            "Codex credential update is pending. Switch to the account again to finish it"
        );
    }
    if let Some(live) = read_current_auth()? {
        if live_auth_matches_account(&current, &live) {
            let adopted = adopt_live_tokens(&mut current, &live, |fingerprint| {
                store.refresh_attempts.contains_key(fingerprint)
            });
            anyhow::ensure!(
                adopted || !live_generation_unresolved(&store, &current, &live)?,
                "Switcher could not determine which Codex credentials are current"
            );
        } else if store.active_account_id.as_deref() == Some(&current.id) {
            anyhow::bail!("Codex is signed in as a different account. Select this account to restore its credentials");
        }
    }
    check_refresh_attempt(&store, &current)?;
    if access_has_expired(&current) {
        anyhow::bail!("Access token expired. Select this account or renew its Codex sign-in before polling again");
    }
    Ok(current)
}

/// Refresh only for an explicit operation, when the access token needs renewal.
pub async fn ensure_chatgpt_tokens_fresh(account: &StoredAccount) -> Result<StoredAccount> {
    if matches!(account.auth_data, AuthData::ApiKey { .. }) {
        return Ok(account.clone());
    }
    let _guard = lock_account_store().await?;
    ensure_chatgpt_tokens_fresh_locked(&account.id, true).await
}

/// The caller holds the Switcher store lock throughout.
pub(crate) async fn ensure_chatgpt_tokens_fresh_locked(
    account_id: &str,
    allow_refresh: bool,
) -> Result<StoredAccount> {
    let (store, account) = load_account_reconciling_live_auth(account_id)?;
    check_refresh_attempt(&store, &account)?;
    if !allow_refresh {
        anyhow::ensure!(
            !access_has_expired(&account),
            "Access token expired. Select the account manually to renew it"
        );
    } else if chatgpt_tokens_need_refresh(&account) {
        return refresh_chatgpt_tokens_locked(store, account, DEFAULT_ISSUER).await;
    }
    Ok(account)
}

/// Renew after an explicit operation's access token was rejected.
pub async fn refresh_chatgpt_tokens(account: &StoredAccount) -> Result<StoredAccount> {
    if matches!(account.auth_data, AuthData::ApiKey { .. }) {
        return Ok(account.clone());
    }
    let _guard = lock_account_store().await?;
    let (store, current) = load_account_reconciling_live_auth(&account.id)?;
    check_refresh_attempt(&store, &current)?;
    let exchanged = match (&account.auth_data, &current.auth_data) {
        (
            AuthData::ChatGPT {
                access_token: used, ..
            },
            AuthData::ChatGPT { access_token, .. },
        ) => used != access_token && !chatgpt_tokens_need_refresh(&current),
        _ => false,
    };
    if exchanged {
        return Ok(current);
    }
    refresh_chatgpt_tokens_locked(store, current, DEFAULT_ISSUER).await
}

async fn refresh_chatgpt_tokens_locked(
    mut store: AccountsStore,
    mut current: StoredAccount,
    issuer: &str,
) -> Result<StoredAccount> {
    let index = store
        .accounts
        .iter()
        .position(|account| account.id == current.id)
        .context("Account not found")?;
    let live = read_current_auth()?;
    let was_used = super::account_auth_generation(&current)?;
    current = reconcile_saved_account(&mut store, &current.id, live.as_ref())?;
    check_refresh_attempt(&store, &current)?;
    if was_used != super::account_auth_generation(&current)?
        && !chatgpt_tokens_need_refresh(&current)
    {
        return Ok(current);
    }

    let matches_live = live
        .as_ref()
        .is_some_and(|auth| live_auth_matches_account(&current, auth));
    let recorded_active = store.active_account_id.as_deref() == Some(&current.id);
    if recorded_active && live.is_some() && !matches_live {
        anyhow::bail!("Codex is signed in as a different account. Switch to this saved account before refreshing it");
    }
    let updates_live = matches_live || recorded_active;
    if updates_live {
        ensure_auth_consumers_stopped()?;
    }
    let AuthData::ChatGPT {
        id_token,
        refresh_token,
        account_id,
        ..
    } = &current.auth_data
    else {
        return Ok(current);
    };
    let fingerprint = refresh_fingerprint(refresh_token);
    if !updates_live
        && live
            .as_ref()
            .and_then(|auth| auth.tokens.as_ref())
            .is_some_and(|tokens| refresh_fingerprint(&tokens.refresh_token) == fingerprint)
    {
        anyhow::bail!("Codex already holds this refresh credential. Switch to it before renewing the saved login");
    }
    if store.accounts.iter().any(|other| {
        other.id != current.id && account_refresh_fingerprint(other).as_ref() == Some(&fingerprint)
    }) {
        anyhow::bail!("This refresh credential is present in more than one saved account. Remove the duplicate before renewing");
    }

    let previous_generation = live_auth_generation(live.as_ref())?;
    anyhow::ensure!(
        live_auth_generation(read_current_auth()?.as_ref())? == previous_generation,
        "Codex credentials changed before the refresh. Review the active account and retry"
    );
    let refreshed = submit_refresh(&mut store, refresh_token, issuer).await?;
    let now = Utc::now();
    let next = merge_refresh_response(
        id_token.clone(),
        refresh_token.clone(),
        refreshed,
        now.timestamp(),
    );
    let claims = parse_chatgpt_id_token_claims(&next.id_token);
    let next_account_id = claims.account_id.or_else(|| account_id.clone());

    let candidate = crate::types::AuthDotJson {
        openai_api_key: None,
        tokens: Some(crate::types::TokenData {
            id_token: next.id_token.clone(),
            access_token: next.access_token.clone(),
            refresh_token: next.refresh_token.clone(),
            account_id: next_account_id.clone(),
        }),
        last_refresh: Some(now),
    };
    if !live_auth_matches_account(&current, &candidate) {
        anyhow::bail!("Refresh response does not match the saved ChatGPT user and workspace. Switcher paused retries");
    }

    current.auth_data = AuthData::ChatGPT {
        id_token: next.id_token,
        access_token: next.access_token,
        refresh_token: next.refresh_token,
        account_id: next_account_id,
    };
    current.auth_last_refresh = Some(now);
    if claims.email.is_some() {
        current.email = claims.email;
    }
    if claims.plan_type.is_some() {
        current.plan_type = claims.plan_type;
    }
    if claims.subscription_expires_at.is_some() {
        current.subscription_expires_at = claims.subscription_expires_at;
    }
    finish_refresh_attempt(&mut store, fingerprint, &current);
    store.accounts[index] = current.clone();

    if updates_live {
        stage_auth_write(&mut store, &current.id, previous_generation, false)?;
        finish_pending_auth_write(&mut store)?;
    } else {
        save_accounts(&store)?;
    }
    if let Some(error) = next.id_token_error {
        return Err(error);
    }
    Ok(current)
}

fn load_account_reconciling_live_auth(account_id: &str) -> Result<(AccountsStore, StoredAccount)> {
    let mut store = load_accounts()?;
    if store
        .pending_auth_write
        .as_ref()
        .is_some_and(|pending| pending.activate || pending.account_id != account_id)
    {
        anyhow::bail!(
            "Codex credential update is pending. Select that account manually to finish it"
        );
    }
    finish_pending_auth_write(&mut store)?;
    let live = read_current_auth()?;
    let account = reconcile_saved_account(&mut store, account_id, live.as_ref())?;
    Ok((store, account))
}

/// Slim import consumes a credential just like a regular refresh. Keep
/// the same durable guard until the caller persists the restored account.
pub(crate) async fn create_chatgpt_account_from_refresh_token(
    store: &mut AccountsStore,
    account_name: String,
    refresh_token: String,
) -> Result<StoredAccount> {
    // Other clients can start or change auth while earlier entries await OAuth.
    // Validate every grant at the point it is about to be used.
    check_slim_refresh_available(store, &refresh_token)?;
    let fingerprint = refresh_fingerprint(&refresh_token);
    let refreshed = submit_refresh(store, &refresh_token, DEFAULT_ISSUER).await?;
    let id_token = refreshed
        .id_token
        .context("Refresh response did not include id_token")?;
    let next_refresh_token = refreshed.refresh_token.unwrap_or(refresh_token);
    let claims = parse_chatgpt_id_token_claims(&id_token);
    let mut account = StoredAccount::new_chatgpt(
        account_name,
        claims.email,
        claims.plan_type,
        claims.subscription_expires_at,
        id_token,
        refreshed.access_token,
        next_refresh_token,
        claims.account_id,
    );
    account.auth_last_refresh = Some(Utc::now());
    finish_refresh_attempt(store, fingerprint, &account);
    Ok(account)
}

fn check_slim_refresh_available(store: &AccountsStore, token: &str) -> Result<()> {
    ensure_auth_consumers_stopped()?;
    let live = read_current_auth()?;
    let matches_live = live
        .as_ref()
        .and_then(|auth| auth.tokens.as_ref())
        .is_some_and(|tokens| tokens.refresh_token == token);
    let fingerprint = refresh_fingerprint(token);
    let already_saved = store
        .accounts
        .iter()
        .any(|account| account_refresh_fingerprint(account).as_ref() == Some(&fingerprint));
    anyhow::ensure!(
        !matches_live && !already_saved,
        "Slim import includes a refresh credential already present locally"
    );
    check_refresh_token_available(store, token)
}

fn finish_refresh_attempt(store: &mut AccountsStore, fingerprint: String, account: &StoredAccount) {
    if account_refresh_fingerprint(account).as_ref() == Some(&fingerprint) {
        store.refresh_attempts.remove(&fingerprint);
    } else {
        store
            .refresh_attempts
            .insert(fingerprint, RefreshAttempt::Superseded);
    }
}

pub(crate) fn check_refresh_token_available(store: &AccountsStore, token: &str) -> Result<()> {
    if token.trim().is_empty() {
        anyhow::bail!("Missing refresh token for account");
    }
    if let Some(attempt) = store.refresh_attempts.get(&refresh_fingerprint(token)) {
        return Err(refresh_attempt_error(*attempt));
    }
    Ok(())
}

async fn submit_refresh(
    store: &mut AccountsStore,
    token: &str,
    issuer: &str,
) -> Result<RefreshTokenResponse> {
    check_refresh_token_available(store, token)?;
    let fingerprint = refresh_fingerprint(token);
    // Save before sending. A dropped response or interrupted process must not
    // allow later calls to resubmit a credential the server may have consumed.
    store
        .refresh_attempts
        .insert(fingerprint.clone(), RefreshAttempt::Uncertain);
    save_accounts(store)?;

    match refresh_tokens_with_refresh_token(token, issuer).await {
        Ok(result) => Ok(result),
        Err(attempt) => {
            if attempt != RefreshAttempt::Uncertain {
                store.refresh_attempts.insert(fingerprint, attempt);
                save_accounts(store)?;
            }
            Err(refresh_attempt_error(attempt))
        }
    }
}

pub(crate) fn access_has_expired(account: &StoredAccount) -> bool {
    match &account.auth_data {
        AuthData::ApiKey { .. } => false,
        AuthData::ChatGPT { access_token, .. } => {
            access_token.is_empty()
                || jwt_timestamp(access_token, "exp")
                    .is_some_and(|expiry| expiry <= Utc::now().timestamp())
        }
    }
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
    access_token.is_empty()
        || jwt_timestamp(access_token, "exp")
            .is_some_and(|expiry| expiry <= now + EXPIRY_SKEW_SECONDS)
}

fn resolve_refreshed_id_token(
    current_id_token: String,
    refreshed_id_token: Option<String>,
    now: i64,
) -> Result<String> {
    match refreshed_id_token {
        Some(id_token)
            if !jwt_timestamp(&id_token, "exp")
                .is_some_and(|expiry| expiry > now + EXPIRY_SKEW_SECONDS) =>
        {
            anyhow::bail!("Token refresh returned an invalid or expired id_token")
        }
        Some(id_token) => Ok(id_token),
        // OAuth can return a new access token without replacing the ID token.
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

async fn refresh_tokens_with_refresh_token(
    token: &str,
    issuer: &str,
) -> std::result::Result<RefreshTokenResponse, RefreshAttempt> {
    let client = reqwest::Client::builder()
        .retry(reqwest::retry::never())
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|_| RefreshAttempt::Uncertain)?;
    let body = format!(
        "grant_type=refresh_token&refresh_token={}&client_id={}",
        urlencoding::encode(token),
        urlencoding::encode(CLIENT_ID),
    );
    let response = client
        .post(format!("{issuer}/oauth/token"))
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(body)
        .send()
        .await
        .map_err(|_| RefreshAttempt::Uncertain)?;

    if !response.status().is_success() {
        if matches!(
            response.status(),
            reqwest::StatusCode::BAD_REQUEST | reqwest::StatusCode::UNAUTHORIZED
        ) {
            if let Ok(body) = response.json::<serde_json::Value>().await {
                let code = body.get("error").and_then(|error| {
                    error
                        .as_str()
                        .or_else(|| error.get("code").and_then(|code| code.as_str()))
                });
                return Err(match code {
                    Some("refresh_token_expired") => RefreshAttempt::Expired,
                    Some("refresh_token_reused") => RefreshAttempt::Reused,
                    Some("refresh_token_invalidated") => RefreshAttempt::Invalidated,
                    Some("invalid_grant") => RefreshAttempt::InvalidGrant,
                    _ => RefreshAttempt::Uncertain,
                });
            }
        }
        return Err(RefreshAttempt::Uncertain);
    }

    let tokens: RefreshTokenResponse = response
        .json()
        .await
        .map_err(|_| RefreshAttempt::Uncertain)?;
    if tokens.access_token.is_empty() || tokens.refresh_token.as_deref() == Some("") {
        return Err(RefreshAttempt::Uncertain);
    }
    Ok(tokens)
}

#[cfg(test)]
mod tests {
    use super::{
        chatgpt_tokens_need_refresh, chatgpt_tokens_need_refresh_at, merge_refresh_response,
        resolve_refreshed_id_token, RefreshTokenResponse,
    };
    use crate::types::{AccountsStore, AuthData, AuthDotJson, StoredAccount, TokenData};
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};

    fn jwt_with_exp(exp: i64) -> String {
        let payload = URL_SAFE_NO_PAD.encode(format!(r#"{{"exp":{exp}}}"#));
        format!("header.{payload}.signature")
    }

    fn account_jwt(account_id: &str, exp: i64, signature: &str) -> String {
        let payload = URL_SAFE_NO_PAD.encode(format!(
            r#"{{"exp":{exp},"sub":"synthetic-user","https://api.openai.com/auth":{{"chatgpt_account_id":"{account_id}"}}}}"#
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
        assert!(crate::auth::sync_active_account_tokens(&mut store, &auth));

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

        assert!(!crate::auth::sync_active_account_tokens(&mut store, &auth));
        let AuthData::ChatGPT { refresh_token, .. } = &store.accounts[0].auth_data else {
            panic!("expected ChatGPT account");
        };
        assert_eq!(refresh_token, "stored-refresh");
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

    #[tokio::test(flavor = "current_thread")]
    async fn dropped_refresh_response_is_never_replayed_after_reloading_the_store() {
        use super::{check_refresh_token_available, load_accounts, submit_refresh};
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
        use tokio::net::TcpListener;
        use tokio::time::{timeout, Duration};

        let _home = crate::auth::test_support::TestHome::new();
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let issuer = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut socket = BufReader::new(socket);
            let mut request_line = String::new();
            socket.read_line(&mut request_line).await.unwrap();
            assert!(request_line.starts_with("POST /oauth/token"));
            let mut length = None;
            loop {
                let mut line = String::new();
                assert_ne!(socket.read_line(&mut line).await.unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = Some(value.trim().parse().unwrap());
                }
            }
            let mut body = vec![0; length.unwrap()];
            socket.read_exact(&mut body).await.unwrap();
            // The server received the entire submission but sends no response.
            drop(socket);
            assert!(timeout(Duration::from_millis(500), listener.accept())
                .await
                .is_err());
        });

        let token = "synthetic-refresh";
        let mut store = load_accounts().unwrap();
        let first = submit_refresh(&mut store, token, &issuer).await;
        assert!(first
            .err()
            .unwrap()
            .to_string()
            .contains("outcome is uncertain"));
        let mut reopened = load_accounts().unwrap();
        assert!(check_refresh_token_available(&reopened, token).is_err());
        let second = submit_refresh(&mut reopened, token, &issuer).await;
        assert!(second
            .err()
            .unwrap()
            .to_string()
            .contains("outcome is uncertain"));
        server.await.unwrap();
    }

    #[test]
    fn passive_reads_use_newer_live_access_without_writing_store() {
        use super::{account_for_passive_access, load_accounts, save_accounts};
        let _home = crate::auth::test_support::TestHome::new();
        let now = chrono::Utc::now().timestamp();
        let old = StoredAccount::new_chatgpt(
            "Test".into(),
            None,
            None,
            None,
            account_jwt("workspace-a", now - 3_600, "old"),
            jwt_with_exp(now - 3_600),
            "fixture-refresh-old".into(),
            Some("workspace-a".into()),
        );
        save_accounts(&AccountsStore {
            active_account_id: Some(old.id.clone()),
            accounts: vec![old.clone()],
            ..AccountsStore::default()
        })
        .unwrap();
        assert!(account_for_passive_access(&old)
            .err()
            .unwrap()
            .to_string()
            .contains("Access token expired"));

        let live = StoredAccount::new_chatgpt(
            "Test".into(),
            None,
            None,
            None,
            account_jwt("workspace-a", now + 3_600, "live"),
            jwt_with_exp(now + 3_600),
            "fixture-refresh-new".into(),
            Some("workspace-a".into()),
        );
        crate::auth::switch_to_account(&live).unwrap();

        let current = account_for_passive_access(&old).unwrap();
        assert!(
            matches!(current.auth_data, AuthData::ChatGPT { refresh_token, .. }
            if refresh_token == "fixture-refresh-new")
        );
        let reopened = load_accounts().unwrap();
        assert!(
            matches!(&reopened.accounts[0].auth_data, AuthData::ChatGPT { refresh_token, .. }
            if refresh_token == "fixture-refresh-old")
        );
        assert!(reopened.refresh_attempts.is_empty());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn revoked_refresh_is_persisted_without_exposing_the_response_body() {
        use super::{check_refresh_token_available, load_accounts, submit_refresh};
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        use tokio::net::TcpListener;

        let _home = crate::auth::test_support::TestHome::new();
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let issuer = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut socket = BufReader::new(socket);
            loop {
                let mut line = String::new();
                assert_ne!(socket.read_line(&mut line).await.unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
            }
            let body = r#"{"error":{"code":"refresh_token_invalidated","message":"synthetic private data"}}"#;
            let response = format!("HTTP/1.1 401 Unauthorized\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            socket
                .get_mut()
                .write_all(response.as_bytes())
                .await
                .unwrap();
            socket.get_mut().shutdown().await.unwrap();
        });
        let mut store = load_accounts().unwrap();
        let token = "synthetic-revoked-refresh";
        let first = submit_refresh(&mut store, token, &issuer)
            .await
            .err()
            .unwrap();
        assert_eq!(
            first.to_string(),
            "Token refresh failed: refresh_token_invalidated"
        );
        let reopened = load_accounts().unwrap();
        assert_eq!(
            check_refresh_token_available(&reopened, token)
                .unwrap_err()
                .to_string(),
            first.to_string()
        );
        server.await.unwrap();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn refresh_uses_newer_live_generation_when_active_pointer_names_another_account() {
        use super::{load_accounts, refresh_chatgpt_tokens_locked, save_accounts};
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        use tokio::net::TcpListener;
        use tokio::time::{timeout, Duration};

        let _home = crate::auth::test_support::TestHome::new();
        let now = chrono::Utc::now().timestamp();
        let old = StoredAccount::new_chatgpt(
            "Test".into(),
            None,
            None,
            None,
            account_jwt("workspace-a", now - 3_600, "old"),
            jwt_with_exp(now - 3_600),
            "fixture-refresh-old".into(),
            Some("workspace-a".into()),
        );
        let newer = StoredAccount::new_chatgpt(
            "Test".into(),
            None,
            None,
            None,
            account_jwt("workspace-a", now + 3_600, "newer"),
            jwt_with_exp(now + 3_600),
            "fixture-refresh-newer".into(),
            Some("workspace-a".into()),
        );
        let unrelated = StoredAccount::new_api_key("Different user".into(), "fixture-other".into());
        let store = AccountsStore {
            active_account_id: Some(unrelated.id.clone()),
            accounts: vec![unrelated.clone(), old.clone()],
            ..AccountsStore::default()
        };
        save_accounts(&store).unwrap();
        crate::auth::switch_to_account(&newer).unwrap();
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let issuer = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let Ok(Ok((socket, _))) = timeout(Duration::from_millis(500), listener.accept()).await
            else {
                return false;
            };
            let mut socket = BufReader::new(socket);
            let mut line = String::new();
            socket.read_line(&mut line).await.unwrap();
            socket
                .get_mut()
                .write_all(
                    b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await
                .unwrap();
            true
        });

        let refreshed = refresh_chatgpt_tokens_locked(store, old, &issuer).await;
        assert!(
            !server.await.unwrap(),
            "the old refresh credential was submitted"
        );
        assert_eq!(
            crate::auth::account_auth_generation(&refreshed.unwrap()).unwrap(),
            crate::auth::account_auth_generation(&newer).unwrap()
        );
        let reopened = load_accounts().unwrap();
        assert_eq!(reopened.active_account_id, Some(unrelated.id));
        assert!(!reopened
            .refresh_attempts
            .contains_key(&super::refresh_fingerprint("fixture-refresh-newer")));
    }

    #[test]
    fn slim_refresh_checks_live_collision_before_each_submission() {
        use super::{check_slim_refresh_available, load_accounts, save_accounts};

        let _home = crate::auth::test_support::TestHome::new();
        let prior = StoredAccount::new_api_key("Already saved".into(), "fixture-prior".into());
        let store = AccountsStore {
            accounts: vec![prior.clone()],
            ..AccountsStore::default()
        };
        save_accounts(&store).unwrap();
        let token = "fixture-later-import";
        check_slim_refresh_available(&store, token).unwrap();

        // Another client takes ownership of the later credential while the
        // preceding import awaits OAuth. The batch-wide precheck is now stale.
        let live = StoredAccount::new_chatgpt(
            "Live".into(),
            None,
            None,
            None,
            "fixture-id".into(),
            "fixture-access".into(),
            token.into(),
            None,
        );
        crate::auth::switch_to_account(&live).unwrap();
        let err = check_slim_refresh_available(&store, token).unwrap_err();
        assert!(err.to_string().contains("already present locally"));
        assert_eq!(load_accounts().unwrap().accounts[0].id, prior.id);
    }
}
