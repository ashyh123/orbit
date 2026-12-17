//! Outbound webhook delivery for PA workflows (`orbit.deliver` / `sedna collect --webhook` / `sedna watch --webhook`).

use std::time::{Duration, Instant};

use ring::hmac;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const DEFAULT_TIMEOUT_MS: u64 = 10_000;
pub const MAX_TIMEOUT_MS: u64 = 120_000;
pub const DEFAULT_MAX_RETRIES: u32 = 2;
pub const MAX_RETRIES_CAP: u32 = 5;
const RESPONSE_PREVIEW_CHARS: usize = 512;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebhookRequest {
    pub url: String,
    pub payload: Value,
    #[serde(default)]
    pub headers: Vec<(String, String)>,
    #[serde(default)]
    pub secret: Option<String>,
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default = "default_max_retries")]
    pub max_retries: u32,
}

fn default_timeout_ms() -> u64 {
    DEFAULT_TIMEOUT_MS
}

fn default_max_retries() -> u32 {
    DEFAULT_MAX_RETRIES
}

impl Default for WebhookRequest {
    fn default() -> Self {
        Self {
            url: String::new(),
            payload: Value::Null,
            headers: Vec::new(),
            secret: None,
            timeout_ms: DEFAULT_TIMEOUT_MS,
            max_retries: DEFAULT_MAX_RETRIES,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeliveryReceipt {
    pub ok: bool,
    pub status: u16,
    pub attempts: u32,
    pub duration_ms: u64,
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response_preview: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Validates that `url` uses `http://` or `https://` with a non-empty host.
pub fn validate_webhook_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let rest = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .ok_or_else(|| format!("Webhook URL must start with http:// or https://: {trimmed:?}"))?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains(char::is_whitespace) {
        return Err(format!("Webhook URL is missing a valid host: {trimmed:?}"));
    }
    Ok(trimmed.to_string())
}

/// Computes `sha256=<lowercase hex>` using HMAC-SHA256.
pub fn sign_payload_sha256(secret: &str, body: &[u8]) -> String {
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
    let tag = hmac::sign(&key, body);
    let mut hex = String::with_capacity(7 + tag.as_ref().len() * 2);
    hex.push_str("sha256=");
    for b in tag.as_ref() {
        use std::fmt::Write;
        let _ = write!(hex, "{b:02x}");
    }
    hex
}

fn read_preview(resp: ureq::Response) -> Option<String> {
    let text = resp.into_string().ok()?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.chars().count() <= RESPONSE_PREVIEW_CHARS {
        Some(trimmed.to_string())
    } else {
        Some(trimmed.chars().take(RESPONSE_PREVIEW_CHARS).collect())
    }
}

/// Delivers a JSON POST webhook with optional HMAC-SHA256 signature and bounded retries on 5xx/transport errors.
pub fn deliver_webhook(req: &WebhookRequest) -> Result<DeliveryReceipt, String> {
    let url = validate_webhook_url(&req.url)?;
    let body = serde_json::to_string(&req.payload)
        .map_err(|e| format!("Failed to serialize webhook payload: {e}"))?;

    let timeout_ms = if req.timeout_ms == 0 {
        DEFAULT_TIMEOUT_MS
    } else {
        req.timeout_ms.min(MAX_TIMEOUT_MS)
    };
    let max_retries = req.max_retries.min(MAX_RETRIES_CAP);
    let signature = req
        .secret
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| sign_payload_sha256(s, body.as_bytes()));

    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_millis(timeout_ms))
        .build();

    let started = Instant::now();
    let mut attempts: u32 = 0;

    loop {
        attempts += 1;
        let mut request = agent.post(&url);
        for (k, v) in &req.headers {
            let key = k.trim();
            if key.is_empty()
                || key.eq_ignore_ascii_case("content-type")
                || key.eq_ignore_ascii_case("x-sedna-signature-256")
            {
                continue;
            }
            request = request.set(key, v);
        }
        request = request.set("Content-Type", "application/json");
        if let Some(sig) = &signature {
            request = request.set("X-Sedna-Signature-256", sig);
        }

        match request.send_string(&body) {
            Ok(resp) => {
                let status = resp.status();
                let preview = read_preview(resp);
                return Ok(DeliveryReceipt {
                    ok: (200..300).contains(&status),
                    status,
                    attempts,
                    duration_ms: started.elapsed().as_millis() as u64,
                    url,
                    response_preview: preview,
                    error: None,
                });
            }
            Err(ureq::Error::Status(status, resp)) => {
                let preview = read_preview(resp);
                let is_retryable = status >= 500;
                if is_retryable && attempts <= max_retries {
                    std::thread::sleep(Duration::from_millis(40 * u64::from(attempts)));
                    continue;
                }
                return Ok(DeliveryReceipt {
                    ok: false,
                    status,
                    attempts,
                    duration_ms: started.elapsed().as_millis() as u64,
                    url,
                    response_preview: preview,
                    error: Some(format!("HTTP {status}")),
                });
            }
            Err(ureq::Error::Transport(err)) => {
                if attempts <= max_retries {
                    std::thread::sleep(Duration::from_millis(40 * u64::from(attempts)));
                    continue;
                }
                return Err(format!(
                    "Webhook delivery failed after {attempts} attempt(s): {err}"
                ));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    type MockServer = (
        String,
        Arc<AtomicUsize>,
        Arc<std::sync::Mutex<Vec<String>>>,
        std::thread::JoinHandle<()>,
    );

    fn spawn_mock_server(responses: Vec<(u16, &'static str)>) -> MockServer {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock server");
        let addr = listener.local_addr().unwrap();
        let count = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
        let count_c = Arc::clone(&count);
        let reqs_c = Arc::clone(&requests);

        let handle = std::thread::spawn(move || {
            for (status, body) in responses {
                let (mut stream, _) = listener.accept().expect("accept");
                let mut raw_bytes = Vec::new();
                let mut buf = [0u8; 1024];
                let mut header_end = None;
                let mut content_len = 0usize;
                loop {
                    let n = stream.read(&mut buf).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    raw_bytes.extend_from_slice(&buf[..n]);
                    if header_end.is_none() {
                        if let Some(pos) = raw_bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                            let end = pos + 4;
                            header_end = Some(end);
                            let headers_str = String::from_utf8_lossy(&raw_bytes[..end]);
                            for line in headers_str.lines() {
                                if let Some((k, v)) = line.split_once(':') {
                                    if k.trim().eq_ignore_ascii_case("content-length") {
                                        content_len = v.trim().parse().unwrap_or(0);
                                    }
                                }
                            }
                        }
                    }
                    if let Some(end) = header_end {
                        if raw_bytes.len() >= end + content_len {
                            break;
                        }
                    }
                }
                let raw = String::from_utf8_lossy(&raw_bytes).to_string();
                reqs_c.lock().unwrap().push(raw);
                count_c.fetch_add(1, Ordering::SeqCst);

                let reason = match status {
                    200 => "OK",
                    400 => "Bad Request",
                    503 => "Service Unavailable",
                    _ => "Status",
                };
                let reply = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(reply.as_bytes());
                let _ = stream.flush();
                let _ = stream.shutdown(std::net::Shutdown::Write);
            }
        });

        (format!("http://{addr}/hook"), count, requests, handle)
    }

    #[test]
    fn delivers_200_with_hmac_sha256_and_custom_headers() {
        let (url, count, reqs, handle) = spawn_mock_server(vec![(200, "{\"received\":true}")]);
        let req = WebhookRequest {
            url: url.clone(),
            payload: json!({ "event": "done", "items": [1, 2] }),
            headers: vec![("X-Custom-Source".into(), "sedna-pa".into())],
            secret: Some("top-secret-key".into()),
            timeout_ms: 5000,
            max_retries: 2,
        };
        let receipt = deliver_webhook(&req).expect("deliver 200");
        handle.join().unwrap();

        assert!(receipt.ok);
        assert_eq!(receipt.status, 200);
        assert_eq!(receipt.attempts, 1);
        assert_eq!(receipt.url, url);
        assert_eq!(
            receipt.response_preview.as_deref(),
            Some("{\"received\":true}")
        );
        assert_eq!(count.load(Ordering::SeqCst), 1);

        let captured = &reqs.lock().unwrap()[0];
        let lower = captured.to_ascii_lowercase();
        assert!(lower.contains("content-type: application/json"));
        assert!(lower.contains("x-custom-source: sedna-pa"));

        let expected_sig = sign_payload_sha256(
            "top-secret-key",
            serde_json::to_string(&req.payload).unwrap().as_bytes(),
        );
        assert!(
            captured.contains(&expected_sig),
            "missing expected signature {expected_sig} in:\n{captured}"
        );
    }

    #[test]
    fn retries_503_then_succeeds_on_200() {
        let (url, count, _reqs, handle) = spawn_mock_server(vec![(503, "busy"), (200, "accepted")]);
        let req = WebhookRequest {
            url,
            payload: json!({ "ok": true }),
            max_retries: 2,
            ..Default::default()
        };
        let receipt = deliver_webhook(&req).expect("deliver retry");
        handle.join().unwrap();

        assert!(receipt.ok);
        assert_eq!(receipt.status, 200);
        assert_eq!(receipt.attempts, 2);
        assert_eq!(count.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn never_retries_400_client_error() {
        let (url, count, _reqs, handle) = spawn_mock_server(vec![(400, "bad payload")]);
        let req = WebhookRequest {
            url,
            payload: json!({ "bad": true }),
            max_retries: 3,
            ..Default::default()
        };
        let receipt = deliver_webhook(&req).expect("400 returns receipt");
        handle.join().unwrap();

        assert!(!receipt.ok);
        assert_eq!(receipt.status, 400);
        assert_eq!(receipt.attempts, 1);
        assert_eq!(receipt.error.as_deref(), Some("HTTP 400"));
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn rejects_non_http_urls() {
        let err = deliver_webhook(&WebhookRequest {
            url: "file:///tmp/hook".into(),
            payload: json!({}),
            ..Default::default()
        })
        .unwrap_err();
        assert!(err.contains("http:// or https://"));
    }
}
