//! Tell-Jacky submit with mandatory local mirror.

use crate::auth::{self, AuthError};
use crate::home::{self, Home};
use crate::http::HttpError;
use crate::identity::PluginIdentity;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::io;
use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FeedbackType {
    #[serde(rename = "feature-request")]
    FeatureRequest,
    #[serde(rename = "bug-report")]
    BugReport,
    #[serde(rename = "knowledge-tip")]
    KnowledgeTip,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeedbackDraft {
    #[serde(rename = "type")]
    pub kind: FeedbackType,
    pub title: String,
    pub description: String,
    pub idempotency_key: String,
    pub client_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FeedbackOutcome {
    Delivered { id: String },
    LocalMirrorOnly { reason: String },
}

#[derive(Debug, Error)]
pub enum TellJackyError {
    #[error("{0}")]
    Auth(#[from] AuthError),
    #[error("{0}")]
    Home(#[from] io::Error),
    #[error("local feedback mirror failed: {0}")]
    Mirror(String),
    #[error("diagnostic upload failed: {0}")]
    Diagnostic(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlushSummary {
    pub attempted: usize,
    pub delivered: usize,
    pub remaining: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct MirrorEntry {
    id: String,
    #[serde(rename = "type")]
    kind: String,
    title: String,
    description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    status: Option<String>,
    delivery: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    created_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    idempotency_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    client_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    context: Option<Value>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct MirrorStore {
    #[serde(default)]
    items: Vec<MirrorEntry>,
}

pub fn submit(
    identity: &PluginIdentity,
    accountd_base: &str,
    draft: FeedbackDraft,
) -> Result<FeedbackOutcome, TellJackyError> {
    submit_via(identity, accountd_base, draft, |url, body| {
        auth::post_product_json(identity, accountd_base, url, body)
    })
}

/// [`submit`] for a device-proof audience: the post carries `Authorization: DPoP`
/// and a per-request proof. A refusal such as `device_unapproved` becomes the
/// local-mirror reason; callers that want a readable seat message bind first.
#[cfg(feature = "device-proof")]
pub fn submit_with_device(
    identity: &PluginIdentity,
    accountd_base: &str,
    key: &crate::device_proof::DeviceKey,
    draft: FeedbackDraft,
) -> Result<FeedbackOutcome, TellJackyError> {
    submit_via(identity, accountd_base, draft, |url, body| {
        crate::device_proof::send(identity, accountd_base, key, "POST", url, Some(body))
            .map_err(crate::device_proof::into_auth_error)
    })
}

fn submit_via<F>(
    identity: &PluginIdentity,
    accountd_base: &str,
    draft: FeedbackDraft,
    post: F,
) -> Result<FeedbackOutcome, TellJackyError>
where
    F: Fn(&str, &Value) -> Result<crate::http::Response<Value>, AuthError>,
{
    let base = accountd_base.trim_end_matches('/');
    let path = format!("/v1/products/{}/feedback", identity.plugin_id);
    let url = format!("{base}{path}");
    let context = draft.context.clone().unwrap_or_else(|| {
        json!({
            "product": identity.plugin_id,
            "plugin_id": identity.plugin_id,
            "source": format!("{}-cli", identity.plugin_id),
        })
    });
    let mut body = json!({
        "type": serde_json::to_value(draft.kind).unwrap(),
        "title": draft.title,
        "description": draft.description,
        "idempotency_key": draft.idempotency_key,
        "client_version": draft.client_version,
        "context": context,
        "product": identity.plugin_id,
    });
    if let Some(url) = &draft.url {
        body["url"] = json!(url);
    }

    match post(&url, &body) {
        Ok(response) => {
            let id = response
                .body
                .get("id")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
                .map(str::to_string);
            if let Some(id) = id {
                mirror_local(identity, &draft, Some(&id), "accountd")?;
                Ok(FeedbackOutcome::Delivered { id })
            } else {
                let reason = "accountd response missing id".to_string();
                mirror_local(identity, &draft, None, "local_mirror")?;
                Ok(FeedbackOutcome::LocalMirrorOnly { reason })
            }
        }
        Err(AuthError::Unauthorized) => {
            mirror_local(identity, &draft, None, "local_mirror")?;
            Ok(FeedbackOutcome::LocalMirrorOnly {
                reason: "accountd rejected the credential".to_string(),
            })
        }
        Err(AuthError::Http(HttpError::Status { code, body_excerpt })) => {
            let reason = format!("HTTP {code}: {body_excerpt}");
            mirror_local(identity, &draft, None, "local_mirror")?;
            Ok(FeedbackOutcome::LocalMirrorOnly { reason })
        }
        Err(AuthError::Http(HttpError::Transport(message) | HttpError::Decode(message))) => {
            mirror_local(identity, &draft, None, "local_mirror")?;
            Ok(FeedbackOutcome::LocalMirrorOnly { reason: message })
        }
        Err(error) => {
            let reason = error.to_string();
            mirror_local(identity, &draft, None, "local_mirror")?;
            Ok(FeedbackOutcome::LocalMirrorOnly { reason })
        }
    }
}

fn mirror_local(
    identity: &PluginIdentity,
    draft: &FeedbackDraft,
    delivered_id: Option<&str>,
    delivery: &str,
) -> Result<(), TellJackyError> {
    let home = Home::resolve()?;
    home.ensure_plugin_runtime(identity.plugin_id)?;
    let path = home.feedback_mirror_path(identity.plugin_id);
    let mut store = load_mirror(&path).unwrap_or_default();
    let id = delivered_id
        .map(str::to_string)
        .unwrap_or_else(|| format!("local-{}", draft.idempotency_key));
    store.items.push(MirrorEntry {
        id,
        kind: feedback_type_str(&draft.kind).to_string(),
        title: draft.title.clone(),
        description: draft.description.clone(),
        status: Some("received".to_string()),
        delivery: delivery.to_string(),
        created_at: Some(chrono::Utc::now().timestamp()),
        idempotency_key: Some(draft.idempotency_key.clone()),
        client_version: Some(draft.client_version.clone()),
        url: draft.url.clone(),
        context: draft.context.clone(),
    });
    let bytes = serde_json::to_vec_pretty(&store)
        .map_err(|error| TellJackyError::Mirror(error.to_string()))?;
    home::write_private_file(&path, &bytes).map_err(TellJackyError::Home)?;
    Ok(())
}

/// Retry any locally mirrored feedback items (`delivery == "local_mirror"`)
/// against `accountd`, updating delivered entries in place.
pub fn flush_local_mirror(
    identity: &PluginIdentity,
    accountd_base: &str,
) -> Result<FlushSummary, TellJackyError> {
    flush_local_mirror_via(identity, accountd_base, |url, body| {
        auth::post_product_json(identity, accountd_base, url, body)
    })
}

#[cfg(feature = "device-proof")]
pub fn flush_local_mirror_with_device(
    identity: &PluginIdentity,
    accountd_base: &str,
    key: &crate::device_proof::DeviceKey,
) -> Result<FlushSummary, TellJackyError> {
    flush_local_mirror_via(identity, accountd_base, |url, body| {
        crate::device_proof::send(identity, accountd_base, key, "POST", url, Some(body))
            .map_err(crate::device_proof::into_auth_error)
    })
}

fn flush_local_mirror_via<F>(
    identity: &PluginIdentity,
    accountd_base: &str,
    post: F,
) -> Result<FlushSummary, TellJackyError>
where
    F: Fn(&str, &Value) -> Result<crate::http::Response<Value>, AuthError>,
{
    let home = Home::resolve()?;
    let path = home.feedback_mirror_path(identity.plugin_id);
    let mut store = load_mirror(&path).map_err(TellJackyError::Home)?;
    let base = accountd_base.trim_end_matches('/');
    let url = format!("{base}/v1/products/{}/feedback", identity.plugin_id);

    let mut summary = FlushSummary {
        attempted: 0,
        delivered: 0,
        remaining: 0,
    };

    for entry in &mut store.items {
        if entry.delivery != "local_mirror" {
            continue;
        }
        summary.attempted += 1;
        let idem = entry
            .idempotency_key
            .clone()
            .filter(|k| !k.trim().is_empty())
            .or_else(|| entry.id.strip_prefix("local-").map(str::to_string));
        let Some(idem) = idem.filter(|k| !k.trim().is_empty()) else {
            summary.remaining += 1;
            continue;
        };
        let context = entry.context.clone().unwrap_or_else(|| {
            json!({
                "product": identity.plugin_id,
                "plugin_id": identity.plugin_id,
                "source": format!("{}-cli", identity.plugin_id),
            })
        });
        let mut body = json!({
            "type": entry.kind,
            "title": entry.title,
            "description": entry.description,
            "idempotency_key": idem,
            "context": context,
            "product": identity.plugin_id,
        });
        if let Some(cv) = entry.client_version.as_deref().filter(|s| !s.is_empty()) {
            body["client_version"] = json!(cv);
        }
        if let Some(u) = entry.url.as_deref().filter(|s| !s.is_empty()) {
            body["url"] = json!(u);
        }
        match post(&url, &body) {
            Ok(resp) => {
                if let Some(id) = resp
                    .body
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|id| !id.is_empty())
                {
                    entry.id = id.to_string();
                    entry.delivery = "accountd".to_string();
                    entry.idempotency_key = Some(idem);
                    summary.delivered += 1;
                } else {
                    summary.remaining += 1;
                }
            }
            Err(_) => {
                summary.remaining += 1;
            }
        }
    }

    if summary.delivered > 0 {
        home.ensure_plugin_runtime(identity.plugin_id)?;
        let bytes = serde_json::to_vec_pretty(&store)
            .map_err(|error| TellJackyError::Mirror(error.to_string()))?;
        home::write_private_file(&path, &bytes).map_err(TellJackyError::Home)?;
    }

    Ok(summary)
}

/// Upload a confirmed, locally scrubbed diagnostic stack trace for an existing
/// Tell Jacky feedback ticket. Fails closed when `confirmed == false`, when
/// content exceeds 64 KiB, or when scrubbed content is empty.
pub fn upload_diagnostic(
    identity: &PluginIdentity,
    accountd_base: &str,
    feedback_id: &str,
    raw_content: &str,
    confirmed: bool,
) -> Result<String, TellJackyError> {
    upload_diagnostic_via(
        identity,
        accountd_base,
        feedback_id,
        raw_content,
        confirmed,
        |url, body| auth::post_product_json(identity, accountd_base, url, body),
    )
}

#[cfg(feature = "device-proof")]
pub fn upload_diagnostic_with_device(
    identity: &PluginIdentity,
    accountd_base: &str,
    key: &crate::device_proof::DeviceKey,
    feedback_id: &str,
    raw_content: &str,
    confirmed: bool,
) -> Result<String, TellJackyError> {
    upload_diagnostic_via(
        identity,
        accountd_base,
        feedback_id,
        raw_content,
        confirmed,
        |url, body| {
            crate::device_proof::send(identity, accountd_base, key, "POST", url, Some(body))
                .map_err(crate::device_proof::into_auth_error)
        },
    )
}

fn upload_diagnostic_via<F>(
    identity: &PluginIdentity,
    accountd_base: &str,
    feedback_id: &str,
    raw_content: &str,
    confirmed: bool,
    post: F,
) -> Result<String, TellJackyError>
where
    F: Fn(&str, &Value) -> Result<crate::http::Response<Value>, AuthError>,
{
    if !confirmed {
        return Err(TellJackyError::Diagnostic(
            "explicit user confirmation is required".into(),
        ));
    }
    let fid = feedback_id.trim();
    if fid.is_empty() {
        return Err(TellJackyError::Diagnostic("feedback_id is required".into()));
    }
    if raw_content.len() > 65_536 {
        return Err(TellJackyError::Diagnostic(
            "diagnostic content exceeds 64 KiB limit".into(),
        ));
    }
    let scrubbed = crate::signals::diagnostics::scrub_text(raw_content, 65_536);
    if scrubbed.trim().is_empty() {
        return Err(TellJackyError::Diagnostic(
            "diagnostic content is empty after scrubbing".into(),
        ));
    }
    let base = accountd_base.trim_end_matches('/');
    let url = format!("{base}/v1/products/{}/feedback/{fid}/diagnostic", identity.plugin_id);
    let body = json!({
        "content": scrubbed,
        "confirmed": true,
    });
    let resp = post(&url, &body)?;
    resp.body
        .get("attachment_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .ok_or_else(|| {
            TellJackyError::Diagnostic("accountd response missing attachment_id".into())
        })
}

fn load_mirror(path: &std::path::Path) -> Result<MirrorStore, io::Error> {
    if !path.is_file() {
        return Ok(MirrorStore::default());
    }
    let raw = fs::read_to_string(path)?;
    serde_json::from_str(&raw).map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("parse feedback mirror: {error}"),
        )
    })
}

fn feedback_type_str(kind: &FeedbackType) -> &'static str {
    match kind {
        FeedbackType::FeatureRequest => "feature-request",
        FeedbackType::BugReport => "bug-report",
        FeedbackType::KnowledgeTip => "knowledge-tip",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::{AuthMode, PluginIdentity};
    use crate::test_env;

    const IDENTITY: PluginIdentity = PluginIdentity {
        plugin_id: "anydoc",
        aud: Some("anydoc"),
        auth_mode: AuthMode::Exchange,
        product_scopes: &["read", "write"],
    };

    fn draft() -> FeedbackDraft {
        FeedbackDraft {
            kind: FeedbackType::BugReport,
            title: "title".into(),
            description: "desc".into(),
            idempotency_key: "idem-1".into(),
            client_version: "0.1.0".into(),
            url: None,
            context: None,
        }
    }

    fn auth_test_jwt(aud: &str, issuer: &str) -> String {
        use base64::engine::general_purpose::URL_SAFE_NO_PAD;
        use base64::Engine as _;
        let header = URL_SAFE_NO_PAD.encode(r#"{"alg":"ES256","typ":"JWT"}"#);
        let iat = chrono::Utc::now().timestamp();
        let exp = iat + 120;
        let payload = format!(r#"{{"aud":"{aud}","iss":"{issuer}","iat":{iat},"exp":{exp}}}"#);
        let body = URL_SAFE_NO_PAD.encode(payload);
        format!("{header}.{body}.sig")
    }

    #[test]
    fn delivered_with_accountd_mirror() {
        test_env::with_home("jz_tell_jacky", |_tmp, mut server| {
            let issuer = server.url();
            let jwt = auth_test_jwt("anydoc", &issuer);
            server
                .mock("POST", "/v1/token/exchange")
                .with_status(200)
                .with_body(format!(r#"{{"access_token":"{jwt}"}}"#))
                .create();
            let feedback = server
                .mock("POST", "/v1/products/anydoc/feedback")
                .with_status(201)
                .with_body(r#"{"id":"fb_123","status":"received"}"#)
                .create();
            let outcome = submit(&IDENTITY, &issuer, draft()).unwrap();
            feedback.assert();
            assert_eq!(
                outcome,
                FeedbackOutcome::Delivered {
                    id: "fb_123".into()
                }
            );
            let home = Home::resolve().unwrap();
            let store: MirrorStore = serde_json::from_str(
                &fs::read_to_string(home.feedback_mirror_path("anydoc")).unwrap(),
            )
            .unwrap();
            assert_eq!(store.items.last().unwrap().delivery, "accountd");
        });
    }

    #[test]
    fn server_error_local_mirror_only() {
        test_env::with_home("jz_tell_jacky", |_tmp, mut server| {
            let issuer = server.url();
            let jwt = auth_test_jwt("anydoc", &issuer);
            server
                .mock("POST", "/v1/token/exchange")
                .with_status(200)
                .with_body(format!(r#"{{"access_token":"{jwt}"}}"#))
                .create();
            server
                .mock("POST", "/v1/products/anydoc/feedback")
                .with_status(503)
                .with_body("busy")
                .create();
            let outcome = submit(&IDENTITY, &issuer, draft()).unwrap();
            assert!(matches!(outcome, FeedbackOutcome::LocalMirrorOnly { .. }));
            let home = Home::resolve().unwrap();
            let store: MirrorStore = serde_json::from_str(
                &fs::read_to_string(home.feedback_mirror_path("anydoc")).unwrap(),
            )
            .unwrap();
            assert_eq!(store.items.last().unwrap().delivery, "local_mirror");
        });
    }

    #[test]
    fn network_down_local_mirror() {
        test_env::with_home("jz_tell_jacky", |_tmp, _server| {
            let outcome = submit(&IDENTITY, "http://127.0.0.1:1", draft()).unwrap();
            assert!(matches!(outcome, FeedbackOutcome::LocalMirrorOnly { .. }));
            assert!(!matches!(outcome, FeedbackOutcome::Delivered { .. }));
        });
    }

    #[test]
    fn flush_local_mirror_retries_legacy_and_new_entries() {
        test_env::with_home("jz_tell_jacky", |_tmp, mut server| {
            let home = Home::resolve().unwrap();
            home.ensure_plugin_runtime("anydoc").unwrap();
            let path = home.feedback_mirror_path("anydoc");
            // Legacy entry omits idempotency_key/client_version/url/context.
            let legacy_json = r#"{
  "items": [
    {
      "id": "local-legacy-idem-1",
      "type": "bug-report",
      "title": "legacy offline report",
      "description": "failed offline",
      "status": "received",
      "delivery": "local_mirror",
      "created_at": 1700000000
    }
  ]
}"#;
            home::write_private_file(&path, legacy_json.as_bytes()).unwrap();

            let issuer = server.url();
            let jwt = auth_test_jwt("anydoc", &issuer);
            server
                .mock("POST", "/v1/token/exchange")
                .with_status(200)
                .with_body(format!(r#"{{"access_token":"{jwt}"}}"#))
                .create();
            let fb_mock = server
                .mock("POST", "/v1/products/anydoc/feedback")
                .with_status(201)
                .with_body(r#"{"id":"fb_flushed_1","status":"received"}"#)
                .create();

            let summary = flush_local_mirror(&IDENTITY, &issuer).unwrap();
            fb_mock.assert();
            assert_eq!(
                summary,
                FlushSummary {
                    attempted: 1,
                    delivered: 1,
                    remaining: 0,
                }
            );
            let store = load_mirror(&path).unwrap();
            assert_eq!(store.items[0].id, "fb_flushed_1");
            assert_eq!(store.items[0].delivery, "accountd");
            assert_eq!(
                store.items[0].idempotency_key.as_deref(),
                Some("legacy-idem-1")
            );
        });
    }

    #[test]
    fn upload_diagnostic_validates_scrubs_and_posts() {
        test_env::with_home("jz_tell_jacky", |_tmp, mut server| {
            let issuer = server.url();
            // Fails closed without user confirmation.
            let err = upload_diagnostic(&IDENTITY, &issuer, "fb_1", "panic trace", false)
                .unwrap_err();
            assert!(matches!(err, TellJackyError::Diagnostic(_)));

            // Rejects >64 KiB payload.
            let huge = "a".repeat(65_537);
            let err = upload_diagnostic(&IDENTITY, &issuer, "fb_1", &huge, true).unwrap_err();
            assert!(matches!(err, TellJackyError::Diagnostic(_)));

            let jwt = auth_test_jwt("anydoc", &issuer);
            server
                .mock("POST", "/v1/token/exchange")
                .with_status(200)
                .with_body(format!(r#"{{"access_token":"{jwt}"}}"#))
                .create();
            let diag_mock = server
                .mock("POST", "/v1/products/anydoc/feedback/fb_1/diagnostic")
                .match_body(mockito::Matcher::PartialJson(json!({
                    "confirmed": true,
                    "content": "crash at ~/app.rs token=[redacted]",
                })))
                .with_status(201)
                .with_body(r#"{"attachment_id":"att-123"}"#)
                .create();

            let att = upload_diagnostic(
                &IDENTITY,
                &issuer,
                "fb_1",
                "crash at /Users/alice/app.rs token=jz_secret_value",
                true,
            )
            .unwrap();
            diag_mock.assert();
            assert_eq!(att, "att-123");
        });
    }
}
