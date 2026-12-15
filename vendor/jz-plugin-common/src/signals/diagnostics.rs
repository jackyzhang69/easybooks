//! Bounded reserved Product Signals properties. Sanitization runs at serialization,
//! including when callers populate the public `Event::properties` map directly.

use super::Event;
use serde::Serialize;
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::collections::HashMap;
use std::time::Instant;

mod scrub;
use scrub::text;

const RESERVED: [&str; 5] = [
    "error_message",
    "error_stack",
    "metadata",
    "context",
    "steps",
];
const METADATA: [&str; 9] = [
    "os",
    "os_version",
    "arch",
    "plugin_version",
    "client_version",
    "host_app",
    "host_app_version",
    "locale",
    "input_summary",
];

/// Optional client facts; unset fields never serialize as null.
#[derive(Debug, Clone, Default, Serialize)]
pub struct ClientMetadata {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub os: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub os_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub arch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plugin_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_app: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_app_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub locale: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_summary: Option<String>,
}

impl ClientMetadata {
    /// No subprocesses, network, or panics. OS version is best-effort from a
    /// small system file; unsupported platforms leave it unset.
    pub fn detect(plugin_version: impl Into<String>) -> Self {
        Self {
            os: Some(
                match std::env::consts::OS {
                    "macos" => "macOS",
                    "windows" => "Windows",
                    "linux" => "Linux",
                    "ios" => "iOS",
                    "android" => "Android",
                    other => other,
                }
                .into(),
            ),
            arch: Some(std::env::consts::ARCH.into()),
            plugin_version: Some(plugin_version.into()),
            os_version: os_version(),
            ..Self::default()
        }
    }
}

fn os_version() -> Option<String> {
    use std::io::Read;
    let path = if cfg!(target_os = "macos") {
        "/System/Library/CoreServices/SystemVersion.plist"
    } else if cfg!(target_os = "linux") {
        "/proc/sys/kernel/osrelease"
    } else {
        return None;
    };
    let mut content = String::new();
    std::fs::File::open(path)
        .ok()?
        .take(8192)
        .read_to_string(&mut content)
        .ok()?;
    if cfg!(target_os = "macos") {
        let (_, tail) = content.split_once("<key>ProductVersion</key>")?;
        let (_, tail) = tail.split_once("<string>")?;
        Some(tail.split_once("</string>")?.0.trim().into())
    } else {
        Some(content.trim().into())
    }
}

/// One timed operation. Invalid durations and empty names/statuses are omitted
/// at the Event serialization boundary, rather than rejecting the whole event.
#[derive(Debug, Clone, Serialize)]
pub struct Step {
    pub name: String,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl Step {
    pub fn new(name: impl Into<String>, status: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            status: status.into(),
            duration_ms: None,
            error_code: None,
            detail: None,
        }
    }
    pub fn with_duration_ms(mut self, duration_ms: f64) -> Self {
        self.duration_ms = (duration_ms.is_finite() && duration_ms >= 0.0).then_some(duration_ms);
        self
    }
    pub fn with_error_code(mut self, code: impl Into<String>) -> Self {
        self.error_code = Some(code.into());
        self
    }
    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }
}

/// Start before an operation, then finish with its observed status.
#[derive(Debug)]
pub struct StepRecorder {
    name: String,
    started: Instant,
}
impl StepRecorder {
    pub fn start(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            started: Instant::now(),
        }
    }
    pub fn finish(self, status: impl Into<String>) -> Step {
        Step::new(self.name, status).with_duration_ms(self.started.elapsed().as_secs_f64() * 1000.0)
    }
}

/// Keeps at most 50 sub-steps; excess records are dropped.
#[derive(Debug, Clone, Default)]
pub struct Steps {
    steps: Vec<Step>,
}
impl Steps {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn push(&mut self, step: Step) {
        if self.steps.len() < 50 {
            self.steps.push(step);
        }
    }
}
impl From<Steps> for Vec<Step> {
    fn from(steps: Steps) -> Self {
        steps.steps
    }
}

impl Event {
    /// Display plus at most 16 source links (including cyclic source chains).
    pub fn with_error(self, error: &dyn std::error::Error) -> Self {
        use std::fmt::Write;
        let mut message = error.to_string();
        let mut source = error.source();
        for _ in 0..16 {
            let Some(cause) = source else { break };
            let _ = write!(message, ": {cause}");
            source = cause.source();
        }
        self.with_error_message(message)
    }
    pub fn with_error_message(mut self, message: impl Into<String>) -> Self {
        self.properties
            .insert("error_message".into(), Value::String(message.into()));
        self
    }
    pub fn with_backtrace(self, backtrace: &std::backtrace::Backtrace) -> Self {
        self.with_error_stack(backtrace.to_string())
    }
    pub fn with_error_stack(mut self, stack: impl Into<String>) -> Self {
        self.properties
            .insert("error_stack".into(), Value::String(stack.into()));
        self
    }
    pub fn with_metadata(mut self, metadata: ClientMetadata) -> Self {
        // Serialization of this string-only type cannot fail.
        if let Ok(value) = serde_json::to_value(metadata) {
            self.properties.insert("metadata".into(), value);
        }
        self
    }
    pub fn with_context(mut self, context: impl Into<Value>) -> Self {
        self.properties.insert("context".into(), context.into());
        self
    }
    pub fn with_steps(mut self, steps: impl Into<Vec<Step>>) -> Self {
        let mut steps = steps.into();
        steps.truncate(50);
        if let Ok(value) = serde_json::to_value(steps) {
            self.properties.insert("steps".into(), value);
        }
        self
    }
}

pub(crate) fn scrub_text(input: &str, cap: usize) -> String {
    text(input, cap)
}

/// Build a scrubbed `runtime_error` v1 event matching `accountd`'s schema.
#[allow(clippy::too_many_arguments)]
pub fn runtime_error_event(
    plugin_id: &str,
    platform_user_id: &str,
    surface: &str,
    component: &str,
    error_code: &str,
    error_message: &str,
    error_stack: Option<&str>,
    app_version: &str,
) -> Event {
    let mut ev = Event::new(
        plugin_id,
        "runtime_error",
        platform_user_id,
        format!("rt-{}", uuid::Uuid::new_v4()),
    );
    ev.outcome = Some("failed".to_string());
    if !error_code.trim().is_empty() {
        ev.error_code = Some(error_code.trim().to_string());
    }
    if !app_version.trim().is_empty() {
        ev.app_version = Some(app_version.trim().to_string());
    }
    ev.properties
        .insert("outcome".into(), Value::String("failed".into()));
    ev.properties
        .insert("surface".into(), Value::String(surface.into()));
    ev.properties
        .insert("component".into(), Value::String(component.into()));
    ev.properties
        .insert("failure_owner".into(), Value::String("service".into()));
    let mut ev = ev
        .with_metadata(ClientMetadata::detect(app_version))
        .with_error_message(error_message);
    if let Some(stack) = error_stack.filter(|s| !s.trim().is_empty()) {
        ev = ev.with_error_stack(stack);
    }
    ev
}

/// Format and scrub a panic payload + backtrace for safe telemetry/logging.
pub fn format_panic_info(info: &std::panic::PanicHookInfo<'_>) -> (String, String) {
    let payload = if let Some(s) = info.payload().downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = info.payload().downcast_ref::<String>() {
        s.clone()
    } else {
        "panic".to_string()
    };
    let loc = info
        .location()
        .map(|l| format!(" at {}:{}", l.file(), l.line()))
        .unwrap_or_default();
    let msg = text(&format!("{payload}{loc}"), 2048);
    let bt = std::backtrace::Backtrace::force_capture().to_string();
    let stack = text(&format!("panic{loc}\n{bt}"), 8192);
    (msg, stack)
}

pub(super) fn properties(event: &Event) -> Cow<'_, HashMap<String, Value>> {
    if !event
        .properties
        .keys()
        .any(|key| RESERVED.iter().any(|name| key.eq_ignore_ascii_case(name)))
    {
        return Cow::Borrowed(&event.properties);
    }
    let mut result = HashMap::with_capacity(event.properties.len());
    // Normalize borrowed diagnostics rather than cloning oversized raw trees.
    for (key, value) in &event.properties {
        if !RESERVED.iter().any(|name| key.eq_ignore_ascii_case(name)) {
            result.insert(key.clone(), value.clone());
        }
    }
    let error = event
        .error_code
        .as_ref()
        .is_some_and(|s| !s.trim().is_empty())
        || event.event_name.to_ascii_lowercase().ends_with("_failed")
        || event.outcome.as_deref() == Some("failed");
    for key in RESERVED {
        let Some(raw) = event.properties.get(key) else {
            continue;
        };
        let normalized = match key {
            "error_message" if error => string(raw, 2048),
            "error_stack" if error => string(raw, 8192),
            "metadata" => metadata(raw),
            "context" => context(raw),
            "steps" => steps(raw),
            _ => None,
        };
        if let Some(value) = normalized {
            result.insert(key.into(), value);
        }
    }
    Cow::Owned(result)
}

fn string(value: &Value, cap: usize) -> Option<Value> {
    let clean = text(value.as_str()?, cap);
    (!clean.is_empty()).then_some(Value::String(clean))
}
fn metadata(raw: &Value) -> Option<Value> {
    let object = raw.as_object()?;
    let result: Map<String, Value> = METADATA
        .iter()
        .filter_map(|key| {
            let cap = if *key == "input_summary" { 512 } else { 128 };
            Some(((*key).into(), string(object.get(*key)?, cap)?))
        })
        .collect();
    (!result.is_empty()).then_some(Value::Object(result))
}
fn sensitive(key: &str) -> bool {
    // Go strings.ToLower uses simple one-codepoint Unicode mappings. Rust's
    // full lowercase expands U+0130 to i + combining dot, hiding "apikey".
    let lower: String = key
        .chars()
        .map(|c| c.to_lowercase().next().unwrap_or(c))
        .collect();
    [
        "password",
        "passwd",
        "token",
        "secret",
        "api_key",
        "api-key",
        "apikey",
        "authorization",
        "auth",
        "private_key",
        "private-key",
        "credential",
        "cookie",
    ]
    .iter()
    .any(|part| lower.contains(part))
}
fn context(raw: &Value) -> Option<Value> {
    raw.as_object()?;
    let mut keys = 0;
    context_value(raw, 1, &mut keys)
}
fn go_json_bytes(value: &Value) -> usize {
    let json = serde_json::to_string(value).unwrap_or_default();
    json.len()
        + json
            .chars()
            .map(|c| match c {
                '<' | '>' | '&' => 5,
                '\u{2028}' | '\u{2029}' => 3,
                _ => 0,
            })
            .sum::<usize>()
}
fn context_value(raw: &Value, depth: usize, keys: &mut usize) -> Option<Value> {
    match raw {
        Value::Object(object) if depth <= 4 => {
            let mut result = Map::new();
            let mut bytes = 2;
            // serde_json's default map is sorted: deterministic budget/collision handling.
            for (key, value) in object {
                if *keys >= 64 {
                    break;
                }
                let clean = text(key, 128);
                if result.contains_key(&clean) {
                    continue;
                }
                *keys += 1;
                let child = if sensitive(key) || sensitive(&clean) {
                    Some(Value::String("[redacted]".into()))
                } else {
                    context_value(value, depth + 1, keys)
                };
                if let Some(child) = child {
                    let added = go_json_bytes(&Value::String(clean.clone()))
                        + 1
                        + go_json_bytes(&child)
                        + usize::from(!result.is_empty());
                    if bytes + added > 16 * 1024 {
                        break;
                    }
                    bytes += added;
                    result.insert(clean, child);
                }
            }
            Some(Value::Object(result))
        }
        Value::Array(array) if depth <= 4 => {
            let mut result = Vec::new();
            let mut bytes = 2;
            for child in array.iter().take(50) {
                if let Some(child) = context_value(child, depth + 1, keys) {
                    let added = go_json_bytes(&child) + usize::from(!result.is_empty());
                    if bytes + added > 16 * 1024 {
                        break;
                    }
                    bytes += added;
                    result.push(child);
                }
            }
            Some(Value::Array(result))
        }
        Value::String(value) => Some(Value::String(text(value, 1024))),
        Value::Bool(_) => Some(raw.clone()),
        Value::Number(number) if number.as_f64().is_some_and(f64::is_finite) => Some(raw.clone()),
        _ => None,
    }
}
fn steps(raw: &Value) -> Option<Value> {
    let array = raw.as_array()?;
    Some(Value::Array(
        array
            .iter()
            .filter_map(|raw| {
                let mut step = Map::new();
                step.insert("name".into(), string(raw.get("name")?, 128)?);
                step.insert("status".into(), string(raw.get("status")?, 32)?);
                for (key, cap) in [("error_code", 128), ("detail", 1024)] {
                    if let Some(value) = raw.get(key).and_then(|v| string(v, cap)) {
                        step.insert(key.into(), value);
                    }
                }
                if let Some(value) = raw
                    .get("duration_ms")
                    .filter(|v| v.as_f64().is_some_and(|n| n.is_finite() && n >= 0.0))
                {
                    step.insert("duration_ms".into(), value.clone());
                }
                Some(Value::Object(step))
            })
            .take(50)
            .collect(),
    ))
}
