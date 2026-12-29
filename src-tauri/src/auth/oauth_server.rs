//! Local OAuth server for handling ChatGPT login flow

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result};
use base64::Engine;
use rand::RngCore;
use sha2::{Digest, Sha256};
use tiny_http::{Header, Request, Response, Server};
use tokio::sync::oneshot;

use crate::types::{parse_chatgpt_id_token_claims, OAuthLoginInfo, StoredAccount};

const DEFAULT_ISSUER: &str = "https://auth.openai.com";
const CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
const CALLBACK_PORTS: [u16; 2] = [1455, 1457];

fn callback_host(config: Option<&str>) -> Result<IpAddr> {
    match config {
        None | Some("localhost") => Ok(Ipv4Addr::LOCALHOST.into()),
        Some(value) => value
            .parse()
            .context("CODEX_SWITCHER_OAUTH_HOST must be an IP address"),
    }
}

// Only the listener may use a container address. The browser always returns
// to the registered loopback URI and uses the very same port for token exchange.
fn bind_callback<T, E: std::fmt::Display>(
    host: IpAddr,
    mut bind: impl FnMut(SocketAddr) -> std::result::Result<T, E>,
) -> Result<(T, u16)> {
    let [primary, fallback] = CALLBACK_PORTS;
    match bind(SocketAddr::new(host, primary)) {
        Ok(server) => Ok((server, primary)),
        Err(first) => bind(SocketAddr::new(host, fallback))
            .map(|server| (server, fallback))
            .map_err(|second| anyhow::anyhow!(
                "Cannot start OAuth callback on {host}. Port {primary}: {first}. Port {fallback}: {second}. Free one of these ports and retry."
            )),
    }
}

fn callback_uri(port: u16) -> String {
    format!("http://127.0.0.1:{port}/auth/callback")
}

/// PKCE codes for OAuth
#[derive(Debug, Clone)]
pub struct PkceCodes {
    pub code_verifier: String,
    pub code_challenge: String,
}

/// Generate PKCE codes
pub fn generate_pkce() -> PkceCodes {
    let mut bytes = [0u8; 64];
    rand::rng().fill_bytes(&mut bytes);

    let code_verifier = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);
    let digest = Sha256::digest(code_verifier.as_bytes());
    let code_challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest);

    PkceCodes {
        code_verifier,
        code_challenge,
    }
}

/// Generate a random state parameter
fn generate_state() -> String {
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// Build the OAuth authorization URL
fn build_authorize_url(
    issuer: &str,
    client_id: &str,
    redirect_uri: &str,
    pkce: &PkceCodes,
    state: &str,
) -> String {
    let params = [
        ("response_type", "code"),
        ("client_id", client_id),
        ("redirect_uri", redirect_uri),
        (
            "scope",
            "openid profile email offline_access api.connectors.read api.connectors.invoke",
        ),
        ("code_challenge", &pkce.code_challenge),
        ("code_challenge_method", "S256"),
        ("id_token_add_organizations", "true"),
        ("codex_cli_simplified_flow", "true"),
        ("state", state),
        ("originator", "codex_cli_rs"), // Required by OpenAI OAuth
    ];

    let query_string = params
        .iter()
        .map(|(k, v)| format!("{k}={}", urlencoding::encode(v)))
        .collect::<Vec<_>>()
        .join("&");

    format!("{issuer}/oauth/authorize?{query_string}")
}

/// Token response from the OAuth server
#[derive(Debug, Clone, serde::Deserialize)]
struct TokenResponse {
    id_token: String,
    access_token: String,
    refresh_token: String,
}

/// Exchange authorization code for tokens
async fn exchange_code_for_tokens(
    issuer: &str,
    client_id: &str,
    redirect_uri: &str,
    pkce: &PkceCodes,
    code: &str,
) -> Result<TokenResponse> {
    let client = reqwest::Client::new();

    let body = format!(
        "grant_type=authorization_code&code={}&redirect_uri={}&client_id={}&code_verifier={}",
        urlencoding::encode(code),
        urlencoding::encode(redirect_uri),
        urlencoding::encode(client_id),
        urlencoding::encode(&pkce.code_verifier)
    );

    let resp = client
        .post(format!("{issuer}/oauth/token"))
        // An unresponsive token endpoint must not leave the login dialog
        // waiting indefinitely. OAuth authorization codes are single-use:
        // don't automatically retry the exchange after a timeout.
        .timeout(Duration::from_secs(25))
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(body)
        .send()
        .await
        .context("Failed to send token request")?;

    if !resp.status().is_success() {
        let status = resp.status();
        anyhow::bail!("Token exchange failed: {status}");
    }

    let tokens: TokenResponse = resp
        .json()
        .await
        .context("Failed to parse token response")?;
    Ok(tokens)
}

/// OAuth login flow result
pub struct OAuthLoginResult {
    pub account: StoredAccount,
}

/// Start the OAuth login flow
pub async fn start_oauth_login(
    account_name: String,
) -> Result<(
    OAuthLoginInfo,
    oneshot::Receiver<Result<OAuthLoginResult>>,
    Arc<AtomicBool>,
)> {
    let pkce = generate_pkce();
    let state = generate_state();

    let config = std::env::var("CODEX_SWITCHER_OAUTH_HOST").ok();
    let host = callback_host(config.as_deref())?;
    let (server, actual_port) = bind_callback(host, Server::http)?;
    let redirect_uri = callback_uri(actual_port);
    let auth_url = build_authorize_url(DEFAULT_ISSUER, CLIENT_ID, &redirect_uri, &pkce, &state);

    let login_info = OAuthLoginInfo {
        auth_url,
        callback_port: actual_port,
    };

    // Create a channel for the result
    let (tx, rx) = oneshot::channel();
    let cancelled = Arc::new(AtomicBool::new(false));

    // Spawn the server in a background thread
    let server = Arc::new(server);
    let cancelled_clone = cancelled.clone();

    thread::spawn(move || {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let result = runtime.block_on(run_oauth_server(
            server,
            pkce,
            state,
            redirect_uri,
            account_name,
            cancelled_clone,
        ));
        let _ = tx.send(result);
    });

    Ok((login_info, rx, cancelled))
}

/// Run the OAuth callback server
async fn run_oauth_server(
    server: Arc<Server>,
    pkce: PkceCodes,
    expected_state: String,
    redirect_uri: String,
    account_name: String,
    cancelled: Arc<AtomicBool>,
) -> Result<OAuthLoginResult> {
    let timeout = Duration::from_secs(300); // 5 minute timeout
    let start = std::time::Instant::now();

    loop {
        if cancelled.load(Ordering::Relaxed) {
            anyhow::bail!("OAuth login cancelled");
        }

        let remaining = timeout.saturating_sub(start.elapsed());
        anyhow::ensure!(
            !remaining.is_zero(),
            "OAuth login timed out after five minutes. Start a new login."
        );

        // Use recv_timeout to allow checking the timeout
        let request = match server.recv_timeout(remaining.min(Duration::from_millis(100))) {
            Ok(Some(req)) => req,
            Ok(None) => continue,
            Err(error) => return Err(error).context("OAuth callback listener failed"),
        };

        if cancelled.load(Ordering::Relaxed) || start.elapsed() >= timeout {
            let _ = request.respond(
                Response::from_string("Login expired. Start again.").with_status_code(410),
            );
            continue;
        }
        let result = handle_oauth_request(
            request,
            &pkce,
            &expected_state,
            &redirect_uri,
            &account_name,
        )
        .await;

        match result {
            HandleResult::Continue => continue,
            HandleResult::Success(account) => {
                server.unblock();
                return Ok(OAuthLoginResult { account });
            }
            HandleResult::Error(e) => {
                server.unblock();
                return Err(e);
            }
        }
    }
}

enum HandleResult {
    Continue,
    Success(StoredAccount),
    Error(anyhow::Error),
}

async fn handle_oauth_request(
    request: Request,
    pkce: &PkceCodes,
    expected_state: &str,
    redirect_uri: &str,
    account_name: &str,
) -> HandleResult {
    let url_str = request.url().to_string();
    let parsed = match url::Url::parse(&format!("http://localhost{url_str}")) {
        Ok(u) => u,
        Err(_) => {
            let _ = request.respond(Response::from_string("Bad Request").with_status_code(400));
            return HandleResult::Continue;
        }
    };

    let path = parsed.path();

    if path == "/auth/callback" {
        let params: std::collections::HashMap<String, String> =
            parsed.query_pairs().into_owned().collect();

        // Unrelated requests must not terminate a pending login, even if they
        // carry an OAuth error. This matters for published container ports.
        if request.method() != &tiny_http::Method::Get
            || params.get("state").map(String::as_str) != Some(expected_state)
        {
            let _ = request
                .respond(Response::from_string("Invalid sign-in request").with_status_code(400));
            return HandleResult::Continue;
        }

        if let Some(error) = params.get("error") {
            let _ = request.respond(
                Response::from_string("Sign-in failed. Return to Codex Switcher.")
                    .with_status_code(400),
            );
            return HandleResult::Error(anyhow::anyhow!("OAuth error: {error}"));
        }

        // Get the authorization code
        let code = match params.get("code") {
            Some(c) if !c.is_empty() => c.clone(),
            _ => {
                let _ = request.respond(
                    Response::from_string("Missing authorization code").with_status_code(400),
                );
                return HandleResult::Error(anyhow::anyhow!("Missing authorization code"));
            }
        };

        // Exchange code for tokens
        match exchange_code_for_tokens(DEFAULT_ISSUER, CLIENT_ID, redirect_uri, pkce, &code).await {
            Ok(tokens) => {
                // Parse claims from ID token
                let claims = parse_chatgpt_id_token_claims(&tokens.id_token);

                // Create the account
                let account = StoredAccount::new_chatgpt(
                    account_name.to_string(),
                    claims.email,
                    claims.plan_type,
                    claims.subscription_expires_at,
                    tokens.id_token,
                    tokens.access_token,
                    tokens.refresh_token,
                    claims.account_id,
                );

                // Send success response
                let success_html = r#"<!DOCTYPE html>
<html>
<head>
    <title>Login Successful</title>
    <style>
        body { font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, sans-serif; display: flex; justify-content: center; align-items: center; height: 100vh; margin: 0; background: linear-gradient(135deg, #667eea 0%, #764ba2 100%); }
        .container { text-align: center; background: white; padding: 40px 60px; border-radius: 16px; box-shadow: 0 20px 60px rgba(0,0,0,0.3); }
        h1 { color: #333; margin-bottom: 10px; }
        p { color: #666; }
        .checkmark { font-size: 48px; margin-bottom: 20px; }
    </style>
</head>
<body>
    <div class="container">
        <div class="checkmark">✓</div>
        <h1>Authorization received</h1>
        <p>Return to Codex Switcher to finish adding the account.</p>
    </div>
</body>
</html>"#;

                let response = Response::from_string(success_html).with_header(
                    Header::from_bytes(&b"Content-Type"[..], &b"text/html; charset=utf-8"[..])
                        .unwrap(),
                );
                let _ = request.respond(response);

                return HandleResult::Success(account);
            }
            Err(e) => {
                let _ = request.respond(
                    Response::from_string("Token exchange failed. Return to Codex Switcher.")
                        .with_status_code(500),
                );
                return HandleResult::Error(e);
            }
        }
    }

    // Handle other paths
    let _ = request.respond(Response::from_string("Not Found").with_status_code(404));
    HandleResult::Continue
}

/// Wait for the OAuth login to complete
pub async fn wait_for_oauth_login(
    rx: oneshot::Receiver<Result<OAuthLoginResult>>,
) -> Result<StoredAccount> {
    let result = rx.await.context("OAuth login was cancelled")??;
    Ok(result.account)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_uses_registered_loopback_uri_even_for_a_container() {
        let mut attempts = Vec::new();
        let host = callback_host(Some("0.0.0.0")).unwrap();
        let (_, port) = bind_callback(host, |address| {
            attempts.push(address.to_string());
            if address.port() == 1455 {
                Err("in use")
            } else {
                Ok(())
            }
        })
        .unwrap();
        assert_eq!(attempts, ["0.0.0.0:1455", "0.0.0.0:1457"]);
        let pkce = generate_pkce();
        let auth = build_authorize_url(
            DEFAULT_ISSUER,
            CLIENT_ID,
            &callback_uri(port),
            &pkce,
            "state",
        );
        let url = url::Url::parse(&auth).unwrap();
        let params: std::collections::HashMap<_, _> = url.query_pairs().collect();
        assert_eq!(
            params["redirect_uri"],
            "http://127.0.0.1:1457/auth/callback"
        );
        assert_eq!(
            params["scope"],
            "openid profile email offline_access api.connectors.read api.connectors.invoke"
        );
        assert_eq!(params["state"], "state");
        assert_eq!(params["code_challenge_method"], "S256");
        assert!(!auth.contains(&pkce.code_verifier));
    }

    #[test]
    fn default_listener_and_both_port_errors_are_preserved() {
        let host = callback_host(None).unwrap();
        let (addr, port) = bind_callback(host, Ok::<_, String>).unwrap();
        assert_eq!(addr.to_string(), "127.0.0.1:1455");
        assert_eq!(port, 1455);
        assert!(callback_host(Some("invalid")).is_err());
        let error = bind_callback(host, |a| {
            Err::<(), _>(if a.port() == 1455 {
                "os error 10013"
            } else {
                "in use"
            })
        })
        .unwrap_err()
        .to_string();
        assert!(error.contains("1455: os error 10013") && error.contains("1457: in use"));
    }

    #[tokio::test]
    async fn incorrect_state_does_not_cancel_another_login() {
        let server = Server::http("127.0.0.1:0").unwrap();
        let base = format!("http://{}/auth/callback", server.server_addr());
        let listener = tokio::task::spawn_blocking(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(run_oauth_server(
                Arc::new(server),
                generate_pkce(),
                "expected".into(),
                callback_uri(1455),
                String::new(),
                Arc::new(AtomicBool::new(false)),
            ))
        });
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(3))
            .build()
            .unwrap();
        for state in ["wrong", "expected"] {
            let response = client
                .get(format!("{base}?state={state}&error=access_denied"))
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), 400);
        }
        assert_eq!(
            listener.await.unwrap().err().unwrap().to_string(),
            "OAuth error: access_denied"
        );
    }
}
