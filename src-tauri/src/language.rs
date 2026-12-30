mod catalog;
pub use catalog::UiLanguage;

use std::sync::RwLock;
use tauri::{AppHandle, Emitter};

use crate::auth::{get_accounts_file, get_settings_file, load_app_settings, mutate_app_settings};

static MENU_LANGUAGE: RwLock<UiLanguage> = RwLock::new(UiLanguage::ENGLISH);

pub fn plain_label(source: &'static str) -> &'static str {
    MENU_LANGUAGE.read().unwrap().text(source)
}

// Tauri interprets '&' as a mnemonic in menu labels. Catalogs contain plain text.
pub fn escape_mnemonics(text: &str) -> String {
    text.replace('&', "&&")
}

pub fn label(source: &'static str) -> String {
    escape_mnemonics(plain_label(source))
}

fn publish_menu_language(app: &AppHandle, mode: UiLanguage, system_language: &str) {
    let next = mode.resolve(system_language);
    let previous = std::mem::replace(&mut *MENU_LANGUAGE.write().unwrap(), next);
    if previous != next {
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
    let mode = mutate_app_settings(|settings| {
        if !get_settings_file()?.exists() && !get_accounts_file()?.exists() {
            settings.ui_language_preference = UiLanguage::SYSTEM;
        }
        Ok(settings.ui_language_preference)
    })?;
    *MENU_LANGUAGE.write().unwrap() = mode.resolve("en");
    Ok(())
}

#[tauri::command]
pub fn get_ui_language(app: AppHandle, system_language: &str) -> Result<UiLanguage, String> {
    let mode = load_app_settings()
        .map_err(|e| e.to_string())?
        .ui_language_preference;
    publish_menu_language(&app, mode, system_language);
    Ok(mode)
}

fn save(mode: UiLanguage) -> anyhow::Result<()> {
    mutate_app_settings(|settings| {
        settings.ui_language_preference = mode;
        Ok(())
    })
}

#[tauri::command]
pub fn set_ui_language(
    app: AppHandle,
    preference: &str,
    system_language: &str,
) -> Result<(), String> {
    let mode = UiLanguage::parse(preference).ok_or("Unknown language")?;
    save(mode).map_err(|e| e.to_string())?;
    publish_menu_language(&app, mode, system_language);
    app.emit("ui-language-changed", mode)
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::test_support::TestHome;
    use std::fs;

    #[test]
    fn menu_labels_escape_mnemonic_markers() {
        assert_eq!(
            escape_mnemonics("Research & Development"),
            "Research && Development"
        );
    }

    #[test]
    fn fresh_install_follows_system_and_keeps_explicit_choice() {
        let _home = TestHome::new();
        initialize().unwrap();
        assert_eq!(
            load_app_settings().unwrap().ui_language_preference,
            UiLanguage::SYSTEM
        );
        save(UiLanguage::parse("zh-CN").unwrap()).unwrap();
        initialize().unwrap();
        assert_eq!(
            load_app_settings().unwrap().ui_language_preference,
            UiLanguage::parse("zh-CN").unwrap()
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
            UiLanguage::ENGLISH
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
                UiLanguage::ENGLISH
            );
            save(UiLanguage::parse("zh-CN").unwrap()).unwrap();
            assert!(!load_app_settings().unwrap().close_behavior_prompt_enabled);
        }
        assert_eq!(fs::read_to_string(accounts).unwrap(), "sentinel");
    }
}
