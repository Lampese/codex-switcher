//! Storage helpers for Antigravity and Claude account stores

use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result};
use chrono::Utc;

use crate::auth::get_config_dir;
use crate::providers::types::{
    ProviderAccountsStore, ProviderCredentials, ProviderKind, ProviderStoredAccount,
};

pub fn get_provider_store_path(provider: ProviderKind) -> Result<PathBuf> {
    Ok(get_config_dir()?.join(provider.store_filename()))
}

pub fn load_provider_accounts(provider: ProviderKind) -> Result<ProviderAccountsStore> {
    let path = get_provider_store_path(provider)?;
    if !path.exists() {
        return Ok(ProviderAccountsStore::default());
    }
    let content = fs::read_to_string(&path)
        .with_context(|| format!("Failed to read {} accounts store", provider.display_name()))?;
    let store: ProviderAccountsStore = serde_json::from_str(&content)
        .with_context(|| format!("Failed to parse {} accounts store", provider.display_name()))?;
    Ok(store)
}

pub fn save_provider_accounts(
    provider: ProviderKind,
    store: &ProviderAccountsStore,
) -> Result<()> {
    let path = get_provider_store_path(provider)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| {
            format!("Failed to create config directory: {}", parent.display_name_or_display())
        })?;
    }
    let content =
        serde_json::to_string_pretty(store).context("Failed to serialize provider store")?;
    fs::write(&path, content)
        .with_context(|| format!("Failed to write {} accounts store", provider.display_name()))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
    }

    Ok(())
}

trait PathDisplayExt {
    fn display_name_or_display(&self) -> String;
}

impl PathDisplayExt for std::path::Path {
    fn display_name_or_display(&self) -> String {
        self.display().to_string()
    }
}

pub fn add_provider_account(
    provider: ProviderKind,
    mut account: ProviderStoredAccount,
    set_active_if_first: bool,
) -> Result<ProviderStoredAccount> {
    let mut store = load_provider_accounts(provider)?;

    // Deduplicate name by appending a counter if needed when importing current session
    let base_name = account.name.clone();
    if store.accounts.iter().any(|a| a.name == account.name) {
        let mut suffix = 2usize;
        while store
            .accounts
            .iter()
            .any(|a| a.name == format!("{base_name} ({suffix})"))
        {
            suffix += 1;
        }
        account.name = format!("{base_name} ({suffix})");
    }

    let created = account.clone();
    store.accounts.push(account);
    if set_active_if_first && store.active_account_id.is_none() {
        store.active_account_id = Some(created.id.clone());
    }
    save_provider_accounts(provider, &store)?;
    Ok(created)
}

pub fn remove_provider_account(provider: ProviderKind, account_id: &str) -> Result<()> {
    let mut store = load_provider_accounts(provider)?;
    let before = store.accounts.len();
    store.accounts.retain(|a| a.id != account_id);
    if store.accounts.len() == before {
        anyhow::bail!("Account not found: {account_id}");
    }
    if store.active_account_id.as_deref() == Some(account_id) {
        store.active_account_id = store.accounts.first().map(|a| a.id.clone());
    }
    save_provider_accounts(provider, &store)?;
    Ok(())
}

pub fn rename_provider_account(
    provider: ProviderKind,
    account_id: &str,
    new_name: String,
) -> Result<ProviderStoredAccount> {
    let trimmed = new_name.trim().to_string();
    if trimmed.is_empty() {
        anyhow::bail!("Account name cannot be empty");
    }
    let mut store = load_provider_accounts(provider)?;
    if store
        .accounts
        .iter()
        .any(|a| a.id != account_id && a.name == trimmed)
    {
        anyhow::bail!("An account with name '{trimmed}' already exists");
    }
    let account = store
        .accounts
        .iter_mut()
        .find(|a| a.id == account_id)
        .context("Account not found")?;
    account.name = trimmed;
    let updated = account.clone();
    save_provider_accounts(provider, &store)?;
    Ok(updated)
}

pub fn get_provider_account(
    provider: ProviderKind,
    account_id: &str,
) -> Result<Option<ProviderStoredAccount>> {
    let store = load_provider_accounts(provider)?;
    Ok(store.accounts.into_iter().find(|a| a.id == account_id))
}

pub fn set_active_provider_account(provider: ProviderKind, account_id: &str) -> Result<()> {
    let mut store = load_provider_accounts(provider)?;
    let Some(account) = store.accounts.iter_mut().find(|a| a.id == account_id) else {
        anyhow::bail!("Account not found: {account_id}");
    };
    account.last_used_at = Some(Utc::now());
    store.active_account_id = Some(account_id.to_string());
    save_provider_accounts(provider, &store)?;
    Ok(())
}

pub fn update_provider_account_credentials(
    provider: ProviderKind,
    account_id: &str,
    credentials: ProviderCredentials,
    email: Option<String>,
    plan_type: Option<String>,
) -> Result<ProviderStoredAccount> {
    let mut store = load_provider_accounts(provider)?;
    let account = store
        .accounts
        .iter_mut()
        .find(|a| a.id == account_id)
        .context("Account not found")?;
    account.credentials = credentials;
    if let Some(e) = email {
        account.email = Some(e);
    }
    if let Some(p) = plan_type {
        account.plan_type = Some(p);
    }
    let updated = account.clone();
    save_provider_accounts(provider, &store)?;
    Ok(updated)
}

pub fn update_provider_account_plan(
    provider: ProviderKind,
    account_id: &str,
    plan_type: String,
) -> Result<()> {
    let mut store = load_provider_accounts(provider)?;
    if let Some(account) = store.accounts.iter_mut().find(|a| a.id == account_id) {
        if account.plan_type.as_deref() != Some(plan_type.as_str()) {
            account.plan_type = Some(plan_type);
            save_provider_accounts(provider, &store)?;
        }
    }
    Ok(())
}
