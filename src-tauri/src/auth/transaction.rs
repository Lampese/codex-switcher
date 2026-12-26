use super::{get_codex_auth_file, get_config_dir, save_accounts, switcher::create_auth_json};
use crate::types::{AccountsStore, StoredAccount};
use anyhow::{Context, Result};
use sha2::{Digest, Sha256};
use std::{fs, io::Write, path::Path};

pub(super) fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().context("Missing storage directory")?;
    fs::create_dir_all(parent)?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tmp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)
        .map_err(|err| err.error)
        .context("Could not replace account file")?;
    Ok(())
}

// The marker never contains credentials. On interrupted commits, only finish
// the store update if the live file is exactly the one we wrote.
#[derive(serde::Serialize, serde::Deserialize)]
struct Pending {
    id: String,
    digest: [u8; 32],
}

fn bytes_if_present(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(b) => Ok(Some(b)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

pub(super) fn recover(mut store: AccountsStore) -> Result<AccountsStore> {
    let marker = get_config_dir()?.join("switch.pending");
    let Some(bytes) = bytes_if_present(&marker)? else {
        return Ok(store);
    };
    let pending: Pending = serde_json::from_slice(&bytes)?;
    if store.accounts.iter().any(|a| a.id == pending.id)
        && bytes_if_present(&get_codex_auth_file()?)?
            .is_some_and(|b| Sha256::digest(b)[..] == pending.digest)
    {
        store.active_account_id = Some(pending.id);
        if let Some(live) = super::read_current_auth()? {
            super::sync_active_account_tokens(&mut store, &live);
        }
        save_accounts(&store)?;
    }
    fs::remove_file(marker)?;
    Ok(store)
}

pub(crate) fn commit(
    account: &StoredAccount,
    store: &AccountsStore,
    save: impl FnOnce(&AccountsStore) -> Result<()>,
) -> Result<()> {
    let path = get_codex_auth_file()?;
    let old = bytes_if_present(&path)?;
    let next = serde_json::to_vec_pretty(&create_auth_json(account)?)?;
    let marker = get_config_dir()?.join("switch.pending");
    atomic_write(
        &marker,
        &serde_json::to_vec(&Pending {
            id: account.id.clone(),
            digest: Sha256::digest(&next).into(),
        })?,
    )?;
    atomic_write(&path, &next)?;
    if fs::read(&path)? != next {
        anyhow::bail!("Codex authorization changed during switch")
    }
    if let Err(e) = save(store) {
        if fs::read(&path)? != next {
            anyhow::bail!("Authorization changed externally. Check the active account.")
        }
        match old {
            Some(bytes) => atomic_write(&path, &bytes),
            None => fs::remove_file(&path).map_err(Into::into),
        }
        .context("Unable to restore previous authorization. Check the active account.")?;
        let _ = fs::remove_file(marker);
        return Err(e);
    }
    // A leftover marker after a successful commit is harmless and idempotent.
    let _ = fs::remove_file(marker);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{load_accounts, test_support::TestHome};

    #[test]
    fn stress_rollback_and_interrupted_store_commit() {
        let _home = TestHome::new();
        let account = StoredAccount::new_api_key("Fixture".into(), "fixture-key".into());
        let store = AccountsStore {
            accounts: vec![account.clone()],
            ..Default::default()
        };
        save_accounts(&store).unwrap();
        let path = get_codex_auth_file().unwrap();
        let original = br#"{"OPENAI_API_KEY":"previous"}"#;
        atomic_write(&path, original).unwrap();
        for _ in 0..30 {
            assert!(commit(&account, &store, |_| anyhow::bail!("disk full")).is_err());
            assert_eq!(fs::read(&path).unwrap(), original);
            assert!(load_accounts().unwrap().active_account_id.is_none());
        }
        let next = serde_json::to_vec_pretty(&create_auth_json(&account).unwrap()).unwrap();
        let marker = get_config_dir().unwrap().join("switch.pending");
        let pending = serde_json::to_vec(&Pending {
            id: account.id.clone(),
            digest: Sha256::digest(&next).into(),
        })
        .unwrap();
        atomic_write(&marker, &pending).unwrap();
        assert!(load_accounts().unwrap().active_account_id.is_none());
        atomic_write(&marker, &pending).unwrap();
        atomic_write(&path, &next).unwrap();
        assert_eq!(load_accounts().unwrap().active_account_id, Some(account.id));
        assert!(!marker.exists());
    }
}
