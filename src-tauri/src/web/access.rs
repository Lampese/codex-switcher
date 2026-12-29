use std::net::IpAddr;

use anyhow::ensure;
use axum::extract::{Request, State};
use axum::http::{header, uri::Authority, HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::Response;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use super::api_error;

pub(super) const MAX_REQUEST_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone)]
pub(super) struct WebAccess {
    token_hash: Option<[u8; 32]>,
}

impl WebAccess {
    pub(super) fn new(bind_ip: IpAddr, token: Option<&str>) -> anyhow::Result<Self> {
        ensure!(
            bind_ip.is_loopback() || token.is_some(),
            "Set CODEX_SWITCHER_WEB_TOKEN before listening on a non-loopback address"
        );
        if let Some(token) = token {
            // RFC 6750 bearer credentials. Reject unusable configuration at startup.
            let unpadded = token.trim_end_matches('=');
            ensure!(
                !unpadded.is_empty()
                    && unpadded.bytes().all(|c| c.is_ascii_alphanumeric() || b"-._~+/".contains(&c)),
                "CODEX_SWITCHER_WEB_TOKEN must be a non-empty Bearer token (for example, random hex)"
            );
        }
        Ok(Self {
            token_hash: token.map(|token| Sha256::digest(token).into()),
        })
    }

    fn authorized(&self, headers: &HeaderMap) -> bool {
        let Some(expected) = &self.token_hash else {
            return true;
        };
        let Some((scheme, token)) =
            single_header(headers, "authorization").and_then(|value| value.split_once(' '))
        else {
            return false;
        };
        scheme.eq_ignore_ascii_case("Bearer")
            && bool::from(expected.ct_eq(&Sha256::digest(token.trim_start_matches(' '))))
    }

    fn allowed_origin(&self, headers: &HeaderMap) -> bool {
        let Some(host) = single_header(headers, "host") else {
            return false;
        };
        // A matching Origin alone does not prevent DNS rebinding to a local server.
        if self.token_hash.is_none() {
            let Ok(authority) = host.parse::<Authority>() else {
                return false;
            };
            let name = authority.host().trim_matches(['[', ']']);
            if !name.eq_ignore_ascii_case("localhost")
                && !name.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
            {
                return false;
            }
        }
        // Native clients may omit browser metadata. TLS proxies must preserve Host.
        if headers.contains_key("sec-fetch-site")
            && !matches!(
                single_header(headers, "sec-fetch-site"),
                Some("same-origin" | "none")
            )
        {
            return false;
        }
        !headers.contains_key(header::ORIGIN)
            || single_header(headers, "origin").is_some_and(|origin| {
                origin.eq_ignore_ascii_case(&format!("http://{host}"))
                    || (self.token_hash.is_some()
                        && origin.eq_ignore_ascii_case(&format!("https://{host}")))
            })
    }
}

fn single_header<'a>(headers: &'a HeaderMap, key: &'static str) -> Option<&'a str> {
    let mut values = headers.get_all(key).iter();
    let first = values.next()?.to_str().ok()?;
    values.next().is_none().then_some(first)
}

/// Run before any body extractor, queue acquisition or command dispatch.
pub(super) async fn guard(
    State(access): State<WebAccess>,
    request: Request,
    next: Next,
) -> Response {
    let headers = request.headers();
    if !access.allowed_origin(headers) {
        return api_error(StatusCode::FORBIDDEN, "Cross-origin request denied");
    }
    if !access.authorized(headers) {
        let mut response = api_error(StatusCode::UNAUTHORIZED, "Web token required");
        response
            .headers_mut()
            .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        return response;
    }
    if headers
        .get(header::CONTENT_LENGTH)
        .and_then(|length| length.to_str().ok()?.parse::<u64>().ok())
        .is_some_and(|length| length > MAX_REQUEST_BYTES as u64)
    {
        return api_error(StatusCode::PAYLOAD_TOO_LARGE, "Request exceeds 2 MiB");
    }
    // A simple cross-origin POST can arrive without a preflight, even on loopback.
    if request.method() == Method::POST
        && !single_header(headers, "content-type").is_some_and(|value| {
            value
                .split(';')
                .next()
                .unwrap_or_default()
                .trim()
                .eq_ignore_ascii_case("application/json")
        })
    {
        return api_error(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Expected application/json",
        );
    }
    next.run(request).await
}
