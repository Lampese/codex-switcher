use std::env::{self, VarError};

const DEFAULT_HOST: &str = "127.0.0.1";

fn main() {
    if let Err(error) = run() {
        eprintln!("{error:#}");
        std::process::exit(1);
    }
}

fn run() -> anyhow::Result<()> {
    let host = env::var("CODEX_SWITCHER_WEB_HOST").unwrap_or_else(|_| DEFAULT_HOST.to_string());
    let port = env::var("CODEX_SWITCHER_WEB_PORT")
        .ok()
        .and_then(|value| value.parse::<u16>().ok())
        .unwrap_or(3210);
    // Read once, before starting any threads. Do not pass the secret to child processes.
    let token = match env::var("CODEX_SWITCHER_WEB_TOKEN") {
        Ok(value) => {
            env::remove_var("CODEX_SWITCHER_WEB_TOKEN");
            Some(value)
        }
        Err(VarError::NotPresent) => None,
        Err(VarError::NotUnicode(_)) => anyhow::bail!("Invalid CODEX_SWITCHER_WEB_TOKEN"),
    };

    codex_switcher_lib::web::run_lan_server(&host, port, token)
}
