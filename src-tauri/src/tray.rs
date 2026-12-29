mod native_menu;

use std::collections::HashMap;
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    LazyLock, Mutex,
};
use std::time::Duration;
#[cfg(not(target_os = "windows"))]
use std::time::Instant;

use tauri::{
    menu::{Menu, MenuItemBuilder, PredefinedMenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Emitter, Manager, PhysicalPosition, Runtime, WebviewUrl, WebviewWindowBuilder,
    WindowEvent,
};

#[cfg(target_os = "macos")]
use tauri::menu::{CheckMenuItemBuilder, Submenu};

use crate::{
    api::usage::get_account_usage,
    auth::{get_account, get_accounts_file, load_accounts, load_app_settings},
    commands::{
        is_codex_running_switch_block, restore_main_window, switch_account_by_id,
        window::TRAY_WINDOW,
    },
    providers::{
        antigravity, claude,
        types::{ProviderAccountInfo, SignInState},
    },
    types::{AccountsStore, TrayApp, TrayDisplayMode, TrayLimits, TrayTitle, UsageInfo},
};

static TRAY_USAGE: LazyLock<Mutex<HashMap<String, UsageInfo>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
/// Whether the title includes Antigravity.
static IS_ANTIGRAVITY_SHOWN: AtomicBool = AtomicBool::new(false);
/// Claude's account that the title is about.
static CLAUDE_IN_USE: Mutex<Option<String>> = Mutex::new(None);
/// The tab shown in the windows, and whether the user picked it.
static SELECTED_TAB: Mutex<Option<(TrayApp, bool)>> = Mutex::new(None);
static TRAY_SWITCH_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static TRAY_SWITCH_SEQUENCE: AtomicU64 = AtomicU64::new(0);

const TRAY_ID: &str = "codex-switcher-tray";
const TRAY_ICON: tauri::image::Image<'static> = tauri::include_image!("./icons/tray.png");
const TRAY_REFRESH_EVENT: &str = "tray-refresh";
const ACCOUNTS_CHANGED_EVENT: &str = "accounts-changed";
const SWITCH_ACCOUNT_BLOCKED_EVENT: &str = "switch-account-blocked";
const ACCOUNT_ITEM_PREFIX: &str = "account:";
const OPEN_ITEM_ID: &str = "open";
const QUIT_ITEM_ID: &str = "quit";
const TRAY_WIDTH: f64 = 300.0;
const TRAY_HEIGHT: f64 = 420.0;
const ACCOUNT_METADATA_REFRESH_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);

#[derive(Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct SwitchAccountBlockedPayload {
    account_id: String,
    error: String,
}

// Retain the existing menu so a language change never reloads the account store.
struct CurrentMenu<R: Runtime> {
    menu: Menu<R>,
    display: Mutex<Option<(TrayDisplayMode, String)>>,
}

pub fn relabel(app: &AppHandle) {
    let Some(state) = app.try_state::<CurrentMenu<tauri::Wry>>() else {
        return;
    };
    let menu = &state.menu;
    for (id, label) in [
        (
            "empty",
            crate::language::label("No accounts configured", "暂无账号"),
        ),
        (
            OPEN_ITEM_ID,
            crate::language::label("Open Codex Switcher", "打开 Codex Switcher"),
        ),
        (QUIT_ITEM_ID, crate::language::label("Quit", "退出")),
    ] {
        if let Some(tauri::menu::MenuItemKind::MenuItem(item)) = menu.get(id) {
            let _ = item.set_text(label);
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(items) = menu.items() {
            for entry in items {
                if let tauri::menu::MenuItemKind::Submenu(sub) = entry {
                    let _ = sub.set_text(crate::language::label("Dock Icon", "程序坞图标"));
                    for (id, label) in [
                        (
                            crate::app_menu::DOCK_SHOW_IN_DOCK_ID,
                            crate::language::label("Show in Dock", "在程序坞显示"),
                        ),
                        (
                            crate::app_menu::DOCK_MENU_BAR_ONLY_ID,
                            crate::language::label("Menu Bar Only", "仅菜单栏"),
                        ),
                    ] {
                        if let Some(tauri::menu::MenuItemKind::Check(item)) = sub.get(id) {
                            let _ = item.set_text(label);
                        }
                    }
                }
            }
        }
    }
}

pub fn setup(app: &AppHandle) -> tauri::Result<()> {
    #[cfg(not(target_os = "linux"))]
    create_tray_window(app)?;

    let menu = build_menu(app, &load_accounts().unwrap_or_default())?;
    app.manage(CurrentMenu {
        menu: menu.clone(),
        display: Mutex::new(None),
    });

    #[cfg(target_os = "linux")]
    let icon = app
        .default_window_icon()
        .cloned()
        .expect("application icon should be configured");

    #[cfg(target_os = "macos")]
    let icon = TRAY_ICON;

    #[cfg(target_os = "windows")]
    let icon = tray_icon_for_theme(current_system_theme());

    let builder = TrayIconBuilder::with_id(TRAY_ID)
        .icon(icon)
        .tooltip("Codex Switcher")
        .menu(&menu)
        .on_menu_event(handle_menu_event);

    #[cfg(target_os = "macos")]
    let builder = builder.icon_as_template(true);

    #[cfg(not(target_os = "linux"))]
    let builder = builder
        .on_tray_icon_event(handle_tray_icon_event)
        .show_menu_on_left_click(false);

    builder.build(app)?;
    refresh_menu(app);

    watch_accounts_file(app.clone());
    #[cfg(target_os = "windows")]
    watch_system_theme(app.clone());
    poll_active_account_usage(app.clone());
    // Windows shows no title.
    #[cfg(not(target_os = "windows"))]
    poll_claude_usage(app.clone());
    poll_account_metadata(app.clone());
    Ok(())
}

pub fn refresh<R: Runtime>(app: &AppHandle<R>) {
    refresh_menu(app);
}

#[cfg(target_os = "windows")]
fn update_theme<R: Runtime>(app: &AppHandle<R>, theme: tauri::Theme) {
    let Some(tray) = app.tray_by_id(TRAY_ID) else {
        return;
    };

    if let Err(error) = tray.set_icon(Some(tray_icon_for_theme(theme))) {
        eprintln!("Failed to update tray icon theme: {error}");
    }
}

#[cfg(any(target_os = "windows", test))]
fn tray_icon_for_theme(theme: tauri::Theme) -> tauri::image::Image<'static> {
    let mut rgba = TRAY_ICON.rgba().to_vec();
    if theme == tauri::Theme::Dark {
        for pixel in rgba.chunks_exact_mut(4) {
            if pixel[3] > 0 {
                pixel[..3].fill(255);
            }
        }
    }

    tauri::image::Image::new_owned(rgba, TRAY_ICON.width(), TRAY_ICON.height())
}

#[cfg(target_os = "windows")]
fn current_system_theme() -> tauri::Theme {
    read_system_theme().unwrap_or(tauri::Theme::Light)
}

#[cfg(target_os = "windows")]
fn read_system_theme() -> Option<tauri::Theme> {
    use windows_sys::Win32::{
        Foundation::ERROR_SUCCESS,
        System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD},
    };

    let subkey = wide_null(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    // The notification area follows Windows' system mode, which is independent of app mode.
    let value_name = wide_null("SystemUsesLightTheme");
    let mut value = 0_u32;
    let mut value_size = std::mem::size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            value_name.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&mut value as *mut u32).cast(),
            &mut value_size,
        )
    };

    (status == ERROR_SUCCESS).then_some(if value == 0 {
        tauri::Theme::Dark
    } else {
        tauri::Theme::Light
    })
}

#[cfg(target_os = "windows")]
fn wide_null(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(target_os = "windows")]
fn watch_system_theme<R: Runtime>(app: AppHandle<R>) {
    std::thread::spawn(move || {
        use windows_sys::Win32::{
            Foundation::{CloseHandle, ERROR_SUCCESS, WAIT_OBJECT_0},
            System::Registry::{
                RegCloseKey, RegNotifyChangeKeyValue, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER,
                KEY_NOTIFY, REG_NOTIFY_CHANGE_LAST_SET,
            },
            System::Threading::{CreateEventW, WaitForSingleObject, INFINITE},
        };

        let subkey = wide_null(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
        let mut key: HKEY = std::ptr::null_mut();
        let open_status =
            unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_NOTIFY, &mut key) };
        if open_status != ERROR_SUCCESS {
            eprintln!("Failed to watch Windows system theme: {open_status}");
            return;
        }

        let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        if event.is_null() {
            eprintln!("Failed to create Windows system theme event");
            unsafe {
                RegCloseKey(key);
            }
            return;
        }

        loop {
            let status =
                unsafe { RegNotifyChangeKeyValue(key, 0, REG_NOTIFY_CHANGE_LAST_SET, event, 1) };
            if status != ERROR_SUCCESS {
                eprintln!("Failed to watch Windows system theme: {status}");
                break;
            }

            if let Some(theme) = read_system_theme() {
                update_theme(&app, theme);
            }

            let wait_status = unsafe { WaitForSingleObject(event, INFINITE) };
            if wait_status != WAIT_OBJECT_0 {
                eprintln!("Failed waiting for Windows system theme change: {wait_status}");
                break;
            }
        }

        unsafe {
            CloseHandle(event);
            RegCloseKey(key);
        }
    });
}

/// Store usage reported by the main app and refresh the native menu labels.
pub fn ingest_usage<R: Runtime>(app: &AppHandle<R>, usages: Vec<UsageInfo>) {
    if let Ok(mut cache) = TRAY_USAGE.lock() {
        for usage in usages {
            crate::auto_warmup::observe_usage(&usage);
            cache.insert(usage.account_id.clone(), usage);
        }
    }
    refresh_menu(app);
}

/// Claude Desktop's account counts, else the one in the terminal, as in the windows.
pub fn show_claude_accounts<R: Runtime>(app: &AppHandle<R>, accounts: &[ProviderAccountInfo]) {
    let is_active = |state: Option<SignInState>| state == Some(SignInState::Active);
    let in_use = accounts
        .iter()
        .find(|account| is_active(account.desktop))
        .or_else(|| accounts.iter().find(|account| is_active(account.terminal)))
        .map(|account| account.id.clone());
    if let Ok(mut shown) = CLAUDE_IN_USE.lock() {
        if *shown == in_use {
            return;
        }
        *shown = in_use;
    }
    refresh_title(app);
}

/// The account's quota was read.
pub fn refresh_claude_title<R: Runtime>(app: &AppHandle<R>, account_id: &str) {
    let is_shown = CLAUDE_IN_USE
        .lock()
        .is_ok_and(|shown| shown.as_deref() == Some(account_id));
    if is_shown {
        refresh_title(app);
    }
}

fn selected_tab() -> Option<TrayApp> {
    SELECTED_TAB.lock().ok()?.map(|(app, _)| app)
}

/// A tab that a window shows by itself never replaces one that the user picked.
pub fn select_tab<R: Runtime>(app: &AppHandle<R>, tab: TrayApp, is_picked: bool) {
    if let Ok(mut selected) = SELECTED_TAB.lock() {
        if !is_picked && selected.is_some_and(|(_, was_picked)| was_picked) {
            return;
        }
        *selected = Some((tab, is_picked));
    }
    refresh_title(app);
}

/// Windows shows no title.
fn refresh_title<R: Runtime>(app: &AppHandle<R>) {
    if cfg!(not(target_os = "windows")) {
        refresh_menu(app);
    }
}

// ============================================================================
// React popup window (used on macOS/Windows via tray click events)
// ============================================================================

#[cfg_attr(target_os = "linux", allow(dead_code))]
fn create_tray_window<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<()> {
    if app.get_webview_window(TRAY_WINDOW).is_some() {
        return Ok(());
    }

    let window = WebviewWindowBuilder::new(app, TRAY_WINDOW, WebviewUrl::App("tray.html".into()))
        .title("Codex Switcher")
        .inner_size(TRAY_WIDTH, TRAY_HEIGHT)
        .resizable(false)
        .decorations(false)
        .transparent(true)
        .always_on_top(true)
        .skip_taskbar(true)
        .visible(false)
        .build()?;

    // Hide the popup as soon as it loses focus so it behaves like a native menu.
    let app_handle = app.clone();
    window.on_window_event(move |event| {
        if let WindowEvent::Focused(false) = event {
            if let Some(window) = app_handle.get_webview_window(TRAY_WINDOW) {
                let _ = window.hide();
            }
        }
    });

    Ok(())
}

#[cfg_attr(target_os = "linux", allow(dead_code))]
fn handle_tray_icon_event<R: Runtime>(tray: &tauri::tray::TrayIcon<R>, event: TrayIconEvent) {
    if let TrayIconEvent::Click {
        button: MouseButton::Left,
        button_state: MouseButtonState::Up,
        position,
        ..
    } = event
    {
        toggle_tray_window(tray.app_handle(), position);
    }
}

#[cfg_attr(target_os = "linux", allow(dead_code))]
fn toggle_tray_window<R: Runtime>(app: &AppHandle<R>, cursor: PhysicalPosition<f64>) {
    let Some(window) = app.get_webview_window(TRAY_WINDOW) else {
        return;
    };

    if window.is_visible().unwrap_or(false) {
        let _ = window.hide();
        return;
    }

    position_near_cursor(&window, cursor);
    let _ = window.show();
    let _ = window.set_focus();
    let _ = app.emit_to(TRAY_WINDOW, TRAY_REFRESH_EVENT, ());
}

#[cfg_attr(target_os = "linux", allow(dead_code))]
fn position_near_cursor<R: Runtime>(
    window: &tauri::WebviewWindow<R>,
    cursor: PhysicalPosition<f64>,
) {
    let size = window.outer_size().ok();
    let width = size.map(|s| s.width as f64).unwrap_or(TRAY_WIDTH);
    let height = size.map(|s| s.height as f64).unwrap_or(TRAY_HEIGHT);

    let x = (cursor.x - width / 2.0).max(0.0);
    // macOS menu bar sits at the top, so drop the popup below the icon.
    // Other platforms keep the tray at the bottom, so float it above the cursor.
    let y = if cfg!(target_os = "macos") {
        cursor.y + 4.0
    } else {
        (cursor.y - height - 4.0).max(0.0)
    };

    let _ = window.set_position(PhysicalPosition::new(x, y));
}

// ============================================================================
// Native menu (the only tray interaction on Linux; right-click on macOS/Windows)
// ============================================================================

fn build_menu<R: Runtime>(app: &AppHandle<R>, store: &AccountsStore) -> tauri::Result<Menu<R>> {
    let menu = Menu::new(app)?;

    native_menu::sync(app, &menu, store, &load_app_settings().unwrap_or_default())?;
    menu.append(&PredefinedMenuItem::separator(app)?)?;
    #[cfg(target_os = "macos")]
    append_dock_settings_menu(app, &menu)?;
    #[cfg(target_os = "macos")]
    menu.append(&PredefinedMenuItem::separator(app)?)?;
    menu.append(
        &MenuItemBuilder::with_id(
            OPEN_ITEM_ID,
            crate::language::label("Open Codex Switcher", "打开 Codex Switcher"),
        )
        .build(app)?,
    )?;
    menu.append(
        &MenuItemBuilder::with_id(QUIT_ITEM_ID, crate::language::label("Quit", "退出"))
            .build(app)?,
    )?;
    Ok(menu)
}

#[cfg(target_os = "macos")]
fn append_dock_settings_menu<R: Runtime>(app: &AppHandle<R>, menu: &Menu<R>) -> tauri::Result<()> {
    let settings = load_app_settings().unwrap_or_default();
    let dock_settings = Submenu::with_items(
        app,
        crate::language::label("Dock Icon", "程序坞图标"),
        true,
        &[
            &CheckMenuItemBuilder::with_id(
                crate::app_menu::DOCK_SHOW_IN_DOCK_ID,
                crate::language::label("Show in Dock", "在程序坞显示"),
            )
            .checked(settings.dock_display_mode == crate::app_menu::DockDisplayMode::ShowInDock)
            .build(app)?,
            &CheckMenuItemBuilder::with_id(
                crate::app_menu::DOCK_MENU_BAR_ONLY_ID,
                crate::language::label("Menu Bar Only", "仅菜单栏"),
            )
            .checked(settings.dock_display_mode == crate::app_menu::DockDisplayMode::MenuBarOnly)
            .build(app)?,
        ],
    )?;
    menu.append(&dock_settings)?;
    Ok(())
}

fn handle_menu_event(app: &AppHandle, event: tauri::menu::MenuEvent) {
    let item_id = event.id().as_ref();

    #[cfg(target_os = "macos")]
    if let Some(mode) = crate::app_menu::dock_display_mode_for_item(item_id) {
        crate::app_menu::update_dock_display_mode(app, mode);
        return;
    }

    match item_id {
        OPEN_ITEM_ID => show_main_window(app),
        QUIT_ITEM_ID => app.exit(0),
        _ => {
            let Some(account_id) = item_id.strip_prefix(ACCOUNT_ITEM_PREFIX) else {
                return;
            };

            let app = app.clone();
            let account_id = account_id.to_string();
            let request_sequence = TRAY_SWITCH_SEQUENCE.fetch_add(1, Ordering::AcqRel) + 1;
            tauri::async_runtime::spawn(async move {
                let _tray_switch_guard = TRAY_SWITCH_LOCK.lock().await;
                if request_sequence != TRAY_SWITCH_SEQUENCE.load(Ordering::Acquire) {
                    return;
                }

                if let Err(error) = switch_account_by_id(&account_id).await {
                    eprintln!("Failed to switch account from tray: {error}");
                    refresh_menu(&app);
                    if is_codex_running_switch_block(&error)
                        || error.starts_with(crate::auth::SIGN_IN_EXPIRED)
                    {
                        show_main_window(&app);
                        let _ = app.emit(
                            SWITCH_ACCOUNT_BLOCKED_EVENT,
                            SwitchAccountBlockedPayload { account_id, error },
                        );
                    }
                    return;
                }

                refresh_menu(&app);
                let _ = app.emit(ACCOUNTS_CHANGED_EVENT, ());
            });
        }
    }
}

fn refresh_menu<R: Runtime>(app: &AppHandle<R>) {
    let app_handle = app.clone();
    if let Err(error) = app.run_on_main_thread(move || {
        refresh_menu_on_main_thread(&app_handle);
    }) {
        eprintln!("Failed to schedule tray menu refresh: {error}");
    }
}

fn refresh_menu_on_main_thread<R: Runtime>(app: &AppHandle<R>) {
    let Some(tray) = app.tray_by_id(TRAY_ID) else {
        return;
    };

    let Some(state) = app.try_state::<CurrentMenu<R>>() else {
        return;
    };
    let store = match load_accounts() {
        Ok(store) => store,
        Err(error) => {
            eprintln!("Failed to read tray accounts: {error}");
            return;
        }
    };
    let settings = load_app_settings().unwrap_or_default();
    let mode = settings.tray_display_mode;
    let antigravity = antigravity::last_usage();
    let is_shown = antigravity.is_some()
        && mode != TrayDisplayMode::Hidden
        && settings
            .tray_title
            .shows(TrayApp::Antigravity, selected_tab());
    IS_ANTIGRAVITY_SHOWN.store(is_shown, Ordering::Relaxed);
    let title = tray_title(
        codex_in_use(store.active_account_id.as_deref()),
        claude_in_use(),
        antigravity.map(Some),
        mode,
        &settings.tray_title,
        selected_tab(),
    )
    .unwrap_or_default();
    if let Err(error) = native_menu::sync(app, &state.menu, &store, &settings) {
        eprintln!("Failed to update tray menu: {error}");
    }
    let last = state.display.lock().unwrap().clone();
    if let Err(error) = refresh_tray_display(&tray, mode, &title, last.as_ref()) {
        eprintln!("Failed to refresh tray display: {error}");
        return;
    }
    *state.display.lock().unwrap() = Some((mode, title));
}

fn refresh_tray_display<R: Runtime>(
    tray: &tauri::tray::TrayIcon<R>,
    mode: TrayDisplayMode,
    title: &str,
    last: Option<&(TrayDisplayMode, String)>,
) -> tauri::Result<()> {
    let hidden = mode == TrayDisplayMode::Hidden;
    if last.is_none_or(|(previous, _)| (*previous == TrayDisplayMode::Hidden) != hidden) {
        tray.set_visible(!hidden)?;
    }
    #[cfg(target_os = "macos")]
    {
        // Text-only mode needs an icon when there is no title left to click.
        let show_icon =
            |mode, title: &str| mode == TrayDisplayMode::IconAndSession || title.is_empty();
        let icon = show_icon(mode, title);
        if !hidden
            && last.is_none_or(|(prev, text)| {
                *prev == TrayDisplayMode::Hidden || show_icon(*prev, text) != icon
            })
        {
            tray.set_icon(icon.then_some(TRAY_ICON))?;
            tray.set_icon_as_template(true)?;
        }
    }
    // An empty string clears the title on macOS. None would leave it in place.
    if last.is_none_or(|(_, previous)| previous != title) {
        tray.set_title(Some(title))?;
    }
    Ok(())
}

fn show_main_window<R: Runtime>(app: &AppHandle<R>) {
    restore_main_window(app);
}

/// An app with an account in use, and what is known of that account's usage.
type InUse = Option<Option<UsageInfo>>;

fn codex_in_use(active_account_id: Option<&str>) -> InUse {
    let active_account_id = active_account_id?;
    Some(
        TRAY_USAGE
            .lock()
            .ok()
            .and_then(|cache| cache.get(active_account_id).cloned()),
    )
}

fn claude_in_use() -> InUse {
    let account_id = CLAUDE_IN_USE.lock().ok()?.clone()?;
    Some(claude::last_usage(&account_id))
}

/// `None` when there is nothing to show. A single app is named only while its tab is
/// followed, as it changes then.
fn tray_title(
    codex: InUse,
    claude: InUse,
    antigravity: InUse,
    mode: TrayDisplayMode,
    choice: &TrayTitle,
    selected_tab: Option<TrayApp>,
) -> Option<String> {
    if mode == TrayDisplayMode::Hidden {
        return None;
    }
    let apps = [
        (TrayApp::Codex, "GPT", codex),
        (TrayApp::Claude, "CLD", claude),
        (TrayApp::Antigravity, "AGY", antigravity),
    ];
    let shown: Vec<_> = apps
        .into_iter()
        .filter(|(app, _, _)| choice.shows(*app, selected_tab))
        .filter_map(|(_, name, usage)| Some((name, usage?)))
        .collect();
    let is_single = shown.len() == 1;
    let text = |usage: Option<UsageInfo>| {
        if matches!(choice.limits, TrayLimits::Auto | TrayLimits::Both) {
            if let Some(monthly) = usage.as_ref().and_then(monthly_only_title) {
                return Some(monthly);
            }
        }
        match (choice.limits, mode) {
            (TrayLimits::Auto, TrayDisplayMode::IconAndSession) if is_single => {
                session_title(usage)
            }
            (TrayLimits::Auto | TrayLimits::Both, _) if is_single => {
                Some(active_usage_title(usage))
            }
            (limits, _) => Some(short_usage_title(usage, limits)),
        }
    };
    if is_single && (!choice.follows_tab || choice.hides_tab_name) {
        return shown.into_iter().find_map(|(_, usage)| text(usage));
    }
    let texts: Vec<_> = shown
        .into_iter()
        .map(|(name, usage)| format!("{name} {}", text(usage).as_deref().unwrap_or("--")))
        .collect();
    (!texts.is_empty()).then(|| texts.join(" · "))
}

// The monthly window can occupy either slot. Explicit window lists can
// also carry it on their own. Keep the period visible even in compact mode.
fn monthly_only_title(usage: &UsageInfo) -> Option<String> {
    if usage.error.is_some() {
        return None;
    }
    let monthly = |minutes: Option<i64>| {
        minutes.is_some_and(|value| (28 * 1440..=31 * 1440).contains(&value))
    };
    let (used, minutes) = match (usage.primary_used_percent, usage.secondary_used_percent) {
        (Some(value), None) if monthly(usage.primary_window_minutes) => {
            (value, usage.primary_window_minutes)
        }
        (None, Some(value)) if monthly(usage.secondary_window_minutes) => {
            (value, usage.secondary_window_minutes)
        }
        (None, None) => {
            let window = usage.windows.as_ref()?.iter().find(|window| {
                monthly(window.window_minutes)
                    || window.id.eq_ignore_ascii_case("monthly")
                    || window.label.eq_ignore_ascii_case("monthly")
            })?;
            (window.used_percent, window.window_minutes)
        }
        _ => return None,
    };
    let label = window_duration_label(minutes).unwrap_or_else(|| "M".into());
    Some(format!("{label}:{}", remaining_percent_label(Some(used))?))
}

/// "88%", or "88/60%" for both limits. Several apps show only the session by default.
fn short_usage_title(usage: Option<UsageInfo>, limits: TrayLimits) -> String {
    let left = |used, minutes: Option<i64>, asked: i64| {
        // Asked for one limit, never show another one in its place.
        let is_asked = limits == TrayLimits::Auto || minutes.is_none_or(|minutes| minutes == asked);
        remaining_percent_label(used).filter(|_| is_asked)
    };
    let usage = usage.filter(|usage| usage.error.is_none());
    let (session, week) = usage.map_or((None, None), |it| {
        (
            left(it.primary_used_percent, it.primary_window_minutes, 5 * 60),
            left(
                it.secondary_used_percent,
                it.secondary_window_minutes,
                7 * 24 * 60,
            ),
        )
    });
    let [session, week] = [session, week].map(|left| left.unwrap_or_else(|| "--".to_string()));
    match limits {
        TrayLimits::Auto | TrayLimits::Session => session,
        TrayLimits::Week => week,
        TrayLimits::Both if week.ends_with('%') => {
            format!("{}/{week}", session.trim_end_matches('%'))
        }
        TrayLimits::Both => format!("{session}/{week}"),
    }
}

// The tray title sits after the icon, e.g. "[icon] 66%".
fn session_title(usage: Option<UsageInfo>) -> Option<String> {
    let usage = usage?;
    session_remaining_title(
        usage.primary_used_percent.or(usage.secondary_used_percent),
        usage.error.is_some(),
    )
}

fn active_usage_title(usage: Option<UsageInfo>) -> String {
    match usage {
        Some(usage) if usage.error.is_none() => usage_title(
            usage.primary_used_percent,
            usage.primary_window_minutes,
            usage.secondary_used_percent,
            usage.secondary_window_minutes,
        ),
        _ => "H:-- W:--".to_string(),
    }
}

fn usage_title(
    primary_used_percent: Option<f64>,
    primary_window_minutes: Option<i64>,
    secondary_used_percent: Option<f64>,
    secondary_window_minutes: Option<i64>,
) -> String {
    let mut parts = Vec::new();
    if let Some(remaining) = remaining_percent_label(primary_used_percent) {
        let label =
            window_duration_label(primary_window_minutes).unwrap_or_else(|| "H".to_string());
        parts.push(format!("{label}:{remaining}"));
    }
    if let Some(remaining) = remaining_percent_label(secondary_used_percent) {
        let label =
            window_duration_label(secondary_window_minutes).unwrap_or_else(|| "W".to_string());
        parts.push(format!("{label}:{remaining}"));
    }

    if parts.is_empty() {
        "H:-- W:--".to_string()
    } else {
        parts.join(" ")
    }
}

fn window_duration_label(window_minutes: Option<i64>) -> Option<String> {
    let minutes = window_minutes?;
    if minutes <= 0 {
        return None;
    }
    if minutes < 24 * 60 {
        Some(format!("{}h", (minutes + 59) / 60))
    } else {
        Some(format!("{}d", (minutes + 24 * 60 - 1) / (24 * 60)))
    }
}

fn session_remaining_title(used_percent: Option<f64>, has_error: bool) -> Option<String> {
    if has_error {
        return None;
    }

    remaining_percent_label(used_percent)
}

fn remaining_percent_label(used_percent: Option<f64>) -> Option<String> {
    let used_percent = used_percent?;
    if !used_percent.is_finite() {
        return None;
    }

    Some(format!("{:.0}%", (100.0 - used_percent).clamp(0.0, 100.0)))
}

// "  —  S:73% W:51%" remaining-quota suffix for a menu label, or "" when unknown.
fn usage_suffix(account_id: &str) -> String {
    let Ok(cache) = TRAY_USAGE.lock() else {
        return String::new();
    };
    let Some(usage) = cache.get(account_id) else {
        return String::new();
    };
    if usage.error.is_some() {
        return String::new();
    }

    if let Some(monthly) = monthly_only_title(usage) {
        return format!("  —  {monthly}");
    }
    let mut parts = Vec::new();
    if let Some(remaining) = session_remaining_title(usage.primary_used_percent, false) {
        let label =
            window_duration_label(usage.primary_window_minutes).unwrap_or_else(|| "S".to_string());
        parts.push(format!("{label}:{remaining}"));
    }
    if let Some(used) = usage.secondary_used_percent {
        if used.is_finite() {
            let label = window_duration_label(usage.secondary_window_minutes)
                .unwrap_or_else(|| "W".to_string());
            parts.push(format!("{label}:{:.0}%", (100.0 - used).clamp(0.0, 100.0)));
        }
    }

    if parts.is_empty() {
        String::new()
    } else {
        format!("  —  {}", parts.join(" "))
    }
}

fn account_menu_id(account_id: &str) -> String {
    format!("{ACCOUNT_ITEM_PREFIX}{account_id}")
}

fn menu_label(label: &str) -> String {
    label.replace('&', "&&")
}

// ============================================================================
// Shared: react to external account changes
// ============================================================================

fn watch_accounts_file<R: Runtime>(app: AppHandle<R>) {
    std::thread::spawn(move || {
        let accounts_path = match get_accounts_file() {
            Ok(path) => path,
            Err(error) => {
                eprintln!("Failed to resolve accounts file for tray: {error}");
                return;
            }
        };
        let mut last_modified = modified_at(&accounts_path);

        loop {
            std::thread::sleep(Duration::from_secs(1));
            let modified = modified_at(&accounts_path);
            if modified != last_modified {
                last_modified = modified;
                refresh_menu(&app); // keep the native menu current
                let _ = app.emit(ACCOUNTS_CHANGED_EVENT, ()); // refresh the React UIs
            }
        }
    });
}

fn modified_at(path: &std::path::Path) -> Option<std::time::SystemTime> {
    path.metadata()
        .and_then(|metadata| metadata.modified())
        .ok()
}

/// Poll the active account's usage so the tray title stays fresh even when the
/// main window's webview poller is hidden or suspended by the OS.
fn poll_active_account_usage<R: Runtime>(app: AppHandle<R>) {
    std::thread::spawn(move || loop {
        let account = load_accounts()
            .ok()
            .and_then(|store| store.active_account_id)
            .and_then(|id| get_account(&id).ok().flatten());

        if let Some(account) = account {
            match tauri::async_runtime::block_on(get_account_usage(&account)) {
                // Keep the last known title on transient fetch errors.
                Ok(usage) => ingest_usage(&app, vec![usage]),
                Err(error) => eprintln!("Failed to poll usage for tray title: {error}"),
            }
        }

        std::thread::sleep(Duration::from_secs(60));
    });
}

/// The same for Claude. It limits how often the quota may be read, so this only
/// steps in when no window has read it for a while.
#[cfg(not(target_os = "windows"))]
fn poll_claude_usage<R: Runtime>(app: AppHandle<R>) {
    std::thread::spawn(move || {
        let mut backoff = crate::auto_warmup::RetryBackoff::default();
        // The main window reads it at the start.
        std::thread::sleep(Duration::from_secs(10));
        loop {
            tauri::async_runtime::block_on(refresh_claude_usage(&app, &mut backoff));
            // A reading of Antigravity goes away after a while, or one of its limits.
            if IS_ANTIGRAVITY_SHOWN.load(Ordering::Relaxed) {
                refresh_menu(&app);
            }
            std::thread::sleep(Duration::from_secs(60));
        }
    });
}

#[cfg(not(target_os = "windows"))]
async fn refresh_claude_usage<R: Runtime>(
    app: &AppHandle<R>,
    backoff: &mut crate::auto_warmup::RetryBackoff,
) {
    use crate::providers::{storage::load_provider_accounts, types::ProviderKind};
    /// The windows read it every five minutes.
    const MAX_AGE: Duration = Duration::from_secs(6 * 60);

    let settings = load_app_settings().unwrap_or_default();
    if settings.tray_display_mode == TrayDisplayMode::Hidden {
        return;
    }
    // Without a saved account nothing of Claude is looked at, so macOS does not
    // ask people who only use Codex about Claude's keychain entries.
    match load_provider_accounts(ProviderKind::Claude) {
        Ok(store) if store.accounts.is_empty() => return show_claude_accounts(app, &[]),
        Ok(_) => {}
        Err(_) => return,
    }
    match claude::list_accounts().await {
        Ok(accounts) => show_claude_accounts(app, &accounts),
        Err(error) => return eprintln!("Failed to list Claude accounts for tray title: {error:#}"),
    }
    let Some(account_id) = CLAUDE_IN_USE.lock().ok().and_then(|shown| shown.clone()) else {
        return;
    };
    // Also when a window got the answer.
    if claude::is_quota_answered(&account_id) {
        backoff.record_success(&account_id);
    }
    if settings.tray_title.shows(TrayApp::Claude, selected_tab())
        && claude::is_quota_unasked_for(&account_id, MAX_AGE)
        && !backoff.is_waiting(&account_id, Instant::now())
    {
        let quota = claude::read_quota(&account_id).await;
        if !quota.is_ok_and(|quota| quota.info.error.is_none()) {
            backoff.record_failure(&account_id, Instant::now());
        }
    }
    // Also without a new answer, as the last one may have run out.
    refresh_menu(app);
}

/// Keep subscription dates current even when the main webview is hidden or
/// suspended. Live metadata stays in memory and is announced to the webviews.
fn poll_account_metadata<R: Runtime>(app: AppHandle<R>) {
    std::thread::spawn(move || loop {
        let accounts = load_accounts()
            .map(|store| store.accounts)
            .unwrap_or_default();

        for account in accounts {
            if matches!(account.auth_data, crate::types::AuthData::ApiKey { .. }) {
                continue;
            }

            if tauri::async_runtime::block_on(crate::commands::refresh_account_metadata(account.id))
                .is_err()
            {
                eprintln!(
                    "[Account] Failed to refresh subscription metadata for: {}",
                    account.name
                );
            }
        }

        let _ = app.emit(ACCOUNTS_CHANGED_EVENT, ());

        std::thread::sleep(ACCOUNT_METADATA_REFRESH_INTERVAL);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn themed_tray_icon_preserves_shape_and_switches_to_white() {
        let light = tray_icon_for_theme(tauri::Theme::Light);
        let dark = tray_icon_for_theme(tauri::Theme::Dark);

        assert_eq!(light.rgba(), TRAY_ICON.rgba());
        assert_eq!(
            dark.rgba().iter().skip(3).step_by(4).collect::<Vec<_>>(),
            TRAY_ICON
                .rgba()
                .iter()
                .skip(3)
                .step_by(4)
                .collect::<Vec<_>>()
        );
        assert!(dark
            .rgba()
            .chunks_exact(4)
            .filter(|pixel| pixel[3] > 0)
            .all(|pixel| pixel[..3] == [255, 255, 255]));
        assert!(dark
            .rgba()
            .chunks_exact(4)
            .zip(TRAY_ICON.rgba().chunks_exact(4))
            .filter(|(_, original)| original[3] == 0)
            .all(|(themed, original)| themed == original));
    }

    #[test]
    fn embedded_tray_icon_is_not_an_opaque_block() {
        let alphas: Vec<_> = TRAY_ICON
            .rgba()
            .iter()
            .skip(3)
            .step_by(4)
            .copied()
            .collect();
        let width = TRAY_ICON.width() as usize;

        assert_eq!(
            [
                alphas[0],
                alphas[width - 1],
                alphas[alphas.len() - width],
                alphas[alphas.len() - 1]
            ],
            [0, 0, 0, 0]
        );
        assert!(alphas.contains(&0));
        assert!(alphas.contains(&255));
    }

    #[test]
    fn account_ids_are_namespaced_for_tray_events() {
        assert_eq!(account_menu_id("abc-123"), "account:abc-123");
    }

    #[test]
    fn menu_labels_escape_mnemonic_markers() {
        assert_eq!(
            menu_label("Research & Development"),
            "Research && Development"
        );
    }

    #[test]
    fn session_title_shows_remaining_percentage() {
        assert_eq!(
            session_remaining_title(Some(34.0), false),
            Some("66%".to_string())
        );
    }

    #[test]
    fn session_title_hides_unknown_or_invalid_usage() {
        assert_eq!(session_remaining_title(None, false), None);
        assert_eq!(session_remaining_title(Some(f64::NAN), false), None);
        assert_eq!(session_remaining_title(Some(34.0), true), None);
    }

    #[test]
    fn session_title_clamps_remaining_percentage() {
        assert_eq!(
            session_remaining_title(Some(-5.0), false),
            Some("100%".to_string())
        );
        assert_eq!(
            session_remaining_title(Some(105.0), false),
            Some("0%".to_string())
        );
    }

    #[test]
    fn usage_title_omits_missing_windows() {
        assert_eq!(
            usage_title(Some(27.0), Some(5 * 60), Some(82.0), Some(30 * 24 * 60)),
            "5h:73% 30d:18%"
        );
        assert_eq!(
            usage_title(None, None, Some(35.0), Some(7 * 24 * 60)),
            "7d:65%"
        );
        assert_eq!(usage_title(Some(27.0), Some(5 * 60), None, None), "5h:73%");
        assert_eq!(usage_title(None, None, None, None), "H:-- W:--");
    }

    #[test]
    fn window_duration_labels_round_to_hours_and_days() {
        assert_eq!(window_duration_label(Some(5 * 60)), Some("5h".to_string()));
        assert_eq!(
            window_duration_label(Some(12 * 60)),
            Some("12h".to_string())
        );
        assert_eq!(
            window_duration_label(Some(7 * 24 * 60)),
            Some("7d".to_string())
        );
        assert_eq!(
            window_duration_label(Some(30 * 24 * 60)),
            Some("30d".to_string())
        );
        assert_eq!(window_duration_label(Some(0)), None);
        assert_eq!(window_duration_label(None), None);
    }

    fn used(session: f64, week: f64) -> InUse {
        let mut usage = UsageInfo::error("a".to_string(), String::new());
        usage.error = None;
        usage.primary_used_percent = Some(session);
        usage.primary_window_minutes = Some(5 * 60);
        usage.secondary_used_percent = Some(week);
        usage.secondary_window_minutes = Some(7 * 24 * 60);
        Some(Some(usage))
    }

    const TEXT: TrayDisplayMode = TrayDisplayMode::ActiveUsageText;
    const ICON: TrayDisplayMode = TrayDisplayMode::IconAndSession;

    fn title(in_use: [InUse; 3], mode: TrayDisplayMode, choice: &TrayTitle) -> Option<String> {
        let [codex, claude, antigravity] = in_use;
        tray_title(codex, claude, antigravity, mode, choice, None)
    }

    fn limits(limits: TrayLimits) -> TrayTitle {
        TrayTitle {
            limits,
            ..Default::default()
        }
    }

    fn weekly_only() -> InUse {
        let mut in_use = used(0.0, 35.0);
        if let Some(Some(usage)) = &mut in_use {
            usage.primary_used_percent = None;
        }
        in_use
    }

    #[test]
    fn monthly_only_is_labeled_in_both_tray_modes_and_across_apps() {
        for slot in 0..3 {
            let mut usage = UsageInfo::error("a".into(), String::new());
            usage.error = None;
            match slot {
                0 => {
                    usage.primary_used_percent = Some(16.0);
                    usage.primary_window_minutes = Some(43200);
                }
                1 => {
                    usage.secondary_used_percent = Some(16.0);
                    usage.secondary_window_minutes = Some(43200);
                }
                _ => {
                    usage.windows = Some(vec![crate::types::UsageWindow {
                        id: "monthly".into(),
                        label: "Monthly".into(),
                        used_percent: 16.0,
                        window_minutes: Some(43200),
                        resets_at: None,
                    }])
                }
            }
            let monthly = || Some(Some(usage.clone()));
            for mode in [TEXT, ICON] {
                for limit in [TrayLimits::Auto, TrayLimits::Both] {
                    let choice = limits(limit);
                    assert_eq!(
                        title([monthly(), None, None], mode, &choice).unwrap(),
                        "30d:84%"
                    );
                    assert!(title([monthly(), used(1.0, 3.0), None], mode, &choice)
                        .unwrap()
                        .starts_with("GPT 30d:84% · CLD "));
                }
                for limit in [TrayLimits::Session, TrayLimits::Week] {
                    assert_eq!(
                        title([monthly(), None, None], mode, &limits(limit)).unwrap(),
                        "--"
                    );
                }
            }
        }
    }

    #[test]
    fn one_app_in_use_shows_its_whole_usage() {
        let one = |usage: InUse, mode| title([usage, None, None], mode, &TrayTitle::default());
        assert_eq!(one(used(12.0, 40.0), TEXT).unwrap(), "5h:88% 7d:60%");
        let claude = [None, used(12.0, 40.0), None];
        let claude = title(claude, TEXT, &TrayTitle::default());
        assert_eq!(claude.unwrap(), "5h:88% 7d:60%");
        assert_eq!(one(Some(None), TEXT).unwrap(), "H:-- W:--");
        assert_eq!(one(used(12.0, 40.0), ICON).unwrap(), "88%");
        assert_eq!(one(weekly_only(), ICON).unwrap(), "65%");
        assert_eq!(one(Some(None), ICON), None);
        for mode in [TEXT, ICON] {
            assert_eq!(one(None, mode), None);
        }
    }

    #[test]
    fn several_apps_in_use_show_the_session_of_each() {
        for mode in [TEXT, ICON] {
            let title = |in_use| title(in_use, mode, &TrayTitle::default()).unwrap();
            let (codex, claude) = (|| used(12.0, 40.0), || used(4.0, 96.0));
            assert_eq!(title([codex(), claude(), None]), "GPT 88% · CLD 96%");
            assert_eq!(
                title([codex(), claude(), used(30.0, 1.0)]),
                "GPT 88% · CLD 96% · AGY 70%"
            );
            assert_eq!(title([weekly_only(), claude(), None]), "GPT -- · CLD 96%");
            assert_eq!(title([codex(), Some(None), None]), "GPT 88% · CLD --");
        }
    }

    #[test]
    fn chosen_limits_are_shown_as_they_are() {
        use TrayLimits::{Both, Session, Week};
        for mode in [TEXT, ICON] {
            let one = |usage, chosen| title([usage, None, None], mode, &limits(chosen));
            assert_eq!(one(used(12.0, 40.0), Session).unwrap(), "88%");
            assert_eq!(one(used(12.0, 40.0), Week).unwrap(), "60%");
            assert_eq!(one(used(12.0, 40.0), Both).unwrap(), "5h:88% 7d:60%");
            // Never the weekly limit in place of the other one.
            assert_eq!(one(weekly_only(), Session).unwrap(), "--");

            let two = |chosen| {
                title(
                    [weekly_only(), used(4.0, 96.0), None],
                    mode,
                    &limits(chosen),
                )
            };
            assert_eq!(two(Session).unwrap(), "GPT -- · CLD 96%");
            assert_eq!(two(Week).unwrap(), "GPT 65% · CLD 4%");
            assert_eq!(two(Both).unwrap(), "GPT --/65% · CLD 96/4%");
        }
        // Codex can also report other periods.
        let lasting = |session, week, chosen| {
            let mut usage = used(12.0, 40.0).flatten().unwrap();
            usage.primary_window_minutes = Some(session);
            usage.secondary_window_minutes = Some(week);
            title([Some(Some(usage)), None, None], TEXT, &limits(chosen)).unwrap()
        };
        for (session, week) in [(60, 43_200), (270, 9_360)] {
            assert_eq!(lasting(session, week, Session), "--");
            assert_eq!(lasting(session, week, Week), "--");
        }
        assert_eq!(lasting(60, 43_200, Both), "1h:88% 30d:60%");
    }

    #[test]
    fn apps_that_were_not_chosen_never_show() {
        let all = || [used(12.0, 40.0), used(4.0, 96.0), used(30.0, 1.0)];
        let without = |hidden_apps: &[TrayApp]| TrayTitle {
            hidden_apps: hidden_apps.to_vec(),
            ..Default::default()
        };
        let only_claude = without(&[TrayApp::Codex, TrayApp::Antigravity]);
        let follow = |in_use: [InUse; 3], mode, tab, hides_tab_name| {
            let [codex, claude, antigravity] = in_use;
            let choice = TrayTitle {
                follows_tab: true,
                hides_tab_name,
                ..only_claude.clone()
            };
            tray_title(codex, claude, antigravity, mode, &choice, tab)
        };
        let followed = |in_use, mode, tab| follow(in_use, mode, tab, false);
        for mode in [TEXT, ICON] {
            assert_eq!(
                title(all(), mode, &without(&[TrayApp::Claude])).unwrap(),
                "GPT 88% · AGY 70%"
            );
            // Signed out of the only chosen app: the others stay away.
            let signed_out = [used(12.0, 40.0), None, used(30.0, 1.0)];
            assert_eq!(title(signed_out, mode, &only_claude), None);

            let codex = followed(all(), mode, Some(TrayApp::Codex)).unwrap();
            assert!(codex.starts_with("GPT ") && !codex.contains('·'), "{codex}");
            let unread = [used(12.0, 40.0), Some(None), None];
            let unread = followed(unread, ICON, Some(TrayApp::Claude));
            assert_eq!(unread.unwrap(), "CLD --");
            let signed_out = [used(12.0, 40.0), None, None];
            assert_eq!(followed(signed_out, mode, Some(TrayApp::Claude)), None);
            assert_eq!(followed(all(), mode, None), None);
        }
        assert_eq!(title(all(), TEXT, &only_claude).unwrap(), "5h:96% 7d:4%");
        let claude = Some(TrayApp::Claude);
        assert_eq!(followed(all(), TEXT, claude).unwrap(), "CLD 5h:96% 7d:4%");
        let unnamed = follow(all(), TEXT, claude, true);
        assert_eq!(unnamed.unwrap(), "5h:96% 7d:4%");
        assert_eq!(follow(all(), ICON, claude, true).unwrap(), "96%");
    }

    #[test]
    fn hidden_tray_mode_has_no_title() {
        let in_use = [used(1.0, 1.0), used(1.0, 1.0), None];
        let hidden = TrayDisplayMode::Hidden;
        assert_eq!(title(in_use, hidden, &TrayTitle::default()), None);
    }

    #[test]
    fn a_limit_disappears_with_its_own_reset() {
        let left = |session: Option<i64>, week: Option<i64>, is_recent: bool| {
            let mut usage = used(12.0, 40.0).flatten().unwrap();
            usage.primary_resets_at = session;
            usage.secondary_resets_at = week;
            let usage = usage.only_current(100, is_recent);
            let is_left = |used: Option<f64>| used.is_some();
            (
                is_left(usage.primary_used_percent),
                is_left(usage.secondary_used_percent),
            )
        };
        assert_eq!(left(Some(101), Some(200), false), (true, true));
        assert_eq!(left(Some(100), Some(200), true), (false, true));
        assert_eq!(left(Some(101), Some(99), true), (true, false));
        assert_eq!(left(None, Some(200), true), (true, true));
        assert_eq!(left(None, Some(200), false), (false, true));
    }
}
