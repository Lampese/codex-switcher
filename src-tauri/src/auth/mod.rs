//! Authentication module

pub mod oauth_server;
pub mod storage;
#[cfg(windows)]
mod storage_windows;
pub mod switcher;
pub mod token_refresh;

#[cfg(test)]
pub(crate) mod test_support;

// Orders tasks in this process. The sidecar lock below also serializes Switcher
// instances; Codex itself does not participate in this lock.
pub(crate) static AUTH_OPERATION_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub(crate) async fn lock_account_store(
) -> anyhow::Result<(tokio::sync::MutexGuard<'static, ()>, std::fs::File)> {
    use anyhow::Context;
    let task = AUTH_OPERATION_LOCK.lock().await;
    let directory = get_config_dir()?;
    std::fs::create_dir_all(&directory).context("Could not create Switcher storage")?;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(directory.join("accounts.lock"))
        .context("Could not open Switcher storage lock")?;
    file.try_lock()
        .context("Could not lock Switcher storage. Another Switcher instance may be updating it")?;
    Ok((task, file))
}

pub use oauth_server::*;
pub use storage::*;
pub use switcher::*;
pub use token_refresh::*;
