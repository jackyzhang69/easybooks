//! Shape-and-type acceptance of submitted answers for a prepared model.
//!
//! Completeness (required answers and conditional rules) is enforced by the
//! page and re-validated by each product's own authority; this module only
//! checks that every submitted answer fits the control that asked for it and
//! returns it in canonical form.

use super::Prepared;
use chrono::NaiveDate;
use regex::Regex;
use serde_json::{Map, Value};
use std::collections::{BTreeSet, HashMap};

const INVALID_VALUE_MESSAGE: &str = "This answer does not fit its field.";

/// Canonical answers accepted from a page submission.
#[derive(Debug)]
pub struct Accepted {
    /// Answers keyed by field path, coerced by control.
    pub values: Map<String, Value>,
    /// Paths whose answer was blank and therefore cleared.
    pub cleared: Vec<String>,
    /// Paths the user chose to skip, sorted and deduplicated.
    pub skipped: Vec<String>,
}

/// One reason a submission was not accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issue {
    pub code: &'static str,
    pub paths: Vec<String>,
    pub message: String,
}

impl Issue {
    /// Serialise as `{"code","paths","message"}`.
    pub fn to_json(&self) -> Value {
        serde_json::json!({
            "code": self.code,
            "paths": self.paths,
            "message": self.message,
        })
    }

    fn at(code: &'static str, path: &str, message: &str) -> Self {
        Self {
            code,
            paths: vec![path.to_owned()],
            message: message.to_owned(),
        }
    }

    fn invalid_value(path: &str) -> Self {
        Self::at("invalid_value", path, INVALID_VALUE_MESSAGE)
    }
}

impl Prepared {
    /// Check the shape and type of submitted answers and skips.
    ///
    /// `values` maps page field paths to answers; `skipped` is `null`, absent,
    /// or an array of paths of `skippable` page fields.
    pub fn accept(&self, values: &Value, skipped: Option<&Value>) -> Result<Accepted, Vec<Issue>> {
        let Some(submitted) = values.as_object() else {
            return Err(vec![Issue {
                code: "input_value_invalid",
                paths: Vec::new(),
                message: "Answers must be a JSON object keyed by field path.".to_owned(),
            }]);
        };

        let page_fields: HashMap<&str, &Value> = self
            .as_value()
            .get("fields")
            .and_then(Value::as_array)
            .map(|fields| {
                fields
                    .iter()
                    .filter(|field| !is_true(field.get("candidate")))
                    .filter_map(|field| {
                        field
                            .get("path")
                            .and_then(Value::as_str)
                            .map(|path| (path, field))
                    })
                    .collect()
            })
            .unwrap_or_default();

        let mut issues = Vec::new();
        let mut accepted = Map::new();
        let mut cleared = Vec::new();

        for (path, raw) in submitted {
            let Some(field) = page_fields.get(path.as_str()) else {
                issues.push(Issue::at(
                    "unknown_field",
                    path,
                    "This field is not part of the form.",
                ));
                continue;
            };
            match coerce_field(field, raw) {
                Ok(Some(value)) => {
                    accepted.insert(path.clone(), value);
                }
                Ok(None) => cleared.push(path.clone()),
                Err(()) => issues.push(Issue::invalid_value(path)),
            }
        }

        let mut skip_set = BTreeSet::new();
        match skipped {
            None | Some(Value::Null) => {}
            Some(Value::Array(items)) => {
                for item in items {
                    let path = item.as_str();
                    let skippable = path
                        .and_then(|path| page_fields.get(path))
                        .is_some_and(|field| is_true(field.get("skippable")));
                    match (path, skippable) {
                        (Some(path), true) => {
                            skip_set.insert(path.to_owned());
                        }
                        (Some(path), false) => issues.push(Issue::at(
                            "invalid_skip",
                            path,
                            "This field cannot be skipped.",
                        )),
                        (None, _) => issues.push(Issue {
                            code: "invalid_skip",
                            paths: Vec::new(),
                            message: "Skipped fields must be listed by path.".to_owned(),
                        }),
                    }
                }
            }
            Some(_) => issues.push(Issue {
                code: "invalid_skip",
                paths: Vec::new(),
                message: "Skipped fields must be an array of paths.".to_owned(),
            }),
        }

        if !issues.is_empty() {
            return Err(issues);
        }

        cleared.sort();
        let skipped = skip_set
            .into_iter()
            .filter(|path| !accepted.contains_key(path))
            .collect();
        Ok(Accepted {
            values: accepted,
            cleared,
            skipped,
        })
    }
}

fn is_true(value: Option<&Value>) -> bool {
    value.and_then(Value::as_bool) == Some(true)
}

fn is_blank(raw: &Value) -> bool {
    match raw {
        Value::Null => true,
        Value::String(text) => text.trim().is_empty(),
        _ => false,
    }
}

/// `Ok(None)` = cleared, `Err(())` = does not fit.
fn coerce_field(field: &Value, raw: &Value) -> Result<Option<Value>, ()> {
    let control = field.get("control").ok_or(())?;
    if control.get("kind").and_then(Value::as_str) == Some("rows") {
        return coerce_rows(control, raw);
    }
    coerce_cell(
        control,
        field.get("constraints"),
        is_true(field.get("integer")),
        raw,
    )
}

fn coerce_rows(control: &Value, raw: &Value) -> Result<Option<Value>, ()> {
    if raw.is_null() {
        return Ok(None);
    }
    let rows = raw.as_array().ok_or(())?;
    let max_rows = control
        .get("max_rows")
        .and_then(Value::as_u64)
        .unwrap_or(200) as usize;
    if rows.len() > max_rows {
        return Err(());
    }
    let columns: HashMap<&str, &Value> = control
        .get("columns")
        .and_then(Value::as_array)
        .ok_or(())?
        .iter()
        .filter_map(|column| {
            column
                .get("key")
                .and_then(Value::as_str)
                .map(|key| (key, column))
        })
        .collect();

    let mut kept = Vec::new();
    for row in rows {
        let cells = row.as_object().ok_or(())?;
        let mut accepted = Map::new();
        for (key, cell) in cells {
            let column = columns.get(key.as_str()).ok_or(())?;
            let cell_control = column.get("control").ok_or(())?;
            if let Some(value) = coerce_cell(
                cell_control,
                column.get("constraints"),
                is_true(column.get("integer")),
                cell,
            )? {
                accepted.insert(key.clone(), value);
            }
        }
        if !accepted.is_empty() {
            kept.push(Value::Object(accepted));
        }
    }
    if kept.is_empty() {
        Ok(None)
    } else {
        Ok(Some(Value::Array(kept)))
    }
}

fn coerce_cell(
    control: &Value,
    constraints: Option<&Value>,
    integer: bool,
    raw: &Value,
) -> Result<Option<Value>, ()> {
    let kind = control.get("kind").and_then(Value::as_str).ok_or(())?;
    if kind == "checkbox" {
        return coerce_checkbox(control, raw);
    }
    if is_blank(raw) {
        return Ok(None);
    }
    match kind {
        "text" | "text_area" => {
            let text = raw.as_str().ok_or(())?;
            fits_constraints(text, constraints)?;
            Ok(Some(raw.clone()))
        }
        "date" => {
            let text = raw.as_str().ok_or(())?;
            if !is_iso_date(text) {
                return Err(());
            }
            Ok(Some(raw.clone()))
        }
        "number" => parse_number(raw, integer).map(Some).ok_or(()),
        "yes_no" => match raw {
            Value::Bool(_) => Ok(Some(raw.clone())),
            Value::String(text) => match text.trim().to_ascii_lowercase().as_str() {
                "true" | "yes" => Ok(Some(Value::Bool(true))),
                "false" | "no" => Ok(Some(Value::Bool(false))),
                _ => Err(()),
            },
            _ => Err(()),
        },
        "select" => {
            let options = control.get("values").and_then(Value::as_array).ok_or(())?;
            find_option(options, raw)
                .map(|option| Some(option.clone()))
                .ok_or(())
        }
        _ => Err(()),
    }
}

fn coerce_checkbox(control: &Value, raw: &Value) -> Result<Option<Value>, ()> {
    let checked_value = control
        .get("values")
        .and_then(Value::as_array)
        .and_then(|values| values.first())
        .ok_or(())?;
    match raw {
        Value::Null => Ok(None),
        Value::Bool(false) => Ok(None),
        Value::String(text) if text.trim().is_empty() => Ok(None),
        Value::Bool(true) => Ok(Some(checked_value.clone())),
        _ if scalar_matches(checked_value, raw) => Ok(Some(checked_value.clone())),
        _ => Err(()),
    }
}

fn fits_constraints(text: &str, constraints: Option<&Value>) -> Result<(), ()> {
    let Some(constraints) = constraints else {
        return Ok(());
    };
    let length = text.chars().count() as u64;
    if constraints
        .get("minLength")
        .and_then(Value::as_u64)
        .is_some_and(|min| length < min)
    {
        return Err(());
    }
    if constraints
        .get("maxLength")
        .and_then(Value::as_u64)
        .is_some_and(|max| length > max)
    {
        return Err(());
    }
    if let Some(pattern) = constraints.get("pattern").and_then(Value::as_str) {
        // Same semantics as the HTML `pattern` attribute: the whole value must
        // match. An uncompilable pattern is ignored.
        if let Ok(regex) = Regex::new(&format!("^(?:{pattern})$")) {
            if !regex.is_match(text) {
                return Err(());
            }
        }
    }
    Ok(())
}

fn is_iso_date(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() == 10
        && bytes.iter().enumerate().all(|(index, byte)| match index {
            4 | 7 => *byte == b'-',
            _ => byte.is_ascii_digit(),
        })
        && NaiveDate::parse_from_str(text, "%Y-%m-%d").is_ok()
}

fn parse_number(raw: &Value, integer: bool) -> Option<Value> {
    let number = match raw {
        Value::Number(number) => number.clone(),
        Value::String(text) => {
            let text = text.trim();
            if let Ok(value) = text.parse::<i64>() {
                serde_json::Number::from(value)
            } else if let Ok(value) = text.parse::<u64>() {
                serde_json::Number::from(value)
            } else {
                serde_json::Number::from_f64(text.parse::<f64>().ok()?)?
            }
        }
        _ => return None,
    };
    if !integer || number.is_i64() || number.is_u64() {
        return Some(Value::Number(number));
    }
    let float = number.as_f64()?;
    if float.fract() == 0.0 && float.abs() < 9_007_199_254_740_992.0 {
        Some(Value::Number(serde_json::Number::from(float as i64)))
    } else {
        None
    }
}

fn find_option<'a>(options: &'a [Value], raw: &Value) -> Option<&'a Value> {
    options
        .iter()
        .find(|option| *option == raw)
        .or_else(|| options.iter().find(|option| scalar_matches(option, raw)))
}

fn scalar_form(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Bool(_) | Value::Number(_) => Some(value.to_string()),
        _ => None,
    }
}

fn scalar_matches(option: &Value, raw: &Value) -> bool {
    option == raw
        || scalar_form(option)
            .zip(scalar_form(raw))
            .is_some_and(|(left, right)| left == right)
}

#[cfg(test)]
mod tests {
    use super::super::{Prepared, INPUT_FORM_SCHEMA};
    use serde_json::{json, Value};

    fn model(fields: Vec<Value>, skip_target: Value) -> Prepared {
        Prepared::new(json!({
            "schema": INPUT_FORM_SCHEMA,
            "session_id": "accept-test",
            "form_name": "Accept",
            "product": "",
            "return_note": "",
            "expires_at": null,
            "skip_target": skip_target,
            "fields": fields,
            "groups": [{"key": "g", "name": "Group", "row": null, "context": []}],
            "rules": [],
            "known": {},
            "manual": [],
            "skipped": []
        }))
        .expect("test model is valid")
    }

    fn field(path: &str, control: Value) -> Value {
        json!({"path": path, "label": path, "control": control, "group": "g"})
    }

    fn codes(issues: &[super::Issue]) -> Vec<(&'static str, Vec<String>)> {
        let mut found: Vec<_> = issues
            .iter()
            .map(|issue| (issue.code, issue.paths.clone()))
            .collect();
        found.sort();
        found
    }

    #[test]
    fn accept_coerces_by_control_and_reports_unknown_and_invalid() {
        let mut name = field("name", json!({"kind": "text"}));
        name["constraints"] = json!({"maxLength": 5, "pattern": "[A-Za-z]+"});
        let mut free = field("free", json!({"kind": "text"}));
        free["constraints"] = json!({"pattern": "("});
        let mut age = field("age", json!({"kind": "number"}));
        age["integer"] = json!(true);
        let mut hidden = field("hidden", json!({"kind": "text"}));
        hidden["candidate"] = json!(true);
        let prepared = model(
            vec![
                name,
                free,
                field("born", json!({"kind": "date"})),
                age,
                field("weight", json!({"kind": "number"})),
                field("married", json!({"kind": "yes_no"})),
                field(
                    "colour",
                    json!({"kind": "select", "values": ["Red", "Green"]}),
                ),
                field("size", json!({"kind": "select", "values": [1, "two"]})),
                field("agree", json!({"kind": "checkbox", "values": ["on"]})),
                field("later", json!({"kind": "checkbox", "values": ["on"]})),
                field("notes", json!({"kind": "text_area"})),
                field("gone", json!({"kind": "text"})),
                hidden,
            ],
            Value::Null,
        );

        let accepted = prepared
            .accept(
                &json!({
                    "name": "Ada",
                    "free": "anything (",
                    "born": "1990-02-03",
                    "age": "42",
                    "weight": "62.5",
                    "married": "Yes",
                    "colour": "Red",
                    "size": "1",
                    "agree": true,
                    "later": false,
                    "notes": "   ",
                    "gone": null
                }),
                None,
            )
            .expect("valid answers are accepted");
        assert_eq!(accepted.values["name"], json!("Ada"));
        assert_eq!(accepted.values["free"], json!("anything ("));
        assert_eq!(accepted.values["born"], json!("1990-02-03"));
        assert_eq!(accepted.values["age"], json!(42));
        assert_eq!(accepted.values["weight"], json!(62.5));
        assert_eq!(accepted.values["married"], json!(true));
        assert_eq!(accepted.values["colour"], json!("Red"));
        assert_eq!(accepted.values["size"], json!(1));
        assert_eq!(accepted.values["agree"], json!("on"));
        assert_eq!(accepted.values.len(), 9);
        assert_eq!(accepted.cleared, vec!["gone", "later", "notes"]);
        assert!(accepted.skipped.is_empty());

        let issues = prepared
            .accept(
                &json!({
                    "name": "Adalovelace",
                    "born": "1990-02-30",
                    "age": 4.5,
                    "weight": "heavy",
                    "married": "maybe",
                    "colour": "Blue",
                    "agree": "no",
                    "zzz": "x",
                    "hidden": "x"
                }),
                None,
            )
            .expect_err("invalid answers are rejected");
        let invalid = |path: &str| ("invalid_value", vec![path.to_owned()]);
        let unknown = |path: &str| ("unknown_field", vec![path.to_owned()]);
        let mut expected = vec![
            invalid("name"),
            invalid("born"),
            invalid("age"),
            invalid("weight"),
            invalid("married"),
            invalid("colour"),
            invalid("agree"),
            unknown("zzz"),
            unknown("hidden"),
        ];
        expected.sort();
        assert_eq!(codes(&issues), expected);
        assert_eq!(
            issues[0].to_json()["message"],
            json!("This answer does not fit its field.")
        );

        // Pattern is anchored like the HTML attribute.
        let issues = prepared
            .accept(&json!({"name": "Ad1"}), None)
            .expect_err("pattern mismatch is rejected");
        assert_eq!(codes(&issues), vec![invalid("name")]);

        let issues = prepared
            .accept(&json!(["not", "an", "object"]), None)
            .expect_err("non-object answers are rejected");
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].code, "input_value_invalid");
        assert!(issues[0].paths.is_empty());
    }

    #[test]
    fn accept_rows_checks_columns_and_drops_empty_rows() {
        let rows = json!({
            "kind": "rows",
            "columns": [
                {"key": "employer", "label": "Employer", "control": {"kind": "text"}, "required": true},
                {"key": "start", "label": "Start date", "control": {"kind": "date"}},
                {"key": "remote", "label": "Remote", "control": {"kind": "checkbox", "values": ["on"]}}
            ],
            "min_rows": 0,
            "max_rows": 3,
            "item": "job"
        });
        let prepared = model(vec![field("jobs", rows)], Value::Null);

        let accepted = prepared
            .accept(
                &json!({"jobs": [
                    {"employer": "Acme", "start": "2020-01-02", "remote": true},
                    {"employer": "", "start": null, "remote": false},
                    {}
                ]}),
                None,
            )
            .expect("valid rows are accepted");
        assert_eq!(
            accepted.values["jobs"],
            json!([{"employer": "Acme", "start": "2020-01-02", "remote": "on"}])
        );

        let accepted = prepared
            .accept(&json!({"jobs": [{"employer": " "}, {}]}), None)
            .expect("blank rows are accepted");
        assert!(accepted.values.is_empty());
        assert_eq!(accepted.cleared, vec!["jobs"]);

        let accepted = prepared
            .accept(&json!({"jobs": null}), None)
            .expect("null rows are cleared");
        assert_eq!(accepted.cleared, vec!["jobs"]);

        for bad in [
            json!([{"employer": "Acme", "salary": "1"}]),
            json!([{"employer": "Acme", "start": "2020-13-01"}]),
            json!([{"employer": 7}]),
            json!(["Acme"]),
            json!([{}, {}, {}, {}]),
            json!({"employer": "Acme"}),
            json!("Acme"),
        ] {
            let issues = prepared
                .accept(&json!({"jobs": bad.clone()}), None)
                .expect_err("invalid rows are rejected");
            assert_eq!(
                codes(&issues),
                vec![("invalid_value", vec!["jobs".to_owned()])],
                "{bad}"
            );
        }
    }

    #[test]
    fn accept_skip_requires_skippable_and_value_wins() {
        let mut skippable = field("passport", json!({"kind": "text"}));
        skippable["skippable"] = json!(true);
        let mut other_skippable = field("visa", json!({"kind": "text"}));
        other_skippable["skippable"] = json!(true);
        let prepared = model(
            vec![
                skippable,
                other_skippable,
                field("name", json!({"kind": "text"})),
            ],
            json!("the office"),
        );

        let accepted = prepared.accept(&json!({}), None).expect("no skips");
        assert!(accepted.skipped.is_empty());
        let accepted = prepared
            .accept(&json!({}), Some(&Value::Null))
            .expect("null skips");
        assert!(accepted.skipped.is_empty());

        let accepted = prepared
            .accept(
                &json!({"passport": "X1", "visa": null}),
                Some(&json!(["visa", "passport", "visa"])),
            )
            .expect("skips are accepted");
        assert_eq!(accepted.skipped, vec!["visa"]);
        assert_eq!(accepted.values["passport"], json!("X1"));
        assert_eq!(accepted.cleared, vec!["visa"]);

        let accepted = prepared
            .accept(&json!({}), Some(&json!(["visa", "passport"])))
            .expect("skips are sorted");
        assert_eq!(accepted.skipped, vec!["passport", "visa"]);

        for bad in [
            json!(["name"]),
            json!(["nowhere"]),
            json!([3]),
            json!("visa"),
        ] {
            let issues = prepared
                .accept(&json!({}), Some(&bad))
                .expect_err("invalid skips are rejected");
            assert_eq!(issues.len(), 1, "{bad}");
            assert_eq!(issues[0].code, "invalid_skip", "{bad}");
        }
    }
}
