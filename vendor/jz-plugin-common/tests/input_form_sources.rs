use jz_plugin_common::input_form::sources::{self, Options, SourceError};
use jz_plugin_common::input_form::Prepared;
use serde_json::{json, Value};

fn fixture(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

fn count_kind(fields: &[Value], kind: &str) -> usize {
    fields
        .iter()
        .filter(|f| f["control"]["kind"] == kind)
        .count()
}

#[test]
fn anyweb_real_requirements_keep_controls_sections_rows_and_requiredness() {
    let doc = fixture(include_str!(
        "fixtures/input_form/anyweb-ee-requirements.json"
    ));
    assert_eq!(sources::detect(&doc), Some("anyweb"));
    let raw = sources::read(&doc, &Options::default()).unwrap();
    assert_eq!(raw["groups"][0]["name"], "Work history");

    let prepared = Prepared::new(raw).unwrap();
    let model = prepared.as_value();
    let fields = model["fields"].as_array().unwrap();
    assert_eq!(fields.len(), 272);
    for (kind, count) in [
        ("text", 232),
        ("select", 33),
        ("checkbox", 4),
        ("yes_no", 1),
        ("rows", 2),
    ] {
        assert_eq!(count_kind(fields, kind), count, "{kind}");
    }
    assert_eq!(fields.iter().filter(|f| f["required"] == true).count(), 114);
    assert_eq!(model["groups"].as_array().unwrap().len(), 18);
    let mut columns: Vec<usize> = fields
        .iter()
        .filter(|f| f["control"]["kind"] == "rows")
        .map(|f| f["control"]["columns"].as_array().unwrap().len())
        .collect();
    columns.sort_unstable();
    assert_eq!(columns, [19, 27]);
    assert_eq!(model["local_only"], true);
    assert!(!model["steps"].as_array().unwrap().is_empty());
    assert!(prepared.inline_fragment().is_err());
    assert!(prepared.link_page("/s/example").is_ok());
}

#[test]
fn anyweb_row_collection_members_become_typed_columns() {
    let doc = fixture(include_str!("fixtures/input_form/anyweb-rows-members.json"));
    assert_eq!(sources::detect(&doc), Some("anyweb"));
    let prepared = Prepared::new(sources::read(&doc, &Options::default()).unwrap()).unwrap();
    let fields = prepared.as_value()["fields"].as_array().unwrap();
    assert_eq!(fields.len(), 2);
    let rows: Vec<&Value> = fields
        .iter()
        .filter(|f| f["control"]["kind"] == "rows")
        .collect();
    assert_eq!(rows.len(), 1);
    let control = &rows[0]["control"];
    assert_eq!(rows[0]["path"], "input:employment-records");
    assert_eq!(rows[0]["required"], true);
    assert_eq!(control["max_rows"], 3);
    let columns = control["columns"].as_array().unwrap();
    let keys: Vec<&Value> = columns.iter().map(|c| &c["key"]).collect();
    assert_eq!(
        keys,
        [
            "input:employment-employer",
            "input:employment-kind",
            "input:employment-current",
            "input:employment-contract-end"
        ]
    );
    let kinds: Vec<&Value> = columns.iter().map(|c| &c["control"]["kind"]).collect();
    assert_eq!(kinds, ["text", "select", "checkbox", "text"]);
    assert_eq!(columns[0]["required"], true);
    assert_eq!(columns[1]["control"]["values"].as_array().unwrap().len(), 3);
    assert_eq!(columns[2]["control"]["values"], json!(["on"]));
    assert_eq!(columns[2]["required"], false);
}

#[test]
fn bridge_real_requirements_put_alias_after_its_trigger() {
    let doc = fixture(include_str!(
        "fixtures/input_form/bridge-application-requirements.json"
    ));
    assert_eq!(sources::detect(&doc), Some("bridge"));
    let prepared = Prepared::new(sources::read(&doc, &Options::default()).unwrap()).unwrap();
    let model = prepared.as_value();
    let fields = model["fields"].as_array().unwrap();
    assert_eq!(fields.len(), 180);
    assert_eq!(
        model["rules"].as_array().unwrap().iter()
            .filter(|rule| rule["basis"] == "").count(),
        73
    );
    let alias = fields
        .iter()
        .position(|f| f["path"] == "task.alias_family_name")
        .unwrap();
    assert_eq!(fields[alias]["parent"], "task.has_alias");
    assert_eq!(fields[alias - 1]["path"], "task.has_alias");
    assert!(prepared.inline_fragment().unwrap().contains("jzf-send"));
    assert!(prepared
        .link_page("/s/example")
        .unwrap()
        .contains("jzf-page"));
}

fn schema() -> Value {
    let countries: Vec<String> = (0..45).map(|n| format!("Country {n}")).collect();
    json!({
        "title": "Visitor form",
        "type": "object",
        "required": ["contact_email"],
        "properties": {
            "contact_email": {"type": "string", "title": "Contact email"},
            "contact_phone": {"type": "string", "title": "Contact phone"},
            "contact_city": {"type": "string", "title": "Contact city"},
            "has_alias": {"type": "boolean", "title": "Have you used another name?"},
            "alias_family_name": {"type": "string", "title": "Alias family name"},
            "country": {"title": "Country", "enum": countries},
            "history": {
                "type": "array",
                "title": "History",
                "maxItems": 5,
                "items": {
                    "type": "object",
                    "required": ["city"],
                    "properties": {
                        "city": {"type": "string", "title": "City"},
                        "from": {"type": "string", "title": "From (YYYY-MM-DD)"}
                    }
                }
            }
        },
        "x-anypdf-guidance": {
            "conditional_rules": [{
                "id": "alias",
                "effect": "required",
                "field": "alias_family_name",
                "when": {"field": "has_alias", "equals": true},
                "explain": "Give the alias family name."
            }]
        }
    })
}

fn field<'a>(model: &'a Value, path: &str) -> &'a Value {
    model["fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["path"] == path)
        .unwrap_or_else(|| panic!("field {path}"))
}

#[test]
fn json_schema_groups_by_prefix_and_maps_rules_rows_and_enums() {
    let doc = schema();
    assert_eq!(sources::detect(&doc), Some("json_schema"));
    let raw = sources::read(&doc, &Options::default()).unwrap();
    assert!(raw["session_id"].as_str().unwrap().starts_with("schema-"));
    assert_eq!(raw["form_name"], "Visitor form");
    let keys: Vec<&str> = raw["groups"]
        .as_array()
        .unwrap()
        .iter()
        .map(|g| g["key"].as_str().unwrap())
        .collect();
    assert_eq!(keys, ["contact"]);

    let prepared = Prepared::new(raw).unwrap();
    let model = prepared.as_value();
    assert_eq!(field(model, "contact_city")["group"], "contact");
    assert_eq!(field(model, "has_alias")["group"], "");
    assert_eq!(field(model, "has_alias")["control"]["kind"], "yes_no");
    assert_eq!(field(model, "contact_email")["required"], true);
    let country = &field(model, "country")["control"];
    assert_eq!(country["kind"], "select");
    assert_eq!(country["values"].as_array().unwrap().len(), 45);
    assert_eq!(
        model["rules"].as_array().unwrap().iter()
            .filter(|rule| rule["basis"] == "").count(),
        1
    );
    assert_eq!(model["rules"][0]["equals"], "true");
    let history = &field(model, "history")["control"];
    assert_eq!(history["kind"], "rows");
    assert_eq!(history["max_rows"], 5);
    let columns = history["columns"].as_array().unwrap();
    assert_eq!(columns.len(), 2);
    let city = columns.iter().find(|c| c["key"] == "city").unwrap();
    assert_eq!(city["required"], true);
    let from = columns.iter().find(|c| c["key"] == "from").unwrap();
    assert_eq!(from["control"]["kind"], "date");
}

#[test]
fn json_schema_data_fills_current_and_rejects_non_scalars() {
    let doc = schema();
    let data = json!({"schema_version": 1, "data": {
        "contact_city": "Oslo",
        "history": [{"city": "Rome"}]
    }});
    let raw = sources::read(
        &doc,
        &Options {
            data: Some(&data),
            ..Options::default()
        },
    )
    .unwrap();
    let model = Prepared::new(raw).unwrap().into_value();
    assert_eq!(field(&model, "contact_city")["current"], "Oslo");
    assert_eq!(
        field(&model, "history")["current"],
        json!([{"city": "Rome"}])
    );

    let bad = json!({"contact_city": {"nested": true}});
    let err = sources::read(
        &doc,
        &Options {
            data: Some(&bad),
            ..Options::default()
        },
    )
    .unwrap_err();
    assert!(matches!(err, SourceError::Invalid(m) if m == "data.contact_city must be a scalar"));
}

#[test]
fn hints_rename_display_set_verbatim_and_reject_unknown_paths() {
    let doc = schema();
    let hints = json!({
        "fields": {"contact_city": {"display": "Town"}},
        "groups": {"contact": {"name": "How to reach you"}},
        "single_page": true
    });
    let raw = sources::read(
        &doc,
        &Options {
            hints: Some(&hints),
            mode: Some("fill_missing"),
            ..Options::default()
        },
    )
    .unwrap();
    let city = field(&raw, "contact_city");
    assert_eq!(city["display"], "Town");
    assert_eq!(city["verbatim"], true);
    assert_eq!(raw["groups"][0]["name"], "How to reach you");
    assert_eq!(raw["single_page"], true);
    assert_eq!(raw["mode"], "fill_missing");
    Prepared::new(raw).unwrap();

    let unknown = json!({"fields": {"nope": {"display": "X"}}});
    let err = sources::read(
        &doc,
        &Options {
            hints: Some(&unknown),
            ..Options::default()
        },
    )
    .unwrap_err();
    assert!(matches!(err, SourceError::Invalid(m) if m == "hints.fields.nope is not a field"));
}

#[test]
fn model_source_is_the_document_with_data_applied() {
    let doc = json!({
        "schema": "jz.input_form.v1", "session_id": "s", "expires_at": null,
        "skip_target": null, "groups": [], "rules": [], "known": {},
        "manual": [], "skipped": [],
        "fields": [{"path": "a", "label": "A", "control": {"kind": "text"}}]
    });
    assert_eq!(sources::detect(&doc), Some("model"));
    let data = json!({"a": "x"});
    let raw = sources::read(
        &doc,
        &Options {
            data: Some(&data),
            mode: Some("review"),
            ..Options::default()
        },
    )
    .unwrap();
    assert_eq!(raw["fields"][0]["current"], "x");
    assert_eq!(raw["mode"], "review");
}

#[test]
fn unrecognised_document_is_unknown_format() {
    let doc = json!({"hello": "world"});
    assert_eq!(sources::detect(&doc), None);
    assert!(matches!(
        sources::read(&doc, &Options::default()),
        Err(SourceError::UnknownFormat)
    ));
}

fn text_property(title: &str) -> Value {
    json!({"type": "string", "title": title})
}

/// `(key, name)` of every group the JSON Schema reader emits.
fn schema_groups(properties: Value) -> Vec<(String, String)> {
    let doc = json!({"type": "object", "properties": properties});
    let raw = sources::read(&doc, &Options::default()).unwrap();
    raw["groups"]
        .as_array()
        .unwrap()
        .iter()
        .map(|g| {
            (
                g["key"].as_str().unwrap().to_owned(),
                g["name"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

fn group_name(groups: &[(String, String)], key: &str) -> String {
    groups
        .iter()
        .find(|(k, _)| k == key)
        .unwrap_or_else(|| panic!("group {key}"))
        .1
        .clone()
}

#[test]
fn flat_grouping_ignores_one_letter_marker_prefixes() {
    let groups = schema_groups(json!({
        "bg_prev_applied_q_one": text_property("One"),
        "bg_prev_applied_q_two": text_property("Two"),
        "bg_prev_applied_q_three": text_property("Three"),
        "bg_prev_applied_details": text_property("Details")
    }));
    let keys: Vec<&str> = groups.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(keys, ["bg_prev_applied"]);
}

#[test]
fn group_name_uses_leading_words_shared_by_half_the_members() {
    let groups = schema_groups(json!({
        "emp_rec1_city": text_property("Employment Record 1 City/Town"),
        "emp_rec1_country": text_property("Employment Record 1 Country"),
        "emp_rec1_from": text_property("Employment Record 1 From"),
        "emp_rec1_odd": text_property("Employment Section. Something else")
    }));
    assert_eq!(group_name(&groups, "emp_rec1"), "Employment Record 1");
}

#[test]
fn group_name_rejects_question_openers_and_humanises_the_key_prefix() {
    let groups = schema_groups(json!({
        "prev_applied_one": text_property("a) Have you been refused entry?"),
        "prev_applied_two": text_property("b) Have you been denied a visa?"),
        "prev_applied_three": text_property("c) Have you ever overstayed?"),
        "details_of_visit_visit_list_rec1_a": text_property("Alpha"),
        "details_of_visit_visit_list_rec1_b": text_property("Beta"),
        "details_of_visit_visit_list_rec1_c": text_property("Gamma"),
        "cor1_alpha": text_property("Delta"),
        "cor1_beta": text_property("Epsilon"),
        "cor1_gamma": text_property("Zeta")
    }));
    assert_eq!(group_name(&groups, "prev_applied"), "Prev applied");
    assert_eq!(
        group_name(&groups, "details_of_visit_visit_list_rec1"),
        "Details of visit list record 1"
    );
    assert_eq!(group_name(&groups, "cor1"), "Cor 1");
}

#[test]
fn anyweb_member_labels_drop_trailing_hash_tokens() {
    let doc = json!({"site": "s", "task": "t", "fields": [
        {"fact_ref": "input:rows", "label": "Study history repeated business records",
         "value_type": "text", "value_shape": "row_collection"},
        {"fact_ref": "input:m1", "label": "Study history row value Eight months full ti a3a2a402d3",
         "value_type": "text", "value_shape": "scalar"},
        {"fact_ref": "input:m2", "label": "Study history row value school_name_a3a2a402d3",
         "value_type": "text", "value_shape": "scalar"}
    ]});
    let raw = sources::read(&doc, &Options::default()).unwrap();
    let labels: Vec<&str> = raw["fields"][0]["control"]["columns"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["label"].as_str().unwrap())
        .collect();
    assert_eq!(labels, ["Eight months full ti", "School name"]);
}

fn raw_of(doc: &Value) -> Value {
    sources::read(doc, &Options::default()).unwrap()
}

fn rule_with(raw: &Value, effect: &str, field: &str, when_field: &str, member: &str, value: Value) -> bool {
    raw["rules"].as_array().unwrap().iter().any(|rule| {
        rule["effect"] == effect
            && rule["field"] == field
            && rule["when_field"] == when_field
            && rule[member] == value
    })
}

fn boolean_property(title: &str) -> Value {
    json!({"type": "boolean", "title": title})
}

#[test]
fn json_schema_if_then_else_and_presence_become_rules() {
    let doc = json!({
        "type": "object",
        "properties": {
            "has_visa": boolean_property("Do you hold a visa?"),
            "visa_no": text_property("Visa number"),
            "note": text_property("Note"),
            "passport": text_property("Passport number"),
            "id_card": text_property("Identity card number"),
            "extra": text_property("Extra document"),
            "mode": text_property("Mode"),
            "docs": {"type": "array", "title": "Documents", "items": {"type": "string"}}
        },
        "allOf": [
            {
                "if": {"properties": {"has_visa": {"const": true}}, "required": ["has_visa"]},
                "then": {"required": ["visa_no"], "not": {"required": ["note"]}},
                "else": {"not": {"anyOf": [{"required": ["visa_no"]}]}}
            },
            {
                "if": {"properties": {"has_visa": {"const": true}}},
                "then": {"properties": {"docs": {"minItems": 1}}}
            },
            {
                "if": {"properties": {"has_visa": {"const": false}}},
                "then": {"properties": {"visa_no": {"type": "null"}}}
            },
            {
                "if": {"required": ["passport"]},
                "then": {"not": {"anyOf": [{"required": ["id_card"]}, {"required": ["extra"]}]}}
            },
            {
                "if": {"anyOf": [{"required": ["id_card"]}, {"required": ["extra"]}]},
                "then": {"properties": {"mode": {"const": "manual"}}, "required": ["mode"]}
            },
            {
                "if": {"properties": {"has_visa": {"const": true}}},
                "then": {"required": ["ghost"]}
            },
            {
                "if": {"properties": {"has_visa": {"const": true}}},
                "then": {"pattern": "x"}
            }
        ]
    });
    let raw = raw_of(&doc);
    let t = || json!("true");
    assert!(rule_with(&raw, "required", "visa_no", "has_visa", "equals", t()));
    assert!(rule_with(&raw, "forbidden", "note", "has_visa", "equals", t()));
    assert!(rule_with(&raw, "forbidden", "visa_no", "has_visa", "not_in", json!(["true"])));
    assert!(rule_with(&raw, "required", "docs", "has_visa", "equals", t()));
    assert!(rule_with(&raw, "forbidden", "visa_no", "has_visa", "equals", json!("false")));
    for field in ["id_card", "extra"] {
        assert!(rule_with(&raw, "forbidden", field, "passport", "is", json!("present")));
        assert!(rule_with(&raw, "forbidden", field, "mode", "not_in", json!(["manual"])));
    }
    assert_eq!(raw["rules"].as_array().unwrap().len(), 9);
    assert!(raw["rules"]
        .as_array()
        .unwrap()
        .iter()
        .all(|rule| rule["explain"] == ""));
    assert_eq!(raw["choices"], json!([]));
    Prepared::new(raw).unwrap();
}

#[test]
fn json_schema_all_false_condition_becomes_shown_rules() {
    let doc = json!({
        "type": "object",
        "properties": {
            "is_a": boolean_property("Option A"),
            "is_b": boolean_property("Option B"),
            "details": text_property("Details")
        },
        "allOf": [{
            "if": {"properties": {"is_a": {"const": false}, "is_b": {"const": false}}},
            "then": {"not": {"required": ["details"]}}
        }]
    });
    let raw = raw_of(&doc);
    assert_eq!(raw["rules"].as_array().unwrap().len(), 2);
    for trigger in ["is_a", "is_b"] {
        assert!(rule_with(&raw, "shown", "details", trigger, "equals", json!("true")));
    }
    assert_eq!(field(&raw, "details")["path"], "details");
}

#[test]
fn json_schema_one_of_becomes_exclusive_required_choice() {
    let doc = json!({
        "type": "object",
        "required": ["req_a"],
        "properties": {
            "app_a": boolean_property("Application type: Work permit"),
            "app_b": boolean_property("Application type: Study permit"),
            "app_c": boolean_property("Application type: Visitor visa"),
            "notify_email": boolean_property("Email me"),
            "notify_sms": boolean_property("Text me"),
            "req_a": boolean_property("Required A"),
            "req_b": boolean_property("Required B")
        },
        "oneOf": [
            {"required": ["app_a"], "not": {"anyOf": [{"required": ["app_b"]}, {"required": ["app_c"]}]}},
            {"required": ["app_b"], "not": {"anyOf": [{"required": ["app_a"]}, {"required": ["app_c"]}]}},
            {"required": ["app_c"], "not": {"anyOf": [{"required": ["app_a"]}, {"required": ["app_b"]}]}}
        ],
        "allOf": [
            {"anyOf": [{"required": ["notify_email"]}, {"required": ["notify_sms"]}]},
            {"anyOf": [{"required": ["app_a"]}, {"required": ["app_b"]}, {"required": ["app_c"]}]},
            {"anyOf": [{"required": ["req_a"]}, {"required": ["req_b"]}]}
        ]
    });
    let raw = raw_of(&doc);
    assert_eq!(
        raw["choices"],
        json!([
            {
                "legend": "Application type",
                "paths": ["app_a", "app_b", "app_c"],
                "exclusive": true,
                "required": true
            },
            {
                "legend": "Notify",
                "paths": ["notify_email", "notify_sms"],
                "exclusive": false,
                "required": true
            }
        ])
    );
    assert_eq!(raw["rules"], json!([]));
    Prepared::new(raw).unwrap();
}

#[test]
fn json_schema_items_condition_becomes_column_when() {
    let doc = json!({
        "type": "object",
        "properties": {
            "absences": {
                "type": "array",
                "title": "Absences",
                "items": {
                    "type": "object",
                    "properties": {
                        "reason": {"title": "Reason", "enum": ["Work", "Other", "Study"]},
                        "other_reason": {"type": "string", "title": "Other reason"},
                        "place": {"type": "string", "title": "Place"}
                    },
                    "allOf": [
                        {"if": {"properties": {"reason": {"const": "Other"}}}, "then": {"required": ["other_reason"]}},
                        {"if": {"properties": {"reason": {"const": "Study"}}}, "then": {"required": ["other_reason"]}},
                        {"if": {"properties": {"place": {"const": "x"}}}, "then": {"required": ["reason"]}}
                    ]
                }
            }
        }
    });
    let raw = raw_of(&doc);
    let columns = field(&raw, "absences")["control"]["columns"]
        .as_array()
        .unwrap()
        .clone();
    let column = |key: &str| columns.iter().find(|c| c["key"] == key).unwrap();
    assert_eq!(
        column("other_reason")["when"],
        json!({"column": "reason", "in": ["Other", "Study"], "required": true})
    );
    assert!(column("reason").get("when").is_none());
    assert!(column("place").get("when").is_none());
}

#[test]
fn json_schema_prohibited_property_is_not_asked() {
    let doc = json!({
        "type": "object",
        "properties": {
            "name": text_property("Name"),
            "hidden_a": text_property("Hidden A"),
            "hidden_b": text_property("Hidden B"),
            "hidden_c": text_property("Hidden C")
        },
        "allOf": [
            {"not": {"anyOf": [{"required": ["hidden_a"]}, {"required": ["hidden_b"]}]}},
            {"not": {"required": ["hidden_c"]}}
        ]
    });
    let raw = raw_of(&doc);
    let paths: Vec<&str> = raw["fields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, ["name"]);
}

fn guard(expression: Value) -> Value {
    json!([{
        "kind": "conditional_visibility",
        "guard": {"guard_language_version": "1", "expression": expression}
    }])
}

fn equals(field: &str, value: Value) -> Value {
    json!({
        "node": "comparison", "op": "eq",
        "left": {"node": "field_ref", "field": field},
        "right": {"node": "literal", "value": value}
    })
}

fn member(fact_ref: &str, value_type: &str, accepted: Option<Value>, rules: Option<Value>) -> Value {
    let mut member = json!({
        "fact_ref": fact_ref,
        "label": format!("Things row value {}", fact_ref.trim_start_matches("k:")),
        "value_type": value_type,
        "required": false,
        "scope": "all",
        "conditional": rules.is_some()
    });
    if let Some(accepted) = accepted {
        member["accepted_values"] = accepted;
    }
    if let Some(rules) = rules {
        member["conditional_rules"] = rules;
    }
    member
}

#[test]
fn anyweb_member_guard_becomes_column_when() {
    let doc = fixture(include_str!("fixtures/input_form/anyweb-rows-members.json"));
    let raw = raw_of(&doc);
    let columns = raw["fields"][1]["control"]["columns"].as_array().unwrap();
    let guarded = columns
        .iter()
        .find(|c| c["key"] == "input:employment-contract-end")
        .unwrap();
    assert_eq!(
        guarded["when"],
        json!({"column": "input:employment-kind", "in": ["Contract"], "required": true})
    );
    assert_eq!(guarded["required"], false);
    assert!(columns
        .iter()
        .filter(|c| c["key"] != "input:employment-contract-end")
        .all(|c| c.get("when").is_none()));
    let model = Prepared::new(raw).unwrap().into_value();
    let model_columns = field(&model, "input:employment-records")["control"]["columns"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(model_columns[3]["when"]["column"], "input:employment-kind");

    let or_guard = json!({"node": "or", "operands": [equals("k:kind", json!("A")), equals("k:kind", json!("B"))]});
    let mixed = json!({"node": "or", "operands": [equals("k:kind", json!("A")), equals("k:flag", json!(true))]});
    let doc = json!({
        "site": "s", "task": "t", "input_key": "local_inputs",
        "fields": [{
            "fact_ref": "input:rec",
            "label": "Things repeated business records",
            "value_type": "text",
            "value_shape": "row_collection",
            "row_collection": {"required": false, "max_items": 5, "members": [
                member("k:kind", "single_select", Some(json!(["A", "B", "C"])), None),
                member("k:flag", "boolean", None, None),
                member("k:note", "text", None, None),
                member("k:or", "text", None, Some(guard(or_guard.clone()))),
                member("k:bool", "text", None, Some(guard(equals("k:flag", json!(true))))),
                member("k:text_ref", "text", None, Some(guard(equals("k:note", json!("x"))))),
                member("k:mixed", "text", None, Some(guard(mixed))),
                member("k:unknown", "text", None, Some(guard(equals("other:field", json!("x"))))),
                member("k:both", "text", None, Some(json!([
                    guard(or_guard)[0].clone(),
                    guard(equals("k:kind", json!("B")))[0].clone()
                ])))
            ]}
        }]
    });
    let raw = raw_of(&doc);
    let columns = raw["fields"][0]["control"]["columns"].as_array().unwrap();
    let when = |key: &str| {
        columns
            .iter()
            .find(|c| c["key"] == key)
            .unwrap()
            .get("when")
            .cloned()
    };
    assert_eq!(
        when("k:or"),
        Some(json!({"column": "k:kind", "in": ["A", "B"], "required": false}))
    );
    assert_eq!(
        when("k:bool"),
        Some(json!({"column": "k:flag", "in": ["true"], "required": false}))
    );
    assert_eq!(
        when("k:both"),
        Some(json!({"column": "k:kind", "in": ["B"], "required": false}))
    );
    for key in ["k:kind", "k:flag", "k:note", "k:text_ref", "k:mixed", "k:unknown"] {
        assert_eq!(when(key), None, "{key}");
    }
}

#[test]
fn hints_set_follows_presentation_and_choices() {
    let doc = schema();
    let hints = json!({
        "fields": {
            "contact_city": {"follows": "contact_email"},
            "has_alias": {"follows": ""},
            "country": {"presentation": "search"}
        },
        "choices": [{"legend": "Contact by", "paths": ["has_alias", "contact_city"], "exclusive": true}]
    });
    let raw = sources::read(
        &doc,
        &Options {
            hints: Some(&hints),
            ..Options::default()
        },
    )
    .unwrap();
    assert_eq!(field(&raw, "contact_city")["follows"], "contact_email");
    assert_eq!(field(&raw, "has_alias")["follows"], "");
    assert_eq!(field(&raw, "country")["presentation"], "search");
    assert_eq!(raw["choices"], hints["choices"]);

    let invalid = |hints: Value| {
        match sources::read(
            &doc,
            &Options {
                hints: Some(&hints),
                ..Options::default()
            },
        ) {
            Err(SourceError::Invalid(message)) => message,
            other => panic!("expected Invalid, got {other:?}"),
        }
    };
    assert_eq!(
        invalid(json!({"fields": {"contact_city": {"presentation": "list"}}})),
        "hints.fields.contact_city.presentation needs a select field"
    );
    assert_eq!(
        invalid(json!({"fields": {"country": {"presentation": "grid"}}})),
        "hints.fields.country.presentation must be auto, radio, list or search"
    );
    assert_eq!(
        invalid(json!({"fields": {"country": {"nope": "x"}}})),
        "hints.fields.country.nope is not a hint member"
    );
    assert_eq!(
        invalid(json!({"choices": {}})),
        "hints.choices must be an array"
    );
}
