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

/// Workspace membership alone does not identify the signed-in ChatGPT user.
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
            let Some(tokens) = live
                .tokens
                .as_ref()
                .filter(|_| live.openai_api_key.is_none())
            else {
                return false;
            };
            let stored = parse_chatgpt_id_token_claims(id_token);
            let current = parse_chatgpt_id_token_claims(&tokens.id_token);
            let stored_workspace = stored.account_id.as_ref().or(account_id.as_ref());
            let current_workspace = current.account_id.as_ref().or(tokens.account_id.as_ref());
            if stored_workspace != current_workspace {
                return false;
            }
            if stored_workspace.is_none() {
                return id_token == &tokens.id_token;
            }
            // Compare stable user claims when both credentials have them.
            if let Some((a, b)) = stored.user_id.as_ref().zip(current.user_id.as_ref()) {
                return a == b;
            }
            if let Some((a, b)) = stored.subject.as_ref().zip(current.subject.as_ref()) {
                return a == b;
            }
            if let Some((a, b)) = stored.email.as_ref().zip(current.email.as_ref()) {
                return !a.is_empty() && a.eq_ignore_ascii_case(b);
            }
            id_token == &tokens.id_token
        }
    }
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
    store
        .active_account_id
        .clone()
        .is_some_and(|id| sync_saved_account_tokens(store, &id, auth))
}

/// The caller holds the Switcher store lock. Match the login itself because
/// imports and deletions can leave the active pointer empty or out of date.
pub(crate) fn reconcile_saved_account(
    store: &mut AccountsStore,
    account_id: &str,
    live: Option<&AuthDotJson>,
) -> Result<StoredAccount> {
    if let Some(auth) = live {
        if sync_saved_account_tokens(store, account_id, auth) {
            save_accounts(store)?;
        }
    }
    let account = store
        .accounts
        .iter()
        .find(|account| account.id == account_id)
        .context("Account not found")?;
    if let Some(auth) = live {
        anyhow::ensure!(!live_generation_unresolved(store, account, auth)?,
            "Switcher could not determine which Codex credentials are current. Sign in again before continuing");
    }
    Ok(account.clone())
}

fn sync_saved_account_tokens(
    store: &mut AccountsStore,
    account_id: &str,
    auth: &AuthDotJson,
) -> bool {
    if store.pending_auth_write.is_some() {
        return false;
    }
    let Some(index) = store
        .accounts
        .iter()
        .position(|account| account.id == account_id)
    else {
        return false;
    };
    let others_hold_live_token = auth.tokens.as_ref().is_some_and(|tokens| {
        store.accounts.iter().any(|other| {
            other.id != account_id
                && matches!(&other.auth_data, AuthData::ChatGPT { refresh_token, .. }
                if *refresh_token == tokens.refresh_token)
        })
    });
    let account = &mut store.accounts[index];
    let previous = account_refresh_fingerprint(account);
    let blocked =
        |candidate: &str| others_hold_live_token || store.refresh_attempts.contains_key(candidate);
    if !adopt_live_tokens(account, auth, blocked) {
        return false;
    }
    if let Some(previous) =
        previous.filter(|before| Some(before) != account_refresh_fingerprint(account).as_ref())
    {
        store
            .refresh_attempts
            .entry(previous)
            .or_insert(RefreshAttempt::Superseded);
    }
    true
}

pub(crate) fn adopt_live_tokens(
    account: &mut StoredAccount,
    auth: &AuthDotJson,
    blocked: impl FnOnce(&str) -> bool,
) -> bool {
    if !live_auth_matches_account(account, auth) {
        return false;
    }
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
    let next_account_id = parse_chatgpt_id_token_claims(&tokens.id_token)
        .account_id
        .or_else(|| tokens.account_id.clone());
    let same_tokens = *id_token == tokens.id_token
        && *access_token == tokens.access_token
        && *refresh_token == tokens.refresh_token;
    if same_tokens {
        let changed = *account_id != next_account_id;
        *account_id = next_account_id;
        return changed;
    }
    if blocked(&refresh_fingerprint(&tokens.refresh_token)) {
        return false;
    }

    let newer = [
        (
            jwt_timestamp(access_token, "iat"),
            jwt_timestamp(&tokens.access_token, "iat"),
        ),
        (
            jwt_timestamp(access_token, "exp"),
            jwt_timestamp(&tokens.access_token, "exp"),
        ),
        (
            jwt_timestamp(id_token, "iat"),
            jwt_timestamp(&tokens.id_token, "iat"),
        ),
        (
            account
                .auth_last_refresh
                .map(|time| time.timestamp_millis()),
            auth.last_refresh.map(|time| time.timestamp_millis()),
        ),
    ]
    .into_iter()
    .filter_map(|(saved, live)| saved.zip(live));
    let mut newer_found = false;
    for (saved, live) in newer {
        if live < saved {
            return false;
        }
        newer_found |= live > saved;
    }
    if !newer_found {
        return false;
    }

    id_token.clone_from(&tokens.id_token);
    access_token.clone_from(&tokens.access_token);
    refresh_token.clone_from(&tokens.refresh_token);
    *account_id = next_account_id;
    account.auth_last_refresh = auth.last_refresh;
    true
}

/// If Codex and Switcher still show different credentials for the same
/// identity after reconciliation, Switcher must establish which is current
/// before refreshing or discarding either copy.
pub(crate) fn live_generation_unresolved(
    store: &AccountsStore,
    account: &StoredAccount,
    live: &AuthDotJson,
) -> Result<bool> {
    let Some(tokens) = live.tokens.as_ref() else {
        return Ok(false);
    };
    if !live_auth_matches_account(account, live)
        || super::account_auth_generation(account)? == super::auth_generation(live)?
    {
        return Ok(false);
    }
    // Switcher already knows this exact live credential was superseded.
    Ok(store
        .refresh_attempts
        .get(&refresh_fingerprint(&tokens.refresh_token))
        != Some(&RefreshAttempt::Superseded))
}

pub(crate) fn write_credential_file(path: &Path, contents: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .context("Credential file has no parent directory")?;
    fs::create_dir_all(parent)?;
    let temporary = parent.join(format!(".credentials-{}.tmp", uuid::Uuid::new_v4()));
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }

    let mut file = options.open(&temporary)?;
    let result = (|| -> std::io::Result<()> {
        let written = file.write_all(contents).and_then(|()| file.sync_all());
        drop(file);
        written?;
        fs::rename(&temporary, path)?;
        #[cfg(unix)]
        fs::File::open(parent)?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result.with_context(|| format!("Failed to atomically replace {}", path.display()))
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
    account: StoredAccount,
) -> Result<StoredAccount> {
    // Check for duplicate names
    if store.accounts.iter().any(|a| a.name == account.name) {
        anyhow::bail!("An account with name '{}' already exists", account.name);
    }

    if let Some(fingerprint) = account_refresh_fingerprint(&account) {
        anyhow::ensure!(!store.refresh_attempts.contains_key(&fingerprint)
            && !store.accounts.iter().any(|existing| {
                account_refresh_fingerprint(existing).as_ref() == Some(&fingerprint)
            }), "This refresh credential was already used or is already saved. Sign in again to add a new login");
    }
    let account_clone = account.clone();
    store.accounts.push(account);
    Ok(account_clone)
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

    // If we removed the active account, clear it or set to first available
    if store.active_account_id.as_deref() == Some(account_id) {
        store.active_account_id = store.accounts.first().map(|a| a.id.clone());
    }

    save_accounts(&store)?;
    Ok(())
}

/// Get an account by ID
pub fn get_account(account_id: &str) -> Result<Option<StoredAccount>> {
    let store = load_accounts()?;
    Ok(store.accounts.into_iter().find(|a| a.id == account_id))
}

/// Get the currently active account
pub fn get_active_account() -> Result<Option<StoredAccount>> {
    let store = load_accounts()?;
    let active_id = match &store.active_account_id {
        Some(id) => id,
        None => return Ok(None),
    };
    Ok(store.accounts.into_iter().find(|a| a.id == *active_id))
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
            }),
            last_refresh: None,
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
