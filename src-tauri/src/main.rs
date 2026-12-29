// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(target_os = "linux")]
mod linux_gtk;

fn main() {
    if let Some(code) = codex_switcher_lib::run_cli() {
        std::process::exit(code);
    }

    #[cfg(target_os = "linux")]
    if let Some(appdir) = std::env::var_os("APPDIR") {
        for (key, directory) in [
            ("GST_PLUGIN_SYSTEM_PATH", "gstreamer"),
            ("GST_PLUGIN_SYSTEM_PATH_1_0", "gstreamer-1.0"),
        ] {
            if let Some(value) = std::env::var_os(key)
                .and_then(|value| linux_gtk::host_plugin_path(appdir.as_ref(), directory, &value))
            {
                // This runs before any GUI or runtime threads are started.
                if value.is_empty() {
                    unsafe { std::env::remove_var(key) };
                } else {
                    unsafe { std::env::set_var(key, value) };
                }
            }
        }
    }

    #[cfg(target_os = "linux")]
    for variable in ["GTK_MODULES", "GTK3_MODULES"] {
        if let Some(filtered) = std::env::var_os(variable)
            .as_deref()
            .and_then(linux_gtk::without_appmenu_module)
        {
            unsafe { std::env::set_var(variable, filtered) };
        }
    }

    codex_switcher_lib::run()
}
