use super::*;
use crate::auth::test_support::TestHome;
use reqwest::Client;
use std::{net::IpAddr, time::Duration};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

fn client() -> Client {
    Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(30))
        .build()
        .unwrap()
}

#[test]
fn only_loopback_may_omit_the_token() {
    for host in ["127.0.0.1", "127.0.0.2", "::1"] {
        assert!(WebAccess::new(host.parse().unwrap(), None).is_ok());
    }
    for host in ["0.0.0.0", "::", "192.0.2.12", "2001:db8::1"] {
        let ip: IpAddr = host.parse().unwrap();
        assert!(WebAccess::new(ip, None).is_err());
        for invalid in ["", "   ", "==", "a b", "secret\ninjected"] {
            assert!(WebAccess::new(ip, Some(invalid)).is_err());
        }
        assert!(WebAccess::new(ip, Some("test-token+/==")).is_ok());
    }
}

#[tokio::test]
async fn bearer_is_checked_before_json_or_command_dispatch() {
    let _home = TestHome::new();
    let (base, server) = test_server(Some("test-token")).await;
    let http = client();
    let health = http.get(format!("{base}/api/health")).send().await.unwrap();
    assert_eq!(health.json::<Value>().await.unwrap(), json!({"ok": true}));
    let session = format!("{base}/api/session");
    let challenge = http.get(&session).send().await.unwrap();
    assert_eq!(challenge.status(), 401);
    assert_eq!(challenge.headers()[header::WWW_AUTHENTICATE], "Bearer");
    assert_eq!(challenge.headers()[header::CACHE_CONTROL], "no-store");
    assert!(!challenge.text().await.unwrap().contains("test-token"));
    let check = http
        .get(&session)
        .bearer_auth("test-token")
        .send()
        .await
        .unwrap();
    assert_eq!(check.status(), 200);

    let running_command = COMMAND_QUEUE.lock().await;
    for command in [
        "list_accounts",
        "cancel_login",
        "get_warmup_state",
        "set_warmup_policy",
        "get_account_reset_credits",
        "complete_login",
        "restore_account_list",
        "kill_codex_processes",
        "import_accounts_full_encrypted_bytes",
    ] {
        let url = format!("{base}/api/invoke/{command}");
        assert_eq!(
            http.post(&url).body("{").send().await.unwrap().status(),
            401
        );
    }
    let url = format!("{base}/api/invoke/list_accounts");
    for invalid in [
        "Basic test-token",
        "Bearer test-toke",
        "Bearer TEST-TOKEN",
        "Bearer test-token-more",
    ] {
        let denied = http
            .post(&url)
            .header(header::AUTHORIZATION, invalid)
            .json(&json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(denied.status(), 401);
    }
    let duplicate = http
        .post(&url)
        .bearer_auth("test-token")
        .bearer_auth("other")
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(duplicate.status(), 401);
    drop(running_command);

    let authorized = http
        .post(url)
        .header(header::AUTHORIZATION, "bearer test-token")
        .header(header::HOST, "dashboard.example:8443")
        .header(header::ORIGIN, "https://dashboard.example:8443")
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(authorized.status(), 200);
    assert_eq!(authorized.headers()[header::CACHE_CONTROL], "no-store");
    assert_eq!(authorized.json::<Value>().await.unwrap(), json!([]));
    server.abort();
}

#[tokio::test]
async fn even_loopback_rejects_simple_posts_cross_origin_and_rebound_hosts() {
    let _home = TestHome::new();
    let (base, server) = test_server(None).await;
    let http = client();
    let url = format!("{base}/api/invoke/get_masked_account_ids");
    let post = || http.post(&url).body("{}");
    assert_eq!(post().send().await.unwrap().status(), 415);
    for mime in [
        "text/plain",
        "application/x-www-form-urlencoded",
        "multipart/form-data",
    ] {
        assert_eq!(
            post()
                .header(header::CONTENT_TYPE, mime)
                .send()
                .await
                .unwrap()
                .status(),
            415
        );
    }
    let json_post = || post().header(header::CONTENT_TYPE, "application/json; charset=utf-8");
    for origin in ["null", "http://example.org", "http://127.0.0.1:2"] {
        let denied = json_post()
            .header(header::ORIGIN, origin)
            .send()
            .await
            .unwrap();
        assert_eq!(denied.status(), 403);
        assert!(!denied
            .headers()
            .contains_key(header::ACCESS_CONTROL_ALLOW_ORIGIN));
    }
    for site in ["same-site", "cross-site"] {
        assert_eq!(
            json_post()
                .header("sec-fetch-site", site)
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
    }
    let rebound = json_post()
        .header(header::HOST, "example.org")
        .header(header::ORIGIN, "http://example.org")
        .send()
        .await
        .unwrap();
    assert_eq!(rebound.status(), 403);
    let same = json_post()
        .header(header::ORIGIN, &base)
        .header("sec-fetch-site", "same-origin")
        .send()
        .await
        .unwrap();
    assert_eq!(same.status(), 200);
    assert_eq!(json_post().send().await.unwrap().status(), 200);
    server.abort();
}

#[tokio::test]
async fn body_limit_rejects_declared_and_streamed_excess_before_eof() {
    let _home = TestHome::new();
    let (base, server) = test_server(None).await;
    let host = base.trim_start_matches("http://");
    let path = "/api/invoke/list_accounts";
    let mut body = b"{}".to_vec();
    body.resize(MAX_REQUEST_BYTES, b' ');
    let exact = client()
        .post(format!("{base}{path}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(body.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(exact.status(), 200);
    for chunked in [false, true] {
        let mut socket = TcpStream::connect(host).await.unwrap();
        let framing = if chunked {
            "Transfer-Encoding: chunked".into()
        } else {
            format!("Content-Length: {}", MAX_REQUEST_BYTES + 1)
        };
        socket.write_all(format!("POST {path} HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/json\r\n{framing}\r\n\r\n").as_bytes()).await.unwrap();
        if chunked {
            socket
                .write_all(format!("{:x}\r\n", body.len()).as_bytes())
                .await
                .unwrap();
            socket.write_all(&body).await.unwrap();
            socket.write_all(b"\r\n1\r\n \r\n").await.unwrap();
        }
        // Neither send the declared payload nor terminate the chunk stream.
        let mut status = String::new();
        tokio::time::timeout(
            Duration::from_secs(5),
            BufReader::new(socket).read_line(&mut status),
        )
        .await
        .expect("must reject before EOF")
        .unwrap();
        assert!(status.starts_with("HTTP/1.1 413"), "{status}");
    }
    server.abort();
}

#[tokio::test]
async fn backup_chunks_require_an_ordered_complete_upload_before_import() {
    use crate::auth::{add_account, load_accounts, remove_account};
    use crate::types::StoredAccount;

    let _home = TestHome::new();
    let account = add_account(StoredAccount::new_api_key("test".into(), "fixture".into())).unwrap();
    let file = export_accounts_full_encrypted_bytes("two words".into())
        .await
        .unwrap();
    remove_account(&account.id).unwrap();
    let (base, server) = test_server(Some("test-token")).await;
    let http = client();
    let url = format!("{base}/api/invoke/import_accounts_full_encrypted_bytes");
    let post = |payload: Value| {
        http.post(&url)
            .bearer_auth("test-token")
            .json(&payload)
            .send()
    };
    let first = |total| {
        json!({
            "contentsBase64": STANDARD.encode(&file[..32]),
            "chunk": {"offset": 0, "total": total}
        })
    };
    assert_eq!(
        post(first(8 * 1024 * 1024 + 1)).await.unwrap().status(),
        400
    );
    let start = post(first(file.len()))
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let last = |id: &Value, offset| {
        json!({
            "contentsBase64": STANDARD.encode(&file[32..]), "passphrase": "two words",
            "chunk": {"offset": offset, "total": file.len(), "uploadId": id}
        })
    };
    let id = &start["uploadId"];
    assert!(id.is_string());
    assert_eq!(post(last(&json!("other"), 32)).await.unwrap().status(), 400);
    assert_eq!(post(last(id, 31)).await.unwrap().status(), 400);
    assert!(load_accounts().unwrap().accounts.is_empty());
    let imported = post(last(id, 32))
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(imported["imported_count"], 1);
    assert_eq!(load_accounts().unwrap().accounts[0].name, "test");
    assert_eq!(post(last(id, 32)).await.unwrap().status(), 400);
    server.abort();
}

#[tokio::test]
async fn policy_changes_can_stop_background_work_while_web_commands_are_busy() {
    let _home = TestHome::new();
    let (base, server) = test_server(Some("policy-token")).await;
    let http = client();
    let command = |name: &str| {
        http.post(format!("{base}/api/invoke/{name}"))
            .timeout(Duration::from_secs(3))
            .bearer_auth("policy-token")
    };
    let _slow_command = COMMAND_QUEUE.lock().await;
    let patch = json!({"patch":{"times":["5:01"], "timedEnabled":false,
        "redeem":{"accountId":"removed","enabled":false}}});
    let saved = command("set_warmup_policy")
        .json(&patch)
        .send()
        .await
        .unwrap();
    assert_eq!(saved.status(), 200);
    let view = command("get_warmup_state")
        .json(&json!({}))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(view["times"], json!(["05:01"]));
    assert_eq!(view["redeemAccountIds"], json!([]));
    assert_eq!(view["timedEnabled"], false);
    let forged = command("set_warmup_policy")
        .json(&json!({"patch":{"redemptionAttempts":{}}}))
        .send()
        .await
        .unwrap();
    assert_eq!(forged.status(), 400);
    server.abort();
}
