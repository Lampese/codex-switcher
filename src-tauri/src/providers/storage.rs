//! Storage helpers for the account stores of other providers

use std::collections::HashMap;
use std::fs::{self, File, TryLockError};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use anyhow::{anyhow, bail, Context, Result};
use serde::de::DeserializeOwned;
use uuid::Uuid;

use crate::auth::get_config_dir;
use crate::providers::types::{ProviderAccountsStore, ProviderKind, ProviderStoredAccount};

pub fn get_provider_store_path(provider: ProviderKind) -> Result<PathBuf> {
    Ok(get_config_dir()?.join(provider.store_filename()))
}

/// Serializes read-modify-write cycles on the store files.
static STORE_LOCK: Mutex<()> = Mutex::new(());

/// Held until this app quits, by the folder they are in.
static CLAIMS: Mutex<Option<HashMap<PathBuf, File>>> = Mutex::new(None);

/// Only one running Codex Switcher may work with these accounts: two would use
/// up each other's tokens and undo each other's switches. Codex is not affected.
pub fn claim_accounts() -> Result<()> {
    let dir = get_config_dir()?;
    let mut claims = CLAIMS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let claims = claims.get_or_insert_default();
    if !claims.contains_key(&dir) {
        let file = lock_file(&dir)?;
        claims.insert(dir, file);
    }
    Ok(())
}

fn lock_file(dir: &Path) -> Result<File> {
    fs::create_dir_all(dir)?;
    let path = dir.join("provider-accounts.lock");
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(|| format!("Could not open {}", path.display()))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => {
            bail!("Another Codex Switcher is running and manages these accounts. Quit one of them")
        }
        Err(TryLockError::Error(error)) => {
            Err(error).with_context(|| format!("Could not lock {}", path.display()))
        }
    }
}

/// serde's own message repeats the value it did not expect, and here that can
/// be a token.
pub(crate) fn parse_private<T: DeserializeOwned>(data: &[u8]) -> Result<T> {
    serde_json::from_slice(data).map_err(|error| {
        anyhow!(
            "unexpected content in line {}, column {}",
            error.line(),
            error.column()
        )
    })
}

/// Account ids name folders that are deleted, so nothing else may pass for one.
pub(crate) fn check_account_id(id: &str) -> Result<()> {
    if !Uuid::parse_str(id).is_ok_and(|uuid| uuid.to_string() == id) {
        bail!("Damaged account id");
    }
    Ok(())
}

pub(crate) fn temp_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".codex-switcher-tmp");
    PathBuf::from(name)
}

/// Replace a file in one step. Only the user may read it.
pub(crate) fn write_private_file(path: &Path, data: &[u8]) -> Result<()> {
    replace_private_file(path, data, None, || Ok(()))
}

/// `check` can still stop it when all is ready, right before the file is replaced.
pub(crate) fn replace_private_file(
    path: &Path,
    data: &[u8],
    modified: Option<SystemTime>,
    check: impl FnOnce() -> Result<()>,
) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("Failed to create {}", parent.display()))?;
    }
    let tmp = temp_path(path);
    let result = (|| -> Result<()> {
        // One left by a crash would keep its own permissions.
        match fs::remove_file(&tmp) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.into()),
            _ => {}
        }
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp)?;
        file.write_all(data)?;
        if let Some(modified) = modified {
            file.set_modified(modified)?;
        }
        file.sync_all()?;
        drop(file);
        check()?;
        Ok(fs::rename(&tmp, path)?)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result.with_context(|| format!("Failed to write {}", path.display()))
}

fn read_store(provider: ProviderKind) -> Result<ProviderAccountsStore> {
    let path = get_provider_store_path(provider)?;
    if !path.exists() {
        return Ok(ProviderAccountsStore::default());
    }
    let content = fs::read(&path)
        .with_context(|| format!("Failed to read {} accounts store", provider.display_name()))?;
    parse_private(&content)
        .and_then(|store: ProviderAccountsStore| {
            for account in &store.accounts {
                check_account_id(&account.id)?;
            }
            Ok(store)
        })
        .with_context(|| {
            format!(
                "Failed to parse the {} accounts in {}. Move that file away to start with a new list",
                provider.display_name(),
                path.display()
            )
        })
}

fn write_store(provider: ProviderKind, store: &ProviderAccountsStore) -> Result<()> {
    let content = serde_json::to_vec_pretty(store).context("Failed to serialize provider store")?;
    write_private_file(&get_provider_store_path(provider)?, &content)
}

/// Change the store under one lock, so that no other change is lost. It is
/// written only when `change` succeeds and did change something.
pub fn update_provider_store<T>(
    provider: ProviderKind,
    change: impl FnOnce(&mut ProviderAccountsStore) -> Result<T>,
) -> Result<T> {
    claim_accounts()?;
    let _guard = STORE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut store = read_store(provider)?;
    let before = serde_json::to_value(&store)?;
    let result = change(&mut store)?;
    if serde_json::to_value(&store)? != before {
        write_store(provider, &store)?;
    }
    Ok(result)
}

pub fn load_provider_accounts(provider: ProviderKind) -> Result<ProviderAccountsStore> {
    claim_accounts()?;
    let _guard = STORE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    read_store(provider)
}

/// `base`, or `base (2)` and so on when it is taken.
pub fn unique_account_name(store: &ProviderAccountsStore, base: &str) -> String {
    let taken = |name: &str| store.accounts.iter().any(|account| account.name == name);
    if !taken(base) {
        return base.to_string();
    }
    (2..)
        .map(|suffix| format!("{base} ({suffix})"))
        .find(|name| !taken(name))
        .unwrap_or_else(|| base.to_string())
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
    update_provider_store(provider, |store| {
        if store
            .accounts
            .iter()
            .any(|a| a.id != account_id && a.name == trimmed)
        {
            anyhow::bail!("An account with name '{trimmed}' already exists");
        }
        let account = find_account(store, account_id)?;
        account.name = trimmed;
        account.is_name_chosen = true;
        Ok(account.clone())
    })
}

pub fn get_provider_account(
    provider: ProviderKind,
    account_id: &str,
) -> Result<Option<ProviderStoredAccount>> {
    let store = load_provider_accounts(provider)?;
    Ok(store.accounts.into_iter().find(|a| a.id == account_id))
}

pub fn find_account<'a>(
    store: &'a mut ProviderAccountsStore,
    account_id: &str,
) -> Result<&'a mut ProviderStoredAccount> {
    store
        .accounts
        .iter_mut()
        .find(|a| a.id == account_id)
        .with_context(|| format!("Account not found: {account_id}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accounts_are_managed_by_one_app_at_a_time() {
        let _home = crate::auth::test_support::TestHome::new();
        let dir = get_config_dir().unwrap();
        let other_app = lock_file(&dir).unwrap();
        assert!(load_provider_accounts(ProviderKind::Claude).is_err());
        assert!(update_provider_store(ProviderKind::Claude, |_| Ok(())).is_err());
        drop(other_app);
        load_provider_accounts(ProviderKind::Claude).unwrap();
        assert!(lock_file(&dir).is_err());
    }

    #[test]
    fn damaged_store_is_refused_without_repeating_its_content() {
        let _home = crate::auth::test_support::TestHome::new();
        let path = get_provider_store_path(ProviderKind::Claude).unwrap();
        let account = |id: &str| {
            format!(
                r#"{{"id":"{id}","provider":"claude","name":"a","email":null,"plan_type":null,
                "credentials":{{"type":"claude","account_uuid":"a","organization_uuid":"o"}},
                "created_at":"2026-12-13T18:00:00Z","last_used_at":null}}"#
            )
        };
        let id = "0b0f1a52-6a43-4c5c-9b0e-3f0a5f1c2d3e";
        for (accounts, is_valid) in [
            (account(id), true),
            (account(""), false),
            (account("/Users"), false),
            (account(&format!("../{id}")), false),
            (r#""sk-ant-secret""#.to_string(), false),
        ] {
            let store =
                format!(r#"{{"version":1,"accounts":[{accounts}],"active_account_id":null}}"#);
            write_private_file(&path, store.as_bytes()).unwrap();
            match load_provider_accounts(ProviderKind::Claude) {
                Ok(store) => assert!(is_valid && store.accounts.len() == 1),
                Err(error) => assert!(!is_valid && !format!("{error:#}").contains("secret")),
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn leftover_temporary_file_does_not_open_a_private_one_to_others() {
        use std::os::unix::fs::PermissionsExt;
        let _home = crate::auth::test_support::TestHome::new();
        let path = get_config_dir().unwrap().join("secret.json");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(temp_path(&path), b"old").unwrap();
        fs::set_permissions(temp_path(&path), fs::Permissions::from_mode(0o644)).unwrap();
        write_private_file(&path, b"new").unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}
