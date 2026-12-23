//! ChatGPT OAuth token refresh helpers

use anyhow::{Context, Result};
use chrono::Utc;
use std::{path::Path, time::Duration};

use super::{
    account_refresh_fingerprint, check_file_auth_storage, check_live_auth_replaceable,
    ensure_auth_consumers_stopped, finish_pending_auth_write, get_codex_auth_file,
    live_auth_generation, live_auth_owner, load_accounts, lock_account_store, lock_codex_auth,
    read_auth_file, read_current_auth, reconcile_saved_account, reconcile_saved_account_for_switch,
    refresh_fingerprint, resolve_saved_account, same_chatgpt_user, save_accounts, stage_auth_write,
    validate_saved_auth,
};
use crate::types::{
    jwt_timestamp, parse_chatgpt_id_token_claims, AccountsStore, AuthData, AuthDotJson,
    ChatGptIdTokenClaims, RefreshAttempt, SlimImportRecovery, StoredAccount,
};

pub(crate) const DEFAULT_ISSUER: &str = "https://auth.openai.com";
pub(crate) const CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
const EXPIRY_SKEW_SECONDS: i64 = 60;
const ACCESS_EXPIRED: &str =
    "Access token expired. Select this account or renew its Codex sign-in before polling again";

#[derive(Clone, Copy)]
enum RefreshPurpose<'a> {
    Explicit,
    Switch(&'a Path, Option<&'a str>),
    SavedUsage,
}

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
    let (store, current) = load_passive_credentials(&account.id)?;
    check_refresh_attempt(&store, &current)?;
    anyhow::ensure!(!access_has_expired(&current), "{ACCESS_EXPIRED}");
    Ok(current)
}

fn load_passive_credentials(account_id: &str) -> Result<(AccountsStore, StoredAccount)> {
    let store = load_accounts()?;
    if store
        .pending_auth_write
        .as_ref()
        .is_some_and(|pending| pending.account_id == account_id)
    {
        anyhow::bail!(
            "Codex credential update is pending. Switch to the account again to finish it"
        );
    }
    let saved = store
        .accounts
        .iter()
        .find(|account| account.id == account_id)
        .context("Account not found")?;
    let current = if matches!(saved.auth_data, AuthData::ApiKey { .. }) {
        saved.clone()
    } else {
        resolve_usage_credentials(&store, account_id, read_current_auth()?.as_ref())?
    };
    Ok((store, current))
}

fn resolve_usage_credentials(
    store: &AccountsStore,
    account_id: &str,
    live: Option<&AuthDotJson>,
) -> Result<StoredAccount> {
    let current = resolve_saved_account(store, account_id, live)?;
    validate_saved_auth(&current)?;
    Ok(current)
}

/// Refresh only for an explicit operation, when the access token needs renewal.
pub async fn ensure_chatgpt_tokens_fresh(account: &StoredAccount) -> Result<StoredAccount> {
    if matches!(account.auth_data, AuthData::ApiKey { .. }) {
        return Ok(account.clone());
    }
    let _guard = lock_account_store().await?;
    ensure_chatgpt_tokens_fresh_locked(&account.id).await
}

/// The caller holds the Switcher store lock throughout.
async fn ensure_chatgpt_tokens_fresh_locked(account_id: &str) -> Result<StoredAccount> {
    let (store, account) = load_account_reconciling_live_auth(account_id)?;
    check_refresh_attempt(&store, &account)?;
    if chatgpt_tokens_need_refresh(&account) {
        return refresh_chatgpt_tokens_locked(
            store,
            account,
            DEFAULT_ISSUER,
            RefreshPurpose::Explicit,
        )
        .await;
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
    refresh_chatgpt_tokens_locked(store, current, DEFAULT_ISSUER, RefreshPurpose::Explicit).await
}

/// The switch owns this snapshot and may proceed only while it is still current.
pub(crate) async fn refresh_switch_target(
    account: StoredAccount,
    path: &Path,
    previous_generation: Option<&str>,
) -> Result<StoredAccount> {
    if !chatgpt_tokens_need_refresh(&account) {
        return Ok(account);
    }
    refresh_chatgpt_tokens_locked(
        load_accounts()?,
        account,
        DEFAULT_ISSUER,
        RefreshPurpose::Switch(path, previous_generation),
    )
    .await
}

/// Usage checks can renew an expired saved login without taking over Codex's login.
pub(crate) async fn account_for_usage(account: &StoredAccount) -> Result<StoredAccount> {
    account_for_usage_with_issuer(&account.id, DEFAULT_ISSUER).await
}

async fn account_for_usage_with_issuer(account_id: &str, issuer: &str) -> Result<StoredAccount> {
    {
        let (store, current) = load_passive_credentials(account_id)?;
        if !access_has_expired(&current) {
            check_refresh_attempt(&store, &current)?;
            return Ok(current);
        }
    }

    // A concurrent exchange records an uncertain attempt before sending it.
    // Wait for its lock before treating that marker as the final result.
    let _guard = lock_account_store().await?;
    let store = load_accounts()?;
    let account = store
        .accounts
        .iter()
        .find(|account| account.id == account_id)
        .context("Account not found")?
        .clone();
    refresh_chatgpt_tokens_locked(store, account, issuer, RefreshPurpose::SavedUsage).await
}

fn validate_saved_usage_renewal(
    store: &AccountsStore,
    candidate: &StoredAccount,
    live: Option<&AuthDotJson>,
) -> Result<()> {
    anyhow::ensure!(
        store.active_account_id.as_deref() != Some(candidate.id.as_str()),
        "{ACCESS_EXPIRED}"
    );
    let AuthData::ChatGPT { id_token, .. } = &candidate.auth_data else {
        return Ok(());
    };
    let identity = parse_chatgpt_id_token_claims(id_token);
    anyhow::ensure!(
        !store
            .accounts
            .iter()
            .filter(|other| other.id != candidate.id)
            .any(|other| {
                let AuthData::ChatGPT { id_token, .. } = &other.auth_data else {
                    return false;
                };
                candidate
                    .codex_login
                    .login_owner_id
                    .as_ref()
                    .zip(other.codex_login.login_owner_id.as_ref())
                    .is_some_and(|(a, b)| a == b)
                    || distinct_chatgpt_users(&identity, &parse_chatgpt_id_token_claims(id_token))
                        == Some(false)
            }),
        "{ACCESS_EXPIRED}"
    );
    let Some(live) = live else {
        return ensure_auth_consumers_stopped().context(ACCESS_EXPIRED);
    };
    let owner = live_auth_owner(store, live)?.context(ACCESS_EXPIRED)?;
    anyhow::ensure!(
        store.active_account_id.as_deref() == Some(owner.id.as_str()) && owner.id != candidate.id,
        "{ACCESS_EXPIRED}"
    );
    resolve_usage_credentials(store, &owner.id, Some(live))?;
    let distinct_live = match live.tokens.as_ref() {
        Some(tokens) => {
            distinct_chatgpt_users(&identity, &parse_chatgpt_id_token_claims(&tokens.id_token))
                == Some(true)
        }
        None => live.openai_api_key.is_some(),
    };
    anyhow::ensure!(distinct_live, "{ACCESS_EXPIRED}");
    Ok(())
}

fn distinct_chatgpt_users(a: &ChatGptIdTokenClaims, b: &ChatGptIdTokenClaims) -> Option<bool> {
    let mut compared = false;
    for pair in [
        a.user_id.as_deref().zip(b.user_id.as_deref()),
        a.subject.as_deref().zip(b.subject.as_deref()),
    ] {
        if let Some((a, b)) = pair.filter(|(a, b)| !a.is_empty() && !b.is_empty()) {
            if a == b {
                return Some(false);
            }
            compared = true;
        }
    }
    if let Some((a, b)) = a
        .email
        .as_deref()
        .zip(b.email.as_deref())
        .filter(|(a, b)| !a.is_empty() && !b.is_empty())
    {
        return Some(!a.eq_ignore_ascii_case(b));
    }
    compared.then_some(true)
}

async fn refresh_chatgpt_tokens_locked(
    mut store: AccountsStore,
    mut current: StoredAccount,
    issuer: &str,
    purpose: RefreshPurpose<'_>,
) -> Result<StoredAccount> {
    let index = store
        .accounts
        .iter()
        .position(|account| account.id == current.id)
        .context("Account not found")?;
    let auth_path = get_codex_auth_file()?;
    check_file_auth_storage(&auth_path)?;
    let live = read_auth_file(&auth_path)?;
    let previous_generation = live_auth_generation(live.as_ref())?;
    let saved_usage = matches!(purpose, RefreshPurpose::SavedUsage);
    let expected = match purpose {
        RefreshPurpose::Switch(path, generation) => Some((path, generation)),
        _ => None,
    };
    anyhow::ensure!(
        expected
            .is_none_or(|(path, generation)| auth_path == path
                && previous_generation.as_deref() == generation),
        "Codex credentials changed during the switch. Review the active account and retry"
    );
    if saved_usage {
        anyhow::ensure!(
            store.pending_auth_write.is_none(),
            "Codex credential update is pending. Switch to the account again to finish it"
        );
        current = resolve_usage_credentials(&store, &current.id, live.as_ref())?;
        check_refresh_attempt(&store, &current)?;
        if !access_has_expired(&current) {
            return Ok(current);
        }
        validate_saved_usage_renewal(&store, &current, live.as_ref())?;
    } else {
        let was_used = super::account_auth_generation(&current)?;
        current = if expected.is_some() {
            reconcile_saved_account_for_switch(&mut store, &current.id, live.as_ref())?
        } else {
            reconcile_saved_account(&mut store, &current.id, live.as_ref())?
        };
        check_refresh_attempt(&store, &current)?;
        if was_used != super::account_auth_generation(&current)?
            && !chatgpt_tokens_need_refresh(&current)
        {
            return Ok(current);
        }
        validate_saved_auth(&current)?;
    }
    let updates_live = !saved_usage
        && match live.as_ref() {
            Some(auth) => live_auth_owner(&store, auth)
                .is_ok_and(|owner| owner.is_some_and(|owner| owner.id == current.id)),
            None => false,
        };
    if updates_live {
        check_live_auth_replaceable(&auth_path, live.as_ref())?;
        ensure_auth_consumers_stopped()?;
        // Fail before consuming a grant if Codex is already writing the file.
        drop(lock_codex_auth(&auth_path)?);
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

    anyhow::ensure!(
        get_codex_auth_file()? == auth_path
            && live_auth_generation(read_current_auth()?.as_ref())? == previous_generation,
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
    if saved_usage
        && next.refresh_token == *refresh_token
        && jwt_timestamp(&next.access_token, "exp").is_some_and(|expiry| expiry <= now.timestamp())
    {
        // The issuer returned no usable replacement. Retain the durable
        // uncertain marker so a later check cannot replay this grant.
        return Err(refresh_attempt_error(RefreshAttempt::Uncertain));
    }
    let claims = parse_chatgpt_id_token_claims(&next.id_token);
    let next_account_id = account_id.clone().or_else(|| claims.account_id.clone());
    let access_workspace = parse_chatgpt_id_token_claims(&next.access_token).account_id;
    anyhow::ensure!(
        same_chatgpt_user(id_token, &next.id_token)
            && next_account_id.as_ref().zip(access_workspace.as_ref())
                .is_none_or(|(expected, actual)| expected == actual),
        "Refresh response does not match the saved ChatGPT user and workspace. Switcher paused retries"
    );

    current.auth_data = AuthData::ChatGPT {
        id_token: next.id_token,
        access_token: next.access_token,
        refresh_token: next.refresh_token,
        account_id: next_account_id.clone(),
    };
    current.auth_last_refresh = Some(now);
    if claims.email.is_some() {
        current.email = claims.email;
    }
    if claims.account_id.as_ref() == next_account_id.as_ref() {
        if claims.plan_type.is_some() {
            current.plan_type = claims.plan_type;
        }
        if claims.subscription_expires_at.is_some() {
            current.subscription_expires_at = claims.subscription_expires_at;
        }
    }
    finish_refresh_attempt(&mut store, fingerprint, &current);
    store.accounts[index] = current.clone();

    if updates_live {
        stage_auth_write(
            &mut store,
            &current.id,
            &auth_path,
            previous_generation,
            false,
        )?;
        finish_pending_auth_write(&mut store)?;
    } else {
        save_accounts(&store)?;
        if saved_usage {
            // Preserve the newly rotated saved credential even if live auth
            // changed mid-exchange. Confirm ownership again before using it.
            let changed =
                "Codex sign-in changed during the refresh. Review the active account and retry";
            anyhow::ensure!(get_codex_auth_file()? == auth_path, "{changed}");
            let latest = read_current_auth()?;
            if live_auth_generation(latest.as_ref())? != previous_generation {
                let latest = latest
                    .as_ref()
                    .filter(|_| live.is_some())
                    .context(changed)?;
                validate_saved_usage_renewal(&store, &current, Some(latest)).context(changed)?;
                anyhow::ensure!(
                    !latest.tokens.as_ref().is_some_and(|tokens| {
                        account_refresh_fingerprint(&current).as_ref()
                            == Some(&refresh_fingerprint(&tokens.refresh_token))
                    }),
                    "Codex holds the refreshed credential. Review the active account and retry"
                );
            }
        }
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
    validate_saved_auth(&account)?;
    Ok((store, account))
}

/// Slim import consumes a credential just like a regular refresh. Keep
/// the same durable guard until the caller persists the restored account.
pub(crate) async fn create_chatgpt_account_from_refresh_token(
    store: &mut AccountsStore,
    account_name: String,
    refresh_token: String,
) -> Result<StoredAccount> {
    import_slim_chatgpt_account(store, account_name, refresh_token, DEFAULT_ISSUER).await
}

async fn import_slim_chatgpt_account(
    store: &mut AccountsStore,
    account_name: String,
    refresh_token: String,
    issuer: &str,
) -> Result<StoredAccount> {
    // Recheck immediately before submission. Earlier entries may have awaited OAuth.
    check_slim_refresh_available(store, &refresh_token)?;
    let fingerprint = refresh_fingerprint(&refresh_token);
    let refreshed = submit_refresh(store, &refresh_token, issuer).await?;
    let Some(id_token) = refreshed.id_token else {
        if let Some(next) = refreshed
            .refresh_token
            .filter(|next| next != &refresh_token)
        {
            store
                .refresh_attempts
                .insert(fingerprint.clone(), RefreshAttempt::Superseded);
            store.slim_import_recovery.insert(
                fingerprint,
                SlimImportRecovery {
                    refresh_token: next,
                    access_token: refreshed.access_token,
                    refreshed_at: Utc::now(),
                },
            );
            save_accounts(store)?;
            anyhow::bail!("The refresh did not return an ID token. Import the original auth.json on this machine to finish restoring this account");
        }
        anyhow::bail!("The refresh did not return an ID token or replacement refresh credential. Sign in again in Switcher");
    };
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
    check_slim_refresh_token_available(store, token)
}

pub(crate) fn check_slim_refresh_token_available(store: &AccountsStore, token: &str) -> Result<()> {
    anyhow::ensure!(
        !store.slim_import_recovery.contains_key(&refresh_fingerprint(token)),
        "An incomplete slim import holds the replacement credential. Import the original auth.json on this machine to finish restoring this account"
    );
    anyhow::ensure!(
        !store
            .slim_import_recovery
            .values()
            .any(|pending| pending.refresh_token == token),
        "This refresh credential belongs to an incomplete slim import"
    );
    check_refresh_token_available(store, token)
}

fn finish_refresh_attempt(store: &mut AccountsStore, fingerprint: String, account: &StoredAccount) {
    if account_refresh_fingerprint(account).as_ref() == Some(&fingerprint) {
        store.refresh_attempts.remove(&fingerprint);
    } else {
        store
            .refresh_attempts
            .insert(fingerprint.clone(), RefreshAttempt::Superseded);
        store
            .retired_refresh_owners
            .insert(fingerprint, account.id.clone());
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
    let (client, request) = build_refresh_request(token, issuer)?;
    let fingerprint = refresh_fingerprint(token);
    // Save before sending. A dropped response or interrupted process must not
    // allow later calls to resubmit a credential the server may have consumed.
    store
        .refresh_attempts
        .insert(fingerprint.clone(), RefreshAttempt::Uncertain);
    save_accounts(store)?;

    let response = match client.execute(request).await {
        Ok(response) => response,
        Err(error) if known_undelivered_connect_failure(&error) => {
            store.refresh_attempts.remove(&fingerprint);
            save_accounts(store)?;
            anyhow::bail!("Could not connect to the OAuth server. Retry the operation");
        }
        Err(_) => return Err(refresh_attempt_error(RefreshAttempt::Uncertain)),
    };
    match parse_refresh_response(response).await {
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

fn build_refresh_request(token: &str, issuer: &str) -> Result<(reqwest::Client, reqwest::Request)> {
    let builder = reqwest::Client::builder()
        .retry(reqwest::retry::never())
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10));
    #[cfg(test)]
    let builder = builder.no_proxy();
    let client = builder
        .build()
        .map_err(|_| anyhow::anyhow!("Could not create the OAuth client"))?;
    let body = format!(
        "grant_type=refresh_token&refresh_token={}&client_id={}",
        urlencoding::encode(token),
        urlencoding::encode(CLIENT_ID),
    );
    let request = client
        .post(format!("{issuer}/oauth/token"))
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(body)
        .build()
        .map_err(|_| anyhow::anyhow!("Could not prepare the OAuth request"))?;
    Ok((client, request))
}

fn known_undelivered_connect_failure(error: &reqwest::Error) -> bool {
    use std::error::Error;
    connect_failed_before_submission(error.is_connect(), error.source())
}

// Require both the connector phase and a precise OS error kind. DNS failures
// without structured resolver evidence remain uncertain.
fn connect_failed_before_submission(
    connect_phase: bool,
    mut cause: Option<&(dyn std::error::Error + 'static)>,
) -> bool {
    use std::io::ErrorKind::{ConnectionRefused, HostUnreachable, NetworkUnreachable};
    if !connect_phase {
        return false;
    }
    while let Some(error) = cause {
        if error.downcast_ref::<std::io::Error>().is_some_and(|io| {
            matches!(
                io.kind(),
                ConnectionRefused | HostUnreachable | NetworkUnreachable
            )
        }) {
            return true;
        }
        cause = error.source();
    }
    false
}

async fn parse_refresh_response(
    response: reqwest::Response,
) -> std::result::Result<RefreshTokenResponse, RefreshAttempt> {
    let status = response.status();
    if !status.is_success() {
        let Ok(body) = response.json::<serde_json::Value>().await else {
            return Err(RefreshAttempt::Uncertain);
        };
        let code = body.get("error").and_then(|error| {
            error
                .as_str()
                .or_else(|| error.get("code").and_then(|code| code.as_str()))
        });
        let normalized = code.map(str::to_ascii_lowercase);
        return Err(match normalized.as_deref() {
            Some("refresh_token_expired") => RefreshAttempt::Expired,
            Some("refresh_token_reused") => RefreshAttempt::Reused,
            Some("refresh_token_invalidated") => RefreshAttempt::Invalidated,
            Some("invalid_grant")
                if matches!(
                    status,
                    reqwest::StatusCode::BAD_REQUEST | reqwest::StatusCode::UNAUTHORIZED
                ) =>
            {
                RefreshAttempt::InvalidGrant
            }
            _ => RefreshAttempt::Uncertain,
        });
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
            r#"{{"exp":{exp},"iat":{exp},"sub":"synthetic-user","https://api.openai.com/auth":{{"chatgpt_account_id":"{account_id}"}}}}"#
        ));
        format!("header.{payload}.{signature}")
    }

    fn saved_usage_jwt(workspace: &str, exp: i64, signature: &str) -> String {
        let iat = exp - 3_600;
        let payload = URL_SAFE_NO_PAD.encode(format!(
            r#"{{"iat":{iat},"exp":{exp},"sub":"fixture-user-{workspace}","https://api.openai.com/auth":{{"chatgpt_account_id":"{workspace}"}}}}"#
        ));
        format!("header.{payload}.{signature}")
    }

    fn saved_usage_login(workspace: &str, access_exp: i64, refresh: &str) -> StoredAccount {
        StoredAccount::new_chatgpt(
            workspace.into(),
            None,
            None,
            None,
            saved_usage_jwt(workspace, chrono::Utc::now().timestamp() + 3_600, workspace),
            saved_usage_jwt(workspace, access_exp, "fixture-access"),
            refresh.into(),
            Some(workspace.into()),
        )
    }

    #[tokio::test(flavor = "current_thread")]
    async fn usage_poll_uses_a_still_valid_saved_credential_without_rotating_it() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        use tokio::net::TcpListener;
        use tokio::time::{timeout, Duration};

        let _home = crate::auth::test_support::TestHome::new();
        let now = chrono::Utc::now().timestamp();
        let source = saved_usage_login("source", now + 3_600, "fixture-source-refresh");
        let target = saved_usage_login("candidate", now + 45, "fixture-candidate-refresh");
        let store = AccountsStore {
            active_account_id: Some(source.id.clone()),
            accounts: vec![source.clone(), target.clone()],
            ..AccountsStore::default()
        };
        super::save_accounts(&store).unwrap();
        crate::auth::switch_to_account(&source).unwrap();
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

        let result = super::account_for_usage_with_issuer(&target.id, &issuer).await;

        assert!(!server.await.unwrap(), "a still-valid credential hit OAuth");
        assert_eq!(
            crate::auth::account_auth_generation(&result.unwrap()).unwrap(),
            crate::auth::account_auth_generation(&target).unwrap()
        );
        assert!(super::load_accounts().unwrap().refresh_attempts.is_empty());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn usage_poll_rejects_live_and_duplicate_credentials_and_pending_writes() {
        use super::{account_for_usage_with_issuer, load_accounts, save_accounts, ACCESS_EXPIRED};
        use tokio::net::TcpListener;
        use tokio::time::{timeout, Duration};

        let _home = crate::auth::test_support::TestHome::new();
        let now = chrono::Utc::now().timestamp();
        let source = saved_usage_login("source", now - 1, "fixture-source-refresh");
        let live_login = saved_usage_login("source", now - 1, "fixture-other-refresh");
        let live_token = saved_usage_login("different", now - 1, "fixture-source-refresh");
        let candidate = saved_usage_login("candidate", now - 1, "fixture-shared-refresh");
        let duplicate = saved_usage_login("duplicate", now - 1, "fixture-shared-refresh");
        let aliased = saved_usage_login("aliased", now - 1, "fixture-aliased-refresh");
        let alias = saved_usage_login("aliased", now - 1, "fixture-alias-refresh");
        let mut store = AccountsStore {
            active_account_id: Some(source.id.clone()),
            accounts: vec![
                source.clone(),
                live_login.clone(),
                candidate.clone(),
                duplicate,
                aliased.clone(),
                alias,
            ],
            ..AccountsStore::default()
        };
        save_accounts(&store).unwrap();
        crate::auth::switch_to_account(&source).unwrap();
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let issuer = format!("http://{}", listener.local_addr().unwrap());

        for (target, error_text) in [
            (&source, ACCESS_EXPIRED),
            (&live_login, ACCESS_EXPIRED),
            (&candidate, "present in more than one saved account"),
            (&aliased, ACCESS_EXPIRED),
        ] {
            let result = account_for_usage_with_issuer(&target.id, &issuer).await;
            let error = result.err().expect("protected usage unexpectedly renewed");
            assert!(
                error.to_string().contains(error_text),
                "unexpected usage result: {error}"
            );
        }

        store.accounts.push(live_token.clone());
        save_accounts(&store).unwrap();
        let result = account_for_usage_with_issuer(&live_token.id, &issuer).await;
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("could not determine which Codex credentials are current"));
        store.accounts.pop();
        save_accounts(&store).unwrap();

        let foreign = saved_usage_login("foreign", now + 3_600, "fixture-foreign-refresh");
        crate::auth::switch_to_account(&foreign).unwrap();
        let result = account_for_usage_with_issuer(&candidate.id, &issuer).await;
        assert_eq!(result.unwrap_err().to_string(), ACCESS_EXPIRED);

        let auth_path = crate::auth::get_codex_auth_file().unwrap();
        crate::auth::stage_auth_write(&mut store, &candidate.id, &auth_path, None, true).unwrap();
        let result = account_for_usage_with_issuer(&candidate.id, &issuer).await;
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("credential update is pending"));
        assert!(timeout(Duration::from_millis(50), listener.accept())
            .await
            .is_err());
        let reopened = load_accounts().unwrap();
        assert!(reopened.pending_auth_write.is_some());
        assert!(reopened.refresh_attempts.is_empty());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn usage_polling_preserves_live_auth_and_never_replays_the_submitted_generation() {
        for (valid_access, rotate_live) in [(true, false), (true, true), (false, false)] {
            assert_usage_refresh_result(valid_access, rotate_live).await;
        }
    }

    async fn assert_usage_refresh_result(valid_access: bool, rotate_live: bool) {
        use super::{account_for_usage_with_issuer, load_accounts, save_accounts};
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        use tokio::net::TcpListener;
        use tokio::sync::oneshot;
        use tokio::time::{timeout, Duration};

        let _home = crate::auth::test_support::TestHome::new();
        let now = chrono::Utc::now().timestamp();
        let source = saved_usage_login("source", now + 3_600, "fixture-source-refresh");
        let candidate = saved_usage_login("candidate", now - 1, "fixture-old-refresh");
        let store = AccountsStore {
            active_account_id: Some(source.id.clone()),
            accounts: vec![source.clone(), candidate.clone()],
            ..AccountsStore::default()
        };
        save_accounts(&store).unwrap();
        crate::auth::switch_to_account(&source).unwrap();
        let live_path = crate::auth::get_codex_auth_file().unwrap();
        let live_auth = std::fs::read(&live_path).unwrap();
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let issuer = format!("http://{}", listener.local_addr().unwrap());
        let returned_refresh = if valid_access {
            "fixture-new-refresh"
        } else {
            "fixture-old-refresh"
        };
        let returned_exp = if valid_access { now + 3_600 } else { now - 1 };
        let body = serde_json::json!({
            "id_token": saved_usage_jwt("candidate", now + 3_600, "renewed"),
            "access_token": jwt_with_exp(returned_exp),
            "refresh_token": returned_refresh
        });
        assert!(crate::api::usage::get_account_usage_passive(&candidate)
            .await
            .unwrap_err()
            .to_string()
            .contains("Access token expired"));
        let (request_seen, request_entered) = oneshot::channel();
        let (release_response, wait_to_respond) = oneshot::channel();
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut socket = BufReader::new(socket);
            let mut request = String::new();
            socket.read_line(&mut request).await.unwrap();
            assert!(request.starts_with("POST /oauth/token"));
            request_seen.send(()).unwrap();
            wait_to_respond.await.unwrap();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.to_string().len()
            );
            socket
                .get_mut()
                .write_all(response.as_bytes())
                .await
                .unwrap();
            assert!(timeout(Duration::from_millis(500), listener.accept())
                .await
                .is_err());
        });

        let mut first = std::pin::pin!(account_for_usage_with_issuer(&candidate.id, &issuer));
        tokio::select! {
            result = &mut first => panic!("usage finished before OAuth responded: {}", result.is_ok()),
            sent = request_entered => sent.unwrap(),
        }
        let mut second = std::pin::pin!(account_for_usage_with_issuer(&candidate.id, &issuer));
        assert!(
            timeout(Duration::from_millis(10), &mut second)
                .await
                .is_err(),
            "overlapping usage should wait for the outstanding refresh"
        );
        let expected_live = if rotate_live {
            let rotated =
                saved_usage_login("source", now + 7_200, "fixture-rotated-source-refresh");
            crate::auth::switch_to_account(&rotated).unwrap();
            std::fs::read(&live_path).unwrap()
        } else {
            live_auth
        };
        release_response.send(()).unwrap();
        let (renewed, repeated) = tokio::join!(first, second);
        for result in [renewed, repeated] {
            if valid_access {
                result.unwrap_or_else(|error| {
                    panic!("routine usage could not renew the independent login: {error:#}")
                });
            } else {
                assert!(result
                    .unwrap_err()
                    .to_string()
                    .contains("outcome is uncertain"));
            }
        }
        server.await.unwrap();

        let updated = load_accounts().unwrap();
        assert_eq!(
            updated.active_account_id.as_deref(),
            Some(source.id.as_str())
        );
        assert_eq!(std::fs::read(live_path).unwrap(), expected_live);
        let retired = super::refresh_fingerprint("fixture-old-refresh");
        assert_eq!(
            updated.retired_refresh_owners.get(&retired),
            valid_access.then_some(&candidate.id)
        );
        assert!(matches!(
            &updated.accounts[1].auth_data,
            AuthData::ChatGPT { refresh_token, .. } if refresh_token == returned_refresh
        ));
        assert_eq!(
            updated
                .refresh_attempts
                .get(&super::refresh_fingerprint("fixture-old-refresh")),
            Some(&if valid_access {
                crate::types::RefreshAttempt::Superseded
            } else {
                crate::types::RefreshAttempt::Uncertain
            })
        );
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
                ..Default::default()
            }),
            last_refresh: None,
            ..Default::default()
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
                ..Default::default()
            }),
            last_refresh: None,
            ..Default::default()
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
    async fn refused_preconnect_refresh_remains_available_after_reopening() {
        use super::{check_refresh_token_available, load_accounts, submit_refresh};
        let _home = crate::auth::test_support::TestHome::new();
        // Bind without listening so connecting is refused while the port remains reserved.
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let issuer = format!("http://{}", socket.local_addr().unwrap());
        let token = "synthetic-refused-refresh";
        let mut store = load_accounts().unwrap();
        assert!(submit_refresh(&mut store, token, &issuer).await.is_err());
        check_refresh_token_available(&load_accounts().unwrap(), token).unwrap();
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
            let body = r#"{"error":{"code":"ReFrEsH_ToKeN_InVaLiDaTeD","message":"synthetic private data"}}"#;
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

        let refreshed =
            refresh_chatgpt_tokens_locked(store, old, &issuer, super::RefreshPurpose::Explicit)
                .await;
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

    #[tokio::test(flavor = "current_thread")]
    async fn refresh_only_updates_auth_when_it_owns_the_live_login() {
        use super::{load_accounts, refresh_chatgpt_tokens_locked, save_accounts};
        use crate::auth::{
            account_represents_live, get_codex_auth_file, read_current_auth, switch_to_account,
        };
        use std::time::Duration;

        let now = chrono::Utc::now().timestamp();
        for live_is_a in [Some(true), Some(false), None] {
            let _home = crate::auth::test_support::TestHome::new();
            let a = StoredAccount::new_chatgpt(
                "A".into(),
                None,
                None,
                None,
                account_jwt("workspace-a", now - 3600, "fixture-id"),
                jwt_with_exp(now - 3600),
                "fixture-refresh-a".into(),
                Some("workspace-a".into()),
            );
            let b = StoredAccount::new_api_key("B".into(), "fixture-b".into());
            if let Some(is_a) = live_is_a {
                switch_to_account(if is_a { &a } else { &b }).unwrap();
            }
            let stale = if live_is_a == Some(true) { &b } else { &a };
            let store = AccountsStore {
                active_account_id: Some(stale.id.clone()),
                accounts: vec![a.clone(), b.clone()],
                ..Default::default()
            };
            save_accounts(&store).unwrap();

            let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
            let issuer = format!("http://{}", server.server_addr());
            let responder = std::thread::spawn(move || {
                let mut request = server
                    .recv_timeout(Duration::from_secs(3))
                    .unwrap()
                    .unwrap();
                assert_eq!(request.url(), "/oauth/token");
                let mut body = String::new();
                request.as_reader().read_to_string(&mut body).unwrap();
                assert!(body.contains("refresh_token=fixture-refresh-a"));
                let response = tiny_http::Response::from_string(
                    r#"{"access_token":"fixture-new-access","refresh_token":"fixture-new-refresh"}"#,
                );
                request.respond(response).unwrap();
            });

            let refreshed = refresh_chatgpt_tokens_locked(
                store,
                a.clone(),
                &issuer,
                super::RefreshPurpose::Explicit,
            )
            .await
            .unwrap();
            responder.join().unwrap();
            let live = read_current_auth().unwrap();
            let current = load_accounts().unwrap();
            match live_is_a {
                Some(true) => {
                    assert!(account_represents_live(&refreshed, &live.unwrap()).unwrap());
                    assert_eq!(current.active_account_id.as_deref(), Some(a.id.as_str()));
                }
                Some(false) => {
                    assert!(account_represents_live(&b, &live.unwrap()).unwrap());
                    crate::commands::account::switch_account_by_id(&a.id)
                        .await
                        .unwrap();
                    assert!(account_represents_live(
                        &refreshed,
                        &read_current_auth().unwrap().unwrap()
                    )
                    .unwrap());
                }
                None => {
                    assert!(live.is_none());
                    assert!(!get_codex_auth_file().unwrap().exists());
                }
            }
            assert!(current.pending_auth_write.is_none());
        }
    }

    #[test]
    fn resets_only_known_preconnect_failure_kinds() {
        use std::io::{Error, ErrorKind::*};
        for kind in [ConnectionRefused, HostUnreachable, NetworkUnreachable] {
            let error = Error::from(kind);
            assert!(super::connect_failed_before_submission(true, Some(&error)));
            assert!(!super::connect_failed_before_submission(
                false,
                Some(&error)
            ));
        }
        for kind in [
            TimedOut,
            ConnectionAborted,
            ConnectionReset,
            NotFound,
            Other,
        ] {
            let error = Error::from(kind);
            assert!(!super::connect_failed_before_submission(true, Some(&error)));
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn legacy_slim_rotation_can_be_recovered_from_original_auth_after_restart() {
        use super::{
            check_slim_refresh_token_available, import_slim_chatgpt_account, load_accounts,
        };

        for omit_id in [false, true] {
            let _home = crate::auth::test_support::TestHome::new();
            let old = "fixture-original-slim-grant";
            let new = "fixture-successor-slim-grant";
            let workspace = "fixture-workspace";
            let id_token = account_jwt(workspace, chrono::Utc::now().timestamp() + 3600, "source");
            let access_token =
                account_jwt(workspace, chrono::Utc::now().timestamp() + 7200, "latest");
            let mut body = serde_json::json!({"access_token":access_token,"refresh_token":new});
            if !omit_id {
                body["id_token"] = serde_json::json!(id_token);
            }
            let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
            let issuer = format!("http://{}", server.server_addr());
            let responder = std::thread::spawn(move || {
                let mut request = server
                    .recv_timeout(std::time::Duration::from_secs(3))
                    .unwrap()
                    .unwrap();
                let mut form = String::new();
                request.as_reader().read_to_string(&mut form).unwrap();
                assert!(form.contains(old));
                request
                    .respond(tiny_http::Response::from_string(body.to_string()))
                    .unwrap();
            });
            let result = import_slim_chatgpt_account(
                &mut load_accounts().unwrap(),
                "Slim".into(),
                old.into(),
                &issuer,
            )
            .await;
            responder.join().unwrap();

            if omit_id {
                assert!(result
                    .unwrap_err()
                    .to_string()
                    .contains("original auth.json"));
                let reopened = load_accounts().unwrap();
                assert!(reopened.accounts.is_empty());
                assert!(check_slim_refresh_token_available(&reopened, old).is_err());
                assert!(check_slim_refresh_token_available(&reopened, new).is_err());

                let source = serde_json::json!({"tokens":{
                    "id_token":id_token,"access_token":"fixture-old-access","refresh_token":old,
                    "account_id":workspace
                }})
                .to_string();
                let account = crate::commands::account::add_account_from_auth_json_text(
                    "Slim".into(),
                    source,
                )
                .await
                .unwrap();
                let reopened = load_accounts().unwrap();
                assert!(reopened.slim_import_recovery.is_empty());
                assert_eq!(reopened.accounts[0].id, account.id);
                assert!(super::check_refresh_token_available(&reopened, old).is_err());
                assert!(
                    matches!(&reopened.accounts[0].auth_data, AuthData::ChatGPT {
                    id_token: restored_id, access_token: restored_access, refresh_token, ..
                } if restored_id == &id_token && restored_access == &access_token && refresh_token == new)
                );
            } else {
                let account = result.unwrap();
                assert!(matches!(&account.auth_data, AuthData::ChatGPT {
                    id_token: restored_id, refresh_token, ..
                } if restored_id == &id_token && refresh_token == new));
            }
        }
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
