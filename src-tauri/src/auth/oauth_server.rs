//! Local OAuth server for handling ChatGPT login flow

use std::io::ErrorKind;
use std::net::{Ipv4Addr, TcpListener};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use base64::Engine;
use rand::RngCore;
use sha2::{Digest, Sha256};
use tiny_http::{Header, Request, Response, Server};
use tokio::sync::oneshot;

use crate::types::{parse_chatgpt_id_token_claims, OAuthLoginInfo, StoredAccount};

const DEFAULT_ISSUER: &str = "https://auth.openai.com";
const CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
/// Ports registered with OpenAI as OAuth redirect targets for this client id.
/// Only these ports produce a valid authorize request; a random local port
/// would always fail provider-side validation.
const REGISTERED_PORTS: [u16; 2] = [1455, 1457];
const DEFAULT_PORT: u16 = REGISTERED_PORTS[0]; // Same as official Codex
/// Env var overriding the host interface the callback server binds to.
/// Defaults to loopback; set e.g. `0.0.0.0` when the app runs in a container
/// and the browser callback is published on host loopback.
const BIND_HOST_ENV: &str = "CODEX_SWITCHER_OAUTH_HOST";
const CALLBACK_POLL_INTERVAL: Duration = Duration::from_secs(1);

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
        let body = resp.text().await.unwrap_or_default();
        anyhow::bail!("Token exchange failed: {status} - {body}");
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

type OAuthLogin = (
    OAuthLoginInfo,
    oneshot::Receiver<Result<OAuthLoginResult>>,
    Arc<AtomicBool>,
);

/// Start the OAuth login flow
pub async fn start_oauth_login(account_name: String) -> Result<OAuthLogin> {
    let configured = std::env::var(BIND_HOST_ENV).ok();
    start_oauth_login_on(account_name, configured.as_deref()).await
}

async fn start_oauth_login_on(
    account_name: String,
    configured: Option<&str>,
) -> Result<OAuthLogin> {
    let pkce = generate_pkce();
    let state = generate_state();

    println!("[OAuth] Starting login for account: {account_name}");
    println!("[OAuth] PKCE challenge: {}", &pkce.code_challenge[..20]);

    let server = start_callback_server(configured).await?;

    let actual_port = match server.server_addr().to_ip() {
        Some(addr) => addr.port(),
        None => anyhow::bail!("Failed to determine server port"),
    };

    let redirect_uri = format!("http://{}:{actual_port}/auth/callback", Ipv4Addr::LOCALHOST);
    let auth_url = build_authorize_url(DEFAULT_ISSUER, CLIENT_ID, &redirect_uri, &pkce, &state);

    println!("[OAuth] Server started on port {actual_port}");
    println!("[OAuth] Redirect URI: {redirect_uri}");
    println!("[OAuth] Auth URL: {auth_url}");

    let login_info = OAuthLoginInfo {
        auth_url: auth_url.clone(),
        callback_port: actual_port,
    };

    // Create a channel for the result
    let (tx, rx) = oneshot::channel();
    let cancelled = Arc::new(AtomicBool::new(false));

    // Spawn the server in a background thread
    let server = Arc::new(server);
    let pkce_clone = pkce.clone();
    let state_clone = state.clone();
    let cancelled_clone = cancelled.clone();

    thread::spawn(move || {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let result = runtime.block_on(run_oauth_server(
            server,
            pkce_clone,
            state_clone,
            redirect_uri,
            account_name,
            cancelled_clone,
        ));
        let _ = tx.send(result);
    });

    Ok((login_info, rx, cancelled))
}

fn callback_host(configured: Option<&str>) -> Result<Ipv4Addr> {
    // The registered redirect always targets IPv4 loopback. A successful
    // bind on ::1 or a different interface could send the code elsewhere.
    let host = configured.unwrap_or_default().trim();
    if host.is_empty() || host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" {
        Ok(Ipv4Addr::LOCALHOST)
    } else if host == "0.0.0.0" {
        Ok(Ipv4Addr::UNSPECIFIED)
    } else {
        anyhow::bail!("{BIND_HOST_ENV} must cover IPv4 loopback (localhost, 127.0.0.1 or 0.0.0.0)")
    }
}

async fn start_callback_server(configured: Option<&str>) -> Result<Server> {
    let host = callback_host(configured)?;
    // A cancelled login can still be in recv_timeout. Try both ports immediately,
    // then allow one polling interval plus a little time for socket teardown.
    let deadline = Instant::now() + CALLBACK_POLL_INTERVAL + Duration::from_millis(250);
    let listener = loop {
        match bind_registered_port(|port| TcpListener::bind((host, port))) {
            Err(err) if err.kind() == ErrorKind::AddrInUse && Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            result => break result,
        }
    }
    .map_err(|err| {
        anyhow::anyhow!(
            "Could not bind OAuth callback on {host} at ports {REGISTERED_PORTS:?}: {err}"
        )
    })?;
    Server::from_listener(listener, None)
        .map_err(|err| anyhow::anyhow!("Could not start OAuth callback server: {err}"))
}

fn bind_registered_port<T, E>(mut bind: impl FnMut(u16) -> Result<T, E>) -> Result<T, E> {
    bind(DEFAULT_PORT).or_else(|_| bind(REGISTERED_PORTS[1]))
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
    let timeout = Duration::from_secs(600); // 10 minute timeout
    let start = Instant::now();

    loop {
        if cancelled.load(Ordering::Relaxed) {
            anyhow::bail!("OAuth login cancelled");
        }

        if start.elapsed() > timeout {
            anyhow::bail!("OAuth login timed out");
        }

        // Use recv_timeout to allow checking the timeout
        let request = match server.recv_timeout(CALLBACK_POLL_INTERVAL) {
            Ok(Some(req)) => req,
            Ok(None) => continue,
            Err(_) => continue,
        };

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
        println!("[OAuth] Received callback request");
        let params: std::collections::HashMap<String, String> =
            parsed.query_pairs().into_owned().collect();

        println!(
            "[OAuth] Callback params: {:?}",
            params.keys().collect::<Vec<_>>()
        );

        // Check for error response
        if let Some(error) = params.get("error") {
            let error_desc = params
                .get("error_description")
                .map(|s| s.as_str())
                .unwrap_or("Unknown error");
            println!("[OAuth] Error from provider: {error} - {error_desc}");
            let _ = request.respond(
                Response::from_string(format!("OAuth Error: {error} - {error_desc}"))
                    .with_status_code(400),
            );
            return HandleResult::Error(anyhow::anyhow!("OAuth error: {error} - {error_desc}"));
        }

        // Verify state
        if params.get("state").map(String::as_str) != Some(expected_state) {
            println!("[OAuth] State mismatch!");
            let _ = request.respond(Response::from_string("State mismatch").with_status_code(400));
            return HandleResult::Error(anyhow::anyhow!("OAuth state mismatch"));
        }

        println!("[OAuth] State verified OK");

        // Get the authorization code
        let code = match params.get("code") {
            Some(c) if !c.is_empty() => c.clone(),
            _ => {
                println!("[OAuth] Missing authorization code");
                let _ = request.respond(
                    Response::from_string("Missing authorization code").with_status_code(400),
                );
                return HandleResult::Error(anyhow::anyhow!("Missing authorization code"));
            }
        };

        println!("[OAuth] Got authorization code, exchanging for tokens...");

        // Exchange code for tokens
        match exchange_code_for_tokens(DEFAULT_ISSUER, CLIENT_ID, redirect_uri, pkce, &code).await {
            Ok(tokens) => {
                println!("[OAuth] Token exchange successful!");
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
        <h1>Login Successful!</h1>
        <p>You can close this window and return to Codex Switcher.</p>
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
                println!("[OAuth] Token exchange failed: {e}");
                let _ = request.respond(
                    Response::from_string(format!("Token exchange failed: {e}"))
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
mod callback_tests {
    use super::*;

    #[test]
    fn callback_host_must_cover_ipv4_loopback() {
        for host in [None, Some("  "), Some(" LocalHost "), Some("127.0.0.1")] {
            assert_eq!(callback_host(host).unwrap(), Ipv4Addr::LOCALHOST);
        }
        assert_eq!(
            callback_host(Some(" 0.0.0.0 ")).unwrap(),
            Ipv4Addr::UNSPECIFIED
        );
        for host in ["::1", "[::1]", "::", "127.0.0.2", "192.0.2.1"] {
            assert!(callback_host(Some(host))
                .unwrap_err()
                .to_string()
                .contains(BIND_HOST_ENV));
        }
    }

    #[tokio::test]
    async fn localhost_fallback_receives_redirect_after_immediate_retry() {
        let _busy = TcpListener::bind("127.0.0.1:1455").unwrap();
        let login = || start_oauth_login_on("test".into(), Some("localhost"));
        let fallback = TcpListener::bind("127.0.0.1:1457").unwrap();
        let blocked = tokio::time::timeout(Duration::from_secs(5), login())
            .await
            .expect("binding must stop retrying if both ports stay busy");
        assert!(blocked.is_err_and(|err| err.to_string().contains("Could not bind")));
        drop(fallback);

        let (first, previous, cancelled) = login().await.unwrap();
        assert_eq!(first.callback_port, 1457);
        let client = reqwest::Client::builder()
            .no_proxy()
            .pool_max_idle_per_host(0)
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        // Ensure the server is running and waiting for the real callback.
        let probe = client.get("http://127.0.0.1:1457/").send().await.unwrap();
        assert_eq!(probe.status(), 404);
        drop(probe);
        cancelled.store(true, Ordering::Relaxed);

        let (second, result, _) = login().await.unwrap();
        assert_eq!(second.callback_port, 1457);
        let redirect = url::Url::parse(&second.auth_url)
            .unwrap()
            .query_pairs()
            .find(|(key, _)| key == "redirect_uri")
            .unwrap()
            .1
            .into_owned();
        assert_eq!(redirect, "http://127.0.0.1:1457/auth/callback");
        // Exercise the callback without exchanging a code with the provider.
        let response = client
            .get(redirect)
            .query(&[("error", "access_denied")])
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 400);
        assert!(response.text().await.unwrap().contains("access_denied"));
        for (rx, expected) in [(previous, "cancelled"), (result, "access_denied")] {
            let outcome = tokio::time::timeout(Duration::from_secs(5), rx)
                .await
                .unwrap()
                .unwrap();
            assert!(outcome.is_err_and(|err| err.to_string().contains(expected)));
        }
    }

    #[test]
    fn callback_only_tries_registered_ports() {
        let mut tried = Vec::new();
        let result = bind_registered_port(|port| {
            tried.push(port);
            if port == 1455 {
                Err("busy")
            } else {
                Ok(port)
            }
        });
        assert_eq!(result, Ok(1457));
        assert_eq!(tried, [1455, 1457]);
        assert_eq!(bind_registered_port(Ok::<_, ()>), Ok(1455));
        assert_eq!(bind_registered_port(Err::<(), _>), Err(1457));
    }
}
