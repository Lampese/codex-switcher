//! Account storage module - manages reading and writing accounts.json

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};

use crate::types::{
    jwt_timestamp, parse_chatgpt_id_token_claims, AccountsStore, AppSettings, AuthData,
    AuthDotJson, RefreshAttempt, StoredAccount,
};

const UNKNOWN_LIVE_LOGIN: &str =
    "Switcher could not determine which Codex credentials are current. Sign in again before continuing";

/// A legacy identity can narrow down a login, but does not identify a session.
pub(crate) fn live_auth_matches_account(account: &StoredAccount, live: &AuthDotJson) -> bool {
    match &account.auth_data {
        AuthData::ApiKey { key } => {
            live.tokens.is_none() && live.openai_api_key.as_deref() == Some(key.as_str())
        }
        AuthData::ChatGPT {
            id_token,
            account_id,
            ..
        } => {
            let Some(tokens) = live.tokens.as_ref() else {
                return false;
            };
            let stored = parse_chatgpt_id_token_claims(id_token);
            let current = parse_chatgpt_id_token_claims(&tokens.id_token);
            let stored_workspace = account_id.as_ref().or(stored.account_id.as_ref());
            let current_workspace = tokens.account_id.as_ref().or(current.account_id.as_ref());
            stored_workspace == current_workspace && same_chatgpt_user(id_token, &tokens.id_token)
        }
    }
}

pub(crate) fn same_chatgpt_user(saved: &str, live: &str) -> bool {
    saved == live || comparable_user_identity(saved, live) == Some(true)
}

fn comparable_user_identity(saved: &str, live: &str) -> Option<bool> {
    let stored = parse_chatgpt_id_token_claims(saved);
    let current = parse_chatgpt_id_token_claims(live);
    if let Some((a, b)) = stored.user_id.as_ref().zip(current.user_id.as_ref()) {
        return Some(a == b);
    }
    if let Some((a, b)) = stored.subject.as_ref().zip(current.subject.as_ref()) {
        return Some(a == b);
    }
    stored
        .email
        .as_ref()
        .zip(current.email.as_ref())
        .map(|(a, b)| !a.is_empty() && a.eq_ignore_ascii_case(b))
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum LoginEvidence {
    Ambiguous,
    LegacyIdentity,
    RefreshGrant,
    Owner,
    Conflict,
}

fn login_evidence(account: &StoredAccount, live: &AuthDotJson) -> Option<LoginEvidence> {
    let (
        AuthData::ChatGPT {
            id_token,
            refresh_token,
            ..
        },
        Some(tokens),
    ) = (&account.auth_data, &live.tokens)
    else {
        return None;
    };
    let same_grant = !refresh_token.is_empty() && *refresh_token == tokens.refresh_token;
    let conflicting_user = comparable_user_identity(id_token, &tokens.id_token) == Some(false);
    if let Some((saved, current)) = account
        .codex_login
        .login_owner_id
        .as_ref()
        .zip(tokens.login_owner_id.as_ref())
    {
        if saved == current {
            return Some(if conflicting_user {
                LoginEvidence::Conflict
            } else {
                LoginEvidence::Owner
            });
        }
        return same_grant.then_some(LoginEvidence::Conflict);
    }
    if same_grant {
        return Some(if conflicting_user {
            LoginEvidence::Conflict
        } else {
            LoginEvidence::RefreshGrant
        });
    }
    live_auth_matches_account(account, live).then(|| {
        if account.codex_login.login_owner_id.is_none() && tokens.login_owner_id.is_none() {
            LoginEvidence::LegacyIdentity
        } else {
            // Without a shared grant, a new login owner might be a separate session.
            LoginEvidence::Ambiguous
        }
    })
}

pub(crate) fn live_auth_owner<'a>(
    store: &'a AccountsStore,
    live: &AuthDotJson,
) -> Result<Option<&'a StoredAccount>> {
    if live.tokens.is_none() {
        let mut matching = store
            .accounts
            .iter()
            .filter(|account| live_auth_matches_account(account, live));
        let first = matching.next();
        if let Some(second) = matching.next() {
            return Ok(first
                .into_iter()
                .chain(std::iter::once(second))
                .chain(matching)
                .find(|account| store.active_account_id.as_deref() == Some(account.id.as_str())));
        }
        return Ok(first);
    }
    let fingerprint = live
        .tokens
        .as_ref()
        .map(|tokens| refresh_fingerprint(&tokens.refresh_token));
    if let Some(owner) = fingerprint
        .as_ref()
        .filter(|fp| store.refresh_attempts.get(*fp) == Some(&RefreshAttempt::Superseded))
        .and_then(|fp| store.retired_refresh_owners.get(fp))
    {
        for other in &store.accounts {
            let evidence = login_evidence(other, live);
            anyhow::ensure!(
                evidence != Some(LoginEvidence::Conflict)
                    && (other.id == *owner
                        || !matches!(
                            evidence,
                            Some(LoginEvidence::Owner | LoginEvidence::RefreshGrant)
                        )),
                UNKNOWN_LIVE_LOGIN
            );
        }
        return Ok(store.accounts.iter().find(|account| &account.id == owner));
    }
    let mut best = None;
    let mut strength = None;
    let mut ambiguous = false;
    for account in &store.accounts {
        let Some(evidence) = login_evidence(account, live) else {
            continue;
        };
        anyhow::ensure!(evidence != LoginEvidence::Conflict, UNKNOWN_LIVE_LOGIN);
        if Some(evidence) > strength {
            best = Some(account);
            strength = Some(evidence);
            ambiguous = false;
        } else if Some(evidence) == strength {
            ambiguous = true;
        }
    }
    anyhow::ensure!(
        !ambiguous && strength != Some(LoginEvidence::Ambiguous),
        UNKNOWN_LIVE_LOGIN
    );
    Ok(best)
}

pub(crate) fn refresh_fingerprint(token: &str) -> String {
    format!("{:x}", Sha256::digest(token.as_bytes()))
}

pub(crate) fn account_refresh_fingerprint(account: &StoredAccount) -> Option<String> {
    match &account.auth_data {
        AuthData::ApiKey { .. } => None,
        AuthData::ChatGPT { refresh_token, .. } => Some(refresh_fingerprint(refresh_token)),
    }
}

#[cfg(test)]
pub(crate) fn sync_active_account_tokens(store: &mut AccountsStore, auth: &AuthDotJson) -> bool {
    if store.pending_auth_write.is_some() {
        return false;
    }
    let Some(id) = store.active_account_id.clone() else {
        return false;
    };
    let Ok(account) = resolve_saved_account(store, &id, Some(auth)) else {
        return false;
    };
    let Some(saved) = store.accounts.iter_mut().find(|saved| saved.id == id) else {
        return false;
    };
    let changed = super::account_auth_generation(saved).unwrap()
        != super::account_auth_generation(&account).unwrap();
    *saved = account;
    changed
}

/// Resolve a saved login against the same ownership rules used by passive access.
pub(crate) fn resolve_saved_account(
    store: &AccountsStore,
    account_id: &str,
    live: Option<&AuthDotJson>,
) -> Result<StoredAccount> {
    resolve_saved_account_with_policy(store, account_id, live, false)
}

fn resolve_saved_account_with_policy(
    store: &AccountsStore,
    account_id: &str,
    live: Option<&AuthDotJson>,
    allow_retired_live: bool,
) -> Result<StoredAccount> {
    let mut account = store
        .accounts
        .iter()
        .find(|account| account.id == account_id)
        .context("Account not found")?
        .clone();
    let Some(live) = live else { return Ok(account) };
    let owner = match live_auth_owner(store, live) {
        Ok(owner) => owner,
        Err(_) if login_evidence(&account, live).is_none() => return Ok(account),
        Err(error) => return Err(error),
    };
    if owner.is_none_or(|owner| owner.id != account_id) {
        return Ok(account);
    }

    adopt_live_tokens(&mut account, live, |fingerprint| {
        store.refresh_attempts.contains_key(fingerprint)
            || store.accounts.iter().any(|other| {
                other.id != account_id
                    && account_refresh_fingerprint(other).as_deref() == Some(fingerprint)
            })
    });
    let retired_live = live.tokens.as_ref().is_some_and(|tokens| {
        store
            .refresh_attempts
            .get(&refresh_fingerprint(&tokens.refresh_token))
            == Some(&RefreshAttempt::Superseded)
    });
    let established_retirement = retired_live
        && allow_retired_live
        && live.tokens.as_ref().is_some_and(|tokens| {
            let fingerprint = refresh_fingerprint(&tokens.refresh_token);
            account_refresh_fingerprint(&account).as_ref() != Some(&fingerprint)
                && (store
                    .retired_refresh_owners
                    .get(&fingerprint)
                    .is_some_and(|owner| owner == account_id)
                    || login_evidence(&account, live) == Some(LoginEvidence::Owner))
        });
    anyhow::ensure!(
        (!retired_live && super::account_represents_live(&account, live)?)
            || established_retirement,
        UNKNOWN_LIVE_LOGIN
    );
    Ok(account)
}

/// The caller holds the Switcher store lock. Save the new credential before
/// another operation can consume it and retire any superseded grant.
pub(crate) fn reconcile_saved_account(
    store: &mut AccountsStore,
    account_id: &str,
    live: Option<&AuthDotJson>,
) -> Result<StoredAccount> {
    reconcile_saved_account_with_policy(store, account_id, live, false)
}

pub(crate) fn reconcile_saved_account_for_switch(
    store: &mut AccountsStore,
    account_id: &str,
    live: Option<&AuthDotJson>,
) -> Result<StoredAccount> {
    reconcile_saved_account_with_policy(store, account_id, live, true)
}

fn reconcile_saved_account_with_policy(
    store: &mut AccountsStore,
    account_id: &str,
    live: Option<&AuthDotJson>,
    allow_retired_live: bool,
) -> Result<StoredAccount> {
    let account = resolve_saved_account_with_policy(store, account_id, live, allow_retired_live)?;
    let saved = store
        .accounts
        .iter_mut()
        .find(|saved| saved.id == account_id)
        .context("Account not found")?;
    let previous = account_refresh_fingerprint(saved);
    let changed = super::account_auth_generation(saved)?
        != super::account_auth_generation(&account)?
        || saved.codex_auth_mode != account.codex_auth_mode
        || saved.auth_last_refresh != account.auth_last_refresh;
    if changed {
        *saved = account.clone();
        if let Some(previous) = previous
            .filter(|previous| Some(previous) != account_refresh_fingerprint(&account).as_ref())
        {
            let attempt = store
                .refresh_attempts
                .entry(previous.clone())
                .or_insert(RefreshAttempt::Superseded);
            if *attempt == RefreshAttempt::Superseded {
                store
                    .retired_refresh_owners
                    .entry(previous)
                    .or_insert_with(|| account_id.to_owned());
            }
        }
        save_accounts(store)?;
    }
    Ok(account)
}

fn adopt_live_tokens(
    account: &mut StoredAccount,
    auth: &AuthDotJson,
    blocked: impl FnOnce(&str) -> bool,
) -> bool {
    let (
        Some(tokens),
        AuthData::ChatGPT {
            id_token,
            access_token,
            refresh_token,
            account_id,
        },
    ) = (auth.tokens.as_ref(), &mut account.auth_data)
    else {
        return false;
    };

    let next_account_id = tokens
        .account_id
        .clone()
        .or_else(|| parse_chatgpt_id_token_claims(&tokens.id_token).account_id);
    let same_tokens = *id_token == tokens.id_token
        && *access_token == tokens.access_token
        && *refresh_token == tokens.refresh_token;
    if !same_tokens {
        if blocked(&refresh_fingerprint(&tokens.refresh_token)) {
            return false;
        }
        use std::cmp::Ordering;

        let access_issuance = jwt_timestamp(&tokens.access_token, "iat")
            .zip(jwt_timestamp(access_token, "iat"))
            .map(|(live, saved)| live.cmp(&saved));
        let id_issuance = jwt_timestamp(&tokens.id_token, "iat")
            .zip(jwt_timestamp(id_token, "iat"))
            .map(|(live, saved)| live.cmp(&saved));
        // A workspace exchange keeps the ID token, grant, and refresh time.
        // The returned access token must explicitly identify the new route.
        let workspace_exchange = access_issuance == Some(Ordering::Equal)
            && *id_token == tokens.id_token
            && *refresh_token == tokens.refresh_token
            && tokens.account_id.is_some()
            && *account_id != next_account_id
            && parse_chatgpt_id_token_claims(&tokens.access_token).account_id == next_account_id
            && comparable_user_identity(id_token, &tokens.access_token) == Some(true);
        let issuance = access_issuance
            .filter(|order| *order != Ordering::Equal)
            .or_else(|| id_issuance.filter(|order| *order != Ordering::Equal));
        let newer = issuance.or_else(|| {
            auth.last_refresh
                .zip(account.auth_last_refresh)
                .map(|(live, saved)| live.cmp(&saved))
        }) == Some(Ordering::Greater);
        if !newer && !workspace_exchange {
            return false;
        }
    }

    let same_grant = *refresh_token == tokens.refresh_token;
    let claims = parse_chatgpt_id_token_claims(&tokens.id_token);
    if *account_id != next_account_id {
        account.plan_type = None;
        account.subscription_expires_at = None;
    }
    if claims.account_id == next_account_id {
        if claims.plan_type.is_some() {
            account.plan_type = claims.plan_type;
        }
        account.subscription_expires_at = claims
            .subscription_expires_at
            .or(account.subscription_expires_at);
    }
    if claims.email.is_some() {
        account.email = claims.email;
    }

    id_token.clone_from(&tokens.id_token);
    access_token.clone_from(&tokens.access_token);
    refresh_token.clone_from(&tokens.refresh_token);
    *account_id = next_account_id;
    account.auth_last_refresh = auth
        .last_refresh
        .or_else(|| {
            jwt_timestamp(&tokens.access_token, "iat")
                .and_then(|time| DateTime::from_timestamp(time, 0))
        })
        .or(account.auth_last_refresh.filter(|_| same_tokens));
    if !same_grant || tokens.login_owner_id.is_some() {
        account.codex_login.login_owner_id = tokens.login_owner_id.clone();
    }
    if !same_grant || tokens.oauth_provenance.is_some() {
        account.codex_login.oauth_provenance = tokens.oauth_provenance.clone();
    }
    if auth.auth_mode.is_some() {
        account.codex_auth_mode = auth.auth_mode.clone();
    }
    true
}

pub(crate) fn check_credential_path(path: &Path) -> Result<()> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error).context("Could not inspect credential file"),
    };
    anyhow::ensure!(
        metadata.is_file() && !metadata.file_type().is_symlink(),
        "Switcher requires a regular credential file without symbolic links"
    );
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        anyhow::ensure!(
            metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
            "Switcher does not support credential files managed by a reparse point"
        );
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        anyhow::ensure!(
            metadata.nlink() == 1,
            "Switcher does not support hard-linked credential files"
        );
    }
    Ok(())
}

pub(crate) fn write_credential_file(path: &Path, contents: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .context("Credential file has no parent directory")?;
    fs::create_dir_all(parent)?;
    check_credential_path(path)?;
    #[cfg(windows)]
    let mut temporary = super::storage_windows::replacement(path)?;
    #[cfg(not(windows))]
    let mut temporary = tempfile::Builder::new()
        .prefix(".credentials-")
        .suffix(".tmp")
        .tempfile_in(parent)?;

    temporary.write_all(contents)?;
    temporary.as_file().sync_all()?;
    // std::fs::rename can replace a file held open by a Windows reader.
    let mut temporary = temporary.into_temp_path();
    fs::rename(&temporary, path).context("Failed to atomically replace credential file")?;
    temporary.disable_cleanup(true);
    #[cfg(unix)]
    fs::File::open(parent)?.sync_all()?;
    Ok(())
}

/// Get the path to the codex-switcher config directory
pub fn get_config_dir() -> Result<PathBuf> {
    #[cfg(test)]
    {
        Ok(super::test_support::home_dir()?.join(".codex-switcher"))
    }

    #[cfg(not(test))]
    {
        let home = dirs::home_dir().context("Could not find home directory")?;
        Ok(home.join(".codex-switcher"))
    }
}

/// Get the path to accounts.json
pub fn get_accounts_file() -> Result<PathBuf> {
    Ok(get_config_dir()?.join("accounts.json"))
}

pub fn get_settings_file() -> Result<PathBuf> {
    Ok(get_config_dir()?.join("settings.json"))
}

/// Load the accounts store from disk
pub fn load_accounts() -> Result<AccountsStore> {
    let path = get_accounts_file()?;

    if !path.exists() {
        return Ok(AccountsStore::default());
    }

    let content = fs::read_to_string(&path)
        .with_context(|| format!("Failed to read accounts file: {}", path.display()))?;

    let store: AccountsStore = serde_json::from_str(&content)
        .with_context(|| format!("Failed to parse accounts file: {}", path.display()))?;

    Ok(store)
}

pub fn load_app_settings() -> Result<AppSettings> {
    let path = get_settings_file()?;

    if !path.exists() {
        return Ok(AppSettings::default());
    }

    let content = fs::read_to_string(&path)
        .with_context(|| format!("Failed to read settings file: {}", path.display()))?;

    let settings: AppSettings = serde_json::from_str(&content)
        .with_context(|| format!("Failed to parse settings file: {}", path.display()))?;

    Ok(settings)
}

pub fn save_app_settings(settings: &AppSettings) -> Result<()> {
    let path = get_settings_file()?;

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("Failed to create config directory: {}", parent.display()))?;
    }

    let content = serde_json::to_string_pretty(settings).context("Failed to serialize settings")?;
    fs::write(&path, content)
        .with_context(|| format!("Failed to write settings file: {}", path.display()))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let perms = fs::Permissions::from_mode(0o600);
        fs::set_permissions(&path, perms)?;
    }

    Ok(())
}

/// Save the accounts store to disk
pub fn save_accounts(store: &AccountsStore) -> Result<()> {
    let path = get_accounts_file()?;

    let content = serde_json::to_vec_pretty(store).context("Failed to serialize accounts store")?;
    write_credential_file(&path, &content).context("Failed to write accounts file")
}

/// Add a new account to the store
pub fn add_account(account: StoredAccount) -> Result<StoredAccount> {
    let mut store = load_accounts()?;

    let stored = add_account_to_store(&mut store, account)?;
    save_accounts(&store)?;
    Ok(stored)
}

fn add_account_to_store(
    store: &mut AccountsStore,
    mut account: StoredAccount,
) -> Result<StoredAccount> {
    // Check for duplicate names
    if store.accounts.iter().any(|a| a.name == account.name) {
        anyhow::bail!("An account with name '{}' already exists", account.name);
    }

    let original_recovery = account_refresh_fingerprint(&account)
        .filter(|fingerprint| store.slim_import_recovery.contains_key(fingerprint));
    if let Some(original) = &original_recovery {
        restore_slim_import(&mut account, &store.slim_import_recovery[original])?;
    }
    if let Some(fingerprint) = account_refresh_fingerprint(&account) {
        let pending_for_other_import =
            store
                .slim_import_recovery
                .iter()
                .any(|(original, pending)| {
                    Some(original) != original_recovery.as_ref()
                        && refresh_fingerprint(&pending.refresh_token) == fingerprint
                });
        anyhow::ensure!(!pending_for_other_import && !store.refresh_attempts.contains_key(&fingerprint)
            && !store.accounts.iter().any(|existing| {
                account_refresh_fingerprint(existing).as_ref() == Some(&fingerprint)
            }), "This refresh credential was already used or is already saved. Sign in again to add a new login");
    }
    if let Some(original) = original_recovery {
        store.slim_import_recovery.remove(&original);
        store
            .retired_refresh_owners
            .insert(original, account.id.clone());
    }
    let account_clone = account.clone();
    store.accounts.push(account);
    Ok(account_clone)
}

fn restore_slim_import(
    account: &mut StoredAccount,
    pending: &crate::types::SlimImportRecovery,
) -> Result<()> {
    let AuthData::ChatGPT {
        id_token,
        access_token,
        refresh_token,
        account_id,
    } = &mut account.auth_data
    else {
        anyhow::bail!("The original ChatGPT auth.json is required to recover this slim import");
    };
    let recovered_workspace = parse_chatgpt_id_token_claims(&pending.access_token).account_id;
    anyhow::ensure!(
        comparable_user_identity(id_token, &pending.access_token) != Some(false)
            && account_id
                .as_ref()
                .zip(recovered_workspace.as_ref())
                .is_none_or(|(selected, recovered)| selected == recovered),
        "The original ChatGPT user or workspace does not match the recovered credentials"
    );
    access_token.clone_from(&pending.access_token);
    refresh_token.clone_from(&pending.refresh_token);
    account.auth_last_refresh = Some(pending.refreshed_at);
    Ok(())
}

/// Remove an account by ID
pub fn remove_account(account_id: &str) -> Result<()> {
    let mut store = load_accounts()?;

    let initial_len = store.accounts.len();
    store.accounts.retain(|a| a.id != account_id);

    if store.accounts.len() == initial_len {
        anyhow::bail!("Account not found: {account_id}");
    }

    if store
        .pending_auth_write
        .as_ref()
        .is_some_and(|pending| pending.account_id == account_id)
    {
        // The user explicitly removed the intended target of an incomplete switch.
        store.pending_auth_write = None;
    }

    // Deleting a saved profile does not install a different login.
    if store.active_account_id.as_deref() == Some(account_id) {
        store.active_account_id = None;
    }

    save_accounts(&store)?;
    Ok(())
}

/// Get an account by ID
pub fn get_account(account_id: &str) -> Result<Option<StoredAccount>> {
    let store = load_accounts()?;
    Ok(store.accounts.into_iter().find(|a| a.id == account_id))
}

pub(crate) fn active_account_for_store(store: &AccountsStore) -> Result<Option<StoredAccount>> {
    let Some(live) = super::read_current_auth()? else {
        return Ok(None);
    };
    let Some(owner) = live_auth_owner(store, &live)? else {
        return Ok(None);
    };
    let account = resolve_saved_account(store, &owner.id, Some(&live))?;
    Ok(Some(account))
}

/// Get the currently active account.
pub fn get_active_account() -> Result<Option<StoredAccount>> {
    active_account_for_store(&load_accounts()?)
}

/// Update an account's metadata (name, email, plan_type, subscription expiry)
pub fn update_account_metadata(
    account_id: &str,
    name: Option<String>,
    email: Option<String>,
    plan_type: Option<String>,
    subscription_expires_at: Option<Option<DateTime<Utc>>>,
) -> Result<StoredAccount> {
    let mut store = load_accounts()?;

    // Check for duplicate names first (if renaming)
    if let Some(ref new_name) = name {
        if store
            .accounts
            .iter()
            .any(|a| a.id != account_id && a.name == *new_name)
        {
            anyhow::bail!("An account with name '{new_name}' already exists");
        }
    }

    // Now find and update the account
    let account = store
        .accounts
        .iter_mut()
        .find(|a| a.id == account_id)
        .context("Account not found")?;

    let mut changed = false;

    if let Some(new_name) = name {
        if account.name != new_name {
            account.name = new_name;
            changed = true;
        }
    }

    if let Some(new_email) = email {
        if account.email.as_ref() != Some(&new_email) {
            account.email = Some(new_email);
            changed = true;
        }
    }

    if let Some(new_plan_type) = plan_type {
        if account.plan_type.as_ref() != Some(&new_plan_type) {
            account.plan_type = Some(new_plan_type);
            changed = true;
        }
    }

    if let Some(subscription_expires_at) = subscription_expires_at {
        if account.subscription_expires_at != subscription_expires_at {
            account.subscription_expires_at = subscription_expires_at;
            changed = true;
        }
    }

    let updated = account.clone();
    if changed {
        save_accounts(&store)?;
        println!("[Account] Saved updated metadata for: {}", updated.name);
    }
    Ok(updated)
}

/// Get the list of masked account IDs
pub fn get_masked_account_ids() -> Result<Vec<String>> {
    let store = load_accounts()?;
    Ok(store.masked_account_ids.clone())
}

/// Set the list of masked account IDs
pub fn set_masked_account_ids(ids: Vec<String>) -> Result<()> {
    let mut store = load_accounts()?;
    store.masked_account_ids = ids;
    save_accounts(&store)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{add_account_to_store, sync_active_account_tokens};
    use crate::types::{AccountsStore, AuthData, AuthDotJson, StoredAccount, TokenData};
    use base64::Engine;

    fn account(name: &str, account_id: &str, suffix: &str) -> StoredAccount {
        StoredAccount::new_chatgpt(
            name.into(),
            None,
            None,
            None,
            id_token_with_account_id(account_id, suffix),
            format!("access-{suffix}"),
            format!("refresh-{suffix}"),
            Some(account_id.into()),
        )
    }

    fn auth(account_id: &str, suffix: &str) -> AuthDotJson {
        AuthDotJson {
            openai_api_key: None,
            tokens: Some(TokenData {
                id_token: id_token_with_account_id(account_id, suffix),
                access_token: format!("access-{suffix}"),
                refresh_token: format!("refresh-{suffix}"),
                account_id: Some(account_id.into()),
                ..Default::default()
            }),
            last_refresh: None,
            ..Default::default()
        }
    }

    fn refresh_token(account: &StoredAccount) -> &str {
        match &account.auth_data {
            AuthData::ChatGPT { refresh_token, .. } => refresh_token,
            AuthData::ApiKey { .. } => panic!("expected ChatGPT account"),
        }
    }

    fn id_token_with_account_id(account_id: &str, suffix: &str) -> String {
        let issued_at = if suffix == "a2" { 20 } else { 10 };
        let payload = serde_json::json!({
            "sub": "synthetic-user",
            "iat": issued_at,
            "https://api.openai.com/auth": {"chatgpt_account_id": account_id}
        })
        .to_string();
        let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(payload);
        format!("header.{encoded}.{suffix}")
    }

    #[test]
    fn adding_account_does_not_change_the_active_account() {
        let active = StoredAccount::new_api_key("A".into(), "sk-a".into());
        let active_id = active.id.clone();
        let stores = [
            AccountsStore::default(),
            AccountsStore {
                accounts: vec![active],
                active_account_id: Some(active_id),
                ..AccountsStore::default()
            },
        ];

        for mut store in stores {
            let expected_active_id = store.active_account_id.clone();

            add_account_to_store(
                &mut store,
                StoredAccount::new_api_key("B".into(), "sk-b".into()),
            )
            .unwrap();

            assert_eq!(store.active_account_id, expected_active_id);
        }
    }

    #[test]
    fn preserves_rotated_tokens_before_switching_away_and_back() {
        let account_a = account("A", "workspace-a", "a1");
        let account_a_id = account_a.id.clone();
        let account_b = account("B", "workspace-b", "b1");
        let account_b_id = account_b.id.clone();
        let mut store = AccountsStore {
            accounts: vec![account_a, account_b],
            active_account_id: Some(account_a_id.clone()),
            ..AccountsStore::default()
        };

        assert!(!sync_active_account_tokens(
            &mut store,
            &auth("workspace-b", "wrong-account")
        ));
        assert_eq!(refresh_token(&store.accounts[0]), "refresh-a1");

        let mut auth_without_top_level_id = auth("workspace-b", "missing-id");
        let tokens = auth_without_top_level_id.tokens.as_mut().unwrap();
        tokens.id_token = id_token_with_account_id("workspace-b", "signature");
        tokens.account_id = None;
        assert!(!sync_active_account_tokens(
            &mut store,
            &auth_without_top_level_id
        ));
        assert_eq!(refresh_token(&store.accounts[0]), "refresh-a1");

        let mut auth_without_identity = auth("workspace-a", "unknown");
        let tokens = auth_without_identity.tokens.as_mut().unwrap();
        tokens.account_id = None;
        tokens.id_token = "opaque-id-token".into();
        assert!(!sync_active_account_tokens(
            &mut store,
            &auth_without_identity
        ));
        assert_eq!(refresh_token(&store.accounts[0]), "refresh-a1");

        assert!(sync_active_account_tokens(
            &mut store,
            &auth("workspace-a", "a2")
        ));
        store.active_account_id = Some(account_b_id);

        let restored_a = store
            .accounts
            .iter()
            .find(|account| account.id == account_a_id)
            .unwrap();
        let AuthData::ChatGPT { refresh_token, .. } = &restored_a.auth_data else {
            panic!("expected ChatGPT account");
        };
        assert_eq!(refresh_token, "refresh-a2");
    }

    #[test]
    fn rejects_live_tokens_when_stored_account_identity_is_unknown() {
        let mut account = account("A", "workspace-a", "a1");
        let account_id = account.id.clone();
        let AuthData::ChatGPT {
            id_token,
            account_id: chatgpt_account_id,
            ..
        } = &mut account.auth_data
        else {
            panic!("expected ChatGPT account");
        };
        *id_token = "opaque-id-token".into();
        *chatgpt_account_id = None;

        let mut store = AccountsStore {
            accounts: vec![account],
            active_account_id: Some(account_id),
            ..AccountsStore::default()
        };

        assert!(!sync_active_account_tokens(
            &mut store,
            &auth("workspace-a", "a2")
        ));
        assert_eq!(refresh_token(&store.accounts[0]), "refresh-a1");
    }

    #[test]
    fn derives_stored_identity_from_id_token_and_backfills_account_id() {
        let mut account = account("A", "workspace-a", "a1");
        let account_id = account.id.clone();
        let AuthData::ChatGPT {
            id_token,
            account_id: chatgpt_account_id,
            ..
        } = &mut account.auth_data
        else {
            panic!("expected ChatGPT account");
        };
        *id_token = id_token_with_account_id("workspace-a", "stored");
        *chatgpt_account_id = None;

        let mut store = AccountsStore {
            accounts: vec![account],
            active_account_id: Some(account_id),
            ..AccountsStore::default()
        };

        assert!(sync_active_account_tokens(
            &mut store,
            &auth("workspace-a", "a2")
        ));
        let AuthData::ChatGPT { account_id, .. } = &store.accounts[0].auth_data else {
            panic!("expected ChatGPT account");
        };
        assert_eq!(account_id.as_deref(), Some("workspace-a"));
        assert_eq!(refresh_token(&store.accounts[0]), "refresh-a2");
    }
    #[test]
    fn workspace_id_cannot_override_a_different_user() {
        let mut saved = account("A", "shared-workspace", "a1");
        let AuthData::ChatGPT { id_token, .. } = &mut saved.auth_data else {
            panic!("expected ChatGPT credentials");
        };
        *id_token = test_id_token("alice@example.com", 10);
        let mut store = AccountsStore {
            active_account_id: Some(saved.id.clone()),
            accounts: vec![saved],
            ..AccountsStore::default()
        };
        let mut live = auth("shared-workspace", "b1");
        live.tokens.as_mut().unwrap().id_token = test_id_token("bob@example.com", 20);

        assert!(!sync_active_account_tokens(&mut store, &live));
        assert_eq!(refresh_token(&store.accounts[0]), "refresh-a1");
    }

    #[test]
    fn older_live_access_cannot_replace_saved_rotation() {
        let mut saved = account("A", "shared-workspace", "a2");
        let AuthData::ChatGPT {
            id_token,
            access_token,
            ..
        } = &mut saved.auth_data
        else {
            panic!("expected ChatGPT credentials");
        };
        *id_token = test_id_token("alice@example.com", 20);
        access_token.clone_from(id_token);
        let mut store = AccountsStore {
            active_account_id: Some(saved.id.clone()),
            accounts: vec![saved],
            ..AccountsStore::default()
        };
        let mut live = auth("shared-workspace", "a1");
        let tokens = live.tokens.as_mut().unwrap();
        tokens.id_token = test_id_token("alice@example.com", 10);
        tokens.access_token.clone_from(&tokens.id_token);

        assert!(!sync_active_account_tokens(&mut store, &live));
        assert_eq!(refresh_token(&store.accounts[0]), "refresh-a2");
    }

    fn test_id_token(email: &str, issued_at: i64) -> String {
        let claims = serde_json::json!({"email": email, "iat": issued_at});
        let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims.to_string());
        format!("header.{encoded}.signature")
    }
}
