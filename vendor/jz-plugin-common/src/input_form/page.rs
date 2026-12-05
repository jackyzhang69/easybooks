use serde_json::Value;
use std::collections::HashSet;
use std::fmt::Write as _;

use super::{review, ModelError};

const PAGE_CSS: &str = include_str!("page.css");
const COMMON_JS: &str = include_str!("common.js");
const ROWS_JS: &str = include_str!("rows.js");
const STEPS_JS: &str = include_str!("steps.js");
const INLINE_JS: &str = include_str!("inline.js");
const LINK_JS: &str = include_str!("link.js");

/// Largest option count (and option text length) rendered as visible radios.
const RADIO_OPTIONS_MAX: usize = 5;
const RADIO_TEXT_MAX: usize = 40;

pub(super) static NULL: Value = Value::Null;

pub(super) fn escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

pub(super) fn value_text(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(value) => value.clone(),
        other => other.to_string(),
    }
}

pub(super) fn string_at<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

pub(super) fn bool_at(value: &Value, key: &str) -> bool {
    value.get(key).and_then(Value::as_bool).unwrap_or(false)
}

pub(super) fn field_path(field: &Value) -> &str {
    string_at(field, "path")
}

pub(super) fn group_key(field: &Value) -> &str {
    string_at(field, "group")
}

pub(super) fn candidate(field: &Value) -> bool {
    bool_at(field, "candidate")
}

/// `compound.key` of a field or column, when it belongs to a compound.
pub(super) fn compound_key_of(item: &Value) -> Option<&str> {
    item.get("compound")
        .and_then(|compound| compound.get("key"))
        .and_then(Value::as_str)
        .filter(|key| !key.is_empty())
}

/// True for a field that is one option of an option group (`compound.kind == "choice"`).
pub(super) fn is_choice(item: &Value) -> bool {
    compound_key_of(item).is_some()
        && item
            .get("compound")
            .is_some_and(|compound| string_at(compound, "kind") == "choice")
}

/// Option text of a group member: `compound.part`, else its display text.
pub(super) fn choice_part(member: &Value) -> &str {
    member
        .get("compound")
        .map(|compound| string_at(compound, "part"))
        .filter(|part| !part.is_empty())
        .unwrap_or_else(|| item_display(member, field_path(member)))
}

pub(super) fn group_for_key<'a>(groups: &'a [&Value], key: &str) -> Option<&'a Value> {
    groups
        .iter()
        .copied()
        .find(|group| string_at(group, "key") == key)
}

pub(super) fn group_title(group: Option<&Value>, key: &str) -> String {
    let Some(group) = group else {
        return if key.is_empty() {
            "Other answers".into()
        } else {
            key.into()
        };
    };
    let name = string_at(group, "name");
    if key.is_empty() || name.is_empty() {
        return "Other answers".into();
    }
    match group.get("row").and_then(Value::as_u64) {
        Some(row) => format!("{name} · row {row}"),
        None => name.to_owned(),
    }
}

/// Visible label text of a field or column: `display`, else `label`, else `fallback`.
pub(super) fn item_display<'a>(item: &'a Value, fallback: &'a str) -> &'a str {
    ["display", "label"]
        .iter()
        .filter_map(|key| item.get(*key).and_then(Value::as_str))
        .find(|text| !text.is_empty())
        .unwrap_or(fallback)
}

/// `<span class="jzf-ref">` chip, empty when the item has no reference.
pub(super) fn ref_markup(item: &Value) -> String {
    let reference = string_at(item, "ref");
    if reference.is_empty() {
        String::new()
    } else {
        format!("<span class=\"jzf-ref\">{}</span>", escape(reference))
    }
}

pub(super) fn yes_no_value(current: &Value) -> Option<bool> {
    current.as_bool().or_else(|| match current.as_str()? {
        "true" | "yes" | "on" => Some(true),
        "false" | "no" => Some(false),
        _ => None,
    })
}

fn is_review(model: &Value) -> bool {
    string_at(model, "mode") == "review"
}

fn tag_markup(required: bool) -> String {
    format!(
        "<span class=\"jzf-tag {}\">{}</span>",
        if required {
            "jzf-tag-required"
        } else {
            "jzf-tag-optional"
        },
        if required { "Required" } else { "Optional" }
    )
}

/// Label content: reference chip, display text, required/optional tag.
fn label_html(item: &Value, display: &str, required: bool) -> String {
    format!(
        "{}<span>{}</span>{}",
        ref_markup(item),
        escape(display),
        tag_markup(required)
    )
}

fn context_markup(
    group: Option<&Value>,
    key: &str,
    rendered_contexts: &mut HashSet<String>,
) -> String {
    if !rendered_contexts.insert(key.to_owned()) {
        return String::new();
    }
    let Some(context) = group
        .and_then(|group| group.get("context"))
        .and_then(Value::as_array)
    else {
        return String::new();
    };
    if context.is_empty() {
        return String::new();
    }

    let mut html = String::from(
        "<div class=\"jzf-context\"><div class=\"jzf-context-title\">Already provided</div><dl class=\"jzf-context-list\">",
    );
    for item in context {
        let label = string_at(item, "label");
        let row = item.get("row").and_then(Value::as_u64);
        let term = row.map_or_else(|| label.to_owned(), |row| format!("Row {row}"));
        let value = item.get("value").map(value_text).unwrap_or_default();
        let _ = write!(
            html,
            "<dt>{}</dt><dd>{}</dd>",
            escape(&term),
            escape(&value)
        );
    }
    html.push_str("</dl></div>");
    html
}

fn option_texts(control: &Value) -> Vec<String> {
    control
        .get("values")
        .and_then(Value::as_array)
        .map(|values| values.iter().map(value_text).collect())
        .unwrap_or_default()
}

fn radios_fit(options: &[String], standalone: bool) -> bool {
    standalone
        && !options.is_empty()
        && options.len() <= RADIO_OPTIONS_MAX
        && options
            .iter()
            .all(|option| option.chars().count() <= RADIO_TEXT_MAX)
}

#[derive(PartialEq)]
enum ListShape {
    Search,
    Radios,
    Select,
}

/// `presentation` of a select field or column: a member of the item, else of its control.
fn presentation_of(item: &Value) -> &str {
    match string_at(item, "presentation") {
        "" => item
            .get("control")
            .map_or("", |control| string_at(control, "presentation")),
        own => own,
    }
}

/// The stated presentation wins; `auto` follows the option count. Radios only when standalone.
fn list_shape(item: &Value, options: &[String], standalone: bool) -> ListShape {
    match presentation_of(item) {
        "search" => ListShape::Search,
        "list" => ListShape::Select,
        "radio" if standalone && !options.is_empty() => ListShape::Radios,
        "radio" => ListShape::Select,
        _ if radios_fit(options, standalone) => ListShape::Radios,
        _ => ListShape::Select,
    }
}

/// ` data-when-column="…"` for a row cell whose column carries a condition.
fn when_attr(item: &Value) -> String {
    item.get("when")
        .and_then(|when| when.get("column"))
        .and_then(Value::as_str)
        .filter(|column| !column.is_empty())
        .map_or_else(String::new, |column| {
            format!(" data-when-column=\"{}\"", escape(column))
        })
}

fn constraint_attrs(item: &Value) -> String {
    let mut attrs = String::new();
    if let Some(constraints) = item.get("constraints").and_then(Value::as_object) {
        for (key, attr) in [
            ("pattern", "pattern"),
            ("minLength", "minlength"),
            ("maxLength", "maxlength"),
        ] {
            if let Some(bound) = constraints.get(key).filter(|bound| !bound.is_null()) {
                let _ = write!(attrs, " {attr}=\"{}\"", escape(&value_text(bound)));
            }
        }
    }
    attrs
}

fn autocomplete_token(item: &Value) -> &str {
    string_at(item, "autocomplete")
}

fn autocomplete_attr(item: &Value) -> String {
    let token = autocomplete_token(item);
    if token.is_empty() {
        String::new()
    } else {
        format!(" autocomplete=\"{}\"", escape(token))
    }
}

/// `type`/`inputmode` for a plain text input, driven by the autocomplete token.
fn text_type_attrs(item: &Value) -> &'static str {
    let token = autocomplete_token(item);
    if token == "email" {
        "type=\"email\" inputmode=\"email\""
    } else if token.starts_with("tel") {
        "type=\"tel\" inputmode=\"tel\""
    } else {
        "type=\"text\""
    }
}

#[allow(clippy::too_many_arguments)]
fn radio_group(
    class: &str,
    safe_id: &str,
    name: &str,
    label: &str,
    help: &str,
    described: &str,
    required: bool,
    options: &[(String, String, String, bool)],
) -> String {
    let required = if required { " required" } else { "" };
    let mut html = format!(
        "<fieldset id=\"{safe_id}\" class=\"{class}\"{described}><legend>{label}</legend>{help}<div class=\"jzf-radios\">"
    );
    for (suffix, value, text, checked) in options {
        let option_id = format!("{safe_id}-{suffix}");
        let _ = write!(
            html,
            "<label class=\"jzf-radio-label\" for=\"{option_id}\"><input type=\"radio\" id=\"{option_id}\" name=\"{name}\"{required} value=\"{}\"{}> {}</label>",
            escape(value),
            if *checked { " checked" } else { "" },
            escape(text)
        );
    }
    html.push_str("</div></fieldset>");
    html
}

/// Label, hint and control for one field, column, or compound part.
///
/// `label` is ready-made HTML. `standalone` is false for compound parts and row
/// cells, where a short select never becomes a radio group.
fn control_block(
    item: &Value,
    name: &str,
    id: &str,
    current: &Value,
    label: &str,
    standalone: bool,
) -> String {
    let control = item.get("control").unwrap_or(&NULL);
    let kind = string_at(control, "kind");
    let required = bool_at(item, "required");
    let help_text = string_at(item, "help");
    let safe_id = escape(id);
    let safe_name = escape(name);
    let (help, described) = if help_text.is_empty() {
        (String::new(), String::new())
    } else {
        (
            format!(
                "<small class=\"jzf-help\" id=\"{safe_id}-help\">{}</small>",
                escape(help_text)
            ),
            format!(" aria-describedby=\"{safe_id}-help\""),
        )
    };
    let label_element =
        format!("<label class=\"jzf-field-label\" for=\"{safe_id}\">{label}</label>");
    let required_attr = if required { " required" } else { "" };
    let current_text = value_text(current);
    let value = escape(&current_text);
    let text_attrs = || {
        format!(
            "id=\"{safe_id}\" name=\"{safe_name}\"{required_attr}{}{} aria-invalid=\"false\"{described}",
            constraint_attrs(item),
            autocomplete_attr(item)
        )
    };

    match kind {
        "yes_no" => {
            let current_bool = yes_no_value(current);
            let options = [
                ("yes", "true", "Yes", current_bool == Some(true)),
                ("no", "false", "No", current_bool == Some(false)),
            ]
            .map(|(suffix, value, text, checked)| {
                (
                    suffix.to_owned(),
                    value.to_owned(),
                    text.to_owned(),
                    checked,
                )
            });
            radio_group(
                "jzf-yesno",
                &safe_id,
                &safe_name,
                label,
                &help,
                &described,
                required,
                &options,
            )
        }
        "checkbox" => {
            let sent = control
                .get("values")
                .and_then(Value::as_array)
                .and_then(|values| values.first())
                .map(value_text)
                .unwrap_or_default();
            let checked = current.as_bool() == Some(true)
                || (!sent.is_empty() && current.as_str().is_some() && current_text == sent);
            format!(
                "<div class=\"jzf-check\"><input type=\"checkbox\" id=\"{safe_id}\" name=\"{safe_name}\" value=\"{}\"{} aria-invalid=\"false\"{described}>{label_element}</div>{help}",
                escape(&sent),
                if checked { " checked" } else { "" }
            )
        }
        "select" => {
            let options = option_texts(control);
            let shape = list_shape(item, &options, standalone);
            if shape == ListShape::Search {
                let mut html = format!(
                    "{label_element}{help}<input type=\"text\" list=\"{safe_id}-list\" {} value=\"{value}\"><datalist id=\"{safe_id}-list\">",
                    text_attrs()
                );
                for option in &options {
                    let _ = write!(html, "<option value=\"{}\"></option>", escape(option));
                }
                html.push_str("</datalist>");
                return html;
            }
            if shape == ListShape::Radios {
                let entries: Vec<(String, String, String, bool)> = options
                    .iter()
                    .enumerate()
                    .map(|(index, option)| {
                        (
                            (index + 1).to_string(),
                            option.clone(),
                            option.clone(),
                            !current.is_null() && *option == current_text,
                        )
                    })
                    .collect();
                return radio_group(
                    "jzf-choice",
                    &safe_id,
                    &safe_name,
                    label,
                    &help,
                    &described,
                    required,
                    &entries,
                );
            }
            let mut html = format!(
                "{label_element}{help}<select {}><option value=\"\">Choose an answer</option>",
                text_attrs()
            );
            for option in &options {
                let selected = if !current.is_null() && *option == current_text {
                    " selected"
                } else {
                    ""
                };
                let escaped = escape(option);
                let _ = write!(
                    html,
                    "<option value=\"{escaped}\"{selected}>{escaped}</option>"
                );
            }
            html.push_str("</select>");
            html
        }
        "text_area" => format!(
            "{label_element}{help}<textarea {}>{value}</textarea>",
            text_attrs()
        ),
        "date" => format!(
            "{label_element}{help}<input type=\"date\" {} value=\"{value}\">",
            text_attrs()
        ),
        "number" => {
            let inputmode = if bool_at(item, "integer") {
                "numeric"
            } else {
                "decimal"
            };
            format!(
                "{label_element}{help}<input type=\"text\" inputmode=\"{inputmode}\" {} value=\"{value}\">",
                text_attrs()
            )
        }
        _ => format!(
            "{label_element}{help}<input {} {} value=\"{value}\">",
            text_type_attrs(item),
            text_attrs()
        ),
    }
}

/// One answer slot: a field, a rows column, or a compound part.
struct Cell<'a> {
    item: &'a Value,
    name: String,
    current: &'a Value,
}

fn next_control_id(next_id: &mut usize) -> String {
    *next_id += 1;
    format!("jzf-static-{}", *next_id)
}

fn plain_field(cell: &Cell<'_>, standalone: bool, next_id: &mut usize) -> String {
    let id = next_control_id(next_id);
    let display = item_display(cell.item, &cell.name);
    let label = label_html(cell.item, display, bool_at(cell.item, "required"));
    format!(
        "<div class=\"jzf-field\"{}>{}<div class=\"jzf-note\" hidden></div><div class=\"jzf-message\" data-msg=\"{}\">{}</div></div>",
        when_attr(cell.item),
        control_block(cell.item, &cell.name, &id, cell.current, &label, standalone),
        escape(&cell.name),
        escape(string_at(cell.item, "message")),
    )
}

fn field_markup(field: &Value, next_id: &mut usize) -> String {
    let cell = Cell {
        item: field,
        name: field_path(field).to_owned(),
        current: field.get("current").unwrap_or(&NULL),
    };
    plain_field(&cell, true, next_id)
}

fn part_label<'a>(cell: &'a Cell<'_>) -> &'a str {
    cell.item
        .get("compound")
        .map(|compound| string_at(compound, "part"))
        .filter(|part| !part.is_empty())
        .unwrap_or_else(|| item_display(cell.item, &cell.name))
}

/// `fieldset.jzf-compound` with one `div.jzf-part` per cell and a shared message area.
fn compound_fieldset(cells: &[Cell<'_>], message_key: &str, next_id: &mut usize) -> String {
    let compound = cells[0].item.get("compound").unwrap_or(&NULL);
    let any_required = cells.iter().any(|cell| bool_at(cell.item, "required"));
    let mut html = format!(
        "<fieldset class=\"jzf-compound\"><legend><span>{}</span>{}</legend><div class=\"jzf-parts\">",
        escape(string_at(compound, "legend")),
        tag_markup(any_required)
    );
    let mut message = String::new();
    let mut notes = String::new();
    for cell in cells {
        let id = next_control_id(next_id);
        let part = part_label(cell);
        let width = if narrow_part(part) {
            " data-width=\"narrow\""
        } else {
            ""
        };
        let when = when_attr(cell.item);
        let _ = write!(
            html,
            "<div class=\"jzf-part\" data-path=\"{}\"{width}{when}>{}</div>",
            escape(&cell.name),
            control_block(
                cell.item,
                &cell.name,
                &id,
                cell.current,
                &escape(part),
                false
            )
        );
        notes.push_str("<span class=\"jzf-note-item\" hidden></span>");
        let cell_message = string_at(cell.item, "message");
        if message.is_empty() && !cell_message.is_empty() {
            message = format!("{part}: {cell_message}");
        }
    }
    let _ = write!(
        html,
        "</div><div class=\"jzf-note\" hidden>{notes}</div><div class=\"jzf-message\" data-msg=\"{}\">{}</div></fieldset>",
        escape(message_key),
        escape(&message)
    );
    html
}

/// Option group (`compound.kind == "choice"`): boolean fields asked as one question. Tick boxes,
/// or radios sharing the group key when the options exclude each other. Returns the fieldset
/// plus the shared note and message; the caller wraps it in the unit.
fn options_group(members: &[&Value], enclosing_title: &str, next_id: &mut usize) -> String {
    let first = members[0];
    let compound = first.get("compound").unwrap_or(&NULL);
    let key = string_at(compound, "key");
    let exclusive = bool_at(compound, "exclusive");
    let required = bool_at(compound, "required");
    let legend = match string_at(compound, "legend") {
        "" => item_display(first, field_path(first)),
        legend => legend,
    };
    let hint = if exclusive {
        "Choose one."
    } else {
        "Select all that apply."
    };
    let hint_id = next_control_id(next_id);
    let hint_is_legend = legend.trim().to_lowercase() == enclosing_title.trim().to_lowercase();
    let (title, described) = if hint_is_legend {
        (hint, String::new())
    } else {
        (legend, format!(" aria-describedby=\"{hint_id}\""))
    };
    let mut html = format!(
        "<fieldset class=\"jzf-compound jzf-options-group\" data-exclusive=\"{exclusive}\"{described}><legend><span>{}</span>{}</legend>",
        escape(title),
        tag_markup(required)
    );
    if !hint_is_legend {
        let _ = write!(
            html,
            "<small class=\"jzf-help jzf-options-hint\" id=\"{hint_id}\">{}</small>",
            escape(hint)
        );
    }
    html.push_str("<div class=\"jzf-options\">");
    let mut notes = String::new();
    let mut message = "";
    for member in members {
        let id = next_control_id(next_id);
        let path = field_path(member);
        let (kind, name, value) = if exclusive {
            ("radio", key, path)
        } else {
            ("checkbox", path, "true")
        };
        let checked = yes_no_value(member.get("current").unwrap_or(&NULL)) == Some(true);
        let help_text = string_at(member, "help");
        let (help, member_described) = if help_text.is_empty() {
            (String::new(), String::new())
        } else {
            (
                format!(
                    "<small class=\"jzf-help\" id=\"{id}-help\">{}</small>",
                    escape(help_text)
                ),
                format!(" aria-describedby=\"{id}-help\""),
            )
        };
        let _ = write!(
            html,
            "<div class=\"jzf-option jzf-check\" data-path=\"{}\"><input type=\"{kind}\" id=\"{id}\" name=\"{}\" value=\"{}\"{} aria-invalid=\"false\"{member_described}><label for=\"{id}\">{}</label>{help}</div>",
            escape(path),
            escape(name),
            escape(value),
            if checked { " checked" } else { "" },
            escape(choice_part(member))
        );
        notes.push_str("<span class=\"jzf-note-item\" hidden></span>");
        if message.is_empty() {
            message = string_at(member, "message");
        }
    }
    let _ = write!(
        html,
        "</div></fieldset><div class=\"jzf-note\" hidden>{notes}</div><div class=\"jzf-message\" data-msg=\"{}\">{}</div>",
        escape(field_path(first)),
        escape(message)
    );
    html
}

/// Date parts and phone parts other than the number stay narrow (same vocabulary as the script).
fn narrow_part(part: &str) -> bool {
    const NARROW: [&str; 10] = [
        "day",
        "month",
        "year",
        "phone type",
        "country code",
        "area code",
        "exchange",
        "last four",
        "extension",
        "ext",
    ];
    let lower = part.to_lowercase();
    NARROW.iter().any(|word| {
        lower.strip_prefix(word).is_some_and(|rest| {
            rest.chars()
                .next()
                .map_or(true, |ch| !(ch.is_alphanumeric() || ch == '_'))
        })
    })
}

fn row_cells(
    path: &str,
    index: usize,
    columns: &[Value],
    row: &Value,
    next_id: &mut usize,
) -> String {
    let mut html = String::new();
    let mut done: HashSet<&str> = HashSet::new();
    for column in columns {
        let key = string_at(column, "key");
        let current = row.get(key).unwrap_or(&NULL);
        if let Some(compound_key) = compound_key_of(column) {
            let members: Vec<Cell<'_>> = columns
                .iter()
                .filter(|other| compound_key_of(other) == Some(compound_key))
                .map(|other| Cell {
                    item: other,
                    name: format!("{path}[{index}].{}", string_at(other, "key")),
                    current: row.get(string_at(other, "key")).unwrap_or(&NULL),
                })
                .collect();
            if members.len() >= 2 {
                if done.insert(compound_key) {
                    let message_key = members[0].name.clone();
                    let _ = write!(
                        html,
                        "<div class=\"jzf-unit jzf-compound-unit\" data-compound=\"{}\">{}</div>",
                        escape(compound_key),
                        compound_fieldset(&members, &message_key, next_id)
                    );
                }
                continue;
            }
        }
        let cell = Cell {
            item: column,
            name: format!("{path}[{index}].{key}"),
            current,
        };
        html.push_str(&plain_field(&cell, false, next_id));
    }
    html
}

fn rows_markup(field: &Value, next_id: &mut usize) -> String {
    let path = field_path(field);
    let control = field.get("control").unwrap_or(&NULL);
    let columns = control
        .get("columns")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let display = item_display(field, path);
    let item = match string_at(control, "item") {
        "" => display,
        item => item,
    };
    let required = bool_at(field, "required");
    let current: &[Value] = field
        .get("current")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let max_rows = control
        .get("max_rows")
        .and_then(Value::as_u64)
        .map_or(usize::MAX, |max| max as usize);
    let count = current.len().max(usize::from(required)).min(max_rows);
    let help = string_at(field, "help");
    let help = if help.is_empty() {
        String::new()
    } else {
        format!("<small class=\"jzf-help\">{}</small>", escape(help))
    };

    let mut html = format!(
        "<fieldset class=\"jzf-rows\"><legend>{}</legend>{help}<div class=\"jzf-rows-list\">",
        label_html(field, display, required)
    );
    for index in 0..count {
        let row = current.get(index).unwrap_or(&NULL);
        let _ = write!(
            html,
            "<fieldset class=\"jzf-row\" data-row=\"{index}\"><legend>{} {}</legend>{}</fieldset>",
            escape(item),
            index + 1,
            row_cells(path, index, columns, row, next_id)
        );
    }
    let _ = write!(
        html,
        "</div><div class=\"jzf-note\" hidden></div><div class=\"jzf-message\" data-msg=\"{}\">{}</div></fieldset>",
        escape(path),
        escape(string_at(field, "message"))
    );
    html
}

fn render_unit(
    field: &Value,
    enclosing_group: &str,
    fields: &[&Value],
    groups: &[&Value],
    emitted: &mut HashSet<String>,
    rendered_contexts: &mut HashSet<String>,
    next_id: &mut usize,
) -> String {
    let path = field_path(field);
    if emitted.contains(path) {
        return String::new();
    }

    let is_rows = string_at(field.get("control").unwrap_or(&NULL), "kind") == "rows";
    let choice_unit = !is_rows && is_choice(field);
    let mut members: Vec<&Value> = vec![field];
    if !is_rows {
        if let Some(key) = compound_key_of(field) {
            // An option group is one question even when its options sit in different groups.
            let found: Vec<&Value> = fields
                .iter()
                .copied()
                .filter(|member| {
                    (choice_unit || group_key(member) == group_key(field))
                        && compound_key_of(member) == Some(key)
                        && !emitted.contains(field_path(member))
                })
                .collect();
            if found.len() >= 2 || (choice_unit && !found.is_empty()) {
                members = found;
            }
        }
    }
    for member in &members {
        emitted.insert(field_path(member).to_owned());
    }
    let member_paths: Vec<&str> = members.iter().map(|member| field_path(member)).collect();

    let mut html = if choice_unit {
        let group = group_key(field);
        let title = group_title(group_for_key(groups, group), group);
        format!(
            "<div class=\"jzf-unit jzf-compound-unit\" data-compound=\"{}\">{}",
            escape(compound_key_of(field).unwrap_or("")),
            options_group(&members, &title, next_id)
        )
    } else if members.len() >= 2 {
        let key = compound_key_of(field).unwrap_or("");
        let cells: Vec<Cell<'_>> = members
            .iter()
            .map(|member| Cell {
                item: member,
                name: field_path(member).to_owned(),
                current: member.get("current").unwrap_or(&NULL),
            })
            .collect();
        format!(
            "<div class=\"jzf-unit jzf-compound-unit\" data-compound=\"{}\">{}",
            escape(key),
            compound_fieldset(&cells, key, next_id)
        )
    } else if is_rows {
        format!(
            "<div class=\"jzf-unit\" data-path=\"{}\">{}",
            escape(path),
            rows_markup(field, next_id)
        )
    } else {
        format!(
            "<div class=\"jzf-unit\" data-path=\"{}\">{}",
            escape(path),
            field_markup(field, next_id)
        )
    };

    let children: Vec<&Value> = fields
        .iter()
        .copied()
        .filter(|child| {
            !candidate(child)
                && member_paths.contains(&string_at(child, "parent"))
                && !emitted.contains(field_path(child))
        })
        .collect();
    if children.is_empty() {
        html.push_str("</div>");
        return html;
    }

    html.push_str("<div class=\"jzf-followups\" data-followups>");
    let mut child_groups = Vec::<String>::new();
    for child in &children {
        let key = group_key(child).to_owned();
        if !child_groups.contains(&key) {
            child_groups.push(key);
        }
    }
    for key in child_groups {
        if key == enclosing_group {
            for child in children
                .iter()
                .copied()
                .filter(|child| group_key(child) == key)
            {
                html.push_str(&render_unit(
                    child,
                    &key,
                    fields,
                    groups,
                    emitted,
                    rendered_contexts,
                    next_id,
                ));
            }
        } else {
            let group = group_for_key(groups, &key);
            let _ = write!(
                html,
                "<fieldset class=\"jzf-group jzf-subgroup\"><legend>{}</legend>{}",
                escape(&group_title(group, &key)),
                context_markup(group, &key, rendered_contexts)
            );
            for child in children
                .iter()
                .copied()
                .filter(|child| group_key(child) == key)
            {
                html.push_str(&render_unit(
                    child,
                    &key,
                    fields,
                    groups,
                    emitted,
                    rendered_contexts,
                    next_id,
                ));
            }
            html.push_str("</fieldset>");
        }
    }
    html.push_str("</div></div>");
    html
}

fn answered_value(value: &Value) -> String {
    match value {
        Value::Bool(true) => "Yes".to_owned(),
        Value::Bool(false) => "No".to_owned(),
        other => value_text(other),
    }
}

fn answered_for<'a>(model: &'a Value, key: &str) -> Vec<&'a Value> {
    model
        .get("answered")
        .and_then(Value::as_array)
        .map(|answered| {
            answered
                .iter()
                .filter(|entry| string_at(entry, "group") == key)
                .collect()
        })
        .unwrap_or_default()
}

/// `details.jzf-answered`: collapsed list of answers the model already holds.
fn answered_details(summary: &str, entries: &[&Value]) -> String {
    let mut html = format!(
        "<details class=\"jzf-answered\"><summary>{}</summary><dl>",
        escape(summary)
    );
    for entry in entries {
        let _ = write!(
            html,
            "<dt>{}</dt><dd>{}</dd>",
            escape(string_at(entry, "label")),
            escape(&answered_value(entry.get("value").unwrap_or(&NULL)))
        );
    }
    html.push_str("</dl></details>");
    html
}

fn group_open(
    model: &Value,
    group: Option<&Value>,
    key: &str,
    rendered_contexts: &mut HashSet<String>,
) -> String {
    let answered = answered_for(model, key);
    let answered = if answered.is_empty() {
        String::new()
    } else {
        answered_details(&format!("Already provided ({})", answered.len()), &answered)
    };
    format!(
        "<fieldset class=\"jzf-group\"><legend>{}</legend>{answered}{}",
        escape(&group_title(group, key)),
        context_markup(group, key, rendered_contexts)
    )
}

pub(super) fn form_markup(model: &Value) -> String {
    if is_review(model) {
        return review::markup(model);
    }
    let fields: Vec<&Value> = model
        .get("fields")
        .and_then(Value::as_array)
        .map(|fields| fields.iter().filter(|field| !candidate(field)).collect())
        .unwrap_or_default();
    let groups: Vec<&Value> = model
        .get("groups")
        .and_then(Value::as_array)
        .map(|groups| groups.iter().collect())
        .unwrap_or_default();
    let renderable_paths: HashSet<&str> = fields.iter().map(|field| field_path(field)).collect();
    let mut rendered_contexts = HashSet::new();
    let mut rendered_groups = HashSet::<String>::new();
    let mut emitted = HashSet::new();
    let mut next_id = 0;
    let mut group_order: Vec<String> = groups
        .iter()
        .map(|group| string_at(group, "key").to_owned())
        .collect();
    for field in &fields {
        let key = group_key(field).to_owned();
        if !group_order.contains(&key) {
            group_order.push(key);
        }
    }

    let mut html = String::from("<form id=\"jzf-form\" novalidate>");
    for key in &group_order {
        let roots: Vec<&Value> = fields
            .iter()
            .copied()
            .filter(|field| {
                group_key(field) == key
                    && (string_at(field, "parent").is_empty()
                        || !renderable_paths.contains(string_at(field, "parent")))
            })
            .collect();
        if roots.is_empty() {
            continue;
        }
        rendered_groups.insert(key.clone());
        let group = group_for_key(&groups, key);
        html.push_str(&group_open(model, group, key, &mut rendered_contexts));
        for field in roots {
            html.push_str(&render_unit(
                field,
                key,
                &fields,
                &groups,
                &mut emitted,
                &mut rendered_contexts,
                &mut next_id,
            ));
        }
        html.push_str("</fieldset>");
    }

    // Preserve malformed or cyclic parent chains as visible roots instead of dropping answers.
    for field in &fields {
        if emitted.contains(field_path(field)) {
            continue;
        }
        let key = group_key(field);
        rendered_groups.insert(key.to_owned());
        let group = group_for_key(&groups, key);
        html.push_str(&group_open(model, group, key, &mut rendered_contexts));
        html.push_str(&render_unit(
            field,
            key,
            &fields,
            &groups,
            &mut emitted,
            &mut rendered_contexts,
            &mut next_id,
        ));
        html.push_str("</fieldset>");
    }

    // Groups whose every question is already answered: one closing card.
    let mut answered_only: Vec<String> = Vec::new();
    let answered_groups = model
        .get("answered")
        .and_then(Value::as_array)
        .map(|answered| {
            answered
                .iter()
                .map(|entry| string_at(entry, "group").to_owned())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    for key in group_order.iter().chain(answered_groups.iter()) {
        if !rendered_groups.contains(key)
            && !answered_only.contains(key)
            && answered_groups.contains(key)
        {
            answered_only.push(key.clone());
        }
    }
    if !answered_only.is_empty() {
        html.push_str(
            "<fieldset class=\"jzf-group jzf-answered-only\"><legend>Already provided</legend>",
        );
        for key in &answered_only {
            let entries = answered_for(model, key);
            let title = group_title(group_for_key(&groups, key), key);
            html.push_str(&answered_details(
                &format!("{title} ({})", entries.len()),
                &entries,
            ));
        }
        html.push_str("</fieldset>");
    }
    html.push_str("</form>");
    html
}

fn page_model_json(model: &Value) -> String {
    serde_json::to_string(model)
        .expect("input form model is serializable")
        .replace("</", "<\\/")
}

fn render_root(model: &Value, script_tail: &str) -> String {
    let form_name = string_at(model, "form_name");
    let skip_target = string_at(model, "skip_target");
    let intro = if form_name.is_empty() {
        "This form needs a few more answers. Fill in what you know, then press Send.".to_owned()
    } else {
        format!(
            "{} needs a few more answers. Fill in what you know, then press Send.",
            escape(form_name)
        )
    };
    let intro = if skip_target.is_empty() {
        intro
    } else {
        format!(
            "{intro} Leave blank anything you don't have — you can complete it on {}.",
            escape(skip_target)
        )
    };
    let model_json = page_model_json(model);
    format!(
        "<style>{PAGE_CSS}</style><div id=\"jzf-root\"><h1 id=\"jzf-title\">Complete missing answers</h1><p id=\"jzf-intro\">{intro}</p><p id=\"jzf-expires\" class=\"jzf-expires\"></p><div id=\"jzf-summary\" role=\"alert\" tabindex=\"-1\" hidden></div>{}<div id=\"jzf-manual\"></div><div class=\"jzf-actions\"><div id=\"jzf-progress\"></div><button type=\"button\" id=\"jzf-send\">Send</button></div><div id=\"jzf-result\" role=\"status\"></div><div id=\"jzf-live\" class=\"jzf-visually-hidden\" aria-live=\"polite\" aria-atomic=\"true\"></div><script type=\"application/json\" id=\"jzf-model\">{model_json}</script><script>(()=>{{{COMMON_JS}{ROWS_JS}{STEPS_JS}{script_tail}}})();</script></div>",
        form_markup(model)
    )
}

/// Inline shape. A `local_only` model may not use it (its answers must not leave
/// through the inline answer block) unless the page is the static review.
pub(super) fn inline_fragment(model: &Value) -> Result<String, ModelError> {
    if is_review(model) {
        return Ok(format!("<meta charset=\"utf-8\">{}", review::root(model)));
    }
    if bool_at(model, "local_only") {
        return Err(ModelError::Invalid(
            "inline shape is not allowed for a local_only model".to_owned(),
        ));
    }
    Ok(format!(
        "<meta charset=\"utf-8\">{}",
        render_root(model, INLINE_JS)
    ))
}

fn document(title: &str, body: &str) -> String {
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><meta name=\"color-scheme\" content=\"light dark\"><style>:root {{ color-scheme: light dark; }}</style><title>{}</title></head><body><main>{body}</main></body></html>",
        escape(title)
    )
}

pub(super) fn link_page(model: &Value, base_path: &str) -> Result<String, ModelError> {
    if is_review(model) {
        return Ok(document(&review::heading(model), &review::root(model)));
    }
    let page_config = serde_json::json!({ "base": base_path });
    let page_config = serde_json::to_string(&page_config)
        .expect("link page config is serializable")
        .replace("</", "<\\/");
    let body = render_root(model, LINK_JS);
    let body = body.replace(
        "<script type=\"application/json\" id=\"jzf-model\">",
        &format!(
            "<script type=\"application/json\" id=\"jzf-page\">{page_config}</script><script type=\"application/json\" id=\"jzf-model\">"
        ),
    );
    Ok(document("Complete missing answers", &body))
}

#[cfg(test)]
mod tests {
    use super::{form_markup, inline_fragment, link_page};
    use serde_json::{json, Value};

    fn sample_model() -> Value {
        json!({
            "schema": "jz.input_form.v1",
            "session_id": "sample-session",
            "form_name": "Example form",
            "product": "Example",
            "return_note": "Form answers:",
            "expires_at": null,
            "skip_target": null,
            "fields": [
                {
                    "path": "trigger", "label": "Trigger", "display": "Trigger",
                    "control": {"kind": "yes_no"}, "required": true,
                    "reason": "missing_required", "group": "applicant", "parent": null,
                    "help": "", "message": "", "constraints": {}, "current": null,
                    "integer": false, "candidate": false, "skippable": false,
                    "resolve": false, "depends_on": []
                },
                {
                    "path": "followup", "label": "Follow-up", "display": "Follow-up",
                    "control": {"kind": "text"}, "required": false,
                    "reason": "conditionally_required", "group": "applicant", "parent": "trigger",
                    "help": "", "message": "", "constraints": {}, "current": null,
                    "integer": false, "candidate": false, "skippable": false,
                    "resolve": false, "depends_on": []
                },
                {
                    "path": "candidate", "label": "Not rendered", "display": "Not rendered",
                    "control": {"kind": "text"}, "required": false,
                    "reason": "conditionally_required", "group": "applicant", "parent": "trigger",
                    "help": "", "message": "", "constraints": {}, "current": null,
                    "integer": false, "candidate": true, "skippable": false,
                    "resolve": false, "depends_on": []
                }
            ],
            "groups": [{"key": "applicant", "name": "Applicant", "row": null, "context": []}],
            "rules": [{
                "effect": "required", "field": "followup", "when_field": "trigger",
                "equals": "true", "explain": "Required when trigger is yes."
            }],
            "known": {}, "manual": [], "skipped": [],
            "mode": "complete", "local_only": false, "single_page": false, "autofill": true,
            "steps": [], "answered": []
        })
    }

    fn field(path: &str, control: Value, required: bool, group: &str) -> Value {
        json!({
            "path": path, "label": path, "display": path, "ref": "",
            "control": control, "required": required,
            "reason": "missing_required", "group": group, "parent": null,
            "help": "", "message": "", "constraints": {}, "current": null,
            "integer": false, "candidate": false, "skippable": false,
            "resolve": false, "depends_on": [], "autocomplete": "", "compound": null
        })
    }

    fn model_with(fields: Vec<Value>, mode: &str) -> Value {
        let mut model = sample_model();
        model["fields"] = Value::Array(fields);
        model["rules"] = json!([]);
        model["mode"] = json!(mode);
        model
    }

    fn part(path: &str, legend: &str, part: &str) -> Value {
        let mut item = field(path, json!({"kind": "text"}), true, "applicant");
        item["compound"] = json!({"key": "applicant::dob", "legend": legend, "part": part});
        item
    }

    fn rows_field(current: Value) -> Value {
        let mut item = field(
            "jobs",
            json!({
                "kind": "rows", "min_rows": 0, "max_rows": 5, "item": "Job",
                "columns": [
                    {"key": "employer", "label": "Employer", "display": "Employer", "ref": "",
                     "control": {"kind": "text"}, "required": true, "help": "",
                     "constraints": {}, "integer": false, "autocomplete": "", "compound": null},
                    {"key": "current", "label": "Current", "display": "Current", "ref": "",
                     "control": {"kind": "checkbox", "values": ["on"]}, "required": false,
                     "help": "", "constraints": {}, "integer": false, "autocomplete": "",
                     "compound": null}
                ]
            }),
            false,
            "applicant",
        );
        item["display"] = json!("Job history");
        item["current"] = current;
        item
    }

    #[test]
    fn static_form_nests_non_candidate_followups_and_excludes_candidates() {
        let form = form_markup(&sample_model());
        assert!(form.contains("<form id=\"jzf-form\""));
        assert!(form.contains(
            "<div class=\"jzf-followups\" data-followups><div class=\"jzf-unit\" data-path=\"followup\">"
        ));
        assert!(!form.contains("name=\"candidate\""));
        assert!(!form.contains("<button"));
        assert!(!form.contains("<script"));
    }

    #[test]
    fn hostile_markup_is_escaped_in_both_shapes() {
        let mut model = sample_model();
        model["fields"][0]["label"] = json!("Trigger </script><b>");
        model["fields"][0]["display"] = json!("Trigger </script><b>");
        model["groups"][0]["name"] = json!("Applicant </script><b>");
        model["groups"][0]["context"] = json!([{
            "label": "Existing", "row": null, "value": "Context </script><b>"
        }]);
        model["rules"][0]["explain"] = json!("Explain </script><b>");

        let inline = inline_fragment(&model).unwrap();
        let page = link_page(&model, "/s/example").unwrap();
        for html in [&inline, &page] {
            assert!(!html.contains("</script><b>"));
            assert!(html.contains("Trigger &lt;/script&gt;&lt;b&gt;"));
            assert!(html.contains("Applicant &lt;/script&gt;&lt;b&gt;"));
            assert!(html.contains("Context &lt;/script&gt;&lt;b&gt;"));
            assert!(html.contains("Explain <\\/script><b>"));
        }
    }

    #[test]
    fn hostile_ref_legend_and_row_value_are_escaped_in_every_shape() {
        let hostile = "</script><b>";
        let first = part("dob_day", hostile, "Day");
        let second = part("dob_month", hostile, "Month");
        let mut solo = field("solo", json!({"kind": "text"}), false, "applicant");
        solo["ref"] = json!(hostile);
        solo["current"] = json!("kept");
        let rows = rows_field(json!([{"employer": hostile, "current": "on"}]));
        for mode in ["complete", "review"] {
            let model = model_with(
                vec![first.clone(), second.clone(), solo.clone(), rows.clone()],
                mode,
            );
            let form = form_markup(&model);
            let inline = inline_fragment(&model).unwrap();
            let page = link_page(&model, "/s/example").unwrap();
            for html in [&form, &inline, &page] {
                assert!(!html.contains("</script><b>"), "{mode}");
                assert!(html.contains("&lt;/script&gt;&lt;b&gt;"), "{mode}");
            }
        }
    }

    #[test]
    fn both_shapes_have_send_and_no_static_skip_all_button() {
        let model = sample_model();
        for html in [
            inline_fragment(&model).unwrap(),
            link_page(&model, "/s/example").unwrap(),
        ] {
            assert!(html.contains("id=\"jzf-send\""));
            assert!(!html.contains("id=\"jzf-skip-all\""));
        }
    }

    #[test]
    fn inline_fragment_has_no_network_requests() {
        let html = inline_fragment(&sample_model()).unwrap();
        assert!(!html.contains("fetch("));
        assert!(!html.to_ascii_lowercase().contains("http"));
        assert!(!html.contains("<html"));
        assert!(!html.contains("<body"));
    }

    #[test]
    fn link_page_embeds_its_base_path_configuration() {
        let html = link_page(&sample_model(), "/s/example").unwrap();
        assert!(html.contains(
            "<script type=\"application/json\" id=\"jzf-page\">{\"base\":\"/s/example\"}</script>"
        ));
    }

    #[test]
    fn local_only_model_refuses_inline_unless_review() {
        let mut model = sample_model();
        model["local_only"] = json!(true);
        assert!(inline_fragment(&model).is_err());
        assert!(link_page(&model, "/s/example").is_ok());
        model["mode"] = json!("review");
        assert!(inline_fragment(&model).is_ok());
    }

    #[test]
    fn compound_members_render_as_one_fieldset_with_part_labels() {
        let model = model_with(
            vec![
                part("dob_day", "Date of birth", "Day"),
                part("dob_month", "Date of birth", "Month"),
                part("dob_year", "Date of birth", "Year"),
            ],
            "complete",
        );
        let html = form_markup(&model);
        assert_eq!(html.matches("fieldset class=\"jzf-compound\"").count(), 1);
        assert_eq!(html.matches("data-compound=\"applicant::dob\"").count(), 1);
        assert!(html.contains("<legend><span>Date of birth</span>"));
        for label in ["Day</label>", "Month</label>", "Year</label>"] {
            assert!(html.contains(label), "{label}");
        }
        assert_eq!(html.matches("class=\"jzf-part\" data-path=").count(), 3);
        assert_eq!(html.matches("data-width=\"narrow\"").count(), 3);
        assert_eq!(html.matches("class=\"jzf-note-item\" hidden").count(), 3);
    }

    #[test]
    fn automatic_lists_keep_long_options_browsable_and_preserve_autocomplete() {
        let many: Vec<String> = (0..261).map(|index| format!("Option {index}")).collect();
        let mut long = field(
            "country",
            json!({"kind": "select", "values": many}),
            false,
            "applicant",
        );
        long["autocomplete"] = json!("country-name");
        let few = field(
            "size",
            json!({"kind": "select", "values": ["S", "M", "L"]}),
            false,
            "applicant",
        );
        let mid: Vec<String> = (0..8).map(|index| format!("Mid {index}")).collect();
        let middle = field(
            "mid",
            json!({"kind": "select", "values": mid}),
            false,
            "applicant",
        );
        let mut email = field("email", json!({"kind": "text"}), false, "applicant");
        email["autocomplete"] = json!("email");
        let html = form_markup(&model_with(vec![long, few, middle, email], "complete"));
        assert!(!html.contains("<datalist"));
        assert!(html.contains("<select id=\"jzf-static-1\""));
        assert!(html.contains("<option value=\"Option 260\">Option 260</option>"));
        assert!(html.contains("autocomplete=\"country-name\""));
        assert!(html.contains("<fieldset id=\"jzf-static-2\" class=\"jzf-choice\""));
        assert_eq!(html.matches("type=\"radio\"").count(), 3);
        assert_eq!(html.matches("<select").count(), 2);
        assert!(html.contains("type=\"email\" inputmode=\"email\""));
    }

    #[test]
    fn rows_field_renders_current_rows_without_buttons() {
        let model = model_with(
            vec![rows_field(
                json!([{"employer": "Acme"}, {"employer": "Initech", "current": "on"}]),
            )],
            "complete",
        );
        let html = form_markup(&model);
        assert_eq!(html.matches("class=\"jzf-row\"").count(), 2);
        assert!(html.contains("name=\"jobs[1].employer\""));
        assert!(html.contains("value=\"Initech\""));
        assert!(html.contains("<legend>Job 2</legend>"));
        assert!(html.contains("type=\"checkbox\""));
        assert!(!html.contains("<button"));

        let mut required = rows_field(Value::Null);
        required["required"] = json!(true);
        let html = form_markup(&model_with(vec![required], "complete"));
        assert_eq!(html.matches("class=\"jzf-row\"").count(), 1);
    }

    #[test]
    fn fill_missing_lists_answered_values_in_details() {
        let mut model = model_with(
            vec![field("open", json!({"kind": "text"}), true, "applicant")],
            "fill_missing",
        );
        model["groups"] = json!([
            {"key": "applicant", "name": "Applicant", "row": null, "context": []},
            {"key": "done", "name": "Finished", "row": null, "context": []}
        ]);
        model["answered"] = json!([
            {"path": "a", "label": "Married", "value": true, "group": "applicant"},
            {"path": "b", "label": "City", "value": "Oslo", "group": "done"}
        ]);
        let html = form_markup(&model);
        assert!(html.contains(
            "<legend>Applicant</legend><details class=\"jzf-answered\"><summary>Already provided (1)</summary><dl><dt>Married</dt><dd>Yes</dd></dl></details>"
        ));
        assert!(html.contains("jzf-answered-only"));
        assert!(html.contains("<summary>Finished (1)</summary><dl><dt>City</dt><dd>Oslo</dd></dl>"));
    }

    #[test]
    fn review_table_omits_columns_that_are_blank_in_every_row() {
        let rows =
            rows_field(json!([{"employer": "Acme"}, {"employer": "Initech", "current": ""}]));
        let html = form_markup(&model_with(vec![rows], "review"));
        assert!(html.contains("<th scope=\"col\">Job</th>"));
        assert!(html.contains("<th scope=\"col\">Employer</th>"));
        assert!(!html.contains("<th scope=\"col\">Current</th>"));
        assert_eq!(html.matches("<th scope=\"row\">").count(), 2);
        assert!(!html.contains("jzf-blank"));
    }

    #[test]
    fn review_mode_is_static_and_shows_not_provided_and_tables() {
        let mut dob = part("dob_day", "Date of birth", "Day");
        dob["current"] = json!("05");
        let mut month = part("dob_month", "Date of birth", "Month");
        month["current"] = json!("03");
        let mut year = part("dob_year", "Date of birth", "Year");
        year["current"] = json!("1990");
        let blank = field("passport", json!({"kind": "text"}), true, "applicant");
        let optional = field("nickname", json!({"kind": "text"}), false, "applicant");
        let rows = rows_field(json!([{"employer": "Acme", "current": "on"}]));
        let model = model_with(vec![dob, month, year, blank, optional, rows], "review");
        let form = form_markup(&model);
        let inline = inline_fragment(&model).unwrap();
        let page = link_page(&model, "/s/example").unwrap();
        for html in [&form, &inline, &page] {
            assert!(!html.contains("<input"));
            assert!(!html.contains("<script"));
            assert!(!html.contains("<button"));
            assert!(html.contains("Not provided"));
            assert!(html.contains("<table>"));
            assert!(html.contains("<caption>Job history</caption>"));
            assert!(html.contains("<th scope=\"col\">Employer</th>"));
            assert!(html
                .contains("<dt>Date of birth</dt><dd><span class=\"jzf-value\">05-03-1990</span>"));
            assert!(!html.contains("nickname"));
        }
        assert!(page.contains("<title>Review answers — Example</title>"));
        assert!(inline.contains("id=\"jzf-root\""));
    }

    #[test]
    fn script_shapes_include_row_and_step_assets() {
        let model = model_with(vec![rows_field(Value::Null)], "complete");
        let inline = inline_fragment(&model).unwrap();
        let page = link_page(&model, "/s/example").unwrap();
        for html in [&inline, &page] {
            assert!(html.contains("jzf-row-add"));
            assert!(html.contains("jzf-steps"));
        }
    }

    fn option(path: &str, legend: &str, part: &str, exclusive: bool, required: bool) -> Value {
        let mut item = field(path, json!({"kind": "yes_no"}), false, "applicant");
        item["compound"] = json!({
            "key": "applicant::choice:1", "legend": legend, "part": part,
            "kind": "choice", "exclusive": exclusive, "required": required
        });
        item
    }

    #[test]
    fn option_group_renders_tick_boxes_or_radios_in_one_unit() {
        let mut ticked = option("extend", "Applying for", "Extend", false, false);
        ticked["current"] = json!(true);
        let boxes = form_markup(&model_with(
            vec![ticked, option("restore", "Applying for", "Restore", false, false)],
            "complete",
        ));
        assert_eq!(boxes.matches("data-compound=\"applicant::choice:1\"").count(), 1);
        assert_eq!(boxes.matches("class=\"jzf-option jzf-check\"").count(), 2);
        assert_eq!(boxes.matches("type=\"checkbox\"").count(), 2);
        assert!(!boxes.contains("type=\"radio\""));
        assert!(boxes.contains("name=\"extend\""));
        assert!(boxes.contains("name=\"restore\""));
        assert!(boxes.contains("value=\"true\" checked"));
        assert!(boxes.contains("data-exclusive=\"false\""));
        assert!(boxes.contains("<legend><span>Applying for</span><span class=\"jzf-tag jzf-tag-optional\">Optional</span></legend>"));
        assert!(boxes.contains("class=\"jzf-help jzf-options-hint\""));
        assert!(boxes.contains("Select all that apply."));
        assert!(boxes.contains("<label for=\"jzf-static-2\">Extend</label>"));
        assert!(!boxes.contains("<button"));

        let mut chosen = option("single", "Application type", "Single", true, true);
        chosen["current"] = json!(true);
        let radios = form_markup(&model_with(
            vec![chosen, option("joint", "Application type", "Joint", true, true)],
            "complete",
        ));
        assert_eq!(radios.matches("type=\"radio\"").count(), 2);
        assert_eq!(radios.matches("name=\"applicant::choice:1\"").count(), 2);
        assert!(radios.contains("value=\"single\" checked"));
        assert!(radios.contains("value=\"joint\" aria-invalid"));
        assert!(!radios.contains("type=\"checkbox\""));
        assert!(radios.contains("data-exclusive=\"true\""));
        assert!(radios.contains("jzf-tag-required\">Required"));
        assert!(radios.contains("Choose one."));
    }

    #[test]
    fn option_group_legend_equal_to_group_title_shows_the_hint_instead() {
        let html = form_markup(&model_with(
            vec![
                option("extend", "applicant", "Extend", false, false),
                option("restore", "applicant", "Restore", false, false),
            ],
            "complete",
        ));
        assert!(html.contains("<legend><span>Select all that apply.</span>"));
        assert!(!html.contains("jzf-options-hint"));
        assert!(!html.contains("<span>applicant</span>"));
    }

    #[test]
    fn review_lists_the_ticked_parts_of_an_option_group() {
        let mut first = option("extend", "Applying for", "Extend", false, false);
        first["current"] = json!(true);
        let second = option("restore", "Applying for", "Restore", false, false);
        let mut third = option("trp", "Applying for", "Permit", false, false);
        third["current"] = json!(true);
        let html = form_markup(&model_with(vec![first, second, third], "review"));
        assert!(html.contains(
            "<dt>Applying for</dt><dd><span class=\"jzf-value\">Extend, Permit</span></dd>"
        ));
        assert!(!html.contains("Restore"));

        let none = |required: bool| {
            form_markup(&model_with(
                vec![
                    option("extend", "Applying for", "Extend", false, required),
                    option("restore", "Applying for", "Restore", false, required),
                ],
                "review",
            ))
        };
        assert!(!none(false).contains("Applying for"));
        assert!(none(true).contains(
            "<dt>Applying for</dt><dd><span class=\"jzf-not-provided\">Not provided</span></dd>"
        ));
    }

    #[test]
    fn hostile_option_group_text_is_escaped_in_every_shape() {
        let hostile = "</script><b>";
        for mode in ["complete", "review"] {
            let mut first = option("extend", hostile, hostile, false, false);
            first["current"] = json!(true);
            let model = model_with(
                vec![first, option("restore", hostile, "Other", false, false)],
                mode,
            );
            let form = form_markup(&model);
            let inline = inline_fragment(&model).unwrap();
            let page = link_page(&model, "/s/example").unwrap();
            for html in [&form, &inline, &page] {
                assert!(!html.contains("</script><b>"), "{mode}");
                assert!(html.contains("&lt;/script&gt;&lt;b&gt;"), "{mode}");
            }
        }
    }

    #[test]
    fn presentation_overrides_the_option_count_thresholds() {
        let mut list = field(
            "size",
            json!({"kind": "select", "values": ["S", "M", "L"]}),
            false,
            "applicant",
        );
        list["presentation"] = json!("list");
        let html = form_markup(&model_with(vec![list], "complete"));
        assert!(html.contains("<select"));
        assert!(!html.contains("type=\"radio\""));

        let nine: Vec<String> = (0..9).map(|index| format!("Option {index}")).collect();
        let mut search = field(
            "pick",
            json!({"kind": "select", "values": nine}),
            false,
            "applicant",
        );
        search["presentation"] = json!("search");
        let html = form_markup(&model_with(vec![search], "complete"));
        assert!(html.contains("<datalist"));
        assert!(!html.contains("<select"));

        let eight: Vec<String> = (0..8).map(|index| format!("Option {index}")).collect();
        let mut radio = field(
            "kind",
            json!({"kind": "select", "values": eight}),
            false,
            "applicant",
        );
        radio["presentation"] = json!("radio");
        let html = form_markup(&model_with(vec![radio], "complete"));
        assert_eq!(html.matches("type=\"radio\"").count(), 8);
    }

    #[test]
    fn conditional_row_cell_carries_its_trigger_column() {
        let mut rows = rows_field(json!([{"employer": "Acme"}]));
        rows["control"]["columns"][1]["when"] =
            json!({"column": "employer", "in": ["Acme"], "required": false});
        let html = form_markup(&model_with(vec![rows], "complete"));
        assert_eq!(html.matches("data-when-column=").count(), 1);
        assert!(html.contains("<div class=\"jzf-field\" data-when-column=\"employer\">"));
    }
}
