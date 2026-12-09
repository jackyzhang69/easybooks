//! Verified download of one release asset into a directory the caller has
//! already placed under the install root.
//!
//! Integrity comes only from the caller's pinned `sha256` and `size`; the
//! transport (TLS, a redirect, a local mirror) is never trusted. The bytes are
//! streamed to a staging file that is created exclusively next to the target,
//! hashed while they arrive, and renamed into place only when length and digest
//! both match. A staging file never survives a failure.
//!
//! HTTP transport uses merged Mozilla `webpki-roots` + platform native TLS
//! certificates, scheme-aware proxy resolution (`HTTPS_PROXY`/`HTTP_PROXY`/
//! `ALL_PROXY` + `NO_PROXY`, failing closed on malformed proxy URLs without
//! echoing credentials), and bounded stream reads — consistent with
//! `jz_plugin_common::http`.
//!
//! Failure classes are typed so the caller can tell a transient outage (retry,
//! already done here within [`FetchPolicy`]) from a damaged or substituted
//! asset (never retried, never installed).

use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use ureq::rustls::{ClientConfig, RootCertStore};
use ureq::{Agent, AgentBuilder};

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

/// Unified TLS client configuration merging `webpki-roots` with platform native roots.
pub fn default_tls_config() -> Arc<ClientConfig> {
    DEFAULT_TLS_CONFIG.clone()
}

/// Check if `host` matches `NO_PROXY` / `no_proxy` rules (curl/reqwest semantics).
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
        if host_lower == entry || host_lower.ends_with(&format!(".{entry}")) {
            return true;
        }
    }
    false
}

fn resolve_proxy_for_scheme(scheme: &str) -> Option<(&'static str, String)> {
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

/// Configure a `ureq::AgentBuilder` with unified TLS and scheme-aware proxy rules.
/// Fails closed on an invalid proxy URL, naming only the environment variable.
pub(crate) fn configure_agent_for_url(
    mut builder: AgentBuilder,
    url: &str,
) -> Result<AgentBuilder, FetchError> {
    builder = builder.tls_config(default_tls_config());
    let Ok(parsed) = url::Url::parse(url) else {
        return Ok(builder);
    };
    let host = parsed.host_str().unwrap_or_default();
    if is_no_proxy(host) {
        return Ok(builder);
    }
    if let Some((env_key, proxy_url)) = resolve_proxy_for_scheme(parsed.scheme()) {
        match ureq::Proxy::new(&proxy_url) {
            Ok(proxy) => builder = builder.proxy(proxy),
            Err(_) => {
                return Err(FetchError::Unavailable(format!("ProxyConfig({env_key})")));
            }
        }
    }
    Ok(builder)
}

/// Build an HTTP agent for a release download URL (follows release CDN redirects,
/// bounded by `timeout`, with unified TLS + proxy support).
pub(crate) fn agent_for_download(url: &str, timeout: Duration) -> Result<Agent, FetchError> {
    let builder = AgentBuilder::new()
        .timeout(timeout)
        .timeout_connect(Duration::from_secs(10).min(timeout))
        .user_agent("jz-plugin-bootstrap");
    configure_agent_for_url(builder, url).map(|b| b.build())
}

/// Build an HTTP agent that never follows redirects (for catalog checks).
pub(crate) fn agent_for_url_no_redirects(url: &str, timeout: Duration) -> Result<Agent, FetchError> {
    let builder = AgentBuilder::new()
        .timeout(timeout)
        .redirects(0)
        .user_agent("jz-plugin-lifecycle");
    configure_agent_for_url(builder, url).map(|b| b.build())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchError {
    /// The server could not be reached or answered with a status that does
    /// not name a damaged asset (outage, 404, 5xx). Retried inside the policy
    /// when transient.
    Unavailable(String),
    /// The body ended before the pinned size. Retried inside the policy.
    Truncated,
    /// More bytes than pinned, or a conflicting `Content-Length`.
    SizeMismatch,
    /// Full length but the digest differs from the pinned `sha256`.
    ChecksumMismatch,
    /// The staging area is unusable (not a real directory, target exists,
    /// write failure).
    Local(String),
}

impl fmt::Display for FetchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FetchError::Unavailable(detail) => write!(f, "release asset unavailable ({detail})"),
            FetchError::Truncated => f.write_str("release asset download was cut short"),
            FetchError::SizeMismatch => {
                f.write_str("release asset size does not match the manifest")
            }
            FetchError::ChecksumMismatch => {
                f.write_str("release asset checksum does not match the manifest")
            }
            FetchError::Local(detail) => write!(f, "download staging failed ({detail})"),
        }
    }
}

impl std::error::Error for FetchError {}

/// An attempt's failure and whether another attempt can help.
struct Failure {
    error: FetchError,
    transient: bool,
}

impl From<FetchError> for Failure {
    fn from(error: FetchError) -> Self {
        let transient = matches!(error, FetchError::Truncated);
        Failure { error, transient }
    }
}

/// Bounds for one download: an overall deadline across attempts, and the
/// pause before each retry (so `len()` retries means `len() + 1` attempts).
#[derive(Debug, Clone)]
pub struct FetchPolicy {
    pub total_timeout: Duration,
    pub retry_delays: Vec<Duration>,
}

impl Default for FetchPolicy {
    fn default() -> Self {
        FetchPolicy {
            total_timeout: Duration::from_secs(300),
            retry_delays: vec![
                Duration::from_secs(1),
                Duration::from_secs(3),
                Duration::from_secs(8),
            ],
        }
    }
}

/// Download `url` to `target`, which must not exist and whose parent must be a
/// real directory (never a link). Returns once the verified file is in place
/// with mode 0755 on Unix.
pub fn download_verified(
    url: &str,
    target: &Path,
    sha256: &str,
    size: u64,
    policy: &FetchPolicy,
) -> Result<(), FetchError> {
    let deadline = Instant::now() + policy.total_timeout;
    let mut delays = policy.retry_delays.iter().copied();
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(FetchError::Unavailable("download deadline reached".into()));
        }
        let Failure { error, transient } = match attempt(url, target, sha256, size, remaining) {
            Ok(()) => return Ok(()),
            Err(failure) => failure,
        };
        if !transient {
            return Err(error);
        }
        match delays.next() {
            Some(delay) if deadline.saturating_duration_since(Instant::now()) > delay => {
                std::thread::sleep(delay);
            }
            _ => return Err(error),
        }
    }
}

fn local(context: &str, error: &io::Error) -> Failure {
    FetchError::Local(format!("{context}: {error}")).into()
}

fn attempt(
    url: &str,
    target: &Path,
    sha256: &str,
    size: u64,
    timeout: Duration,
) -> Result<(), Failure> {
    let parent = target
        .parent()
        .ok_or_else(|| Failure::from(FetchError::Local("target has no parent".into())))?;
    match fs::symlink_metadata(parent) {
        Ok(meta) if meta.is_dir() && !crate::install::is_link(&meta) => {}
        _ => {
            return Err(
                FetchError::Local("staging directory is not a real directory".into()).into(),
            )
        }
    }
    match fs::symlink_metadata(target) {
        Ok(_) => return Err(FetchError::Local("target already exists".into()).into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(local("checking the target", &error)),
    }
    let name = target
        .file_name()
        .and_then(|value| value.to_str())
        .ok_or_else(|| Failure::from(FetchError::Local("target name is not usable".into())))?;
    let staging = parent.join(format!(".{name}.{}.part", std::process::id()));
    match fs::remove_file(&staging) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(local("clearing a stale staging file", &error)),
    }
    let result = stream_to(&staging, url, sha256, size, timeout).and_then(|()| {
        fs::rename(&staging, target).map_err(|error| local("committing the download", &error))
    });
    if result.is_err() {
        let _ = fs::remove_file(&staging);
    }
    result
}

fn stream_to(
    staging: &Path,
    url: &str,
    sha256: &str,
    size: u64,
    timeout: Duration,
) -> Result<(), Failure> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut output = options
        .open(staging)
        .map_err(|error| local("creating the staging file", &error))?;

    let agent = agent_for_download(url, timeout).map_err(|error| Failure {
        error,
        transient: false,
    })?;
    let response = match agent
        .get(url)
        .set("Accept", "application/octet-stream")
        .call()
    {
        Ok(response) => response,
        Err(ureq::Error::Status(code, _)) => {
            return Err(Failure {
                error: FetchError::Unavailable(format!("http {code}")),
                transient: matches!(code, 408 | 425 | 429 | 500..=599),
            });
        }
        Err(_) => {
            return Err(Failure {
                error: FetchError::Unavailable("connection failed".into()),
                transient: true,
            })
        }
    };
    if response
        .header("Content-Length")
        .and_then(|value| value.parse::<u64>().ok())
        .is_some_and(|value| value != size)
    {
        return Err(FetchError::SizeMismatch.into());
    }
    // Bounded stream reader: read at most `size + 1` bytes so an oversized body
    // is detected deterministically without unbounded disk/memory growth.
    let mut reader = response.into_reader().take(size.saturating_add(1));
    let mut hash = Sha256::new();
    let mut total = 0_u64;
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let count = match reader.read(&mut buffer) {
            Ok(count) => count,
            Err(_) => return Err(FetchError::Truncated.into()),
        };
        if count == 0 {
            break;
        }
        total += count as u64;
        if total > size {
            return Err(FetchError::SizeMismatch.into());
        }
        hash.update(&buffer[..count]);
        output
            .write_all(&buffer[..count])
            .map_err(|error| local("writing the download", &error))?;
    }
    if total < size {
        return Err(FetchError::Truncated.into());
    }
    if format!("{:x}", hash.finalize()) != sha256.to_ascii_lowercase() {
        return Err(FetchError::ChecksumMismatch.into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(staging, fs::Permissions::from_mode(0o755))
            .map_err(|error| local("setting permissions", &error))?;
    }
    output
        .sync_all()
        .map_err(|error| local("syncing the download", &error))?;
    Ok(())
}
