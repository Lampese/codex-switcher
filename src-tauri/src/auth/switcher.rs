//! Account switching logic - writes credentials to ~/.codex/auth.json

use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};

use crate::types::{
    jwt_timestamp, parse_chatgpt_id_token_claims, AccountsStore, AuthData, AuthDotJson,
    PendingAuthWrite, StoredAccount, TokenData,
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
        if let Ok(codex_home) = std::env::var("CODEX_HOME") {
            return Ok(PathBuf::from(codex_home));
        }

        let home = dirs::home_dir().context("Could not find home directory")?;
        Ok(home.join(".codex"))
    }
}

/// Get the path to the official auth.json file
pub fn get_codex_auth_file() -> Result<PathBuf> {
    Ok(get_codex_home()?.join("auth.json"))
}

/// Switch to a specific account by writing its credentials to ~/.codex/auth.json
pub fn switch_to_account(account: &StoredAccount) -> Result<()> {
    let auth = create_auth_json(account);
    let content = serde_json::to_vec_pretty(&auth).context("Failed to serialize auth.json")?;
    super::storage::write_credential_file(&get_codex_auth_file()?, &content)
        .context("Failed to synchronize Codex auth.json")
}

pub(crate) fn auth_generation(auth: &AuthDotJson) -> Result<String> {
    // last_refresh can be updated without installing different credentials.
    let tokens = auth.tokens.as_ref().map(|tokens| {
        let account_id = parse_chatgpt_id_token_claims(&tokens.id_token)
            .account_id
            .or_else(|| tokens.account_id.clone());
        (
            &tokens.id_token,
            &tokens.access_token,
            &tokens.refresh_token,
            account_id,
        )
    });
    let credentials = serde_json::to_vec(&(&auth.openai_api_key, tokens))?;
    Ok(format!("{:x}", Sha256::digest(credentials)))
}

pub(crate) fn live_auth_generation(auth: Option<&AuthDotJson>) -> Result<Option<String>> {
    auth.map(auth_generation).transpose()
}

pub(crate) fn account_auth_generation(account: &StoredAccount) -> Result<String> {
    auth_generation(&create_auth_json(account))
}

pub(crate) fn stage_auth_write(
    store: &mut AccountsStore,
    account_id: &str,
    previous_generation: Option<String>,
    activate: bool,
) -> Result<()> {
    store.pending_auth_write = Some(PendingAuthWrite {
        account_id: account_id.to_string(),
        path: get_codex_auth_file()?,
        previous_generation,
        activate,
    });
    super::save_accounts(store)
}

pub(crate) fn finish_pending_auth_write(store: &mut AccountsStore) -> Result<()> {
    finish_pending_auth_write_with(store, ensure_auth_consumers_stopped, switch_to_account)
}

fn finish_pending_auth_write_with(
    store: &mut AccountsStore,
    ensure_idle: impl FnOnce() -> Result<()>,
    replace_auth: impl FnOnce(&StoredAccount) -> Result<()>,
) -> Result<()> {
    let Some(pending) = store.pending_auth_write.clone() else {
        return Ok(());
    };
    if pending.path != get_codex_auth_file()? {
        anyhow::bail!("A credential update is pending in a different Codex home. Reopen Switcher with that home to finish it");
    }
    let target = store
        .accounts
        .iter_mut()
        .find(|account| account.id == pending.account_id)
        .context("The account for a pending Codex credential update is missing")?;
    let target_generation = account_auth_generation(target)?;
    let current = live_auth_generation(read_current_auth()?.as_ref())?;

    if current.as_ref() != Some(&target_generation) {
        if current != pending.previous_generation {
            // An external credential change takes precedence. Keep the saved
            // generation and let the next explicit action reconcile it again.
            store.pending_auth_write = None;
            super::save_accounts(store)?;
            anyhow::bail!(
                "Codex credentials changed during the update. Review the active account and retry"
            );
        }
        ensure_idle()?;
        if live_auth_generation(read_current_auth()?.as_ref())? != current {
            anyhow::bail!(
                "Codex credentials changed during the update. Review the active account and retry"
            );
        }
        replace_auth(target)?;
    }

    if pending.activate {
        target.last_used_at = Some(Utc::now());
        store.active_account_id = Some(pending.account_id);
    }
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
fn create_auth_json(account: &StoredAccount) -> AuthDotJson {
    match &account.auth_data {
        AuthData::ApiKey { key } => AuthDotJson {
            openai_api_key: Some(key.clone()),
            tokens: None,
            last_refresh: None,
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
            }),
            last_refresh: account.auth_last_refresh.or_else(|| {
                jwt_timestamp(access_token, "iat")
                    .and_then(|time| DateTime::from_timestamp(time, 0))
            }),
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
    let auth: AuthDotJson =
        serde_json::from_str(&content).context("Failed to parse auth.json contents")?;
    let account_name = account_name.trim().to_string();

    // Determine auth mode and create account
    if let Some(api_key) = auth.openai_api_key {
        Ok(StoredAccount::new_api_key(account_name, api_key))
    } else if let Some(tokens) = auth.tokens {
        let claims = parse_chatgpt_id_token_claims(&tokens.id_token);

        let mut account = StoredAccount::new_chatgpt(
            account_name,
            claims.email,
            claims.plan_type,
            claims.subscription_expires_at,
            tokens.id_token,
            tokens.access_token,
            tokens.refresh_token,
            claims.account_id.or(tokens.account_id),
        );
        account.auth_last_refresh = auth.last_refresh;
        Ok(account)
    } else {
        anyhow::bail!("auth.json contains neither API key nor tokens");
    }
}

/// Read the current auth.json file if it exists
pub fn read_current_auth() -> Result<Option<AuthDotJson>> {
    let path = get_codex_auth_file()?;

    let content = match fs::read_to_string(&path) {
        Ok(content) => content,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("Failed to read auth.json"),
    };

    let auth: AuthDotJson = serde_json::from_str(&content)
        .with_context(|| format!("Failed to parse auth.json: {}", path.display()))?;

    Ok(Some(auth))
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
        stage_auth_write(&mut store, &account.id, old.clone(), false).unwrap();

        let failed = finish_pending_auth_write_with(
            &mut store,
            || Ok(()),
            |_| {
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
            |_| panic!("the process check must run before the credential write"),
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
            Some(account_auth_generation(&old).unwrap()),
            true,
        )
        .unwrap();
        let result = finish_pending_auth_write_with(
            &mut store,
            || switch_to_account(&external),
            |_| panic!("must not overwrite an external update after the process check"),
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
