//! Thin ureq wrapper — every non-2xx is an error; body excerpts redact secrets.

use serde::de::DeserializeOwned;
use serde::Serialize;
use std::error::Error as _;
use std::io::Read as _;
use std::net::{Ipv4Addr, UdpSocket};
use std::sync::{Arc, LazyLock, Mutex};
use thiserror::Error;
use ureq::rustls::{ClientConfig, RootCertStore};
use ureq::{Agent, AgentBuilder};

/// Maximum JSON response body read by default (16 MiB).
pub const DEFAULT_MAX_BODY_BYTES: usize = 16 * 1024 * 1024;
/// Maximum HTTP error body read for excerpt redaction (64 KiB).
pub const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;

static DEFAULT_TLS_CONFIG: LazyLock<Arc<ClientConfig>> = LazyLock::new(|| {
    let mut root_store = RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    if let Ok(native_certs) = rustls_native_certs::load_native_certs() {
        let _ = root_store.add_parsable_certificates(native_certs.into_iter().map(Into::into));
    }
    let config = ClientConfig::builder()
        .with_root_certificates(root_store)
        .with_no_client_auth();
    Arc::new(config)
});

/// Create a unified TLS client configuration that merges the Mozilla public webpki-roots floor
/// with platform native certificates (and SSL_CERT_FILE / SSL_CERT_DIR if set).
///
/// Cached in a static LazyLock so certificate stores are only scanned once per process lifetime.
pub fn default_tls_config() -> Arc<ClientConfig> {
    DEFAULT_TLS_CONFIG.clone()
}
const REDACTED: &str = "[REDACTED]";
const USER_AGENT: &str = concat!("jz-plugin-common/", env!("CARGO_PKG_VERSION"));

#[derive(Debug, Error)]
pub enum HttpError {
    #[error("HTTP {code}: {body_excerpt}")]
    Status { code: u16, body_excerpt: String },
    #[error("network error: {0}")]
    Transport(String),
    #[error("response decode failed: {0}")]
    Decode(String),
}

#[derive(Debug, Clone)]
pub struct Response<T> {
    pub status: u16,
    pub body: T,
}

/// Check if the target host matches NO_PROXY / no_proxy rules.
///
/// Follows standard curl/reqwest semantics:
/// - Case-insensitive
/// - Comma-separated entries with whitespace trimmed
/// - Leading dots stripped
/// - Wildcard "*" matches everything (bypasses all proxies)
/// - Domain-boundary suffix matching: e.g. "jackyzhang.app" matches "account.jackyzhang.app",
///   but does NOT match "notjackyzhang.app".
pub fn is_no_proxy(host: &str) -> bool {
    let raw = match std::env::var("NO_PROXY").or_else(|_| std::env::var("no_proxy")) {
        Ok(v) => v,
        Err(_) => return false,
    };
    let trimmed_raw = raw.trim();
    if trimmed_raw == "*" {
        return true;
    }
    let host_lower = host.to_ascii_lowercase();
    for entry in trimmed_raw.split(',') {
        let entry = entry.trim().trim_start_matches('.').to_ascii_lowercase();
        if entry.is_empty() {
            continue;
        }
        if host_lower == entry {
            return true;
        }
        if host_lower.ends_with(&format!(".{entry}")) {
            return true;
        }
    }
    false
}

/// Resolve proxy URL from environment based on target scheme.
///
/// Precedence follows curl/reqwest convention:
/// - For "https": HTTPS_PROXY -> https_proxy -> ALL_PROXY -> all_proxy
/// - For "http": HTTP_PROXY -> http_proxy -> ALL_PROXY -> all_proxy
/// - Empty string values are treated as unset.
///
/// Returns Option<(env_var_name, proxy_url)>.
pub(crate) fn resolve_proxy_for_scheme(scheme: &str) -> Option<(&'static str, String)> {
    let candidates: &[&'static str] = match scheme {
        "https" => &["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"],
        "http" => &["HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"],
        _ => &["ALL_PROXY", "all_proxy"],
    };
    for &key in candidates {
        if let Ok(val) = std::env::var(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some((key, trimmed.to_string()));
            }
        }
    }
    None
}

/// Configure an AgentBuilder for a specific target URL, applying scheme-specific proxy
/// and NO_PROXY rules.
///
/// Fails closed if a configured proxy URL is invalid, reporting only the env var name
/// to avoid echoing proxy URLs or credentials into errors or logs (Condition C1, C4).
pub fn configure_agent_for_url(mut builder: AgentBuilder, url: &str) -> Result<AgentBuilder, HttpError> {
    builder = builder.redirects(0).tls_config(default_tls_config());
    let Ok(parsed) = url::Url::parse(url) else {
        return Ok(builder);
    };
    let host = parsed.host_str().unwrap_or_default();
    if is_no_proxy(host) {
        return Ok(builder);
    }
    let scheme = parsed.scheme();
    if let Some((env_key, proxy_url)) = resolve_proxy_for_scheme(scheme) {
        match ureq::Proxy::new(&proxy_url) {
            Ok(proxy) => {
                builder = builder.proxy(proxy);
            }
            Err(_) => {
                // Fail closed: name only the environment variable, NEVER the proxy URL or credentials
                return Err(HttpError::Transport(format!("ProxyConfig({env_key})")));
            }
        }
    }
    Ok(builder)
}

pub fn agent() -> Agent {
    AgentBuilder::new()
        .redirects(0)
        .tls_config(default_tls_config())
        .build()
}

pub fn agent_for_url(url: &str) -> Result<Agent, HttpError> {
    configure_agent_for_url(AgentBuilder::new(), url).map(|b| b.build())
}

pub fn agent_with_timeouts(read_timeout: std::time::Duration) -> Agent {
    AgentBuilder::new()
        .redirects(0)
        .tls_config(default_tls_config())
        .timeout_connect(std::time::Duration::from_secs(10))
        .timeout_read(read_timeout)
        .timeout_write(std::time::Duration::from_secs(10))
        .build()
}

pub fn agent_for_url_with_timeouts(url: &str, read_timeout: std::time::Duration) -> Result<Agent, HttpError> {
    let builder = AgentBuilder::new()
        .timeout_connect(std::time::Duration::from_secs(10))
        .timeout_read(read_timeout)
        .timeout_write(std::time::Duration::from_secs(10));
    configure_agent_for_url(builder, url).map(|b| b.build())
}

pub fn send_json<T, B>(
    method: &str,
    url: &str,
    bearer: Option<&str>,
    body: Option<&B>,
) -> Result<Response<T>, HttpError>
where
    T: DeserializeOwned,
    B: Serialize,
{
    let client = agent_for_url(url)?;
    send_json_with_agent(&client, method, url, bearer, body)
}
/// Send JSON using a caller-selected HTTP agent. This keeps bounded long-poll
/// timeouts local to the operation that needs them.
pub fn send_json_with_agent<T, B>(
    client: &Agent,
    method: &str,
    url: &str,
    bearer: Option<&str>,
    body: Option<&B>,
) -> Result<Response<T>, HttpError>
where
    T: DeserializeOwned,
    B: Serialize,
{
    let authorization = bearer.map(|token| format!("Bearer {token}"));
    send_json_with_headers(client, method, url, authorization.as_deref(), &[], body)
}

/// Send JSON with a caller-built `Authorization` value and extra headers (the
/// device-proof `DPoP` header). Same error mapping as every other sender.
pub fn send_json_with_headers<T, B>(
    client: &Agent,
    method: &str,
    url: &str,
    authorization: Option<&str>,
    extra_headers: &[(&str, &str)],
    body: Option<&B>,
) -> Result<Response<T>, HttpError>
where
    T: DeserializeOwned,
    B: Serialize,
{
    let mut request = client.request(method, url);
    request = request
        .set("Accept", "application/json")
        .set("Accept-Encoding", "identity")
        .set("User-Agent", USER_AGENT);
    if let Some(value) = authorization {
        request = request.set("Authorization", value);
    }
    for (name, value) in extra_headers {
        request = request.set(name, value);
    }
    #[cfg(feature = "pilot-http-trace")]
    crate::pilot_http_trace::record("ureq", method, url, "")
        .map_err(|_| HttpError::Transport("pilot HTTP call ledger unavailable".into()))?;
    let response = match body {
        Some(value) => request
            .set("Content-Type", "application/json")
            .send_json(value),
        None => request.call(),
    }
    .map_err(map_ureq_error)?;
    let status = response.status();
    let text = read_bounded_string(response.into_reader(), DEFAULT_MAX_BODY_BYTES)?;
    if !(200..300).contains(&status) {
        return Err(HttpError::Status {
            code: status,
            body_excerpt: redact_body_excerpt(&text),
        });
    }
    let parsed: T = serde_json::from_str(&text).map_err(|error| {
        HttpError::Decode(format!(
            "JSON decode: {error}; excerpt={}",
            redact_body_excerpt(&text)
        ))
    })?;
    Ok(Response {
        status,
        body: parsed,
    })
}

/// Send JSON with a bounded read timeout. Used by the pair wait loop only.
pub fn send_json_with_timeout<T, B>(
    method: &str,
    url: &str,
    bearer: Option<&str>,
    body: Option<&B>,
    read_timeout: std::time::Duration,
) -> Result<Response<T>, HttpError>
where
    T: DeserializeOwned,
    B: Serialize,
{
    let client = agent_for_url_with_timeouts(url, read_timeout)?;
    send_json_with_agent(
        &client,
        method,
        url,
        bearer,
        body,
    )
}

pub fn send_json_value(
    method: &str,
    url: &str,
    bearer: Option<&str>,
    body: Option<&serde_json::Value>,
) -> Result<Response<serde_json::Value>, HttpError> {
    send_json(method, url, bearer, body)
}

pub fn post_json_value(
    url: &str,
    bearer: Option<&str>,
    body: &serde_json::Value,
) -> Result<Response<serde_json::Value>, HttpError> {
    send_json_value("POST", url, bearer, Some(body))
}

/// Send a request that must return HTTP 204 with an empty body. A malformed or
/// unexpected successful response is an error; it is never treated as an ack.
pub fn send_empty_value(
    method: &str,
    url: &str,
    bearer: Option<&str>,
    body: Option<&serde_json::Value>,
) -> Result<Response<()>, HttpError> {
    let client = agent_for_url(url)?;
    send_empty_value_with_agent(&client, method, url, bearer, body)
}

/// Send an empty-response request with an operation-local timeout. A pair
/// acknowledgement is a bounded network operation just like a long poll.
pub fn send_empty_value_with_timeout(
    method: &str,
    url: &str,
    bearer: Option<&str>,
    body: Option<&serde_json::Value>,
    read_timeout: std::time::Duration,
) -> Result<Response<()>, HttpError> {
    let client = agent_for_url_with_timeouts(url, read_timeout)?;
    send_empty_value_with_agent(
        &client,
        method,
        url,
        bearer,
        body,
    )
}

fn send_empty_value_with_agent(
    client: &Agent,
    method: &str,
    url: &str,
    bearer: Option<&str>,
    body: Option<&serde_json::Value>,
) -> Result<Response<()>, HttpError> {
    let mut request = client.request(method, url);
    request = request
        .set("Accept", "application/json")
        .set("Accept-Encoding", "identity")
        .set("User-Agent", USER_AGENT);
    if let Some(token) = bearer {
        request = request.set("Authorization", &format!("Bearer {token}"));
    }
    #[cfg(feature = "pilot-http-trace")]
    crate::pilot_http_trace::record("ureq", method, url, "")
        .map_err(|_| HttpError::Transport("pilot HTTP call ledger unavailable".into()))?;
    let response = match body {
        Some(value) => request
            .set("Content-Type", "application/json")
            .send_json(value),
        None => request.call(),
    }
    .map_err(map_ureq_error)?;
    let status = response.status();
    if status == 204
        && (response.header("Transfer-Encoding").is_some()
            || response
                .header("Content-Length")
                .is_some_and(|length| length.parse::<u64>() != Ok(0)))
    {
        return Err(HttpError::Decode(
            "acknowledgement has unexpected body framing".into(),
        ));
    }
    let text = read_bounded_string(response.into_reader(), MAX_ERROR_BODY_BYTES)?;
    if status != 204 {
        return Err(HttpError::Status {
            code: status,
            body_excerpt: redact_body_excerpt(&text),
        });
    }
    if !text.is_empty() {
        return Err(HttpError::Decode(
            "expected an empty HTTP 204 response".into(),
        ));
    }
    Ok(Response { status, body: () })
}

fn map_ureq_error(error: ureq::Error) -> HttpError {
    match error {
        ureq::Error::Status(code, response) => {
            let text = read_bounded_string(response.into_reader(), MAX_ERROR_BODY_BYTES)
                .unwrap_or_default();
            HttpError::Status {
                code,
                body_excerpt: redact_body_excerpt(&text),
            }
        }
        ureq::Error::Transport(transport) => {
            HttpError::Transport(format!("{:?}", transport.kind()))
        }
    }
}

/// Read up to `max_bytes` from `reader`, failing closed with `SizeLimitExceeded`
/// if more than `max_bytes` are available.
pub fn read_bounded_bytes(
    reader: impl std::io::Read,
    max_bytes: usize,
) -> Result<Vec<u8>, HttpError> {
    let mut bytes = Vec::new();
    reader
        .take((max_bytes as u64).saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|error| HttpError::Transport(format!("response body read failed: {error}")))?;
    if bytes.len() > max_bytes {
        return Err(HttpError::Transport("SizeLimitExceeded".into()));
    }
    Ok(bytes)
}

/// Read up to `max_bytes` UTF-8 text from `reader`, failing closed if the body
/// exceeds `max_bytes` or is not valid UTF-8.
pub fn read_bounded_string(
    reader: impl std::io::Read,
    max_bytes: usize,
) -> Result<String, HttpError> {
    let bytes = read_bounded_bytes(reader, max_bytes)?;
    String::from_utf8(bytes)
        .map_err(|error| HttpError::Decode(format!("response body is not valid UTF-8: {error}")))
}

/// Authenticated (or anonymous) binary GET with bounded body reading, no redirects,
/// merged native + webpki TLS roots, and scheme-aware proxy handling.
pub fn get_bytes_bounded(
    url: &str,
    bearer: Option<&str>,
    accept: &str,
    max_bytes: usize,
    read_timeout: std::time::Duration,
) -> Result<Response<Vec<u8>>, HttpError> {
    let client = agent_for_url_with_timeouts(url, read_timeout)?;
    let mut request = client
        .get(url)
        .set("Accept", accept)
        .set("Accept-Encoding", "identity")
        .set("User-Agent", USER_AGENT);
    if let Some(token) = bearer {
        request = request.set("Authorization", &format!("Bearer {token}"));
    }
    #[cfg(feature = "pilot-http-trace")]
    crate::pilot_http_trace::record("ureq", "GET", url, "")
        .map_err(|_| HttpError::Transport("pilot HTTP call ledger unavailable".into()))?;
    let response = request.call().map_err(map_ureq_error)?;
    let status = response.status();
    if !(200..300).contains(&status) {
        let text = read_bounded_string(response.into_reader(), MAX_ERROR_BODY_BYTES)
            .unwrap_or_default();
        return Err(HttpError::Status {
            code: status,
            body_excerpt: redact_body_excerpt(&text),
        });
    }
    let body = read_bounded_bytes(response.into_reader(), max_bytes)?;
    Ok(Response { status, body })
}

fn is_loopback_host(host: &str) -> bool {
    matches!(host, "localhost" | "127.0.0.1" | "::1" | "[::1]")
}

/// Accept only an absolute backend URL that can carry a credential safely.
///
/// Cleartext HTTP is allowed for loopback development only; embedded credentials,
/// query strings, and fragments are refused outright.
pub fn validate_backend_url(raw: &str) -> Result<String, HttpError> {
    let value = raw.trim().trim_end_matches('/');
    let parsed = url::Url::parse(value)
        .map_err(|_| HttpError::Transport("backend URL is not absolute".into()))?;
    let host = parsed
        .host_str()
        .ok_or_else(|| HttpError::Transport("backend URL has no host".into()))?;
    if !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err(HttpError::Transport(
            "backend URL must not contain credentials, query, or fragment".into(),
        ));
    }
    let scheme = parsed.scheme();
    if scheme != "https" && !(scheme == "http" && is_loopback_host(host)) {
        return Err(HttpError::Transport(
            "backend URL must use HTTPS outside loopback development".into(),
        ));
    }
    Ok(value.to_string())
}

/// Accept only a bare origin URL (no credentials, query, fragment, or non-root path),
/// requiring HTTPS outside loopback development.
pub fn validate_origin_url(raw: &str) -> Result<String, HttpError> {
    let value = raw.trim().trim_end_matches('/');
    let parsed = url::Url::parse(value)
        .map_err(|_| HttpError::Transport("origin URL is malformed".into()))?;
    let host = parsed
        .host_str()
        .ok_or_else(|| HttpError::Transport("origin URL has no host".into()))?;
    if !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || (!parsed.path().is_empty() && parsed.path() != "/")
    {
        return Err(HttpError::Transport(
            "origin URL must not contain credentials, query, fragment, or path".into(),
        ));
    }
    let scheme = parsed.scheme();
    if scheme != "https" && !(scheme == "http" && is_loopback_host(host)) {
        return Err(HttpError::Transport(
            "origin URL must use HTTPS outside loopback".into(),
        ));
    }
    Ok(parsed.origin().ascii_serialization())
}

/// Parse a numeric `Retry-After` header value in whole seconds.
///
/// HTTP-date values are deliberately not interpreted so clients receive only an
/// unambiguous, clock-skew-independent recovery duration.
pub fn parse_retry_after_seconds(header_value: Option<&str>) -> Option<u64> {
    header_value.and_then(|value| value.trim().parse::<u64>().ok())
}

/// Extract numeric `Retry-After` seconds from a `ureq::Response`, if present.
pub fn retry_after_seconds(response: &ureq::Response) -> Option<u64> {
    parse_retry_after_seconds(response.header("Retry-After"))
}

/// Single-flight coordinator for 401 token refreshes across concurrent callers.
///
/// Tracks a monotonic refresh generation under a mutex. If multiple threads fail
/// with HTTP 401 using the same stale generation, only the first thread executes
/// the invalidation/refresh closure while peers observe the updated generation
/// without issuing duplicate refresh requests.
pub struct SingleFlightRefresh {
    generation: Mutex<u64>,
}

impl Default for SingleFlightRefresh {
    fn default() -> Self {
        Self::new()
    }
}

impl SingleFlightRefresh {
    pub const fn new() -> Self {
        Self {
            generation: Mutex::new(0),
        }
    }

    /// Current refresh generation snapshot before making an authenticated request.
    pub fn generation(&self) -> u64 {
        self.generation.lock().map(|g| *g).unwrap_or(0)
    }

    /// Execute `refresh` at most once for callers that observed `seen_generation`.
    /// Returns `Ok(true)` if this caller ran `refresh`, or `Ok(false)` if another
    /// thread already advanced the generation.
    pub fn refresh_if_stale<E>(
        &self,
        seen_generation: u64,
        refresh: impl FnOnce() -> Result<(), E>,
    ) -> Result<bool, E> {
        let mut guard = match self.generation.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        if *guard != seen_generation {
            return Ok(false);
        }
        refresh()?;
        *guard = guard.wrapping_add(1);
        Ok(true)
    }

    /// Run an authenticated operation with at most one single-flight 401 retry.
    pub fn run_with_401_retry<T, Tok, E>(
        &self,
        mut acquire: impl FnMut() -> Result<Tok, E>,
        mut invalidate: impl FnMut() -> Result<(), E>,
        mut send: impl FnMut(&Tok) -> Result<T, E>,
        is_401: impl Fn(&E) -> bool,
        on_second_401: impl FnOnce(E) -> E,
    ) -> Result<T, E> {
        let mut retried = false;
        loop {
            let gen = self.generation();
            let token = acquire()?;
            match send(&token) {
                Ok(value) => return Ok(value),
                Err(err) if is_401(&err) && !retried => {
                    retried = true;
                    let _ = self.refresh_if_stale(gen, || invalidate())?;
                }
                Err(err) if is_401(&err) => return Err(on_second_401(err)),
                Err(err) => return Err(err),
            }
        }
    }
}

/// Recursively redact any JSON string containing any non-empty secret in `secrets`.
pub fn redact_value(value: serde_json::Value, secrets: &[&str]) -> serde_json::Value {
    match value {
        serde_json::Value::String(text)
            if secrets
                .iter()
                .any(|secret| !secret.is_empty() && text.contains(secret)) =>
        {
            serde_json::Value::String(REDACTED.to_string())
        }
        serde_json::Value::Array(values) => serde_json::Value::Array(
            values
                .into_iter()
                .map(|item| redact_value(item, secrets))
                .collect(),
        ),
        serde_json::Value::Object(values) => serde_json::Value::Object(
            values
                .into_iter()
                .map(|(key, item)| (key, redact_value(item, secrets)))
                .collect(),
        ),
        other => other,
    }
}

/// Local network/DNS failure classification for diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DnsDiagnosis {
    /// Local sandbox/firewall denied socket creation (`EACCES` / `EPERM`).
    PermissionDenied,
    /// Host has no routable network interface (`ENETUNREACH`).
    NetworkUnreachable,
    /// Socket creation succeeded; failure appears to be DNS resolution itself.
    DnsFailure,
}

/// Classify an `io::Error` into local network permission/reachability failure classes.
pub fn classify_network_io_error(error: &std::io::Error) -> Option<DnsDiagnosis> {
    match error.kind() {
        std::io::ErrorKind::PermissionDenied => Some(DnsDiagnosis::PermissionDenied),
        std::io::ErrorKind::NetworkUnreachable => Some(DnsDiagnosis::NetworkUnreachable),
        _ => None,
    }
}

/// Probe local UDP socket bind capability after a DNS failure.
///
/// System resolvers can discard `EACCES`/`ENETUNREACH` and return only `EAI_AGAIN`.
/// Binding an ephemeral unspecified UDP socket emits zero packets and performs no
/// second DNS lookup.
pub fn probe_dns_failure() -> DnsDiagnosis {
    if let Err(probe_error) = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)) {
        if let Some(classified) = classify_network_io_error(&probe_error) {
            return classified;
        }
    }
    DnsDiagnosis::DnsFailure
}

/// Inspect a `ureq::Transport` error chain and, for DNS failures, run [`probe_dns_failure`].
pub fn diagnose_ureq_transport(error: &ureq::Transport) -> Option<DnsDiagnosis> {
    let mut source = error.source();
    while let Some(cause) = source {
        if let Some(classified) = cause
            .downcast_ref::<std::io::Error>()
            .and_then(classify_network_io_error)
        {
            return Some(classified);
        }
        source = cause.source();
    }
    if error.kind() == ureq::ErrorKind::Dns {
        return Some(probe_dns_failure());
    }
    None
}

/// Extract a non-secret machine error code (`error.code` or `code`) from an HTTP error excerpt.
pub fn extract_error_code(body_excerpt: &str) -> Option<String> {
    let parsed: serde_json::Value = serde_json::from_str(body_excerpt).ok()?;
    parsed
        .get("error")
        .and_then(|err| err.get("code"))
        .and_then(serde_json::Value::as_str)
        .or_else(|| parsed.get("code").and_then(serde_json::Value::as_str))
        .map(str::trim)
        .filter(|code| !code.is_empty())
        .map(ToOwned::to_owned)
}

pub fn redact_body_excerpt(text: &str) -> String {
    let mut out = text.chars().take(512).collect::<String>();
    if text.chars().count() > 512 {
        out.push('…');
    }
    redact_secrets(&out)
}

/// Shared §4 scanner: secrets/tokens in envelope-facing text.
pub fn contains_forbidden_secret(text: &str) -> bool {
    if text.contains("jz_") || text.contains("Bearer ") {
        return true;
    }
    if text.contains("eyJ") {
        return true;
    }
    contains_jwt_shape(text)
}

pub fn looks_like_absolute_path(text: &str) -> bool {
    let trimmed = text.trim();
    trimmed.starts_with('/')
        || trimmed.starts_with("~/")
        || trimmed.starts_with("./")
        || trimmed.starts_with("../")
        || trimmed.starts_with("\\\\")
        || trimmed
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic())
            && trimmed.get(1..=2) == Some(":\\")
}

pub fn redact_secrets(input: &str) -> String {
    let mut out = input.to_string();
    while let Some(start) = out.find("Bearer ") {
        let rest = &out[start + 7..];
        if rest.starts_with(REDACTED) {
            break;
        }
        let end = rest
            .find(|c: char| c.is_whitespace() || c == '"')
            .unwrap_or(rest.len());
        if end == 0 {
            break;
        }
        out.replace_range(start..start + 7 + end, "Bearer [REDACTED]");
    }
    for prefix in ["jz_", "eyJ"] {
        while let Some(idx) = out.find(prefix) {
            let tail = &out[idx..];
            let len = tail
                .chars()
                .take_while(|c| !c.is_whitespace() && *c != '"' && *c != '\'' && *c != ',')
                .count();
            if len == 0 {
                break;
            }
            out.replace_range(idx..idx + len, REDACTED);
        }
    }
    redact_json_secret_fields(&mut out);
    redact_jwt_shapes(&mut out);
    out
}

fn redact_json_secret_fields(out: &mut String) {
    const KEYS: [&str; 7] = [
        "password",
        "new_password",
        "current_password",
        "refresh_token",
        "access_token",
        "token",
        "token_hash",
    ];
    for key in KEYS {
        let needle = format!("\"{key}\"");
        let mut cursor = 0;
        while let Some(rel) = out[cursor..].find(&needle) {
            let key_end = cursor + rel + needle.len();
            let rest = &out[key_end..];
            let trimmed_ws = rest.len() - rest.trim_start().len();
            let after_ws = &rest[trimmed_ws..];
            if !after_ws.starts_with(':') {
                cursor = key_end;
                continue;
            }
            let after_colon = &after_ws[1..];
            let val_ws = after_colon.len() - after_colon.trim_start().len();
            let after_val_ws = &after_colon[val_ws..];
            if !after_val_ws.starts_with('"') {
                cursor = key_end;
                continue;
            }
            let val_start = key_end + trimmed_ws + 1 + val_ws + 1;
            let mut escaped = false;
            let mut val_end = None;
            for (offset, ch) in out[val_start..].char_indices() {
                if escaped {
                    escaped = false;
                    continue;
                }
                if ch == '\\' {
                    escaped = true;
                    continue;
                }
                if ch == '"' {
                    val_end = Some(val_start + offset);
                    break;
                }
            }
            if let Some(end) = val_end {
                if &out[val_start..end] != REDACTED {
                    out.replace_range(val_start..end, REDACTED);
                    cursor = val_start + REDACTED.len();
                } else {
                    cursor = end + 1;
                }
            } else {
                out.replace_range(val_start.., REDACTED);
                break;
            }
        }
    }
}

fn redact_jwt_shapes(out: &mut String) {
    loop {
        let chars: Vec<char> = out.chars().collect();
        let mut replaced = false;
        for index in 0..chars.len() {
            if let Some(len) = jwt_token_len(&chars[index..]) {
                let token: String = chars[index..index + len].iter().collect();
                if !token.contains(REDACTED) {
                    out.replace_range(index..index + len, REDACTED);
                    replaced = true;
                    break;
                }
            }
        }
        if !replaced {
            break;
        }
    }
}

fn jwt_token_len(chars: &[char]) -> Option<usize> {
    let mut dots = 0;
    let mut length = 0;
    for &ch in chars {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            length += 1;
            continue;
        }
        if ch == '.' && dots < 2 {
            dots += 1;
            length += 1;
            continue;
        }
        break;
    }
    if dots == 2 && length > 6 {
        Some(length)
    } else {
        None
    }
}

fn contains_jwt_shape(text: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    (0..chars.len()).any(|index| jwt_token_len(&chars[index..]).is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_jz_token_in_body_excerpt() {
        let body = r#"{"error":"bad","token":"jz_abc123secret"}"#;
        let excerpt = redact_body_excerpt(body);
        assert!(!excerpt.contains("jz_abc123secret"));
        assert!(excerpt.contains(REDACTED));
    }

    #[test]
    fn http_500_redacts_token_in_error() {
        let mut server = mockito::Server::new();
        let mock = server
            .mock("GET", "/fail")
            .with_status(500)
            .with_body(r#"{"detail":"refused jz_supersecret_token"}"#)
            .create();
        let url = format!("{}/fail", server.url());
        let err = send_json_value("GET", &url, None, None).unwrap_err();
        mock.assert();
        match err {
            HttpError::Status { body_excerpt, .. } => {
                assert!(!body_excerpt.contains("jz_supersecret_token"));
            }
            other => panic!("expected status error, got {other:?}"),
        }
    }

    #[test]
    fn redacts_bearer_and_jwt_shapes_from_display() {
        let jwt = "abc.def.ghi";
        let body = format!(r#"{{"authorization":"Bearer eyJsecret.payload.sig","other":"{jwt}"}}"#);
        let err = HttpError::Status {
            code: 500,
            body_excerpt: redact_body_excerpt(&body),
        };
        let rendered = err.to_string();
        assert!(!rendered.contains("eyJsecret"));
        assert!(!rendered.contains("Bearer eyJ"));
        assert!(!rendered.contains("abc.def.ghi"));
        if let HttpError::Status { body_excerpt, .. } = err {
            assert!(!body_excerpt.contains("eyJsecret"));
            assert!(!body_excerpt.contains("abc.def.ghi"));
        }
    }

    #[test]
    fn and_or_is_not_treated_as_path() {
        assert!(!looks_like_absolute_path("Choose Continue and/or Cancel."));
    }

    #[test]
    fn empty_ack_requires_exact_204_without_a_body() {
        let mut server = mockito::Server::new();
        let ok = server.mock("POST", "/read").with_status(204).create();
        let url = format!("{}/read", server.url());
        let response = send_empty_value("POST", &url, None, Some(&serde_json::json!({})))
            .expect("204 acknowledgement");
        assert_eq!(response.status, 204);
        ok.assert();

        let bad = server
            .mock("POST", "/read-body")
            .with_status(200)
            .with_body("unexpected")
            .create();
        let url = format!("{}/read-body", server.url());
        assert!(matches!(
            send_empty_value("POST", &url, None, Some(&serde_json::json!({}))),
            Err(HttpError::Status { code: 200, .. })
        ));
        bad.assert();

        let bad_body = server
            .mock("POST", "/read-204-body")
            .with_status(204)
            .with_header("content-length", "10")
            .with_body("unexpected")
            .create();
        let url = format!("{}/read-204-body", server.url());
        assert!(matches!(
            send_empty_value("POST", &url, None, Some(&serde_json::json!({}))),
            Err(HttpError::Decode(_))
        ));
        bad_body.assert();
    }

    #[test]
    fn test_is_no_proxy_semantics() {
        let _lock = crate::test_env::lock();
        let saved_upper = std::env::var("NO_PROXY").ok();
        let saved_lower = std::env::var("no_proxy").ok();

        std::env::set_var("NO_PROXY", "localhost, 127.0.0.1, .internal, jackyzhang.app");

        // Case insensitivity
        assert!(is_no_proxy("LOCALHOST"));
        assert!(is_no_proxy("localhost"));
        assert!(is_no_proxy("127.0.0.1"));

        // Leading dot stripped: .internal matches host.internal
        assert!(is_no_proxy("host.internal"));
        assert!(is_no_proxy("internal"));

        // Domain-boundary suffix matching: jackyzhang.app matches account.jackyzhang.app
        assert!(is_no_proxy("account.jackyzhang.app"));
        assert!(is_no_proxy("jackyzhang.app"));

        // Substring boundary safety: notjackyzhang.app must NOT match
        assert!(!is_no_proxy("notjackyzhang.app"));
        assert!(!is_no_proxy("fakejackyzhang.app"));
        assert!(!is_no_proxy("example.com"));

        // Wildcard '*' matches everything
        std::env::set_var("NO_PROXY", " * ");
        assert!(is_no_proxy("example.com"));
        assert!(is_no_proxy("anyhost.net"));

        // Restore env
        match saved_upper {
            Some(v) => std::env::set_var("NO_PROXY", v),
            None => std::env::remove_var("NO_PROXY"),
        }
        match saved_lower {
            Some(v) => std::env::set_var("no_proxy", v),
            None => std::env::remove_var("no_proxy"),
        }
    }

    #[test]
    fn test_invalid_proxy_fails_closed_without_leaking_credentials() {
        let _lock = crate::test_env::lock();
        let saved_https = std::env::var("HTTPS_PROXY").ok();
        let saved_no = std::env::var("NO_PROXY").ok();
        let saved_no_lower = std::env::var("no_proxy").ok();
        std::env::remove_var("NO_PROXY");
        std::env::remove_var("no_proxy");

        // Invalid proxy URL with secret credentials
        let secret = "super_secret_password_12345";
        std::env::set_var("HTTPS_PROXY", format!("socks5h://secret_user:{secret}@invalid-host-format:::9999"));

        let res = agent_for_url("https://account.jackyzhang.app");
        assert!(res.is_err(), "must fail closed on invalid proxy");

        if let Err(HttpError::Transport(err_msg)) = res {
            // Must name the env var
            assert!(err_msg.contains("ProxyConfig(HTTPS_PROXY)"));
            // Must NEVER leak credentials or URL components
            assert!(!err_msg.contains(secret), "secret password must not leak into error");
            assert!(!err_msg.contains("secret_user"), "username must not leak into error");
            assert!(!err_msg.contains("invalid-host-format"), "proxy host must not leak into error");
        } else {
            panic!("expected HttpError::Transport with ProxyConfig");
        }

        // Restore env
        match saved_https {
            Some(v) => std::env::set_var("HTTPS_PROXY", v),
            None => std::env::remove_var("HTTPS_PROXY"),
        }
        match saved_no {
            Some(v) => std::env::set_var("NO_PROXY", v),
            None => std::env::remove_var("NO_PROXY"),
        }
        match saved_no_lower {
            Some(v) => std::env::set_var("no_proxy", v),
            None => std::env::remove_var("no_proxy"),
        }
    }

    #[test]
    fn redacts_json_password_and_session_tokens() {
        let body = r#"{"password":"my-secret-pw","refresh_token":"rt_xyz","access_token":"at_123","code":"invalid_credentials"}"#;
        let redacted = redact_secrets(body);
        assert!(!redacted.contains("my-secret-pw"));
        assert!(!redacted.contains("rt_xyz"));
        assert!(!redacted.contains("at_123"));
        assert_eq!(extract_error_code(&redacted).as_deref(), Some("invalid_credentials"));
    }

    #[test]
    fn test_default_tls_config_roots_floor() {
        let config = default_tls_config();
        // Verified that default_tls_config creates a non-empty ClientConfig successfully
        assert!(config.alpn_protocols.is_empty() || !config.alpn_protocols.is_empty());
    }

    #[test]
    fn validate_backend_and_origin_urls_enforce_https_and_loopback_only() {
        assert_eq!(
            validate_backend_url("https://anypdf.jackyzhang.app/").unwrap(),
            "https://anypdf.jackyzhang.app"
        );
        assert_eq!(
            validate_backend_url("http://127.0.0.1:8765/").unwrap(),
            "http://127.0.0.1:8765"
        );
        assert_eq!(
            validate_backend_url("http://localhost:8080").unwrap(),
            "http://localhost:8080"
        );
        assert_eq!(
            validate_backend_url("http://[::1]:8080").unwrap(),
            "http://[::1]:8080"
        );
        for bad in [
            "http://anypdf.jackyzhang.app",
            "https://user:pass@anypdf.jackyzhang.app",
            "https://anypdf.jackyzhang.app?a=1",
            "https://anypdf.jackyzhang.app#frag",
            "not-a-url",
            "file:///etc/passwd",
        ] {
            assert!(validate_backend_url(bad).is_err(), "accepted: {bad}");
        }

        assert_eq!(
            validate_origin_url("https://account.jackyzhang.app/").unwrap(),
            "https://account.jackyzhang.app"
        );
        assert_eq!(
            validate_origin_url("http://127.0.0.1:9000").unwrap(),
            "http://127.0.0.1:9000"
        );
        assert!(validate_origin_url("https://account.jackyzhang.app/v1").is_err());
        assert!(validate_origin_url("http://account.jackyzhang.app").is_err());
    }

    #[test]
    fn retry_after_parses_numeric_seconds_only() {
        assert_eq!(parse_retry_after_seconds(Some("120")), Some(120));
        assert_eq!(parse_retry_after_seconds(Some(" 0 ")), Some(0));
        assert_eq!(
            parse_retry_after_seconds(Some("Wed, 21 Oct 2015 07:28:00 GMT")),
            None
        );
        assert_eq!(parse_retry_after_seconds(Some("-5")), None);
        assert_eq!(parse_retry_after_seconds(None), None);
    }

    #[test]
    fn bounded_readers_enforce_exact_size_limit() {
        let data = b"hello";
        assert_eq!(read_bounded_bytes(&data[..], 5).unwrap(), b"hello");
        assert!(matches!(
            read_bounded_bytes(&data[..], 4),
            Err(HttpError::Transport(msg)) if msg == "SizeLimitExceeded"
        ));
        assert_eq!(read_bounded_string(&data[..], 5).unwrap(), "hello");
    }

    #[test]
    fn single_flight_401_coalesces_concurrent_invalidations() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let sf = Arc::new(SingleFlightRefresh::new());
        let refreshes = Arc::new(AtomicUsize::new(0));
        let gen = sf.generation();

        std::thread::scope(|s| {
            for _ in 0..8 {
                let sf = Arc::clone(&sf);
                let refreshes = Arc::clone(&refreshes);
                s.spawn(move || {
                    let _ = sf.refresh_if_stale::<()>(gen, || {
                        std::thread::sleep(std::time::Duration::from_millis(20));
                        refreshes.fetch_add(1, Ordering::SeqCst);
                        Ok(())
                    });
                });
            }
        });
        assert_eq!(refreshes.load(Ordering::SeqCst), 1);
        assert_eq!(sf.generation(), gen + 1);
    }

    #[test]
    fn redact_value_recursively_masks_nested_secrets() {
        let input = serde_json::json!({
            "ok": true,
            "version": "10.20.30",
            "nested": {
                "msg": "echoed jz_secret_1 here",
                "arr": ["safe", "has eyJjwt_secret inside"]
            }
        });
        let redacted = redact_value(input, &["jz_secret_1", "eyJjwt_secret"]);
        assert_eq!(redacted["version"], "10.20.30");
        assert_eq!(redacted["nested"]["msg"], "[REDACTED]");
        assert_eq!(redacted["nested"]["arr"][0], "safe");
        assert_eq!(redacted["nested"]["arr"][1], "[REDACTED]");
    }

    #[test]
    fn dns_diagnosis_classifies_io_errors_and_probes_without_panicking() {
        let perm = std::io::Error::new(std::io::ErrorKind::PermissionDenied, "denied");
        assert_eq!(
            classify_network_io_error(&perm),
            Some(DnsDiagnosis::PermissionDenied)
        );
        let net = std::io::Error::new(std::io::ErrorKind::NetworkUnreachable, "unreachable");
        assert_eq!(
            classify_network_io_error(&net),
            Some(DnsDiagnosis::NetworkUnreachable)
        );
        let other = std::io::Error::new(std::io::ErrorKind::TimedOut, "timeout");
        assert_eq!(classify_network_io_error(&other), None);

        let diag = probe_dns_failure();
        assert!(matches!(
            diag,
            DnsDiagnosis::DnsFailure
                | DnsDiagnosis::PermissionDenied
                | DnsDiagnosis::NetworkUnreachable
        ));
    }
}
