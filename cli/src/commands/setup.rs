use crate::client::ApiClient;
use crate::config::{self, Config};
use crate::output;
use anyhow::{bail, Context, Result};
use jz_plugin_common::connect::{connect_from_str, ConnectMode, ConnectOptions, ConnectOutcome};
use serde_json::json;
use std::io::{self, IsTerminal, Read, Write};

pub struct LoginRequest {
    pub token_stdin: bool,
    pub credentials_stdin: bool,
    pub register: bool,
    pub confirm_stdin: bool,
    pub force: bool,
    pub base_url: Option<String>,
}

pub fn login(req: LoginRequest) -> Result<()> {
    if !req.token_stdin && !req.credentials_stdin && !req.register && !req.confirm_stdin {
        bail!("login requires --token-stdin");
    }
    if req.token_stdin && (req.credentials_stdin || req.register || req.confirm_stdin) {
        bail!("--token-stdin cannot be combined with --credentials-stdin, --register, or --confirm-stdin");
    }
    if req.confirm_stdin && (req.credentials_stdin || req.register) {
        bail!("--confirm-stdin cannot be combined with --credentials-stdin or --register");
    }

    if req.token_stdin {
        return login_from_stdin(true, req.base_url);
    }

    let mode = if req.confirm_stdin {
        ConnectMode::Confirm
    } else if req.register {
        ConnectMode::Register
    } else {
        ConnectMode::Login
    };

    let raw = read_connect_stdin()?;
    let accountd_base = config::resolve_accountd_url();
    let base_url = config::resolve_base_url(req.base_url, None);
    let opts = ConnectOptions {
        accountd_base,
        force: req.force,
    };
    let outcome = connect_from_str(&raw, mode, &opts).map_err(|err| anyhow::anyhow!("{err}"))?;
    if matches!(
        outcome,
        ConnectOutcome::Connected { .. } | ConnectOutcome::AlreadyConfigured { .. }
    ) {
        config::save_config(None, &base_url)?;
    }
    let mut payload = serde_json::to_value(&outcome)?;
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("base_url".into(), json!(base_url));
    }
    output::print_json(&payload)
}

fn read_connect_stdin() -> Result<String> {
    let mut bytes = Vec::new();
    io::stdin()
        .take(8193)
        .read_to_end(&mut bytes)
        .context("reading connect input from standard input")?;
    if bytes.len() > 8192 {
        bail!("connect input exceeds the safety limit");
    }
    String::from_utf8(bytes).context("connect input must be UTF-8")
}

/// `easybooks login --token-stdin [--base-url <url>]`
///
/// Persists `{ base_url }` to ~/.jackyzhang.app/easybooks/config.json (mode 0600).
/// The portal token goes to the shared user slot, never this file.
/// The key is the user's personal EasyBooks API key; it both authenticates and
/// identifies the user, so there is no owner id to capture. The key is never
/// echoed — output reports the masked form only.
///
/// The persisted `base_url` is resolved through the documented precedence
/// (contract §6): `--base-url` arg → `$EASYBOOKS_API_URL` env → DEFAULT (PROD).
/// `base_url_arg` is `None` when `--base-url` was not passed (the clap default
/// is intentionally dropped) so the env tier is honoured before falling back to
/// PROD. The config-file tier is `None` here because login is *writing* the
/// file and must not read a stale value back.
pub fn login_from_stdin(token_stdin: bool, base_url_arg: Option<String>) -> Result<()> {
    if !token_stdin {
        bail!("login requires --token-stdin");
    }
    let token = read_token()?;
    if token.is_empty() || token.chars().any(char::is_whitespace) {
        bail!("token input must contain exactly one non-empty line");
    }
    if !token.starts_with("jz_") {
        bail!("EasyBooks login accepts only platform jz_ credentials; eb_live_ keys are retired");
    }
    let base_url = config::resolve_base_url(base_url_arg, None);
    config::save(&token, &base_url)?;
    output::print_json(&json!({
        "status": "ok",
        "path": "~/.jackyzhang.app/token/user.json",
        "base_url": base_url,
        "auth_kind": "exchange",
        "api_key_masked": config::mask_key(&token),
    }))
}

fn read_token() -> Result<String> {
    let token = if io::stdin().is_terminal() {
        eprint!("EasyBooks API key: ");
        io::stderr().flush().context("showing API key prompt")?;
        rpassword::read_password().context("reading hidden API key from terminal")?
    } else {
        let mut bytes = Vec::new();
        io::stdin()
            .take(4097)
            .read_to_end(&mut bytes)
            .context("reading API key from standard input")?;
        if bytes.len() > 4096 {
            bail!("API key input exceeds the safety limit");
        }
        String::from_utf8(bytes).context("API key input must be UTF-8")?
    };
    let token = token
        .strip_suffix('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .unwrap_or(&token)
        .to_string();
    if token.len() > 4096 {
        bail!("API key input exceeds the safety limit");
    }
    Ok(token)
}

/// `easybooks whoami` → GET /api/integrations/whoami.
/// Reports the configured base_url + the user id and scope echoed by the backend
/// + the masked key.
pub fn whoami(client: &ApiClient, cfg: &Config) -> Result<()> {
    let backend = client.get("/api/integrations/whoami", vec![])?;
    let user_id = backend
        .get("user_id")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let email = backend
        .get("email")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.to_string());
    let scope = backend
        .get("scope")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let mut payload = json!({
        "base_url": cfg.base_url,
        "user_id": user_id,
        "scope": scope,
        "api_key_masked": cfg.api_key_masked(),
    });
    if let Some(email) = email {
        payload
            .as_object_mut()
            .expect("whoami payload is an object")
            .insert("email".into(), json!(email));
    }
    output::print_json(&payload)
}
