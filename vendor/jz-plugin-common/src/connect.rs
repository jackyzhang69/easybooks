//! Shared account-based connect flow for official Jacky plugins.
//!
//! Supports direct `jz_` token input as well as email + password sign-in,
//! new-account registration (with email confirmation), and confirmation-link
//! redemption. All secrets are read via stdin only, wrapped in `Zeroizing`,
//! never placed in argv, never echoed in errors/outputs, and persisted solely
//! into the canonical `token/user.json` (`0600`) slot.

use crate::home;
use crate::http::{self, HttpError};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io;
use std::time::Duration;
use thiserror::Error;
use zeroize::Zeroizing;

pub const DEFAULT_ACCOUNTD_BASE: &str = "https://account.jackyzhang.app";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const LOGOUT_TIMEOUT: Duration = Duration::from_secs(5);
const DURABLE_TOKEN_PREFIX: &str = "jz_";
const RETIRED_PREFIXES: [&str; 4] = ["fb_", "ap_live_", "ap_admin_", "eb_live_"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectMode {
    Login,
    Register,
    Confirm,
}

#[derive(Debug, Clone)]
pub struct ConnectOptions {
    pub accountd_base: String,
    pub force: bool,
}

impl Default for ConnectOptions {
    fn default() -> Self {
        Self {
            accountd_base: DEFAULT_ACCOUNTD_BASE.to_string(),
            force: false,
        }
    }
}

#[derive(Debug, Clone)]
pub enum ConnectInput {
    Token(Zeroizing<String>),
    Credentials {
        email: String,
        password: Zeroizing<String>,
        confirm_token_hash: Option<Zeroizing<String>>,
    },
    ConfirmOnly {
        token_hash: Zeroizing<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TokenSource {
    DirectToken,
    Created,
    ReusedExisting,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ConnectOutcome {
    AlreadyConfigured {
        storage: String,
        token_prefix: String,
    },
    Connected {
        action: String,
        token_source: TokenSource,
        storage: String,
        token_prefix: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        user_id_masked: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        email_masked: Option<String>,
    },
    NeedsEmailConfirmation {
        email_masked: String,
        say_to_user: String,
    },
    EmailConfirmed {
        say_to_user: String,
    },
}

#[derive(Debug, Error)]
pub enum ConnectError {
    #[error("{message}")]
    EmptyOrInvalidInput {
        code: &'static str,
        message: String,
    },
    #[error("accountd URL must use HTTPS (HTTP is allowed only for loopback development)")]
    InsecureBaseUrl,
    #[error("email or password is incorrect, or the account email is not yet confirmed")]
    InvalidCredentials,
    #[error("please check the email format and choose a password of at least 6 characters")]
    InvalidRegistrationInput,
    #[error("an account already exists for this email, and the supplied password did not match")]
    EmailAlreadyRegisteredWrongPassword,
    #[error("the confirmation link or code is invalid or has expired")]
    InvalidConfirmationToken,
    #[error("an active user token slot exists on the server but cannot be revealed automatically; revoke it in the Portal and reconnect")]
    SlotNotRevealable,
    #[error("refusing to use a symlink credential path")]
    SymlinkRefused,
    #[error("{message}")]
    StorageError {
        code: &'static str,
        message: String,
    },
    #[error("account service is unreachable: {0}")]
    Unreachable(String),
    #[error("{message}")]
    ServerError {
        status: u16,
        code: Option<String>,
        message: String,
    },
}

impl ConnectError {
    pub fn code(&self) -> &'static str {
        match self {
            ConnectError::EmptyOrInvalidInput { code, .. } => code,
            ConnectError::InsecureBaseUrl => "insecure_accountd_url",
            ConnectError::InvalidCredentials => "invalid_credentials",
            ConnectError::InvalidRegistrationInput => "invalid_registration_input",
            ConnectError::EmailAlreadyRegisteredWrongPassword => "email_already_registered",
            ConnectError::InvalidConfirmationToken => "invalid_confirmation_token",
            ConnectError::SlotNotRevealable => "token_not_revealable",
            ConnectError::SymlinkRefused => "symlink_refused",
            ConnectError::StorageError { code, .. } => code,
            ConnectError::Unreachable(_) => "accountd_unreachable",
            ConnectError::ServerError { .. } => "accountd_error",
        }
    }
}

/// Mask an email address for safe human-facing output (e.g. `p***@jackyzhang.app`).
pub fn mask_email(email: &str) -> String {
    let trimmed = email.trim();
    let Some((local, domain)) = trimmed.split_once('@') else {
        return "***".to_string();
    };
    let prefix: String = local.chars().take(1).collect();
    if prefix.is_empty() {
        format!("***@{domain}")
    } else {
        format!("{prefix}***@{domain}")
    }
}

/// Mask an opaque user identifier (e.g. `52a8…73c6`).
pub fn mask_identifier(id: &str) -> String {
    let trimmed = id.trim();
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() <= 8 {
        return "****".to_string();
    }
    let head: String = chars.iter().take(4).collect();
    let tail: String = chars.iter().skip(chars.len() - 4).collect();
    format!("{head}…{tail}")
}

/// Validate `accountd` base URL: HTTPS everywhere, HTTP only for loopback.
pub fn validate_accountd_base(base: &str) -> Result<String, ConnectError> {
    let trimmed = base.trim().trim_end_matches('/');
    let parsed = url::Url::parse(trimmed).map_err(|_| ConnectError::InsecureBaseUrl)?;
    match parsed.scheme() {
        "https" => Ok(trimmed.to_string()),
        "http" => {
            let host = parsed.host_str().unwrap_or_default();
            if matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]") {
                Ok(trimmed.to_string())
            } else {
                Err(ConnectError::InsecureBaseUrl)
            }
        }
        _ => Err(ConnectError::InsecureBaseUrl),
    }
}

/// Parse stdin input for `--token-stdin`, `--credentials-stdin`, `--register`, or `--confirm-stdin`.
pub fn parse_connect_input(raw: &str, mode: ConnectMode) -> Result<ConnectInput, ConnectError> {
    let cleaned = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    if cleaned.trim().is_empty() {
        let (code, message) = match mode {
            ConnectMode::Confirm => (
                "confirm_link_invalid",
                "stdin must contain a confirmation link or code",
            ),
            _ => (
                "credentials_invalid",
                "stdin must contain an email and password, or a Portal jz_ token",
            ),
        };
        return Err(ConnectError::EmptyOrInvalidInput {
            code,
            message: message.to_string(),
        });
    }

    if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(cleaned.trim()) {
        return parse_json_input(&map, mode);
    }

    let lines: Vec<&str> = cleaned
        .lines()
        .map(|line| line.trim_end_matches('\r'))
        .collect();

    if mode == ConnectMode::Confirm {
        return parse_confirm_lines(&lines);
    }

    // Single-line jz_ or retired-prefix token handling.
    let non_empty_non_comment: Vec<&str> = lines
        .iter()
        .copied()
        .filter(|line| {
            let t = line.trim();
            !t.is_empty() && !t.starts_with('#')
        })
        .collect();

    if non_empty_non_comment.len() == 1 {
        let single = non_empty_non_comment[0].trim();
        if let Some(tok) = extract_token_candidate(single) {
            return validate_token_candidate(&tok, mode);
        }
    }

    // Try key-value lines first, then 2-line positional fallback.
    if let Some(parsed) = parse_key_value_lines(&lines, mode)? {
        return Ok(parsed);
    }

    if non_empty_non_comment.len() == 2 {
        let email = non_empty_non_comment[0].trim();
        let password = non_empty_non_comment[1];
        if valid_email(email) && !password.is_empty() && !password.contains(['\r', '\n']) {
            return Ok(ConnectInput::Credentials {
                email: email.to_string(),
                password: Zeroizing::new(password.to_string()),
                confirm_token_hash: None,
            });
        }
    }

    Err(ConnectError::EmptyOrInvalidInput {
        code: "credentials_invalid",
        message: "stdin must contain a valid email and password (two lines or email/password fields), or a Portal jz_ token".to_string(),
    })
}

fn parse_json_input(
    map: &serde_json::Map<String, Value>,
    mode: ConnectMode,
) -> Result<ConnectInput, ConnectError> {
    if let Some(tok) = map.get("token").and_then(Value::as_str) {
        return validate_token_candidate(tok.trim(), mode);
    }
    let confirm_raw = map
        .get("confirm_link")
        .or_else(|| map.get("link"))
        .or_else(|| map.get("url"))
        .or_else(|| map.get("token_hash"))
        .and_then(Value::as_str);

    let email = map.get("email").and_then(Value::as_str).map(str::trim);
    let password = map.get("password").and_then(Value::as_str);

    if mode == ConnectMode::Confirm {
        let hash = confirm_raw
            .and_then(extract_confirm_token_hash)
            .ok_or_else(|| ConnectError::EmptyOrInvalidInput {
                code: "confirm_link_invalid",
                message: "stdin must contain a valid confirmation link or token_hash".to_string(),
            })?;
        if let (Some(email), Some(password)) = (email, password) {
            validate_email_and_password(email, password)?;
            return Ok(ConnectInput::Credentials {
                email: email.to_string(),
                password: Zeroizing::new(password.to_string()),
                confirm_token_hash: Some(Zeroizing::new(hash)),
            });
        }
        return Ok(ConnectInput::ConfirmOnly {
            token_hash: Zeroizing::new(hash),
        });
    }

    match (email, password) {
        (Some(email), Some(password)) => {
            validate_email_and_password(email, password)?;
            let confirm_token_hash = confirm_raw
                .and_then(extract_confirm_token_hash)
                .map(Zeroizing::new);
            Ok(ConnectInput::Credentials {
                email: email.to_string(),
                password: Zeroizing::new(password.to_string()),
                confirm_token_hash,
            })
        }
        _ => Err(ConnectError::EmptyOrInvalidInput {
            code: "credentials_invalid",
            message: "JSON input must include email and password".to_string(),
        }),
    }
}

fn parse_confirm_lines(lines: &[&str]) -> Result<ConnectInput, ConnectError> {
    let mut confirm_hash: Option<String> = None;
    let mut email: Option<String> = None;
    let mut password: Option<Zeroizing<String>> = None;

    for raw_line in lines {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some((key, val)) = split_kv(raw_line) {
            let k = key.to_ascii_lowercase();
            if matches!(k.as_str(), "email" | "e-mail" | "mail" | "account" | "username" | "邮箱" | "账号" | "邮件") {
                email = Some(val.trim().to_string());
                continue;
            }
            if matches!(k.as_str(), "password" | "pass" | "pwd" | "密码") {
                password = Some(Zeroizing::new(val.to_string()));
                continue;
            }
            if matches!(k.as_str(), "confirm_link" | "link" | "url" | "token_hash" | "确认链接") {
                if let Some(h) = extract_confirm_token_hash(val.trim()) {
                    confirm_hash = Some(h);
                }
                continue;
            }
        }
        if confirm_hash.is_none() {
            if let Some(h) = extract_confirm_token_hash(trimmed) {
                confirm_hash = Some(h);
            }
        }
    }

    let hash = confirm_hash.ok_or_else(|| ConnectError::EmptyOrInvalidInput {
        code: "confirm_link_invalid",
        message: "stdin must contain a valid email confirmation link or code".to_string(),
    })?;

    if let (Some(email), Some(password)) = (email, password) {
        validate_email_and_password(&email, &password)?;
        return Ok(ConnectInput::Credentials {
            email,
            password,
            confirm_token_hash: Some(Zeroizing::new(hash)),
        });
    }

    Ok(ConnectInput::ConfirmOnly {
        token_hash: Zeroizing::new(hash),
    })
}

fn parse_key_value_lines(
    lines: &[&str],
    mode: ConnectMode,
) -> Result<Option<ConnectInput>, ConnectError> {
    let mut email: Option<String> = None;
    let mut password: Option<Zeroizing<String>> = None;
    let mut token: Option<Zeroizing<String>> = None;
    let mut confirm_hash: Option<Zeroizing<String>> = None;

    for raw_line in lines {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((key, val)) = split_kv(raw_line) else {
            continue;
        };
        match key.to_ascii_lowercase().as_str() {
            "email" | "e-mail" | "mail" | "account" | "username" | "邮箱" | "账号" | "邮件" => {
                email = Some(val.trim().to_string());
            }
            "password" | "pass" | "pwd" | "密码" => {
                password = Some(Zeroizing::new(val.to_string()));
            }
            "token" | "api_token" => {
                token = Some(Zeroizing::new(val.trim().to_string()));
            }
            "confirm_link" | "link" | "url" | "token_hash" | "确认链接" => {
                if let Some(h) = extract_confirm_token_hash(val.trim()) {
                    confirm_hash = Some(Zeroizing::new(h));
                }
            }
            _ => {}
        }
    }

    if let Some(tok) = token {
        if email.is_none() && password.is_none() {
            return validate_token_candidate(&tok, mode).map(Some);
        }
    }

    if email.is_some() || password.is_some() {
        let email = email.ok_or_else(|| ConnectError::EmptyOrInvalidInput {
            code: "credentials_invalid",
            message: "email is required".to_string(),
        })?;
        let password = password.ok_or_else(|| ConnectError::EmptyOrInvalidInput {
            code: "credentials_invalid",
            message: "password is required".to_string(),
        })?;
        validate_email_and_password(&email, &password)?;
        return Ok(Some(ConnectInput::Credentials {
            email,
            password,
            confirm_token_hash: confirm_hash,
        }));
    }

    Ok(None)
}

fn split_kv(line: &str) -> Option<(&str, &str)> {
    // Support ASCII `:`, full-width `：`, and `=` without breaking URLs (`https://`).
    let mut best: Option<(usize, usize)> = None;
    for sep in [":", "：", "="] {
        if let Some(idx) = line.find(sep) {
            if sep == ":" && line[idx..].starts_with("://") {
                continue;
            }
            if best.is_none_or(|(b_idx, _)| idx < b_idx) {
                best = Some((idx, sep.len()));
            }
        }
    }
    let (idx, sep_len) = best?;
    let key = line[..idx].trim();
    if key.is_empty() || key.contains(char::is_whitespace) {
        return None;
    }
    let rest = &line[idx + sep_len..];
    let val = rest.trim_start_matches([' ', '\t']);
    Some((key, val))
}

fn extract_token_candidate(single: &str) -> Option<String> {
    if single.starts_with(DURABLE_TOKEN_PREFIX)
        || RETIRED_PREFIXES.iter().any(|p| single.starts_with(p))
    {
        return Some(single.to_string());
    }
    None
}

fn validate_token_candidate(tok: &str, mode: ConnectMode) -> Result<ConnectInput, ConnectError> {
    if RETIRED_PREFIXES.iter().any(|p| tok.starts_with(p)) {
        return Err(ConnectError::EmptyOrInvalidInput {
            code: "E_TOKEN_KIND",
            message: "retired product-local token prefix; use a Portal jz_ token or your Portal email and password".to_string(),
        });
    }
    if mode == ConnectMode::Register {
        return Err(ConnectError::EmptyOrInvalidInput {
            code: "credentials_invalid",
            message: "--register requires an email and password, not a token".to_string(),
        });
    }
    if !tok.starts_with(DURABLE_TOKEN_PREFIX)
        || tok.len() <= DURABLE_TOKEN_PREFIX.len()
        || tok.chars().any(char::is_whitespace)
    {
        return Err(ConnectError::EmptyOrInvalidInput {
            code: "token_invalid",
            message: "stdin must contain one complete Portal jz_ token".to_string(),
        });
    }
    Ok(ConnectInput::Token(Zeroizing::new(tok.to_string())))
}

fn valid_email(email: &str) -> bool {
    let trimmed = email.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_whitespace) {
        return false;
    }
    let Some((local, domain)) = trimmed.split_once('@') else {
        return false;
    };
    !local.is_empty() && !domain.is_empty() && domain.contains('.')
}

fn validate_email_and_password(email: &str, password: &str) -> Result<(), ConnectError> {
    if !valid_email(email) {
        return Err(ConnectError::EmptyOrInvalidInput {
            code: "credentials_invalid",
            message: "a valid email address is required".to_string(),
        });
    }
    if password.is_empty() || password.contains(['\r', '\n']) {
        return Err(ConnectError::EmptyOrInvalidInput {
            code: "credentials_invalid",
            message: "a non-empty password is required".to_string(),
        });
    }
    Ok(())
}

/// Extract `token_hash` from a confirmation URL (`#token_hash=...` or `?token_hash=...`)
/// or accept a safe raw `token_hash` string.
pub fn extract_confirm_token_hash(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(parsed) = url::Url::parse(trimmed) {
        if let Some(fragment) = parsed.fragment() {
            for (k, v) in url::form_urlencoded::parse(fragment.as_bytes()) {
                if k == "token_hash" && !v.trim().is_empty() {
                    return Some(v.trim().to_string());
                }
            }
        }
        for (k, v) in parsed.query_pairs() {
            if k == "token_hash" && !v.trim().is_empty() {
                return Some(v.trim().to_string());
            }
        }
        return None;
    }
    if trimmed.len() >= 8
        && !trimmed.chars().any(char::is_whitespace)
        && !trimmed.contains(['/', '\\', ':', '<', '>'])
    {
        return Some(trimmed.to_string());
    }
    None
}

/// Execute the full connect flow from raw stdin text.
pub fn connect_from_str(
    raw: &str,
    mode: ConnectMode,
    opts: &ConnectOptions,
) -> Result<ConnectOutcome, ConnectError> {
    let parsed = parse_connect_input(raw, mode)?;

    // Check existing local slot before network calls unless `--force` or confirm-only.
    let skip_existing_check = opts.force || matches!(parsed, ConnectInput::ConfirmOnly { .. });
    if !skip_existing_check {
        match home::read_durable_token() {
            Ok(Some(_)) => {
                return Ok(ConnectOutcome::AlreadyConfigured {
                    storage: "token/user.json".to_string(),
                    token_prefix: "jz_****".to_string(),
                });
            }
            Ok(None) => {}
            Err(error) if error.kind() == io::ErrorKind::InvalidInput => {
                return Err(ConnectError::SymlinkRefused);
            }
            Err(error) => {
                return Err(ConnectError::StorageError {
                    code: "token_read_failed",
                    message: error.to_string(),
                });
            }
        }
    }

    match parsed {
        ConnectInput::Token(token) => save_durable_token(&token, TokenSource::DirectToken, None, None),
        ConnectInput::ConfirmOnly { token_hash } => {
            let base = validate_accountd_base(&opts.accountd_base)?;
            confirm_email(&base, &token_hash)?;
            Ok(ConnectOutcome::EmailConfirmed {
                say_to_user: "邮箱已确认，请继续完成登录。".to_string(),
            })
        }
        ConnectInput::Credentials {
            email,
            password,
            confirm_token_hash,
        } => {
            let base = validate_accountd_base(&opts.accountd_base)?;
            if let Some(hash) = confirm_token_hash {
                confirm_email(&base, &hash)?;
            }
            match mode {
                ConnectMode::Register => register_and_connect(&base, &email, &password),
                ConnectMode::Login | ConnectMode::Confirm => {
                    login_with_password(&base, &email, &password, "logged_in")
                }
            }
        }
    }
}

fn save_durable_token(
    token: &str,
    source: TokenSource,
    user_id_masked: Option<String>,
    email_masked: Option<String>,
) -> Result<ConnectOutcome, ConnectError> {
    if let Err(error) = home::write_durable_token(token) {
        if error.kind() == io::ErrorKind::InvalidInput {
            return Err(ConnectError::SymlinkRefused);
        }
        return Err(ConnectError::StorageError {
            code: "token_write_failed",
            message: error.to_string(),
        });
    }
    let action = match source {
        TokenSource::DirectToken => "saved_token",
        TokenSource::Created => "created_token",
        TokenSource::ReusedExisting => "reused_existing_token",
    };
    Ok(ConnectOutcome::Connected {
        action: action.to_string(),
        token_source: source,
        storage: "token/user.json".to_string(),
        token_prefix: "jz_****".to_string(),
        user_id_masked,
        email_masked,
    })
}

struct SessionLogoutGuard {
    base: String,
    access_token: Zeroizing<String>,
    refresh_token: Option<Zeroizing<String>>,
}

impl Drop for SessionLogoutGuard {
    fn drop(&mut self) {
        let url = format!("{}/v1/logout", self.base);
        let body = match &self.refresh_token {
            Some(rt) if !rt.is_empty() => json!({ "refresh_token": rt.as_str() }),
            _ => json!({}),
        };
        let _ = http::send_empty_value_with_timeout(
            "POST",
            &url,
            Some(self.access_token.as_str()),
            Some(&body),
            LOGOUT_TIMEOUT,
        );
    }
}

#[derive(Deserialize)]
struct LoginResponseBody {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    user: Option<LoginUserBody>,
}

#[derive(Deserialize)]
struct LoginUserBody {
    #[serde(default)]
    id: String,
    #[serde(default)]
    email: String,
}

#[derive(Deserialize)]
struct ExchangeResponseBody {
    access_token: String,
}

#[derive(Deserialize)]
struct ApiTokenCreateBody {
    token: String,
}

#[derive(Deserialize)]
struct ApiTokenListBody {
    tokens: Vec<ApiTokenMetadataItem>,
}

#[derive(Deserialize)]
struct ApiTokenMetadataItem {
    id: String,
    credential_kind: String,
    is_active: bool,
}

#[derive(Deserialize)]
struct ApiTokenRevealBody {
    token: String,
}

fn login_with_password(
    base: &str,
    email: &str,
    password: &Zeroizing<String>,
    action_override: &str,
) -> Result<ConnectOutcome, ConnectError> {
    let login_url = format!("{base}/v1/login");
    let login_body = json!({
        "email": email,
        "password": password.as_str(),
        "transport": "body",
    });
    let login_resp = http::send_json_with_timeout::<LoginResponseBody, Value>(
        "POST",
        &login_url,
        None,
        Some(&login_body),
        CONNECT_TIMEOUT,
    )
    .map_err(map_login_error)?;

    let platform_jwt = Zeroizing::new(login_resp.body.access_token);
    if platform_jwt.trim().is_empty() {
        return Err(ConnectError::ServerError {
            status: login_resp.status,
            code: Some("malformed_response".to_string()),
            message: "accountd returned an empty login token".to_string(),
        });
    }
    let refresh_tok = login_resp.body.refresh_token.map(Zeroizing::new);
    let user_id_masked = login_resp
        .body
        .user
        .as_ref()
        .map(|u| u.id.trim())
        .filter(|id| !id.is_empty())
        .map(mask_identifier);
    let email_masked = login_resp
        .body
        .user
        .as_ref()
        .map(|u| u.email.trim())
        .filter(|e| !e.is_empty())
        .map(mask_email)
        .or_else(|| Some(mask_email(email)));

    // Always close the temporary sign-in session when this scope exits.
    let _logout_guard = SessionLogoutGuard {
        base: base.to_string(),
        access_token: platform_jwt.clone(),
        refresh_token: refresh_tok,
    };

    let exchange_url = format!("{base}/v1/token/exchange");
    let exchange_body = json!({
        "aud": "portal",
        "scopes": ["read", "write"],
    });
    let exchange_resp = http::send_json_with_timeout::<ExchangeResponseBody, Value>(
        "POST",
        &exchange_url,
        Some(platform_jwt.as_str()),
        Some(&exchange_body),
        CONNECT_TIMEOUT,
    )
    .map_err(map_generic_http_error)?;
    let portal_jwt = Zeroizing::new(exchange_resp.body.access_token);
    if portal_jwt.trim().is_empty() {
        return Err(ConnectError::ServerError {
            status: exchange_resp.status,
            code: Some("malformed_response".to_string()),
            message: "accountd returned an empty portal token".to_string(),
        });
    }

    let (jz_token, source) = obtain_or_reveal_user_token(base, &portal_jwt)?;
    let mut outcome = save_durable_token(&jz_token, source, user_id_masked, email_masked)?;
    if let ConnectOutcome::Connected { action, .. } = &mut outcome {
        if action_override == "logged_in_existing_account" {
            *action = action_override.to_string();
        }
    }
    Ok(outcome)
}

fn obtain_or_reveal_user_token(
    base: &str,
    portal_jwt: &Zeroizing<String>,
) -> Result<(Zeroizing<String>, TokenSource), ConnectError> {
    let create_url = format!("{base}/v1/api-tokens");
    let create_body = json!({ "credential_kind": "user" });
    match http::send_json_with_timeout::<ApiTokenCreateBody, Value>(
        "POST",
        &create_url,
        Some(portal_jwt.as_str()),
        Some(&create_body),
        CONNECT_TIMEOUT,
    ) {
        Ok(resp) => {
            let tok = Zeroizing::new(resp.body.token.trim().to_string());
            validate_issued_jz(&tok)?;
            Ok((tok, TokenSource::Created))
        }
        Err(HttpError::Status {
            code: 409,
            body_excerpt,
        }) if http::extract_error_code(&body_excerpt).as_deref() == Some("credential_slot_exists") =>
        {
            let list_resp = http::send_json_with_timeout::<ApiTokenListBody, Value>(
                "GET",
                &create_url,
                Some(portal_jwt.as_str()),
                None,
                CONNECT_TIMEOUT,
            )
            .map_err(map_generic_http_error)?;

            let slot = list_resp
                .body
                .tokens
                .into_iter()
                .find(|t| t.credential_kind == "user" && t.is_active)
                .ok_or_else(|| ConnectError::ServerError {
                    status: 409,
                    code: Some("credential_slot_exists".to_string()),
                    message: "an active user slot was reported, but no active user slot was returned".to_string(),
                })?;

            let reveal_url = format!("{base}/v1/api-tokens/{}/reveal", slot.id);
            match http::send_json_with_timeout::<ApiTokenRevealBody, Value>(
                "POST",
                &reveal_url,
                Some(portal_jwt.as_str()),
                None,
                CONNECT_TIMEOUT,
            ) {
                Ok(resp) => {
                    let tok = Zeroizing::new(resp.body.token.trim().to_string());
                    validate_issued_jz(&tok)?;
                    Ok((tok, TokenSource::ReusedExisting))
                }
                Err(HttpError::Status {
                    code: 409,
                    body_excerpt,
                }) if http::extract_error_code(&body_excerpt).as_deref()
                    == Some("token_not_revealable") =>
                {
                    Err(ConnectError::SlotNotRevealable)
                }
                Err(err) => Err(map_generic_http_error(err)),
            }
        }
        Err(err) => Err(map_generic_http_error(err)),
    }
}

fn validate_issued_jz(token: &str) -> Result<(), ConnectError> {
    if token.starts_with(DURABLE_TOKEN_PREFIX)
        && token.len() > DURABLE_TOKEN_PREFIX.len()
        && !token.chars().any(char::is_whitespace)
    {
        Ok(())
    } else {
        Err(ConnectError::ServerError {
            status: 502,
            code: Some("malformed_response".to_string()),
            message: "accountd returned an unexpected durable token shape".to_string(),
        })
    }
}

fn register_and_connect(
    base: &str,
    email: &str,
    password: &Zeroizing<String>,
) -> Result<ConnectOutcome, ConnectError> {
    let url = format!("{base}/v1/register");
    let body = json!({
        "email": email,
        "password": password.as_str(),
    });
    match http::send_json_with_timeout::<Value, Value>(
        "POST",
        &url,
        None,
        Some(&body),
        CONNECT_TIMEOUT,
    ) {
        Ok(_) => Ok(ConnectOutcome::NeedsEmailConfirmation {
            email_masked: mask_email(email),
            say_to_user: "账号已创建，确认邮件已发送到你的邮箱。请点击邮件里的确认链接（或把确认链接发给我），完成后告诉我即可继续。".to_string(),
        }),
        Err(HttpError::Status {
            code: 409,
            body_excerpt,
        }) if http::extract_error_code(&body_excerpt).as_deref()
            == Some("email_already_registered") =>
        {
            match login_with_password(base, email, password, "logged_in_existing_account") {
                Ok(outcome) => Ok(outcome),
                Err(ConnectError::InvalidCredentials) => {
                    Err(ConnectError::EmailAlreadyRegisteredWrongPassword)
                }
                Err(other) => Err(other),
            }
        }
        Err(HttpError::Status { code: 400, .. }) => Err(ConnectError::InvalidRegistrationInput),
        Err(err) => Err(map_generic_http_error(err)),
    }
}

fn confirm_email(base: &str, token_hash: &Zeroizing<String>) -> Result<(), ConnectError> {
    let url = format!("{base}/v1/confirm");
    let body = json!({ "token_hash": token_hash.as_str() });
    match http::send_json_with_timeout::<Value, Value>(
        "POST",
        &url,
        None,
        Some(&body),
        CONNECT_TIMEOUT,
    ) {
        Ok(_) => Ok(()),
        Err(HttpError::Status {
            code: 401 | 400, ..
        }) => Err(ConnectError::InvalidConfirmationToken),
        Err(err) => Err(map_generic_http_error(err)),
    }
}

fn map_login_error(err: HttpError) -> ConnectError {
    match err {
        HttpError::Status {
            code: 401 | 400, ..
        } => ConnectError::InvalidCredentials,
        other => map_generic_http_error(other),
    }
}

fn map_generic_http_error(err: HttpError) -> ConnectError {
    match err {
        HttpError::Transport(msg) => ConnectError::Unreachable(msg),
        HttpError::Decode(msg) => ConnectError::ServerError {
            status: 502,
            code: Some("malformed_response".to_string()),
            message: format!("unexpected server response: {msg}"),
        },
        HttpError::Status { code, body_excerpt } => {
            let api_code = http::extract_error_code(&body_excerpt);
            ConnectError::ServerError {
                status: code,
                code: api_code.clone(),
                message: format!(
                    "accountd returned HTTP {code}{}",
                    api_code
                        .as_deref()
                        .map(|c| format!(" ({c})"))
                        .unwrap_or_default()
                ),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_env;
    use std::fs;

    #[test]
    fn parses_two_line_txt_and_preserves_password_spaces() {
        let input = "\u{feff}# comment\nuser@example.com\nmy pass with spaces \r\n";
        let parsed = parse_connect_input(input, ConnectMode::Login).unwrap();
        match parsed {
            ConnectInput::Credentials {
                email,
                password,
                confirm_token_hash,
            } => {
                assert_eq!(email, "user@example.com");
                assert_eq!(password.as_str(), "my pass with spaces ");
                assert!(confirm_token_hash.is_none());
            }
            other => panic!("unexpected parsed variant: {other:?}"),
        }
    }

    #[test]
    fn parses_key_value_english_and_chinese() {
        let input = "邮箱：User@Example.com\n密码：s3cr3t!#\n";
        let parsed = parse_connect_input(input, ConnectMode::Register).unwrap();
        match parsed {
            ConnectInput::Credentials { email, password, .. } => {
                assert_eq!(email, "User@Example.com");
                assert_eq!(password.as_str(), "s3cr3t!#");
            }
            other => panic!("unexpected parsed variant: {other:?}"),
        }
    }

    #[test]
    fn parses_single_line_jz_token_and_rejects_retired_prefix() {
        let tok = format!("jz_{}", "a".repeat(43));
        let parsed = parse_connect_input(&tok, ConnectMode::Login).unwrap();
        assert!(matches!(parsed, ConnectInput::Token(t) if t.as_str() == tok));

        let retired = parse_connect_input("fb_legacy_123", ConnectMode::Login).unwrap_err();
        assert_eq!(retired.code(), "E_TOKEN_KIND");
    }

    #[test]
    fn parses_confirm_link_fragment_and_query() {
        let url_frag = "https://jackyzhang.app/confirm#token_hash=abc123def456&type=signup";
        let parsed = parse_connect_input(url_frag, ConnectMode::Confirm).unwrap();
        assert!(matches!(parsed, ConnectInput::ConfirmOnly { token_hash } if token_hash.as_str() == "abc123def456"));

        let url_query = "https://jackyzhang.app/confirm?token_hash=qhash987654";
        let parsed2 = parse_connect_input(url_query, ConnectMode::Confirm).unwrap();
        assert!(matches!(parsed2, ConnectInput::ConfirmOnly { token_hash } if token_hash.as_str() == "qhash987654"));
    }

    #[test]
    fn rejects_non_loopback_http() {
        assert!(validate_accountd_base("http://account.jackyzhang.app").is_err());
        assert!(validate_accountd_base("https://account.jackyzhang.app/").is_ok());
        assert!(validate_accountd_base("http://127.0.0.1:8080").is_ok());
        assert!(validate_accountd_base("http://localhost:8080").is_ok());
    }

    #[test]
    fn password_login_creates_user_token_writes_0600_and_logs_out() {
        let _guard = test_env::lock();
        let tmp = tempfile::tempdir().unwrap();
        std::env::set_var(home::PLATFORM_HOME_ENV, tmp.path());

        let mut server = mockito::Server::new();
        let login_mock = server
            .mock("POST", "/v1/login")
            .with_status(200)
            .with_body(r#"{"access_token":"plat.jwt.tok","refresh_token":"rt_123","user":{"id":"11112222-3333-4444-5555-666677778888","email":"alice@example.com"}}"#)
            .create();
        let exchange_mock = server
            .mock("POST", "/v1/token/exchange")
            .match_header("authorization", "Bearer plat.jwt.tok")
            .match_body(mockito::Matcher::Json(json!({"aud":"portal","scopes":["read","write"]})))
            .with_status(200)
            .with_body(r#"{"access_token":"portal.jwt.tok","expires_in":300}"#)
            .create();
        let fake_jz = format!("jz_{}", "b".repeat(43));
        let create_mock = server
            .mock("POST", "/v1/api-tokens")
            .match_header("authorization", "Bearer portal.jwt.tok")
            .match_body(mockito::Matcher::Json(json!({"credential_kind":"user"})))
            .with_status(201)
            .with_body(format!(r#"{{"id":"tok1","token":"{fake_jz}"}}"#))
            .create();
        let logout_mock = server
            .mock("POST", "/v1/logout")
            .match_header("authorization", "Bearer plat.jwt.tok")
            .with_status(204)
            .create();

        let opts = ConnectOptions {
            accountd_base: server.url(),
            force: false,
        };
        let outcome = connect_from_str(
            "alice@example.com\nmy-secret-pw\n",
            ConnectMode::Login,
            &opts,
        )
        .unwrap();

        login_mock.assert();
        exchange_mock.assert();
        create_mock.assert();
        logout_mock.assert();

        match outcome {
            ConnectOutcome::Connected {
                token_source,
                token_prefix,
                email_masked,
                user_id_masked,
                ..
            } => {
                assert_eq!(token_source, TokenSource::Created);
                assert_eq!(token_prefix, "jz_****");
                assert_eq!(email_masked.as_deref(), Some("a***@example.com"));
                assert_eq!(user_id_masked.as_deref(), Some("1111…8888"));
            }
            other => panic!("unexpected outcome: {other:?}"),
        }
        assert_eq!(home::read_durable_token().unwrap().as_deref(), Some(fake_jz.as_str()));
        std::env::remove_var(home::PLATFORM_HOME_ENV);
    }

    #[test]
    fn password_login_reuses_existing_user_slot_and_ignores_admin_slot() {
        let _guard = test_env::lock();
        let tmp = tempfile::tempdir().unwrap();
        std::env::set_var(home::PLATFORM_HOME_ENV, tmp.path());

        let mut server = mockito::Server::new();
        let _login = server
            .mock("POST", "/v1/login")
            .with_status(200)
            .with_body(r#"{"access_token":"plat.jwt","user":{"id":"u1","email":"u@example.com"}}"#)
            .create();
        let _ex = server
            .mock("POST", "/v1/token/exchange")
            .with_status(200)
            .with_body(r#"{"access_token":"portal.jwt"}"#)
            .create();
        let _create = server
            .mock("POST", "/v1/api-tokens")
            .with_status(409)
            .with_body(r#"{"error":{"code":"credential_slot_exists"}}"#)
            .create();
        let _list = server
            .mock("GET", "/v1/api-tokens")
            .with_status(200)
            .with_body(r#"{"tokens":[{"id":"adm-1","credential_kind":"admin","is_active":true},{"id":"usr-old","credential_kind":"user","is_active":false},{"id":"usr-1","credential_kind":"user","is_active":true}]}"#)
            .create();
        let fake_jz = format!("jz_{}", "c".repeat(43));
        let reveal_mock = server
            .mock("POST", "/v1/api-tokens/usr-1/reveal")
            .with_status(200)
            .with_body(format!(r#"{{"token":"{fake_jz}"}}"#))
            .create();
        let logout_mock = server.mock("POST", "/v1/logout").with_status(204).create();

        let opts = ConnectOptions {
            accountd_base: server.url(),
            force: false,
        };
        let outcome = connect_from_str("u@example.com\npw123456\n", ConnectMode::Login, &opts).unwrap();
        reveal_mock.assert();
        logout_mock.assert();
        assert!(matches!(
            outcome,
            ConnectOutcome::Connected {
                token_source: TokenSource::ReusedExisting,
                ..
            }
        ));
        assert_eq!(home::read_durable_token().unwrap().as_deref(), Some(fake_jz.as_str()));
        std::env::remove_var(home::PLATFORM_HOME_ENV);
    }

    #[test]
    fn non_revealable_slot_fails_closed_without_revoke_and_logs_out() {
        let _guard = test_env::lock();
        let tmp = tempfile::tempdir().unwrap();
        std::env::set_var(home::PLATFORM_HOME_ENV, tmp.path());

        let mut server = mockito::Server::new();
        let _login = server
            .mock("POST", "/v1/login")
            .with_status(200)
            .with_body(r#"{"access_token":"plat.jwt"}"#)
            .create();
        let _ex = server
            .mock("POST", "/v1/token/exchange")
            .with_status(200)
            .with_body(r#"{"access_token":"portal.jwt"}"#)
            .create();
        let _create = server
            .mock("POST", "/v1/api-tokens")
            .with_status(409)
            .with_body(r#"{"error":{"code":"credential_slot_exists"}}"#)
            .create();
        let _list = server
            .mock("GET", "/v1/api-tokens")
            .with_status(200)
            .with_body(r#"{"tokens":[{"id":"usr-1","credential_kind":"user","is_active":true}]}"#)
            .create();
        let _reveal = server
            .mock("POST", "/v1/api-tokens/usr-1/reveal")
            .with_status(409)
            .with_body(r#"{"error":{"code":"token_not_revealable"}}"#)
            .create();
        let revoke_never = server.mock("POST", "/v1/api-tokens/usr-1/revoke").expect(0).create();
        let logout_mock = server.mock("POST", "/v1/logout").with_status(204).create();

        let opts = ConnectOptions {
            accountd_base: server.url(),
            force: false,
        };
        let err = connect_from_str("u@example.com\npw123456\n", ConnectMode::Login, &opts).unwrap_err();
        revoke_never.assert();
        logout_mock.assert();
        assert_eq!(err.code(), "token_not_revealable");
        assert_eq!(home::read_durable_token().unwrap(), None);
        std::env::remove_var(home::PLATFORM_HOME_ENV);
    }

    #[test]
    fn register_returns_confirmation_needed_and_duplicate_falls_back_to_login() {
        let _guard = test_env::lock();
        let tmp = tempfile::tempdir().unwrap();
        std::env::set_var(home::PLATFORM_HOME_ENV, tmp.path());

        let mut server = mockito::Server::new();
        let reg_new = server
            .mock("POST", "/v1/register")
            .with_status(200)
            .with_body(r#"{"status":"confirmation_sent"}"#)
            .create();
        let opts = ConnectOptions {
            accountd_base: server.url(),
            force: false,
        };
        let out = connect_from_str("new@example.com\npw123456\n", ConnectMode::Register, &opts).unwrap();
        reg_new.assert();
        assert!(matches!(out, ConnectOutcome::NeedsEmailConfirmation { .. }));
        assert_eq!(home::read_durable_token().unwrap(), None);

        // Now test 409 duplicate email falling back seamlessly to login
        let _reg_dup = server
            .mock("POST", "/v1/register")
            .with_status(409)
            .with_body(r#"{"error":{"code":"email_already_registered"}}"#)
            .create();
        let _login = server
            .mock("POST", "/v1/login")
            .with_status(200)
            .with_body(r#"{"access_token":"plat.jwt","user":{"id":"u2","email":"dup@example.com"}}"#)
            .create();
        let _ex = server
            .mock("POST", "/v1/token/exchange")
            .with_status(200)
            .with_body(r#"{"access_token":"portal.jwt"}"#)
            .create();
        let fake_jz = format!("jz_{}", "d".repeat(43));
        let _create = server
            .mock("POST", "/v1/api-tokens")
            .with_status(201)
            .with_body(format!(r#"{{"id":"t2","token":"{fake_jz}"}}"#))
            .create();
        let _logout = server.mock("POST", "/v1/logout").with_status(204).create();

        let out2 = connect_from_str("dup@example.com\npw123456\n", ConnectMode::Register, &opts).unwrap();
        match out2 {
            ConnectOutcome::Connected { action, .. } => {
                assert_eq!(action, "logged_in_existing_account");
            }
            other => panic!("unexpected outcome: {other:?}"),
        }
        assert_eq!(home::read_durable_token().unwrap().as_deref(), Some(fake_jz.as_str()));
        std::env::remove_var(home::PLATFORM_HOME_ENV);
    }

    #[test]
    fn failed_login_never_overwrites_existing_valid_user_json() {
        let _guard = test_env::lock();
        let tmp = tempfile::tempdir().unwrap();
        std::env::set_var(home::PLATFORM_HOME_ENV, tmp.path());

        let existing_jz = format!("jz_{}", "e".repeat(43));
        home::write_durable_token(&existing_jz).unwrap();

        let mut server = mockito::Server::new();
        let _login = server
            .mock("POST", "/v1/login")
            .with_status(401)
            .with_body(r#"{"error":{"code":"invalid_credentials","message":"wrong password_secret_val"}}"#)
            .create();

        let opts = ConnectOptions {
            accountd_base: server.url(),
            force: true,
        };
        let err = connect_from_str(
            "user@example.com\nwrong_pw_never_echo\n",
            ConnectMode::Login,
            &opts,
        )
        .unwrap_err();
        assert_eq!(err.code(), "invalid_credentials");
        assert!(!err.to_string().contains("wrong_pw_never_echo"));
        assert_eq!(
            home::read_durable_token().unwrap().as_deref(),
            Some(existing_jz.as_str())
        );
        // Also ensure file still exists
        assert!(fs::metadata(home::Home::resolve().unwrap().user_token_path()).is_ok());
        std::env::remove_var(home::PLATFORM_HOME_ENV);
    }
}
