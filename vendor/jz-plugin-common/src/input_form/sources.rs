//! Readers that turn one public requirement document into a raw
//! `jz.input_form.v1` model for [`super::Prepared::new`].
//!
//! Each reader emits every required root member and nothing page-specific
//! beyond the optional `mode`, `local_only`, `single_page` and `autofill`.

use serde_json::{json, Map, Value};
use thiserror::Error;

mod anyweb;
mod bridge;
mod json_schema;

/// Errors returned while reading a source document.
#[derive(Debug, Error)]
pub enum SourceError {
    #[error("input form source format not recognised")]
    UnknownFormat,
    /// Names a key path, never a value.
    #[error("input form source invalid: {0}")]
    Invalid(String),
}

/// Optional reader inputs.
#[derive(Debug, Default, Clone, Copy)]
pub struct Options<'a> {
    /// Existing answers, keyed as each format documents.
    pub data: Option<&'a Value>,
    /// Sets root `mode` when given.
    pub mode: Option<&'a str>,
    /// Presentation hints applied to the raw model.
    pub hints: Option<&'a Value>,
}

const BRIDGE_CONTRACT: &str = "anyone.bridge.application-requirements.v1";

/// Recognise the source format: `model`, `bridge`, `anyweb` or `json_schema`.
pub fn detect(doc: &Value) -> Option<&'static str> {
    let object = doc.as_object()?;
    if object.get("schema").and_then(Value::as_str) == Some(super::INPUT_FORM_SCHEMA) {
        return Some("model");
    }
    if object.get("contract").and_then(Value::as_str) == Some(BRIDGE_CONTRACT) {
        return Some("bridge");
    }
    if object.get("site").is_some_and(Value::is_string)
        && object.get("task").is_some_and(Value::is_string)
        && object.get("fields").is_some_and(Value::is_array)
    {
        return Some("anyweb");
    }
    if object.get("properties").is_some_and(Value::is_object) {
        return Some("json_schema");
    }
    None
}

/// Read a source document into a raw model for `Prepared::new`.
pub fn read(doc: &Value, options: &Options<'_>) -> Result<Value, SourceError> {
    let kind = detect(doc).ok_or(SourceError::UnknownFormat)?;
    let mut raw = match kind {
        "model" => {
            let mut raw = doc.clone();
            let fields = raw
                .get_mut("fields")
                .and_then(Value::as_array_mut)
                .ok_or_else(|| invalid("fields must be an array"))?;
            apply_data(fields, options.data)?;
            raw
        }
        "bridge" => bridge::read(doc, options.data)?,
        "anyweb" => anyweb::read(doc, options.data)?,
        _ => json_schema::read(doc, options.data)?,
    };
    if let Some(hints) = options.hints {
        apply_hints(&mut raw, hints)?;
    }
    if let Some(mode) = options.mode {
        raw["mode"] = Value::String(mode.to_owned());
    }
    Ok(raw)
}

fn invalid(message: impl Into<String>) -> SourceError {
    SourceError::Invalid(message.into())
}

fn humanize(s: &str) -> String {
    let text = s.replace(['_', '.'], " ");
    let mut chars = text.chars();
    chars
        .next()
        .map(|c| c.to_uppercase().collect::<String>() + chars.as_str())
        .unwrap_or_default()
}

/// Validate one answer value against the shape its field expects.
fn check_current(path: &str, value: &Value, rows: bool) -> Result<Value, SourceError> {
    if rows {
        if !value.is_array() {
            return Err(invalid(format!("data.{path} must be an array")));
        }
    } else if !(value.is_null() || value.is_string() || value.is_boolean() || value.is_number()) {
        return Err(invalid(format!("data.{path} must be a scalar")));
    }
    Ok(value.clone())
}

/// Set `current` on fields whose `path` is a key of the flat answer object.
fn apply_data(fields: &mut [Value], data: Option<&Value>) -> Result<(), SourceError> {
    let Some(data) = data else {
        return Ok(());
    };
    let data = data
        .as_object()
        .ok_or_else(|| invalid("data must be an object"))?;
    for field in fields.iter_mut() {
        let Some(path) = field.get("path").and_then(Value::as_str).map(str::to_owned) else {
            continue;
        };
        let Some(value) = data.get(&path).filter(|value| !value.is_null()) else {
            continue;
        };
        let rows = field["control"]["kind"] == "rows";
        field["current"] = check_current(&path, value, rows)?;
    }
    Ok(())
}

const FIELD_HINTS: [&str; 9] = [
    "display",
    "help",
    "ref",
    "legend",
    "autocomplete",
    "group",
    "standalone",
    "follows",
    "presentation",
];

const PRESENTATIONS: [&str; 4] = ["auto", "radio", "list", "search"];

fn apply_hints(raw: &mut Value, hints: &Value) -> Result<(), SourceError> {
    let hints = hints
        .as_object()
        .ok_or_else(|| invalid("hints must be an object"))?;
    for key in hints.keys() {
        if !matches!(
            key.as_str(),
            "fields" | "groups" | "choices" | "single_page" | "autofill"
        ) {
            return Err(invalid(format!("hints.{key} is not a hint member")));
        }
    }
    let root = raw
        .as_object_mut()
        .ok_or_else(|| invalid("model must be an object"))?;

    if let Some(field_hints) = hints.get("fields") {
        let field_hints = field_hints
            .as_object()
            .ok_or_else(|| invalid("hints.fields must be an object"))?;
        let fields = root
            .get_mut("fields")
            .and_then(Value::as_array_mut)
            .ok_or_else(|| invalid("fields must be an array"))?;
        for (path, hint) in field_hints {
            let hint = hint
                .as_object()
                .ok_or_else(|| invalid(format!("hints.fields.{path} must be an object")))?;
            let field = fields
                .iter_mut()
                .find(|field| field.get("path").and_then(Value::as_str) == Some(path.as_str()))
                .and_then(Value::as_object_mut)
                .ok_or_else(|| invalid(format!("hints.fields.{path} is not a field")))?;
            for (member, value) in hint {
                if !FIELD_HINTS.contains(&member.as_str()) {
                    return Err(invalid(format!(
                        "hints.fields.{path}.{member} is not a hint member"
                    )));
                }
                let ok = if member == "standalone" {
                    value.is_boolean()
                } else {
                    value.is_string()
                };
                if !ok {
                    return Err(invalid(format!(
                        "hints.fields.{path}.{member} has the wrong type"
                    )));
                }
                if member == "presentation" {
                    let text = value.as_str().unwrap_or("");
                    if !PRESENTATIONS.contains(&text) {
                        return Err(invalid(format!(
                            "hints.fields.{path}.presentation must be auto, radio, list or search"
                        )));
                    }
                    let select = field
                        .get("control")
                        .and_then(|control| control.get("kind"))
                        .and_then(Value::as_str)
                        == Some("select");
                    if !select {
                        return Err(invalid(format!(
                            "hints.fields.{path}.presentation needs a select field"
                        )));
                    }
                }
                field.insert(member.clone(), value.clone());
                if member == "display" || member == "help" {
                    field.insert("verbatim".to_owned(), Value::Bool(true));
                }
            }
        }
    }

    if let Some(choice_hints) = hints.get("choices") {
        let choice_hints = choice_hints
            .as_array()
            .ok_or_else(|| invalid("hints.choices must be an array"))?;
        for (index, hint) in choice_hints.iter().enumerate() {
            if !hint.is_object() {
                return Err(invalid(format!("hints.choices[{index}] must be an object")));
            }
        }
        let choices = root
            .entry("choices")
            .or_insert_with(|| Value::Array(Vec::new()))
            .as_array_mut()
            .ok_or_else(|| invalid("choices must be an array"))?;
        choices.extend(choice_hints.iter().cloned());
    }

    if let Some(group_hints) = hints.get("groups") {
        let group_hints = group_hints
            .as_object()
            .ok_or_else(|| invalid("hints.groups must be an object"))?;
        for (key, hint) in group_hints {
            let hint = hint
                .as_object()
                .ok_or_else(|| invalid(format!("hints.groups.{key} must be an object")))?;
            if let Some(member) = hint.keys().find(|member| member.as_str() != "name") {
                return Err(invalid(format!(
                    "hints.groups.{key}.{member} is not a hint member"
                )));
            }
            let name = match hint.get("name") {
                Some(Value::String(name)) => name.clone(),
                Some(_) => {
                    return Err(invalid(format!("hints.groups.{key}.name must be a string")))
                }
                None => continue,
            };
            let used_by_field =
                root.get("fields")
                    .and_then(Value::as_array)
                    .is_some_and(|fields| {
                        fields
                            .iter()
                            .any(|field| field.get("group").and_then(Value::as_str) == Some(key))
                    });
            let groups = root
                .entry("groups")
                .or_insert_with(|| Value::Array(Vec::new()))
                .as_array_mut()
                .ok_or_else(|| invalid("groups must be an array"))?;
            match groups
                .iter_mut()
                .find(|group| group.get("key").and_then(Value::as_str) == Some(key))
            {
                Some(group) => group["name"] = Value::String(name),
                None if used_by_field => {
                    groups.push(json!({"key": key, "name": name, "row": null, "context": []}))
                }
                None => return Err(invalid(format!("hints.groups.{key} is not a group"))),
            }
        }
    }

    for key in ["single_page", "autofill"] {
        if let Some(value) = hints.get(key) {
            if !value.is_boolean() {
                return Err(invalid(format!("hints.{key} must be a boolean")));
            }
            root.insert(key.to_owned(), value.clone());
        }
    }
    Ok(())
}

/// Insert `member` into `object` only when `value` is non-empty text.
fn insert_text(object: &mut Map<String, Value>, member: &str, value: &str) {
    if !value.is_empty() {
        object.insert(member.to_owned(), Value::String(value.to_owned()));
    }
}
