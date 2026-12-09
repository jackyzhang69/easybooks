//! Consolidated user-plane pair-session runner (`join`, `send`, `receive`/`wait`,
//! `ack`, `close`, `host_hook`).
//!
//! All admin routes (`/v1/admin/*`), admin slot reading (`admin.json`), and
//! operator portal-admin exchange (`aud=portal`, `scopes=["admin"]`) are gated
//! strictly behind the opt-in `admin-plane` Cargo feature and are never compiled
//! into default public plugin builds.

#[cfg(feature = "pair-a2a")]
use crate::auth;
use crate::auth::AuthError;
use crate::http;
use crate::identity::PluginIdentity;
use crate::pair::{self, PairError, PairSession, WaitOutcome};
use crate::pair_host;
use serde_json::{json, Value};
use std::fs;
use std::io::{self, Read};
use std::path::Path;
use std::time::{Duration, Instant};
use thiserror::Error;

/// Pair sessions are valid for two hours.
pub const DEFAULT_WAIT_SECONDS: u64 = 2 * 60 * 60;
pub const MAX_OVERALL_WAIT_SECONDS: u64 = DEFAULT_WAIT_SECONDS;
const RETRY_BACKOFF_MS: [u64; 4] = [250, 500, 1_000, 2_000];

#[derive(Debug, Error)]
pub enum PairRunnerError {
    #[error("explicit user confirmation is required first")]
    ConsentRequired,
    #[error("{0}")]
    InvalidInput(String),
    #[error("{0}")]
    Pair(#[from] PairError),
    #[error("{0}")]
    Auth(#[from] AuthError),
    #[error("i/o error: {0}")]
    Io(#[from] io::Error),
    #[cfg(feature = "pair-a2a")]
    #[error("pair A2A transport error: {0}")]
    A2a(#[from] crate::pair_a2a::ClientError),
}

/// User-plane pair-session runner shared across official plugins.
#[derive(Debug, Clone)]
pub struct PairRunner<'a> {
    identity: &'a PluginIdentity,
    accountd_base: String,
}

impl<'a> PairRunner<'a> {
    pub fn new(identity: &'a PluginIdentity, accountd_base: impl Into<String>) -> Self {
        let base = accountd_base.into().trim_end_matches('/').to_owned();
        Self {
            identity,
            accountd_base: base,
        }
    }

    pub fn identity(&self) -> &'a PluginIdentity {
        self.identity
    }

    pub fn accountd_base(&self) -> &str {
        &self.accountd_base
    }

    /// Join an existing waiting pair session after explicit user confirmation.
    pub fn join(&self, code: &str, user_confirmed: bool) -> Result<PairSession, PairRunnerError> {
        if !user_confirmed {
            return Err(PairRunnerError::ConsentRequired);
        }
        let session = pair::join(self.identity, &self.accountd_base, code)?;
        Ok(session)
    }

    /// Resolve the active session via `pair::current`, falling back to a remembered
    /// session id when `current` returns `NotFound`.
    pub fn resolve_session(
        &self,
        remembered_session_id: Option<&str>,
    ) -> Result<PairSession, PairRunnerError> {
        match pair::current(self.identity, &self.accountd_base) {
            Ok(session) => Ok(session),
            Err(PairError::NotFound) => {
                let id = remembered_session_id.ok_or(PairRunnerError::Pair(PairError::NotFound))?;
                Ok(pair::get(self.identity, &self.accountd_base, id)?)
            }
            Err(err) => Err(err.into()),
        }
    }

    /// Send one role-neutral conversation message on the user-plane mailbox.
    pub fn send(
        &self,
        session: &PairSession,
        text: &str,
        idempotency_key: &str,
        phase: &str,
        reply_to: Option<&str>,
    ) -> Result<pair::PairMessage, PairRunnerError> {
        let body = pair::conversation_body(text, phase, reply_to)?;
        let posted = pair::post(
            self.identity,
            &self.accountd_base,
            &session.id,
            "message",
            body,
            idempotency_key,
        )?;
        Ok(posted)
    }

    /// Bounded user-plane receive/wait for unread messages or terminal session state.
    pub fn receive(
        &self,
        session: &PairSession,
        timeout: Duration,
        allow_waiting: bool,
    ) -> Result<WaitOutcome, PairRunnerError> {
        let secs = timeout.as_secs();
        if timeout.is_zero() || secs > MAX_OVERALL_WAIT_SECONDS {
            return Err(PairRunnerError::InvalidInput(
                "wait deadline must be between 1 and 7200 seconds".into(),
            ));
        }
        Ok(pair::wait_unread_until(
            self.identity,
            &self.accountd_base,
            &session.id,
            timeout,
            allow_waiting,
        )?)
    }

    /// Alias for [`Self::receive`].
    pub fn wait(
        &self,
        session: &PairSession,
        timeout: Duration,
        allow_waiting: bool,
    ) -> Result<WaitOutcome, PairRunnerError> {
        self.receive(session, timeout, allow_waiting)
    }

    /// Acknowledge a peer message after the host agent has handled it.
    pub fn ack(&self, session: &PairSession, message_id: &str) -> Result<(), PairRunnerError> {
        pair::mark_read(self.identity, &self.accountd_base, &session.id, message_id)?;
        Ok(())
    }

    /// Close a pair session with a validated short reason token.
    pub fn close(
        &self,
        session: &PairSession,
        reason: &str,
    ) -> Result<PairSession, PairRunnerError> {
        validate_close_reason(reason)?;
        let closed = pair::close(self.identity, &self.accountd_base, &session.id, reason)?;
        Ok(closed)
    }

    /// Decorate a JSON CLI output with a local `pair_host` continuation receipt.
    pub fn decorate_output(
        &self,
        session: &PairSession,
        phase: &str,
        output: Value,
    ) -> Result<Value, PairRunnerError> {
        let value = pair_host::decorate(
            self.identity.plugin_id,
            self.identity.plugin_id,
            &session.id,
            phase,
            session.expires_at.unwrap_or(0),
            output,
        )?;
        Ok(value)
    }

    /// Handle a Codex/Claude host lifecycle hook payload (`PostToolUse`, `Stop`,
    /// `SessionEnd`, `Interrupt`) for this plugin's user-plane pair sessions.
    pub fn host_hook(&self, input: &Value) -> Result<Value, PairRunnerError> {
        let plugin = self.identity.plugin_id;
        let mut result = pair_host::handle(plugin, input)?;
        if result.get("decision").and_then(Value::as_str) == Some("block") {
            if let Some(session_id) = result
                .get("pair_session")
                .and_then(Value::as_str)
                .map(str::to_owned)
            {
                let status = match pair::get(self.identity, &self.accountd_base, &session_id) {
                    Ok(session) => Some(session.status),
                    Err(PairError::Closed) => Some("closed".into()),
                    Err(PairError::Expired | PairError::NotFound) => Some("expired".into()),
                    Err(_) => None,
                };
                if let Some(status) = status {
                    result = pair_host::conclude_if_mailbox_ended(plugin, result, &status)?;
                }
            }
        }
        if let Some(detach) = result
            .as_object_mut()
            .and_then(|obj| obj.remove("pair_detach"))
        {
            #[cfg(feature = "pair-a2a")]
            if detach.get("product").and_then(Value::as_str) == Some(plugin) {
                if let (Some(session_id), Some(generation)) = (
                    detach.get("session").and_then(Value::as_str),
                    detach
                        .get("key")
                        .and_then(Value::as_str)
                        .and_then(|key| key.strip_prefix("offline-")),
                ) {
                    if let Ok(jwt) = auth::exchange(self.identity, &self.accountd_base) {
                        if let Ok(conv) = crate::pair_a2a_session::Conversation::new(
                            &self.accountd_base,
                            plugin,
                            session_id,
                            false,
                        ) {
                            let _ = conv.report_presence(&jwt.token, "offline", generation);
                        }
                    }
                }
            }
            let _ = detach;
        }
        Ok(result)
    }

    /// Read a host hook JSON payload from `reader` (bounded to 1 MiB) and run [`Self::host_hook`].
    pub fn host_hook_from_reader(&self, reader: impl Read) -> Result<Value, PairRunnerError> {
        let input: Value = serde_json::from_reader(reader.take(1024 * 1024))
            .map_err(|_| PairRunnerError::InvalidInput("invalid host hook JSON".into()))?;
        self.host_hook(&input)
    }

    /// Request a user-initiated support connection and wait until approved, expired, or timed out.
    pub fn request_connection(
        &self,
        user_confirmed: bool,
        idempotency_key: &str,
        timeout: Duration,
    ) -> Result<pair::ConnectionRequest, PairRunnerError> {
        if !user_confirmed {
            return Err(PairRunnerError::ConsentRequired);
        }
        if timeout.is_zero() || timeout.as_secs() > MAX_OVERALL_WAIT_SECONDS {
            return Err(PairRunnerError::InvalidInput(
                "wait deadline must be between 1 and 7200 seconds".into(),
            ));
        }
        pair::validate_idempotency_key(idempotency_key)?;
        let deadline = Instant::now() + timeout;
        let mut req = loop {
            match pair::request_connection(self.identity, &self.accountd_base, idempotency_key) {
                Ok(req) => break req,
                Err(error) if error.is_retryable() && retry_sleep(deadline, 1) => {}
                Err(error) => return Err(error.into()),
            }
        };
        loop {
            if matches!(req.status.as_str(), "approved" | "expired") {
                return Ok(req);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(req);
            }
            match pair::wait_connection(
                self.identity,
                &self.accountd_base,
                &req.id,
                remaining.as_secs().clamp(1, 25),
            ) {
                Ok(next) => req = next,
                Err(error) if error.is_retryable() && retry_sleep(deadline, 1) => {}
                Err(error) => return Err(error.into()),
            }
        }
    }

    #[cfg(feature = "pair-a2a")]
    pub fn a2a_conversation(
        &self,
        session_id: &str,
    ) -> Result<crate::pair_a2a_session::Conversation, PairRunnerError> {
        Ok(crate::pair_a2a_session::Conversation::new(
            &self.accountd_base,
            self.identity.plugin_id,
            session_id,
            false,
        )?)
    }

    #[cfg(feature = "pair-a2a")]
    pub fn send_a2a(
        &self,
        session: &PairSession,
        text: &str,
        idempotency_key: &str,
        phase: &str,
        reply_to: Option<&str>,
    ) -> Result<Value, PairRunnerError> {
        pair::validate_message_text(text)?;
        let jwt = auth::exchange(self.identity, &self.accountd_base)?;
        let conv = self.a2a_conversation(&session.id)?;
        Ok(conv.send(&jwt.token, text, idempotency_key, phase, reply_to)?)
    }

    #[cfg(feature = "pair-a2a")]
    pub fn ack_a2a(&self, session: &PairSession, receipt: &str) -> Result<(), PairRunnerError> {
        let jwt = auth::exchange(self.identity, &self.accountd_base)?;
        let conv = self.a2a_conversation(&session.id)?;
        conv.acknowledge(&jwt.token, receipt)?;
        Ok(())
    }

    #[cfg(feature = "pair-a2a")]
    pub fn pending_a2a(&self, session: &PairSession) -> Result<Vec<Value>, PairRunnerError> {
        let jwt = auth::exchange(self.identity, &self.accountd_base)?;
        let conv = self.a2a_conversation(&session.id)?;
        Ok(conv.pending(&jwt.token)?)
    }
}

/// Read UTF-8 message text from a file path (or `"-"` for stdin), stripping trailing
/// newlines and validating against the pair content boundary.
pub fn read_message_text(path: &str) -> Result<String, PairRunnerError> {
    let mut text = String::new();
    if path == "-" {
        io::stdin().read_to_string(&mut text)?;
    } else {
        text = fs::read_to_string(Path::new(path))?;
    }
    while text.ends_with(['\n', '\r']) {
        text.pop();
    }
    pair::validate_message_text(&text)?;
    Ok(text)
}

/// Validate a short session close reason (`1..=64` ASCII alnum / `_.-`, no secrets or paths).
pub fn validate_close_reason(reason: &str) -> Result<(), PairRunnerError> {
    if reason.is_empty()
        || reason.chars().count() > 64
        || !reason
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte))
        || http::contains_forbidden_secret(reason)
        || http::looks_like_absolute_path(reason)
    {
        return Err(PairRunnerError::InvalidInput(
            "close reason is invalid".into(),
        ));
    }
    Ok(())
}

/// Format a standard JSON summary of a `PairSession` for user-plane CLI commands.
pub fn session_summary_json(session: &PairSession) -> Value {
    json!({
        "id": session.id,
        "product": session.product,
        "status": session.status,
        "expires_at": session.expires_at,
        "close_reason": session.close_reason,
        "peer_presence": "unknown",
        "status_meaning": "mailbox validity, not proof of an active receiver",
    })
}

fn retry_sleep(deadline: Instant, attempt: usize) -> bool {
    let delay = Duration::from_millis(RETRY_BACKOFF_MS[attempt.min(RETRY_BACKOFF_MS.len() - 1)]);
    let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
        return false;
    };
    if remaining.is_zero() {
        return false;
    }
    std::thread::sleep(delay.min(remaining));
    Instant::now() < deadline
}

/// Operator-only admin-plane helpers.
///
/// Compiled ONLY when the opt-in `admin-plane` Cargo feature is enabled.
/// Public user plugins MUST NOT enable `admin-plane`.
#[cfg(feature = "admin-plane")]
pub mod admin {
    use crate::home::{self, Home};
    use crate::http::{self, HttpError};
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use base64::Engine as _;
    use serde_json::{json, Value};
    use std::path::{Path, PathBuf};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};
    use thiserror::Error;

    #[derive(Debug, Error)]
    pub enum AdminPlaneError {
        #[error("shared admin slot is unavailable")]
        SlotUnavailable,
        #[error("shared admin slot is not private")]
        SlotNotPrivate,
        #[error("shared admin slot is invalid")]
        SlotInvalid,
        #[error("admin credential exchange failed")]
        ExchangeFailed,
        #[error("{0}")]
        Http(#[from] HttpError),
    }

    #[derive(Clone)]
    pub struct AdminJwt {
        pub token: String,
        pub expires_at: u64,
    }

    impl std::fmt::Debug for AdminJwt {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("AdminJwt")
                .field("token", &"[REDACTED]")
                .field("expires_at", &self.expires_at)
                .finish()
        }
    }

    fn unix_now() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|value| value.as_secs())
            .unwrap_or(0)
    }

    /// Build an operator admin pair route: `<base>/v1/admin/products/<plugin>/pair<suffix>`.
    pub fn admin_pair_url(accountd_base: &str, plugin_id: &str, suffix: &str) -> String {
        format!(
            "{}/v1/admin/products/{}/pair{}",
            accountd_base.trim_end_matches('/'),
            plugin_id,
            suffix
        )
    }

    /// Resolve `<home>/token/admin.json` after verifying credential directory safety.
    pub fn resolve_admin_slot_path() -> Result<PathBuf, AdminPlaneError> {
        let resolved = Home::resolve().map_err(|_| AdminPlaneError::SlotUnavailable)?;
        home::guard_credential_paths(&resolved).map_err(|_| AdminPlaneError::SlotUnavailable)?;
        Ok(resolved.admin_token_path())
    }

    /// Read the durable operator admin credential from `path` (regular file, `0600`,
    /// `slot=admin`, `credential_kind=admin`, `jz_` prefix).
    pub fn read_admin_credential(path: &Path) -> Result<String, AdminPlaneError> {
        let metadata =
            std::fs::symlink_metadata(path).map_err(|_| AdminPlaneError::SlotUnavailable)?;
        if !metadata.file_type().is_file() {
            return Err(AdminPlaneError::SlotUnavailable);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if metadata.permissions().mode() & 0o077 != 0 {
                return Err(AdminPlaneError::SlotNotPrivate);
            }
        }
        let slot: Value = serde_json::from_slice(
            &std::fs::read(path).map_err(|_| AdminPlaneError::SlotUnavailable)?,
        )
        .map_err(|_| AdminPlaneError::SlotInvalid)?;
        if slot.get("slot").and_then(Value::as_str) != Some("admin")
            || slot.get("credential_kind").and_then(Value::as_str) != Some("admin")
        {
            return Err(AdminPlaneError::SlotInvalid);
        }
        slot.get("token")
            .and_then(Value::as_str)
            .filter(|value| value.starts_with("jz_") && !value.chars().any(char::is_whitespace))
            .map(str::to_owned)
            .ok_or(AdminPlaneError::SlotInvalid)
    }

    /// Exchange the durable admin slot for a short-lived `aud=portal`, `scopes=["admin"]` JWT.
    pub fn exchange_admin_credential(
        base: &str,
        path: &Path,
    ) -> Result<AdminJwt, AdminPlaneError> {
        exchange_admin_credential_with(base, || read_admin_credential(path))
    }

    /// Exchange an admin credential obtained via `read_credential`, retrying once on 401
    /// to survive slot rotation without retrying on 403 or other errors.
    pub fn exchange_admin_credential_with<F>(
        base: &str,
        mut read_credential: F,
    ) -> Result<AdminJwt, AdminPlaneError>
    where
        F: FnMut() -> Result<String, AdminPlaneError>,
    {
        let exchange_url = format!("{}/v1/token/exchange", base.trim_end_matches('/'));
        let body = json!({ "aud": "portal", "scopes": ["admin"] });
        let token = read_credential()?;
        let exchanged = match http::send_json_with_timeout::<Value, Value>(
            "POST",
            &exchange_url,
            Some(&token),
            Some(&body),
            Duration::from_secs(30),
        ) {
            Ok(response) => response,
            Err(HttpError::Status { code: 401, .. }) => {
                let refreshed = read_credential()?;
                http::send_json_with_timeout::<Value, Value>(
                    "POST",
                    &exchange_url,
                    Some(&refreshed),
                    Some(&body),
                    Duration::from_secs(30),
                )?
            }
            Err(error) => return Err(AdminPlaneError::Http(error)),
        };
        let jwt = exchanged
            .body
            .get("access_token")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty() && !value.chars().any(char::is_whitespace))
            .ok_or(AdminPlaneError::ExchangeFailed)?;
        let parts: Vec<&str> = jwt.split('.').collect();
        if parts.len() != 3 {
            return Err(AdminPlaneError::ExchangeFailed);
        }
        let claims: Value = serde_json::from_slice(
            &URL_SAFE_NO_PAD
                .decode(parts[1])
                .map_err(|_| AdminPlaneError::ExchangeFailed)?,
        )
        .map_err(|_| AdminPlaneError::ExchangeFailed)?;
        let exp = claims
            .get("exp")
            .and_then(Value::as_u64)
            .ok_or(AdminPlaneError::ExchangeFailed)?;
        let now = unix_now();
        if claims.get("aud").and_then(Value::as_str) != Some("portal")
            || exp <= now
            || exp > now + 330
        {
            return Err(AdminPlaneError::ExchangeFailed);
        }
        Ok(AdminJwt {
            token: jwt.to_owned(),
            expires_at: exp,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::{AuthMode, PluginIdentity};
    use crate::test_env;

    const IDENTITY: PluginIdentity = PluginIdentity {
        plugin_id: "anychat",
        aud: Some("anychat"),
        auth_mode: AuthMode::Exchange,
        product_scopes: &["read", "write"],
    };

    fn make_test_jwt(aud: &str, issuer: &str) -> String {
        use base64::Engine as _;
        use std::time::{SystemTime, UNIX_EPOCH};
        let header = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(r#"{"alg":"ES256","typ":"JWT"}"#);
        let iat = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs_f64();
        let exp = iat + 120.0;
        let payload = format!(r#"{{"aud":"{aud}","iss":"{issuer}","iat":{iat},"exp":{exp}}}"#);
        let body = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(payload);
        format!("{header}.{body}.signature")
    }

    #[test]
    fn join_requires_explicit_user_confirmation() {
        let runner = PairRunner::new(&IDENTITY, "https://account.example.test");
        assert!(matches!(
            runner.join("ABC234", false),
            Err(PairRunnerError::ConsentRequired)
        ));
    }

    #[test]
    fn user_plane_lifecycle_join_send_ack_close() {
        test_env::with_home("jz_test_pair_runner", |_, mut server| {
            let issuer = server.url();
            let jwt = make_test_jwt("anychat", &issuer);
            let session_id = "0123456789abcdef0123456789abcdef";
            let message_id = "abcdef0123456789abcdef0123456789";

            let _ex = server
                .mock("POST", "/v1/token/exchange")
                .with_status(200)
                .with_body(format!(r#"{{"access_token":"{jwt}"}}"#))
                .create();
            let m_join = server
                .mock("POST", "/v1/products/anychat/pair/join")
                .with_status(200)
                .with_body(format!(
                    r#"{{"id":"{session_id}","product":"anychat","status":"open"}}"#
                ))
                .create();
            let m_send = server
                .mock(
                    "POST",
                    format!("/v1/products/anychat/pair/{session_id}/messages").as_str(),
                )
                .with_status(200)
                .with_body(format!(
                    r#"{{"id":"{message_id}","session_id":"{session_id}","from_role":"user","kind":"message","body":{{"text":"Status checked","phase":"progress"}}}}"#
                ))
                .create();
            let m_ack = server
                .mock(
                    "POST",
                    format!("/v1/products/anychat/pair/{session_id}/messages/{message_id}/read")
                        .as_str(),
                )
                .with_status(204)
                .create();
            let m_close = server
                .mock(
                    "POST",
                    format!("/v1/products/anychat/pair/{session_id}/close").as_str(),
                )
                .with_status(200)
                .with_body(format!(
                    r#"{{"id":"{session_id}","product":"anychat","status":"closed","close_reason":"done"}}"#
                ))
                .create();

            let runner = PairRunner::new(&IDENTITY, &issuer);
            let session = runner.join("ABC234", true).unwrap();
            assert_eq!(session.id, session_id);
            let sent = runner
                .send(&session, "Status checked", "key-1", "progress", None)
                .unwrap();
            assert_eq!(sent.id, message_id);
            runner.ack(&session, message_id).unwrap();
            let closed = runner.close(&session, "done").unwrap();
            assert_eq!(closed.status, "closed");

            m_join.assert();
            m_send.assert();
            m_ack.assert();
            m_close.assert();
        });
    }

    #[test]
    fn close_reason_rejects_secrets_paths_and_bad_chars() {
        assert!(validate_close_reason("done").is_ok());
        assert!(validate_close_reason("user_closed-1.0").is_ok());
        for bad in ["", "bad reason", "/etc/passwd", "jz_secret_token"] {
            assert!(validate_close_reason(bad).is_err(), "accepted: {bad}");
        }
    }

    #[cfg(not(feature = "admin-plane"))]
    #[test]
    fn default_features_exclude_admin_host_owner() {
        let admin_owner = format!("{}-{}", "plugin", "admin");
        assert!(!crate::pair_host::is_valid_host_owner(&admin_owner));
    }

    #[cfg(feature = "admin-plane")]
    #[test]
    fn admin_plane_builds_admin_route_and_exchanges_slot() {
        use base64::Engine as _;
        use std::time::{SystemTime, UNIX_EPOCH};

        let url = admin::admin_pair_url("https://account.example.test/", "anymail", "/requests");
        assert_eq!(
            url,
            "https://account.example.test/v1/admin/products/anymail/pair/requests"
        );

        let mut server = mockito::Server::new();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let header = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(r#"{"alg":"ES256","typ":"JWT"}"#);
        let claims = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(format!(r#"{{"aud":"portal","exp":{}}}"#, now + 120));
        let jwt = format!("{header}.{claims}.sig");
        let mock = server
            .mock("POST", "/v1/token/exchange")
            .match_body(mockito::Matcher::Json(
                json!({"aud": "portal", "scopes": ["admin"]}),
            ))
            .with_status(200)
            .with_body(format!(r#"{{"access_token":"{jwt}"}}"#))
            .create();
        let exchanged =
            admin::exchange_admin_credential_with(&server.url(), || Ok("jz_admin_test".into()))
                .unwrap();
        assert_eq!(exchanged.token, jwt);
        mock.assert();
    }
}
