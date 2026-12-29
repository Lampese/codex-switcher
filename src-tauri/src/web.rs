mod access;
#[cfg(test)]
mod tests;
mod upload;

use std::net::ToSocketAddrs;
use std::path::{Component, Path, PathBuf};

use anyhow::Context;
use axum::{
    extract::{rejection::JsonRejection, DefaultBodyLimit, Path as RoutePath, State},
    http::{header, HeaderValue, StatusCode, Uri},
    middleware,
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::{net::TcpListener, runtime::Runtime};

use access::{WebAccess, MAX_REQUEST_BYTES};
use upload::BackupUpload;

use crate::commands::{
    add_account_from_auth_json_text, add_account_from_file, cancel_login, check_codex_processes,
    complete_login_queued, delete_account, export_accounts_full_encrypted_bytes,
    export_accounts_slim_text, fetch_usage, get_account_usage_stats, get_active_account_info,
    get_masked_account_ids, import_accounts_full_encrypted_bytes, import_accounts_slim_text,
    kill_codex_processes, list_accounts, refresh_account_metadata, refresh_all_accounts_usage,
    rename_account, set_masked_account_ids, start_login, switch_account, warmup_account,
    warmup_all_accounts,
};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AccountIdArgs {
    #[serde(alias = "account_id")]
    account_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RenameAccountArgs {
    #[serde(alias = "account_id")]
    account_id: String,
    #[serde(alias = "new_name")]
    new_name: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LoginArgs {
    #[serde(alias = "account_name")]
    account_name: String,
    #[serde(default, alias = "reauth_account_id")]
    reauth_account_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ImportSlimArgs {
    payload: String,
}

#[derive(Debug, Deserialize)]
struct MaskedIdsArgs {
    ids: Vec<String>,
    masked: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CloseCodexArgs {
    reopen_desktop: Option<bool>,
    force_close: Option<bool>,
    #[serde(default, alias = "require_all_desktops")]
    require_all_desktops: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct UploadAuthJsonArgs {
    #[serde(alias = "skipDuplicate")]
    skip_duplicate: Option<bool>,
    name: String,
    contents: String,
}

#[derive(Debug, Deserialize)]
struct FileImportArgs {
    #[serde(alias = "skipDuplicate")]
    skip_duplicate: Option<bool>,
    path: String,
    name: String,
}

pub fn run_lan_server(host: &str, port: u16, token: Option<String>) -> anyhow::Result<()> {
    // Resolve once so the address that passes the access check is the one we bind.
    let host = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    let address = (host, port)
        .to_socket_addrs()?
        .next()
        .context("No address for Web host")?;
    let access = WebAccess::new(address.ip(), token.as_deref())?;
    drop(token);
    let dist_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("dist");

    Runtime::new()
        .context("Failed to start async runtime")?
        .block_on(async {
            let listener = TcpListener::bind(address)
                .await
                .with_context(|| format!("Failed to bind HTTP server on {address}"))?;
            println!(
                "Codex Switcher web server listening on http://{}",
                listener.local_addr()?
            );
            println!("Serving static files from {}", dist_dir.display());
            if !address.ip().is_loopback() {
                eprintln!("Remote access requires an encrypted tunnel or a TLS-terminating proxy. This listener uses plain HTTP.");
            }
            tokio::spawn(crate::auto_warmup::run_scheduler(None));
            axum::serve(listener, router(dist_dir, access)).await?;
            Ok(())
        })
}

/// Keep Web command ordering independent of the shared storage locks.
/// The browser step, cancellation and independent scheduler settings do not
/// wait on slow usage requests. OAuth completion re-enters before saving.
pub(crate) static COMMAND_QUEUE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn router(dist_dir: PathBuf, access: WebAccess) -> Router {
    let protected = Router::new()
        .route("/session", get(health))
        .route("/invoke/{command}", post(invoke))
        .with_state(BackupUpload::default())
        .layer(DefaultBodyLimit::max(MAX_REQUEST_BYTES))
        .layer(middleware::from_fn_with_state(access, access::guard));

    let api = protected
        .route("/health", get(health))
        .fallback(|| async { api_error(StatusCode::NOT_FOUND, "Unknown API route") })
        .layer(middleware::map_response(
            |mut response: Response| async move {
                response
                    .headers_mut()
                    .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
                response
            },
        ));

    Router::new()
        .nest("/api", api)
        .fallback_service(get(serve_static).with_state(dist_dir))
}

async fn health() -> Json<Value> {
    Json(json!({ "ok": true }))
}

fn api_error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

async fn invoke(
    State(upload): State<BackupUpload>,
    RoutePath(command): RoutePath<String>,
    payload: Result<Json<Value>, JsonRejection>,
) -> Response {
    // Axum bounds the byte stream before deserializing, including chunked bodies.
    let payload = match payload {
        Ok(Json(payload)) => payload,
        Err(error) if error.status() == StatusCode::PAYLOAD_TOO_LARGE => {
            return api_error(StatusCode::PAYLOAD_TOO_LARGE, "Request exceeds 2 MiB");
        }
        Err(error) => return api_error(error.status(), "Invalid JSON request"),
    };
    // A tab closing or locking must not interrupt an accepted command halfway
    // through a credential refresh or leave a pending OAuth login without a receiver.
    let result = tokio::spawn(async move {
        let _queued = match command.as_str() {
            "cancel_login" | "complete_login" | "get_warmup_state" | "set_warmup_policy" => None,
            _ => Some(COMMAND_QUEUE.lock().await),
        };
        invoke_web_command(&command, payload, &upload).await
    })
    .await;
    match result {
        Ok(Ok(value)) => Json(value).into_response(),
        Ok(Err(error)) => api_error(StatusCode::BAD_REQUEST, &error),
        Err(_) => api_error(StatusCode::INTERNAL_SERVER_ERROR, "Web command failed"),
    }
}

async fn invoke_web_command(
    command: &str,
    payload: Value,
    upload: &BackupUpload,
) -> Result<Value, String> {
    match command {
        "list_accounts" => to_json(list_accounts().await?),
        "preview_account_recovery" => to_json(crate::commands::preview_account_recovery().await?),
        "restore_account_list" => {
            #[derive(Deserialize)]
            struct RestoreArgs {
                revision: String,
            }
            let args: RestoreArgs = parse_args(payload)?;
            to_json(crate::commands::restore_account_list(args.revision).await?)
        }
        "get_active_account_info" => to_json(get_active_account_info().await?),
        "add_account_from_file" => {
            let args: FileImportArgs = parse_args(payload)?;
            to_json(add_account_from_file(args.path, args.name, args.skip_duplicate).await?)
        }
        "add_account_from_auth_json_text" => {
            let args: UploadAuthJsonArgs = parse_args(payload)?;
            to_json(
                add_account_from_auth_json_text(args.name, args.contents, args.skip_duplicate)
                    .await?,
            )
        }
        "get_usage" => {
            let args: AccountIdArgs = parse_args(payload)?;
            to_json(fetch_usage(&args.account_id).await?)
        }
        "get_account_reset_credits" => {
            let args: AccountIdArgs = parse_args(payload)?;
            to_json(crate::commands::get_account_reset_credits(args.account_id).await?)
        }
        "get_account_usage_stats" => {
            let args: AccountIdArgs = parse_args(payload)?;
            to_json(get_account_usage_stats(args.account_id).await?)
        }
        "refresh_account_metadata" => {
            let args: AccountIdArgs = parse_args(payload)?;
            to_json(refresh_account_metadata(args.account_id).await?)
        }
        "refresh_all_accounts_usage" => to_json(refresh_all_accounts_usage().await?),
        "get_warmup_state" => to_json(crate::commands::get_warmup_state()?),
        "set_warmup_policy" => {
            #[derive(Deserialize)]
            struct Args {
                patch: crate::auto_warmup::PolicyPatch,
            }
            let args: Args = parse_args(payload)?;
            to_json(crate::commands::set_warmup_policy(args.patch)?)
        }
        "warmup_account" => {
            let args: AccountIdArgs = parse_args(payload)?;
            to_json(warmup_account(args.account_id).await?)
        }
        "warmup_all_accounts" => to_json(warmup_all_accounts().await?),
        "switch_account" => {
            let args: AccountIdArgs = parse_args(payload)?;
            to_json(switch_account(args.account_id).await?)
        }
        "switch_account_if_current" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct ConditionalSwitch {
                account_id: String,
                expected_active_id: Option<String>,
            }
            let args: ConditionalSwitch = parse_args(payload)?;
            to_json(
                crate::commands::switch_account_if_current(
                    args.account_id,
                    args.expected_active_id,
                )
                .await?,
            )
        }
        "delete_account" => {
            let args: AccountIdArgs = parse_args(payload)?;
            to_json(delete_account(args.account_id).await?)
        }
        "rename_account" => {
            let args: RenameAccountArgs = parse_args(payload)?;
            to_json(rename_account(args.account_id, args.new_name).await?)
        }
        "start_login" => {
            let args: LoginArgs = parse_args(payload)?;
            to_json(start_login(args.account_name, args.reauth_account_id).await?)
        }
        "complete_login" => to_json(complete_login_queued(&COMMAND_QUEUE).await?),
        "finish_account_replacement" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Confirmation {
                confirmation_id: String,
                confirm: bool,
            }
            let args: Confirmation = parse_args(payload)?;
            to_json(
                crate::commands::finish_account_replacement(args.confirmation_id, args.confirm)
                    .await?,
            )
        }
        "cancel_login" => to_json(cancel_login().await?),
        "export_accounts_slim_text" => to_json(export_accounts_slim_text().await?),
        "import_accounts_slim_text" => {
            let args: ImportSlimArgs = parse_args(payload)?;
            to_json(import_accounts_slim_text(args.payload).await?)
        }
        "export_accounts_full_encrypted_bytes" => {
            #[derive(Deserialize)]
            struct ExportArgs {
                passphrase: String,
            }
            let args: ExportArgs = parse_args(payload)?;
            let encoded =
                STANDARD.encode(export_accounts_full_encrypted_bytes(args.passphrase).await?);
            to_json(encoded)
        }
        "import_accounts_full_encrypted_bytes" => match upload.receive(parse_args(payload)?)? {
            upload::Received::Pending(id) => Ok(json!({ "uploadId": id })),
            upload::Received::Complete(bytes, passphrase) => {
                to_json(import_accounts_full_encrypted_bytes(bytes, passphrase).await?)
            }
        },
        "get_masked_account_ids" => to_json(get_masked_account_ids().await?),
        "set_masked_account_ids" => {
            let args: MaskedIdsArgs = parse_args(payload)?;
            to_json(set_masked_account_ids(args.ids, args.masked).await?)
        }
        "check_codex_processes" => to_json(check_codex_processes().await?),
        "kill_codex_processes" => {
            let args: CloseCodexArgs = parse_args(payload)?;
            to_json(
                kill_codex_processes(
                    args.reopen_desktop,
                    args.force_close,
                    args.require_all_desktops,
                )
                .await?,
            )
        }
        _ => Err(format!("Unsupported web command: {command}")),
    }
}

fn parse_args<T>(value: Value) -> Result<T, String>
where
    T: DeserializeOwned,
{
    serde_json::from_value(value).map_err(|error| format!("Invalid command payload: {error}"))
}

fn to_json<T>(value: T) -> Result<Value, String>
where
    T: serde::Serialize,
{
    serde_json::to_value(value).map_err(|error| format!("Failed to serialize response: {error}"))
}

async fn serve_static(State(dist_dir): State<PathBuf>, uri: Uri) -> Response {
    let path = Path::new(uri.path().trim_start_matches('/'));
    if path
        .components()
        .any(|part| !matches!(part, Component::Normal(_)))
    {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let mut candidate = dist_dir.join(path);
    if path.extension().is_none()
        && !tokio::fs::metadata(&candidate)
            .await
            .is_ok_and(|meta| meta.is_file())
    {
        candidate = dist_dir.join("index.html");
    }
    let Ok(data) = tokio::fs::read(&candidate).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    (
        [
            (header::CONTENT_TYPE, mime_type_for_path(&candidate)),
            (header::CACHE_CONTROL, "no-cache"),
            (
                header::CONTENT_SECURITY_POLICY,
                "script-src 'self'; connect-src 'self'; object-src 'none'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'",
            ),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        data,
    )
        .into_response()
}

fn mime_type_for_path(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "css" => "text/css; charset=utf-8",
        "html" => "text/html; charset=utf-8",
        "ico" => "image/x-icon",
        "jpeg" | "jpg" => "image/jpeg",
        "js" => "text/javascript; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "png" => "image/png",
        "svg" => "image/svg+xml",
        "txt" => "text/plain; charset=utf-8",
        "webp" => "image/webp",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
pub(crate) async fn test_server(token: Option<&str>) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let access = WebAccess::new(address.ip(), token).unwrap();
    let app = router(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../dist"),
        access,
    );
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{address}"), task)
}
