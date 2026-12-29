//! Local OAuth server for handling ChatGPT login flow

use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener};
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
const CALLBACK_PORTS: [u16; 2] = [1455, 1457];

fn callback_host(config: Option<&str>) -> Result<IpAddr> {
    let value = config.unwrap_or_default().trim();
    if value.is_empty() || value.eq_ignore_ascii_case("localhost") {
        return Ok(Ipv4Addr::LOCALHOST.into());
    }
    let host: Ipv4Addr = value
        .parse()
        .context("CODEX_SWITCHER_OAUTH_HOST must be an IPv4 address")?;
    Ok(host.into())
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

// A cancelled login may still be releasing its listener. Retry only when a
// registered port is in use, preserving the errors for both ports.
async fn start_callback_server(host: IpAddr) -> Result<(Server, u16)> {
    let deadline = Instant::now() + Duration::from_secs(1);
    loop {
        let mut busy = false;
        let result = bind_callback(host, |addr| {
            TcpListener::bind(addr).inspect_err(|err| {
                busy |= err.kind() == ErrorKind::AddrInUse;
            })
        });
        match result {
            Ok((listener, port)) => {
                let server = Server::from_listener(listener, None)
                    .map_err(|err| anyhow::anyhow!("Cannot start OAuth callback: {err}"))?;
                return Ok((server, port));
            }
            Err(_) if busy && Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(err) => return Err(err),
        }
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
    let config = std::env::var("CODEX_SWITCHER_OAUTH_HOST").ok();
    start_oauth_login_on(account_name, config.as_deref()).await
}

async fn start_oauth_login_on(
    account_name: String,
    config: Option<&str>,
) -> Result<(
    OAuthLoginInfo,
    oneshot::Receiver<Result<OAuthLoginResult>>,
    Arc<AtomicBool>,
)> {
    let pkce = generate_pkce();
    let state = generate_state();

    let host = callback_host(config)?;
    let (server, actual_port) = start_callback_server(host).await?;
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
    let start = Instant::now();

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
            respond_to_login(request, 410);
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

// Use fixed copy only. Never include provider parameters, codes or the
// account name in the page shown by the callback listener.
fn login_page(received: bool, chinese: bool) -> String {
    let (title, message) = match (received, chinese) {
        (true, false) => (
            "Authorization received",
            "You can close this tab. Return to Codex Switcher to finish signing in.",
        ),
        (false, false) => (
            "Sign-in didn’t finish",
            "Return to Codex Switcher and open a new sign-in link.",
        ),
        (true, true) => (
            "已收到授权",
            "可以关闭此标签页，回到 Codex Switcher 完成登录。",
        ),
        (false, true) => ("登录未完成", "请回到 Codex Switcher，重新生成登录链接。"),
    };
    include_str!("oauth_result.html")
        .replace("{{language}}", if chinese { "zh-CN" } else { "en" })
        .replace("{{status}}", if received { "success" } else { "error" })
        .replace(
            "{{icon}}",
            if received {
                "M7 12l3 3 7-7"
            } else {
                "M12 7v6m0 4h.01"
            },
        )
        .replace("{{title}}", title)
        .replace("{{message}}", message)
}

fn respond_to_login(request: Request, status: u16) {
    // The browser can be on a different device to the one running Switcher.
    let chinese = request
        .headers()
        .iter()
        .find(|h| h.field.equiv("Accept-Language"))
        .and_then(|h| h.value.as_str().split([',', ';']).next())
        .is_some_and(|lang| {
            matches!(
                lang.trim().to_ascii_lowercase().as_str(),
                "zh" | "zh-cn" | "zh-hans" | "zh-hans-cn" | "zh-sg"
            )
        });
    let mut response =
        Response::from_string(login_page(status == 200, chinese)).with_status_code(status);
    for (name, value) in [
        ("Content-Type", "text/html; charset=utf-8"),
        ("Cache-Control", "no-store"),
        ("Referrer-Policy", "no-referrer"),
        (
            "Content-Security-Policy",
            "default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'",
        ),
    ] {
        response.add_header(Header::from_bytes(name, value).expect("static response header"));
    }
    let _ = request.respond(response);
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
            respond_to_login(request, 400);
            return HandleResult::Continue;
        }

        if let Some(error) = params.get("error") {
            respond_to_login(request, 400);
            return HandleResult::Error(anyhow::anyhow!("OAuth error: {error}"));
        }

        // Get the authorization code
        let code = match params.get("code") {
            Some(c) if !c.is_empty() => c.clone(),
            _ => {
                respond_to_login(request, 400);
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

                respond_to_login(request, 200);
                return HandleResult::Success(account);
            }
            Err(e) => {
                respond_to_login(request, 500);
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
    fn callback_page_distinguishes_authorization_from_finishing_sign_in() {
        for chinese in [false, true] {
            let page = login_page(true, chinese);
            assert!(page.contains(if chinese {
                "已收到授权"
            } else {
                "Authorization received"
            }));
            assert!(page.contains(r#"name="viewport""#));
            assert!(!page.contains("{{"));
            assert!(!page.contains("Login Successful"));
        }
    }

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

    #[test]
    fn callback_host_allows_ipv4_container_addresses_and_empty_values() {
        for host in [None, Some(""), Some("  "), Some(" LocalHost ")] {
            assert_eq!(
                callback_host(host).unwrap(),
                IpAddr::V4(Ipv4Addr::LOCALHOST)
            );
        }
        for host in ["0.0.0.0", "127.0.0.2", "172.17.0.2"] {
            assert_eq!(callback_host(Some(host)).unwrap().to_string(), host);
        }
        for host in ["::1", "::", "[::1]"] {
            assert!(callback_host(Some(host)).is_err());
        }
    }

    #[tokio::test]
    async fn localhost_fallback_receives_redirect_after_immediate_retry() {
        let _busy = TcpListener::bind("127.0.0.1:1455").unwrap();
        let login = || start_oauth_login_on("test".into(), Some("localhost"));
        let (first, previous, cancelled) = login().await.unwrap();
        assert_eq!(first.callback_port, 1457);
        let client = reqwest::Client::builder()
            .no_proxy()
            .pool_max_idle_per_host(0)
            .timeout(Duration::from_secs(3))
            .build()
            .unwrap();
        let probe = client.get("http://127.0.0.1:1457/").send().await.unwrap();
        assert_eq!(probe.status(), 404);
        drop(probe);
        cancelled.store(true, Ordering::Relaxed);

        let (second, result, _) = login().await.unwrap();
        assert_eq!(second.callback_port, 1457);
        let auth = url::Url::parse(&second.auth_url).unwrap();
        let params: std::collections::HashMap<_, _> = auth.query_pairs().collect();
        let redirect = params["redirect_uri"].as_ref();
        let state = params["state"].as_ref();
        assert_eq!(redirect, "http://127.0.0.1:1457/auth/callback");

        // An unrelated error must not cancel the new login.
        let response = client
            .get(redirect)
            .query(&[("error", "access_denied")])
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 400);
        let response = client
            .get(redirect)
            .query(&[("error", "access_denied"), ("state", state)])
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 400);

        for (rx, expected) in [(previous, "cancelled"), (result, "access_denied")] {
            let outcome = tokio::time::timeout(Duration::from_secs(3), rx)
                .await
                .unwrap()
                .unwrap();
            assert!(outcome.is_err_and(|err| err.to_string().contains(expected)));
        }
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
                .header("Accept-Language", "zh-CN,zh;q=0.9,en;q=0.8")
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), 400);
            assert_eq!(response.headers()["cache-control"], "no-store");
            assert_eq!(response.headers()["referrer-policy"], "no-referrer");
            assert!(response.headers()["content-type"]
                .to_str()
                .unwrap()
                .starts_with("text/html"));
            let html = response.text().await.unwrap();
            assert!(html.contains("登录未完成"));
            assert!(!html.contains("access_denied"));
        }
        assert_eq!(
            listener.await.unwrap().err().unwrap().to_string(),
            "OAuth error: access_denied"
        );
    }
}
