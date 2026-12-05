//! JSON Schema documents (`{properties, required, …}`), including the
//! `x-anypdf-guidance` conditional rules and `x-anypdf-field-access` manual list.
use super::super::infer::clean;
use super::{check_current, humanize, insert_text, invalid, SourceError};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};

type Props = Map<String, Value>;

const MAX_SELECT: usize = 2000;
const DEFAULT_MAX_ROWS: u64 = 50;
const SMALL_WORDS: [&str; 9] = ["of", "the", "a", "an", "and", "or", "in", "for", "to"];

fn type_of(prop: &Props) -> Option<&str> {
    match prop.get("type") {
        Some(Value::String(kind)) => Some(kind.as_str()),
        Some(Value::Array(kinds)) => kinds
            .iter()
            .filter_map(Value::as_str)
            .find(|kind| *kind != "null"),
        _ => None,
    }
}

fn is_object_schema(prop: &Props) -> bool {
    match type_of(prop) {
        Some("object") => true,
        None => prop.get("properties").is_some_and(Value::is_object),
        _ => false,
    }
}

fn is_array_schema(prop: &Props) -> bool {
    type_of(prop) == Some("array")
}

fn text_of<'a>(prop: &'a Props, key: &str) -> &'a str {
    prop.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
}

fn required_of(schema: &Props) -> HashSet<String> {
    schema
        .get("required")
        .and_then(Value::as_array)
        .map(|names| {
            names
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// `(label, help)`: label is the title, else the description, else the humanised
/// key; help is the description when a title exists and differs. An array
/// without a title keeps its description as help and is labelled by its key.
fn label_text(prop: &Props, key: &str, array: bool) -> (String, String) {
    let title = text_of(prop, "title");
    let description = text_of(prop, "description");
    if !title.is_empty() {
        let help = if description != title {
            description
        } else {
            ""
        };
        (title.to_owned(), help.to_owned())
    } else if array {
        (humanize(key), description.to_owned())
    } else if !description.is_empty() {
        (description.to_owned(), String::new())
    } else {
        (humanize(key), String::new())
    }
}

fn enum_values(prop: &Props) -> Option<Vec<Value>> {
    let values: Vec<Value> = prop
        .get("enum")?
        .as_array()?
        .iter()
        .filter(|v| v.is_string() || v.is_boolean() || v.is_number())
        .cloned()
        .collect();
    (!values.is_empty()).then_some(values)
}

fn is_date(prop: &Props) -> bool {
    matches!(type_of(prop), None | Some("string"))
        && (prop.get("format").and_then(Value::as_str) == Some("date")
            || text_of(prop, "title").contains("YYYY-MM-DD")
            || text_of(prop, "description").contains("YYYY-MM-DD"))
}

struct Spec {
    control: Value,
    integer: bool,
    constraints: Props,
}

fn scalar_spec(prop: &Props) -> Spec {
    let kind = type_of(prop);
    let mut constraints = Map::new();
    let mut integer = false;
    let control = if kind == Some("boolean") {
        json!({"kind": "yes_no"})
    } else if let Some(values) = enum_values(prop).filter(|values| values.len() <= MAX_SELECT) {
        json!({"kind": "select", "values": values})
    } else if kind == Some("integer") {
        integer = true;
        json!({"kind": "number"})
    } else if kind == Some("number") {
        json!({"kind": "number"})
    } else if is_date(prop) {
        json!({"kind": "date"})
    } else {
        if let Some(pattern) = prop.get("pattern").and_then(Value::as_str) {
            constraints.insert("pattern".to_owned(), json!(pattern));
        }
        for key in ["minLength", "maxLength"] {
            if let Some(length) = prop.get(key).and_then(Value::as_u64) {
                constraints.insert(key.to_owned(), json!(length));
            }
        }
        let long = prop
            .get("maxLength")
            .and_then(Value::as_u64)
            .is_some_and(|max| max > 200);
        json!({"kind": if long { "text_area" } else { "text" }})
    };
    Spec {
        control,
        integer,
        constraints,
    }
}

/// First words that make a title a question stem, not a group name.
const OPENING_WORDS: [&str; 27] = [
    "have", "do", "did", "does", "are", "is", "was", "were", "will", "would", "can", "could", "if",
    "what", "which", "who", "when", "where", "please", "the", "a", "an", "your", "my", "you", "i",
    "row",
];

fn word_key(word: &str) -> String {
    word.trim_matches(|c: char| !c.is_alphanumeric())
        .to_lowercase()
}

/// A candidate group name from leading words: trailing connector words and
/// punctuation removed; needs ≥ 2 words and a first word that is not a
/// question opener.
fn candidate_name(words: &[&str], keys: &[String]) -> Option<String> {
    let mut end = words.len();
    while end > 0 && (keys[end - 1].is_empty() || SMALL_WORDS.contains(&keys[end - 1].as_str())) {
        end -= 1;
    }
    if end < 2 || OPENING_WORDS.contains(&keys[0].as_str()) {
        return None;
    }
    let joined = words[..end].join(" ");
    let name = joined.trim_end_matches(|c: char| !c.is_alphanumeric() && c != ')');
    (!name.is_empty()).then(|| name.to_owned())
}

/// Longest leading-word prefix (≥ 2 words) of the titles that at least two
/// titles and at least half of them share.
fn leading_words(titles: &[String]) -> Option<String> {
    let split: Vec<Vec<&str>> = titles
        .iter()
        .map(|title| title.split_whitespace().collect())
        .collect();
    let needed = ((titles.len() + 1) / 2).max(2);
    let longest = split.iter().map(Vec::len).max()?;
    for len in (2..=longest).rev() {
        // (normalised words, count, index of the first title having them)
        let mut seen: Vec<(Vec<String>, usize, usize)> = Vec::new();
        for (index, words) in split.iter().enumerate() {
            if words.len() < len {
                continue;
            }
            let keys: Vec<String> = words[..len].iter().map(|word| word_key(word)).collect();
            match seen.iter_mut().find(|entry| entry.0 == keys) {
                Some(entry) => entry.1 += 1,
                None => seen.push((keys, 1, index)),
            }
        }
        let mut shared: Vec<(Vec<String>, usize, usize)> =
            seen.into_iter().filter(|entry| entry.1 >= needed).collect();
        shared.sort_by(|a, b| b.1.cmp(&a.1));
        for (keys, _, index) in shared {
            if let Some(name) = candidate_name(&split[index][..len], &keys) {
                return Some(name);
            }
        }
    }
    None
}

/// Readable name from a key prefix: a repeated adjacent word is dropped,
/// `rec<N>` becomes `record N`, and digits glued to a word are separated.
fn humanize_prefix(prefix: &str) -> String {
    let mut tokens: Vec<&str> = Vec::new();
    for token in prefix.split('_').filter(|token| !token.is_empty()) {
        if tokens
            .last()
            .is_some_and(|last| last.eq_ignore_ascii_case(token))
        {
            continue;
        }
        tokens.push(token);
    }
    let mut words: Vec<String> = Vec::new();
    for token in tokens {
        let letters = token.trim_end_matches(|c: char| c.is_ascii_digit());
        let digits = &token[letters.len()..];
        if letters.is_empty() || digits.is_empty() {
            words.push(token.to_owned());
        } else if letters.eq_ignore_ascii_case("rec") {
            words.push("record".to_owned());
            words.push(digits.to_owned());
        } else {
            words.push(letters.to_owned());
            words.push(digits.to_owned());
        }
    }
    humanize(&words.join(" "))
}

/// Prefix grouping for the root's flat properties: `property key → (group key, group name)`.
fn flat_groups(candidates: &[(&String, &Props)]) -> HashMap<String, (String, String)> {
    let mut assigned: Vec<(String, String)> = Vec::new();
    for (key, _) in candidates {
        let tokens: Vec<&str> = key.split('_').collect();
        for n in (1..tokens.len()).rev() {
            let prefix = tokens[..n].join("_");
            // A one-letter last token ("…_q") is a list marker, not a group.
            if prefix.is_empty() || tokens[n - 1].chars().count() <= 1 {
                continue;
            }
            let needle = format!("{prefix}_");
            if candidates
                .iter()
                .filter(|(other, _)| other.starts_with(&needle))
                .count()
                >= 3
            {
                assigned.push(((*key).clone(), prefix));
                break;
            }
        }
    }
    let mut order: Vec<&String> = Vec::new();
    for (_, group) in &assigned {
        if !order.contains(&group) {
            order.push(group);
        }
    }
    let mut names: Vec<(String, String)> = Vec::new();
    for group in order {
        let needle = format!("{group}_");
        let titles: Vec<String> = candidates
            .iter()
            .filter(|(key, _)| key.starts_with(&needle))
            .map(|(key, prop)| {
                let (label, _) = label_text(prop, key, false);
                clean(&label, is_date(prop)).display.to_string()
            })
            .collect();
        let name = leading_words(&titles).unwrap_or_else(|| humanize_prefix(group));
        names.push((group.clone(), name));
    }
    let duplicated: Vec<String> = names
        .iter()
        .filter(|(_, name)| names.iter().filter(|(_, other)| other == name).count() > 1)
        .map(|(group, _)| group.clone())
        .collect();
    for (group, name) in names.iter_mut() {
        if duplicated.contains(group) {
            *name = format!("{name} — {}", humanize(group));
        }
    }
    assigned
        .into_iter()
        .filter_map(|(key, group)| {
            let name = names.iter().find(|(g, _)| *g == group)?.1.clone();
            Some((key, (group, name)))
        })
        .collect()
}

enum Scope<'a> {
    Flat(&'a HashMap<String, (String, String)>),
    Group(&'a str, &'a str),
}

#[derive(Default)]
struct Walker {
    fields: Vec<Value>,
    groups: Vec<Value>,
    manual: Vec<Value>,
    manual_paths: Vec<String>,
    /// Top-level properties a conditional prohibits outright: never asked.
    skip: HashSet<String>,
}

impl Walker {
    fn is_manual(&self, path: &str) -> bool {
        self.manual_paths.iter().any(|listed| {
            path == listed
                || path
                    .strip_prefix(listed.as_str())
                    .is_some_and(|rest| rest.starts_with('.'))
        })
    }

    fn group_for(&mut self, scope: &Scope<'_>, key: &str) -> String {
        let (group, name) = match scope {
            Scope::Flat(map) => match map.get(key) {
                Some((group, name)) => (group.clone(), name.clone()),
                None => return String::new(),
            },
            Scope::Group(group, name) => ((*group).to_owned(), (*name).to_owned()),
        };
        if !self.groups.iter().any(|g| g["key"] == group.as_str()) {
            self.groups
                .push(json!({"key": group, "name": name, "row": null, "context": []}));
        }
        group
    }

    fn walk(
        &mut self,
        props: &Props,
        required: &HashSet<String>,
        prefix: &str,
        scope: &Scope<'_>,
        data: Option<&Props>,
    ) -> Result<(), SourceError> {
        for (key, value) in props {
            let path = format!("{prefix}{key}");
            let prop = value
                .as_object()
                .ok_or_else(|| invalid(format!("properties.{path} must be an object")))?;
            if prefix.is_empty() && self.skip.contains(key.as_str()) {
                continue;
            }
            if self.is_manual(&path) {
                let (label, _) = label_text(prop, key, false);
                let display = clean(&label, false).display.to_string();
                let label = if display.is_empty() { label } else { display };
                self.manual.push(json!({"path": path, "label": label}));
                continue;
            }
            if is_object_schema(prop) {
                let nested_props = match prop.get("properties") {
                    None => continue,
                    Some(Value::Object(nested)) => nested,
                    Some(_) => {
                        return Err(invalid(format!(
                            "properties.{path}.properties must be an object"
                        )))
                    }
                };
                let nested_data = match data.and_then(|d| d.get(key.as_str())) {
                    None | Some(Value::Null) => None,
                    Some(Value::Object(nested)) => Some(nested),
                    Some(_) => return Err(invalid(format!("data.{path} must be an object"))),
                };
                let (name, _) = label_text(prop, key, true);
                self.walk(
                    nested_props,
                    &required_of(prop),
                    &format!("{path}."),
                    &Scope::Group(&path, &name),
                    nested_data,
                )?;
                continue;
            }
            let current = data
                .and_then(|d| d.get(key.as_str()))
                .filter(|v| !v.is_null());
            let group = self.group_for(scope, key);
            let is_required = required.contains(key.as_str());
            if is_array_schema(prop) {
                let field = rows_field(&path, key, prop, is_required, &group, current)?;
                self.fields.push(field);
            } else {
                let (label, help) = label_text(prop, key, false);
                let spec = scalar_spec(prop);
                let mut field = Map::new();
                field.insert("path".to_owned(), json!(path));
                field.insert("label".to_owned(), json!(label));
                field.insert("required".to_owned(), json!(is_required));
                field.insert("group".to_owned(), json!(group));
                field.insert("control".to_owned(), spec.control);
                insert_text(&mut field, "help", &help);
                if !spec.constraints.is_empty() {
                    field.insert("constraints".to_owned(), Value::Object(spec.constraints));
                }
                if spec.integer {
                    field.insert("integer".to_owned(), Value::Bool(true));
                }
                if let Some(current) = current {
                    field.insert("current".to_owned(), check_current(&path, current, false)?);
                }
                self.fields.push(Value::Object(field));
            }
        }
        Ok(())
    }
}

fn column(key: &str, label: &str, help: &str, required: bool, spec: Spec) -> Value {
    let mut column = Map::new();
    column.insert("key".to_owned(), json!(key));
    column.insert("label".to_owned(), json!(label));
    column.insert("control".to_owned(), spec.control);
    column.insert("required".to_owned(), json!(required));
    insert_text(&mut column, "help", help);
    if !spec.constraints.is_empty() {
        column.insert("constraints".to_owned(), Value::Object(spec.constraints));
    }
    if spec.integer {
        column.insert("integer".to_owned(), Value::Bool(true));
    }
    Value::Object(column)
}

fn rows_field(
    path: &str,
    key: &str,
    prop: &Props,
    required: bool,
    group: &str,
    current: Option<&Value>,
) -> Result<Value, SourceError> {
    let (label, help) = label_text(prop, key, true);
    let items = prop
        .get("items")
        .and_then(Value::as_object)
        .ok_or_else(|| invalid(format!("properties.{path}.items must be an object")))?;
    let mut columns = Vec::new();
    if let Some(column_props) = items.get("properties").and_then(Value::as_object) {
        let item_required = required_of(items);
        for (column_key, value) in column_props {
            let column_path = format!("properties.{path}.items.properties.{column_key}");
            let column_prop = value
                .as_object()
                .ok_or_else(|| invalid(format!("{column_path} must be an object")))?;
            if is_object_schema(column_prop) || is_array_schema(column_prop) {
                return Err(invalid(format!("{column_path} must be a scalar property")));
            }
            let (column_label, column_help) = label_text(column_prop, column_key, false);
            columns.push(column(
                column_key,
                &column_label,
                &column_help,
                item_required.contains(column_key.as_str()),
                scalar_spec(column_prop),
            ));
        }
    } else if is_object_schema(items) || is_array_schema(items) {
        return Err(invalid(format!(
            "properties.{path}.items must describe scalar values or an object with properties"
        )));
    } else {
        columns.push(column("value", &label, "", false, scalar_spec(items)));
    }
    if let Some(conditions) = items.get("allOf") {
        apply_item_conditions(conditions, &mut columns);
    }
    if columns.is_empty() {
        return Err(invalid(format!(
            "properties.{path}.items.properties must not be empty"
        )));
    }
    let max_rows = prop
        .get("maxItems")
        .and_then(Value::as_u64)
        .map_or(DEFAULT_MAX_ROWS, |max| max.clamp(1, 200));
    let min_rows = prop
        .get("minItems")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .min(max_rows);
    let mut field = Map::new();
    field.insert("path".to_owned(), json!(path));
    field.insert("label".to_owned(), json!(label));
    field.insert("required".to_owned(), json!(required));
    field.insert("group".to_owned(), json!(group));
    field.insert(
        "control".to_owned(),
        json!({"kind": "rows", "columns": columns, "min_rows": min_rows, "max_rows": max_rows}),
    );
    insert_text(&mut field, "help", &help);
    if let Some(current) = current {
        field.insert("current".to_owned(), check_current(path, current, true)?);
    }
    Ok(Value::Object(field))
}

fn condition_text(base: &str, value: &Value) -> Result<String, SourceError> {
    match value {
        Value::Bool(flag) => Ok(flag.to_string()),
        Value::String(text) => Ok(text.clone()),
        Value::Number(number) => Ok(number.to_string()),
        _ => Err(invalid(format!("{base} must be a scalar"))),
    }
}

fn rules_of(doc: &Props) -> Result<Vec<Value>, SourceError> {
    let Some(list) = doc
        .get("x-anypdf-guidance")
        .and_then(|guidance| guidance.get("conditional_rules"))
    else {
        return Ok(Vec::new());
    };
    let base = "x-anypdf-guidance.conditional_rules";
    let list = list
        .as_array()
        .ok_or_else(|| invalid(format!("{base} must be an array")))?;
    let mut rules = Vec::new();
    for (index, rule) in list.iter().enumerate() {
        let path = format!("{base}[{index}]");
        let rule = rule
            .as_object()
            .ok_or_else(|| invalid(format!("{path} must be an object")))?;
        let string = |key: &str| {
            rule.get(key)
                .and_then(Value::as_str)
                .ok_or_else(|| invalid(format!("{path}.{key} must be a string")))
        };
        let effect = string("effect")?;
        let field = string("field")?;
        let when = rule
            .get("when")
            .and_then(Value::as_object)
            .ok_or_else(|| invalid(format!("{path}.when must be an object")))?;
        let when_field = when
            .get("field")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid(format!("{path}.when.field must be a string")))?;
        if field.contains('[') || when_field.contains('[') {
            continue;
        }
        let mut out = Map::new();
        out.insert("effect".to_owned(), json!(effect));
        out.insert("field".to_owned(), json!(field));
        out.insert("when_field".to_owned(), json!(when_field));
        out.insert(
            "explain".to_owned(),
            json!(rule.get("explain").and_then(Value::as_str).unwrap_or("")),
        );
        if let Some(value) = when.get("equals") {
            out.insert(
                "equals".to_owned(),
                json!(condition_text(&format!("{path}.when.equals"), value)?),
            );
        } else if let Some(values) = when.get("not_in") {
            let values = values
                .as_array()
                .ok_or_else(|| invalid(format!("{path}.when.not_in must be an array")))?;
            let mut normalized = Vec::with_capacity(values.len());
            for value in values {
                let text = condition_text(&format!("{path}.when.not_in"), value)?;
                normalized.push(normalise(&text));
            }
            out.insert("not_in".to_owned(), json!(normalized));
        } else if let Some(value) = when.get("is") {
            out.insert(
                "is".to_owned(),
                json!(condition_text(&format!("{path}.when.is"), value)?),
            );
        } else {
            return Err(invalid(format!(
                "{path}.when must have equals, not_in or is"
            )));
        }
        rules.push(Value::Object(out));
    }
    Ok(rules)
}

fn normalise(text: &str) -> String {
    text.to_lowercase()
        .replace('-', " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

enum Cond {
    Equals(String),
    NotIn(String),
    Is(&'static str),
}

/// Collects rules for native conditionals; keys must be usable top-level fields.
struct Emitter<'a> {
    props: &'a Props,
    absent: &'a HashSet<String>,
    list: Vec<Value>,
}

impl Emitter<'_> {
    fn usable(&self, key: &str) -> bool {
        !self.absent.contains(key)
            && self
                .props
                .get(key)
                .and_then(Value::as_object)
                .is_some_and(|prop| !is_object_schema(prop))
    }

    fn add(&mut self, effect: &str, field: &str, when_field: &str, cond: Cond) {
        if field == when_field || !self.usable(field) || !self.usable(when_field) {
            return;
        }
        let mut rule = Map::new();
        rule.insert("effect".to_owned(), json!(effect));
        rule.insert("field".to_owned(), json!(field));
        rule.insert("when_field".to_owned(), json!(when_field));
        rule.insert("explain".to_owned(), json!(""));
        match cond {
            Cond::Equals(text) => rule.insert("equals".to_owned(), json!(text)),
            Cond::NotIn(text) => rule.insert("not_in".to_owned(), json!([normalise(&text)])),
            Cond::Is(state) => rule.insert("is".to_owned(), json!(state)),
        };
        let rule = Value::Object(rule);
        if !self.list.contains(&rule) {
            self.list.push(rule);
        }
    }
}

enum Guard {
    /// `if.properties` constants, one per named property.
    Consts(Vec<(String, Value)>),
    /// `if: {required: [A]}`
    Present(String),
    /// `if: {anyOf: [{required: [X]}, …]}`
    AnyPresent(Vec<String>),
}

fn is_scalar(value: &Value) -> bool {
    value.is_string() || value.is_boolean() || value.is_number()
}

/// The only key of `{required: [key]}`.
fn single_required(value: &Value) -> Option<String> {
    let list = value.as_object()?.get("required")?.as_array()?;
    match list.as_slice() {
        [Value::String(key)] => Some(key.clone()),
        _ => None,
    }
}

fn guard_of(condition: &Value) -> Option<Guard> {
    let object = condition.as_object()?;
    if let Some(properties) = object.get("properties") {
        if object
            .keys()
            .any(|key| key != "properties" && key != "required")
        {
            return None;
        }
        let properties = properties.as_object().filter(|map| !map.is_empty())?;
        let mut pairs = Vec::new();
        for (key, value) in properties {
            let constant = value.as_object()?.get("const")?;
            if !is_scalar(constant) {
                return None;
            }
            pairs.push((key.clone(), constant.clone()));
        }
        if let Some(required) = object.get("required") {
            for name in required.as_array()? {
                if !properties.contains_key(name.as_str()?) {
                    return None;
                }
            }
        }
        return Some(Guard::Consts(pairs));
    }
    if object.len() == 1 {
        if object.contains_key("required") {
            return single_required(condition).map(Guard::Present);
        }
        if let Some(branches) = object.get("anyOf") {
            let keys: Option<Vec<String>> =
                branches.as_array()?.iter().map(single_required).collect();
            return keys.filter(|keys| !keys.is_empty()).map(Guard::AnyPresent);
        }
    }
    None
}

/// Keys a `not` clause leaves out: `{required: [k]}` or `{anyOf: [{required: [k]}, …]}`.
fn absent_keys(not: &Value) -> Vec<String> {
    let Some(not) = not.as_object() else {
        return Vec::new();
    };
    if let Some(list) = not.get("required") {
        return match list.as_array().map(Vec::as_slice) {
            Some([Value::String(key)]) => vec![key.clone()],
            _ => Vec::new(),
        };
    }
    if let Some(branches) = not.get("anyOf").and_then(Value::as_array) {
        let keys: Option<Vec<String>> = branches.iter().map(single_required).collect();
        return keys.unwrap_or_default();
    }
    Vec::new()
}

/// Keys a `then`/`else` branch prohibits.
fn forbidden_targets(branch: &Value) -> Vec<String> {
    let Some(object) = branch.as_object() else {
        return Vec::new();
    };
    let mut keys = object.get("not").map(absent_keys).unwrap_or_default();
    if let Some(properties) = object.get("properties").and_then(Value::as_object) {
        for (key, value) in properties {
            let null = value.get("type").and_then(Value::as_str) == Some("null");
            let empty = value.get("maxItems").and_then(Value::as_u64) == Some(0);
            if (null || empty) && !keys.contains(key) {
                keys.push(key.clone());
            }
        }
    }
    keys
}

/// Keys a `then` branch requires (`required`, or an array with `minItems ≥ 1`).
fn required_targets(branch: &Value) -> Vec<String> {
    let Some(object) = branch.as_object() else {
        return Vec::new();
    };
    let mut keys: Vec<String> = object
        .get("required")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    if let Some(properties) = object.get("properties").and_then(Value::as_object) {
        for (key, value) in properties {
            let minimum = value.get("minItems").and_then(Value::as_u64).unwrap_or(0);
            if minimum >= 1 && !keys.contains(key) {
                keys.push(key.clone());
            }
        }
    }
    keys
}

/// `{properties: {T: {const: v}}, required: [T]}` → `(T, v)`.
fn then_const(branch: &Value) -> Option<(String, Value)> {
    let object = branch.as_object()?;
    let properties = object.get("properties")?.as_object()?;
    if properties.len() != 1 {
        return None;
    }
    let (key, value) = properties.iter().next()?;
    let constant = value.as_object()?.get("const")?;
    if !is_scalar(constant) {
        return None;
    }
    let required = object.get("required")?.as_array()?;
    if !required.iter().any(|name| name.as_str() == Some(key.as_str())) {
        return None;
    }
    Some((key.clone(), constant.clone()))
}

/// Rules of one `if` / `then` / `else` source.
fn conditional(source: &Props, em: &mut Emitter<'_>) {
    let Some(guard) = source.get("if").and_then(guard_of) else {
        return;
    };
    let then = source.get("then");
    let otherwise = source.get("else");
    match guard {
        Guard::Consts(pairs) if pairs.len() == 1 => {
            let (trigger, constant) = &pairs[0];
            let Ok(text) = condition_text("if", constant) else {
                return;
            };
            if let Some(then) = then {
                for field in required_targets(then) {
                    em.add("required", &field, trigger, Cond::Equals(text.clone()));
                }
                for field in forbidden_targets(then) {
                    em.add("forbidden", &field, trigger, Cond::Equals(text.clone()));
                }
            }
            if let Some(otherwise) = otherwise {
                for field in forbidden_targets(otherwise) {
                    em.add("forbidden", &field, trigger, Cond::NotIn(text.clone()));
                }
            }
        }
        Guard::Consts(pairs) => {
            let all_false = pairs
                .iter()
                .all(|(trigger, constant)| *constant == Value::Bool(false) && em.usable(trigger));
            if !all_false {
                return;
            }
            if let Some(then) = then {
                for field in forbidden_targets(then) {
                    for (trigger, _) in &pairs {
                        em.add("shown", &field, trigger, Cond::Equals("true".to_owned()));
                    }
                }
            }
        }
        Guard::Present(key) => {
            if let Some(then) = then {
                for field in forbidden_targets(then) {
                    em.add("forbidden", &field, &key, Cond::Is("present"));
                }
            }
        }
        Guard::AnyPresent(keys) => {
            let Some((trigger, constant)) = then.and_then(then_const) else {
                return;
            };
            let Ok(text) = condition_text("then", &constant) else {
                return;
            };
            for key in keys {
                em.add("forbidden", &key, &trigger, Cond::NotIn(text.clone()));
            }
        }
    }
}

fn bool_prop(props: &Props, key: &str) -> bool {
    props
        .get(key)
        .and_then(Value::as_object)
        .is_some_and(|prop| type_of(prop) == Some("boolean"))
}

/// `props` keys in property order.
fn in_property_order(props: &Props, keys: &[String]) -> Vec<String> {
    props
        .keys()
        .filter(|key| keys.contains(*key))
        .cloned()
        .collect()
}

/// Keys of a `oneOf` whose branches each require one boolean and exclude all the others.
fn one_of_keys(branches: &[Value], props: &Props) -> Option<Vec<String>> {
    if branches.len() < 2 {
        return None;
    }
    let mut keys: Vec<String> = Vec::new();
    let mut excluded: Vec<Vec<String>> = Vec::new();
    for branch in branches {
        let key = single_required(branch)?;
        if !bool_prop(props, &key) {
            return None;
        }
        let mut others = absent_keys(branch.as_object()?.get("not")?);
        others.sort();
        others.dedup();
        keys.push(key);
        excluded.push(others);
    }
    let mut distinct = keys.clone();
    distinct.sort();
    distinct.dedup();
    if distinct.len() != keys.len() {
        return None;
    }
    for (index, others) in excluded.iter().enumerate() {
        let mut expected: Vec<String> = keys
            .iter()
            .enumerate()
            .filter(|(other, _)| *other != index)
            .map(|(_, key)| key.clone())
            .collect();
        expected.sort();
        if *others != expected {
            return None;
        }
    }
    Some(in_property_order(props, &keys))
}

/// Keys of an `anyOf` whose branches each only require one boolean.
fn any_of_keys(branches: &[Value], props: &Props) -> Option<Vec<String>> {
    if branches.len() < 2 {
        return None;
    }
    let keys: Option<Vec<String>> = branches.iter().map(single_required).collect();
    let keys = keys?;
    let mut distinct = keys.clone();
    distinct.sort();
    distinct.dedup();
    if distinct.len() != keys.len() || !keys.iter().all(|key| bool_prop(props, key)) {
        return None;
    }
    Some(in_property_order(props, &keys))
}

/// Legend of a choice: the shared `"<stem>: <option>"` stem, else the keys'
/// common prefix, else a generic prompt.
fn choice_legend(paths: &[String], props: &Props, exclusive: bool) -> String {
    let titles: Vec<String> = paths
        .iter()
        .map(|key| {
            let prop = props.get(key).and_then(Value::as_object);
            let label = prop.map_or_else(|| humanize(key), |prop| label_text(prop, key, false).0);
            clean(&label, false).display.to_string()
        })
        .collect();
    let stems: Option<Vec<&str>> = titles
        .iter()
        .map(|title| {
            title
                .rsplit_once(": ")
                .map(|(stem, _)| stem.trim())
                .filter(|stem| !stem.is_empty())
        })
        .collect();
    let legend = match stems {
        Some(stems) if stems.iter().all(|s| s.to_lowercase() == stems[0].to_lowercase()) => {
            stems[0].to_owned()
        }
        _ => {
            let split: Vec<Vec<&str>> = paths.iter().map(|path| path.split('_').collect()).collect();
            let mut common = split[0].clone();
            for tokens in &split[1..] {
                let shared = common
                    .iter()
                    .zip(tokens)
                    .take_while(|(a, b)| a == b)
                    .count();
                common.truncate(shared);
            }
            common.retain(|token| !token.is_empty());
            if !common.is_empty() {
                humanize_prefix(&common.join("_"))
            } else if exclusive {
                "Choose one".to_owned()
            } else {
                "Select all that apply".to_owned()
            }
        }
    };
    legend.chars().take(120).collect()
}

/// `forbidden <field> when <member> equals "true"` between members of one choice.
fn is_mutual(rule: &Value, members: &[String]) -> bool {
    rule["effect"] == "forbidden"
        && rule["equals"] == "true"
        && rule["when_field"]
            .as_str()
            .is_some_and(|other| rule["field"] != other && members.iter().any(|m| m == other))
}

struct Native {
    rules: Vec<Value>,
    choices: Vec<Value>,
    absent: HashSet<String>,
}

/// Rules, choices and prohibited properties from native JSON Schema
/// conditionals of the root and of each root `allOf` item. Shapes not
/// recognised are ignored.
fn native_conditionals(
    schema: &Props,
    props: &Props,
    walker: &Walker,
    guidance: &[Value],
) -> Native {
    let mut sources: Vec<&Props> = vec![schema];
    if let Some(items) = schema.get("allOf").and_then(Value::as_array) {
        sources.extend(items.iter().filter_map(Value::as_object));
    }

    let mut absent: HashSet<String> = HashSet::new();
    for item in sources.iter().skip(1) {
        if item.len() != 1 {
            continue;
        }
        let Some(not) = item.get("not") else {
            continue;
        };
        for key in absent_keys(not) {
            let field = props
                .get(&key)
                .and_then(Value::as_object)
                .is_some_and(|prop| !is_object_schema(prop));
            if field {
                absent.insert(key);
            }
        }
    }

    let mut em = Emitter {
        props,
        absent: &absent,
        list: Vec::new(),
    };
    for source in &sources {
        conditional(source, &mut em);
    }
    let rules = em.list;

    // (paths, exclusive)
    let mut candidates: Vec<(Vec<String>, bool)> = Vec::new();
    for source in &sources {
        if let Some(branches) = source.get("oneOf").and_then(Value::as_array) {
            if let Some(paths) = one_of_keys(branches, props) {
                candidates.push((paths, true));
            }
        }
    }
    for source in &sources {
        if let Some(branches) = source.get("anyOf").and_then(Value::as_array) {
            if let Some(paths) = any_of_keys(branches, props) {
                if !candidates.iter().any(|(known, _)| *known == paths) {
                    candidates.push((paths, false));
                }
            }
        }
    }

    let root_required = required_of(schema);
    let mut taken: HashSet<String> = HashSet::new();
    let mut choices: Vec<Value> = Vec::new();
    for (paths, exclusive) in candidates {
        if paths.len() < 2 || paths.len() > 64 {
            continue;
        }
        let unusable = paths.iter().any(|path| {
            root_required.contains(path)
                || absent.contains(path)
                || taken.contains(path)
                || walker.is_manual(path)
        });
        if unusable {
            continue;
        }
        let only_mutual = paths.iter().all(|path| {
            guidance
                .iter()
                .chain(rules.iter())
                .filter(|rule| rule["field"] == path.as_str())
                .all(|rule| is_mutual(rule, &paths))
        });
        if !only_mutual {
            continue;
        }
        let legend = choice_legend(&paths, props, exclusive);
        taken.extend(paths.iter().cloned());
        choices.push(json!({
            "legend": legend,
            "paths": paths,
            "exclusive": exclusive,
            "required": true,
        }));
    }
    Native {
        rules,
        choices,
        absent,
    }
}

/// Column `when` from `items.allOf` items `if: {properties: {C: {const: v}}}`
/// with `then: {required: [K…]}`.
fn apply_item_conditions(conditions: &Value, columns: &mut [Value]) {
    let Some(list) = conditions.as_array() else {
        return;
    };
    for item in list {
        let Some(object) = item.as_object() else {
            continue;
        };
        let Some(Guard::Consts(pairs)) = object.get("if").and_then(guard_of) else {
            continue;
        };
        if pairs.len() != 1 {
            continue;
        }
        let (trigger, constant) = &pairs[0];
        let Ok(text) = condition_text("if", constant) else {
            continue;
        };
        let Some(then) = object.get("then") else {
            continue;
        };
        let trigger_ok = columns.iter().any(|column| {
            column["key"] == trigger.as_str()
                && matches!(
                    column["control"]["kind"].as_str(),
                    Some("yes_no" | "select" | "checkbox")
                )
        });
        if !trigger_ok {
            continue;
        }
        for key in required_targets(then) {
            if key == *trigger {
                continue;
            }
            let Some(column) = columns.iter_mut().find(|column| column["key"] == key.as_str())
            else {
                continue;
            };
            let same = column
                .get("when")
                .map(|when| when["column"] == trigger.as_str());
            match same {
                None => {
                    column["when"] = json!({"column": trigger, "in": [text], "required": true});
                }
                Some(true) => {
                    if let Some(values) = column["when"]["in"].as_array_mut() {
                        let known = values.iter().any(|v| v.as_str() == Some(text.as_str()));
                        if !known && values.len() < 64 {
                            values.push(json!(text));
                        }
                    }
                }
                Some(false) => {}
            }
        }
    }
}

pub(super) fn read(doc: &Value, data: Option<&Value>) -> Result<Value, SourceError> {
    let schema = doc
        .as_object()
        .ok_or_else(|| invalid("schema must be an object"))?;
    let props = schema
        .get("properties")
        .and_then(Value::as_object)
        .ok_or_else(|| invalid("properties must be an object"))?;
    let data = match data {
        None => None,
        Some(data) => {
            let object = data
                .as_object()
                .ok_or_else(|| invalid("data must be an object"))?;
            if object.len() == 2
                && object.contains_key("schema_version")
                && object.contains_key("data")
            {
                Some(
                    object["data"]
                        .as_object()
                        .ok_or_else(|| invalid("data.data must be an object"))?,
                )
            } else {
                Some(object)
            }
        }
    };

    let mut walker = Walker::default();
    if let Some(manual) = schema
        .get("x-anypdf-field-access")
        .and_then(|access| access.get("manual"))
        .and_then(Value::as_array)
    {
        walker.manual_paths = manual
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
    }
    let guidance = rules_of(schema)?;
    let native = native_conditionals(schema, props, &walker, &guidance);
    walker.skip = native.absent;
    let candidates: Vec<(&String, &Props)> = props
        .iter()
        .filter_map(|(key, value)| Some((key, value.as_object()?)))
        .filter(|(key, prop)| {
            !is_object_schema(prop) && !walker.is_manual(key) && !walker.skip.contains(key.as_str())
        })
        .collect();
    let flat = flat_groups(&candidates);
    walker.walk(props, &required_of(schema), "", &Scope::Flat(&flat), data)?;
    let mut rules = guidance;
    for rule in native.rules {
        if !rules.contains(&rule) {
            rules.push(rule);
        }
    }

    let digest = Sha256::digest(
        serde_json::to_vec(doc).map_err(|_| invalid("schema cannot be serialised"))?,
    );
    let hex: String = digest
        .iter()
        .take(6)
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Ok(json!({
        "schema": "jz.input_form.v1",
        "session_id": format!("schema-{hex}"),
        "form_name": text_of(schema, "title"),
        "product": "",
        "expires_at": null,
        "skip_target": null,
        "fields": walker.fields,
        "groups": walker.groups,
        "rules": rules,
        "choices": native.choices,
        "known": {},
        "manual": walker.manual,
        "skipped": [],
    }))
}
