//! Device proof (`contracts/device-proof-v1.md`): one ECDSA P-256 key per
//! computer, kept only in the OS credential store, proves possession on every
//! request of a device-proof audience (OAuth DPoP, RFC 9449; thumbprint RFC 7638).
//!
//! * There is no file fallback. When the OS store is unavailable every call
//!   returns [`DeviceProofError::KeyUnavailable`] (`device_key_unavailable`)
//!   and the protected command must stop.
//! * The key store is a trait only so tests can inject memory; the memory store
//!   exists only in `cfg(test)` and the injecting constructor is crate-private,
//!   so no release code path can select it.
//! * A copied binary, `jz_` token, fingerprint or JWT is useless without this
//!   key; a user who deliberately exports their own key from the keychain can
//!   still move it. Hardware-bound keys are out of scope.

// With the test-key feature the OS store is deliberately unreachable.
#![cfg_attr(feature = "device-proof-test-key", allow(dead_code))]

use crate::auth::{self, AuthError};
use crate::http::{self, HttpError};
use crate::identity::PluginIdentity;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use p256::ecdsa::signature::Signer as _;
use p256::ecdsa::{Signature, SigningKey};
use p256::pkcs8::{DecodePrivateKey, EncodePrivateKey};
use rand_core::{OsRng, RngCore};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fmt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use thiserror::Error;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_EXCHANGED_TOKEN_TTL: f64 = 300.0;
const BIND_SCHEMA: &str = "jz.device-key-bind-v1";

#[derive(Debug, Error)]
pub enum DeviceProofError {
    /// `device_key_unavailable`: the OS credential store cannot hold or return
    /// the device key. Protected commands must stop; nothing falls back to a file.
    #[error("device_key_unavailable: {0}")]
    KeyUnavailable(String),
    #[error("not connected — no durable user credential in the canonical slot")]
    NotConnected,
    /// accountd answered with a non-2xx status; `code` is its stable error code
    /// (for example `device_limit_reached`, `device_unapproved`).
    #[error("accountd refused ({status} {code})")]
    Refused { status: u16, code: String },
    #[error("{0}")]
    Http(HttpError),
    #[error("exchange response is malformed or not bound to this computer's key")]
    Malformed,
    #[error("exchanged JWT audience does not match product identity")]
    WrongAudience,
    /// The key is not an approved seat yet; call [`bind`] first.
    #[error("this computer is not approved for the account")]
    Unapproved,
}

impl DeviceProofError {
    /// Stable machine-readable code for CLI envelopes.
    pub fn code(&self) -> &str {
        match self {
            Self::KeyUnavailable(_) => "device_key_unavailable",
            Self::NotConnected => "not_connected",
            Self::Refused { code, .. } => code,
            Self::Http(_) => "network_error",
            Self::Malformed => "malformed_response",
            Self::WrongAudience => "wrong_audience",
            Self::Unapproved => "device_unapproved",
        }
    }
}

/// accountd's stable `error.code`. The body excerpt is length-capped by the
/// shared redactor, so a long envelope may not be valid JSON any more; fall back
/// to reading the first `"code":"…"` (it is the first member of `error`).
fn error_code(body_excerpt: &str) -> Option<String> {
    if let Some(code) = serde_json::from_str::<Value>(body_excerpt)
        .ok()
        .and_then(|body| {
            body.pointer("/error/code")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .filter(|code| {
            !code.is_empty()
                && code
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        })
    {
        return Some(code);
    }
    let after = body_excerpt.split(r#""code":""#).nth(1)?;
    let code: String = after
        .chars()
        .take_while(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '_')
        .collect();
    (!code.is_empty() && after[code.len()..].starts_with('"')).then_some(code)
}

/// Map a device-proof failure onto the shared [`AuthError`] for helpers (feedback,
/// signals) whose error type predates device proof. The stable code survives in
/// the synthesized status body so callers can still show it.
pub fn into_auth_error(error: DeviceProofError) -> AuthError {
    match error {
        DeviceProofError::NotConnected => AuthError::NotConnected,
        DeviceProofError::WrongAudience => AuthError::WrongAudience,
        DeviceProofError::Malformed => AuthError::Malformed,
        DeviceProofError::Refused {
            status: 401,
            ref code,
        } if code == "invalid_token" => AuthError::Unauthorized,
        DeviceProofError::Refused { status, code } => AuthError::Http(HttpError::Status {
            code: status,
            body_excerpt: format!(r#"{{"error":{{"code":"{code}"}}}}"#),
        }),
        DeviceProofError::Unapproved => AuthError::Http(HttpError::Status {
            code: 403,
            body_excerpt: r#"{"error":{"code":"device_unapproved"}}"#.to_owned(),
        }),
        DeviceProofError::KeyUnavailable(_) => AuthError::Http(HttpError::Status {
            code: 503,
            body_excerpt: r#"{"error":{"code":"device_key_unavailable"}}"#.to_owned(),
        }),
        DeviceProofError::Http(error) => AuthError::Http(error),
    }
}

fn refusal(error: HttpError) -> DeviceProofError {
    match error {
        HttpError::Status { code, body_excerpt } => DeviceProofError::Refused {
            status: code,
            code: error_code(&body_excerpt).unwrap_or_else(|| "http_error".to_owned()),
        },
        other => DeviceProofError::Http(other),
    }
}

/// Where the PKCS#8 bytes of the device key live.
pub(crate) trait KeyStore {
    fn get(&self) -> Result<Option<Vec<u8>>, DeviceProofError>;
    fn set(&self, pkcs8: &[u8]) -> Result<(), DeviceProofError>;
}

/// macOS Keychain / Windows Credential Manager via `keyring`.
#[cfg(any(target_os = "macos", target_os = "windows"))]
struct OsKeyStore;

#[cfg(any(target_os = "macos", target_os = "windows"))]
const KEYRING_SERVICE: &str = "jz-device-key-v1";
#[cfg(any(target_os = "macos", target_os = "windows"))]
const KEYRING_ACCOUNT: &str = "machine";

#[cfg(any(target_os = "macos", target_os = "windows"))]
impl OsKeyStore {
    fn entry() -> Result<keyring::Entry, DeviceProofError> {
        keyring::Entry::new(KEYRING_SERVICE, KEYRING_ACCOUNT)
            .map_err(|error| DeviceProofError::KeyUnavailable(error.to_string()))
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
impl KeyStore for OsKeyStore {
    fn get(&self) -> Result<Option<Vec<u8>>, DeviceProofError> {
        match Self::entry()?.get_secret() {
            Ok(bytes) => Ok(Some(bytes)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(error) => Err(DeviceProofError::KeyUnavailable(error.to_string())),
        }
    }

    fn set(&self, pkcs8: &[u8]) -> Result<(), DeviceProofError> {
        Self::entry()?
            .set_secret(pkcs8)
            .map_err(|error| DeviceProofError::KeyUnavailable(error.to_string()))
    }
}

/// Every other platform has no OS store we trust (keyring would silently fall
/// back to an in-memory mock), so the key is simply unavailable.
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
struct OsKeyStore;

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
impl KeyStore for OsKeyStore {
    fn get(&self) -> Result<Option<Vec<u8>>, DeviceProofError> {
        Err(DeviceProofError::KeyUnavailable(
            "no supported OS credential store on this platform".to_owned(),
        ))
    }

    fn set(&self, _pkcs8: &[u8]) -> Result<(), DeviceProofError> {
        self.get().map(|_| ())
    }
}

/// The one machine key. `Debug` never prints key material.
pub struct DeviceKey {
    signing: SigningKey,
}

impl fmt::Debug for DeviceKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceKey")
            .field("jkt", &self.jkt())
            .finish()
    }
}

impl DeviceKey {
    /// Load the machine key from the OS credential store, creating it on first use.
    pub fn load_or_create() -> Result<Self, DeviceProofError> {
        // Test-only builds (feature `device-proof-test-key`, never enabled for a
        // release binary) take a deterministic in-memory key from the environment
        // and never touch the OS credential store.
        #[cfg(feature = "device-proof-test-key")]
        {
            test_support::key_from_env()
        }
        #[cfg(not(feature = "device-proof-test-key"))]
        {
            Self::load_or_create_in(&OsKeyStore)
        }
    }

    pub(crate) fn load_or_create_in(store: &dyn KeyStore) -> Result<Self, DeviceProofError> {
        if let Some(bytes) = store.get()? {
            return Self::from_pkcs8(&bytes);
        }
        let fresh = SigningKey::random(&mut OsRng);
        let der = fresh
            .to_pkcs8_der()
            .map_err(|error| DeviceProofError::KeyUnavailable(error.to_string()))?;
        store.set(der.as_bytes())?;
        // Read back: if another process created a key first, both use the stored one.
        match store.get()? {
            Some(bytes) => Self::from_pkcs8(&bytes),
            None => Err(DeviceProofError::KeyUnavailable(
                "the credential store did not return the key it was given".to_owned(),
            )),
        }
    }

    /// Replace the machine key in the OS credential store with a fresh P-256 key;
    /// the old key is discarded and cannot be recovered. Used when the account
    /// removed this computer (the server refuses the old key for good), so the
    /// computer must bind again as a new seat. Still no file fallback.
    pub fn rotate() -> Result<Self, DeviceProofError> {
        #[cfg(feature = "device-proof-test-key")]
        {
            test_support::rotated_key_from_env()
        }
        #[cfg(not(feature = "device-proof-test-key"))]
        {
            Self::rotate_in(&OsKeyStore)
        }
    }

    pub(crate) fn rotate_in(store: &dyn KeyStore) -> Result<Self, DeviceProofError> {
        let fresh = SigningKey::random(&mut OsRng);
        let der = fresh
            .to_pkcs8_der()
            .map_err(|error| DeviceProofError::KeyUnavailable(error.to_string()))?;
        store.set(der.as_bytes())?;
        // Read back so the returned key is exactly what the store holds.
        match store.get()? {
            Some(bytes) => Self::from_pkcs8(&bytes),
            None => Err(DeviceProofError::KeyUnavailable(
                "the credential store did not return the key it was given".to_owned(),
            )),
        }
    }

    fn from_pkcs8(bytes: &[u8]) -> Result<Self, DeviceProofError> {
        SigningKey::from_pkcs8_der(bytes)
            .map(|signing| Self { signing })
            .map_err(|_| {
                DeviceProofError::KeyUnavailable("stored device key is unreadable".to_owned())
            })
    }

    fn coordinates(&self) -> (String, String) {
        let point = self.signing.verifying_key().to_encoded_point(false);
        let x = point.x().expect("uncompressed point has x");
        let y = point.y().expect("uncompressed point has y");
        (URL_SAFE_NO_PAD.encode(x), URL_SAFE_NO_PAD.encode(y))
    }

    /// Public JWK (`kty`, `crv`, `x`, `y` only).
    pub fn public_jwk(&self) -> Value {
        let (x, y) = self.coordinates();
        json!({ "kty": "EC", "crv": "P-256", "x": x, "y": y })
    }

    /// RFC 7638 SHA-256 JWK thumbprint (`jkt`).
    pub fn jkt(&self) -> String {
        let (x, y) = self.coordinates();
        let canonical = format!(r#"{{"crv":"P-256","kty":"EC","x":"{x}","y":"{y}"}}"#);
        URL_SAFE_NO_PAD.encode(Sha256::digest(canonical.as_bytes()))
    }

    /// Build a DPoP proof JWT. `access_token` adds `ath` (required on resource
    /// requests, absent on the exchange). `jti` is a fresh random 128-bit value.
    pub fn proof(&self, htm: &str, htu: &str, access_token: Option<&str>) -> String {
        self.proof_at(htm, htu, access_token, unix_now(), &random_jti())
    }

    fn proof_at(
        &self,
        htm: &str,
        htu: &str,
        access_token: Option<&str>,
        iat: u64,
        jti: &str,
    ) -> String {
        let header = json!({ "typ": "dpop+jwt", "alg": "ES256", "jwk": self.public_jwk() });
        let mut claims = json!({ "htm": htm, "htu": htu, "iat": iat, "jti": jti });
        if let Some(token) = access_token {
            claims["ath"] = Value::String(URL_SAFE_NO_PAD.encode(Sha256::digest(token.as_bytes())));
        }
        let signing_input = format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(header.to_string()),
            URL_SAFE_NO_PAD.encode(claims.to_string())
        );
        // JOSE ES256 is the 64-byte R||S form, not ASN.1 DER.
        let signature: Signature = self.signing.sign(signing_input.as_bytes());
        format!(
            "{signing_input}.{}",
            URL_SAFE_NO_PAD.encode(signature.to_bytes())
        )
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

fn random_jti() -> String {
    let mut bytes = [0u8; 16];
    OsRng.fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

/// `htu` is the request URL without query and fragment.
pub fn htu_for_url(url: &str) -> String {
    url.split(['?', '#']).next().unwrap_or(url).to_owned()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceState {
    Bound,
    Unbound,
}

/// Result of [`exchange`]. For [`DeviceState::Unbound`] the JWT carries only
/// the `device:bind` scope and is accepted solely by the bind route.
#[derive(Clone)]
pub struct DeviceExchange {
    pub token: String,
    pub state: DeviceState,
}

impl fmt::Debug for DeviceExchange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceExchange")
            .field("token", &"[REDACTED]")
            .field("state", &self.state)
            .finish()
    }
}

fn decode_claims(token: &str) -> Option<Value> {
    let mut parts = token.split('.');
    let (_, payload, _, None) = (parts.next()?, parts.next()?, parts.next()?, parts.next()) else {
        return None;
    };
    serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload).ok()?).ok()
}

fn validate_exchanged_claims(
    token: &str,
    aud: &str,
    base: &str,
    jkt: &str,
) -> Result<(), DeviceProofError> {
    let claims = decode_claims(token).ok_or(DeviceProofError::Malformed)?;
    if claims.get("aud").and_then(Value::as_str) != Some(aud) {
        return Err(DeviceProofError::WrongAudience);
    }
    let issuer = claims.get("iss").and_then(Value::as_str);
    if issuer.map(|value| value.trim_end_matches('/')) != Some(base.trim_end_matches('/')) {
        return Err(DeviceProofError::Malformed);
    }
    if claims.pointer("/cnf/jkt").and_then(Value::as_str) != Some(jkt) {
        return Err(DeviceProofError::Malformed);
    }
    let lifetime = match (
        claims.get("iat").and_then(Value::as_f64),
        claims.get("exp").and_then(Value::as_f64),
    ) {
        (Some(iat), Some(exp)) => exp - iat,
        _ => return Err(DeviceProofError::Malformed),
    };
    if lifetime <= 0.0 || lifetime > MAX_EXCHANGED_TOKEN_TTL {
        return Err(DeviceProofError::Malformed);
    }
    Ok(())
}

fn agent() -> ureq::Agent {
    http::agent_with_timeouts(REQUEST_TIMEOUT)
}

/// Exchange the durable credential for a JWT bound to this computer's key. The
/// proof (no `ath`: the credential is the `jz_` token) goes in the `DPoP` header.
pub fn exchange(
    identity: &PluginIdentity,
    accountd_base: &str,
    key: &DeviceKey,
) -> Result<DeviceExchange, DeviceProofError> {
    let durable = auth::read_durable_token()
        .map_err(|_: AuthError| DeviceProofError::Malformed)?
        .ok_or(DeviceProofError::NotConnected)?;
    exchange_credential(identity, accountd_base, key, &durable)
}

/// Like [`exchange`] for an explicitly supplied login credential that has not
/// been saved yet (login validates it before writing the slot).
pub fn exchange_candidate(
    identity: &PluginIdentity,
    accountd_base: &str,
    key: &DeviceKey,
    candidate: &str,
) -> Result<DeviceExchange, DeviceProofError> {
    let candidate = candidate.trim();
    if candidate.is_empty() {
        return Err(DeviceProofError::NotConnected);
    }
    exchange_credential(identity, accountd_base, key, candidate)
}

fn exchange_credential(
    identity: &PluginIdentity,
    accountd_base: &str,
    key: &DeviceKey,
    durable: &str,
) -> Result<DeviceExchange, DeviceProofError> {
    let aud = identity.exchange_aud().ok_or(DeviceProofError::Malformed)?;
    let base = accountd_base.trim_end_matches('/');
    let url = format!("{base}/v1/token/exchange");
    let proof = key.proof("POST", &htu_for_url(&url), None);
    let scopes: Vec<&str> = identity.product_scopes.to_vec();
    let body = json!({ "aud": aud, "scopes": scopes });
    let response = http::send_json_with_headers::<Value, Value>(
        &agent(),
        "POST",
        &url,
        Some(&format!("Bearer {durable}")),
        &[("DPoP", &proof)],
        Some(&body),
    )
    .map_err(refusal)?;
    let token = response
        .body
        .get("access_token")
        .and_then(Value::as_str)
        .filter(|token| !token.is_empty() && !token.chars().any(char::is_whitespace))
        .ok_or(DeviceProofError::Malformed)?;
    let state = match response.body.get("device_state").and_then(Value::as_str) {
        Some("bound") => DeviceState::Bound,
        Some("unbound") => DeviceState::Unbound,
        _ => return Err(DeviceProofError::Malformed),
    };
    validate_exchanged_claims(token, aud, base, &key.jkt())?;
    Ok(DeviceExchange {
        token: token.to_owned(),
        state,
    })
}

/// The two headers every protected request of a device-proof audience carries.
/// For callers that must own the HTTP exchange (idempotency keys, full error
/// bodies); the proof is bound to this method, URL (no query) and token.
pub struct RequestHeaders {
    /// Value of `Authorization` (`DPoP <jwt>`).
    pub authorization: String,
    /// Value of `DPoP` (a fresh single-use proof).
    pub dpop: String,
}

impl fmt::Debug for RequestHeaders {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RequestHeaders")
            .field("authorization", &"[REDACTED]")
            .field("dpop", &"[REDACTED]")
            .finish()
    }
}

pub fn request_headers(key: &DeviceKey, token: &str, method: &str, url: &str) -> RequestHeaders {
    RequestHeaders {
        authorization: format!("DPoP {token}"),
        dpop: key.proof(method, &htu_for_url(url), Some(token)),
    }
}

/// Send one request with `Authorization: DPoP <jwt>` and a fresh `DPoP` proof
/// bound to this method, URL and token.
pub fn send_with_token(
    key: &DeviceKey,
    token: &str,
    method: &str,
    url: &str,
    body: Option<&Value>,
) -> Result<http::Response<Value>, DeviceProofError> {
    let proof = key.proof(method, &htu_for_url(url), Some(token));
    http::send_json_with_headers::<Value, Value>(
        &agent(),
        method,
        url,
        Some(&format!("DPoP {token}")),
        &[("DPoP", &proof)],
        body,
    )
    .map_err(refusal)
}

/// Request helper for a product route: exchange (must be an approved key), then
/// send with the proof headers; one re-exchange if the JWT was rejected as stale.
pub fn send(
    identity: &PluginIdentity,
    accountd_base: &str,
    key: &DeviceKey,
    method: &str,
    url: &str,
    body: Option<&Value>,
) -> Result<http::Response<Value>, DeviceProofError> {
    for attempt in 0..2 {
        let exchanged = exchange(identity, accountd_base, key)?;
        if exchanged.state != DeviceState::Bound {
            return Err(DeviceProofError::Unapproved);
        }
        match send_with_token(key, &exchanged.token, method, url, body) {
            Err(DeviceProofError::Refused {
                status: 401,
                ref code,
            }) if attempt == 0 && code == "invalid_token" => {}
            other => return other,
        }
    }
    Err(DeviceProofError::Malformed)
}

/// Whether [`bind`] changed anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BindOutcome {
    AlreadyBound,
    Bound,
}

/// Approve this computer: exchange (bootstrap JWT), then `POST /v1/devices/keys`
/// with the shared machine accessory `fingerprint`. A full account yields
/// `Refused { code: "device_limit_reached" }`; nothing is ever evicted
/// automatically (remove an old computer in Portal -> Account -> Devices).
pub fn bind(
    identity: &PluginIdentity,
    accountd_base: &str,
    key: &DeviceKey,
    fingerprint: &str,
    label: Option<&str>,
) -> Result<BindOutcome, DeviceProofError> {
    let aud = identity.exchange_aud().ok_or(DeviceProofError::Malformed)?;
    let exchanged = exchange(identity, accountd_base, key)?;
    if exchanged.state == DeviceState::Bound {
        return Ok(BindOutcome::AlreadyBound);
    }
    let url = format!("{}/v1/devices/keys", accountd_base.trim_end_matches('/'));
    let mut body = json!({ "schema": BIND_SCHEMA, "product": aud, "fingerprint": fingerprint });
    if let Some(label) = label.map(str::trim).filter(|label| !label.is_empty()) {
        body["label"] = Value::String(label.to_owned());
    }
    send_with_token(key, &exchanged.token, "POST", &url, Some(&body))?;
    Ok(BindOutcome::Bound)
}

/// Remove this computer from the account with its own key
/// (`POST /v1/devices/keys/self/revoke`). A removed key is not re-approved by
/// the server; use Portal to manage other computers.
pub fn revoke_self(
    identity: &PluginIdentity,
    accountd_base: &str,
    key: &DeviceKey,
) -> Result<(), DeviceProofError> {
    let exchanged = exchange(identity, accountd_base, key)?;
    if exchanged.state != DeviceState::Bound {
        return Err(DeviceProofError::Unapproved);
    }
    let url = format!(
        "{}/v1/devices/keys/self/revoke",
        accountd_base.trim_end_matches('/')
    );
    send_with_token(key, &exchanged.token, "POST", &url, None).map(|_| ())
}

/// Deterministic keys for downstream test suites. Compiled only with the
/// `device-proof-test-key` feature, which a release build never enables; the
/// key lives in memory (derived from an environment seed), never in a file.
#[cfg(feature = "device-proof-test-key")]
pub mod test_support {
    use super::*;

    /// Environment variable that carries the test key seed. The value
    /// `unavailable` simulates an unusable credential store.
    pub const SEED_ENV: &str = "JZ_DEVICE_KEY_TEST_SEED";

    /// A valid P-256 key derived from `seed` (SHA-256 counter until valid).
    pub fn key_for_seed(seed: &str) -> DeviceKey {
        for counter in 0u32..1024 {
            let digest = Sha256::digest(format!("jz.test-device-key\n{seed}\n{counter}"));
            if let Ok(signing) = SigningKey::from_slice(&digest) {
                return DeviceKey { signing };
            }
        }
        unreachable!("no valid scalar in 1024 digests")
    }

    pub fn jkt_for_seed(seed: &str) -> String {
        key_for_seed(seed).jkt()
    }

    /// Test-only counterpart of `DeviceKey::rotate`: a different deterministic
    /// key derived from the configured seed (nothing is persisted).
    pub(super) fn rotated_key_from_env() -> Result<DeviceKey, DeviceProofError> {
        key_from_env()?;
        let seed = std::env::var(SEED_ENV).unwrap_or_default();
        Ok(key_for_seed(&format!("{seed}:rotated")))
    }

    pub(super) fn key_from_env() -> Result<DeviceKey, DeviceProofError> {
        match std::env::var(SEED_ENV) {
            Ok(seed) if seed == "unavailable" => Err(DeviceProofError::KeyUnavailable(
                "test credential store is unavailable".to_owned(),
            )),
            Ok(seed) if !seed.is_empty() => Ok(key_for_seed(&seed)),
            _ => Err(DeviceProofError::KeyUnavailable(
                "no test device key configured".to_owned(),
            )),
        }
    }
}

#[cfg(test)]
mod tests;
