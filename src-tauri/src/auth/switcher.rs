//! Account switching logic - writes credentials to ~/.codex/auth.json

use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result};
use chrono::Utc;

use crate::types::{
    parse_chatgpt_id_token_claims, AuthData, AuthDotJson, StoredAccount, TokenData,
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
    let auth_json = create_auth_json(account)?;
    let content = serde_json::to_vec_pretty(&auth_json).context("Failed to serialize auth.json")?;
    super::persistence::write_atomic(&get_codex_auth_file()?, &content)
}

/// Create an AuthDotJson structure from a StoredAccount
fn create_auth_json(account: &StoredAccount) -> Result<AuthDotJson> {
    match &account.auth_data {
        AuthData::ApiKey { key } => Ok(AuthDotJson {
            openai_api_key: Some(key.clone()),
            tokens: None,
            last_refresh: None,
        }),
        AuthData::ChatGPT {
            id_token,
            access_token,
            refresh_token,
            account_id,
        } => Ok(AuthDotJson {
            openai_api_key: None,
            tokens: Some(TokenData {
                id_token: id_token.clone(),
                access_token: access_token.clone(),
                refresh_token: refresh_token.clone(),
                account_id: account_id.clone(),
            }),
            last_refresh: Some(Utc::now()),
        }),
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
        serde_json::from_str(content).context("Failed to parse auth.json contents")?;
    let account_name = account_name.trim().to_string();

    // Determine auth mode and create account
    if let Some(api_key) = auth.openai_api_key {
        Ok(StoredAccount::new_api_key(account_name, api_key))
    } else if let Some(tokens) = auth.tokens {
        let claims = parse_chatgpt_id_token_claims(&tokens.id_token);

        if let (Some(claim), Some(stored)) = (&claims.account_id, &tokens.account_id) {
            anyhow::ensure!(
                claim == stored,
                "Workspace in auth.json does not match the login"
            );
        }
        Ok(StoredAccount::new_chatgpt(
            account_name,
            claims.email,
            claims.plan_type,
            claims.subscription_expires_at,
            tokens.id_token,
            tokens.access_token,
            tokens.refresh_token,
            claims.account_id.or(tokens.account_id),
        ))
    } else {
        anyhow::bail!("auth.json contains neither API key nor tokens");
    }
}

/// Read the current auth.json file if it exists
pub fn read_current_auth() -> Result<Option<AuthDotJson>> {
    let path = get_codex_auth_file()?;

    let Some(content) = super::persistence::read_optional(&path)? else {
        return Ok(None);
    };

    let auth: AuthDotJson = serde_json::from_slice(&content)
        .with_context(|| format!("Failed to parse auth.json: {}", path.display()))?;

    Ok(Some(auth))
}

/// A checked active account is a no-op only when the live auth really belongs
/// to it. A workspace ID alone does not identify a ChatGPT user, so require
/// matching emails when available (or exactly the same ID token otherwise).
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
            if live.openai_api_key.is_some() {
                return false;
            }
            let stored = parse_chatgpt_id_token_claims(id_token);
            let current = parse_chatgpt_id_token_claims(&tokens.id_token);
            let stored_id = stored.account_id.as_ref().or(account_id.as_ref());
            let current_id = current.account_id.as_ref().or(tokens.account_id.as_ref());
            if stored_id.is_none() || stored_id != current_id {
                return false;
            }
            if let (Some(a), Some(b)) = (&stored.subject, &current.subject) {
                if !a.is_empty() && !b.is_empty() && a != b {
                    return false;
                }
            }
            match (stored.email.as_ref(), current.email.as_ref()) {
                (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
                _ => id_token == &tokens.id_token,
            }
        }
    }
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
}
