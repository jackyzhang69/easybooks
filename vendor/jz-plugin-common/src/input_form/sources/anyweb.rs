//! AnyWeb requirements (`{site, task, input_key, fields[]}`), both the public
//! `row_collection` shape and the older flat shape with "row value" members.
use super::{apply_data, humanize, invalid, SourceError};
use serde_json::{json, Map, Value};
use std::collections::HashSet;

const COLLECTION_SUFFIX: &str = " repeated business records";
const MAX_SELECT: usize = 2000;
const DEFAULT_MAX_ROWS: u64 = 50;

struct Entry<'a> {
    fact_ref: &'a str,
    label: &'a str,
    value_type: &'a str,
    shape: &'a str,
    value: &'a Value,
}

fn text<'a>(object: &'a Map<String, Value>, path: &str, key: &str) -> Result<&'a str, SourceError> {
    object
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| invalid(format!("{path}.{key} must be a string")))
}

fn entry(index: usize, value: &Value) -> Result<Entry<'_>, SourceError> {
    let path = format!("fields[{index}]");
    let object = value
        .as_object()
        .ok_or_else(|| invalid(format!("{path} must be an object")))?;
    Ok(Entry {
        fact_ref: text(object, &path, "fact_ref")?,
        label: text(object, &path, "label")?,
        value_type: text(object, &path, "value_type")?,
        shape: text(object, &path, "value_shape")?,
        value,
    })
}

fn scalar_values(accepted: Option<&Vec<Value>>) -> Option<Vec<Value>> {
    let values = accepted?;
    values
        .iter()
        .all(|v| v.is_string() || v.is_boolean() || v.is_number())
        .then(|| values.clone())
}

/// Control for one scalar entry or row member.
fn control(value_type: &str, accepted: Option<&Vec<Value>>) -> Value {
    let values = scalar_values(accepted);
    match value_type {
        "boolean" => match values {
            Some(values) if values.len() == 1 => json!({"kind":"checkbox","values":values}),
            _ => json!({"kind":"yes_no"}),
        },
        "single_select" => match values {
            Some(values) if !values.is_empty() && values.len() <= MAX_SELECT => {
                json!({"kind":"select","values":values})
            }
            _ => json!({"kind":"text"}),
        },
        _ => json!({"kind":"text"}),
    }
}

/// `(section, label, required)` of a scalar entry label.
fn parse_label(label: &str) -> (String, String, bool) {
    let original = label.trim_end_matches('.');
    if let Some((section, rest)) = original.split_once(" value labelled ") {
        let required = rest.ends_with(" (required)");
        (
            section.to_owned(),
            rest.trim_end_matches(" (required)")
                .trim_matches('"')
                .to_owned(),
            required,
        )
    } else {
        (String::new(), original.to_owned(), false)
    }
}

/// Drops a trailing ` <10 lower-case hex digits>` identifier token.
fn strip_hash_token(label: &str) -> &str {
    let bytes = label.as_bytes();
    if bytes.len() > 11 {
        let split = bytes.len() - 11;
        if bytes[split] == b' '
            && bytes[split + 1..]
                .iter()
                .all(|byte| matches!(*byte, b'0'..=b'9' | b'a'..=b'f'))
        {
            return label[..split].trim_end();
        }
    }
    label
}

/// Column label from the text after `row value `: key-like text is humanised.
fn member_text(raw: &str, fallback: &str) -> String {
    let raw = raw.trim().trim_end_matches('.');
    let raw = raw.strip_suffix(" (required)").unwrap_or(raw).trim();
    let label = if raw.is_empty() {
        fallback.to_owned()
    } else if raw.contains(char::is_whitespace) {
        raw.to_owned()
    } else {
        humanize(raw)
    };
    let label = strip_hash_token(&label).to_owned();
    if label.is_empty() {
        fallback.to_owned()
    } else {
        label
    }
}

fn section_of(label: &str) -> String {
    let label = label.trim().trim_end_matches('.');
    label
        .strip_suffix(COLLECTION_SUFFIX)
        .unwrap_or(label)
        .trim()
        .to_owned()
}

fn item_of(section: &str) -> String {
    let lower = section.to_ascii_lowercase();
    let item = if lower == "history" {
        "Record".to_owned()
    } else if lower.ends_with(" history") {
        format!(
            "{} record",
            section[..section.len() - " history".len()].trim()
        )
    } else {
        section.to_owned()
    };
    if item.chars().count() > 60 {
        String::new()
    } else {
        item
    }
}

/// `(field name, literal text)` of an `eq` comparison between one `field_ref`
/// and one literal, in either operand order.
fn comparison(expression: &Value) -> Option<(String, String)> {
    let node = expression.as_object()?;
    if node.get("node")?.as_str()? != "comparison" || node.get("op")?.as_str()? != "eq" {
        return None;
    }
    let left = node.get("left")?.as_object()?;
    let right = node.get("right")?.as_object()?;
    let (reference, literal) = match (left.get("node")?.as_str()?, right.get("node")?.as_str()?) {
        ("field_ref", "literal") => (left, right),
        ("literal", "field_ref") => (right, left),
        _ => return None,
    };
    let name = reference.get("field")?.as_str()?;
    let value = match literal.get("value")? {
        Value::String(text) => text.clone(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(number) => number.to_string(),
        _ => return None,
    };
    Some((name.to_owned(), value))
}

/// One `eq` comparison, or an `or` of them, all on the same field.
fn guard_literals(expression: &Value) -> Option<(String, Vec<String>)> {
    if let Some((name, value)) = comparison(expression) {
        return Some((name, vec![value]));
    }
    let node = expression.as_object()?;
    if node.get("node")?.as_str()? != "or" {
        return None;
    }
    let mut field: Option<String> = None;
    let mut values: Vec<String> = Vec::new();
    for operand in node.get("operands")?.as_array()? {
        let (name, value) = comparison(operand)?;
        if field.as_ref().is_some_and(|known| *known != name) {
            return None;
        }
        field = Some(name);
        if !values.contains(&value) {
            values.push(value);
        }
    }
    Some((field?, values))
}

/// Column `when` from a member's `conditional_rules`: every rule must compare
/// one other member of the collection with literals; rules combine with "and".
fn member_when(member: &Map<String, Value>, own: &str, columns: &[Value]) -> Option<Value> {
    let rules = member.get("conditional_rules")?.as_array()?;
    let mut column: Option<String> = None;
    let mut allowed: Option<Vec<String>> = None;
    for rule in rules {
        let expression = rule.get("guard")?.get("expression")?;
        let (name, values) = guard_literals(expression)?;
        if column.as_ref().is_some_and(|known| *known != name) {
            return None;
        }
        column = Some(name);
        allowed = Some(match allowed {
            None => values,
            Some(previous) => previous
                .into_iter()
                .filter(|value| values.contains(value))
                .collect(),
        });
    }
    let column = column?;
    let values = allowed?;
    if values.is_empty() || values.len() > 64 || column == own {
        return None;
    }
    let referenced = columns.iter().find(|c| c["key"] == column.as_str())?;
    if !matches!(
        referenced["control"]["kind"].as_str(),
        Some("yes_no" | "select" | "checkbox")
    ) {
        return None;
    }
    let required = member
        .get("required")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    Some(json!({"column": column, "in": values, "required": required}))
}

/// Columns of a collection that carries its own `row_collection` object.
fn member_columns(
    index: usize,
    collection: &Map<String, Value>,
) -> Result<Vec<Value>, SourceError> {
    let base = format!("fields[{index}].row_collection");
    let members = collection
        .get("members")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid(format!("{base}.members must be an array")))?;
    let mut columns = Vec::with_capacity(members.len());
    for (member_index, member) in members.iter().enumerate() {
        let path = format!("{base}.members[{member_index}]");
        let member = member
            .as_object()
            .ok_or_else(|| invalid(format!("{path} must be an object")))?;
        let fact_ref = text(member, &path, "fact_ref")?;
        let label = text(member, &path, "label")?;
        let value_type = text(member, &path, "value_type")?;
        let flag = |key: &str| member.get(key).and_then(Value::as_bool).unwrap_or(false);
        let scope_all = member
            .get("scope")
            .and_then(Value::as_str)
            .map_or(true, |scope| scope == "all");
        let required = flag("required") && !flag("conditional") && scope_all;
        let after = label
            .split_once(" row value ")
            .map_or(label, |(_, rest)| rest);
        columns.push(json!({
            "key": fact_ref,
            "label": member_text(after, fact_ref),
            "control": control(value_type, member.get("accepted_values").and_then(Value::as_array)),
            "required": required,
        }));
    }
    for (member_index, member) in members.iter().enumerate() {
        let Some(member) = member.as_object() else {
            continue;
        };
        let own = columns[member_index]["key"]
            .as_str()
            .unwrap_or("")
            .to_owned();
        if let Some(when) = member_when(member, &own, &columns) {
            columns[member_index]["when"] = when;
        }
    }
    Ok(columns)
}

struct Collection {
    entry: usize,
    section: String,
    required: bool,
    max_rows: u64,
    columns: Vec<Value>,
}

pub(super) fn read(doc: &Value, data: Option<&Value>) -> Result<Value, SourceError> {
    let site = doc["site"].as_str().unwrap_or("");
    let task = doc["task"].as_str().unwrap_or("");
    let list = doc
        .get("fields")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("fields must be an array"))?;
    let entries = list
        .iter()
        .enumerate()
        .map(|(index, value)| entry(index, value))
        .collect::<Result<Vec<_>, _>>()?;

    let mut consumed: HashSet<usize> = HashSet::new();
    let mut collections: Vec<Collection> = Vec::new();
    let mut manual: Vec<Value> = Vec::new();
    for (index, e) in entries
        .iter()
        .enumerate()
        .filter(|(_, e)| e.shape == "row_collection")
    {
        let section = section_of(e.label);
        let declared = e.value.get("row_collection").and_then(Value::as_object);
        let (columns, required, max_rows) = if let Some(declared) = declared {
            (
                member_columns(index, declared)?,
                declared
                    .get("required")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                declared
                    .get("max_items")
                    .and_then(Value::as_u64)
                    .map_or(DEFAULT_MAX_ROWS, |max| max.clamp(1, 200)),
            )
        } else {
            let prefix = format!("{section} row value ");
            let mut columns = Vec::new();
            for (member_index, member) in entries.iter().enumerate() {
                if member.shape != "scalar" || consumed.contains(&member_index) {
                    continue;
                }
                if let Some(rest) = member.label.trim_end_matches('.').strip_prefix(&prefix) {
                    consumed.insert(member_index);
                    columns.push(json!({
                        "key": member.fact_ref,
                        "label": member_text(rest, member.fact_ref),
                        "control": control(
                            member.value_type,
                            member.value.get("accepted_values").and_then(Value::as_array),
                        ),
                        "required": false,
                    }));
                }
            }
            (columns, false, DEFAULT_MAX_ROWS)
        };
        if columns.is_empty() {
            let label = if section.is_empty() {
                e.fact_ref
            } else {
                section.as_str()
            };
            manual.push(json!({"path": e.fact_ref, "label": label}));
        } else {
            collections.push(Collection {
                entry: index,
                section,
                required,
                max_rows,
                columns,
            });
        }
    }

    // Leading words shared by every section are not repeated in group names.
    let sections: Vec<&str> = entries
        .iter()
        .enumerate()
        .filter(|(index, e)| e.shape == "scalar" && !consumed.contains(index))
        .filter_map(|(_, e)| e.label.split_once(" value labelled ").map(|(s, _)| s))
        .collect();
    let mut prefix: Vec<&str> = sections
        .first()
        .map(|s| s.split_whitespace().collect())
        .unwrap_or_default();
    for section in &sections {
        let words: Vec<_> = section.split_whitespace().collect();
        let shared = prefix
            .iter()
            .zip(words)
            .take_while(|(a, b)| **a == *b)
            .count();
        prefix.truncate(shared);
    }
    let prefix = if prefix.is_empty() {
        String::new()
    } else {
        prefix.join(" ") + " "
    };

    let mut fields: Vec<Value> = Vec::new();
    let mut groups: Vec<Value> = Vec::new();
    for (index, e) in entries.iter().enumerate() {
        match e.shape {
            "scalar" if !consumed.contains(&index) => {
                let (group, label, required) = parse_label(e.label);
                if !groups.iter().any(|g: &Value| g["key"] == group.as_str()) {
                    let name = group.strip_prefix(&prefix).unwrap_or(&group);
                    groups.push(json!({"key":group,"name":name,"row":null,"context":[]}));
                }
                let control = control(
                    e.value_type,
                    e.value.get("accepted_values").and_then(Value::as_array),
                );
                let required = required && control["kind"] != "checkbox";
                let label = if label.is_empty() {
                    e.fact_ref.to_owned()
                } else {
                    label
                };
                fields.push(json!({"path":e.fact_ref,"label":label,"required":required,"group":group,"control":control}));
            }
            "document" => {
                let (_, label, _) = parse_label(e.label);
                let label = if label.is_empty() {
                    e.fact_ref.to_owned()
                } else {
                    label
                };
                manual.push(json!({"path": e.fact_ref, "label": label}));
            }
            _ => {}
        }
    }
    for collection in collections {
        let section = collection.section;
        let group = match groups
            .iter()
            .filter_map(|g| g["key"].as_str())
            .find(|key| key.ends_with(section.as_str()))
        {
            Some(key) => key.to_owned(),
            None => {
                groups.push(json!({"key":section,"name":section,"row":null,"context":[]}));
                section.clone()
            }
        };
        let label = if section.is_empty() {
            entries[collection.entry].fact_ref
        } else {
            section.as_str()
        };
        fields.push(json!({
            "path": entries[collection.entry].fact_ref,
            "label": label,
            "required": collection.required,
            "group": group,
            "control": {
                "kind": "rows",
                "columns": collection.columns,
                "min_rows": 0,
                "max_rows": collection.max_rows,
                "item": item_of(&section),
            },
        }));
    }
    apply_data(&mut fields, data)?;

    let mut session: String = format!("anyweb-{site}-{task}")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '-') {
                c
            } else {
                '-'
            }
        })
        .collect();
    session.truncate(128);
    Ok(json!({
        "schema": "jz.input_form.v1",
        "session_id": session,
        "form_name": format!("{site} {task}"),
        "product": "AnyWeb",
        "expires_at": null,
        "skip_target": null,
        "local_only": true,
        "fields": fields,
        "groups": groups,
        "rules": [],
        "known": {},
        "manual": manual,
        "skipped": [],
    }))
}
