//! Antigravity auth token swapping, OAuth refresh, process control, quota & warmup

use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;
#[cfg(unix)]
use std::time::Instant;

use anyhow::{Context, Result};
use base64::Engine;
use chrono::{DateTime, Utc};
use reqwest::StatusCode;
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::providers::storage::{
    load_provider_accounts, save_provider_accounts, update_provider_account_credentials,
    update_provider_account_plan,
};
use crate::providers::types::{
    KillProviderProcessesResult, ProviderCredentials, ProviderKind, ProviderProcessInfo,
    ProviderStoredAccount,
};
use crate::types::{UsageInfo, UsageWindow};

const GO_KEYRING_BASE64_PREFIX: &str = "go-keyring-base64:";
const ANTIGRAVITY_KEYCHAIN_ACCOUNTS: &[&str] = &["antigravity-unified", "antigravity"];

/// OAuth client used by Antigravity 2.0 unified auth (`gemini:antigravity-unified` / `jetski-standalone-oauth-token`).
const ANTIGRAVITY_UNIFIED_CLIENT_ID: &str =
    "884354919052-36trc1jjb3tguiac32ov6cod268c5blh.apps.googleusercontent.com";
/// OAuth client used by legacy Antigravity IDE (`state.vscdb` `antigravityUnifiedStateSync.oauthToken`).
const ANTIGRAVITY_IDE_CLIENT_ID: &str =
    "1071006060591-tmhssin2h21lcre235vtolojh4g403ep.apps.googleusercontent.com";
const GOOGLE_OAUTH_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const GOOGLE_TOKENINFO_URL: &str = "https://oauth2.googleapis.com/tokeninfo";

/// Antigravity 2.0 consumer AI Code gateway host (fallback for business/non-CCPA accounts).
const AICODE_HOST: &str = "https://aicode.googleapis.com";

/// Cloud Code Assist hosts, in the order Antigravity uses them.
const CLOUDCODE_HOSTS: &[&str] = &[
    "https://daily-cloudcode-pa.googleapis.com",
    "https://cloudcode-pa.googleapis.com",
];
const ANTIGRAVITY_USER_AGENT: &str = "antigravity";
const ANTIGRAVITY_API_CLIENT: &str = "gl-node/24.14.0";
const ANTIGRAVITY_HUB_VERSION: &str = "2.40.0";
const AICODE_ACCOUNT_TRACK_HEADER: &str = "X-Aicode-Account-Track";
const AICODE_ACCOUNT_TRACK_CONSUMER: &str = "consumer";

fn antigravity_hub_user_agent() -> String {
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        other => other,
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        other => other,
    };
    format!(
        "antigravity/hub/{ANTIGRAVITY_HUB_VERSION} (os_type={os}; arch={arch}; aidev_client; auth_method=consumer)"
    )
}

const VSCDB_OAUTH_KEY: &str = "antigravityUnifiedStateSync.oauthToken";
const VSCDB_USER_STATUS_KEY: &str = "antigravityUnifiedStateSync.userStatus";
const VSCDB_OAUTH_SENTINEL: &[u8] = b"oauthTokenInfoSentinelKey";

static CACHED_CLIENT_SECRETS: LazyLock<Mutex<Option<Vec<String>>>> =
    LazyLock::new(|| Mutex::new(None));
static VERIFIED_UNIFIED_SECRET: LazyLock<Mutex<Option<String>>> =
    LazyLock::new(|| Mutex::new(None));
static VERIFIED_IDE_SECRET: LazyLock<Mutex<Option<String>>> =
    LazyLock::new(|| Mutex::new(None));

/// Append a timestamped line to `~/.codex-switcher/antigravity_debug.log` and stderr.
fn ag_debug(message: impl AsRef<str>) {
    let stamp = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
    let line = format!("[{stamp}] {}", message.as_ref());
    eprintln!("[antigravity] {line}");

    let Some(home) = dirs::home_dir() else {
        return;
    };
    let dir = home.join(".codex-switcher");
    if fs::create_dir_all(&dir).is_err() {
        return;
    }
    let log_path = dir.join("antigravity_debug.log");
    const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;
    if fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0) > MAX_LOG_BYTES {
        let _ = fs::rename(&log_path, dir.join("antigravity_debug.log.1"));
    }
    if let Ok(mut file) = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
    {
        use std::io::Write;
        let _ = writeln!(file, "{line}");
    }
}

// ============================================================================
// Minimal Protobuf Helpers for `state.vscdb` (`antigravityUnifiedStateSync.oauthToken`)
// ============================================================================

#[derive(Debug, Clone)]
enum PbValue {
    Varint(u64),
    Bytes(Vec<u8>),
}

#[derive(Debug, Clone)]
struct PbField {
    field: u32,
    value: PbValue,
}

fn read_varint(buf: &[u8], pos: &mut usize) -> Option<u64> {
    let mut val = 0u64;
    let mut shift = 0u32;
    while *pos < buf.len() {
        let b = buf[*pos];
        *pos += 1;
        val |= u64::from(b & 0x7f) << shift;
        if b & 0x80 == 0 {
            return Some(val);
        }
        shift += 7;
        if shift >= 64 {
            return None;
        }
    }
    None
}

fn write_varint(out: &mut Vec<u8>, mut val: u64) {
    loop {
        let byte = (val & 0x7f) as u8;
        val >>= 7;
        if val == 0 {
            out.push(byte);
            break;
        }
        out.push(byte | 0x80);
    }
}

fn write_pb_bytes(out: &mut Vec<u8>, field: u32, bytes: &[u8]) {
    write_varint(out, u64::from((field << 3) | 2));
    write_varint(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

fn write_pb_varint(out: &mut Vec<u8>, field: u32, val: u64) {
    write_varint(out, u64::from(field << 3));
    write_varint(out, val);
}

fn read_pb_fields(buf: &[u8]) -> Vec<PbField> {
    let mut fields = Vec::new();
    let mut pos = 0usize;
    while pos < buf.len() {
        let Some(tag) = read_varint(buf, &mut pos) else {
            break;
        };
        let field = (tag >> 3) as u32;
        let wire = (tag & 7) as u8;
        match wire {
            0 => {
                let Some(v) = read_varint(buf, &mut pos) else {
                    break;
                };
                fields.push(PbField {
                    field,
                    value: PbValue::Varint(v),
                });
            }
            2 => {
                let Some(len) = read_varint(buf, &mut pos) else {
                    break;
                };
                let len = len as usize;
                if pos + len > buf.len() {
                    break;
                }
                fields.push(PbField {
                    field,
                    value: PbValue::Bytes(buf[pos..pos + len].to_vec()),
                });
                pos += len;
            }
            1 => {
                if pos + 8 > buf.len() {
                    break;
                }
                pos += 8;
            }
            5 => {
                if pos + 4 > buf.len() {
                    break;
                }
                pos += 4;
            }
            _ => break,
        }
    }
    fields
}

fn decode_base64_padded(raw: &str) -> Result<Vec<u8>> {
    let clean: String = raw.trim().chars().filter(|c| !c.is_whitespace()).collect();
    if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(&clean) {
        return Ok(bytes);
    }
    let rem = clean.len() % 4;
    let padded = if rem == 0 {
        clean
    } else {
        format!("{clean}{}", "=".repeat(4 - rem))
    };
    base64::engine::general_purpose::STANDARD
        .decode(&padded)
        .context("Failed to base64-decode Antigravity protobuf")
}

#[derive(Debug, Clone)]
struct VscdbOAuthTokens {
    access_token: Option<String>,
    token_type: Option<String>,
    refresh_token: Option<String>,
    expiry_unix: Option<i64>,
}

fn decode_vscdb_oauth_blob(blob_b64: &str) -> Result<VscdbOAuthTokens> {
    let outer_bytes = decode_base64_padded(blob_b64)?;
    let mut access_token = None;
    let mut token_type = None;
    let mut refresh_token = None;
    let mut expiry_unix = None;

    for f1 in read_pb_fields(&outer_bytes) {
        if f1.field != 1 {
            continue;
        }
        let PbValue::Bytes(entry_bytes) = f1.value else {
            continue;
        };
        let entry_fields = read_pb_fields(&entry_bytes);
        let key_bytes = entry_fields.iter().find_map(|f| match (&f.field, &f.value) {
            (1, PbValue::Bytes(b)) => Some(b.as_slice()),
            _ => None,
        });
        let val_bytes = entry_fields.iter().find_map(|f| match (&f.field, &f.value) {
            (2, PbValue::Bytes(b)) => Some(b.as_slice()),
            _ => None,
        });
        let Some(val_bytes) = val_bytes else {
            continue;
        };

        let is_oauth_entry = key_bytes == Some(VSCDB_OAUTH_SENTINEL) || key_bytes.is_none();
        if !is_oauth_entry && access_token.is_some() {
            continue;
        }

        for f3 in read_pb_fields(val_bytes) {
            if f3.field != 1 {
                continue;
            }
            let PbValue::Bytes(inner_b64) = f3.value else {
                continue;
            };
            let Ok(inner_b64_str) = std::str::from_utf8(&inner_b64) else {
                continue;
            };
            let Ok(inner_bytes) = decode_base64_padded(inner_b64_str) else {
                continue;
            };
            let mut found_token = false;
            for f4 in read_pb_fields(&inner_bytes) {
                match (f4.field, f4.value) {
                    (1, PbValue::Bytes(b)) => {
                        if let Ok(s) = String::from_utf8(b) {
                            if s.starts_with("ya29.") {
                                access_token = Some(s);
                                found_token = true;
                            }
                        }
                    }
                    (2, PbValue::Bytes(b)) => {
                        if let Ok(s) = String::from_utf8(b) {
                            if !s.is_empty() {
                                token_type = Some(s);
                            }
                        }
                    }
                    (3, PbValue::Bytes(b)) => {
                        if let Ok(s) = String::from_utf8(b) {
                            if s.starts_with("1//") {
                                refresh_token = Some(s);
                                found_token = true;
                            }
                        }
                    }
                    (4, PbValue::Bytes(b)) => {
                        for ts_field in read_pb_fields(&b) {
                            if ts_field.field == 1 {
                                if let PbValue::Varint(secs) = ts_field.value {
                                    expiry_unix = i64::try_from(secs).ok();
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            if found_token && key_bytes == Some(VSCDB_OAUTH_SENTINEL) {
                return Ok(VscdbOAuthTokens {
                    access_token,
                    token_type,
                    refresh_token,
                    expiry_unix,
                });
            }
        }
    }

    Ok(VscdbOAuthTokens {
        access_token,
        token_type,
        refresh_token,
        expiry_unix,
    })
}

fn encode_vscdb_oauth_blob(
    existing_blob_b64: Option<&str>,
    access_token: &str,
    token_type: &str,
    refresh_token: &str,
    expiry_unix: Option<i64>,
) -> Result<String> {
    let mut inner = Vec::new();
    write_pb_bytes(&mut inner, 1, access_token.as_bytes());
    write_pb_bytes(
        &mut inner,
        2,
        if token_type.is_empty() {
            b"Bearer"
        } else {
            token_type.as_bytes()
        },
    );
    if !refresh_token.is_empty() {
        write_pb_bytes(&mut inner, 3, refresh_token.as_bytes());
    }
    if let Some(secs) = expiry_unix.filter(|s| *s > 0) {
        let mut ts = Vec::new();
        write_pb_varint(&mut ts, 1, secs as u64);
        write_pb_bytes(&mut inner, 4, &ts);
    }

    let inner_b64 = base64::engine::general_purpose::STANDARD.encode(&inner);
    let mut wrapper = Vec::new();
    write_pb_bytes(&mut wrapper, 1, inner_b64.as_bytes());

    let mut oauth_entry = Vec::new();
    write_pb_bytes(&mut oauth_entry, 1, VSCDB_OAUTH_SENTINEL);
    write_pb_bytes(&mut oauth_entry, 2, &wrapper);

    let mut outer = Vec::new();
    let mut replaced = false;
    if let Some(existing) = existing_blob_b64 {
        if let Ok(existing_bytes) = decode_base64_padded(existing) {
            for f1 in read_pb_fields(&existing_bytes) {
                if f1.field != 1 {
                    continue;
                }
                let PbValue::Bytes(entry_bytes) = f1.value else {
                    continue;
                };
                let key = read_pb_fields(&entry_bytes).into_iter().find_map(|f| {
                    if f.field == 1 {
                        if let PbValue::Bytes(b) = f.value {
                            return Some(b);
                        }
                    }
                    None
                });
                if key.as_deref() == Some(VSCDB_OAUTH_SENTINEL) {
                    if !replaced {
                        write_pb_bytes(&mut outer, 1, &oauth_entry);
                        replaced = true;
                    }
                } else {
                    write_pb_bytes(&mut outer, 1, &entry_bytes);
                }
            }
        }
    }
    if !replaced {
        write_pb_bytes(&mut outer, 1, &oauth_entry);
    }

    Ok(base64::engine::general_purpose::STANDARD.encode(&outer))
}

fn scan_bytes_for_email(bytes: &[u8]) -> Option<String> {
    let mut buf = Vec::new();
    for &b in bytes {
        if (33..=126).contains(&b) {
            buf.push(b);
        } else if !buf.is_empty() {
            if let Ok(s) = std::str::from_utf8(&buf) {
                if let Some(email) = find_email_in_text(s) {
                    return Some(email);
                }
            }
            buf.clear();
        }
    }
    if !buf.is_empty() {
        if let Ok(s) = std::str::from_utf8(&buf) {
            return find_email_in_text(s);
        }
    }
    None
}

fn extract_email_from_user_status_blob(blob_b64: &str) -> Option<String> {
    let bytes = decode_base64_padded(blob_b64).ok()?;
    // `antigravityUnifiedStateSync.userStatus` wraps an inner base64 protobuf inside field 1 -> field 2 -> field 1.
    for f1 in read_pb_fields(&bytes) {
        if f1.field != 1 {
            continue;
        }
        let PbValue::Bytes(entry_bytes) = f1.value else {
            continue;
        };
        let val_bytes = read_pb_fields(&entry_bytes).into_iter().find_map(|f| {
            if f.field == 2 {
                if let PbValue::Bytes(b) = f.value {
                    return Some(b);
                }
            }
            None
        });
        let Some(val_bytes) = val_bytes else {
            continue;
        };
        for f3 in read_pb_fields(&val_bytes) {
            if f3.field != 1 {
                continue;
            }
            let PbValue::Bytes(inner_b64) = f3.value else {
                continue;
            };
            if let Ok(inner_b64_str) = std::str::from_utf8(&inner_b64) {
                if let Ok(inner_bytes) = decode_base64_padded(inner_b64_str) {
                    if let Some(email) = scan_bytes_for_email(&inner_bytes) {
                        return Some(email);
                    }
                }
            }
        }
    }
    scan_bytes_for_email(&bytes)
}

fn find_email_in_text(s: &str) -> Option<String> {
    for token in s.split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '@' | '.' | '_' | '-' | '+')) {
        if let Some((local, domain)) = token.split_once('@') {
            if !local.is_empty()
                && domain.contains('.')
                && !domain.starts_with('.')
                && !domain.ends_with('.')
                && !domain.contains("googleusercontent.com")
                && !domain.contains("googleapis.com")
            {
                return Some(token.to_string());
            }
        }
    }
    None
}

// ============================================================================
// `state.vscdb` & Legacy Storage Paths
// ============================================================================

fn state_db_path() -> Result<PathBuf> {
    let config = dirs::config_dir().context("Could not find config directory")?;
    let candidates = ["Antigravity", "Antigravity IDE"]
        .into_iter()
        .map(|name| {
            config
                .join(name)
                .join("User")
                .join("globalStorage")
                .join("state.vscdb")
        })
        .collect::<Vec<_>>();

    let mut existing = candidates
        .iter()
        .filter(|p| p.exists())
        .filter_map(|p| {
            let mtime = fs::metadata(p).and_then(|m| m.modified()).ok()?;
            Some((mtime, p.clone()))
        })
        .collect::<Vec<_>>();
    existing.sort_by_key(|(mtime, _)| *mtime);
    Ok(existing
        .pop()
        .map(|(_, p)| p)
        .unwrap_or_else(|| candidates[0].clone()))
}

fn read_state_db_item(db_path: &Path, key: &str) -> Result<Option<String>> {
    if !db_path.exists() {
        return Ok(None);
    }
    let conn = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| format!("Failed to open {}", db_path.display()))?;
    let _ = conn.busy_timeout(Duration::from_secs(2));
    let mut stmt = conn.prepare("SELECT value FROM ItemTable WHERE key = ?1")?;
    let mut rows = stmt.query([key])?;
    if let Some(row) = rows.next()? {
        let value: String = row.get(0)?;
        return Ok(Some(value));
    }
    Ok(None)
}

fn write_state_db_item(db_path: &Path, key: &str, value: Option<&str>) -> Result<()> {
    if let Some(parent) = db_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let conn = Connection::open(db_path)
        .with_context(|| format!("Failed to open {} for writing", db_path.display()))?;
    let _ = conn.busy_timeout(Duration::from_secs(5));
    conn.execute(
        "CREATE TABLE IF NOT EXISTS ItemTable (key TEXT UNIQUE ON CONFLICT REPLACE, value BLOB)",
        [],
    )?;
    match value {
        Some(val) => {
            conn.execute(
                "INSERT OR REPLACE INTO ItemTable (key, value) VALUES (?1, ?2)",
                [key, val],
            )?;
        }
        None => {
            conn.execute("DELETE FROM ItemTable WHERE key = ?1", [key])?;
        }
    }
    Ok(())
}

fn jetski_token_path() -> Result<PathBuf> {
    let home = dirs::home_dir().context("Could not find home directory")?;
    Ok(home.join(".gemini").join("jetski-standalone-oauth-token"))
}

fn antigravity_support_dir() -> Result<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        let home = dirs::home_dir().context("Could not find home directory")?;
        Ok(home
            .join("Library")
            .join("Application Support")
            .join("Antigravity"))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let config = dirs::config_dir().context("Could not find config directory")?;
        Ok(config.join("Antigravity"))
    }
}

fn antigravity_app_storage_path() -> Result<PathBuf> {
    Ok(antigravity_support_dir()?.join("app_storage.json"))
}

const APP_STORAGE_LOGIN_KEYS: &[&str] = &[
    "agy.onboarding.lastLoginUsername",
    "jetski.onboarding.lastLoginUsername",
];

fn read_app_storage_email() -> Option<String> {
    let path = antigravity_app_storage_path().ok()?;
    let content = fs::read_to_string(path).ok()?;
    let v: Value = serde_json::from_str(&content).ok()?;
    for key in [
        "agy.onboarding.lastLoginUsername",
        "jetski.onboarding.lastLoginUsername",
    ] {
        if let Some(email) = v
            .get(key)
            .and_then(|u| u.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        {
            return Some(email);
        }
    }
    None
}

fn read_keyring_or_jetski_payload() -> Result<Option<Value>> {
    #[cfg(target_os = "macos")]
    {
        if let Ok(Some(payload)) = read_macos_keychain_payload() {
            return Ok(Some(payload));
        }
    }

    #[cfg(target_os = "windows")]
    {
        if let Ok(Some(payload)) = read_windows_credential_payload() {
            return Ok(Some(payload));
        }
    }

    let path = jetski_token_path()?;
    if !path.exists() {
        return Ok(None);
    }

    let raw = fs::read_to_string(&path)
        .with_context(|| format!("Failed to read {}", path.display()))?;
    let parsed: Value = serde_json::from_str(raw.trim())
        .with_context(|| format!("Failed to parse {}", path.display()))?;
    Ok(Some(parsed))
}

/// Read the active Antigravity OAuth payload.
///
/// Prefers Antigravity 2.0's unified credential store (Credential Manager / Keychain
/// `gemini:antigravity-unified` or `~/.gemini/jetski-standalone-oauth-token`), and
/// falls back to legacy Antigravity 1.x `state.vscdb` (`antigravityUnifiedStateSync.oauthToken`)
/// only when no unified token is present.
pub fn read_live_payload() -> Result<Option<Value>> {
    if let Ok(Some(mut unified)) = read_keyring_or_jetski_payload() {
        if extract_access_token(&unified).is_some() || extract_refresh_token(&unified).is_some() {
            if let Some(obj) = unified.as_object_mut() {
                if obj
                    .get("id_token_email")
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().is_empty())
                    .unwrap_or(true)
                {
                    if let Some(email) = read_app_storage_email() {
                        obj.insert("id_token_email".to_string(), Value::String(email));
                    }
                }
            }
            return Ok(Some(unified));
        }
    }

    if let Ok(db_path) = state_db_path() {
        if let Ok(Some(blob)) = read_state_db_item(&db_path, VSCDB_OAUTH_KEY) {
            if let Ok(tokens) = decode_vscdb_oauth_blob(&blob) {
                if tokens.access_token.is_some() || tokens.refresh_token.is_some() {
                    let user_status = read_state_db_item(&db_path, VSCDB_USER_STATUS_KEY)
                        .ok()
                        .flatten();
                    let resolved_email = user_status
                        .as_deref()
                        .and_then(extract_email_from_user_status_blob)
                        .or_else(read_app_storage_email);

                    let expiry_rfc3339 = tokens
                        .expiry_unix
                        .and_then(|ts| DateTime::from_timestamp(ts, 0))
                        .map(|dt| dt.to_rfc3339());

                    let mut obj = serde_json::Map::new();
                    obj.insert(
                        "auth_method".to_string(),
                        Value::String("ide_state_vscdb".to_string()),
                    );
                    obj.insert(
                        "client_id".to_string(),
                        Value::String(ANTIGRAVITY_IDE_CLIENT_ID.to_string()),
                    );
                    if let Some(ref e) = resolved_email {
                        obj.insert("id_token_email".to_string(), Value::String(e.clone()));
                    }
                    let mut token_obj = serde_json::Map::new();
                    if let Some(ref at) = tokens.access_token {
                        token_obj.insert("access_token".to_string(), Value::String(at.clone()));
                    }
                    if let Some(ref rt) = tokens.refresh_token {
                        token_obj.insert("refresh_token".to_string(), Value::String(rt.clone()));
                    }
                    token_obj.insert(
                        "token_type".to_string(),
                        Value::String(
                            tokens
                                .token_type
                                .unwrap_or_else(|| "Bearer".to_string()),
                        ),
                    );
                    if let Some(exp) = expiry_rfc3339 {
                        token_obj.insert("expiry".to_string(), Value::String(exp));
                    }
                    obj.insert("token".to_string(), Value::Object(token_obj));
                    obj.insert("vscdb_oauth_blob".to_string(), Value::String(blob));
                    if let Some(us) = user_status {
                        obj.insert("vscdb_user_status".to_string(), Value::String(us));
                    }
                    return Ok(Some(Value::Object(obj)));
                }
            }
        }
    }

    Ok(None)
}

fn extract_token_expiry(payload: &Value) -> Option<i64> {
    payload
        .get("token")
        .and_then(|t| t.get("expiry"))
        .and_then(|v| v.as_str())
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.timestamp())
}

#[cfg(target_os = "macos")]
fn read_macos_keychain_entry(account: &str) -> Result<Option<Value>> {
    let output = Command::new("security")
        .args([
            "find-generic-password",
            "-s",
            "gemini",
            "-a",
            account,
            "-w",
        ])
        .output()
        .context("Failed to run macOS security CLI")?;

    if !output.status.success() {
        return Ok(None);
    }

    let raw = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if raw.is_empty() {
        return Ok(None);
    }

    let json_str = if let Some(b64) = raw.strip_prefix(GO_KEYRING_BASE64_PREFIX) {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(b64.trim())
            .context("Failed to base64-decode Antigravity keychain entry")?;
        String::from_utf8(bytes).context("Antigravity keychain entry is not valid UTF-8")?
    } else {
        raw
    };

    let parsed: Value = serde_json::from_str(&json_str)
        .context("Failed to parse Antigravity keychain JSON")?;
    Ok(Some(parsed))
}

#[cfg(target_os = "macos")]
fn read_macos_keychain_payload() -> Result<Option<Value>> {
    let mut best: Option<(Value, i64)> = None;

    for &account in ANTIGRAVITY_KEYCHAIN_ACCOUNTS {
        if let Ok(Some(payload)) = read_macos_keychain_entry(account) {
            if extract_access_token(&payload).is_none() {
                continue;
            }
            let exp = extract_token_expiry(&payload).unwrap_or(i64::MIN);
            match &best {
                None => best = Some((payload, exp)),
                Some((_, best_exp)) if exp > *best_exp => best = Some((payload, exp)),
                _ => {}
            }
        }
    }

    Ok(best.map(|(p, _)| p))
}

#[cfg(target_os = "macos")]
fn write_macos_keychain_entry(account: &str, payload: &Value) -> Result<()> {
    let serialized =
        serde_json::to_string(payload).context("Failed to serialize Antigravity token payload")?;
    let encoded = format!(
        "{GO_KEYRING_BASE64_PREFIX}{}",
        base64::engine::general_purpose::STANDARD.encode(serialized.as_bytes())
    );
    let status = Command::new("security")
        .args([
            "add-generic-password",
            "-U",
            "-s",
            "gemini",
            "-a",
            account,
            "-w",
            &encoded,
        ])
        .status()
        .with_context(|| format!("Failed to update Antigravity macOS Keychain entry ({account})"))?;
    if !status.success() {
        anyhow::bail!("macOS Keychain update for Antigravity ({account}) failed");
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn delete_macos_keychain_entry(account: &str) {
    let _ = Command::new("security")
        .args(["delete-generic-password", "-s", "gemini", "-a", account])
        .output();
}

#[cfg(target_os = "windows")]
fn parse_credential_blob(bytes: &[u8]) -> Result<Value> {
    let raw = String::from_utf8(bytes.to_vec())
        .context("Antigravity credential is not valid UTF-8")?;
    let trimmed = raw.trim().trim_end_matches('\0').trim();
    let json_str = if let Some(b64) = trimmed.strip_prefix(GO_KEYRING_BASE64_PREFIX) {
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(b64.trim())
            .context("Failed to base64-decode Antigravity credential")?;
        String::from_utf8(decoded).context("Antigravity credential is not valid UTF-8")?
    } else {
        trimmed.to_string()
    };
    serde_json::from_str(&json_str).context("Failed to parse Antigravity credential JSON")
}

#[cfg(target_os = "windows")]
fn read_windows_credential(account: &str) -> Result<Option<Value>> {
    use windows_sys::Win32::Security::Credentials::{
        CredFree, CredReadW, CREDENTIALW, CRED_TYPE_GENERIC,
    };

    let target: Vec<u16> = format!("gemini:{account}")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut credential: *mut CREDENTIALW = std::ptr::null_mut();
    let ok = unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut credential) };
    if ok == 0 || credential.is_null() {
        return Ok(None);
    }

    let blob = unsafe {
        let entry = &*credential;
        let bytes = if entry.CredentialBlob.is_null() || entry.CredentialBlobSize == 0 {
            Vec::new()
        } else {
            std::slice::from_raw_parts(
                entry.CredentialBlob,
                entry.CredentialBlobSize as usize,
            )
            .to_vec()
        };
        CredFree(credential as *const core::ffi::c_void);
        bytes
    };

    if blob.is_empty() {
        return Ok(None);
    }
    Ok(Some(parse_credential_blob(&blob)?))
}

#[cfg(target_os = "windows")]
fn write_windows_credential(account: &str, payload: &Value) -> Result<()> {
    use windows_sys::Win32::Security::Credentials::{
        CredWriteW, CREDENTIALW, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC,
    };

    let serialized = serde_json::to_string(payload)
        .context("Failed to serialize Antigravity token payload")?;
    let mut blob = serialized.into_bytes();
    let mut target: Vec<u16> = format!("gemini:{account}")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();

    let mut credential: CREDENTIALW = unsafe { std::mem::zeroed() };
    credential.Type = CRED_TYPE_GENERIC;
    credential.TargetName = target.as_mut_ptr();
    credential.CredentialBlobSize = blob.len() as u32;
    credential.CredentialBlob = blob.as_mut_ptr();
    credential.Persist = CRED_PERSIST_LOCAL_MACHINE;

    let ok = unsafe { CredWriteW(&credential, 0) };
    if ok == 0 {
        anyhow::bail!("Windows Credential Manager write failed for gemini:{account}");
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn delete_windows_credential(account: &str) -> Result<()> {
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_NOT_FOUND};
    use windows_sys::Win32::Security::Credentials::{CredDeleteW, CRED_TYPE_GENERIC};

    let target: Vec<u16> = format!("gemini:{account}")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let ok = unsafe { CredDeleteW(target.as_ptr(), CRED_TYPE_GENERIC, 0) };
    if ok == 0 {
        let err = unsafe { GetLastError() };
        if err != ERROR_NOT_FOUND {
            anyhow::bail!(
                "Windows Credential Manager delete failed for gemini:{account} (error {err})"
            );
        }
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn read_windows_credential_payload() -> Result<Option<Value>> {
    let mut best: Option<(Value, i64)> = None;
    for &account in ANTIGRAVITY_KEYCHAIN_ACCOUNTS {
        if let Ok(Some(payload)) = read_windows_credential(account) {
            if extract_access_token(&payload).is_none() {
                continue;
            }
            let exp = extract_token_expiry(&payload).unwrap_or(i64::MIN);
            match &best {
                None => best = Some((payload, exp)),
                Some((_, best_exp)) if exp > *best_exp => best = Some((payload, exp)),
                _ => {}
            }
        }
    }
    Ok(best.map(|(payload, _)| payload))
}

fn write_keyring_and_jetski(payload: &Value) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        let mut unified_payload = payload.clone();
        if let Some(obj) = unified_payload.as_object_mut() {
            obj.insert("unified".to_string(), Value::Bool(true));
        }
        write_macos_keychain_entry("antigravity-unified", &unified_payload)?;
        write_macos_keychain_entry("antigravity", payload)?;
    }

    #[cfg(target_os = "windows")]
    {
        let mut unified_payload = payload.clone();
        if let Some(obj) = unified_payload.as_object_mut() {
            obj.insert("unified".to_string(), Value::Bool(true));
        }
        write_windows_credential("antigravity-unified", &unified_payload)?;
        write_windows_credential("antigravity", payload)?;
    }

    let path = jetski_token_path()?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let pretty = serde_json::to_string_pretty(payload)?;
    fs::write(&path, pretty)
        .with_context(|| format!("Failed to write {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

fn is_ide_state_payload(payload: &Value) -> bool {
    payload.get("vscdb_oauth_blob").is_some()
        || payload
            .get("auth_method")
            .and_then(|v| v.as_str())
            .is_some_and(|m| m == "ide_state_vscdb")
        || payload
            .get("client_id")
            .and_then(|v| v.as_str())
            .is_some_and(|cid| cid == ANTIGRAVITY_IDE_CLIENT_ID)
}

/// Extract the Antigravity 2.0 unified payload (`884354919052-...`) from either a
/// native unified payload or an earlier `v0.2.27-0.2.29` wrapped entry that stored
/// the real unified credentials under `keyring_payload`.
fn extract_unified_payload(payload: &Value) -> Option<Value> {
    if let Some(kp) = payload.get("keyring_payload") {
        if extract_refresh_token(kp).is_some() || extract_access_token(kp).is_some() {
            return Some(kp.clone());
        }
    }
    if !is_ide_state_payload(payload)
        && (extract_refresh_token(payload).is_some() || extract_access_token(payload).is_some())
    {
        return Some(payload.clone());
    }
    None
}

fn sha256_hex(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Compute stable token checksum(s) for an Antigravity payload so live credentials
/// can be matched strictly against stored accounts without trusting stale `active_account_id`.
fn payload_token_checksums(payload: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let primary = extract_unified_payload(payload);
    let source = primary.as_ref().unwrap_or(payload);
    if let Some(rt) = extract_refresh_token(source) {
        out.push(format!("rt:{}", sha256_hex(rt)));
    }
    if let Some(at) = extract_access_token(source) {
        out.push(format!("at:{}", sha256_hex(at)));
    }
    out
}

fn payloads_match_token(a: &Value, b: &Value) -> bool {
    let ca = payload_token_checksums(a);
    let cb = payload_token_checksums(b);
    ca.iter().any(|x| cb.contains(x))
}

/// Write an Antigravity OAuth payload into Keychain / Credential Manager, standalone
/// token file, `app_storage.json`, and (for legacy IDE-only payloads) `state.vscdb`.
pub fn write_live_payload(payload: &Value) -> Result<()> {
    if let Some(unified) = extract_unified_payload(payload) {
        write_keyring_and_jetski(&unified)?;
        if let Some(email) = extract_email(&unified).or_else(|| extract_email(payload)) {
            let _ = update_app_storage_email(&email);
        }
        return Ok(());
    }

    if is_ide_state_payload(payload) {
        let db_path = state_db_path()?;
        let access_token = extract_access_token(payload).unwrap_or("");
        let refresh_token = extract_refresh_token(payload).unwrap_or("");
        let token_type = payload
            .get("token")
            .and_then(|t| t.get("token_type"))
            .and_then(|v| v.as_str())
            .unwrap_or("Bearer");
        let expiry_unix = extract_token_expiry(payload);
        let base_blob = payload
            .get("vscdb_oauth_blob")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .or_else(|| read_state_db_item(&db_path, VSCDB_OAUTH_KEY).ok().flatten());

        let updated_blob = encode_vscdb_oauth_blob(
            base_blob.as_deref(),
            access_token,
            token_type,
            refresh_token,
            expiry_unix,
        )?;
        write_state_db_item(&db_path, VSCDB_OAUTH_KEY, Some(&updated_blob))?;

        let user_status = payload.get("vscdb_user_status").and_then(|v| v.as_str());
        let _ = write_state_db_item(&db_path, VSCDB_USER_STATUS_KEY, user_status);
    } else {
        write_keyring_and_jetski(payload)?;
    }

    if let Some(email) = extract_email(payload) {
        let _ = update_app_storage_email(&email);
    }

    Ok(())
}

fn update_app_storage_email(email: &str) -> Result<()> {
    let path = antigravity_app_storage_path()?;
    if !path.exists() {
        return Ok(());
    }
    let content = fs::read_to_string(&path)?;
    let mut json: Value = serde_json::from_str(&content)?;
    if let Some(obj) = json.as_object_mut() {
        obj.insert(
            "agy.onboarding.lastLoginUsername".to_string(),
            Value::String(email.to_string()),
        );
        obj.insert(
            "jetski.onboarding.lastLoginUsername".to_string(),
            Value::String(email.to_string()),
        );
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, serde_json::to_string_pretty(&json)?)?;
        fs::rename(&tmp, &path)?;
    }
    Ok(())
}

fn remove_file_or_dir_if_exists(path: &Path) -> Result<()> {
    if !path.exists() {
        return Ok(());
    }
    if path.is_dir() {
        fs::remove_dir_all(path)
            .with_context(|| format!("Failed to remove directory {}", path.display()))?;
        return Ok(());
    }
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err).with_context(|| format!("Failed to remove {}", path.display())),
    }
}

fn clear_app_storage_login_keys_at(path: &Path) -> Result<()> {
    if !path.exists() {
        return Ok(());
    }
    let content = fs::read_to_string(path)
        .with_context(|| format!("Failed to read {}", path.display()))?;
    let mut json: Value = serde_json::from_str(&content)
        .with_context(|| format!("Failed to parse {}", path.display()))?;
    if let Some(obj) = json.as_object_mut() {
        let mut changed = false;
        for &key in APP_STORAGE_LOGIN_KEYS {
            if obj.remove(key).is_some() {
                changed = true;
            }
        }
        if changed {
            let tmp = path.with_extension("json.tmp");
            fs::write(&tmp, serde_json::to_string_pretty(&json)?)
                .with_context(|| format!("Failed to write {}", tmp.display()))?;
            fs::rename(&tmp, path)
                .with_context(|| format!("Failed to replace {}", path.display()))?;
        }
    }
    Ok(())
}

fn clear_vscdb_auth_items_at(db_path: &Path) -> Result<()> {
    if !db_path.exists() {
        return Ok(());
    }
    write_state_db_item(db_path, VSCDB_OAUTH_KEY, None)?;
    write_state_db_item(db_path, VSCDB_USER_STATUS_KEY, None)?;
    Ok(())
}

/// Clear all local Antigravity auth credentials on disk / OS keyring without
/// contacting any Google server or revoking saved refresh tokens.
pub fn clear_live_auth() -> Result<()> {
    #[cfg(target_os = "windows")]
    {
        for &account in ANTIGRAVITY_KEYCHAIN_ACCOUNTS {
            delete_windows_credential(account)?;
        }
    }

    #[cfg(target_os = "macos")]
    {
        for &account in ANTIGRAVITY_KEYCHAIN_ACCOUNTS {
            delete_macos_keychain_entry(account);
        }
    }

    if let Some(home) = dirs::home_dir() {
        let gemini_dir = home.join(".gemini");
        for filename in ["jetski-standalone-oauth-token", "antigravity-unified-session"] {
            remove_file_or_dir_if_exists(&gemini_dir.join(filename))?;
        }
    }

    if let Ok(support_dir) = antigravity_support_dir() {
        remove_file_or_dir_if_exists(&support_dir.join("credential-user-scope"))?;
    }

    if let Ok(app_storage) = antigravity_app_storage_path() {
        clear_app_storage_login_keys_at(&app_storage)?;
    }

    if let Ok(db_path) = state_db_path() {
        clear_vscdb_auth_items_at(&db_path)?;
    }

    let mut store = load_provider_accounts(ProviderKind::Antigravity)?;
    if store.active_account_id.is_some() {
        store.active_account_id = None;
        save_provider_accounts(ProviderKind::Antigravity, &store)?;
    }

    ag_debug("clear_live_auth: cleared local Antigravity auth");
    Ok(())
}

pub fn extract_email(payload: &Value) -> Option<String> {
    payload
        .get("keyring_payload")
        .and_then(|kp| kp.get("id_token_email"))
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            payload
                .get("id_token_email")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .or_else(|| {
            payload
                .get("vscdb_user_status")
                .and_then(|v| v.as_str())
                .and_then(extract_email_from_user_status_blob)
        })
}

pub fn extract_access_token(payload: &Value) -> Option<&str> {
    payload
        .get("token")
        .and_then(|t| t.get("access_token"))
        .and_then(|v| v.as_str())
        .or_else(|| payload.get("access_token").and_then(|v| v.as_str()))
        .filter(|s| !s.is_empty())
}

pub fn extract_refresh_token(payload: &Value) -> Option<&str> {
    payload
        .get("token")
        .and_then(|t| t.get("refresh_token"))
        .and_then(|v| v.as_str())
        .or_else(|| payload.get("refresh_token").and_then(|v| v.as_str()))
        .filter(|s| !s.is_empty())
}

/// Snapshot the currently active Antigravity session into a new StoredAccount.
pub fn import_current_account(name: String) -> Result<ProviderStoredAccount> {
    let payload = read_live_payload()?.context(
        "No active Antigravity login found in Antigravity state.vscdb, Keychain, or ~/.gemini/jetski-standalone-oauth-token",
    )?;
    if extract_access_token(&payload).is_none() && extract_refresh_token(&payload).is_none() {
        anyhow::bail!("Active Antigravity credentials do not contain an OAuth token");
    }
    let email = extract_email(&payload);

    Ok(ProviderStoredAccount::new(
        ProviderKind::Antigravity,
        name,
        email,
        None,
        ProviderCredentials::Antigravity { payload },
    ))
}

/// Import an Antigravity account from a JSON token file.
pub fn import_from_file(path: &str, name: String) -> Result<ProviderStoredAccount> {
    let raw = fs::read_to_string(path).with_context(|| format!("Failed to read {path}"))?;
    let payload: Value =
        serde_json::from_str(raw.trim()).with_context(|| format!("Invalid JSON in {path}"))?;
    if extract_access_token(&payload).is_none() && extract_refresh_token(&payload).is_none() {
        anyhow::bail!("JSON file does not contain a valid Antigravity OAuth token");
    }
    let email = extract_email(&payload);

    Ok(ProviderStoredAccount::new(
        ProviderKind::Antigravity,
        name,
        email,
        None,
        ProviderCredentials::Antigravity { payload },
    ))
}

/// Reconcile `active_account_id` in `antigravity_accounts.json` against the actual live
/// Antigravity credentials on disk using a SHA-256 token checksum (with email fallback).
///
/// - If no live Antigravity token is present (signed out), clears `active_account_id` to `None`.
/// - If the live token matches a stored account, sets `active_account_id` to that account.
/// - If the live token belongs to an unsaved account, clears `active_account_id` to `None`
///   so the previously active account is never falsely reported as active.
pub fn reconcile_active_account() {
    let Ok(mut store) = load_provider_accounts(ProviderKind::Antigravity) else {
        return;
    };
    if store.accounts.is_empty() {
        return;
    }

    let live_payload = match read_live_payload() {
        Ok(v) => v,
        Err(_) => return,
    };

    let matched_id = live_payload.as_ref().and_then(|live| {
        // 1. Strict SHA-256 token checksum match (refresh_token or access_token).
        if let Some(acc) = store.accounts.iter().find(|a| {
            let ProviderCredentials::Antigravity { ref payload } = a.credentials else {
                return false;
            };
            payloads_match_token(payload, live)
        }) {
            return Some(acc.id.clone());
        }

        // 2. Fallback: exact email match (handles live token re-login for an existing account).
        let live_email = extract_email(live)
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())?;
        store
            .accounts
            .iter()
            .find(|a| {
                a.email
                    .as_deref()
                    .map(|s| s.trim().to_ascii_lowercase())
                    .as_deref()
                    == Some(live_email.as_str())
            })
            .map(|a| a.id.clone())
    });

    if store.active_account_id != matched_id {
        ag_debug(format!(
            "reconcile_active_account: {:?} -> {:?}",
            store.active_account_id, matched_id
        ));
        store.active_account_id = matched_id;
        let _ = save_provider_accounts(ProviderKind::Antigravity, &store);
    }
}

/// Sync any live refreshed tokens back to the currently active stored account before switching away.
pub fn sync_active_account_from_live() {
    let Ok(mut store) = load_provider_accounts(ProviderKind::Antigravity) else {
        return;
    };
    let Some(active_id) = store.active_account_id.clone() else {
        return;
    };
    let Ok(Some(live_payload)) = read_live_payload() else {
        return;
    };
    let live_email = extract_email(&live_payload)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());

    if let Some(account) = store.accounts.iter_mut().find(|a| a.id == active_id) {
        let ProviderCredentials::Antigravity {
            payload: ref stored_payload,
        } = account.credentials
        else {
            return;
        };
        let stored_email = account
            .email
            .as_deref()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());

        let token_matches = payloads_match_token(stored_payload, &live_payload);
        let email_matches = matches!(
            (stored_email.as_deref(), live_email.as_deref()),
            (Some(s), Some(l)) if s == l
        );
        if token_matches || email_matches {
            if account.email.is_none() {
                account.email = extract_email(&live_payload);
            }
            account.credentials = ProviderCredentials::Antigravity {
                payload: live_payload,
            };
            let _ = save_provider_accounts(ProviderKind::Antigravity, &store);
        }
    }
}

/// If the live Antigravity session currently belongs to `account` (verified by SHA-256 token
/// checksum or matching non-empty email) and carries a fresher token, persist it to storage.
fn sync_account_with_live_if_matching(account: &ProviderStoredAccount) -> ProviderStoredAccount {
    let Ok(Some(live_payload)) = read_live_payload() else {
        return account.clone();
    };
    let ProviderCredentials::Antigravity {
        payload: ref stored_payload,
    } = account.credentials
    else {
        return account.clone();
    };

    let live_email = extract_email(&live_payload)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let stored_email = account
        .email
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());

    let token_matches = payloads_match_token(stored_payload, &live_payload);
    let email_matches = matches!(
        (stored_email.as_deref(), live_email.as_deref()),
        (Some(s), Some(l)) if s == l
    );
    if !token_matches && !email_matches {
        return account.clone();
    }

    let stored_effective = extract_unified_payload(stored_payload);
    let stored_source = stored_effective.as_ref().unwrap_or(stored_payload);
    let live_effective = extract_unified_payload(&live_payload);
    let live_source = live_effective.as_ref().unwrap_or(&live_payload);

    let upgrades_to_unified = stored_effective.is_none() && live_effective.is_some();
    let live_token = extract_access_token(live_source);
    let stored_token = extract_access_token(stored_source);
    let live_refresh = extract_refresh_token(live_source);
    let stored_refresh = extract_refresh_token(stored_source);

    if !upgrades_to_unified && live_token == stored_token && live_refresh == stored_refresh {
        return account.clone();
    }

    if !upgrades_to_unified {
        let live_exp = extract_token_expiry(live_source);
        let stored_exp = extract_token_expiry(stored_source);
        if let (Some(l), Some(s)) = (live_exp, stored_exp) {
            if l <= s {
                return account.clone();
            }
        }
    }

    if let Ok(mut store) = load_provider_accounts(ProviderKind::Antigravity) {
        if let Some(entry) = store.accounts.iter_mut().find(|a| a.id == account.id) {
            entry.credentials = ProviderCredentials::Antigravity {
                payload: live_payload.clone(),
            };
            let _ = save_provider_accounts(ProviderKind::Antigravity, &store);
        }
    }

    let mut updated = account.clone();
    updated.credentials = ProviderCredentials::Antigravity {
        payload: live_payload,
    };
    updated
}

// ============================================================================
// Client Secret Discovery & OAuth Refresh (`1071006060591-...`)
// ============================================================================

fn antigravity_binary_candidates() -> Vec<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        let home = dirs::home_dir().unwrap_or_default();
        let mut out = Vec::new();
        for root in [PathBuf::from("/Applications"), home.join("Applications")] {
            for app in ["Antigravity.app", "Antigravity IDE.app"] {
                let bin = root.join(app).join("Contents").join("Resources").join("bin");
                out.push(bin.join("language_server"));
                out.push(bin.join("language_server_macos_arm64"));
                out.push(bin.join("language_server_macos_x64"));
            }
        }
        out.push(home.join(".local").join("bin").join("agy"));
        out
    }

    #[cfg(target_os = "windows")]
    {
        let local = std::env::var("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|_| dirs::home_dir().unwrap_or_default().join("AppData").join("Local"));
        let program_files = std::env::var("ProgramFiles")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from(r"C:\Program Files"));
        vec![
            local.join("Programs").join("Antigravity").join("resources").join("bin").join("language_server.exe"),
            local.join("Programs").join("Antigravity IDE").join("resources").join("bin").join("language_server.exe"),
            program_files.join("Antigravity").join("resources").join("bin").join("language_server.exe"),
            local.join("agy").join("bin").join("agy.exe"),
        ]
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let home = dirs::home_dir().unwrap_or_default();
        vec![
            PathBuf::from("/snap/antigravity/current/opt/antigravity/resources/bin/language_server"),
            PathBuf::from("/usr/share/antigravity/resources/bin/language_server"),
            PathBuf::from("/usr/lib/antigravity/resources/bin/language_server"),
            PathBuf::from("/opt/antigravity/resources/bin/language_server"),
            PathBuf::from("/opt/Antigravity/resources/bin/language_server"),
            home.join(".local/share/antigravity/resources/bin/language_server"),
            home.join(".local/bin/agy"),
        ]
    }
}

fn extract_gocspx_secrets_from_bytes(buf: &[u8], out: &mut Vec<String>) {
    const PREFIX: &[u8] = b"GOCSPX-";
    const SUFFIX_LEN: usize = 28;
    let mut i = 0usize;
    while i + PREFIX.len() + SUFFIX_LEN <= buf.len() {
        if let Some(rel) = buf[i..].windows(PREFIX.len()).position(|w| w == PREFIX) {
            let start = i + rel;
            let end = start + PREFIX.len() + SUFFIX_LEN;
            if end <= buf.len() {
                let suffix = &buf[start + PREFIX.len()..end];
                if suffix
                    .iter()
                    .all(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-')
                {
                    if let Ok(s) = std::str::from_utf8(&buf[start..end]) {
                        if !out.iter().any(|existing| existing == s) {
                            out.push(s.to_string());
                        }
                    }
                }
            }
            i = start + PREFIX.len();
        } else {
            break;
        }
    }
}

fn scan_binary_for_client_secrets(path: &Path) -> Vec<String> {
    const CHUNK: usize = 8 * 1024 * 1024;
    const OVERLAP: usize = 64;
    let Ok(mut file) = File::open(path) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    let mut buf = vec![0u8; CHUNK + OVERLAP];
    let mut carry = 0usize;

    loop {
        let Ok(n) = file.read(&mut buf[carry..carry + CHUNK]) else {
            break;
        };
        if n == 0 {
            break;
        }
        let total = carry + n;
        extract_gocspx_secrets_from_bytes(&buf[..total], &mut found);
        if total > OVERLAP {
            buf.copy_within(total - OVERLAP..total, 0);
            carry = OVERLAP;
        } else {
            carry = total;
        }
    }
    found
}

fn client_secret_candidates() -> Vec<String> {
    if let Ok(guard) = CACHED_CLIENT_SECRETS.lock() {
        if let Some(ref cached) = *guard {
            if !cached.is_empty() {
                return cached.clone();
            }
        }
    }

    let mut found = Vec::new();
    for candidate in antigravity_binary_candidates() {
        if candidate.is_file() {
            let secrets = scan_binary_for_client_secrets(&candidate);
            if !secrets.is_empty() {
                found = secrets;
                break;
            }
        }
    }

    if !found.is_empty() {
        if let Ok(mut guard) = CACHED_CLIENT_SECRETS.lock() {
            *guard = Some(found.clone());
        }
    }
    found
}

fn is_token_expiring(payload: &Value) -> bool {
    let Some(exp) = extract_token_expiry(payload) else {
        return false;
    };
    Utc::now().timestamp() + 60 >= exp
}

async fn refresh_antigravity_tokens(
    client: &reqwest::Client,
    account: &ProviderStoredAccount,
) -> Result<ProviderStoredAccount> {
    let ProviderCredentials::Antigravity { ref payload } = account.credentials else {
        anyhow::bail!("Invalid credential type for Antigravity");
    };

    let unified = extract_unified_payload(payload);
    let is_unified = unified.is_some();
    let working_payload = unified.as_ref().unwrap_or(payload);

    if !is_unified && !is_ide_state_payload(payload) {
        anyhow::bail!(
            "Unsupported Antigravity token format. Sign in to this account in Antigravity and re-import (Current Session)."
        );
    }

    let client_id = if is_unified {
        ANTIGRAVITY_UNIFIED_CLIENT_ID
    } else {
        ANTIGRAVITY_IDE_CLIENT_ID
    };
    let secret_cache = if is_unified {
        &VERIFIED_UNIFIED_SECRET
    } else {
        &VERIFIED_IDE_SECRET
    };

    let refresh_token = extract_refresh_token(working_payload)
        .context("Missing Antigravity refresh_token — re-import Current Session from Antigravity")?
        .to_string();

    let mut candidates = Vec::new();
    if let Ok(guard) = secret_cache.lock() {
        if let Some(ref verified) = *guard {
            candidates.push(verified.clone());
        }
    }
    for s in client_secret_candidates() {
        if !candidates.contains(&s) {
            candidates.push(s);
        }
    }
    if candidates.is_empty() {
        anyhow::bail!(
            "Antigravity OAuth client metadata was not found in the installed Antigravity app. Open or update Antigravity, then refresh."
        );
    }

    let mut new_access: Option<String> = None;
    let mut new_expiry_unix: Option<i64> = None;
    let mut last_err = String::new();

    for secret in candidates {
        let resp = client
            .post(GOOGLE_OAUTH_TOKEN_URL)
            .form(&[
                ("client_id", client_id),
                ("client_secret", secret.as_str()),
                ("refresh_token", refresh_token.as_str()),
                ("grant_type", "refresh_token"),
            ])
            .send()
            .await
            .context("Failed to contact Google OAuth token endpoint")?;

        let status = resp.status();
        let body_text = resp.text().await.unwrap_or_default();
        if status.is_success() {
            let parsed: Value = serde_json::from_str(&body_text)
                .context("Invalid Google OAuth refresh response")?;
            let access = parsed
                .get("access_token")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .context("Google OAuth refresh response missing access_token")?
                .to_string();
            let expires_in = parsed
                .get("expires_in")
                .and_then(|v| v.as_i64())
                .unwrap_or(3600);
            new_access = Some(access);
            new_expiry_unix = Some(Utc::now().timestamp() + expires_in);
            if let Ok(mut guard) = secret_cache.lock() {
                *guard = Some(secret);
            }
            break;
        }

        ag_debug(format!(
            "token refresh for {} ({}) -> HTTP {} {}",
            account.name,
            if is_unified { "unified" } else { "ide" },
            status.as_u16(),
            truncate_for_log(&body_text, 180)
        ));
        last_err = format!("HTTP {} {}", status.as_u16(), truncate_for_log(&body_text, 140));
        if status != StatusCode::UNAUTHORIZED && status != StatusCode::BAD_REQUEST {
            break;
        }
    }

    let Some(access) = new_access else {
        anyhow::bail!("Antigravity token refresh failed ({last_err})");
    };

    let mut updated_payload = working_payload.clone();
    if let Some(obj) = updated_payload.as_object_mut() {
        let token_val = obj.entry("token").or_insert_with(|| json!({}));
        if let Some(tok_obj) = token_val.as_object_mut() {
            tok_obj.insert("access_token".to_string(), Value::String(access.clone()));
            tok_obj.insert("token_type".to_string(), Value::String("Bearer".to_string()));
            if let Some(exp_ts) = new_expiry_unix {
                if let Some(dt) = DateTime::from_timestamp(exp_ts, 0) {
                    tok_obj.insert("expiry".to_string(), Value::String(dt.to_rfc3339()));
                }
            }
        }
        if !is_unified {
            let existing_blob = obj
                .get("vscdb_oauth_blob")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            if let Ok(new_blob) = encode_vscdb_oauth_blob(
                existing_blob.as_deref(),
                &access,
                "Bearer",
                &refresh_token,
                new_expiry_unix,
            ) {
                obj.insert("vscdb_oauth_blob".to_string(), Value::String(new_blob));
            }
        }
    }

    // Persist refreshed access token in switcher storage only; never mutate live app auth during
    // quota refresh or warm-up (Google refresh tokens are reusable, so live auth stays untouched).
    let updated = update_provider_account_credentials(
        ProviderKind::Antigravity,
        &account.id,
        ProviderCredentials::Antigravity {
            payload: updated_payload,
        },
        None,
        None,
    )?;

    Ok(updated)
}

async fn ensure_fresh_access_token(
    client: &reqwest::Client,
    account: &ProviderStoredAccount,
) -> Result<(ProviderStoredAccount, String, bool)> {
    let account = sync_account_with_live_if_matching(account);
    let ProviderCredentials::Antigravity { ref payload } = account.credentials else {
        anyhow::bail!("Invalid credential type for Antigravity");
    };

    let unified = extract_unified_payload(payload);
    let is_unified = unified.is_some();
    if !is_unified && !is_ide_state_payload(payload) {
        anyhow::bail!(
            "Unsupported Antigravity token format. Sign in to this account in Antigravity and re-import (Current Session)."
        );
    }

    let source = unified.as_ref().unwrap_or(payload);
    let needs_refresh = extract_access_token(source).is_none() || is_token_expiring(source);
    let working = if needs_refresh {
        refresh_antigravity_tokens(client, &account).await?
    } else {
        account
    };

    let ProviderCredentials::Antigravity { ref payload } = working.credentials else {
        anyhow::bail!("Invalid credential type for Antigravity");
    };
    let final_unified = extract_unified_payload(payload);
    let final_is_unified = final_unified.is_some();
    let final_source = final_unified.as_ref().unwrap_or(payload);
    let token = extract_access_token(final_source)
        .context("Missing Antigravity access_token")?
        .to_string();
    Ok((working, token, final_is_unified))
}

async fn lookup_token_email(client: &reqwest::Client, access_token: &str) -> Option<String> {
    let resp = client
        .get(GOOGLE_TOKENINFO_URL)
        .query(&[("access_token", access_token)])
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body: Value = resp.json().await.ok()?;
    body.get("email")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

// ============================================================================
// Local Antigravity Language Server RPC (`~/.gemini/antigravity/daemon/hub_*.json`)
// ============================================================================

async fn read_live_rpc_quota(account_email: Option<&str>) -> Option<(Option<String>, Vec<UsageWindow>)> {
    let expected_email = account_email.map(|e| e.trim().to_ascii_lowercase())?;
    if expected_email.is_empty() {
        return None;
    }

    let hub_dir = dirs::home_dir()?
        .join(".gemini")
        .join("antigravity")
        .join("daemon");
    let entries = fs::read_dir(&hub_dir).ok()?;
    let mut hubs: Vec<(std::time::SystemTime, PathBuf)> = entries
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let name = e.file_name();
            let name_str = name.to_string_lossy();
            if !name_str.starts_with("hub_") || !name_str.ends_with(".json") {
                return None;
            }
            let mtime = e.metadata().and_then(|m| m.modified()).ok()?;
            Some((mtime, e.path()))
        })
        .collect();
    hubs.sort_by(|a, b| b.0.cmp(&a.0));
    hubs.truncate(5);

    let client = reqwest::Client::builder()
        .danger_accept_invalid_certs(true)
        .timeout(Duration::from_secs(2))
        .build()
        .ok()?;

    for (_, path) in hubs {
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(info) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let Some(csrf) = info.get("csrfToken").and_then(|v| v.as_str()) else {
            continue;
        };
        let mut base_urls = Vec::new();
        if let Some(p) = info.get("httpsPort").and_then(|v| v.as_u64()) {
            if (1..65536).contains(&p) {
                base_urls.push(format!("https://127.0.0.1:{p}"));
            }
        }
        if let Some(p) = info.get("httpPort").and_then(|v| v.as_u64()) {
            if (1..65536).contains(&p) {
                base_urls.push(format!("http://127.0.0.1:{p}"));
            }
        }

        for base in base_urls {
            let status_url = format!("{base}/exa.language_server_pb.LanguageServerService/GetUserStatus");
            let Ok(resp) = client
                .post(&status_url)
                .header("Content-Type", "application/json")
                .header("Connect-Protocol-Version", "1")
                .header("X-Codeium-Csrf-Token", csrf)
                .json(&json!({}))
                .send()
                .await
            else {
                continue;
            };
            if !resp.status().is_success() {
                continue;
            }
            let Ok(status_json) = resp.json::<Value>().await else {
                continue;
            };
            let Some(user) = status_json.get("userStatus") else {
                continue;
            };
            let live_email = user
                .get("email")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_ascii_lowercase())
                .unwrap_or_default();
            if live_email != expected_email {
                return None;
            }

            let plan = user
                .get("userTier")
                .and_then(|t| t.get("name"))
                .and_then(|v| v.as_str())
                .or_else(|| {
                    user.get("planStatus")
                        .and_then(|p| p.get("planInfo"))
                        .and_then(|i| i.get("planName"))
                        .and_then(|v| v.as_str())
                })
                .or_else(|| {
                    user.get("planStatus")
                        .and_then(|p| p.get("planInfo"))
                        .and_then(|i| i.get("teamsTier"))
                        .and_then(|v| v.as_str())
                })
                .map(normalize_antigravity_tier);

            let quota_url = format!(
                "{base}/exa.language_server_pb.LanguageServerService/RetrieveUserQuotaSummary"
            );
            let Ok(q_resp) = client
                .post(&quota_url)
                .header("Content-Type", "application/json")
                .header("Connect-Protocol-Version", "1")
                .header("X-Codeium-Csrf-Token", csrf)
                .json(&json!({"request": {}, "forceRefresh": true}))
                .send()
                .await
            else {
                return None;
            };
            if !q_resp.status().is_success() {
                return None;
            }
            let Ok(q_json) = q_resp.json::<Value>().await else {
                return None;
            };
            let summary_root = q_json.get("response").unwrap_or(&q_json);
            let windows = parse_summary_quota_windows(summary_root, plan.as_deref(), true);
            if !windows.is_empty() {
                ag_debug(format!(
                    "using {} live language_server window(s) for {}",
                    windows.len(),
                    expected_email
                ));
                return Some((plan, windows));
            }
            return None;
        }
    }

    None
}

// ============================================================================
// Cloud Code Assist API Client & Parsing
// ============================================================================

#[derive(Debug, Clone, Default)]
struct TierInfo {
    status: Option<u16>,
    plan: Option<String>,
    project: Option<String>,
    reason: Option<String>,
}

impl TierInfo {
    fn describe(&self) -> String {
        format!(
            "status={:?} plan={:?} project={:?} ineligible={:?}",
            self.status, self.plan, self.project, self.reason
        )
    }
}

struct CloudCodeResponse {
    host: &'static str,
    status: Option<u16>,
    body: String,
}

impl CloudCodeResponse {
    fn is_success(&self) -> bool {
        matches!(self.status, Some(code) if (200..300).contains(&code))
    }

    fn json(&self) -> Option<Value> {
        serde_json::from_str::<Value>(&self.body).ok()
    }

    fn reason(&self) -> Option<String> {
        let body = self.json()?;
        let error = body.get("error")?;
        if let Some(details) = error.get("details").and_then(|d| d.as_array()) {
            for detail in details {
                if let Some(reason) = detail.get("reason").and_then(|r| r.as_str()) {
                    return Some(reason.to_string());
                }
            }
        }
        error
            .get("status")
            .and_then(|s| s.as_str())
            .map(str::to_string)
    }

    fn message(&self) -> Option<String> {
        self.json()?
            .get("error")?
            .get("message")?
            .as_str()
            .map(str::to_string)
    }

    fn status_label(&self) -> String {
        match self.status {
            Some(code) => format!("HTTP {code} from {}", self.host),
            None => format!("request to {} failed", self.host),
        }
    }

    fn describe(&self) -> String {
        let mut out = self.status_label();
        if let Some(reason) = self.reason() {
            out.push(' ');
            out.push_str(&reason);
        }
        if let Some(message) = self.message() {
            out.push_str(" — ");
            out.push_str(&message);
        } else if self.reason().is_none() {
            out.push_str(" — ");
            out.push_str(&truncate_for_log(&self.body, 180));
        }
        out
    }
}

fn truncate_for_log(text: &str, max_chars: usize) -> String {
    let cleaned = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if cleaned.chars().count() <= max_chars {
        return cleaned;
    }
    let cut: String = cleaned.chars().take(max_chars).collect();
    format!("{cut}…")
}

async fn post_cloudcode_on_host(
    client: &reqwest::Client,
    host: &'static str,
    access_token: &str,
    method: &str,
    body: &Value,
    is_unified: bool,
) -> CloudCodeResponse {
    let url = format!("{host}/v1internal:{method}");
    let mut req = client
        .post(&url)
        .header("Authorization", format!("Bearer {access_token}"));
    if is_unified {
        req = req
            .header("User-Agent", antigravity_hub_user_agent())
            .header(AICODE_ACCOUNT_TRACK_HEADER, AICODE_ACCOUNT_TRACK_CONSUMER);
    } else {
        req = req
            .header("User-Agent", ANTIGRAVITY_USER_AGENT)
            .header("X-Goog-Api-Client", ANTIGRAVITY_API_CLIENT);
    }
    let response = req.json(body).send().await;

    match response {
        Ok(resp) => {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            let candidate = CloudCodeResponse {
                host,
                status: Some(status.as_u16()),
                body: text,
            };
            ag_debug(format!(
                "{method} -> {} {}",
                candidate.status_label(),
                truncate_for_log(&candidate.body, 220)
            ));
            candidate
        }
        Err(err) => {
            ag_debug(format!("{method} on {host} failed: {err}"));
            CloudCodeResponse {
                host,
                status: None,
                body: err.to_string(),
            }
        }
    }
}

async fn post_cloudcode(
    client: &reqwest::Client,
    access_token: &str,
    method: &str,
    body: &Value,
    retry_server_error: bool,
    is_unified: bool,
) -> CloudCodeResponse {
    let mut last = CloudCodeResponse {
        host: CLOUDCODE_HOSTS[0],
        status: None,
        body: "no attempt made".to_string(),
    };

    for &host in CLOUDCODE_HOSTS {
        let candidate =
            post_cloudcode_on_host(client, host, access_token, method, body, is_unified).await;
        if candidate.is_success() {
            return candidate;
        }
        let Some(code) = candidate.status else {
            last = candidate;
            continue;
        };
        let is_license_refusal =
            code == 403 && candidate.reason().as_deref() == Some("SUBSCRIPTION_REQUIRED");
        let should_fall_through = !is_license_refusal
            && (code == 404 || code == 403 || (retry_server_error && (500..600).contains(&code)));
        if should_fall_through {
            last = candidate;
            continue;
        }
        return candidate;
    }

    last
}

async fn fetch_tier_info(
    client: &reqwest::Client,
    access_token: &str,
    is_unified: bool,
) -> TierInfo {
    let response = post_cloudcode(
        client,
        access_token,
        "loadCodeAssist",
        &json!({
            "metadata": {
                "ideType": "ANTIGRAVITY",
                "platform": "PLATFORM_UNSPECIFIED",
                "pluginType": "GEMINI"
            }
        }),
        true,
        is_unified,
    )
    .await;

    let mut info = TierInfo {
        status: response.status,
        ..Default::default()
    };

    if !response.is_success() {
        info.reason = response.reason();
        ag_debug(format!("loadCodeAssist refused: {}", response.describe()));
        return info;
    }

    let Some(body) = response.json() else {
        info.status = None;
        return info;
    };

    let tier_name = body
        .get("paidTier")
        .and_then(|t| t.get("id").or_else(|| t.get("name")))
        .and_then(|v| v.as_str())
        .or_else(|| {
            body.get("planInfo")
                .and_then(|p| p.get("planType"))
                .and_then(|v| v.as_str())
        })
        .or_else(|| {
            body.get("currentTier")
                .and_then(|t| t.get("id").or_else(|| t.get("name")))
                .and_then(|v| v.as_str())
        });
    if let Some(name) = tier_name {
        info.plan = Some(normalize_antigravity_tier(name));
    }

    info.project = body
        .get("cloudaicompanionProject")
        .and_then(|v| {
            v.as_str()
                .map(str::to_string)
                .or_else(|| v.get("id").and_then(|id| id.as_str()).map(str::to_string))
        })
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    info.reason = body
        .get("ineligibleTiers")
        .and_then(|v| v.as_array())
        .and_then(|tiers| {
            tiers.iter().find_map(|tier| {
                tier.get("reasonCode")
                    .and_then(|r| r.as_str())
                    .map(str::to_string)
            })
        });

    ag_debug(format!("loadCodeAssist: {}", info.describe()));
    info
}

/// Proto3 JSON omits zero values: an exhausted bucket/model carries `resetTime`
/// without `remainingFraction`, meaning 0.0 remaining (100% used).
fn model_remaining(remaining_fraction: Option<f64>, reset_time: Option<&str>) -> Option<f64> {
    if let Some(rem) = remaining_fraction.filter(|v| v.is_finite()) {
        return Some(rem.clamp(0.0, 1.0));
    }
    reset_time
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|_| 0.0)
}

fn parse_summary_quota_windows(
    body: &Value,
    plan_type: Option<&str>,
    has_partner_models: bool,
) -> Vec<UsageWindow> {
    let Some(groups) = body.get("groups").and_then(|g| g.as_array()) else {
        return Vec::new();
    };
    let is_free = plan_type
        .map(|p| p.eq_ignore_ascii_case("free"))
        .unwrap_or(false);

    let mut ranked: Vec<(u8, UsageWindow)> = Vec::new();
    for group in groups {
        let display = group
            .get("displayName")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let is_partner =
            display.contains("claude") || display.contains("gpt") || display.contains("3p");
        if is_free && is_partner && !has_partner_models {
            continue;
        }
        let Some(buckets) = group.get("buckets").and_then(|b| b.as_array()) else {
            continue;
        };
        for bucket in buckets {
            let reset_str = bucket.get("resetTime").and_then(|v| v.as_str());
            let Some(rem_clamped) = model_remaining(
                bucket.get("remainingFraction").and_then(|v| v.as_f64()),
                reset_str,
            ) else {
                continue;
            };
            let used_percent = ((1.0 - rem_clamped) * 100.0).round();
            let bucket_id = bucket
                .get("bucketId")
                .and_then(|id| id.as_str())
                .unwrap_or("");
            let window_label = bucket
                .get("window")
                .and_then(|w| w.as_str())
                .or_else(|| bucket.get("refreshWindowLabel").and_then(|w| w.as_str()))
                .unwrap_or("");
            let is_weekly = window_label.eq_ignore_ascii_case("weekly")
                || bucket_id.to_ascii_lowercase().contains("weekly");
            if is_free && !is_weekly {
                continue;
            }
            let has_description = bucket
                .get("description")
                .and_then(|v| v.as_str())
                .map(|s| !s.trim().is_empty())
                .unwrap_or(false);
            let resets_at = if rem_clamped >= 1.0 - 1e-7 && !has_description {
                None
            } else {
                reset_str
                    .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                    .map(|dt| dt.timestamp())
            };
            let (rank, id, label, window_minutes) = match (is_partner, is_weekly) {
                (false, true) => (
                    0u8,
                    if bucket_id.is_empty() {
                        "gemini-weekly".to_string()
                    } else {
                        bucket_id.to_string()
                    },
                    "Gemini (Weekly)".to_string(),
                    Some(10080),
                ),
                (false, false) => (
                    1u8,
                    if bucket_id.is_empty() {
                        "gemini-5h".to_string()
                    } else {
                        bucket_id.to_string()
                    },
                    "Gemini (5h)".to_string(),
                    Some(300),
                ),
                (true, true) => (
                    2u8,
                    if bucket_id.is_empty() {
                        "3p-weekly".to_string()
                    } else {
                        bucket_id.to_string()
                    },
                    "Claude & GPT (Weekly)".to_string(),
                    Some(10080),
                ),
                (true, false) => (
                    3u8,
                    if bucket_id.is_empty() {
                        "3p-5h".to_string()
                    } else {
                        bucket_id.to_string()
                    },
                    "Claude & GPT (5h)".to_string(),
                    Some(300),
                ),
            };
            ranked.push((
                rank,
                UsageWindow {
                    id,
                    label,
                    used_percent,
                    window_minutes,
                    resets_at,
                },
            ));
        }
    }
    ranked.sort_by_key(|(rank, _)| *rank);
    ranked.into_iter().map(|(_, w)| w).collect()
}

fn gemini_windows_from_retrieve_quota(bodies: &[&Value], now_secs: i64) -> Vec<UsageWindow> {
    let mut host_summaries: Vec<(f64, i64)> = Vec::new();

    for body in bodies {
        let Some(buckets) = body.get("buckets").and_then(|b| b.as_array()) else {
            continue;
        };
        let mut all_gemini: Vec<(String, f64, i64)> = Vec::new();
        for b in buckets {
            let model_id = b.get("modelId").and_then(|v| v.as_str()).unwrap_or("");
            if !model_id.to_ascii_lowercase().contains("gemini") {
                continue;
            }
            let reset_str = b.get("resetTime").and_then(|v| v.as_str());
            let Some(reset_ts) = reset_str
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                .map(|dt| dt.timestamp())
            else {
                continue;
            };
            let Some(rem) = model_remaining(
                b.get("remainingFraction").and_then(|v| v.as_f64()),
                reset_str,
            ) else {
                continue;
            };
            all_gemini.push((model_id.to_ascii_lowercase(), rem, reset_ts));
        }
        if all_gemini.is_empty() {
            continue;
        }
        let grouped: Vec<_> = all_gemini
            .iter()
            .filter(|(m, _, _)| {
                m.contains("gemini-4-hydrogen")
                    || m.contains("gemini-3.8-flash")
                    || m.contains("gemini-3-flash")
                    || m.contains("gemini-2.5-flash")
            })
            .cloned()
            .collect();
        let list = if grouped.is_empty() {
            all_gemini
        } else {
            grouped
        };
        let min_rem = list
            .iter()
            .map(|(_, r, _)| *r)
            .fold(1.0f64, f64::min);
        let min_reset = list.iter().map(|(_, _, t)| *t).min().unwrap_or(now_secs);
        host_summaries.push((min_rem, min_reset));
    }

    if host_summaries.is_empty() {
        return Vec::new();
    }
    host_summaries.sort_by_key(|(_, reset)| *reset);

    // Distinct reset windows (> 30 min apart) mean one 5h and one weekly window.
    let first = host_summaries[0];
    let last = host_summaries[host_summaries.len() - 1];
    let mut windows = Vec::new();
    if (last.1 - first.1).abs() > 30 * 60 {
        windows.push(UsageWindow {
            id: "gemini-weekly".to_string(),
            label: "Gemini (Weekly)".to_string(),
            used_percent: ((1.0 - last.0) * 100.0).round(),
            window_minutes: Some(10080),
            resets_at: if last.0 >= 0.9999 { None } else { Some(last.1) },
        });
        windows.push(UsageWindow {
            id: "gemini-5h".to_string(),
            label: "Gemini (5h)".to_string(),
            used_percent: ((1.0 - first.0) * 100.0).round(),
            window_minutes: Some(300),
            resets_at: if first.0 >= 0.9999 { None } else { Some(first.1) },
        });
    } else {
        let is_5h = first.1 - now_secs <= 5 * 3600 + 30 * 60;
        windows.push(UsageWindow {
            id: if is_5h {
                "gemini-5h".to_string()
            } else {
                "gemini-weekly".to_string()
            },
            label: if is_5h {
                "Gemini (5h)".to_string()
            } else {
                "Gemini (Weekly)".to_string()
            },
            used_percent: ((1.0 - first.0) * 100.0).round(),
            window_minutes: Some(if is_5h { 300 } else { 10080 }),
            resets_at: if first.0 >= 0.9999 {
                None
            } else {
                Some(first.1)
            },
        });
    }
    windows
}

fn gemini_windows_from_models(body: &Value, now_secs: i64) -> Vec<UsageWindow> {
    let Some(models) = body.get("models").and_then(|m| m.as_object()) else {
        return Vec::new();
    };
    let mut min_rem = 1.0f64;
    let mut min_reset: Option<i64> = None;
    let mut saw_any = false;

    for (model_id, info) in models {
        if !model_id.to_ascii_lowercase().contains("gemini") {
            continue;
        }
        let Some(quota) = info.get("quotaInfo") else {
            continue;
        };
        let reset_str = quota.get("resetTime").and_then(|v| v.as_str());
        let Some(rem) = model_remaining(
            quota.get("remainingFraction").and_then(|v| v.as_f64()),
            reset_str,
        ) else {
            continue;
        };
        saw_any = true;
        if rem < min_rem {
            min_rem = rem;
        }
        if let Some(ts) = reset_str
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.timestamp())
        {
            if min_reset.is_none_or(|cur| ts < cur) {
                min_reset = Some(ts);
            }
        }
    }

    if !saw_any {
        return Vec::new();
    }
    let is_5h = min_reset.is_none_or(|ts| ts - now_secs <= 5 * 3600 + 30 * 60);
    vec![UsageWindow {
        id: if is_5h {
            "gemini-5h".to_string()
        } else {
            "gemini-weekly".to_string()
        },
        label: if is_5h {
            "Gemini (5h)".to_string()
        } else {
            "Gemini (Weekly)".to_string()
        },
        used_percent: ((1.0 - min_rem) * 100.0).round(),
        window_minutes: Some(if is_5h { 300 } else { 10080 }),
        resets_at: if min_rem >= 0.9999 { None } else { min_reset },
    }]
}

fn rank_for_window_id(id: &str) -> u8 {
    let lower = id.to_ascii_lowercase();
    if lower.starts_with("gemini") && lower.contains("weekly") {
        0
    } else if lower.starts_with("gemini") {
        1
    } else if lower.contains("weekly") {
        2
    } else {
        3
    }
}

fn normalize_antigravity_tier(raw: &str) -> String {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("ultra") {
        "ultra".to_string()
    } else if lower.contains("pro") {
        "pro".to_string()
    } else if lower.contains("enterprise") {
        "enterprise".to_string()
    } else if lower.contains("standard") || lower.contains("plus") {
        "standard".to_string()
    } else if lower.contains("free") || lower.contains("starter") {
        "free".to_string()
    } else {
        raw.to_string()
    }
}

fn parse_model_quotas(body: &Value) -> (Option<f64>, Option<i64>, Option<f64>, Option<i64>) {
    let Some(models) = body.get("models").and_then(|m| m.as_object()) else {
        return (None, None, None, None);
    };

    let mut gemini_min_remaining: Option<f64> = None;
    let mut gemini_reset: Option<i64> = None;
    let mut partner_min_remaining: Option<f64> = None;
    let mut partner_reset: Option<i64> = None;

    for (model_id, info) in models {
        let Some(quota) = info.get("quotaInfo") else {
            continue;
        };
        let reset_str = quota.get("resetTime").and_then(|v| v.as_str());
        let Some(remaining) = model_remaining(
            quota.get("remainingFraction").and_then(|v| v.as_f64()),
            reset_str,
        ) else {
            continue;
        };
        let reset_ts = reset_str
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.timestamp());

        let lower = model_id.to_ascii_lowercase();
        if lower.contains("disabled") {
            continue;
        }
        let is_partner = lower.contains("claude") || lower.contains("gpt") || lower.contains("oss");
        if is_partner {
            if partner_min_remaining.is_none_or(|cur| remaining < cur) {
                partner_min_remaining = Some(remaining);
                partner_reset = reset_ts;
            }
        } else if gemini_min_remaining.is_none_or(|cur| remaining < cur) {
            gemini_min_remaining = Some(remaining);
            gemini_reset = reset_ts;
        }
    }

    let to_used = |rem: Option<f64>| rem.map(|r| ((1.0 - r.clamp(0.0, 1.0)) * 100.0).round());
    (
        to_used(gemini_min_remaining),
        gemini_reset,
        to_used(partner_min_remaining),
        partner_reset,
    )
}

/// Select Cloud Code Assist warm-up models split by quota group:
/// - `gemini_models`: prefers real Gemini 4 low-cost models (`gemini-4-hydrogen-low`,
///   `gemini-4-hydrogen-sonar`) that actually lock the `Gemini Models` 5h & weekly pools
///   (including Free tier `Gemini (Weekly)`), with legacy flash models only as fallback.
/// - `partner_models`: prefers lowest-cost non-disabled 3P model (`claude-sonnet-5-5-low`)
///   so warm-up also starts the `Claude & GPT` 5h & weekly pools on Pro/Ultra accounts.
fn collect_cloudcode_warmup_models_by_group(
    body: &Value,
    is_free: bool,
) -> (Vec<String>, Vec<String>) {
    let mut gemini_ranked: Vec<(u8, String)> = Vec::new();
    let mut partner_ranked: Vec<(u8, String)> = Vec::new();
    let mut saw_disabled_partner = false;

    if let Some(models) = body.get("models").and_then(|m| m.as_object()) {
        for (model_id, info) in models {
            let lower = model_id.to_ascii_lowercase();
            let is_partner =
                lower.contains("claude") || lower.contains("gpt") || lower.contains("oss");
            let is_disabled = lower.contains("disabled")
                || (info.get("quotaInfo").is_none() && lower.ends_with("-disabled"));
            if is_disabled {
                if is_partner {
                    saw_disabled_partner = true;
                }
                continue;
            }
            if lower.contains("image")
                || lower.contains("nano")
                || lower.contains("tts")
                || lower.contains("audio")
                || lower.contains("embed")
                || lower.starts_with("tab_")
            {
                continue;
            }

            if lower.contains("gemini") {
                let prio = if lower == "gemini-4-hydrogen-low" {
                    0u8
                } else if lower == "gemini-4-hydrogen-sonar" {
                    1u8
                } else if lower.starts_with("gemini-4-hydrogen")
                    && !lower.contains("tiered")
                    && (lower.contains("low") || lower.contains("medium"))
                {
                    2u8
                } else if lower.starts_with("gemini-4-") && !lower.contains("tiered") {
                    3u8
                } else if lower.starts_with("gemini-4-") {
                    4u8
                } else if lower.contains("gemini-3.8-flash") || lower.contains("gemini-3-flash") {
                    5u8
                } else if lower.contains("flash-lite") || lower.contains("flash_lite") {
                    7u8
                } else {
                    6u8
                };
                gemini_ranked.push((prio, model_id.clone()));
            } else if is_partner && !is_free {
                let prio = if lower.contains("sonnet") && lower.contains("low") {
                    0u8
                } else if lower.contains("low") || lower.contains("mini") {
                    1u8
                } else if lower.contains("sonnet") {
                    2u8
                } else {
                    3u8
                };
                partner_ranked.push((prio, model_id.clone()));
            }
        }
    }

    gemini_ranked.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let mut gemini_out: Vec<String> = gemini_ranked.into_iter().map(|(_, m)| m).collect();
    for fallback in [
        "gemini-4-hydrogen-low",
        "gemini-4-hydrogen-sonar",
        "gemini-3.8-flash-tiered",
        "gemini-3-flash",
        "gemini-2.5-flash",
    ] {
        if !gemini_out.iter().any(|m| m == fallback) {
            gemini_out.push(fallback.to_string());
        }
    }

    partner_ranked.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let mut partner_out: Vec<String> = partner_ranked.into_iter().map(|(_, m)| m).collect();
    if partner_out.is_empty() && !is_free && !saw_disabled_partner {
        partner_out.push("claude-sonnet-5-5-low".to_string());
    }

    (gemini_out, partner_out)
}

async fn aicode_request(
    client: &reqwest::Client,
    method: reqwest::Method,
    path: &str,
    access_token: &str,
    body: Option<&Value>,
) -> CloudCodeResponse {
    let url = format!("{AICODE_HOST}{path}");
    let mut req = client
        .request(method, &url)
        .header("Authorization", format!("Bearer {access_token}"))
        .header("User-Agent", ANTIGRAVITY_USER_AGENT)
        .header("Accept", "application/json");
    if let Some(payload) = body {
        req = req
            .header("Content-Type", "application/json")
            .json(payload);
    }
    match req.send().await {
        Ok(resp) => {
            let status = resp.status().as_u16();
            let text = resp.text().await.unwrap_or_default();
            ag_debug(format!(
                "aicode {path} -> HTTP {status} {}",
                truncate_for_log(&text, 220)
            ));
            CloudCodeResponse {
                host: AICODE_HOST,
                status: Some(status),
                body: text,
            }
        }
        Err(err) => {
            ag_debug(format!("aicode {path} -> transport error: {err}"));
            CloudCodeResponse {
                host: AICODE_HOST,
                status: None,
                body: err.to_string(),
            }
        }
    }
}

fn parse_aicode_license_tier(body: &Value) -> (Option<String>, Option<String>) {
    let Some(first) = body
        .get("licenses")
        .and_then(|v| v.as_array())
        .and_then(|arr| arr.first())
    else {
        return (None, None);
    };
    let raw_tier = first
        .get("userTier")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let plan = raw_tier
        .as_deref()
        .or_else(|| first.get("tierDisplayName").and_then(|v| v.as_str()))
        .map(normalize_antigravity_tier);
    (raw_tier, plan)
}

fn aicode_buckets_have_partner_models(quota_body: &Value) -> bool {
    quota_body
        .get("buckets")
        .and_then(|v| v.as_array())
        .map(|buckets| {
            buckets.iter().any(|b| {
                let id = b
                    .get("model")
                    .and_then(|m| m.get("modelId"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                id.contains("claude") || id.contains("gpt") || id.contains("oss")
            })
        })
        .unwrap_or(false)
}

fn parse_aicode_bucket_fallback(
    quota_body: &Value,
    plan_type: Option<&str>,
    now_secs: i64,
) -> Vec<UsageWindow> {
    let Some(buckets) = quota_body.get("buckets").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    let is_free = plan_type
        .map(|p| p.eq_ignore_ascii_case("free"))
        .unwrap_or(false);

    let mut gemini_min: Option<(f64, Option<i64>)> = None;
    let mut partner_min: Option<(f64, Option<i64>)> = None;

    for b in buckets {
        let model_id = b
            .get("model")
            .and_then(|m| m.get("modelId"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let reset_str = b.get("resetTime").and_then(|v| v.as_str());
        let Some(rem) = model_remaining(
            b.get("remainingFraction").and_then(|v| v.as_f64()),
            reset_str,
        ) else {
            continue;
        };
        let reset_ts = if rem >= 0.9999 {
            None
        } else {
            reset_str
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                .map(|dt| dt.timestamp())
        };
        let is_partner =
            model_id.contains("claude") || model_id.contains("gpt") || model_id.contains("oss");
        let slot = if is_partner {
            &mut partner_min
        } else {
            &mut gemini_min
        };
        if slot.is_none_or(|(cur, _)| rem < cur) {
            *slot = Some((rem, reset_ts));
        }
    }

    let mut windows = Vec::new();
    if let Some((rem, reset_ts)) = gemini_min {
        let is_5h = !is_free && reset_ts.is_none_or(|ts| ts - now_secs <= 5 * 3600 + 30 * 60);
        windows.push(UsageWindow {
            id: if is_5h {
                "gemini-5h".to_string()
            } else {
                "gemini-weekly".to_string()
            },
            label: if is_5h {
                "Gemini (5h)".to_string()
            } else {
                "Gemini (Weekly)".to_string()
            },
            used_percent: ((1.0 - rem) * 100.0).round(),
            window_minutes: Some(if is_5h { 300 } else { 10080 }),
            resets_at: reset_ts,
        });
    }
    if let Some((rem, reset_ts)) = partner_min {
        let is_5h = !is_free && reset_ts.is_none_or(|ts| ts - now_secs <= 5 * 3600 + 30 * 60);
        windows.push(UsageWindow {
            id: if is_5h {
                "3p-5h".to_string()
            } else {
                "3p-weekly".to_string()
            },
            label: if is_5h {
                "Claude & GPT (5h)".to_string()
            } else {
                "Claude & GPT (Weekly)".to_string()
            },
            used_percent: ((1.0 - rem) * 100.0).round(),
            window_minutes: Some(if is_5h { 300 } else { 10080 }),
            resets_at: reset_ts,
        });
    }
    windows
}

/// Select Antigravity 2.0 warm-up experiences from `v1alpha:fetchConfig`:
/// - `gemini_candidates`: real Gemini agent/tiered models (e.g. `gemini-3.8-flash-tiered`)
///   that actually trigger the `Gemini Models` quota window (utility flash-lite models are last resort).
/// - `partner_candidates`: lowest-cost Claude/3P experience (e.g. `claude-sonnet-5-5-low`)
///   so warm-up also starts the `Claude and GPT models` quota window when available.
fn collect_aicode_warmup_experiences(cfg: &Value) -> (Vec<String>, Vec<String>) {
    let mut gemini = Vec::new();
    let mut partner = Vec::new();

    if let Some(surface) = cfg.get("agySurfaceConfig") {
        for key in ["tieredFlashExperiences", "tieredProExperiences"] {
            if let Some(names) = surface
                .get(key)
                .and_then(|v| v.get("experienceNames"))
                .and_then(|v| v.as_array())
            {
                for name in names.iter().filter_map(|v| v.as_str()) {
                    if !gemini.iter().any(|e| e == name) {
                        gemini.push(name.to_string());
                    }
                }
            }
        }
        if let Some(names) = surface
            .get("agentExperiences")
            .and_then(|v| v.get("experienceNames"))
            .and_then(|v| v.as_array())
        {
            let mut ranked_partner: Vec<(u8, String)> = Vec::new();
            for name in names.iter().filter_map(|v| v.as_str()) {
                let lower = name.to_ascii_lowercase();
                let prio = if lower.contains("sonnet") && lower.contains("low") {
                    0u8
                } else if lower.contains("low") {
                    1u8
                } else if lower.contains("sonnet") {
                    2u8
                } else {
                    3u8
                };
                ranked_partner.push((prio, name.to_string()));
            }
            ranked_partner.sort_by_key(|(p, _)| *p);
            for (_, name) in ranked_partner {
                if !partner.iter().any(|e| e == &name) {
                    partner.push(name);
                }
            }
        }
    }

    if let Some(exps) = cfg.get("availableExperiences").and_then(|v| v.as_array()) {
        for ex in exps {
            let Some(name) = ex.get("name").and_then(|v| v.as_str()) else {
                continue;
            };
            let lower = name.to_ascii_lowercase();
            let model_id = ex
                .get("model")
                .and_then(|m| m.get("modelId"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if lower.contains("image") || lower.contains("nano") || lower.contains("audio") {
                continue;
            }
            if lower.contains("gemini") {
                if !model_id.contains("flash-lite") && !gemini.iter().any(|e| e == name) {
                    gemini.push(name.to_string());
                }
            } else if (lower.contains("claude") || lower.contains("gpt"))
                && !partner.iter().any(|e| e == name)
            {
                partner.push(name.to_string());
            }
        }
    }

    for fallback in ["gemini-3.8-flash-tiered", "gemini-3-flash", "gemini-3.5-flash-lite"] {
        if !gemini.iter().any(|e| e == fallback) {
            gemini.push(fallback.to_string());
        }
    }
    if partner.is_empty() {
        partner.push("claude-sonnet-5-5-low".to_string());
    }

    (gemini, partner)
}

async fn get_usage_aicode(
    client: &reqwest::Client,
    mut working_account: ProviderStoredAccount,
    mut access_token: String,
) -> Result<UsageInfo> {
    let (mut lic_resp, mut quota_resp) = tokio::join!(
        aicode_request(
            client,
            reqwest::Method::GET,
            "/v1beta:fetchLicenses",
            &access_token,
            None,
        ),
        aicode_request(
            client,
            reqwest::Method::GET,
            "/v1alpha:fetchQuotaStatus",
            &access_token,
            None,
        ),
    );

    if lic_resp.status == Some(401) || quota_resp.status == Some(401) {
        match refresh_antigravity_tokens(client, &working_account).await {
            Ok(refreshed) => {
                working_account = refreshed;
                if let ProviderCredentials::Antigravity { ref payload } = working_account.credentials
                {
                    let unified = extract_unified_payload(payload);
                    let source = unified.as_ref().unwrap_or(payload);
                    if let Some(tok) = extract_access_token(source) {
                        access_token = tok.to_string();
                        let (l2, q2) = tokio::join!(
                            aicode_request(
                                client,
                                reqwest::Method::GET,
                                "/v1beta:fetchLicenses",
                                &access_token,
                                None,
                            ),
                            aicode_request(
                                client,
                                reqwest::Method::GET,
                                "/v1alpha:fetchQuotaStatus",
                                &access_token,
                                None,
                            ),
                        );
                        lic_resp = l2;
                        quota_resp = q2;
                    }
                }
            }
            Err(err) => {
                return Ok(UsageInfo::error(working_account.id.clone(), err.to_string()));
            }
        }
    }

    if lic_resp.status == Some(401) || quota_resp.status == Some(401) {
        return Ok(UsageInfo::error(
            working_account.id.clone(),
            "Access token expired (401). Sign in to this account in Antigravity and re-import.".to_string(),
        ));
    }

    let (_, license_plan) = lic_resp
        .json()
        .map(|v| parse_aicode_license_tier(&v))
        .unwrap_or((None, None));
    let detected_plan = license_plan.clone().or_else(|| {
        working_account
            .plan_type
            .clone()
            .filter(|p| !p.is_empty() && !p.eq_ignore_ascii_case("consumer"))
    });
    if let Some(ref plan) = license_plan {
        let _ = update_provider_account_plan(
            ProviderKind::Antigravity,
            &working_account.id,
            plan.clone(),
        );
    }

    if quota_resp.is_success() {
        if let Some(quota_body) = quota_resp.json() {
            let has_partner = aicode_buckets_have_partner_models(&quota_body);
            let mut windows = quota_body
                .get("quotaSummary")
                .map(|summary| {
                    parse_summary_quota_windows(summary, detected_plan.as_deref(), has_partner)
                })
                .unwrap_or_default();
            if windows.is_empty() {
                windows = parse_aicode_bucket_fallback(
                    &quota_body,
                    detected_plan.as_deref(),
                    Utc::now().timestamp(),
                );
            }
            if !windows.is_empty() {
                return Ok(build_usage_info(
                    &working_account.id,
                    detected_plan,
                    windows,
                    None,
                    None,
                    None,
                    None,
                ));
            }
        }
    }

    // Fallback to live local language_server RPC only if the cloud endpoint failed for the active account.
    if let Some((rpc_plan, rpc_windows)) = read_live_rpc_quota(working_account.email.as_deref()).await
    {
        if let Some(ref plan) = rpc_plan {
            let _ = update_provider_account_plan(
                ProviderKind::Antigravity,
                &working_account.id,
                plan.clone(),
            );
        }
        return Ok(build_usage_info(
            &working_account.id,
            rpc_plan.or(detected_plan),
            rpc_windows,
            None,
            None,
            None,
            None,
        ));
    }

    Ok(UsageInfo::error(
        working_account.id.clone(),
        format!("Antigravity quota unavailable: {}", quota_resp.describe()),
    ))
}

/// Fetch Antigravity quota remaining directly for `account` via Cloud Code Assist
/// (`daily-cloudcode-pa.googleapis.com` with Antigravity 2.0 hub headers +
/// `X-Aicode-Account-Track: consumer` for unified tokens, or legacy headers for 1.x tokens).
/// Falls back to `aicode.googleapis.com` and live local `language_server` RPC if CCPA refuses.
pub async fn get_usage(account: &ProviderStoredAccount) -> Result<UsageInfo> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());

    let (mut working_account, mut access_token, is_unified) =
        match ensure_fresh_access_token(&client, account).await {
            Ok(triple) => triple,
            Err(err) => {
                return Ok(UsageInfo::error(account.id.clone(), err.to_string()));
            }
        };

    // Backfill email if missing on the stored account.
    if working_account.email.is_none() {
        if let Some(email) = lookup_token_email(&client, &access_token).await {
            if let Ok(updated) = update_provider_account_credentials(
                ProviderKind::Antigravity,
                &working_account.id,
                working_account.credentials.clone(),
                Some(email),
                None,
            ) {
                working_account = updated;
            }
        }
    }

    // Legacy 1.x accounts may still benefit from live local language_server RPC first.
    if !is_unified {
        if let Some((rpc_plan, rpc_windows)) =
            read_live_rpc_quota(working_account.email.as_deref()).await
        {
            if let Some(ref plan) = rpc_plan {
                let _ = update_provider_account_plan(
                    ProviderKind::Antigravity,
                    &working_account.id,
                    plan.clone(),
                );
            }
            return Ok(build_usage_info(
                &working_account.id,
                rpc_plan,
                rpc_windows,
                None,
                None,
                None,
                None,
            ));
        }
    }

    let mut tier = fetch_tier_info(&client, &access_token, is_unified).await;
    if tier.status == Some(401) {
        match refresh_antigravity_tokens(&client, &working_account).await {
            Ok(refreshed) => {
                working_account = refreshed;
                if let ProviderCredentials::Antigravity { ref payload } = working_account.credentials
                {
                    let unified = extract_unified_payload(payload);
                    let source = unified.as_ref().unwrap_or(payload);
                    if let Some(tok) = extract_access_token(source) {
                        access_token = tok.to_string();
                        tier = fetch_tier_info(&client, &access_token, is_unified).await;
                    }
                }
            }
            Err(err) => {
                return Ok(UsageInfo::error(account.id.clone(), err.to_string()));
            }
        }
    }

    if tier.status == Some(401) {
        return Ok(UsageInfo::error(
            account.id.clone(),
            "Access token expired (401). Open Antigravity and re-import this account.".to_string(),
        ));
    }

    // If CCPA rejected a unified account (e.g. business/enterprise license), fall back to aicode.googleapis.com.
    if is_unified && tier.status.is_some_and(|code| !(200..300).contains(&code)) {
        return get_usage_aicode(&client, working_account, access_token).await;
    }

    let detected_plan = tier.plan.clone().or_else(|| {
        working_account
            .plan_type
            .clone()
            .filter(|p| !p.is_empty() && !p.eq_ignore_ascii_case("consumer"))
    });
    if let Some(ref plan) = tier.plan {
        let _ = update_provider_account_plan(
            ProviderKind::Antigravity,
            &working_account.id,
            plan.clone(),
        );
    }

    let req_body = match tier.project {
        Some(ref proj) => json!({ "project": proj }),
        None if is_unified => json!({ "project": "aicode-consumers" }),
        None => json!({}),
    };

    let (summary_resp, daily_quota_resp, prod_quota_resp, models_resp) = tokio::join!(
        post_cloudcode(
            &client,
            &access_token,
            "retrieveUserQuotaSummary",
            &req_body,
            true,
            is_unified,
        ),
        post_cloudcode_on_host(
            &client,
            CLOUDCODE_HOSTS[0],
            &access_token,
            "retrieveUserQuota",
            &req_body,
            is_unified,
        ),
        post_cloudcode_on_host(
            &client,
            CLOUDCODE_HOSTS[1],
            &access_token,
            "retrieveUserQuota",
            &req_body,
            is_unified,
        ),
        post_cloudcode(
            &client,
            &access_token,
            "fetchAvailableModels",
            &req_body,
            true,
            is_unified,
        ),
    );

    let models_body = models_resp.json().unwrap_or_else(|| json!({}));
    let (gemini_used, gemini_reset, partner_used, partner_reset) = parse_model_quotas(&models_body);
    let has_partner_models = partner_used.is_some();

    let mut windows: Vec<UsageWindow> = match summary_resp.json() {
        Some(summary_body) if summary_resp.is_success() => {
            parse_summary_quota_windows(&summary_body, detected_plan.as_deref(), has_partner_models)
        }
        _ => Vec::new(),
    };

    let now_secs = Utc::now().timestamp();
    let has_gemini = windows
        .iter()
        .any(|w| w.id.to_ascii_lowercase().starts_with("gemini"));

    if !has_gemini {
        let mut quota_bodies: Vec<Value> = Vec::new();
        if daily_quota_resp.is_success() {
            if let Some(v) = daily_quota_resp.json() {
                quota_bodies.push(v);
            }
        }
        if prod_quota_resp.is_success() {
            if let Some(v) = prod_quota_resp.json() {
                quota_bodies.push(v);
            }
        }
        let refs: Vec<&Value> = quota_bodies.iter().collect();
        let mut gemini_wins = gemini_windows_from_retrieve_quota(&refs, now_secs);
        if gemini_wins.is_empty() && models_resp.is_success() {
            gemini_wins = gemini_windows_from_models(&models_body, now_secs);
        }
        windows.extend(gemini_wins);
        windows.sort_by_key(|w| rank_for_window_id(&w.id));
    }

    if windows.is_empty() {
        if is_unified {
            return get_usage_aicode(&client, working_account, access_token).await;
        }
        let detail = if !models_resp.is_success() {
            models_resp.describe()
        } else if !summary_resp.is_success() {
            summary_resp.describe()
        } else {
            format!("no quota windows returned ({})", tier.describe())
        };
        return Ok(UsageInfo::error(
            account.id.clone(),
            format!("Antigravity quota unavailable: {detail}"),
        ));
    }

    Ok(build_usage_info(
        &account.id,
        detected_plan,
        windows,
        gemini_used,
        gemini_reset,
        partner_used,
        partner_reset,
    ))
}

fn build_usage_info(
    account_id: &str,
    plan_type: Option<String>,
    windows: Vec<UsageWindow>,
    gemini_used: Option<f64>,
    gemini_reset: Option<i64>,
    partner_used: Option<f64>,
    partner_reset: Option<i64>,
) -> UsageInfo {
    let secondary = windows
        .iter()
        .find(|w| w.id.starts_with("3p") || w.id.starts_with("partner"));
    let primary = windows
        .iter()
        .find(|w| w.id.starts_with("gemini"))
        .or_else(|| if secondary.is_none() { windows.first() } else { None });

    let final_primary_used = primary.map(|w| w.used_percent).or(gemini_used);
    let final_primary_window = primary.and_then(|w| w.window_minutes);
    let final_primary_reset = match primary {
        Some(window) => window.resets_at,
        None => gemini_reset,
    };

    let is_free = plan_type
        .as_deref()
        .map(|p| p.eq_ignore_ascii_case("free"))
        .unwrap_or(false);
    let final_secondary_used = if is_free && secondary.is_none() {
        None
    } else {
        secondary.map(|w| w.used_percent).or(partner_used)
    };
    let final_secondary_window = if final_secondary_used.is_some() {
        secondary.and_then(|w| w.window_minutes)
    } else {
        None
    };
    let final_secondary_reset = if final_secondary_used.is_some() {
        match secondary {
            Some(window) => window.resets_at,
            None => partner_reset,
        }
    } else {
        None
    };

    UsageInfo {
        account_id: account_id.to_string(),
        plan_type,
        primary_used_percent: final_primary_used,
        primary_window_minutes: final_primary_window,
        primary_resets_at: final_primary_reset,
        secondary_used_percent: final_secondary_used,
        secondary_window_minutes: final_secondary_window,
        secondary_resets_at: final_secondary_reset,
        windows: if windows.is_empty() {
            None
        } else {
            Some(windows)
        },
        has_credits: None,
        unlimited_credits: None,
        credits_balance: None,
        error: None,
    }
}

async fn send_aicode_warmup_group(
    client: &reqwest::Client,
    access_token: &str,
    user_tier: &str,
    account_name: &str,
    candidates: &[String],
) -> Result<String, (bool, String)> {
    let mut last_error = "no candidate experience accepted the request".to_string();
    let mut quota_exhausted = false;

    for exp in candidates {
        let body = json!({
            "aicode": { "experience": exp },
            "entitlement": { "userTier": user_tier },
            "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }],
            "generationConfig": { "maxOutputTokens": 1 }
        });
        let resp = aicode_request(
            client,
            reqwest::Method::POST,
            "/v1alpha:generateContent",
            access_token,
            Some(&body),
        )
        .await;

        if resp.is_success() && resp.json().is_some_and(|v| v.get("error").is_none()) {
            ag_debug(format!("warmup {account_name} succeeded with aicode experience {exp}"));
            return Ok(exp.clone());
        }

        ag_debug(format!(
            "warmup {account_name}: aicode {exp} -> {}",
            resp.describe()
        ));
        match resp.status {
            Some(401) => {
                return Err((
                    false,
                    "Access token expired (401). Re-import this account from Antigravity."
                        .to_string(),
                ));
            }
            Some(403) => {
                return Err((
                    false,
                    format!(
                        "Antigravity refused warm-up for \"{account_name}\": {}",
                        resp.describe()
                    ),
                ));
            }
            Some(429) => {
                quota_exhausted = true;
                last_error = format!("{exp}: quota exhausted (429)");
            }
            _ => {
                last_error = format!("{exp}: {}", resp.describe());
            }
        }
    }

    Err((quota_exhausted, last_error))
}

async fn warmup_aicode(
    client: &reqwest::Client,
    mut working_account: ProviderStoredAccount,
    mut access_token: String,
) -> Result<()> {
    let (mut lic_resp, mut cfg_resp, mut quota_resp) = tokio::join!(
        aicode_request(
            client,
            reqwest::Method::GET,
            "/v1beta:fetchLicenses",
            &access_token,
            None,
        ),
        aicode_request(
            client,
            reqwest::Method::GET,
            "/v1alpha:fetchConfig",
            &access_token,
            None,
        ),
        aicode_request(
            client,
            reqwest::Method::GET,
            "/v1alpha:fetchQuotaStatus",
            &access_token,
            None,
        ),
    );

    if lic_resp.status == Some(401) || cfg_resp.status == Some(401) {
        working_account = refresh_antigravity_tokens(client, &working_account).await?;
        if let ProviderCredentials::Antigravity { ref payload } = working_account.credentials {
            let unified = extract_unified_payload(payload);
            let source = unified.as_ref().unwrap_or(payload);
            if let Some(tok) = extract_access_token(source) {
                access_token = tok.to_string();
                let (l2, c2, q2) = tokio::join!(
                    aicode_request(
                        client,
                        reqwest::Method::GET,
                        "/v1beta:fetchLicenses",
                        &access_token,
                        None,
                    ),
                    aicode_request(
                        client,
                        reqwest::Method::GET,
                        "/v1alpha:fetchConfig",
                        &access_token,
                        None,
                    ),
                    aicode_request(
                        client,
                        reqwest::Method::GET,
                        "/v1alpha:fetchQuotaStatus",
                        &access_token,
                        None,
                    ),
                );
                lic_resp = l2;
                cfg_resp = c2;
                quota_resp = q2;
            }
        }
    }

    if lic_resp.status == Some(401) {
        anyhow::bail!("Access token expired (401). Sign in to this account in Antigravity and re-import.");
    }

    let (raw_tier, license_plan) = lic_resp
        .json()
        .map(|v| parse_aicode_license_tier(&v))
        .unwrap_or((None, None));
    if let Some(ref plan) = license_plan {
        let _ = update_provider_account_plan(
            ProviderKind::Antigravity,
            &working_account.id,
            plan.clone(),
        );
    }
    let user_tier = raw_tier.unwrap_or_else(|| "free-tier".to_string());

    let cfg_body = cfg_resp.json().unwrap_or_else(|| json!({}));
    let (gemini_candidates, partner_candidates) = collect_aicode_warmup_experiences(&cfg_body);
    let has_partner = quota_resp
        .json()
        .map(|q| aicode_buckets_have_partner_models(&q))
        .unwrap_or(!user_tier.eq_ignore_ascii_case("free-tier"));

    let gemini_res = send_aicode_warmup_group(
        client,
        &access_token,
        &user_tier,
        &working_account.name,
        &gemini_candidates,
    )
    .await;

    // Best-effort warm the Claude/GPT 3P quota window too when the account has 3P models.
    let partner_res = if has_partner {
        Some(
            send_aicode_warmup_group(
                client,
                &access_token,
                &user_tier,
                &working_account.name,
                &partner_candidates,
            )
            .await,
        )
    } else {
        None
    };

    if gemini_res.is_ok() || partner_res.as_ref().is_some_and(Result::is_ok) {
        return Ok(());
    }

    let (exhausted, detail) = match gemini_res {
        Err(e) => e,
        Ok(_) => unreachable!(),
    };
    if exhausted {
        anyhow::bail!("Antigravity quota exhausted (429) on candidate models — wait for reset.");
    }
    anyhow::bail!("Antigravity warm-up did not complete — {detail}")
}

async fn send_cloudcode_warmup_group(
    client: &reqwest::Client,
    access_token: &str,
    project: &str,
    account_name: &str,
    group_label: &str,
    candidates: &[String],
    is_unified: bool,
) -> Result<String, (bool, String)> {
    let mut last_error = format!("no {group_label} candidate model accepted the request");
    let mut quota_exhausted = false;

    for model_id in candidates {
        let response = post_cloudcode(
            client,
            access_token,
            "generateContent",
            &json!({
                "model": model_id,
                "project": project,
                "request": {
                    "contents": [{"role": "user", "parts": [{"text": "hi"}]}],
                    "generationConfig": {"maxOutputTokens": 1}
                }
            }),
            false,
            is_unified,
        )
        .await;

        if response.is_success() {
            if response.json().is_some_and(|v| v.get("error").is_none()) {
                ag_debug(format!(
                    "warmup {account_name} ({group_label}) succeeded with {model_id}"
                ));
                return Ok(model_id.clone());
            }
            last_error = format!("{model_id}: 2xx response without a generation payload");
            continue;
        }

        let reason = response.reason().unwrap_or_default();
        ag_debug(format!(
            "warmup {account_name} ({group_label}): {model_id} -> {}",
            response.describe()
        ));

        match (response.status, reason.as_str()) {
            (Some(401), _) => {
                return Err((
                    false,
                    "Access token expired (401). Re-import this account from Antigravity."
                        .to_string(),
                ));
            }
            (Some(403), _) => {
                return Err((
                    false,
                    format!(
                        "Antigravity refused warm-up for \"{account_name}\": {}",
                        response.describe()
                    ),
                ));
            }
            (Some(429), _) => {
                quota_exhausted = true;
                last_error = format!("{model_id}: quota exhausted (429) for this model");
            }
            _ => {
                last_error = format!("{model_id}: {}", response.describe());
            }
        }
    }

    Err((quota_exhausted, last_error))
}

/// Send minimal 1-token warm-up requests for an Antigravity account.
/// Uses the account's own stored token directly and never mutates live Antigravity auth.
/// Warms both the real Gemini 4 pool (`gemini-4-hydrogen-low`) and the 3P Claude/GPT pool
/// (`claude-sonnet-5-5-low`) when available for the account's tier.
pub async fn warmup(account: &ProviderStoredAccount) -> Result<()> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());

    let (mut working_account, mut access_token, is_unified) =
        ensure_fresh_access_token(&client, account).await?;

    let mut tier = fetch_tier_info(&client, &access_token, is_unified).await;
    if tier.status == Some(401) {
        working_account = refresh_antigravity_tokens(&client, &working_account).await?;
        if let ProviderCredentials::Antigravity { ref payload } = working_account.credentials {
            let unified = extract_unified_payload(payload);
            let source = unified.as_ref().unwrap_or(payload);
            if let Some(tok) = extract_access_token(source) {
                access_token = tok.to_string();
                tier = fetch_tier_info(&client, &access_token, is_unified).await;
            }
        }
    }

    if tier.status == Some(401) {
        anyhow::bail!("Access token expired (401). Open Antigravity and re-import this account.");
    }

    if is_unified && tier.status.is_some_and(|code| !(200..300).contains(&code)) {
        return warmup_aicode(&client, working_account, access_token).await;
    }

    if let Some(ref plan) = tier.plan {
        let _ = update_provider_account_plan(
            ProviderKind::Antigravity,
            &working_account.id,
            plan.clone(),
        );
    }

    let project = match tier.project.clone() {
        Some(proj) => proj,
        None if is_unified => "aicode-consumers".to_string(),
        None => {
            anyhow::bail!(
                "Antigravity warm-up unavailable for \"{}\": no Code Assist project returned ({}).",
                working_account.name,
                tier.describe()
            );
        }
    };

    let is_free = tier
        .plan
        .as_deref()
        .or(working_account.plan_type.as_deref())
        .map(|p| p.eq_ignore_ascii_case("free"))
        .unwrap_or(false);

    let models_response = post_cloudcode(
        &client,
        &access_token,
        "fetchAvailableModels",
        &json!({ "project": project }),
        true,
        is_unified,
    )
    .await;
    let models_body = models_response.json().unwrap_or_else(|| json!({}));
    let (gemini_candidates, partner_candidates) =
        collect_cloudcode_warmup_models_by_group(&models_body, is_free);

    let gemini_res = send_cloudcode_warmup_group(
        &client,
        &access_token,
        &project,
        &working_account.name,
        "gemini",
        &gemini_candidates,
        is_unified,
    )
    .await;

    let partner_res = if !partner_candidates.is_empty() {
        Some(
            send_cloudcode_warmup_group(
                &client,
                &access_token,
                &project,
                &working_account.name,
                "3p",
                &partner_candidates,
                is_unified,
            )
            .await,
        )
    } else {
        None
    };

    if gemini_res.is_ok() || partner_res.as_ref().is_some_and(Result::is_ok) {
        return Ok(());
    }

    if is_unified {
        if let Ok(()) = warmup_aicode(&client, working_account, access_token).await {
            return Ok(());
        }
    }

    let (quota_exhausted, last_error) = match gemini_res {
        Err(e) => e,
        Ok(_) => unreachable!(),
    };
    if quota_exhausted {
        anyhow::bail!("Antigravity quota exhausted (429) on candidate models — wait for reset.");
    }

    anyhow::bail!("Antigravity warm-up did not complete — {last_error}")
}

// ============================================================================
// Process detection, close, and reopen
// ============================================================================

pub fn check_processes() -> Result<ProviderProcessInfo> {
    let (pids, background_count) = find_antigravity_processes()?;
    let count = pids.len();
    Ok(ProviderProcessInfo {
        count,
        background_count,
        can_switch: count == 0,
        pids,
    })
}

pub fn ensure_not_running() -> Result<(), String> {
    let (pids, _) = find_antigravity_processes().map_err(|e| e.to_string())?;
    if pids.is_empty() {
        return Ok(());
    }
    Err(format!(
        "Cannot switch accounts while {} Antigravity process{} running",
        pids.len(),
        if pids.len() == 1 { " is" } else { "es are" }
    ))
}

fn find_antigravity_processes() -> Result<(Vec<u32>, usize)> {
    #[cfg(unix)]
    {
        let output = Command::new("ps")
            .args(["-axo", "pid=,command="])
            .output()
            .context("Failed to inspect processes")?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        let mut pids = Vec::new();
        let mut bg = 0usize;
        let my_pid = std::process::id();

        for line in stdout.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let mut parts = trimmed.splitn(2, char::is_whitespace);
            let Some(pid_str) = parts.next() else { continue };
            let Some(cmd) = parts.next().map(str::trim) else { continue };
            let Ok(pid) = pid_str.parse::<u32>() else { continue };
            if pid == my_pid {
                continue;
            }
            if cmd.to_ascii_lowercase().contains("codex-switcher") {
                continue;
            }

            if cmd.contains("/Antigravity.app/Contents/MacOS/Antigravity")
                && !cmd.contains("--type=")
            {
                pids.push(pid);
            } else if cmd.contains("/Antigravity.app/Contents/Resources/bin/language_server") {
                bg += 1;
            }
        }
        pids.sort_unstable();
        pids.dedup();
        Ok((pids, bg))
    }

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;

        let output = Command::new("tasklist")
            .args(["/FO", "CSV", "/NH"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .context("Failed to inspect Windows processes")?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        let mut pids = Vec::new();
        let my_pid = std::process::id();

        for line in stdout.lines() {
            let cols: Vec<&str> = line.split("\",\"").collect();
            if cols.len() < 2 {
                continue;
            }
            let image = cols[0].trim_matches('"').to_ascii_lowercase();
            let pid_str = cols[1].trim_matches('"');
            let Ok(pid) = pid_str.parse::<u32>() else {
                continue;
            };
            if pid == my_pid {
                continue;
            }
            if image == "antigravity.exe" {
                pids.push(pid);
            }
        }
        pids.sort_unstable();
        pids.dedup();
        Ok((pids, 0))
    }

    #[cfg(all(not(unix), not(target_os = "windows")))]
    {
        Ok((Vec::new(), 0))
    }
}

pub fn kill_processes(force_close: bool) -> Result<KillProviderProcessesResult> {
    let (pids, _) = find_antigravity_processes()?;
    let targeted_count = pids.len();

    #[cfg(target_os = "macos")]
    {
        if !force_close && !pids.is_empty() {
            let _ = Command::new("/usr/bin/osascript")
                .args([
                    "-e",
                    r#"tell application id "com.google.antigravity" to quit"#,
                ])
                .status();
            wait_for_exit(&pids, Duration::from_secs(6));
        }

        let signal = if force_close { "-9" } else { "-TERM" };
        for &pid in &pids {
            if process_exists(pid) {
                let _ = Command::new("/bin/kill")
                    .args([signal, &pid.to_string()])
                    .status();
            }
        }
        wait_for_exit(&pids, Duration::from_secs(3));

        let killed_pids: Vec<u32> = pids
            .iter()
            .copied()
            .filter(|pid| !process_exists(*pid))
            .collect();
        let failed_pids: Vec<u32> = pids
            .iter()
            .copied()
            .filter(|pid| process_exists(*pid))
            .collect();

        Ok(KillProviderProcessesResult {
            targeted_count,
            killed_pids,
            failed_pids,
        })
    }

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        use std::time::Instant;
        const CREATE_NO_WINDOW: u32 = 0x08000000;

        for &pid in &pids {
            let pid_arg = pid.to_string();
            let mut args = vec!["/PID", pid_arg.as_str()];
            if force_close {
                args.insert(0, "/F");
                args.insert(1, "/T");
            }
            let _ = Command::new("taskkill")
                .args(&args)
                .creation_flags(CREATE_NO_WINDOW)
                .status();
        }
        // Also terminate Antigravity's language_server.exe daemon so it doesn't hold the previous account in memory.
        if let Ok(ls_procs) =
            crate::commands::windows_native::processes_named(&["language_server.exe"])
        {
            for p in ls_procs {
                if p.executable_path
                    .to_ascii_lowercase()
                    .contains("\\antigravity\\")
                {
                    let _ = Command::new("taskkill")
                        .args(["/F", "/PID", &p.process_id.to_string()])
                        .creation_flags(CREATE_NO_WINDOW)
                        .status();
                }
            }
        }
        let wait_limit = if force_close {
            Duration::from_secs(2)
        } else {
            Duration::from_secs(4)
        };
        let start = Instant::now();
        let mut remaining = find_antigravity_processes()
            .map(|(p, _)| p)
            .unwrap_or_default();
        while !remaining.is_empty() && start.elapsed() < wait_limit {
            std::thread::sleep(Duration::from_millis(150));
            remaining = find_antigravity_processes()
                .map(|(p, _)| p)
                .unwrap_or_default();
        }
        let killed_pids: Vec<u32> = pids
            .iter()
            .copied()
            .filter(|pid| !remaining.contains(pid))
            .collect();
        let failed_pids: Vec<u32> = pids
            .iter()
            .copied()
            .filter(|pid| remaining.contains(pid))
            .collect();

        Ok(KillProviderProcessesResult {
            targeted_count,
            killed_pids,
            failed_pids,
        })
    }

    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    {
        Ok(KillProviderProcessesResult {
            targeted_count,
            killed_pids: Vec::new(),
            failed_pids: pids,
        })
    }
}

pub fn open_app() -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        if Command::new("open")
            .args(["-b", "com.google.antigravity"])
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
        {
            return Ok(());
        }
        if Command::new("open")
            .args(["-a", "Antigravity"])
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
        {
            return Ok(());
        }
        anyhow::bail!("Antigravity app is not installed or could not be opened");
    }

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;

        let local_app = std::env::var("LOCALAPPDATA").unwrap_or_default();
        let candidates = [
            PathBuf::from(&local_app)
                .join("Programs")
                .join("Antigravity")
                .join("Antigravity.exe"),
            PathBuf::from(&local_app)
                .join("Antigravity")
                .join("Antigravity.exe"),
        ];
        for exe in candidates {
            if exe.exists() {
                Command::new(&exe)
                    .spawn()
                    .with_context(|| format!("Failed to launch {}", exe.display()))?;
                return Ok(());
            }
        }
        let status = Command::new("cmd")
            .args(["/C", "start", "", "Antigravity"])
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .context("Failed to launch Antigravity on Windows")?;
        if status.success() {
            return Ok(());
        }
        anyhow::bail!("Antigravity app is not installed or could not be opened");
    }

    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    {
        anyhow::bail!("Opening Antigravity is currently supported on macOS and Windows");
    }
}

#[cfg(unix)]
fn process_exists(pid: u32) -> bool {
    Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "pid="])
        .output()
        .map(|o| {
            o.status.success()
                && String::from_utf8_lossy(&o.stdout)
                    .split_whitespace()
                    .any(|v| v == pid.to_string())
        })
        .unwrap_or(false)
}

#[cfg(unix)]
fn wait_for_exit(pids: &[u32], timeout: Duration) {
    let start = Instant::now();
    while pids.iter().any(|&p| process_exists(p)) && start.elapsed() < timeout {
        std::thread::sleep(Duration::from_millis(120));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_vscdb_oauth_blob_and_preserves_other_entries() {
        let mut other_entry = Vec::new();
        write_pb_bytes(&mut other_entry, 1, b"authStateWithContextSentinelKey");
        write_pb_bytes(&mut other_entry, 2, b"placeholder");
        let mut initial_outer = Vec::new();
        write_pb_bytes(&mut initial_outer, 1, &other_entry);
        let base_b64 = base64::engine::general_purpose::STANDARD.encode(&initial_outer);

        let encoded = encode_vscdb_oauth_blob(
            Some(&base_b64),
            "ya29.test-access-token",
            "Bearer",
            "1//test-refresh-token",
            Some(1_800_000_000),
        )
        .unwrap();

        let decoded = decode_vscdb_oauth_blob(&encoded).unwrap();
        assert_eq!(decoded.access_token.as_deref(), Some("ya29.test-access-token"));
        assert_eq!(decoded.token_type.as_deref(), Some("Bearer"));
        assert_eq!(decoded.refresh_token.as_deref(), Some("1//test-refresh-token"));
        assert_eq!(decoded.expiry_unix, Some(1_800_000_000));

        // Update access token while preserving the other sentinel key and refresh token.
        let updated = encode_vscdb_oauth_blob(
            Some(&encoded),
            "ya29.refreshed-access",
            "Bearer",
            "1//test-refresh-token",
            Some(1_800_003_600),
        )
        .unwrap();
        let outer_fields = read_pb_fields(&decode_base64_padded(&updated).unwrap());
        assert_eq!(outer_fields.len(), 2);
        let decoded2 = decode_vscdb_oauth_blob(&updated).unwrap();
        assert_eq!(decoded2.access_token.as_deref(), Some("ya29.refreshed-access"));
        assert_eq!(decoded2.expiry_unix, Some(1_800_003_600));
    }

    #[test]
    fn parses_proto3_omitted_remaining_fraction_as_zero_remaining() {
        let summary = json!({
            "groups": [{
                "displayName": "Claude and GPT models",
                "buckets": [
                    {
                        "bucketId": "3p-weekly",
                        "window": "weekly",
                        "resetTime": "2026-12-16T17:34:00Z"
                    },
                    {
                        "bucketId": "3p-5h",
                        "window": "5h",
                        "remainingFraction": 1.0
                    }
                ]
            }]
        });
        let windows = parse_summary_quota_windows(&summary, Some("pro"), true);
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].id, "3p-weekly");
        assert_eq!(windows[0].used_percent, 100.0);
        assert_eq!(windows[1].id, "3p-5h");
        assert_eq!(windows[1].used_percent, 0.0);
        assert!(windows[1].resets_at.is_none());
    }

    #[test]
    fn extracts_gocspx_secret_from_binary_slice() {
        let mut found = Vec::new();
        let fake_secret = format!("{}-{}", "GOCSPX", "AbCdEf1234567890_-AbCdEf1234");
        let sample = format!("prefix\0{fake_secret}\0suffix");
        extract_gocspx_secrets_from_bytes(sample.as_bytes(), &mut found);
        assert_eq!(found, vec![fake_secret]);
    }

    #[test]
    fn extracts_unified_payload_from_wrapped_vscdb_entry_and_matches_checksum() {
        let wrapped = json!({
            "auth_method": "ide_state_vscdb",
            "id_token_email": "school@example.com",
            "token": {
                "access_token": "ya29.stale-main-token",
                "refresh_token": "1//stale-main-refresh"
            },
            "keyring_payload": {
                "auth_method": "consumer",
                "id_token_email": "school@example.com",
                "token": {
                    "access_token": "ya29.real-school-token",
                    "refresh_token": "1//real-school-refresh"
                }
            }
        });
        let live_school = json!({
            "auth_method": "consumer",
            "id_token_email": "school@example.com",
            "token": {
                "access_token": "ya29.rotated-school-token",
                "refresh_token": "1//real-school-refresh"
            }
        });
        let live_main = json!({
            "auth_method": "consumer",
            "id_token_email": "main@example.com",
            "token": {
                "access_token": "ya29.real-main-token",
                "refresh_token": "1//real-main-refresh"
            }
        });

        let extracted = extract_unified_payload(&wrapped).unwrap();
        assert_eq!(
            extract_refresh_token(&extracted),
            Some("1//real-school-refresh")
        );
        assert!(payloads_match_token(&wrapped, &live_school));
        assert!(!payloads_match_token(&wrapped, &live_main));
    }

    #[test]
    fn selects_cloudcode_warmup_models_preferring_gemini_4_hydrogen_low_and_skipping_disabled() {
        let ultra_models = json!({
            "models": {
                "gemini-2.5-flash-lite": { "quotaInfo": { "remainingFraction": 1.0 } },
                "gemini-3.8-flash-tiered": { "quotaInfo": { "remainingFraction": 0.98 } },
                "gemini-4-hydrogen-sonar": { "quotaInfo": { "remainingFraction": 0.98 } },
                "gemini-4-hydrogen-low": { "quotaInfo": { "remainingFraction": 0.98 } },
                "claude-opus-5-5-high": { "quotaInfo": { "remainingFraction": 1.0 } },
                "claude-sonnet-5-5-low": { "quotaInfo": { "remainingFraction": 1.0 } }
            }
        });
        let (gemini, partner) = collect_cloudcode_warmup_models_by_group(&ultra_models, false);
        assert_eq!(gemini.first().map(String::as_str), Some("gemini-4-hydrogen-low"));
        assert_eq!(gemini.get(1).map(String::as_str), Some("gemini-4-hydrogen-sonar"));
        assert_eq!(partner.first().map(String::as_str), Some("claude-sonnet-5-5-low"));

        let free_models = json!({
            "models": {
                "claude-sonnet-5-5-disabled": {},
                "claude-opus-5-5-disabled": {},
                "gemini-4-carbon-disabled": {},
                "gemini-4-hydrogen-low": { "quotaInfo": { "remainingFraction": 1.0 } },
                "gemini-3.8-flash-tiered": { "quotaInfo": { "remainingFraction": 1.0 } }
            }
        });
        let (free_gemini, free_partner) = collect_cloudcode_warmup_models_by_group(&free_models, true);
        assert_eq!(free_gemini.first().map(String::as_str), Some("gemini-4-hydrogen-low"));
        assert!(free_partner.is_empty());
        assert!(!free_gemini.iter().any(|m| m.contains("disabled")));
    }

    #[test]
    fn selects_aicode_warmup_experiences_preferring_tiered_flash_and_low_sonnet() {
        let cfg = json!({
            "agySurfaceConfig": {
                "commitMessageExperiences": { "experienceNames": ["gemini-3.5-flash-lite"] },
                "tieredFlashExperiences": { "experienceNames": ["gemini-3.8-flash-tiered"] },
                "agentExperiences": {
                    "experienceNames": [
                        "claude-opus-5-5-high",
                        "claude-sonnet-5-5-medium",
                        "claude-sonnet-5-5-low"
                    ]
                }
            }
        });
        let (gemini, partner) = collect_aicode_warmup_experiences(&cfg);
        assert_eq!(gemini.first().map(String::as_str), Some("gemini-3.8-flash-tiered"));
        assert_eq!(partner.first().map(String::as_str), Some("claude-sonnet-5-5-low"));
    }

    #[test]
    fn clears_app_storage_login_keys_while_preserving_other_fields() {
        let dir = std::env::temp_dir().join(format!(
            "codex-switcher-ag-test-{}",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("app_storage.json");
        fs::write(
            &path,
            serde_json::to_string_pretty(&json!({
                "agy.onboarding.lastLoginUsername": "alice@example.com",
                "jetski.onboarding.lastLoginUsername": "alice@example.com",
                "theme": "dark",
                "windowBounds": { "width": 1200 }
            }))
            .unwrap(),
        )
        .unwrap();

        clear_app_storage_login_keys_at(&path).unwrap();

        let after: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert!(after.get("agy.onboarding.lastLoginUsername").is_none());
        assert!(after.get("jetski.onboarding.lastLoginUsername").is_none());
        assert_eq!(after.get("theme").and_then(Value::as_str), Some("dark"));
        assert_eq!(
            after.pointer("/windowBounds/width").and_then(Value::as_i64),
            Some(1200)
        );
        assert!(!path.with_extension("json.tmp").exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn clears_vscdb_auth_keys_only_when_db_exists_and_preserves_other_items() {
        let dir = std::env::temp_dir().join(format!(
            "codex-switcher-ag-vscdb-test-{}",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("state.vscdb");

        // Must not create state.vscdb if absent.
        clear_vscdb_auth_items_at(&db_path).unwrap();
        assert!(!db_path.exists());

        write_state_db_item(&db_path, VSCDB_OAUTH_KEY, Some("oauth-blob")).unwrap();
        write_state_db_item(&db_path, VSCDB_USER_STATUS_KEY, Some("status-blob")).unwrap();
        write_state_db_item(&db_path, "unrelated.key", Some("keep-me")).unwrap();

        clear_vscdb_auth_items_at(&db_path).unwrap();

        assert_eq!(read_state_db_item(&db_path, VSCDB_OAUTH_KEY).unwrap(), None);
        assert_eq!(
            read_state_db_item(&db_path, VSCDB_USER_STATUS_KEY).unwrap(),
            None
        );
        assert_eq!(
            read_state_db_item(&db_path, "unrelated.key").unwrap().as_deref(),
            Some("keep-me")
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
