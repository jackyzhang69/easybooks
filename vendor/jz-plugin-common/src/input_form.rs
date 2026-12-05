//! Source-neutral ask model for `jz.input_form.v1`.
//!
//! This module owns validation, deterministic field ordering, and the pure
//! inference pipeline (modes, labels, compounds, autocomplete, steps; see
//! `infer`). Page markup, answer acceptance, the loopback server, and the schema
//! readers are child modules that consume only a prepared model.

use serde_json::{Map, Value};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use thiserror::Error;

/// Stable input form model schema identifier.
pub const INPUT_FORM_SCHEMA: &str = "jz.input_form.v1";

const MAX_STRING_BYTES: usize = 16_384;
const MAX_FIELDS: usize = 1_024;
const MAX_GROUPS: usize = 1_024;
const MAX_RULES: usize = 8_192;
const MAX_CHOICES: usize = 256;
const MAX_KNOWN: usize = 4_096;
const MAX_MANUAL: usize = 1_024;
const MAX_SELECT_VALUES: usize = 2_000;
const MAX_COLUMNS: usize = 64;
const DEFAULT_MAX_ROWS: u64 = 50;
const MAX_ROWS_LIMIT: u64 = 200;

/// Errors returned when an input form model or page parameter is invalid.
#[derive(Debug, Error)]
pub enum ModelError {
    #[error("input form model invalid: {0}")]
    Invalid(String),
}

/// A validated and ordered `jz.input_form.v1` model.
#[derive(Debug)]
pub struct Prepared(Value);

impl Prepared {
    /// Validate, default, and order an input form model.
    pub fn new(mut model: Value) -> Result<Self, ModelError> {
        let root = model
            .as_object_mut()
            .ok_or_else(|| invalid("model", "must be an object"))?;
        validate_root(root)?;

        let skip_target_is_null = root.get("skip_target").is_some_and(Value::is_null);
        {
            let groups = required_array_mut(root, "groups", "groups")?;
            validate_groups(groups)?;
        }
        {
            let fields = required_array_mut(root, "fields", "fields")?;
            validate_fields(fields, skip_target_is_null)?;
        }
        {
            let rules = required_array_mut(root, "rules", "rules")?;
            validate_rules(rules)?;
        }
        validate_known(root)?;
        validate_manual(root)?;
        validate_skipped(root)?;
        validate_follows(root)?;
        validate_choices(root)?;

        relate::choices(root);
        relate::gates(root);
        relate::followers(root);
        relate::columns(root);
        infer::apply_mode(root);
        append_missing_groups(root)?;
        drop_rules_for_non_page_fields(root)?;
        order_fields_and_groups(root)?;
        infer::labels(root);
        infer::compounds(root);
        infer::autocomplete(root);
        infer::steps(root);

        Ok(Self(model))
    }

    /// Return the normalized model.
    pub fn as_value(&self) -> &Value {
        &self.0
    }

    /// Consume the prepared model.
    pub fn into_value(self) -> Value {
        self.0
    }

    /// Render only the static form element; no button or script is included.
    pub fn form_markup(&self) -> String {
        page::form_markup(&self.0)
    }

    /// Render the self-contained inline form fragment. A `local_only` model is
    /// refused unless its mode is `review`.
    pub fn inline_fragment(&self) -> Result<String, ModelError> {
        page::inline_fragment(&self.0)
    }

    /// Render the linked page, rejecting base paths outside the v1 grammar.
    pub fn link_page(&self, base_path: &str) -> Result<String, ModelError> {
        validate_base_path(base_path)?;
        page::link_page(&self.0, base_path)
    }
}

mod accept;
mod infer;
mod page;
mod relate;
mod review;
pub mod server;
pub mod sources;

fn invalid(path: &str, reason: &str) -> ModelError {
    ModelError::Invalid(format!("{path} {reason}"))
}

fn reject_unknown_keys(
    object: &Map<String, Value>,
    allowed: &[&str],
    path: &str,
) -> Result<(), ModelError> {
    if object.keys().any(|key| !allowed.contains(&key.as_str())) {
        return Err(invalid(path, "contains an unknown member"));
    }
    Ok(())
}

fn required_string<'a>(
    object: &'a Map<String, Value>,
    key: &str,
    path: &str,
) -> Result<&'a str, ModelError> {
    let value = object
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| invalid(path, "must be a string"))?;
    if value.len() > MAX_STRING_BYTES {
        return Err(invalid(path, "exceeds the string length limit"));
    }
    Ok(value)
}

fn required_bool(object: &Map<String, Value>, key: &str, path: &str) -> Result<bool, ModelError> {
    object
        .get(key)
        .and_then(Value::as_bool)
        .ok_or_else(|| invalid(path, "must be a boolean"))
}

fn required_array_mut<'a>(
    object: &'a mut Map<String, Value>,
    key: &str,
    path: &str,
) -> Result<&'a mut Vec<Value>, ModelError> {
    object
        .get_mut(key)
        .and_then(Value::as_array_mut)
        .ok_or_else(|| invalid(path, "must be an array"))
}

fn required_object<'a>(
    object: &'a Map<String, Value>,
    key: &str,
    path: &str,
) -> Result<&'a Map<String, Value>, ModelError> {
    object
        .get(key)
        .and_then(Value::as_object)
        .ok_or_else(|| invalid(path, "must be an object"))
}

fn default_string(
    object: &mut Map<String, Value>,
    key: &str,
    default: &str,
    path: &str,
) -> Result<(), ModelError> {
    if !object.contains_key(key) {
        object.insert(key.to_owned(), Value::String(default.to_owned()));
    }
    required_string(object, key, path)?;
    Ok(())
}

fn default_bool(
    object: &mut Map<String, Value>,
    key: &str,
    default: bool,
    path: &str,
) -> Result<bool, ModelError> {
    if !object.contains_key(key) {
        object.insert(key.to_owned(), Value::Bool(default));
    }
    required_bool(object, key, path)
}

fn validate_root(root: &mut Map<String, Value>) -> Result<(), ModelError> {
    // `steps` and `answered` are derived output; incoming values are discarded.
    root.remove("steps");
    root.remove("answered");
    reject_unknown_keys(
        root,
        &[
            "schema",
            "session_id",
            "form_name",
            "product",
            "return_note",
            "expires_at",
            "skip_target",
            "fields",
            "groups",
            "rules",
            "choices",
            "known",
            "manual",
            "skipped",
            "mode",
            "local_only",
            "single_page",
            "autofill",
        ],
        "model",
    )?;

    if required_string(root, "schema", "schema")? != INPUT_FORM_SCHEMA {
        return Err(invalid("schema", "must identify jz.input_form.v1"));
    }
    let session_id = required_string(root, "session_id", "session_id")?;
    if session_id.is_empty()
        || session_id.len() > 128
        || !session_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b':' | b'-'))
    {
        return Err(invalid("session_id", "is invalid"));
    }

    default_string(root, "form_name", "", "form_name")?;
    default_string(root, "product", "", "product")?;
    default_string(root, "return_note", "", "return_note")?;

    match root.get("expires_at") {
        Some(Value::Null) => {}
        Some(Value::String(value)) if value.len() <= MAX_STRING_BYTES => {
            if chrono::DateTime::parse_from_rfc3339(value).is_err() {
                return Err(invalid("expires_at", "must be RFC 3339"));
            }
        }
        Some(Value::String(_)) => {
            return Err(invalid("expires_at", "exceeds the string length limit"));
        }
        _ => return Err(invalid("expires_at", "must be a string or null")),
    }
    match root.get("skip_target") {
        Some(Value::Null) => {}
        Some(Value::String(value)) if value.len() <= MAX_STRING_BYTES => {}
        Some(Value::String(_)) => {
            return Err(invalid("skip_target", "exceeds the string length limit"));
        }
        _ => return Err(invalid("skip_target", "must be a string or null")),
    }

    default_string(root, "mode", "complete", "mode")?;
    if !matches!(
        required_string(root, "mode", "mode")?,
        "complete" | "fill_missing" | "review"
    ) {
        return Err(invalid("mode", "must be complete, fill_missing, or review"));
    }
    default_bool(root, "local_only", false, "local_only")?;
    default_bool(root, "single_page", false, "single_page")?;
    default_bool(root, "autofill", true, "autofill")?;
    root.insert("steps".to_owned(), Value::Array(Vec::new()));
    root.insert("answered".to_owned(), Value::Array(Vec::new()));

    Ok(())
}

fn validate_groups(groups: &mut [Value]) -> Result<(), ModelError> {
    if groups.len() > MAX_GROUPS {
        return Err(invalid("groups", "exceeds 1024 entries"));
    }

    let mut keys = HashSet::with_capacity(groups.len());
    for (index, value) in groups.iter().enumerate() {
        let path = format!("groups[{index}]");
        let group = value
            .as_object()
            .ok_or_else(|| invalid(&path, "must be an object"))?;
        reject_unknown_keys(group, &["key", "name", "row", "context"], &path)?;
        let key = required_string(group, "key", &format!("{path}.key"))?;
        if !keys.insert(key) {
            return Err(invalid(&format!("{path}.key"), "is duplicate"));
        }
        required_string(group, "name", &format!("{path}.name"))?;
        validate_row(group.get("row"), &format!("{path}.row"))?;

        let context = group
            .get("context")
            .and_then(Value::as_array)
            .ok_or_else(|| invalid(&format!("{path}.context"), "must be an array"))?;
        if context.len() > 8 {
            return Err(invalid(&format!("{path}.context"), "exceeds 8 entries"));
        }
        for (context_index, entry) in context.iter().enumerate() {
            let context_path = format!("{path}.context[{context_index}]");
            let item = entry
                .as_object()
                .ok_or_else(|| invalid(&context_path, "must be an object"))?;
            reject_unknown_keys(item, &["label", "row", "value"], &context_path)?;
            required_string(item, "label", &format!("{context_path}.label"))?;
            validate_row(item.get("row"), &format!("{context_path}.row"))?;
            match item.get("value") {
                Some(Value::String(value)) if value.len() > MAX_STRING_BYTES => {
                    return Err(invalid(
                        &format!("{context_path}.value"),
                        "exceeds the string length limit",
                    ));
                }
                Some(Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_)) => {}
                _ => {
                    return Err(invalid(
                        &format!("{context_path}.value"),
                        "must be a scalar or null",
                    ))
                }
            }
        }
    }
    Ok(())
}

fn validate_row(value: Option<&Value>, path: &str) -> Result<(), ModelError> {
    match value {
        Some(Value::Null) => Ok(()),
        Some(Value::Number(number)) if number.as_u64().is_some_and(|row| row >= 1) => Ok(()),
        _ => Err(invalid(path, "must be null or an integer of at least 1")),
    }
}

fn default_limited_string(
    object: &mut Map<String, Value>,
    key: &str,
    default: &str,
    max_chars: usize,
    path: &str,
) -> Result<(), ModelError> {
    default_string(object, key, default, path)?;
    if required_string(object, key, path)?.chars().count() > max_chars {
        return Err(invalid(path, "exceeds the length limit"));
    }
    Ok(())
}

/// `autocomplete`, when present (even empty), is a lower-case token string.
fn validate_autocomplete(object: &Map<String, Value>, path: &str) -> Result<(), ModelError> {
    match object.get("autocomplete") {
        None => Ok(()),
        Some(Value::String(value))
            if value.len() <= 64
                && value.bytes().all(|byte| {
                    byte.is_ascii_lowercase()
                        || byte.is_ascii_digit()
                        || matches!(byte, b' ' | b'-')
                }) =>
        {
            Ok(())
        }
        Some(_) => Err(invalid(
            path,
            "must be a token string of at most 64 characters",
        )),
    }
}

fn validate_fields(fields: &mut [Value], skip_target_is_null: bool) -> Result<(), ModelError> {
    if fields.len() > MAX_FIELDS {
        return Err(invalid("fields", "exceeds 1024 entries"));
    }

    let mut paths = HashSet::with_capacity(fields.len());
    for (index, value) in fields.iter_mut().enumerate() {
        let path = format!("fields[{index}]");
        let field = value
            .as_object_mut()
            .ok_or_else(|| invalid(&path, "must be an object"))?;

        // `parent` and `compound` are derived output; never trust an incoming value.
        field.remove("parent");
        field.remove("compound");
        reject_unknown_keys(
            field,
            &[
                "path",
                "label",
                "control",
                "required",
                "reason",
                "group",
                "display",
                "help",
                "message",
                "constraints",
                "current",
                "integer",
                "candidate",
                "skippable",
                "resolve",
                "depends_on",
                "ref",
                "legend",
                "autocomplete",
                "verbatim",
                "standalone",
                "follows",
                "presentation",
            ],
            &path,
        )?;

        let field_path = required_string(field, "path", &format!("{path}.path"))?;
        if field_path.is_empty() || field_path.chars().count() > 512 {
            return Err(invalid(
                &format!("{path}.path"),
                "must contain 1 to 512 characters",
            ));
        }
        if !paths.insert(field_path.to_owned()) {
            return Err(invalid(&format!("{path}.path"), "is duplicate"));
        }
        let label = required_string(field, "label", &format!("{path}.label"))?.to_owned();
        if label.is_empty() {
            return Err(invalid(&format!("{path}.label"), "must not be empty"));
        }
        validate_control(field.get_mut("control"), &format!("{path}.control"), false)?;
        let kind = field["control"]["kind"]
            .as_str()
            .expect("control kind was validated")
            .to_owned();

        let required = default_bool(field, "required", false, &format!("{path}.required"))?;
        if kind == "checkbox" && required {
            return Err(invalid(
                &format!("{path}.required"),
                "must be false for a checkbox",
            ));
        }
        if !field.contains_key("reason") {
            let reason = if required {
                "missing_required"
            } else {
                "missing_recommended"
            };
            field.insert("reason".to_owned(), Value::String(reason.to_owned()));
        }
        let reason = required_string(field, "reason", &format!("{path}.reason"))?;
        if !matches!(
            reason,
            "missing_required"
                | "missing_recommended"
                | "conditionally_required"
                | "invalid"
                | "forbidden"
        ) {
            return Err(invalid(&format!("{path}.reason"), "is invalid"));
        }

        default_string(field, "group", "", &format!("{path}.group"))?;
        if !field.contains_key("display") {
            field.insert("display".to_owned(), Value::String(label));
        }
        required_string(field, "display", &format!("{path}.display"))?;
        default_string(field, "help", "", &format!("{path}.help"))?;
        default_string(field, "message", "", &format!("{path}.message"))?;
        default_limited_string(field, "ref", "", 32, &format!("{path}.ref"))?;
        default_limited_string(field, "legend", "", 120, &format!("{path}.legend"))?;
        validate_autocomplete(field, &format!("{path}.autocomplete"))?;
        default_bool(field, "verbatim", false, &format!("{path}.verbatim"))?;
        default_bool(field, "standalone", false, &format!("{path}.standalone"))?;
        validate_follows_member(field, &path)?;
        validate_presentation(field, &kind, &path)?;
        field.insert("compound".to_owned(), Value::Null);

        if !field.contains_key("constraints") {
            field.insert("constraints".to_owned(), Value::Object(Map::new()));
        }
        validate_constraints(field.get("constraints"), &format!("{path}.constraints"))?;

        if !field.contains_key("current") {
            field.insert("current".to_owned(), Value::Null);
        }
        if kind == "rows" {
            validate_rows_current(field, &path)?;
        } else {
            let current = field.get("current").expect("current was defaulted");
            if !(current.is_null()
                || current.is_string()
                || current.is_boolean()
                || current.is_number())
            {
                return Err(invalid(
                    &format!("{path}.current"),
                    "must be a scalar or null",
                ));
            }
            if current
                .as_str()
                .is_some_and(|value| value.len() > MAX_STRING_BYTES)
            {
                return Err(invalid(
                    &format!("{path}.current"),
                    "exceeds the string length limit",
                ));
            }
        }

        default_bool(field, "integer", false, &format!("{path}.integer"))?;
        default_bool(field, "candidate", false, &format!("{path}.candidate"))?;
        let skippable = default_bool(field, "skippable", false, &format!("{path}.skippable"))?;
        default_bool(field, "resolve", false, &format!("{path}.resolve"))?;
        if skippable && skip_target_is_null {
            return Err(invalid(
                &format!("{path}.skippable"),
                "requires a non-null skip_target",
            ));
        }

        if !field.contains_key("depends_on") {
            field.insert("depends_on".to_owned(), Value::Array(Vec::new()));
        }
        let depends_on = field
            .get("depends_on")
            .and_then(Value::as_array)
            .ok_or_else(|| invalid(&format!("{path}.depends_on"), "must be an array"))?;
        for (dependency_index, dependency) in depends_on.iter().enumerate() {
            let dependency_path = format!("{path}.depends_on[{dependency_index}]");
            let dependency = dependency
                .as_str()
                .ok_or_else(|| invalid(&dependency_path, "must be a string"))?;
            if dependency.len() > MAX_STRING_BYTES {
                return Err(invalid(&dependency_path, "exceeds the string length limit"));
            }
        }
    }
    Ok(())
}

/// A `rows` current value is null or at most `max_rows` objects keyed by column
/// key with scalar or null cells.
fn validate_rows_current(field: &Map<String, Value>, path: &str) -> Result<(), ModelError> {
    let current_path = format!("{path}.current");
    let current = field.get("current").expect("current was defaulted");
    if current.is_null() {
        return Ok(());
    }
    let control = field
        .get("control")
        .and_then(Value::as_object)
        .expect("control was validated");
    let max_rows = control
        .get("max_rows")
        .and_then(Value::as_u64)
        .expect("max_rows was validated");
    let keys: HashSet<&str> = control
        .get("columns")
        .and_then(Value::as_array)
        .expect("columns were validated")
        .iter()
        .filter_map(|column| column.get("key").and_then(Value::as_str))
        .collect();
    let rows = current
        .as_array()
        .ok_or_else(|| invalid(&current_path, "must be an array of row objects or null"))?;
    if rows.len() as u64 > max_rows {
        return Err(invalid(&current_path, "exceeds max_rows"));
    }
    for row in rows {
        let row = row
            .as_object()
            .ok_or_else(|| invalid(&current_path, "must contain only row objects"))?;
        for (key, cell) in row {
            if !keys.contains(key.as_str()) {
                return Err(invalid(&current_path, "contains an unknown column"));
            }
            match cell {
                Value::Null | Value::Bool(_) | Value::Number(_) => {}
                Value::String(text) if text.len() <= MAX_STRING_BYTES => {}
                Value::String(_) => {
                    return Err(invalid(&current_path, "exceeds the string length limit"));
                }
                _ => return Err(invalid(&current_path, "cells must be scalar or null")),
            }
        }
    }
    Ok(())
}

fn validate_control(
    value: Option<&mut Value>,
    path: &str,
    in_column: bool,
) -> Result<(), ModelError> {
    let control = value
        .and_then(Value::as_object_mut)
        .ok_or_else(|| invalid(path, "must be an object"))?;
    let kind = required_string(control, "kind", &format!("{path}.kind"))?.to_owned();
    let known_kind = matches!(
        kind.as_str(),
        "text" | "text_area" | "date" | "number" | "yes_no" | "select" | "checkbox"
    ) || (kind == "rows" && !in_column);
    if !known_kind {
        return Err(invalid(&format!("{path}.kind"), "is invalid"));
    }
    if kind == "rows" {
        reject_unknown_keys(
            control,
            &["kind", "columns", "min_rows", "max_rows", "item"],
            path,
        )?;
        return validate_rows_control(control, path);
    }
    reject_unknown_keys(control, &["kind", "values"], path)?;
    match kind.as_str() {
        "select" => validate_values(control, path, 1, MAX_SELECT_VALUES)?,
        "checkbox" => validate_values(control, path, 1, 1)?,
        _ => {
            if control.contains_key("values") {
                return Err(invalid(
                    &format!("{path}.values"),
                    "is only valid for select or checkbox",
                ));
            }
        }
    }
    Ok(())
}

fn validate_values(
    control: &Map<String, Value>,
    path: &str,
    min: usize,
    max: usize,
) -> Result<(), ModelError> {
    let values = control
        .get("values")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid(&format!("{path}.values"), "must be an array"))?;
    if values.len() < min || values.len() > max {
        let reason = if min == max {
            format!("must contain exactly {min} scalar")
        } else {
            format!("must contain {min} to {max} scalars")
        };
        return Err(invalid(&format!("{path}.values"), &reason));
    }
    for (index, value) in values.iter().enumerate() {
        if !(value.is_string() || value.is_boolean() || value.is_number()) {
            return Err(invalid(
                &format!("{path}.values[{index}]"),
                "must be a non-null scalar",
            ));
        }
        if value
            .as_str()
            .is_some_and(|value| value.len() > MAX_STRING_BYTES)
        {
            return Err(invalid(
                &format!("{path}.values[{index}]"),
                "exceeds the string length limit",
            ));
        }
    }
    Ok(())
}

fn rows_limit(
    control: &mut Map<String, Value>,
    key: &str,
    default: u64,
    path: &str,
) -> Result<u64, ModelError> {
    if !control.contains_key(key) {
        control.insert(key.to_owned(), Value::from(default));
    }
    optional_nonnegative_integer(control, key, path)?
        .ok_or_else(|| invalid(&format!("{path}.{key}"), "must be a nonnegative integer"))
}

fn validate_rows_control(control: &mut Map<String, Value>, path: &str) -> Result<(), ModelError> {
    let max_rows = rows_limit(control, "max_rows", DEFAULT_MAX_ROWS, path)?;
    if !(1..=MAX_ROWS_LIMIT).contains(&max_rows) {
        return Err(invalid(
            &format!("{path}.max_rows"),
            "must be between 1 and 200",
        ));
    }
    let min_rows = rows_limit(control, "min_rows", 0, path)?;
    if min_rows > max_rows {
        return Err(invalid(&format!("{path}.min_rows"), "exceeds max_rows"));
    }
    default_limited_string(control, "item", "", 60, &format!("{path}.item"))?;

    let columns = control
        .get_mut("columns")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| invalid(&format!("{path}.columns"), "must be an array"))?;
    if columns.is_empty() || columns.len() > MAX_COLUMNS {
        return Err(invalid(
            &format!("{path}.columns"),
            "must contain 1 to 64 columns",
        ));
    }
    let mut keys = HashSet::with_capacity(columns.len());
    for (index, column) in columns.iter_mut().enumerate() {
        validate_column(column, &format!("{path}.columns[{index}]"), &mut keys)?;
    }
    validate_column_conditions(columns, path)?;
    Ok(())
}

fn validate_column(
    value: &mut Value,
    path: &str,
    keys: &mut HashSet<String>,
) -> Result<(), ModelError> {
    let column = value
        .as_object_mut()
        .ok_or_else(|| invalid(path, "must be an object"))?;
    // Derived members are recomputed from `label`.
    column.remove("display");
    column.remove("ref");
    column.remove("compound");
    reject_unknown_keys(
        column,
        &[
            "key",
            "label",
            "control",
            "required",
            "help",
            "constraints",
            "integer",
            "autocomplete",
            "legend",
            "standalone",
            "verbatim",
            "when",
            "presentation",
        ],
        path,
    )?;

    let key = required_string(column, "key", &format!("{path}.key"))?;
    if key.is_empty()
        || key.len() > 128
        || !key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b':' | b'-'))
    {
        return Err(invalid(&format!("{path}.key"), "is invalid"));
    }
    if !keys.insert(key.to_owned()) {
        return Err(invalid(&format!("{path}.key"), "is duplicate"));
    }
    if required_string(column, "label", &format!("{path}.label"))?.is_empty() {
        return Err(invalid(&format!("{path}.label"), "must not be empty"));
    }
    validate_control(column.get_mut("control"), &format!("{path}.control"), true)?;
    let checkbox = column["control"]["kind"] == "checkbox";

    let required = default_bool(column, "required", false, &format!("{path}.required"))?;
    if required && checkbox {
        // A checkbox is never reported as missing.
        column.insert("required".to_owned(), Value::Bool(false));
    }
    default_string(column, "help", "", &format!("{path}.help"))?;
    if !column.contains_key("constraints") {
        column.insert("constraints".to_owned(), Value::Object(Map::new()));
    }
    validate_constraints(column.get("constraints"), &format!("{path}.constraints"))?;
    default_bool(column, "integer", false, &format!("{path}.integer"))?;
    default_limited_string(column, "legend", "", 120, &format!("{path}.legend"))?;
    validate_autocomplete(column, &format!("{path}.autocomplete"))?;
    default_bool(column, "standalone", false, &format!("{path}.standalone"))?;
    default_bool(column, "verbatim", false, &format!("{path}.verbatim"))?;
    let control_kind = column["control"]["kind"]
        .as_str()
        .unwrap_or("")
        .to_owned();
    validate_presentation(column, &control_kind, path)?;
    Ok(())
}

fn validate_constraints(value: Option<&Value>, path: &str) -> Result<(), ModelError> {
    let constraints = value
        .and_then(Value::as_object)
        .ok_or_else(|| invalid(path, "must be an object"))?;
    reject_unknown_keys(constraints, &["pattern", "minLength", "maxLength"], path)?;

    if constraints.contains_key("pattern") {
        required_string(constraints, "pattern", &format!("{path}.pattern"))?;
    }
    let min = optional_nonnegative_integer(constraints, "minLength", path)?;
    let max = optional_nonnegative_integer(constraints, "maxLength", path)?;
    if min.zip(max).is_some_and(|(min, max)| min > max) {
        return Err(invalid(path, "minLength exceeds maxLength"));
    }
    Ok(())
}

fn optional_nonnegative_integer(
    object: &Map<String, Value>,
    key: &str,
    path: &str,
) -> Result<Option<u64>, ModelError> {
    match object.get(key) {
        None => Ok(None),
        Some(Value::Number(number)) => number
            .as_u64()
            .map(Some)
            .ok_or_else(|| invalid(&format!("{path}.{key}"), "must be a nonnegative integer")),
        _ => Err(invalid(
            &format!("{path}.{key}"),
            "must be a nonnegative integer",
        )),
    }
}

/// `follows`, when present (even empty), is a string of at most 512 characters.
fn validate_follows_member(field: &Map<String, Value>, path: &str) -> Result<(), ModelError> {
    match field.get("follows") {
        None => Ok(()),
        Some(Value::String(value)) if value.chars().count() <= 512 => Ok(()),
        Some(_) => Err(invalid(
            &format!("{path}.follows"),
            "must be a string of at most 512 characters",
        )),
    }
}

/// `presentation` belongs to select controls only and defaults to `auto`.
fn validate_presentation(
    object: &mut Map<String, Value>,
    control_kind: &str,
    path: &str,
) -> Result<(), ModelError> {
    let member = format!("{path}.presentation");
    if control_kind != "select" {
        if object.contains_key("presentation") {
            return Err(invalid(&member, "is only valid for a select control"));
        }
        return Ok(());
    }
    default_string(object, "presentation", "auto", &member)?;
    if !matches!(
        required_string(object, "presentation", &member)?,
        "auto" | "radio" | "list" | "search"
    ) {
        return Err(invalid(&member, "must be auto, radio, list, or search"));
    }
    Ok(())
}

/// Column `when`: a condition on another cell of the same row; `null` when none.
fn validate_column_conditions(columns: &mut [Value], path: &str) -> Result<(), ModelError> {
    let kinds: HashMap<String, String> = columns
        .iter()
        .filter_map(|column| {
            let key = column.get("key")?.as_str()?;
            let kind = column.get("control")?.get("kind")?.as_str()?;
            Some((key.to_owned(), kind.to_owned()))
        })
        .collect();
    for (index, column) in columns.iter_mut().enumerate() {
        let when_path = format!("{path}.columns[{index}].when");
        let object = column
            .as_object_mut()
            .ok_or_else(|| invalid(&when_path, "must be an object"))?;
        let own_key = object
            .get("key")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let state = match object.get("when") {
            None | Some(Value::Null) => 0,
            Some(Value::Object(_)) => 1,
            Some(_) => 2,
        };
        if state == 0 {
            object.insert("when".to_owned(), Value::Null);
            continue;
        }
        if state == 2 {
            return Err(invalid(&when_path, "must be an object or null"));
        }
        let when = object
            .get_mut("when")
            .and_then(Value::as_object_mut)
            .expect("when was checked to be an object");
        reject_unknown_keys(when, &["column", "in", "required"], &when_path)?;
        let target = required_string(when, "column", &format!("{when_path}.column"))?.to_owned();
        if target == own_key {
            return Err(invalid(&when_path, "must reference another column"));
        }
        if !matches!(
            kinds.get(&target).map(String::as_str),
            Some("yes_no" | "select" | "checkbox")
        ) {
            return Err(invalid(
                &when_path,
                "must reference a yes_no, select, or checkbox column of the same field",
            ));
        }
        default_bool(when, "required", false, &format!("{when_path}.required"))?;
        let values = when
            .get("in")
            .and_then(Value::as_array)
            .ok_or_else(|| invalid(&format!("{when_path}.in"), "must be an array"))?;
        if values.is_empty() || values.len() > 64 {
            return Err(invalid(
                &format!("{when_path}.in"),
                "must contain 1 to 64 strings",
            ));
        }
        for (value_index, value) in values.iter().enumerate() {
            let value_path = format!("{when_path}.in[{value_index}]");
            let value = value
                .as_str()
                .ok_or_else(|| invalid(&value_path, "must be a string"))?;
            if value.len() > MAX_STRING_BYTES {
                return Err(invalid(&value_path, "exceeds the string length limit"));
            }
        }
    }
    Ok(())
}

/// Every non-empty `follows` names another field and no chain loops.
fn validate_follows(root: &Map<String, Value>) -> Result<(), ModelError> {
    let fields = root["fields"].as_array().expect("fields were validated");
    let targets: HashMap<&str, &str> = fields
        .iter()
        .map(|field| (field_path(field), field_follows(field)))
        .collect();
    for (index, field) in fields.iter().enumerate() {
        let follows = field_follows(field);
        if follows.is_empty() {
            continue;
        }
        let member = format!("fields[{index}].follows");
        if !targets.contains_key(follows) {
            return Err(invalid(&member, "is not a field"));
        }
        let start = field_path(field);
        let mut current = follows;
        let mut steps = 0usize;
        while !current.is_empty() && steps <= fields.len() {
            if current == start {
                return Err(invalid(&member, "forms a cycle"));
            }
            current = targets.get(current).copied().unwrap_or("");
            steps += 1;
        }
    }
    Ok(())
}

/// Validate and default root `choices`: explicit option groups.
fn validate_choices(root: &mut Map<String, Value>) -> Result<(), ModelError> {
    let mut choices = root
        .remove("choices")
        .unwrap_or_else(|| Value::Array(Vec::new()));
    let result = validate_choice_entries(&mut choices, root);
    root.insert("choices".to_owned(), choices);
    result
}

fn validate_choice_entries(
    choices: &mut Value,
    root: &Map<String, Value>,
) -> Result<(), ModelError> {
    let entries = choices
        .as_array_mut()
        .ok_or_else(|| invalid("choices", "must be an array"))?;
    if entries.len() > MAX_CHOICES {
        return Err(invalid("choices", "exceeds 256 entries"));
    }
    let fields = root["fields"].as_array().expect("fields were validated");
    let rules = root["rules"].as_array().expect("rules were validated");
    let by_path: HashMap<&str, &Value> = fields
        .iter()
        .map(|field| (field_path(field), field))
        .collect();
    let mut used: HashSet<String> = HashSet::new();
    for (index, entry) in entries.iter_mut().enumerate() {
        let path = format!("choices[{index}]");
        let object = entry
            .as_object_mut()
            .ok_or_else(|| invalid(&path, "must be an object"))?;
        reject_unknown_keys(object, &["legend", "paths", "exclusive", "required"], &path)?;
        let legend_chars = required_string(object, "legend", &format!("{path}.legend"))?
            .chars()
            .count();
        if !(1..=120).contains(&legend_chars) {
            return Err(invalid(
                &format!("{path}.legend"),
                "must contain 1 to 120 characters",
            ));
        }
        default_bool(object, "exclusive", false, &format!("{path}.exclusive"))?;
        default_bool(object, "required", false, &format!("{path}.required"))?;
        let paths = object
            .get("paths")
            .and_then(Value::as_array)
            .ok_or_else(|| invalid(&format!("{path}.paths"), "must be an array"))?;
        if !(2..=64).contains(&paths.len()) {
            return Err(invalid(
                &format!("{path}.paths"),
                "must contain 2 to 64 paths",
            ));
        }
        let mut members: Vec<&str> = Vec::with_capacity(paths.len());
        for (member_index, member) in paths.iter().enumerate() {
            let member_path = format!("{path}.paths[{member_index}]");
            let member = member
                .as_str()
                .ok_or_else(|| invalid(&member_path, "must be a string"))?;
            if members.contains(&member) {
                return Err(invalid(&member_path, "is duplicate"));
            }
            let Some(field) = by_path.get(member) else {
                return Err(invalid(&member_path, "is not a field"));
            };
            if field["control"]["kind"] != "yes_no"
                || field["required"] == true
                || field["candidate"] == true
            {
                return Err(invalid(
                    &member_path,
                    "must be an optional yes_no field that is not a candidate",
                ));
            }
            if !used.insert(member.to_owned()) {
                return Err(invalid(&member_path, "is already in another choices entry"));
            }
            members.push(member);
        }
        if !relate::members_are_free(&members, rules) {
            return Err(invalid(
                &path,
                "has a member that is the field of a rule other than a mutual exclusion",
            ));
        }
    }
    Ok(())
}

fn validate_rules(rules: &mut [Value]) -> Result<(), ModelError> {
    if rules.len() > MAX_RULES {
        return Err(invalid("rules", "exceeds 8192 entries"));
    }

    for (index, value) in rules.iter_mut().enumerate() {
        let path = format!("rules[{index}]");
        let rule = value
            .as_object_mut()
            .ok_or_else(|| invalid(&path, "must be an object"))?;
        reject_unknown_keys(
            rule,
            &[
                "effect",
                "field",
                "when_field",
                "equals",
                "is",
                "not_in",
                "explain",
                "basis",
            ],
            &path,
        )?;
        default_string(rule, "basis", "", &format!("{path}.basis"))?;
        if required_string(rule, "basis", &format!("{path}.basis"))?.len() > 32 {
            return Err(invalid(
                &format!("{path}.basis"),
                "exceeds the length limit",
            ));
        }
        let effect = required_string(rule, "effect", &format!("{path}.effect"))?;
        if !matches!(effect, "required" | "forbidden" | "shown") {
            return Err(invalid(&format!("{path}.effect"), "is invalid"));
        }
        required_string(rule, "field", &format!("{path}.field"))?;
        required_string(rule, "when_field", &format!("{path}.when_field"))?;
        required_string(rule, "explain", &format!("{path}.explain"))?;

        let condition_count = ["equals", "is", "not_in"]
            .iter()
            .filter(|key| rule.contains_key(**key))
            .count();
        if condition_count != 1 {
            return Err(invalid(&path, "must have exactly one condition"));
        }
        if rule.contains_key("equals") {
            required_string(rule, "equals", &format!("{path}.equals"))?;
        } else if rule.contains_key("is") {
            let state = required_string(rule, "is", &format!("{path}.is"))?;
            if !matches!(state, "present" | "absent") {
                return Err(invalid(&format!("{path}.is"), "is invalid"));
            }
        } else {
            let values = rule
                .get("not_in")
                .and_then(Value::as_array)
                .ok_or_else(|| invalid(&format!("{path}.not_in"), "must be an array"))?;
            if values.is_empty() {
                return Err(invalid(&format!("{path}.not_in"), "must not be empty"));
            }
            for (value_index, value) in values.iter().enumerate() {
                let value_path = format!("{path}.not_in[{value_index}]");
                let value = value
                    .as_str()
                    .ok_or_else(|| invalid(&value_path, "must be a string"))?;
                if value.len() > MAX_STRING_BYTES {
                    return Err(invalid(&value_path, "exceeds the string length limit"));
                }
            }
        }
    }
    Ok(())
}

fn validate_known(root: &Map<String, Value>) -> Result<(), ModelError> {
    let known = required_object(root, "known", "known")?;
    if known.len() > MAX_KNOWN {
        return Err(invalid("known", "exceeds 4096 entries"));
    }
    for (path, entry) in known {
        if path.len() > MAX_STRING_BYTES {
            return Err(invalid("known.path", "exceeds the string length limit"));
        }
        let value = entry
            .as_object()
            .ok_or_else(|| invalid("known entry", "must be an object"))?;
        reject_unknown_keys(value, &["blank", "cmp"], "known entry")?;
        required_bool(value, "blank", "known entry.blank")?;
        match value.get("cmp") {
            Some(Value::Null) => {}
            Some(Value::String(text)) if text.len() <= MAX_STRING_BYTES => {}
            Some(Value::String(_)) => {
                return Err(invalid(
                    "known entry.cmp",
                    "exceeds the string length limit",
                ));
            }
            _ => return Err(invalid("known entry.cmp", "must be a string or null")),
        }
    }
    Ok(())
}

fn validate_manual(root: &Map<String, Value>) -> Result<(), ModelError> {
    let manual = root
        .get("manual")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("manual", "must be an array"))?;
    if manual.len() > MAX_MANUAL {
        return Err(invalid("manual", "exceeds 1024 entries"));
    }
    for (index, value) in manual.iter().enumerate() {
        let path = format!("manual[{index}]");
        let item = value
            .as_object()
            .ok_or_else(|| invalid(&path, "must be an object"))?;
        reject_unknown_keys(item, &["path", "label"], &path)?;
        required_string(item, "path", &format!("{path}.path"))?;
        let label = required_string(item, "label", &format!("{path}.label"))?;
        if label.is_empty() {
            return Err(invalid(&format!("{path}.label"), "must not be empty"));
        }
    }
    Ok(())
}

fn validate_skipped(root: &Map<String, Value>) -> Result<(), ModelError> {
    let skipped = root
        .get("skipped")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("skipped", "must be an array"))?;
    for (index, value) in skipped.iter().enumerate() {
        let path = format!("skipped[{index}]");
        let value = value
            .as_str()
            .ok_or_else(|| invalid(&path, "must be a string"))?;
        if value.len() > MAX_STRING_BYTES {
            return Err(invalid(&path, "exceeds the string length limit"));
        }
    }
    Ok(())
}

fn append_missing_groups(root: &mut Map<String, Value>) -> Result<(), ModelError> {
    let mut group_keys: HashSet<String> = root["groups"]
        .as_array()
        .expect("groups were validated")
        .iter()
        .map(|group| {
            group["key"]
                .as_str()
                .expect("group key was validated")
                .to_owned()
        })
        .collect();
    let mut missing = Vec::new();
    for field in root["fields"].as_array().expect("fields were validated") {
        let group = field["group"].as_str().expect("field group was validated");
        if group_keys.insert(group.to_owned()) {
            missing.push(group.to_owned());
        }
    }
    // Groups referenced only by already-answered fields still need a title.
    for entry in root["answered"]
        .as_array()
        .expect("answered was initialised")
    {
        let group = entry["group"].as_str().expect("answered group was set");
        if group_keys.insert(group.to_owned()) {
            missing.push(group.to_owned());
        }
    }
    let groups = root
        .get_mut("groups")
        .and_then(Value::as_array_mut)
        .expect("groups were validated");
    if groups.len() + missing.len() > MAX_GROUPS {
        return Err(invalid(
            "groups",
            "exceeds 1024 entries after default groups",
        ));
    }
    for key in missing {
        groups.push(serde_json::json!({
            "key": key,
            "name": key,
            "row": null,
            "context": []
        }));
    }
    Ok(())
}

fn drop_rules_for_non_page_fields(root: &mut Map<String, Value>) -> Result<(), ModelError> {
    let field_paths: HashSet<String> = root["fields"]
        .as_array()
        .expect("fields were validated")
        .iter()
        .map(|field| {
            field["path"]
                .as_str()
                .expect("field path was validated")
                .to_owned()
        })
        .collect();
    let rules = root
        .get_mut("rules")
        .and_then(Value::as_array_mut)
        .expect("rules were validated");
    rules.retain(|rule| {
        field_paths.contains(rule["field"].as_str().expect("rule field was validated"))
    });
    Ok(())
}

fn order_fields_and_groups(root: &mut Map<String, Value>) -> Result<(), ModelError> {
    let (base_order, parents, final_order, root_group_keys) = {
        let fields = root["fields"].as_array().expect("fields were validated");
        let rules = root["rules"].as_array().expect("rules were validated");
        let mut base_order: Vec<usize> = (0..fields.len()).collect();
        sort_numbered_groups(fields, &mut base_order);
        let parents = compute_parents(fields, &base_order, rules);

        let mut children = vec![Vec::new(); fields.len()];
        let mut roots = Vec::new();
        for (position, parent) in parents.iter().enumerate() {
            if let Some(parent) = parent {
                children[*parent].push(position);
            } else {
                roots.push(position);
            }
        }
        let root_group_keys = roots
            .iter()
            .map(|position| field_group(&fields[base_order[*position]]).to_owned())
            .collect::<Vec<_>>();

        let mut final_order = Vec::with_capacity(fields.len());
        let mut stack = Vec::with_capacity(fields.len());
        for root_position in roots {
            stack.push(root_position);
            while let Some(position) = stack.pop() {
                final_order.push(position);
                for child in children[position].iter().rev() {
                    stack.push(*child);
                }
            }
        }
        (base_order, parents, final_order, root_group_keys)
    };

    {
        let fields = root
            .get_mut("fields")
            .and_then(Value::as_array_mut)
            .expect("fields were validated");
        for (position, parent) in parents.iter().enumerate() {
            let parent_path = (*parent)
                .map(|parent| Value::String(field_path(&fields[base_order[parent]]).to_owned()));
            let field = &mut fields[base_order[position]];
            field
                .as_object_mut()
                .expect("field object was validated")
                .insert("parent".to_owned(), parent_path.unwrap_or(Value::Null));
        }

        let mut values: Vec<Option<Value>> = std::mem::take(fields).into_iter().map(Some).collect();
        let mut ordered = Vec::with_capacity(values.len());
        for position in final_order {
            ordered.push(
                values[base_order[position]]
                    .take()
                    .expect("field ordering is a permutation"),
            );
        }
        *fields = ordered;
    }

    let groups = root
        .get_mut("groups")
        .and_then(Value::as_array_mut)
        .expect("groups were validated");
    reorder_groups(groups, &root_group_keys);
    Ok(())
}

fn sort_numbered_groups(fields: &[Value], base_order: &mut [usize]) {
    let mut slots_by_group: HashMap<String, Vec<usize>> = HashMap::new();
    for (position, original) in base_order.iter().copied().enumerate() {
        slots_by_group
            .entry(field_group(&fields[original]).to_owned())
            .or_default()
            .push(position);
    }

    for slots in slots_by_group.values() {
        if slots.is_empty()
            || !slots.iter().all(|position| {
                has_number_in_first_three_words(field_label(&fields[base_order[*position]]))
            })
        {
            continue;
        }
        let mut sorted_fields: Vec<usize> =
            slots.iter().map(|position| base_order[*position]).collect();
        sorted_fields.sort_by(|left, right| {
            natural_label_cmp(field_label(&fields[*left]), field_label(&fields[*right]))
        });
        for (position, original) in slots.iter().zip(sorted_fields) {
            base_order[*position] = original;
        }
    }
}

fn has_number_in_first_three_words(label: &str) -> bool {
    label
        .split_whitespace()
        .take(3)
        .any(|word| word.bytes().any(|byte| byte.is_ascii_digit()))
}

fn next_run(value: &str, start: usize) -> Option<(bool, &str)> {
    let mut chars = value[start..].char_indices();
    let (_, first) = chars.next()?;
    let is_digit = first.is_ascii_digit();
    let mut end = start + first.len_utf8();
    for (offset, character) in chars {
        if character.is_ascii_digit() != is_digit {
            break;
        }
        end = start + offset + character.len_utf8();
    }
    Some((is_digit, &value[start..end]))
}

fn natural_label_cmp(left: &str, right: &str) -> Ordering {
    let mut left_start = 0;
    let mut right_start = 0;
    loop {
        match (next_run(left, left_start), next_run(right, right_start)) {
            (Some((left_digit, left_run)), Some((right_digit, right_run))) => {
                let ordering = match (left_digit, right_digit) {
                    (true, true) => compare_digit_runs(left_run, right_run),
                    (false, false) => compare_case_insensitive(left_run, right_run),
                    (true, false) => Ordering::Less,
                    (false, true) => Ordering::Greater,
                };
                if ordering != Ordering::Equal {
                    return ordering;
                }
                left_start += left_run.len();
                right_start += right_run.len();
            }
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
        }
    }
}

fn compare_digit_runs(left: &str, right: &str) -> Ordering {
    let left = left.trim_start_matches('0');
    let right = right.trim_start_matches('0');
    let left = if left.is_empty() { "0" } else { left };
    let right = if right.is_empty() { "0" } else { right };
    left.len().cmp(&right.len()).then_with(|| left.cmp(right))
}

fn compare_case_insensitive(left: &str, right: &str) -> Ordering {
    left.chars()
        .flat_map(char::to_lowercase)
        .cmp(right.chars().flat_map(char::to_lowercase))
}

fn compute_parents(fields: &[Value], base_order: &[usize], rules: &[Value]) -> Vec<Option<usize>> {
    let mut positions = HashMap::with_capacity(fields.len());
    for (position, original) in base_order.iter().copied().enumerate() {
        positions.insert(field_path(&fields[original]).to_owned(), position);
    }

    let mut required = vec![Vec::new(); fields.len()];
    let mut forbidden = vec![Vec::new(); fields.len()];
    for rule in rules {
        let field = rule["field"].as_str().expect("rule field was validated");
        let trigger = rule["when_field"]
            .as_str()
            .expect("rule trigger was validated");
        let Some(&field_position) = positions.get(field) else {
            continue;
        };
        let Some(&trigger_position) = positions.get(trigger) else {
            continue;
        };
        if field_position == trigger_position {
            continue;
        }
        if rule["effect"] == "required" || rule["effect"] == "shown" {
            required[field_position].push(trigger_position);
        } else {
            forbidden[field_position].push(trigger_position);
        }
    }

    let forbidden_edges: HashSet<(usize, usize)> = forbidden
        .iter()
        .enumerate()
        .flat_map(|(field, triggers)| triggers.iter().map(move |trigger| (field, *trigger)))
        .collect();
    let mut parents = vec![None; fields.len()];
    for field_position in 0..fields.len() {
        let mut candidates = if required[field_position].is_empty() {
            forbidden[field_position]
                .iter()
                .copied()
                .filter(|trigger| !forbidden_edges.contains(&(*trigger, field_position)))
                .collect()
        } else {
            std::mem::take(&mut required[field_position])
        };
        candidates.sort_unstable();
        candidates.dedup();
        let current_group = field_group(&fields[base_order[field_position]]);
        candidates.sort_by_key(|trigger| {
            (
                field_group(&fields[base_order[*trigger]]) != current_group,
                *trigger,
            )
        });
        if let Some(trigger) = candidates
            .into_iter()
            .find(|trigger| !is_ancestor(field_position, *trigger, &parents))
        {
            parents[field_position] = Some(trigger);
        }
    }

    // A field that follows another takes the parent of the end of its chain.
    let follows: Vec<Option<usize>> = (0..fields.len())
        .map(|position| {
            positions
                .get(field_follows(&fields[base_order[position]]))
                .copied()
        })
        .collect();
    for position in 0..fields.len() {
        if follows[position].is_none() || parents[position].is_some() {
            continue;
        }
        let mut last = position;
        let mut steps = 0usize;
        while let Some(next) = follows[last] {
            last = next;
            steps += 1;
            if last == position || steps > fields.len() {
                break;
            }
        }
        if last == position {
            continue;
        }
        if let Some(parent) = parents[last] {
            if parent != position && !is_ancestor(position, parent, &parents) {
                parents[position] = Some(parent);
            }
        }
    }
    parents
}

fn is_ancestor(ancestor: usize, descendant: usize, parents: &[Option<usize>]) -> bool {
    let mut current = Some(descendant);
    while let Some(position) = current {
        if position == ancestor {
            return true;
        }
        current = parents[position];
    }
    false
}

fn reorder_groups(groups: &mut Vec<Value>, root_group_keys: &[String]) {
    let group_positions: HashMap<&str, usize> = groups
        .iter()
        .enumerate()
        .map(|(index, group)| {
            (
                group["key"].as_str().expect("group key was validated"),
                index,
            )
        })
        .collect();
    let mut seen = HashSet::with_capacity(groups.len());
    let mut order = Vec::with_capacity(groups.len());
    for key in root_group_keys {
        if let Some(position) = group_positions.get(key.as_str()) {
            if seen.insert(*position) {
                order.push(*position);
            }
        }
    }
    for position in 0..groups.len() {
        if seen.insert(position) {
            order.push(position);
        }
    }
    drop(group_positions);

    let mut values: Vec<Option<Value>> = std::mem::take(groups).into_iter().map(Some).collect();
    for position in order {
        groups.push(
            values[position]
                .take()
                .expect("group ordering is a permutation"),
        );
    }
}

fn field_path(field: &Value) -> &str {
    field["path"].as_str().expect("field path was validated")
}

fn field_group(field: &Value) -> &str {
    field["group"].as_str().expect("field group was validated")
}

fn field_label(field: &Value) -> &str {
    field["label"].as_str().expect("field label was validated")
}

fn field_follows(field: &Value) -> &str {
    field.get("follows").and_then(Value::as_str).unwrap_or("")
}

fn validate_base_path(base_path: &str) -> Result<(), ModelError> {
    let Some(path) = base_path.strip_prefix('/') else {
        return Err(invalid("base_path", "is invalid"));
    };
    if path.is_empty()
        || path.len() > 256
        || !path
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'_' | b'-'))
    {
        return Err(invalid("base_path", "is invalid"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{ModelError, Prepared, INPUT_FORM_SCHEMA};
    use serde_json::{json, Value};

    fn model(fields: Vec<Value>, groups: Vec<Value>, rules: Vec<Value>) -> Value {
        json!({
            "schema": INPUT_FORM_SCHEMA,
            "session_id": "test-session",
            "form_name": "Test",
            "product": "",
            "return_note": "",
            "expires_at": null,
            "skip_target": null,
            "fields": fields,
            "groups": groups,
            "rules": rules,
            "known": {},
            "manual": [],
            "skipped": []
        })
    }

    fn field(path: &str, label: &str, group: &str) -> Value {
        json!({
            "path": path,
            "label": label,
            "control": {"kind": "text"},
            "group": group
        })
    }

    fn group(key: &str, name: &str) -> Value {
        json!({"key": key, "name": name, "row": null, "context": []})
    }

    fn rule(effect: &str, field: &str, when_field: &str, condition: Value) -> Value {
        let mut value = json!({
            "effect": effect,
            "field": field,
            "when_field": when_field,
            "explain": ""
        });
        value
            .as_object_mut()
            .expect("test rule is an object")
            .extend(
                condition
                    .as_object()
                    .expect("condition is an object")
                    .clone(),
            );
        value
    }

    fn field_paths(prepared: &Prepared) -> Vec<&str> {
        prepared.as_value()["fields"]
            .as_array()
            .expect("prepared fields are an array")
            .iter()
            .map(|field| field["path"].as_str().expect("field path is a string"))
            .collect()
    }

    fn prepare(value: Value) -> Prepared {
        Prepared::new(value).expect("test model is valid")
    }

    #[test]
    fn follow_up_is_placed_directly_after_its_trigger() {
        let value = model(
            vec![
                field("country", "Country", "application"),
                field("funds", "Funds", "application"),
                field("marital_status", "Marital status", "application"),
                field("previously_applied", "Previously applied", "application"),
                field("spouse_name", "Spouse name", "application"),
            ],
            vec![group("application", "Application")],
            vec![rule(
                "required",
                "spouse_name",
                "marital_status",
                json!({"equals": "Married"}),
            )],
        );
        let prepared = prepare(value);
        assert_eq!(
            field_paths(&prepared),
            [
                "country",
                "funds",
                "marital_status",
                "spouse_name",
                "previously_applied"
            ]
        );
        assert_eq!(
            prepared.as_value()["fields"][3]["parent"],
            json!("marital_status")
        );
    }

    #[test]
    fn several_triggers_choose_same_group_then_first() {
        let value = model(
            vec![
                field("other_group", "Other", "other"),
                field("first_local", "First", "main"),
                field("second_local", "Second", "main"),
                field("detail", "Detail", "main"),
            ],
            vec![group("other", "Other"), group("main", "Main")],
            vec![
                rule(
                    "required",
                    "detail",
                    "other_group",
                    json!({"is": "present"}),
                ),
                rule(
                    "required",
                    "detail",
                    "second_local",
                    json!({"is": "present"}),
                ),
                rule(
                    "required",
                    "detail",
                    "first_local",
                    json!({"is": "present"}),
                ),
            ],
        );
        let prepared = prepare(value);
        assert_eq!(
            prepared.as_value()["fields"]
                .as_array()
                .unwrap()
                .iter()
                .find(|field| field["path"] == "detail")
                .unwrap()["parent"],
            json!("first_local")
        );
        assert_eq!(
            field_paths(&prepared),
            ["other_group", "first_local", "detail", "second_local"]
        );
    }

    #[test]
    fn symmetric_forbidden_pairs_stay_siblings() {
        let value = model(
            vec![field("a", "A", "g"), field("b", "B", "g")],
            vec![group("g", "Group")],
            vec![
                rule("forbidden", "a", "b", json!({"is": "present"})),
                rule("forbidden", "b", "a", json!({"is": "present"})),
            ],
        );
        let prepared = prepare(value);
        assert_eq!(field_paths(&prepared), ["a", "b"]);
        assert_eq!(prepared.as_value()["fields"][0]["parent"], Value::Null);
        assert_eq!(prepared.as_value()["fields"][1]["parent"], Value::Null);
    }

    #[test]
    fn mutual_required_pair_gets_one_parent_only() {
        let value = model(
            vec![field("a", "A", "g"), field("b", "B", "g")],
            vec![group("g", "Group")],
            vec![
                rule("required", "a", "b", json!({"is": "present"})),
                rule("required", "b", "a", json!({"is": "present"})),
            ],
        );
        let prepared = prepare(value);
        assert_eq!(field_paths(&prepared), ["b", "a"]);
        assert_eq!(prepared.as_value()["fields"][0]["parent"], Value::Null);
        assert_eq!(prepared.as_value()["fields"][1]["parent"], json!("b"));
    }

    #[test]
    fn cross_group_follow_up_keeps_its_group_and_moves_under_trigger() {
        let value = model(
            vec![
                field("trigger", "Trigger", "first"),
                field("detail", "Detail", "second"),
                field("another_root", "Another root", "first"),
            ],
            vec![group("second", "Second"), group("first", "First")],
            vec![rule(
                "required",
                "detail",
                "trigger",
                json!({"is": "present"}),
            )],
        );
        let prepared = prepare(value);
        assert_eq!(
            field_paths(&prepared),
            ["trigger", "detail", "another_root"]
        );
        assert_eq!(prepared.as_value()["fields"][1]["group"], json!("second"));
        assert_eq!(prepared.as_value()["fields"][1]["parent"], json!("trigger"));
        assert_eq!(prepared.as_value()["groups"][0]["key"], json!("first"));
        assert_eq!(prepared.as_value()["groups"][1]["key"], json!("second"));
    }

    #[test]
    fn numbered_labels_order_naturally() {
        let value = model(
            vec![
                field("q10", "Question 10 A. Later", "g"),
                field("q2", "Question 2 B. Earlier", "g"),
            ],
            vec![group("g", "Questions")],
            vec![],
        );
        let prepared = prepare(value);
        assert_eq!(field_paths(&prepared), ["q2", "q10"]);
    }

    #[test]
    fn unnumbered_group_keeps_incoming_order() {
        let value = model(
            vec![
                field("last", "Last name", "g"),
                field("first", "First name", "g"),
            ],
            vec![group("g", "Names")],
            vec![],
        );
        let prepared = prepare(value);
        assert_eq!(field_paths(&prepared), ["last", "first"]);
    }

    #[test]
    fn wrong_schema_is_rejected() {
        let mut value = model(vec![], vec![], vec![]);
        value["schema"] = json!("other.v1");
        assert!(matches!(Prepared::new(value), Err(ModelError::Invalid(_))));
    }

    #[test]
    fn duplicate_field_path_is_rejected() {
        let value = model(
            vec![field("same", "One", "g"), field("same", "Two", "g")],
            vec![group("g", "Group")],
            vec![],
        );
        assert!(matches!(Prepared::new(value), Err(ModelError::Invalid(_))));
    }

    #[test]
    fn select_without_values_is_rejected() {
        let mut value = model(
            vec![field("choice", "Choice", "g")],
            vec![group("g", "G")],
            vec![],
        );
        value["fields"][0]["control"]["kind"] = json!("select");
        assert!(matches!(Prepared::new(value), Err(ModelError::Invalid(_))));
    }

    #[test]
    fn skippable_field_requires_skip_target() {
        let mut value = model(
            vec![field("required", "Required", "g")],
            vec![group("g", "G")],
            vec![],
        );
        value["fields"][0]["skippable"] = json!(true);
        assert!(matches!(Prepared::new(value), Err(ModelError::Invalid(_))));
    }

    #[test]
    fn non_scalar_current_is_rejected() {
        let mut value = model(
            vec![field("value", "Value", "g")],
            vec![group("g", "G")],
            vec![],
        );
        value["fields"][0]["current"] = json!(["nested"]);
        assert!(matches!(Prepared::new(value), Err(ModelError::Invalid(_))));
    }

    #[test]
    fn non_string_dependency_and_skipped_entries_are_rejected() {
        let mut dependency_model = model(
            vec![field("value", "Value", "g")],
            vec![group("g", "G")],
            vec![],
        );
        dependency_model["fields"][0]["depends_on"] = json!([false]);
        assert!(matches!(
            Prepared::new(dependency_model),
            Err(ModelError::Invalid(_))
        ));

        let mut skipped_model = model(vec![], vec![], vec![]);
        skipped_model["skipped"] = json!([false]);
        assert!(matches!(
            Prepared::new(skipped_model),
            Err(ModelError::Invalid(_))
        ));
    }

    #[test]
    fn bad_base_path_is_rejected_without_echoing_it() {
        let prepared = prepare(model(vec![], vec![], vec![]));
        let error = prepared.link_page("/bad?value=private").unwrap_err();
        assert!(matches!(error, ModelError::Invalid(_)));
        assert!(!error.to_string().contains("private"));
    }

    #[test]
    fn defaults_are_filled_and_incoming_parent_is_discarded() {
        let mut field = field("name", "Name", "unlisted");
        field["parent"] = json!("untrusted-parent");
        let prepared = prepare(model(vec![field], vec![], vec![]));
        let field = &prepared.as_value()["fields"][0];
        assert_eq!(field["parent"], Value::Null);
        assert_eq!(field["required"], json!(false));
        assert_eq!(field["reason"], json!("missing_recommended"));
        assert_eq!(field["display"], json!("Name"));
        assert_eq!(field["help"], json!(""));
        assert_eq!(field["message"], json!(""));
        assert_eq!(field["constraints"], json!({}));
        assert_eq!(field["current"], Value::Null);
        assert_eq!(field["integer"], json!(false));
        assert_eq!(field["candidate"], json!(false));
        assert_eq!(field["skippable"], json!(false));
        assert_eq!(field["resolve"], json!(false));
        assert_eq!(field["depends_on"], json!([]));
        assert_eq!(prepared.as_value()["groups"][0]["key"], json!("unlisted"));
        assert_eq!(prepared.as_value()["groups"][0]["name"], json!("unlisted"));
    }
    #[test]
    fn context_preserves_boolean_and_numeric_answers() {
        let mut value = model(
            vec![field("name", "Name", "g")],
            vec![group("g", "G")],
            vec![],
        );
        value["groups"][0]["context"] = json!([
            {"label":"Completed","row":null,"value":true},
            {"label":"From year","row":1,"value":2018},
            {"label":"","row":2,"value":"Demo Secondary"}
        ]);
        let prepared = prepare(value);
        assert_eq!(
            prepared.as_value()["groups"][0]["context"][0]["value"],
            true
        );
        assert_eq!(
            prepared.as_value()["groups"][0]["context"][1]["value"],
            2018
        );
        assert!(prepared.form_markup().contains("2018"));
        assert!(prepared.form_markup().contains("Demo Secondary"));
    }
}

#[cfg(test)]
mod inference_tests {
    use super::{ModelError, Prepared, INPUT_FORM_SCHEMA};
    use serde_json::{json, Value};

    fn model(fields: Vec<Value>, groups: Vec<Value>, rules: Vec<Value>) -> Value {
        json!({
            "schema": INPUT_FORM_SCHEMA,
            "session_id": "test-session",
            "expires_at": null,
            "skip_target": null,
            "fields": fields,
            "groups": groups,
            "rules": rules,
            "known": {},
            "manual": [],
            "skipped": []
        })
    }

    fn field(path: &str, label: &str, group: &str) -> Value {
        json!({"path": path, "label": label, "control": {"kind": "text"}, "group": group})
    }

    fn group(key: &str, name: &str) -> Value {
        json!({"key": key, "name": name, "row": null, "context": []})
    }

    fn prepare(value: Value) -> Prepared {
        Prepared::new(value).expect("test model is valid")
    }

    fn paths(prepared: &Prepared) -> Vec<&str> {
        prepared.as_value()["fields"]
            .as_array()
            .expect("fields are an array")
            .iter()
            .map(|field| field["path"].as_str().expect("path is a string"))
            .collect()
    }

    fn find<'a>(prepared: &'a Prepared, path: &str) -> &'a Value {
        prepared.as_value()["fields"]
            .as_array()
            .expect("fields are an array")
            .iter()
            .find(|field| field["path"] == path)
            .expect("field exists")
    }

    fn is_invalid(value: Value) -> bool {
        matches!(Prepared::new(value), Err(ModelError::Invalid(_)))
    }

    #[test]
    fn mode_defaults_to_complete_and_outputs_steps_answered() {
        let mut value = model(vec![field("a", "A", "g")], vec![group("g", "G")], vec![]);
        value["steps"] = json!([{"title": "untrusted", "groups": []}]);
        value["answered"] = json!(["untrusted"]);
        value["fields"][0]["compound"] = json!({"key": "x", "legend": "x", "part": "x"});
        let prepared = prepare(value);
        let root = prepared.as_value();
        assert_eq!(root["mode"], json!("complete"));
        assert_eq!(root["local_only"], json!(false));
        assert_eq!(root["single_page"], json!(false));
        assert_eq!(root["autofill"], json!(true));
        assert_eq!(root["steps"], json!([]));
        assert_eq!(root["answered"], json!([]));
        let field = &root["fields"][0];
        assert_eq!(field["ref"], json!(""));
        assert_eq!(field["legend"], json!(""));
        assert_eq!(field["autocomplete"], json!(""));
        assert_eq!(field["verbatim"], json!(false));
        assert_eq!(field["standalone"], json!(false));
        assert_eq!(field["compound"], Value::Null);

        let mut bad = model(vec![], vec![], vec![]);
        bad["mode"] = json!("edit");
        assert!(is_invalid(bad));
    }

    #[test]
    fn checkbox_requires_one_value_and_not_required() {
        let build = |values: Value, required: Option<bool>| {
            let mut item = field("opt", "Option", "g");
            item["control"] = json!({"kind": "checkbox", "values": values});
            if let Some(required) = required {
                item["required"] = json!(required);
            }
            model(vec![item], vec![group("g", "G")], vec![])
        };
        assert!(Prepared::new(build(json!(["on"]), None)).is_ok());
        assert!(Prepared::new(build(json!([true]), Some(false))).is_ok());
        assert!(is_invalid(build(json!([]), None)));
        assert!(is_invalid(build(json!(["a", "b"]), None)));
        assert!(is_invalid(build(json!([null]), None)));
        assert!(is_invalid(build(json!(["on"]), Some(true))));
    }

    fn rows_model(control: Value, current: Value) -> Value {
        let mut item = field("jobs", "Jobs", "g");
        item["control"] = control;
        item["current"] = current;
        model(vec![item], vec![group("g", "G")], vec![])
    }

    fn columns() -> Value {
        json!([
            {"key": "employer", "label": "Employer", "required": true, "control": {"kind": "text"}},
            {"key": "start", "label": "Start (YYYY-MM-DD)", "control": {"kind": "date"}}
        ])
    }

    #[test]
    fn rows_validates_columns_limits_and_current() {
        let prepared = prepare(rows_model(
            json!({"kind": "rows", "columns": columns()}),
            json!([{"employer": "Acme", "start": null}]),
        ));
        let control = &prepared.as_value()["fields"][0]["control"];
        assert_eq!(control["min_rows"], json!(0));
        assert_eq!(control["max_rows"], json!(50));
        assert_eq!(control["item"], json!("Jobs entry"));
        assert_eq!(control["columns"][1]["display"], json!("Start"));
        assert_eq!(control["columns"][1]["ref"], json!(""));
        assert_eq!(control["columns"][0]["compound"], Value::Null);
        assert_eq!(control["columns"][0]["required"], json!(true));

        let build = |extra: Value| {
            let mut control = json!({"kind": "rows", "columns": columns()});
            control
                .as_object_mut()
                .expect("control is an object")
                .extend(extra.as_object().expect("extra is an object").clone());
            rows_model(control, Value::Null)
        };
        assert!(Prepared::new(build(json!({"min_rows": 1, "max_rows": 3}))).is_ok());
        assert!(is_invalid(build(json!({"min_rows": 4, "max_rows": 3}))));
        assert!(is_invalid(build(json!({"max_rows": 0}))));
        assert!(is_invalid(build(json!({"max_rows": 201}))));
        assert!(is_invalid(build(json!({"item": "x".repeat(61)}))));
        assert!(is_invalid(rows_model(
            json!({"kind": "rows", "columns": []}),
            Value::Null
        )));
        let duplicate = json!([
            {"key": "a", "label": "A", "control": {"kind": "text"}},
            {"key": "a", "label": "B", "control": {"kind": "text"}}
        ]);
        assert!(is_invalid(rows_model(
            json!({"kind": "rows", "columns": duplicate}),
            Value::Null
        )));
        let bad_key = json!([{"key": "a b", "label": "A", "control": {"kind": "text"}}]);
        assert!(is_invalid(rows_model(
            json!({"kind": "rows", "columns": bad_key}),
            Value::Null
        )));
        let nested_rows = json!([{
            "key": "a", "label": "A",
            "control": {"kind": "rows", "columns": columns()}
        }]);
        assert!(is_invalid(rows_model(
            json!({"kind": "rows", "columns": nested_rows}),
            Value::Null
        )));

        let limited = json!({"kind": "rows", "max_rows": 1, "columns": columns()});
        for current in [
            json!("text"),
            json!([{"unknown": "x"}]),
            json!([{"employer": ["nested"]}]),
            json!(["not an object"]),
            json!([{"employer": "A"}, {"employer": "B"}]),
        ] {
            let error = Prepared::new(rows_model(limited.clone(), current))
                .expect_err("current is invalid");
            assert!(error.to_string().contains("fields[0].current"));
        }
    }

    #[test]
    fn select_accepts_up_to_2000_values() {
        let build = |count: usize| {
            let mut item = field("pick", "Pick", "g");
            let values: Vec<Value> = (0..count).map(|index| json!(format!("v{index}"))).collect();
            item["control"] = json!({"kind": "select", "values": values});
            model(vec![item], vec![group("g", "G")], vec![])
        };
        assert!(Prepared::new(build(2000)).is_ok());
        assert!(is_invalid(build(2001)));
        assert!(is_invalid(build(0)));
    }

    #[test]
    fn label_cleanup_strips_question_prefix_and_sets_ref() {
        let label = "Question 10 C Family Name. If you are married, give your spouse's family \
                     name as shown on the passport or travel document.";
        let prepared = prepare(model(
            vec![field("q10c", label, "g")],
            vec![group("g", "G")],
            vec![],
        ));
        let item = &prepared.as_value()["fields"][0];
        assert_eq!(item["display"], json!("Family Name"));
        assert_eq!(item["ref"], json!("10 C"));
        assert!(item["help"]
            .as_str()
            .expect("help is a string")
            .starts_with("If you are married"));
        assert_eq!(item["label"], json!(label));
    }

    #[test]
    fn label_cleanup_humanises_key_like_text() {
        let prepared = prepare(model(
            vec![
                field("p1", "ContactInformation AltPhone ActualNumber", "g"),
                field("p2", "applicant_family_name", "g"),
            ],
            vec![group("g", "G")],
            vec![],
        ));
        assert_eq!(find(&prepared, "p1")["display"], json!("Actual number"));
        assert_eq!(
            find(&prepared, "p2")["display"],
            json!("Applicant family name")
        );
    }

    #[test]
    fn verbatim_field_is_not_rewritten() {
        let mut verbatim = field("v", "Question 3 Family Name (required)", "g");
        verbatim["verbatim"] = json!(true);
        let plain = field("p", "Question 3 Family Name (required)", "g");
        let prepared = prepare(model(vec![verbatim, plain], vec![group("g", "G")], vec![]));
        let kept = find(&prepared, "v");
        assert_eq!(kept["display"], json!("Question 3 Family Name (required)"));
        assert_eq!(kept["ref"], json!(""));
        assert_eq!(kept["help"], json!(""));
        let cleaned = find(&prepared, "p");
        assert_eq!(cleaned["display"], json!("Family Name"));
        assert_eq!(cleaned["ref"], json!("3"));
    }

    #[test]
    fn phone_parts_form_one_compound_in_canonical_order() {
        let prepared = prepare(model(
            vec![
                field("c_name", "Name", "c"),
                field("c_phone_ext", "Extension", "c"),
                field("c_phone_area_code", "Area code", "c"),
                field("c_phone_country_code", "Country code", "c"),
                field("c_phone_type", "Phone type", "c"),
                field("c_note", "Note", "c"),
            ],
            vec![group("c", "Contact")],
            vec![],
        ));
        assert_eq!(
            paths(&prepared),
            [
                "c_name",
                "c_phone_type",
                "c_phone_country_code",
                "c_phone_area_code",
                "c_phone_ext",
                "c_note"
            ]
        );
        let key = find(&prepared, "c_phone_type")["compound"]["key"].clone();
        assert_eq!(key, json!("c::c_phone"));
        for path in [
            "c_phone_type",
            "c_phone_country_code",
            "c_phone_area_code",
            "c_phone_ext",
        ] {
            assert_eq!(find(&prepared, path)["compound"]["key"], key);
        }
        assert_eq!(
            find(&prepared, "c_phone_ext")["compound"]["part"],
            json!("Extension")
        );
        assert_eq!(find(&prepared, "c_name")["compound"], Value::Null);
        assert_eq!(find(&prepared, "c_note")["compound"], Value::Null);
    }

    #[test]
    fn address_stems_do_not_merge() {
        let prepared = prepare(model(
            vec![
                field("c_mailing_city", "City", "c"),
                field("c_resi_city", "City", "c"),
                field("c_mailing_country", "Country", "c"),
                field("c_resi_country", "Country", "c"),
            ],
            vec![group("c", "Contact")],
            vec![],
        ));
        assert_eq!(
            paths(&prepared),
            [
                "c_mailing_city",
                "c_mailing_country",
                "c_resi_city",
                "c_resi_country"
            ]
        );
        let mailing = &find(&prepared, "c_mailing_city")["compound"];
        let resi = &find(&prepared, "c_resi_city")["compound"];
        assert_eq!(mailing["legend"], json!("Mailing address"));
        assert_eq!(resi["legend"], json!("Resi address"));
        assert_ne!(mailing["key"], resi["key"]);
        assert_eq!(
            find(&prepared, "c_mailing_country")["compound"]["key"],
            mailing["key"]
        );
        assert_eq!(
            find(&prepared, "c_resi_country")["compound"]["key"],
            resi["key"]
        );
    }

    #[test]
    fn day_month_year_labels_form_date_compounds_and_split_on_repeat() {
        let prepared = prepare(model(
            vec![
                field("p1", "Month", "g"),
                field("p2", "Year", "g"),
                field("p3", "Month", "g"),
                field("p4", "Year", "g"),
            ],
            vec![group("g", "G")],
            vec![],
        ));
        assert_eq!(paths(&prepared), ["p1", "p2", "p3", "p4"]);
        assert_eq!(find(&prepared, "p1")["compound"]["legend"], json!("Date"));
        assert_eq!(
            find(&prepared, "p3")["compound"]["legend"],
            json!("Date (2)")
        );
        assert_eq!(find(&prepared, "p1")["compound"]["key"], json!("g::date:1"));
        assert_eq!(find(&prepared, "p2")["compound"]["key"], json!("g::date:1"));
        assert_eq!(find(&prepared, "p3")["compound"]["key"], json!("g::date:2"));
        assert_eq!(find(&prepared, "p4")["compound"]["key"], json!("g::date:2"));
        assert_eq!(find(&prepared, "p2")["compound"]["part"], json!("Year"));
    }

    #[test]
    fn follow_up_of_a_compound_member_follows_the_compound() {
        let prepared = prepare(model(
            vec![
                field("c_phone_type", "Phone type", "c"),
                field("c_phone_number", "Number", "c"),
                field("c_phone_type_other", "Other type", "c"),
            ],
            vec![group("c", "Contact")],
            vec![json!({
                "effect": "required",
                "field": "c_phone_type_other",
                "when_field": "c_phone_type",
                "equals": "Other",
                "explain": ""
            })],
        ));
        assert_eq!(
            paths(&prepared),
            ["c_phone_type", "c_phone_number", "c_phone_type_other"]
        );
        assert_eq!(
            find(&prepared, "c_phone_type_other")["parent"],
            json!("c_phone_type")
        );
        assert_eq!(
            find(&prepared, "c_phone_type_other")["compound"],
            Value::Null
        );
    }

    #[test]
    fn autocomplete_is_inferred_for_own_contact_and_suppressed_for_spouse() {
        let mut explicit = field("applicant_nick", "Nickname", "applicant");
        explicit["autocomplete"] = json!("nickname");
        let mut explicit_empty = field("applicant_misc", "Misc", "applicant");
        explicit_empty["autocomplete"] = json!("");
        let build = |autofill: Option<bool>| {
            let mut value = model(
                vec![
                    field("applicant_family_name", "Family name", "applicant"),
                    field("applicant_email", "Email", "applicant"),
                    field(
                        "contact_information_email",
                        "Email address",
                        "contact_information",
                    ),
                    field("spouse_family_name", "Family name", "spouse"),
                    field("spouse_email", "Email", "spouse"),
                    explicit.clone(),
                    explicit_empty.clone(),
                ],
                vec![
                    group("applicant", "Applicant"),
                    group("contact_information", "Contact information"),
                    group("spouse", "Spouse"),
                ],
                vec![],
            );
            if let Some(autofill) = autofill {
                value["autofill"] = json!(autofill);
            }
            prepare(value)
        };

        let prepared = build(None);
        let token = |path: &str| find(&prepared, path)["autocomplete"].clone();
        assert_eq!(token("applicant_family_name"), json!("family-name"));
        assert_eq!(token("applicant_email"), json!("email"));
        assert_eq!(token("contact_information_email"), json!("email"));
        assert_eq!(token("spouse_family_name"), json!(""));
        assert_eq!(token("spouse_email"), json!(""));
        assert_eq!(token("applicant_nick"), json!("nickname"));
        assert_eq!(token("applicant_misc"), json!(""));

        let off = build(Some(false));
        for item in off.as_value()["fields"].as_array().expect("fields") {
            assert_eq!(item["autocomplete"], json!("off"));
        }

        let mut bad = field("x", "X", "g");
        bad["autocomplete"] = json!("Not A Token");
        assert!(is_invalid(model(vec![bad], vec![group("g", "G")], vec![])));
    }

    #[test]
    fn fill_missing_moves_answered_fields_to_known_and_answered() {
        let mut trigger = field("has_alias", "Has alias", "g");
        trigger["control"] = json!({"kind": "yes_no"});
        trigger["current"] = json!(true);
        let dependant = field("alias_name", "Alias name", "g");
        let mut age = field("age", "Age", "g");
        age["control"] = json!({"kind": "number"});
        age["current"] = json!(42);
        let mut blank = field("note", "Note", "g");
        blank["current"] = json!("   ");
        let mut invalid_value = field("bad", "Bad", "g");
        invalid_value["current"] = json!("x");
        invalid_value["reason"] = json!("invalid");
        let mut value = model(
            vec![trigger, dependant, age, blank, invalid_value],
            vec![group("g", "Group")],
            vec![json!({
                "effect": "required",
                "field": "alias_name",
                "when_field": "has_alias",
                "equals": "true",
                "explain": "needed"
            })],
        );
        value["mode"] = json!("fill_missing");
        let prepared = prepare(value);
        let root = prepared.as_value();
        assert_eq!(paths(&prepared), ["alias_name", "note", "bad"]);
        assert_eq!(find(&prepared, "alias_name")["parent"], Value::Null);
        let rules = root["rules"].as_array().expect("rules");
        assert_eq!(rules.len(), 2);
        assert_eq!(
            rules
                .iter()
                .filter(|rule| rule["basis"] == "complement")
                .count(),
            1
        );
        assert_eq!(
            root["known"]["has_alias"],
            json!({"blank": false, "cmp": "true"})
        );
        assert_eq!(root["known"]["age"], json!({"blank": false, "cmp": "42"}));
        assert_eq!(
            root["answered"],
            json!([
                {"path": "has_alias", "label": "Has alias", "value": true, "group": "g"},
                {"path": "age", "label": "Age", "value": 42, "group": "g"}
            ])
        );
    }

    fn bulk(groups: &[(&str, usize)]) -> (Vec<Value>, Vec<Value>) {
        let mut fields = Vec::new();
        let mut group_values = Vec::new();
        for (key, count) in groups {
            group_values.push(group(key, &format!("Group {}", key.to_uppercase())));
            for index in 0..*count {
                fields.push(field(
                    &format!("{key}_f{index}"),
                    &format!("Field {index}"),
                    key,
                ));
            }
        }
        (fields, group_values)
    }

    #[test]
    fn steps_pack_groups_without_splitting() {
        let (fields, groups) = bulk(&[("a", 15), ("b", 15), ("c", 15)]);
        let prepared = prepare(model(fields.clone(), groups.clone(), vec![]));
        assert_eq!(
            prepared.as_value()["steps"],
            json!([
                {"title": "Group A", "groups": ["a"]},
                {"title": "Group B", "groups": ["b"]},
                {"title": "Group C", "groups": ["c"]}
            ])
        );

        let mut single = model(fields, groups, vec![]);
        single["single_page"] = json!(true);
        assert_eq!(prepare(single).as_value()["steps"], json!([]));

        let (fields, groups) = bulk(&[("a", 15), ("b", 15)]);
        let prepared = prepare(model(fields, groups, vec![]));
        assert_eq!(prepared.as_value()["steps"], json!([]));

        let (fields, groups) = bulk(&[("a", 10), ("b", 10), ("c", 15)]);
        let prepared = prepare(model(fields, groups, vec![]));
        assert_eq!(
            prepared.as_value()["steps"],
            json!([
                {"title": "Group A and 1 more", "groups": ["a", "b"]},
                {"title": "Group C", "groups": ["c"]}
            ])
        );

        let (fields, groups) = bulk(&[("a", 15), ("b", 15), ("c", 15)]);
        let mut review = model(fields, groups, vec![]);
        review["mode"] = json!("review");
        assert_eq!(prepare(review).as_value()["steps"], json!([]));
    }

    #[test]
    fn inline_fragment_is_refused_for_local_only() {
        let build = |local_only: bool, mode: &str| {
            let mut value = model(vec![field("a", "A", "g")], vec![group("g", "G")], vec![]);
            value["local_only"] = json!(local_only);
            value["mode"] = json!(mode);
            prepare(value)
        };
        let error = build(true, "complete")
            .inline_fragment()
            .expect_err("local_only refuses the inline shape");
        assert!(error.to_string().contains("local_only"));
        assert!(build(false, "complete").inline_fragment().is_ok());
        assert!(build(true, "review").inline_fragment().is_ok());
    }

    fn yes_no(path: &str, label: &str, group: &str) -> Value {
        let mut item = field(path, label, group);
        item["control"] = json!({"kind": "yes_no"});
        item
    }

    fn select(path: &str, label: &str, group: &str, values: &[&str]) -> Value {
        let mut item = field(path, label, group);
        item["control"] = json!({"kind": "select", "values": values});
        item
    }

    fn json_rule(effect: &str, field: &str, when_field: &str, condition: Value) -> Value {
        let mut value = json!({
            "effect": effect,
            "field": field,
            "when_field": when_field,
            "explain": ""
        });
        value
            .as_object_mut()
            .expect("rule is an object")
            .extend(condition.as_object().expect("condition is an object").clone());
        value
    }

    #[test]
    fn shown_rule_and_basis_are_accepted() {
        let build = |rule: Value| {
            model(
                vec![field("detail", "Detail", "g"), field("trigger", "Trigger", "g")],
                vec![group("g", "G")],
                vec![rule],
            )
        };
        let shown = json_rule("shown", "detail", "trigger", json!({"equals": "x"}));
        let prepared = prepare(build(shown.clone()));
        let rule = &prepared.as_value()["rules"][0];
        assert_eq!(rule["effect"], json!("shown"));
        assert_eq!(rule["basis"], json!(""));
        assert_eq!(find(&prepared, "detail")["parent"], json!("trigger"));
        assert_eq!(paths(&prepared), ["trigger", "detail"]);

        let mut given = shown.clone();
        given["basis"] = json!("complement");
        let prepared = prepare(build(given));
        assert_eq!(prepared.as_value()["rules"][0]["basis"], json!("complement"));

        let mut long = shown.clone();
        long["basis"] = json!("x".repeat(33));
        assert!(is_invalid(build(long)));
        let mut bad_effect = shown;
        bad_effect["effect"] = json!("visible");
        assert!(is_invalid(build(bad_effect)));
    }

    #[test]
    fn follows_rejects_unknown_target_and_cycle() {
        let build = |first: Value, second: Value| {
            let mut a = field("a", "A", "g");
            let mut b = field("b", "B", "g");
            a["follows"] = first;
            b["follows"] = second;
            model(vec![a, b], vec![group("g", "G")], vec![])
        };
        let message = |value: Value| {
            Prepared::new(value)
                .expect_err("model is invalid")
                .to_string()
        };
        assert!(message(build(json!("missing"), json!("")))
            .contains("fields[0].follows is not a field"));
        assert!(message(build(json!("b"), json!("a"))).contains("forms a cycle"));
        assert!(message(build(json!(""), json!("b"))).contains("fields[1].follows forms a cycle"));
        assert!(is_invalid(build(json!(3), json!(""))));

        let prepared = prepare(build(json!("b"), json!("")));
        assert_eq!(find(&prepared, "a")["follows"], json!("b"));
        assert_eq!(find(&prepared, "b")["follows"], json!(""));
    }

    #[test]
    fn choices_reject_required_or_ruled_members() {
        let base = || {
            let mut value = model(
                vec![
                    yes_no("a", "Alpha", "g"),
                    yes_no("b", "Beta", "g"),
                    field("c", "C", "g"),
                ],
                vec![group("g", "G")],
                vec![],
            );
            value["choices"] = json!([{"legend": "Pick", "paths": ["a", "b"]}]);
            value
        };
        let rejected = |value: Value, entry: &str| {
            let message = Prepared::new(value)
                .expect_err("choices entry is invalid")
                .to_string();
            assert!(message.contains(entry), "{message}");
        };
        let prepared = prepare(base());
        assert_eq!(prepared.as_value()["choices"][0]["exclusive"], json!(false));
        assert_eq!(prepared.as_value()["choices"][0]["required"], json!(false));

        let mut required = base();
        required["fields"][0]["required"] = json!(true);
        rejected(required, "choices[0]");
        let mut candidate = base();
        candidate["fields"][1]["candidate"] = json!(true);
        rejected(candidate, "choices[0]");
        let mut ruled = base();
        ruled["rules"] = json!([json_rule("required", "a", "c", json!({"is": "present"}))]);
        rejected(ruled, "choices[0]");
        let mut not_yes_no = base();
        not_yes_no["choices"][0]["paths"] = json!(["a", "c"]);
        rejected(not_yes_no, "choices[0]");
        let mut unknown = base();
        unknown["choices"][0]["paths"] = json!(["a", "missing"]);
        rejected(unknown, "choices[0]");
        let mut duplicate = base();
        duplicate["choices"][0]["paths"] = json!(["a", "a"]);
        rejected(duplicate, "choices[0]");
        let mut single = base();
        single["choices"][0]["paths"] = json!(["a"]);
        rejected(single, "choices[0]");
        let mut empty_legend = base();
        empty_legend["choices"][0]["legend"] = json!("");
        rejected(empty_legend, "choices[0]");
        let mut overlapping = base();
        overlapping["choices"] = json!([
            {"legend": "Pick", "paths": ["a", "b"]},
            {"legend": "Again", "paths": ["b", "a"]}
        ]);
        rejected(overlapping, "choices[1]");
    }

    #[test]
    fn choices_absorb_mutual_exclusion_rules() {
        let keys = [
            ("application_type_work", "Application type: Work"),
            ("application_type_study", "Application type: Study"),
            ("application_type_visit", "Application type: Visit"),
            ("application_type_trp", "Application type: Permit"),
        ];
        let build = |explicit: bool| {
            let fields: Vec<Value> = keys
                .iter()
                .map(|(path, label)| yes_no(path, label, "g"))
                .collect();
            let mut rules = Vec::new();
            for (target, _) in &keys {
                for (trigger, _) in &keys {
                    if target != trigger {
                        rules.push(json_rule(
                            "forbidden",
                            target,
                            trigger,
                            json!({"equals": "true"}),
                        ));
                    }
                }
            }
            assert_eq!(rules.len(), 12);
            let mut value = model(fields, vec![group("g", "G")], rules);
            if explicit {
                let paths: Vec<&str> = keys.iter().map(|(path, _)| *path).collect();
                value["choices"] = json!([{
                    "legend": "Application type",
                    "paths": paths,
                    "exclusive": true
                }]);
            }
            prepare(value)
        };
        for explicit in [false, true] {
            let prepared = build(explicit);
            let root = prepared.as_value();
            assert_eq!(root["choices"].as_array().expect("choices").len(), 1);
            let entry = &root["choices"][0];
            assert_eq!(entry["legend"], json!("Application type"));
            assert_eq!(entry["exclusive"], json!(true));
            assert_eq!(entry["required"], json!(false));
            assert_eq!(entry["paths"].as_array().expect("paths").len(), 4);
            assert_eq!(root["rules"], json!([]));
            let compound = &find(&prepared, "application_type_work")["compound"];
            assert_eq!(compound["kind"], json!("choice"));
            assert_eq!(compound["key"], json!("g::choice:1"));
            assert_eq!(compound["part"], json!("Work"));
            assert_eq!(compound["exclusive"], json!(true));
        }
    }

    #[test]
    fn select_presentation_is_validated() {
        let select_model = |presentation: Option<Value>| {
            let mut item = select("pick", "Pick", "g", &["a", "b", "c"]);
            if let Some(value) = presentation {
                item["presentation"] = value;
            }
            model(vec![item], vec![group("g", "G")], vec![])
        };
        let prepared = prepare(select_model(None));
        assert_eq!(find(&prepared, "pick")["presentation"], json!("auto"));
        for value in ["auto", "radio", "list", "search"] {
            let prepared = prepare(select_model(Some(json!(value))));
            assert_eq!(find(&prepared, "pick")["presentation"], json!(value));
        }
        assert!(is_invalid(select_model(Some(json!("bogus")))));
        assert!(is_invalid(select_model(Some(json!(3)))));

        let mut text_field = field("note", "Note", "g");
        text_field["presentation"] = json!("list");
        assert!(is_invalid(model(
            vec![text_field],
            vec![group("g", "G")],
            vec![]
        )));

        let rows = |presentation: Option<Value>, text_presentation: Option<Value>| {
            let mut kind = json!({
                "key": "kind", "label": "Kind",
                "control": {"kind": "select", "values": ["x", "y"]}
            });
            if let Some(value) = presentation {
                kind["presentation"] = value;
            }
            let mut note = json!({"key": "note", "label": "Note", "control": {"kind": "text"}});
            if let Some(value) = text_presentation {
                note["presentation"] = value;
            }
            rows_model(
                json!({"kind": "rows", "columns": [kind, note]}),
                Value::Null,
            )
        };
        let prepared = prepare(rows(None, None));
        let columns = &prepared.as_value()["fields"][0]["control"]["columns"];
        assert_eq!(columns[0]["presentation"], json!("auto"));
        assert!(columns[1].get("presentation").is_none());
        let prepared = prepare(rows(Some(json!("search")), None));
        assert_eq!(
            prepared.as_value()["fields"][0]["control"]["columns"][0]["presentation"],
            json!("search")
        );
        assert!(is_invalid(rows(Some(json!("bogus")), None)));
        assert!(is_invalid(rows(None, Some(json!("list")))));
    }

    #[test]
    fn column_when_is_validated_and_other_column_is_inferred() {
        let rows = |when: Option<Value>| {
            let reason = json!({
                "key": "reason", "label": "Reason",
                "control": {"kind": "select", "values": ["Work", "Other"]}
            });
            let other = json!({
                "key": "other_reason", "label": "Other reason", "control": {"kind": "text"}
            });
            let mut note = json!({"key": "note", "label": "Note", "control": {"kind": "text"}});
            if let Some(value) = when {
                note["when"] = value;
            }
            rows_model(
                json!({"kind": "rows", "columns": [reason, other, note]}),
                Value::Null,
            )
        };
        let prepared = prepare(rows(None));
        let columns = &prepared.as_value()["fields"][0]["control"]["columns"];
        assert_eq!(columns[0]["when"], Value::Null);
        assert_eq!(
            columns[1]["when"],
            json!({"column": "reason", "in": ["Other"], "required": false})
        );
        assert_eq!(columns[2]["when"], Value::Null);

        let explicit = json!({"column": "reason", "in": ["Work"], "required": true});
        let prepared = prepare(rows(Some(explicit.clone())));
        assert_eq!(
            prepared.as_value()["fields"][0]["control"]["columns"][2]["when"],
            explicit
        );
        let prepared = prepare(rows(Some(json!({"column": "reason", "in": ["Work"]}))));
        assert_eq!(
            prepared.as_value()["fields"][0]["control"]["columns"][2]["when"]["required"],
            json!(false)
        );

        for bad in [
            json!({"column": "missing", "in": ["x"]}),
            json!({"column": "note", "in": ["x"]}),
            json!({"column": "other_reason", "in": ["x"]}),
            json!({"column": "reason", "in": []}),
            json!({"column": "reason", "in": [1]}),
            json!({"column": "reason", "in": ["x"], "extra": true}),
            json!("reason"),
        ] {
            let error = Prepared::new(rows(Some(bad.clone())))
                .expect_err("when is invalid")
                .to_string();
            assert!(error.contains("columns[2].when"), "{bad}: {error}");
        }
    }

    #[test]
    fn fill_missing_drops_a_ticked_option_group_and_frees_followers() {
        let mut extend = yes_no("ap_extend", "Applying for: Extend", "g");
        extend["current"] = json!(true);
        let mut indicator = yes_no("pd_alias_indicator", "Has alias", "al");
        indicator["current"] = json!(true);
        let mut family = field("pd_alias_family_name", "Alias family name", "al");
        family["current"] = json!("Smith");
        let mut value = model(
            vec![
                extend,
                yes_no("ap_restore", "Applying for: Restore status", "g"),
                yes_no("ap_trp", "Applying for: Temporary resident permit", "g"),
                indicator,
                family,
                field("pd_alias_given_name", "Alias given name", "al"),
            ],
            vec![group("g", "Applying"), group("al", "Alias")],
            vec![json_rule(
                "forbidden",
                "pd_alias_family_name",
                "pd_alias_indicator",
                json!({"equals": "false"}),
            )],
        );
        value["mode"] = json!("fill_missing");

        let mut complete = value.clone();
        complete["mode"] = json!("complete");
        let before = prepare(complete);
        assert_eq!(
            find(&before, "pd_alias_given_name")["follows"],
            json!("pd_alias_family_name")
        );
        assert_eq!(
            before.as_value()["choices"].as_array().expect("choices").len(),
            1
        );

        let prepared = prepare(value);
        let root = prepared.as_value();
        assert_eq!(paths(&prepared), ["pd_alias_given_name"]);
        assert_eq!(find(&prepared, "pd_alias_given_name")["follows"], json!(""));
        assert_eq!(root["choices"], json!([]));
        assert_eq!(root["rules"], json!([]));
        let answered = root["answered"].as_array().expect("answered");
        assert_eq!(answered.len(), 3);
        let entry = answered
            .iter()
            .find(|entry| entry["path"] == "ap_extend")
            .expect("ticked option is answered");
        assert_eq!(entry["label"], json!("Applying for"));
        assert_eq!(entry["value"], json!("Extend"));
        assert_eq!(entry["group"], json!("g"));
        assert_eq!(
            root["known"]["ap_extend"],
            json!({"blank": false, "cmp": "true"})
        );
        assert!(root["known"].get("ap_restore").is_none());
    }

    #[test]
    fn prepared_output_is_idempotent() {
        let mut agree = field("tk", "Agree", "tk");
        agree["control"] = json!({"kind": "checkbox", "values": ["on"]});
        let mut second = yes_no("app_b", "Type: B", "app");
        second["current"] = json!(false);
        let mut fields = vec![
            yes_no("own_car", "Own a car", "veh"),
            field("own_car_make", "Car make", "veh"),
            yes_no("app_a", "Type: A", "app"),
            second,
            select("pay_by", "Paid by", "pay", &["Self", "Other"]),
            field("pay_by_other", "Other detail", "pay"),
            agree,
            field("tk_note", "Note", "tk"),
            yes_no("al_alias_indicator", "Has an alias", "al"),
            field("al_alias_family_name", "Alias family name", "al"),
            field("al_alias_given_name", "Alias given name", "al"),
            field("trips", "Trips", "trip"),
        ];
        let last = fields.len() - 1;
        fields[last]["control"] = json!({"kind": "rows", "columns": [
            {"key": "reason", "label": "Reason",
             "control": {"kind": "select", "values": ["Work", "Other"]}},
            {"key": "other_reason", "label": "Other reason", "control": {"kind": "text"}}
        ]});
        let mut rules = vec![
            json_rule("required", "own_car_make", "own_car", json!({"equals": "true"})),
            json_rule("required", "tk_note", "tk", json!({"is": "present"})),
            json_rule(
                "forbidden",
                "al_alias_family_name",
                "al_alias_indicator",
                json!({"equals": "false"}),
            ),
        ];
        let mode_keys = [
            ("ex_air", "Mode: Air"),
            ("ex_sea", "Mode: Sea"),
            ("ex_rail", "Mode: Rail"),
        ];
        for (path, label) in &mode_keys {
            fields.push(yes_no(path, label, "ex"));
            for (trigger, _) in &mode_keys {
                if path != trigger {
                    rules.push(json_rule(
                        "forbidden",
                        path,
                        trigger,
                        json!({"equals": "true"}),
                    ));
                }
            }
        }
        let first = prepare(model(
            fields,
            vec![
                group("veh", "Vehicle"),
                group("app", "Application"),
                group("pay", "Payment"),
                group("tk", "Terms"),
                group("al", "Alias"),
                group("trip", "Trips"),
                group("ex", "Mode"),
            ],
            rules,
        ));
        let root = first.as_value();
        assert_eq!(root["choices"].as_array().expect("choices").len(), 2);
        assert_eq!(find(&first, "app_b")["current"], Value::Null);
        assert_eq!(
            find(&first, "al_alias_given_name")["follows"],
            json!("al_alias_family_name")
        );
        assert_eq!(
            find(&first, "trips")["control"]["columns"][1]["when"]["column"],
            json!("reason")
        );
        let second = prepare(root.clone());
        assert_eq!(first.as_value(), second.as_value());
        let third = prepare(second.as_value().clone());
        assert_eq!(second.as_value(), third.as_value());
    }
}
