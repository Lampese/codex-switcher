use std::sync::atomic::{AtomicBool, Ordering};
use tauri::{AppHandle, Emitter};

use crate::auth::{get_accounts_file, get_settings_file, load_app_settings, save_app_settings};
use crate::types::{AppSettings, UiLanguage};

static CHINESE: AtomicBool = AtomicBool::new(false);

pub fn label(english: &'static str, chinese: &'static str) -> &'static str {
    if CHINESE.load(Ordering::Relaxed) {
        chinese
    } else {
        english
    }
}

fn publish_menu_language(app: &AppHandle, mode: UiLanguage, simplified: bool) {
    let chinese =
        mode == UiLanguage::SimplifiedChinese || (mode == UiLanguage::System && simplified);
    if CHINESE.swap(chinese, Ordering::Relaxed) != chinese {
        #[cfg(desktop)]
        {
            let handle = app.clone();
            let _ = app.run_on_main_thread(move || {
                crate::tray::relabel(&handle);
                #[cfg(target_os = "macos")]
                if let Err(err) = crate::app_menu::refresh_labels(&handle) {
                    eprintln!("Menu translation failed: {err}");
                }
            });
        }
    }
}

// Decide once, before any menu can create settings. Legacy settings default to English.
pub fn initialize() -> anyhow::Result<()> {
    if !get_settings_file()?.exists() && !get_accounts_file()?.exists() {
        save_app_settings(&AppSettings {
            ui_language_preference: UiLanguage::System,
            ..Default::default()
        })?;
    }
    Ok(())
}

#[tauri::command]
pub fn get_ui_language(app: AppHandle, simplified: bool) -> Result<UiLanguage, String> {
    let mode = load_app_settings()
        .map_err(|e| e.to_string())?
        .ui_language_preference;
    publish_menu_language(&app, mode, simplified);
    Ok(mode)
}

fn save(mode: UiLanguage) -> anyhow::Result<()> {
    let mut settings = load_app_settings()?;
    settings.ui_language_preference = mode;
    save_app_settings(&settings)
}

#[tauri::command]
pub fn set_ui_language(app: AppHandle, preference: &str, simplified: bool) -> Result<(), String> {
    let mode = match preference {
        "en" => UiLanguage::English,
        "zh-CN" => UiLanguage::SimplifiedChinese,
        "system" => UiLanguage::System,
        _ => return Err("Unknown language".into()),
    };
    save(mode).map_err(|e| e.to_string())?;
    publish_menu_language(&app, mode, simplified);
    app.emit("ui-language-changed", mode)
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::test_support::TestHome;
    use std::fs;

    #[test]
    fn fresh_install_follows_system_and_keeps_explicit_choice() {
        let _home = TestHome::new();
        initialize().unwrap();
        assert_eq!(
            load_app_settings().unwrap().ui_language_preference,
            UiLanguage::System
        );
        save(UiLanguage::SimplifiedChinese).unwrap();
        initialize().unwrap();
        assert_eq!(
            load_app_settings().unwrap().ui_language_preference,
            UiLanguage::SimplifiedChinese
        );
        assert!(!get_accounts_file().unwrap().exists());
    }

    #[test]
    fn legacy_and_unknown_preferences_fall_back_without_touching_accounts() {
        let _home = TestHome::new();
        let accounts = get_accounts_file().unwrap();
        fs::create_dir_all(accounts.parent().unwrap()).unwrap();
        fs::write(&accounts, "sentinel").unwrap();
        initialize().unwrap();
        assert_eq!(
            load_app_settings().unwrap().ui_language_preference,
            UiLanguage::English
        );
        let path = get_settings_file().unwrap();
        for input in [
            r#"{"close_behavior_prompt_enabled":false}"#,
            r#"{"ui_language_preference":"unknown","close_behavior_prompt_enabled":false}"#,
        ] {
            fs::write(&path, input).unwrap();
            initialize().unwrap();
            assert_eq!(
                load_app_settings().unwrap().ui_language_preference,
                UiLanguage::English
            );
            save(UiLanguage::SimplifiedChinese).unwrap();
            assert!(!load_app_settings().unwrap().close_behavior_prompt_enabled);
        }
        assert_eq!(fs::read_to_string(accounts).unwrap(), "sentinel");
    }
}
