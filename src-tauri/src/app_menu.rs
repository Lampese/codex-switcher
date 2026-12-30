#[cfg(target_os = "macos")]
use tauri::menu::{AboutMetadata, CheckMenuItem, Menu, MenuItem, PredefinedMenuItem, Submenu};
use tauri::{AppHandle, Emitter, Runtime};

#[cfg(target_os = "macos")]
use crate::types::AppSettings;
#[cfg(target_os = "macos")]
pub(crate) use crate::types::DockDisplayMode;
use crate::{auth::mutate_app_settings, types::TrayDisplayMode};

#[cfg(target_os = "macos")]
const DESKTOP_REOPEN_SETTINGS_ID: &str = "desktop-reopen-settings";
#[cfg(target_os = "macos")]
pub(crate) const DOCK_SHOW_IN_DOCK_ID: &str = "dock-display-show-in-dock";
#[cfg(target_os = "macos")]
pub(crate) const DOCK_MENU_BAR_ONLY_ID: &str = "dock-display-menu-bar-only";

pub fn setup(app: &AppHandle) -> tauri::Result<()> {
    #[cfg(target_os = "macos")]
    {
        apply_saved_dock_display_mode(app);
        refresh(app)?;
        app.on_menu_event(handle_menu_event);
    }
    #[cfg(not(target_os = "macos"))]
    {
        // On non-macOS platforms, Codex Switcher uses a frameless custom UI (decorations: false).
        // Settings are managed in the tray menu and in-app UI, so no native window menu is attached.
        refresh(app)?;
    }
    Ok(())
}

#[cfg(target_os = "macos")]
pub fn refresh_labels<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<()> {
    let settings = crate::auth::load_app_settings().unwrap_or_default();
    app.set_menu(build_menu(app, &settings)?)?;
    Ok(())
}

pub fn refresh<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<()> {
    #[cfg(target_os = "macos")]
    refresh_labels(app)?;
    if let Err(error) = app.emit("app-settings-changed", ()) {
        eprintln!("Failed to notify settings changes: {error}");
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn handle_menu_event(app: &AppHandle, event: tauri::menu::MenuEvent) {
    let item_id = event.id();

    if item_id.as_ref() == DESKTOP_REOPEN_SETTINGS_ID {
        crate::commands::open_main_window(app.clone());
        if let Err(error) = app.emit_to("main", "desktop-reopen-settings-requested", ()) {
            eprintln!("Failed to open desktop reopen settings: {error}");
        }
        return;
    }

    #[cfg(target_os = "macos")]
    if let Some(mode) = dock_display_mode_for_item(item_id.as_ref()) {
        update_dock_display_mode(app, mode);
    }
}

pub(crate) fn set_tray_display_mode(app: &AppHandle, mode: TrayDisplayMode) -> anyhow::Result<()> {
    #[cfg(target_os = "macos")]
    let mut dock_change = None;
    mutate_app_settings(|settings| {
        settings.tray_display_mode = mode;
        #[cfg(target_os = "macos")]
        if ensure_dock_entry_for_tray_mode(settings) {
            dock_change = Some(settings.dock_display_mode);
        }
        Ok(())
    })?;
    #[cfg(target_os = "macos")]
    if let Some(mode) = dock_change {
        apply_dock_display_mode(app, mode);
    }
    let menu_result = refresh(app);
    crate::tray::refresh(app);
    menu_result?;
    Ok(())
}

#[cfg(target_os = "macos")]
pub(crate) fn dock_display_mode_for_item(item_id: &str) -> Option<DockDisplayMode> {
    Some(match item_id {
        DOCK_SHOW_IN_DOCK_ID => DockDisplayMode::ShowInDock,
        DOCK_MENU_BAR_ONLY_ID => DockDisplayMode::MenuBarOnly,
        _ => return None,
    })
}

#[cfg(target_os = "macos")]
pub(crate) fn update_dock_display_mode(app: &AppHandle, mode: DockDisplayMode) {
    if let Err(error) = set_dock_display_mode(app, mode) {
        eprintln!("Failed to update Dock display mode: {error}");
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn set_dock_display_mode<R: Runtime>(
    app: &AppHandle<R>,
    mode: DockDisplayMode,
) -> anyhow::Result<AppSettings> {
    let (settings, changed) = mutate_app_settings(|settings| {
        let dock_changed = settings.dock_display_mode != mode;
        settings.dock_display_mode = mode;
        let tray_changed = ensure_menu_bar_entry_for_dock_mode(settings);
        Ok((settings.clone(), dock_changed || tray_changed))
    })?;

    apply_dock_display_mode(app, settings.dock_display_mode);

    if changed {
        if let Err(error) = refresh(app) {
            eprintln!("Failed to refresh app menu: {error}");
        }
        crate::tray::refresh(app);
    }
    Ok(settings)
}

#[cfg(target_os = "macos")]
fn apply_saved_dock_display_mode<R: Runtime>(app: &AppHandle<R>) {
    let settings = mutate_app_settings(|settings| {
        ensure_menu_bar_entry_for_dock_mode(settings);
        Ok(settings.clone())
    })
    .unwrap_or_default();
    apply_dock_display_mode(app, settings.dock_display_mode);
}

#[cfg(target_os = "macos")]
fn ensure_menu_bar_entry_for_dock_mode(settings: &mut AppSettings) -> bool {
    if settings.dock_display_mode == DockDisplayMode::MenuBarOnly
        && settings.tray_display_mode == TrayDisplayMode::Hidden
    {
        settings.tray_display_mode = TrayDisplayMode::ActiveUsageText;
        true
    } else {
        false
    }
}

#[cfg(target_os = "macos")]
fn ensure_dock_entry_for_tray_mode(settings: &mut AppSettings) -> bool {
    if settings.tray_display_mode == TrayDisplayMode::Hidden
        && settings.dock_display_mode == DockDisplayMode::MenuBarOnly
    {
        settings.dock_display_mode = DockDisplayMode::ShowInDock;
        true
    } else {
        false
    }
}

#[cfg(target_os = "macos")]
fn apply_dock_display_mode<R: Runtime>(app: &AppHandle<R>, mode: DockDisplayMode) {
    let visible = mode == DockDisplayMode::ShowInDock;
    if let Err(error) = app.set_dock_visibility(visible) {
        eprintln!("Failed to update Dock visibility: {error}");
    }
}

#[cfg(target_os = "macos")]
fn build_menu<R: Runtime>(app: &AppHandle<R>, settings: &AppSettings) -> tauri::Result<Menu<R>> {
    use crate::language::{label, plain_label};

    let pkg_info = app.package_info();
    let config = app.config();
    let about_metadata = AboutMetadata {
        name: Some(pkg_info.name.clone()),
        version: Some(pkg_info.version.to_string()),
        copyright: config.bundle.copyright.clone(),
        authors: config
            .bundle
            .publisher
            .clone()
            .map(|publisher| vec![publisher]),
        ..Default::default()
    };

    #[cfg(target_os = "macos")]
    // On macOS check-item constructors take literal text, unlike set_text.
    let dock_settings = Submenu::with_items(
        app,
        label("Dock Icon"),
        true,
        &[
            &CheckMenuItem::with_id(
                app,
                DOCK_SHOW_IN_DOCK_ID,
                plain_label("Show in Dock"),
                true,
                settings.dock_display_mode == DockDisplayMode::ShowInDock,
                None::<&str>,
            )?,
            &CheckMenuItem::with_id(
                app,
                DOCK_MENU_BAR_ONLY_ID,
                plain_label("Menu Bar Only"),
                true,
                settings.dock_display_mode == DockDisplayMode::MenuBarOnly,
                None::<&str>,
            )?,
        ],
    )?;

    let desktop_reopen_settings = MenuItem::with_id(
        app,
        DESKTOP_REOPEN_SETTINGS_ID,
        label("Reopen Codex after force close..."),
        cfg!(any(target_os = "macos", windows)),
        None::<&str>,
    )?;

    #[cfg(target_os = "macos")]
    let settings_menu = Submenu::with_items(
        app,
        label("Settings"),
        true,
        &[&dock_settings, &desktop_reopen_settings],
    )?;

    #[cfg(not(target_os = "macos"))]
    let settings_menu =
        Submenu::with_items(app, label("Settings"), true, &[&desktop_reopen_settings])?;

    let window_menu = Submenu::with_items(
        app,
        label("Window"),
        true,
        &[
            &PredefinedMenuItem::minimize(app, Some(&label("Minimize")))?,
            &PredefinedMenuItem::maximize(app, Some(&label("Zoom")))?,
            #[cfg(target_os = "macos")]
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::close_window(app, Some(&label("Close Window")))?,
        ],
    )?;

    let help_menu = Submenu::with_items(app, label("Help"), true, &[])?;

    Menu::with_items(
        app,
        &[
            #[cfg(target_os = "macos")]
            &Submenu::with_items(
                app,
                pkg_info.name.clone(),
                true,
                &[
                    &PredefinedMenuItem::about(
                        app,
                        Some(&label("About Codex Switcher")),
                        Some(about_metadata),
                    )?,
                    &PredefinedMenuItem::separator(app)?,
                    &settings_menu,
                    &PredefinedMenuItem::separator(app)?,
                    &PredefinedMenuItem::services(app, Some(&label("Services")))?,
                    &PredefinedMenuItem::separator(app)?,
                    &PredefinedMenuItem::hide(app, Some(&label("Hide Codex Switcher")))?,
                    &PredefinedMenuItem::hide_others(app, Some(&label("Hide Others")))?,
                    &PredefinedMenuItem::separator(app)?,
                    &PredefinedMenuItem::quit(app, Some(&label("Quit Codex Switcher")))?,
                ],
            )?,
            #[cfg(not(any(
                target_os = "linux",
                target_os = "dragonfly",
                target_os = "freebsd",
                target_os = "netbsd",
                target_os = "openbsd"
            )))]
            &Submenu::with_items(
                app,
                label("File"),
                true,
                &[
                    &PredefinedMenuItem::close_window(app, Some(&label("Close Window")))?,
                    #[cfg(not(target_os = "macos"))]
                    &PredefinedMenuItem::quit(app, Some(&label("Quit Codex Switcher")))?,
                ],
            )?,
            &Submenu::with_items(
                app,
                label("Edit"),
                true,
                &[
                    &PredefinedMenuItem::undo(app, Some(&label("Undo")))?,
                    &PredefinedMenuItem::redo(app, Some(&label("Redo")))?,
                    &PredefinedMenuItem::separator(app)?,
                    &PredefinedMenuItem::cut(app, Some(&label("Cut")))?,
                    &PredefinedMenuItem::copy(app, Some(&label("Copy")))?,
                    &PredefinedMenuItem::paste(app, Some(&label("Paste")))?,
                    &PredefinedMenuItem::select_all(app, Some(&label("Select All")))?,
                ],
            )?,
            #[cfg(target_os = "macos")]
            &Submenu::with_items(
                app,
                label("View"),
                true,
                &[&PredefinedMenuItem::fullscreen(
                    app,
                    Some(&label("Toggle Full Screen")),
                )?],
            )?,
            #[cfg(not(target_os = "macos"))]
            &settings_menu,
            &window_menu,
            &help_menu,
        ],
    )
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::{ensure_dock_entry_for_tray_mode, ensure_menu_bar_entry_for_dock_mode};
    use crate::types::{AppSettings, DockDisplayMode, TrayDisplayMode};

    #[test]
    fn menu_bar_only_dock_mode_keeps_a_visible_tray_entry() {
        let mut settings = AppSettings {
            tray_display_mode: TrayDisplayMode::Hidden,
            dock_display_mode: DockDisplayMode::MenuBarOnly,
            ..Default::default()
        };

        assert!(ensure_menu_bar_entry_for_dock_mode(&mut settings));
        assert_eq!(settings.tray_display_mode, TrayDisplayMode::ActiveUsageText);
        assert_eq!(settings.dock_display_mode, DockDisplayMode::MenuBarOnly);
    }

    #[test]
    fn hidden_tray_mode_keeps_a_visible_dock_entry() {
        let mut settings = AppSettings {
            tray_display_mode: TrayDisplayMode::Hidden,
            dock_display_mode: DockDisplayMode::MenuBarOnly,
            ..Default::default()
        };

        assert!(ensure_dock_entry_for_tray_mode(&mut settings));
        assert_eq!(settings.tray_display_mode, TrayDisplayMode::Hidden);
        assert_eq!(settings.dock_display_mode, DockDisplayMode::ShowInDock);
    }
}
