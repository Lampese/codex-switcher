//! File locks live beside the store and survive replacement of the data files.
//! Always acquire the auth lock before the accounts lock. Never await network
//! I/O with an accounts or settings transaction open.

use anyhow::{Context, Result};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::Path;

use super::get_config_dir;

fn open_lock(name: &str) -> Result<File> {
    let dir = get_config_dir()?;
    fs::create_dir_all(&dir)?;
    let mut options = OpenOptions::new();
    options.create(true).truncate(false).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
        .open(dir.join(name))
        .with_context(|| format!("Failed to open {name}"))
}

/// The OS releases the lock on close, including after a process exits abnormally.
pub(crate) fn try_lock_store(name: &str) -> Result<Option<File>> {
    let file = open_lock(name)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(error)) => {
            Err(error).with_context(|| format!("Failed to acquire {name}"))
        }
    }
}

pub(crate) fn lock_store(name: &str) -> Result<File> {
    let lock = open_lock(name)?;
    lock.lock()
        .with_context(|| format!("Failed to acquire {name}"))?;
    Ok(lock)
}

/// Queue local operations before waiting on a different Switcher process. A
/// refresh can take several seconds, so do not block the async runtime here.
pub(crate) async fn acquire_auth_operation_lock() -> Result<impl Send> {
    static QUEUE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let local = QUEUE.lock().await;
    let file = open_lock("auth-operation.lock")?;
    let lock = tokio::task::spawn_blocking(move || {
        file.lock()?;
        Ok::<_, std::io::Error>(file)
    })
    .await?
    .context("Failed to acquire the shared authentication lock")?;
    Ok((lock, local))
}

pub(super) fn read_optional(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err).with_context(|| format!("Failed to read {}", path.display())),
    }
}

/// Stage and sync the whole file before touching the destination. NamedTempFile
/// creates Unix files with mode 0600 and removes unfinished files on drop.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    stage(path, bytes)?.publish()
}

pub(super) struct StagedFile<'a> {
    target: &'a Path,
    temp: tempfile::NamedTempFile,
}

impl StagedFile<'_> {
    pub(super) fn publish(self) -> Result<()> {
        self.temp
            .persist(self.target)
            .map_err(|err| err.error)
            .with_context(|| format!("Failed to replace {}", self.target.display()))?;
        #[cfg(unix)]
        File::open(self.target.parent().context("Missing parent directory")?)?.sync_all()?;
        Ok(())
    }
}

pub(super) fn stage<'a>(path: &'a Path, bytes: &[u8]) -> Result<StagedFile<'a>> {
    let parent = path.parent().context("Missing parent directory")?;
    fs::create_dir_all(parent)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    Ok(StagedFile { target: path, temp })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{
        add_account, get_accounts_file, get_codex_auth_file, get_settings_file,
        mutate_app_settings, storage::accounts_backup_file, switch_to_account,
        test_support::TestHome,
    };
    use crate::types::{AccountsStore, AppSettings, AuthDotJson, StoredAccount};

    #[test]
    fn interrupted_write_leaves_original_intact_and_removes_private_temp() {
        let fixture = tempfile::tempdir().unwrap();
        let path = fixture.path().join("accounts.json");
        fs::write(&path, b"original").unwrap();
        let staged = stage(&path, b"incomplete").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                staged
                    .temp
                    .as_file()
                    .metadata()
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
        // Simulate aborting the transaction immediately before the rename.
        drop(staged);
        assert_eq!(fs::read(&path).unwrap(), b"original");
        assert_eq!(fs::read_dir(fixture.path()).unwrap().count(), 1);
    }

    #[test]
    fn all_shared_files_are_replaced_with_private_valid_json() {
        let _home = TestHome::new();
        for name in ["one", "two"] {
            let account = StoredAccount::new_api_key(name.into(), name.into());
            add_account(account.clone()).unwrap();
            switch_to_account(&account).unwrap();
            mutate_app_settings(|settings| {
                settings.close_behavior_prompt_enabled = !settings.close_behavior_prompt_enabled;
                Ok(())
            })
            .unwrap();
        }
        let accounts = get_accounts_file().unwrap();
        let backup = accounts_backup_file().unwrap();
        let settings = get_settings_file().unwrap();
        let auth = get_codex_auth_file().unwrap();
        #[cfg(unix)]
        for path in [&accounts, &backup, &settings, &auth] {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        let read =
            |path| serde_json::from_slice::<AccountsStore>(&fs::read(path).unwrap()).unwrap();
        assert_eq!(read(accounts).accounts.len(), 2);
        assert_eq!(read(backup).accounts.len(), 1);
        let settings: AppSettings = serde_json::from_slice(&fs::read(settings).unwrap()).unwrap();
        assert!(settings.close_behavior_prompt_enabled);
        let live: AuthDotJson = serde_json::from_slice(&fs::read(auth).unwrap()).unwrap();
        assert_eq!(live.openai_api_key.as_deref(), Some("two"));
    }
}
