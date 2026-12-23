//! Account switching logic - writes credentials to ~/.codex/auth.json

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};

use crate::types::{
    jwt_timestamp, parse_chatgpt_id_token_claims, AccountsStore, AuthData, AuthDotJson, AuthMode,
    ChatGptLogin, OAuthProvenance, PendingAuthWrite, StoredAccount, TokenData,
};

/// Get the official Codex home directory
pub fn get_codex_home() -> Result<PathBuf> {
    #[cfg(test)]
    {
        Ok(super::test_support::home_dir()?.join(".codex"))
    }

    #[cfg(not(test))]
    {
        // Check for CODEX_HOME environment variable first
        if let Some(codex_home) = std::env::var_os("CODEX_HOME").filter(|path| !path.is_empty()) {
            return Ok(PathBuf::from(codex_home));
        }

        let home = dirs::home_dir().context("Could not find home directory")?;
        Ok(home.join(".codex"))
    }
}

/// Resolve the credential file as an absolute path, including when CODEX_HOME is relative.
pub fn get_codex_auth_file() -> Result<PathBuf> {
    let home = std::path::absolute(get_codex_home()?)?;
    let home = match home.canonicalize() {
        Ok(path) => path,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => home,
        Err(error) => return Err(error).context("Could not resolve Codex home"),
    };
    Ok(home.join("auth.json"))
}

pub(crate) fn check_file_auth_storage(path: &Path) -> Result<()> {
    let config = path.with_file_name("config.toml");
    match fs::read_to_string(config) {
        Ok(contents) => {
            let config: toml::Table = contents.parse().map_err(|_| {
                anyhow::anyhow!(
                    "Could not parse Codex config.toml to verify file-backed credential storage"
                )
            })?;
            anyhow::ensure!(
                config.get("cli_auth_credentials_store").is_none_or(|mode| mode.as_str() == Some("file")),
                "Switcher requires file-backed Codex credentials. Set cli_auth_credentials_store to file"
            );
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error).context("Could not check Codex credential storage configuration")
        }
    }
    Ok(())
}

pub(crate) fn validate_oauth_provenance(provenance: Option<&OAuthProvenance>) -> Result<()> {
    anyhow::ensure!(
        provenance.is_none_or(
            |value| value.issuer.trim_end_matches('/') == super::DEFAULT_ISSUER
                && value.client_id == super::CLIENT_ID
        ),
        "Switcher does not support this Codex OAuth issuer or client"
    );
    Ok(())
}

fn validate_auth(auth: &AuthDotJson) -> Result<()> {
    let has_api_key = auth
        .openai_api_key
        .as_ref()
        .is_some_and(|key| !key.trim().is_empty());
    anyhow::ensure!(
        ![
            "agent_identity",
            "personal_access_token",
            "bedrock_api_key",
            "bedrock_access_keys"
        ]
        .iter()
        .any(|field| auth.extra.get(*field).is_some_and(|value| !value.is_null()))
            && auth.tokens.as_ref().is_none_or(|tokens| {
                !tokens.id_token.is_empty()
                    && !tokens.refresh_token.trim().is_empty()
                    && tokens
                        .login_owner_id
                        .as_ref()
                        .is_none_or(|id| !id.trim().is_empty())
            })
            && match auth.auth_mode.as_deref() {
                None => !(has_api_key && auth.tokens.is_some()),
                Some("apikey") => has_api_key && auth.tokens.is_none(),
                Some("chatgpt") => !has_api_key && auth.tokens.is_some(),
                _ => false,
            },
        "Switcher does not support this Codex authentication mode or attached credential"
    );
    validate_oauth_provenance(
        auth.tokens
            .as_ref()
            .and_then(|tokens| tokens.oauth_provenance.as_ref()),
    )
}

pub(crate) fn validate_saved_auth(account: &StoredAccount) -> Result<()> {
    let auth = create_auth_json(account);
    anyhow::ensure!(
        matches!(
            (&account.auth_data, account.auth_mode),
            (AuthData::ApiKey { .. }, AuthMode::ApiKey)
                | (AuthData::ChatGPT { .. }, AuthMode::ChatGPT)
        ),
        "Saved account authentication mode does not match its credentials"
    );
    anyhow::ensure!(
        auth.openai_api_key
            .as_ref()
            .is_none_or(|key| !key.trim().is_empty()),
        "Saved API key is empty"
    );
    validate_auth(&auth)
}

pub(crate) fn check_live_auth_replaceable(path: &Path, auth: Option<&AuthDotJson>) -> Result<()> {
    anyhow::ensure!(
        auth.is_none_or(|auth| auth.extra.values().all(serde_json::Value::is_null)),
        "Codex auth.json contains additional settings that Switcher cannot safely replace"
    );
    super::storage::check_credential_path(path)?;
    #[cfg(windows)]
    super::storage_windows::check_destination(path)
        .context("Could not verify Codex credential permissions")?;
    Ok(())
}

pub(crate) fn lock_codex_auth(path: &Path) -> Result<fs::File> {
    let home = path
        .parent()
        .context("Codex auth file has no home directory")?;
    fs::create_dir_all(home)?;
    let lock_path = home.join("auth.lock");
    super::storage::check_credential_path(&lock_path)?;
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_path)
        .context("Could not open Codex auth.lock")?;
    lock.try_lock()
        .context("Could not lock Codex credentials. Try again when Codex finishes updating them")?;
    Ok(lock)
}

/// Write a login while the caller holds Codex's auth.lock.
fn write_auth_file(path: &Path, account: &StoredAccount) -> Result<()> {
    validate_saved_auth(account)?;
    let content = serde_json::to_vec_pretty(&create_auth_json(account))
        .context("Failed to serialize auth.json")?;
    super::storage::write_credential_file(path, &content)
        .context("Failed to synchronize Codex auth.json")
}

#[cfg(test)]
pub fn switch_to_account(account: &StoredAccount) -> Result<()> {
    let path = get_codex_auth_file()?;
    let _lock = lock_codex_auth(&path)?;
    write_auth_file(&path, account)
}

pub(crate) fn auth_generation(auth: &AuthDotJson) -> Result<String> {
    let tokens = auth.tokens.as_ref().map(|tokens| {
        let account_id = tokens
            .account_id
            .clone()
            .or_else(|| parse_chatgpt_id_token_claims(&tokens.id_token).account_id);
        (
            &tokens.id_token,
            &tokens.access_token,
            &tokens.refresh_token,
            account_id,
        )
    });
    let api_key = auth
        .openai_api_key
        .as_ref()
        .filter(|key| !key.trim().is_empty());
    let mut credentials = serde_json::to_vec(&(api_key, tokens))?;
    if let Some(tokens) = &auth.tokens {
        if tokens.login_owner_id.is_some() || tokens.oauth_provenance.is_some() {
            credentials.extend(serde_json::to_vec(&(
                &tokens.login_owner_id,
                &tokens.oauth_provenance,
            ))?);
        }
    }
    Ok(format!("{:x}", Sha256::digest(credentials)))
}

pub(crate) fn live_auth_generation(auth: Option<&AuthDotJson>) -> Result<Option<String>> {
    auth.map(|auth| {
        let credentials = auth_generation(auth)?;
        if auth.auth_mode.is_none() && auth.extra.is_empty() {
            return Ok(credentials);
        }
        let document = serde_json::to_vec(&(credentials, &auth.auth_mode, &auth.extra))?;
        Ok(format!("{:x}", Sha256::digest(document)))
    })
    .transpose()
}

// Frontends compare these revisions for change detection. The process-local
// salt keeps the identifier distinct from persistent credential fingerprints.
pub(crate) fn credential_revision(input: &[u8]) -> String {
    static SALT: LazyLock<[u8; 32]> = LazyLock::new(rand::random::<[u8; 32]>);
    let mut digest = Sha256::new();
    digest.update(*SALT);
    digest.update(input);
    format!("{:x}", digest.finalize())
}

pub(crate) fn account_credential_revision(account: &StoredAccount) -> Option<String> {
    if !matches!(account.auth_data, AuthData::ChatGPT { .. }) {
        return None;
    }
    account_auth_generation(account)
        .ok()
        .map(|generation| credential_revision(generation.as_bytes()))
}

pub(crate) fn account_auth_generation(account: &StoredAccount) -> Result<String> {
    auth_generation(&create_auth_json(account))
}

/// A supported legacy client may omit metadata while holding the same grant.
pub(crate) fn account_represents_live(account: &StoredAccount, auth: &AuthDotJson) -> Result<bool> {
    let mut live = auth.clone();
    if let (AuthData::ChatGPT { refresh_token, .. }, Some(tokens)) =
        (&account.auth_data, live.tokens.as_mut())
    {
        if *refresh_token == tokens.refresh_token {
            tokens.login_owner_id = tokens
                .login_owner_id
                .take()
                .or_else(|| account.codex_login.login_owner_id.clone());
            tokens.oauth_provenance = tokens
                .oauth_provenance
                .take()
                .or_else(|| account.codex_login.oauth_provenance.clone());
        }
    }
    Ok(account_auth_generation(account)? == auth_generation(&live)?)
}

pub(crate) fn stage_auth_write(
    store: &mut AccountsStore,
    account_id: &str,
    path: &Path,
    previous_generation: Option<String>,
    activate: bool,
) -> Result<()> {
    store.pending_auth_write = Some(PendingAuthWrite {
        account_id: account_id.to_string(),
        path: path.to_path_buf(),
        previous_generation,
        activate,
    });
    super::save_accounts(store)
}

pub(crate) fn finish_pending_auth_write(store: &mut AccountsStore) -> Result<()> {
    finish_pending_auth_write_with(store, ensure_auth_consumers_stopped, write_auth_file)
}

fn finish_pending_auth_write_with(
    store: &mut AccountsStore,
    ensure_idle: impl FnOnce() -> Result<()>,
    replace_auth: impl FnOnce(&Path, &StoredAccount) -> Result<()>,
) -> Result<()> {
    let Some(pending) = store.pending_auth_write.clone() else {
        return Ok(());
    };
    let path = get_codex_auth_file()?;
    check_file_auth_storage(&path)?;
    // Older journals used an uncanonicalized absolute path. Relative journals are
    // unsafe to replay because their original working directory was not recorded.
    let same_home = pending.path == path
        || (pending.path.is_absolute()
            && pending.path.file_name() == path.file_name()
            && pending
                .path
                .parent()
                .and_then(|home| home.canonicalize().ok())
                .as_deref()
                == path.parent());
    anyhow::ensure!(same_home,
        "A credential update is pending in a different or unverified Codex home. Finish it there or remove and re-add the affected saved login");
    let target = store
        .accounts
        .iter_mut()
        .find(|account| account.id == pending.account_id)
        .context("The account for a pending Codex credential update is missing")?;
    let expected_after_write = live_auth_generation(Some(&create_auth_json(target)))?;
    let live = read_auth_file(&path)?;
    let initially_target = live
        .as_ref()
        .map(|auth| account_represents_live(target, auth))
        .transpose()?
        .unwrap_or(false);
    if !initially_target {
        ensure_idle()?;
    }
    // Hold Codex's own lock for the final compare, replace, and journal commit.
    let _lock = lock_codex_auth(&path)?;
    let current_path = get_codex_auth_file()?;
    let actual_parent = path.parent().and_then(|home| home.canonicalize().ok());
    anyhow::ensure!(
        current_path == path
            || (actual_parent.as_deref() == current_path.parent()
                && current_path.file_name() == path.file_name()),
        "Codex home changed during the credential update"
    );
    check_file_auth_storage(&current_path)?;
    let live = read_auth_file(&current_path)?;
    let current = live_auth_generation(live.as_ref())?;

    if current != expected_after_write {
        if current != pending.previous_generation || (!pending.activate && live.is_none()) {
            store.pending_auth_write = None;
            super::save_accounts(store)?;
            anyhow::bail!(
                "Codex credentials changed during the update. Review the active account and retry"
            );
        }
        // If the initial snapshot was already the target, it was a metadata-only
        // repair. Any later write must still pass the process guard.
        if !live
            .as_ref()
            .map(|auth| account_represents_live(target, auth))
            .transpose()?
            .unwrap_or(false)
        {
            anyhow::ensure!(
                !initially_target,
                "Codex credentials changed during the update. Review the active account and retry"
            );
            check_live_auth_replaceable(&current_path, live.as_ref())?;
            replace_auth(&current_path, target)?;
        }
    }

    if pending.activate {
        target.last_used_at = Some(Utc::now());
    }
    store.active_account_id = Some(pending.account_id);
    store.pending_auth_write = None;
    super::save_accounts(store)
}

pub(crate) fn ensure_auth_consumers_stopped() -> Result<()> {
    // Unit tests must never query processes belonging to the real user.
    #[cfg(not(test))]
    crate::commands::process::ensure_codex_auth_idle().map_err(anyhow::Error::msg)?;
    Ok(())
}

/// Create an AuthDotJson structure from a StoredAccount
pub(crate) fn create_auth_json(account: &StoredAccount) -> AuthDotJson {
    match &account.auth_data {
        AuthData::ApiKey { key } => AuthDotJson {
            openai_api_key: Some(key.clone()),
            tokens: None,
            auth_mode: account.codex_auth_mode.clone(),
            ..Default::default()
        },
        AuthData::ChatGPT {
            id_token,
            access_token,
            refresh_token,
            account_id,
        } => AuthDotJson {
            openai_api_key: None,
            tokens: Some(TokenData {
                id_token: id_token.clone(),
                access_token: access_token.clone(),
                refresh_token: refresh_token.clone(),
                account_id: account_id.clone(),
                login_owner_id: account.codex_login.login_owner_id.clone(),
                oauth_provenance: account.codex_login.oauth_provenance.clone(),
            }),
            auth_mode: account.codex_auth_mode.clone(),
            last_refresh: account.auth_last_refresh.or_else(|| {
                jwt_timestamp(access_token, "iat")
                    .and_then(|time| DateTime::from_timestamp(time, 0))
            }),
            ..Default::default()
        },
    }
}

/// Import an account from an existing auth.json file
pub fn import_from_auth_json(path: &str, account_name: String) -> Result<StoredAccount> {
    let content =
        fs::read_to_string(path).with_context(|| format!("Failed to read auth.json: {path}"))?;

    import_from_auth_json_contents(&content, account_name)
        .with_context(|| format!("Failed to parse auth.json: {path}"))
}

/// Import an account from auth.json file contents.
pub fn import_from_auth_json_contents(
    content: &str,
    account_name: String,
) -> Result<StoredAccount> {
    let auth: AuthDotJson = serde_json::from_str(content)
        .map_err(|_| anyhow::anyhow!("Failed to parse auth.json contents"))?;
    validate_auth(&auth)?;
    anyhow::ensure!(
        auth.extra.values().all(serde_json::Value::is_null),
        "Codex auth.json contains unsupported additional settings"
    );
    let account_name = account_name.trim().to_string();

    // Determine auth mode and create account
    if let Some(api_key) = auth.openai_api_key.filter(|key| !key.trim().is_empty()) {
        let mut account = StoredAccount::new_api_key(account_name, api_key);
        account.codex_auth_mode = auth.auth_mode;
        Ok(account)
    } else if let Some(tokens) = auth.tokens {
        let claims = parse_chatgpt_id_token_claims(&tokens.id_token);
        let workspace = tokens.account_id.or_else(|| claims.account_id.clone());
        let matching_workspace = workspace == claims.account_id;

        let mut account = StoredAccount::new_chatgpt(
            account_name,
            claims.email,
            claims.plan_type.filter(|_| matching_workspace),
            claims
                .subscription_expires_at
                .filter(|_| matching_workspace),
            tokens.id_token,
            tokens.access_token,
            tokens.refresh_token,
            workspace,
        );
        account.codex_login = ChatGptLogin {
            login_owner_id: tokens.login_owner_id,
            oauth_provenance: tokens.oauth_provenance,
        };
        account.codex_auth_mode = auth.auth_mode;
        account.auth_last_refresh = auth.last_refresh;
        Ok(account)
    } else {
        anyhow::bail!("auth.json contains neither API key nor tokens");
    }
}

/// Read the current auth.json file if it exists
pub fn read_current_auth() -> Result<Option<AuthDotJson>> {
    let path = get_codex_auth_file()?;
    check_file_auth_storage(&path)?;
    read_auth_file(&path)
}

pub(crate) fn read_auth_file(path: &Path) -> Result<Option<AuthDotJson>> {
    super::storage::check_credential_path(path)?;
    let content = match fs::read_to_string(path) {
        Ok(content) => content,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("Failed to read auth.json"),
    };

    let auth: AuthDotJson = serde_json::from_str(&content)
        .map_err(|_| anyhow::anyhow!("Failed to parse Codex auth.json"))?;
    validate_auth(&auth)?;
    Ok((auth
        .openai_api_key
        .as_ref()
        .is_some_and(|key| !key.trim().is_empty())
        || auth.tokens.is_some()
        || auth.extra.values().any(|value| !value.is_null()))
    .then_some(auth))
}

/// Check if there is an active Codex login
pub fn has_active_login() -> Result<bool> {
    match read_current_auth()? {
        Some(auth) => Ok(auth.openai_api_key.is_some() || auth.tokens.is_some()),
        None => Ok(false),
    }
}

#[cfg(test)]
mod tests {
    use super::import_from_auth_json_contents;
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
    use serde_json::json;

    fn auth_json(payload: serde_json::Value, account_id: &str) -> String {
        let payload = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&payload).unwrap());
        serde_json::json!({
            "tokens": {
                "id_token": format!("header.{payload}.signature"),
                "access_token": "access",
                "refresh_token": "refresh",
                "account_id": account_id
            }
        })
        .to_string()
    }

    #[test]
    fn import_blank_name_uses_email() {
        let account = import_from_auth_json_contents(
            &auth_json(json!({"email": "imported@example.com"}), "acct-import"),
            "".into(),
        )
        .unwrap();
        assert_eq!(account.name, "imported@example.com");
    }

    #[test]
    fn import_explicit_name_is_trimmed() {
        let account = import_from_auth_json_contents(
            &auth_json(json!({"email": "imported@example.com"}), "acct-import"),
            "  Imported Account  ".into(),
        )
        .unwrap();
        assert_eq!(account.name, "Imported Account");
    }

    #[test]
    fn import_without_email_uses_account_id_fallback() {
        let account =
            import_from_auth_json_contents(&auth_json(json!({}), "acct-87654321"), "".into())
                .unwrap();
        assert_eq!(account.name, "ChatGPT account (87654321)");
    }

    #[test]
    fn import_preserves_routed_workspace_and_login_metadata() {
        use super::*;
        let path = auth_json(
            json!({"https://api.openai.com/auth": {"chatgpt_account_id": "origin"}}),
            "routed",
        );
        let mut input: serde_json::Value = serde_json::from_str(&path).unwrap();
        input["auth_mode"] = json!("chatgpt");
        input["tokens"]["login_owner_id"] = json!("fixture-login-owner");
        input["tokens"]["oauth_provenance"] = json!({
            "issuer": super::super::DEFAULT_ISSUER, "client_id": super::super::CLIENT_ID,
        });
        let imported =
            import_from_auth_json_contents(&input.to_string(), "Fixture".into()).unwrap();
        let output = serde_json::to_value(create_auth_json(&imported)).unwrap();
        assert_eq!(output["tokens"]["account_id"], "routed");
        assert_eq!(
            output["tokens"]["login_owner_id"],
            input["tokens"]["login_owner_id"]
        );
        assert_eq!(
            output["tokens"]["oauth_provenance"],
            input["tokens"]["oauth_provenance"]
        );
        assert_eq!(output["auth_mode"], "chatgpt");
        input["tokens"]["oauth_provenance"]["issuer"] = json!("https://oauth.example.test");
        assert!(import_from_auth_json_contents(&input.to_string(), "Fixture".into()).is_err());
    }

    #[test]
    fn rejects_unsupported_auth_mode_and_attached_credentials() {
        let mut input: serde_json::Value =
            serde_json::from_str(&auth_json(json!({}), "fixture")).unwrap();
        input["auth_mode"] = json!("chatgptAuthTokens");
        assert!(import_from_auth_json_contents(&input.to_string(), "Fixture".into()).is_err());
        input["auth_mode"] = json!("chatgpt");
        input["personal_access_token"] = json!("fixture-attached-credential");
        assert!(import_from_auth_json_contents(&input.to_string(), "Fixture".into()).is_err());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn rejects_non_file_store_on_switch() {
        use super::*;
        let _home = crate::auth::test_support::TestHome::new();
        let path = get_codex_auth_file().unwrap();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            path.with_file_name("config.toml"),
            "cli_auth_credentials_store = 'keyring'",
        )
        .unwrap();
        let target = StoredAccount::new_api_key("Target".into(), "fixture-key".into());
        super::super::save_accounts(&AccountsStore {
            accounts: vec![target.clone()],
            ..Default::default()
        })
        .unwrap();
        assert!(crate::commands::account::switch_account_by_id(&target.id)
            .await
            .is_err());
        assert!(!path.exists());
    }

    #[test]
    fn pending_write_waits_for_codex_lock() {
        use super::*;
        let _home = crate::auth::test_support::TestHome::new();
        let target = StoredAccount::new_api_key("Target".into(), "fixture-new".into());
        let mut store = AccountsStore {
            accounts: vec![target.clone()],
            ..Default::default()
        };
        let path = get_codex_auth_file().unwrap();
        let codex = lock_codex_auth(&path).unwrap();
        let path = get_codex_auth_file().unwrap();
        stage_auth_write(&mut store, &target.id, &path, None, true).unwrap();
        assert!(finish_pending_auth_write(&mut store).is_err());
        assert!(store.pending_auth_write.is_some());
        assert!(!path.exists());
        drop(codex);
        finish_pending_auth_write(&mut store).unwrap();
        assert!(account_represents_live(&target, &read_current_auth().unwrap().unwrap()).unwrap());
    }

    #[test]
    fn refuses_pending_write_bound_to_another_home() {
        use super::*;
        let _home = crate::auth::test_support::TestHome::new();
        let path = get_codex_auth_file().unwrap();
        let other = path.with_file_name("other-home").join("auth.json");
        let target = StoredAccount::new_api_key("Target".into(), "fixture-other-home".into());
        let mut store = AccountsStore {
            accounts: vec![target.clone()],
            ..Default::default()
        };
        stage_auth_write(&mut store, &target.id, &other, None, true).unwrap();
        assert!(finish_pending_auth_write(&mut store).is_err());
        assert!(!path.exists());
        assert!(!other.exists());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn refuses_to_replace_a_hard_linked_auth_file() {
        use super::*;
        let _home = crate::auth::test_support::TestHome::new();
        let live = StoredAccount::new_api_key("Live".into(), "fixture-old".into());
        let next = StoredAccount::new_api_key("Next".into(), "fixture-new".into());
        switch_to_account(&live).unwrap();
        let path = get_codex_auth_file().unwrap();
        let linked = path.with_file_name("linked.json");
        fs::hard_link(&path, &linked).unwrap();
        let contents = fs::read(&path).unwrap();
        super::super::save_accounts(&AccountsStore {
            accounts: vec![next.clone()],
            ..Default::default()
        })
        .unwrap();
        assert!(crate::commands::account::switch_account_by_id(&next.id)
            .await
            .is_err());
        assert_eq!(fs::read(path).unwrap(), contents);
        assert_eq!(fs::read(linked).unwrap(), contents);
    }

    #[test]
    fn pending_refresh_recovers_without_reloading_the_old_token() {
        use super::*;
        let _home = crate::auth::test_support::TestHome::new();
        let mut account = StoredAccount::new_chatgpt(
            "Synthetic".into(),
            None,
            None,
            None,
            "fixture-id".into(),
            "fixture-access-before".into(),
            "fixture-refresh-before".into(),
            Some("fixture-workspace".into()),
        );
        switch_to_account(&account).unwrap();
        let old = live_auth_generation(read_current_auth().unwrap().as_ref()).unwrap();

        let AuthData::ChatGPT {
            access_token,
            refresh_token,
            ..
        } = &mut account.auth_data
        else {
            panic!("expected ChatGPT credentials");
        };
        *access_token = "fixture-access-after".into();
        *refresh_token = "fixture-refresh-after".into();
        let mut store = AccountsStore {
            accounts: vec![account.clone()],
            active_account_id: Some(account.id.clone()),
            ..AccountsStore::default()
        };
        stage_auth_write(
            &mut store,
            &account.id,
            &get_codex_auth_file().unwrap(),
            old.clone(),
            false,
        )
        .unwrap();

        let failed = finish_pending_auth_write_with(
            &mut store,
            || Ok(()),
            |_, _| {
                anyhow::bail!("synthetic write failure");
            },
        );
        assert!(failed.is_err());
        let mut reopened = super::super::load_accounts().unwrap();
        assert!(!super::super::sync_active_account_tokens(
            &mut reopened,
            &read_current_auth().unwrap().unwrap()
        ));
        assert_eq!(
            live_auth_generation(read_current_auth().unwrap().as_ref()).unwrap(),
            old
        );

        let blocked = finish_pending_auth_write_with(
            &mut reopened,
            || {
                anyhow::bail!("synthetic active app-server");
            },
            |_, _| panic!("the process check must run before the credential write"),
        );
        assert!(blocked.is_err());
        assert!(super::super::load_accounts()
            .unwrap()
            .pending_auth_write
            .is_some());
        finish_pending_auth_write(&mut reopened).unwrap();
        assert!(super::super::load_accounts()
            .unwrap()
            .pending_auth_write
            .is_none());
        assert_eq!(
            live_auth_generation(read_current_auth().unwrap().as_ref())
                .unwrap()
                .unwrap(),
            account_auth_generation(&account).unwrap()
        );
    }

    #[test]
    fn pending_switch_refuses_an_external_auth_change() {
        use super::*;
        let _home = crate::auth::test_support::TestHome::new();
        let old = StoredAccount::new_api_key("Old".into(), "fixture-old".into());
        let target = StoredAccount::new_api_key("Target".into(), "fixture-target".into());
        let external = StoredAccount::new_api_key("External".into(), "fixture-external".into());
        switch_to_account(&old).unwrap();
        let mut store = AccountsStore {
            accounts: vec![old.clone(), target.clone()],
            active_account_id: Some(old.id.clone()),
            ..AccountsStore::default()
        };
        stage_auth_write(
            &mut store,
            &target.id,
            &get_codex_auth_file().unwrap(),
            Some(account_auth_generation(&old).unwrap()),
            true,
        )
        .unwrap();
        let result = finish_pending_auth_write_with(
            &mut store,
            || switch_to_account(&external),
            |_, _| panic!("must not overwrite an external update after the process check"),
        );
        assert!(result.is_err());
        assert_eq!(
            live_auth_generation(read_current_auth().unwrap().as_ref())
                .unwrap()
                .unwrap(),
            account_auth_generation(&external).unwrap()
        );
        assert_eq!(
            super::super::load_accounts().unwrap().active_account_id,
            Some(old.id)
        );
    }
}
