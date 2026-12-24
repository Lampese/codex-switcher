//! Tauri commands for the Antigravity tab

use tauri::{AppHandle, Emitter};

use crate::providers::antigravity::auto::{self, AntigravityAuto};
use crate::providers::antigravity::{self, app, AntigravityQuota, AntigravityWarmup};
use crate::providers::types::ProviderProcessInfo;

/// Whether Google's `agy` is installed. Runs nothing.
#[tauri::command]
pub fn antigravity_is_installed() -> bool {
    antigravity::is_installed()
}

#[tauri::command]
pub async fn antigravity_read_quota(
    app: AppHandle,
    is_asked: bool,
) -> Result<AntigravityQuota, String> {
    let result = antigravity::read_quota(is_asked).await;
    // Also after an error: nobody may be signed in any more.
    refresh_title(&app);
    result.map_err(|e| format!("{e:#}"))
}

#[tauri::command]
pub async fn antigravity_warmup(
    app: AppHandle,
    email: String,
    with_partner: bool,
) -> Result<AntigravityWarmup, String> {
    let result = antigravity::warmup(&email, with_partner).await;
    // Also after an error: nobody may be signed in any more.
    refresh_title(&app);
    result.map_err(|e| format!("{e:#}"))
}

/// `email` is the account that the timer was switched on for.
#[tauri::command]
pub async fn antigravity_warmup_on_time(
    app: AppHandle,
    email: String,
) -> Result<AntigravityWarmup, String> {
    let result = antigravity::warmup_on_time(&email).await;
    // Also after an error: nobody may be signed in any more.
    refresh_title(&app);
    result.map_err(|e| format!("{e:#}"))
}

#[tauri::command]
pub fn antigravity_stop_timed() {
    antigravity::stop_timed();
}

fn refresh_title(app: &AppHandle) {
    #[cfg(desktop)]
    crate::tray::refresh(app);
    #[cfg(not(desktop))]
    let _ = app;
}

/// Read or change auto warm-up. `None` leaves a value as it is.
#[tauri::command]
pub fn antigravity_auto(
    app: AppHandle,
    enabled: Option<bool>,
    with_partner: Option<bool>,
    email: Option<String>,
) -> Result<AntigravityAuto, String> {
    let is_change = enabled.is_some() || with_partner.is_some();
    let auto = auto::configure(enabled, with_partner, email).map_err(|e| format!("{e:#}"))?;
    if is_change {
        // The main window and the tray both show it.
        let _ = app.emit("antigravity-auto-changed", &auto);
    }
    Ok(auto)
}

#[tauri::command]
pub async fn antigravity_check_processes() -> Result<ProviderProcessInfo, String> {
    blocking(app::check_processes).await
}

#[tauri::command]
pub async fn antigravity_close_app(force: bool) -> Result<(), String> {
    blocking(move || app::close(force)).await
}

#[tauri::command]
pub async fn antigravity_open_app() -> Result<(), String> {
    blocking(app::open).await
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("{e:#}"))
}
