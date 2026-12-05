//! Read-only review rendering (`mode == "review"`): static, script-free HTML.

use super::page::{
    bool_at, candidate, choice_part, compound_key_of, escape, field_path, group_for_key, group_key,
    group_title, is_choice, item_display, ref_markup, string_at, value_text, yes_no_value, NULL,
};
use serde_json::Value;
use std::collections::HashSet;
use std::fmt::Write as _;

const REVIEW_CSS: &str = include_str!("review.css");

enum Block {
    Item(String),
    Table(String),
}

/// Page title and heading: `Review answers` + ` — {product}`.
pub(super) fn heading(model: &Value) -> String {
    let product = string_at(model, "product");
    if product.is_empty() {
        "Review answers".to_owned()
    } else {
        format!("Review answers — {product}")
    }
}

/// The review shell: style, heading, and the static answers.
pub(super) fn root(model: &Value) -> String {
    let form_name = string_at(model, "form_name");
    let intro = if form_name.is_empty() {
        String::new()
    } else {
        format!("<p id=\"jzf-intro\">{}</p>", escape(form_name))
    };
    format!(
        "<style>{REVIEW_CSS}</style><div id=\"jzf-root\" class=\"jzf-review-root\"><h1 id=\"jzf-title\">{}</h1>{intro}{}</div>",
        escape(&heading(model)),
        markup(model)
    )
}

fn yes_no(flag: bool) -> &'static str {
    if flag {
        "Yes"
    } else {
        "No"
    }
}

fn text_value(current: &Value) -> Option<String> {
    match current {
        Value::Null | Value::Array(_) | Value::Object(_) => None,
        Value::String(text) => {
            if text.trim().is_empty() {
                None
            } else {
                Some(text.clone())
            }
        }
        Value::Bool(flag) => Some(yes_no(*flag).to_owned()),
        other => Some(other.to_string()),
    }
}

/// Display text of one answer, or `None` when it is blank.
fn cell_value(item: &Value, current: &Value) -> Option<String> {
    let control = item.get("control").unwrap_or(&NULL);
    match string_at(control, "kind") {
        "checkbox" => {
            let sent = control
                .get("values")
                .and_then(Value::as_array)
                .and_then(|values| values.first())
                .map(value_text)
                .unwrap_or_default();
            let checked = current.as_bool() == Some(true)
                || (!sent.is_empty() && current.as_str().is_some() && value_text(current) == sent);
            checked.then(|| "Yes".to_owned())
        }
        "yes_no" => match yes_no_value(current) {
            Some(flag) => Some(yes_no(flag).to_owned()),
            None => text_value(current),
        },
        _ => text_value(current),
    }
}

fn field_value(item: &Value) -> Option<String> {
    cell_value(item, item.get("current").unwrap_or(&NULL))
}

fn compound_separator(members: &[&Value], legend: &str) -> &'static str {
    let dates = members.iter().all(|member| {
        let part = member
            .get("compound")
            .map(|compound| string_at(compound, "part"))
            .unwrap_or("")
            .to_lowercase();
        matches!(part.as_str(), "day" | "month" | "year")
    });
    if dates {
        return "-";
    }
    const ADDRESS_KEYS: [&str; 14] = [
        "street",
        "street_num",
        "street_number",
        "streetname",
        "street_name",
        "city",
        "city_town",
        "postal_code",
        "zip",
        "province",
        "prov",
        "state",
        "pobox",
        "po_box",
    ];
    let address = legend.to_lowercase().contains("address")
        || members.iter().any(|member| {
            let path = field_path(member).to_lowercase();
            let key = path
                .rsplit(|ch: char| ch == '.' || ch == ']')
                .next()
                .unwrap_or("");
            ADDRESS_KEYS.iter().any(|suffix| key.ends_with(suffix))
        });
    if address {
        ", "
    } else {
        " "
    }
}

fn blocks_html(blocks: Vec<Block>, nested: bool) -> String {
    let class = if nested {
        "jzf-review jzf-nested"
    } else {
        "jzf-review"
    };
    let mut html = String::new();
    let mut open = false;
    for block in blocks {
        match block {
            Block::Item(item) => {
                if !open {
                    let _ = write!(html, "<dl class=\"{class}\">");
                    open = true;
                }
                html.push_str(&item);
            }
            Block::Table(table) => {
                if open {
                    html.push_str("</dl>");
                    open = false;
                }
                html.push_str(&table);
            }
        }
    }
    if open {
        html.push_str("</dl>");
    }
    html
}

fn started_rows(field: &Value) -> Vec<(usize, &Value)> {
    let columns = field
        .get("control")
        .and_then(|control| control.get("columns"))
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    field
        .get("current")
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .enumerate()
                .filter(|(_, row)| {
                    columns.iter().any(|column| {
                        let current = row.get(string_at(column, "key")).unwrap_or(&NULL);
                        cell_value(column, current).is_some()
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn table_markup(field: &Value, display: &str, rows: &[(usize, &Value)]) -> String {
    let control = field.get("control").unwrap_or(&NULL);
    let columns = control
        .get("columns")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let item = match string_at(control, "item") {
        "" => display,
        item => item,
    };
    // Only columns with at least one value; blank ones would just widen the table.
    let columns: Vec<&Value> = columns
        .iter()
        .filter(|column| {
            rows.iter().any(|(_, row)| {
                cell_value(column, row.get(string_at(column, "key")).unwrap_or(&NULL)).is_some()
            })
        })
        .collect();
    let mut html = format!(
        "<div class=\"jzf-table-wrap\" role=\"region\" tabindex=\"0\" aria-label=\"{0}\"><table><caption>{0}</caption><thead><tr><th scope=\"col\">{1}</th>",
        escape(display),
        escape(item)
    );
    for column in &columns {
        let _ = write!(
            html,
            "<th scope=\"col\">{}</th>",
            escape(item_display(column, string_at(column, "key")))
        );
    }
    html.push_str("</tr></thead><tbody>");
    for (index, row) in rows {
        let _ = write!(
            html,
            "<tr><th scope=\"row\">{} {}</th>",
            escape(item),
            index + 1
        );
        for column in &columns {
            let key = string_at(column, "key");
            let label = escape(item_display(column, key));
            match cell_value(column, row.get(key).unwrap_or(&NULL)) {
                Some(value) => {
                    let _ = write!(html, "<td data-label=\"{label}\">{}</td>", escape(&value));
                }
                None => {
                    let _ = write!(html, "<td class=\"jzf-blank\" data-label=\"{label}\"></td>");
                }
            }
        }
        html.push_str("</tr>");
    }
    html.push_str("</tbody></table></div>");
    html
}

fn render(
    fields: &[&Value],
    emitted: &mut HashSet<String>,
    field: &Value,
    root: bool,
) -> Option<Block> {
    let path = field_path(field);
    if emitted.contains(path) {
        return None;
    }
    let kind = string_at(field.get("control").unwrap_or(&NULL), "kind");
    let choice_unit = kind != "rows" && is_choice(field);
    let mut members: Vec<&Value> = vec![field];
    if kind != "rows" {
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
    let compound = members.len() >= 2;

    let member_paths: Vec<&str> = members.iter().map(|member| field_path(member)).collect();
    let children: Vec<&Value> = fields
        .iter()
        .copied()
        .filter(|child| {
            !emitted.contains(field_path(child))
                && member_paths.contains(&string_at(child, "parent"))
        })
        .collect();
    let mut child_blocks = Vec::new();
    for child in children {
        if let Some(block) = render(fields, emitted, child, false) {
            child_blocks.push(block);
        }
    }
    let nested = blocks_html(child_blocks, true);

    let display = item_display(field, path);
    let required_root = root
        && string_at(field, "parent").is_empty()
        && !members.iter().any(|member| candidate(member))
        && if choice_unit {
            bool_at(field.get("compound").unwrap_or(&NULL), "required")
        } else {
            members.iter().any(|member| bool_at(member, "required"))
        };

    if kind == "rows" {
        let rows = started_rows(field);
        if !rows.is_empty() {
            return Some(Block::Table(format!(
                "{}{nested}",
                table_markup(field, display, &rows)
            )));
        }
    }

    let (term, value) = if choice_unit {
        // One row: the legend and the options that are ticked.
        let legend = field
            .get("compound")
            .map(|compound| string_at(compound, "legend"))
            .filter(|legend| !legend.is_empty())
            .unwrap_or(display);
        let ticked: Vec<&str> = members
            .iter()
            .filter(|member| {
                yes_no_value(member.get("current").unwrap_or(&NULL)) == Some(true)
            })
            .map(|member| choice_part(member))
            .collect();
        let value = if ticked.is_empty() {
            None
        } else {
            Some(ticked.join(", "))
        };
        (escape(legend), value)
    } else if compound {
        let legend = field
            .get("compound")
            .map(|compound| string_at(compound, "legend"))
            .filter(|legend| !legend.is_empty())
            .unwrap_or(display);
        let joiner = compound_separator(&members, legend);
        let parts: Vec<String> = members
            .iter()
            .filter_map(|member| field_value(member))
            .collect();
        let value = if parts.is_empty() {
            None
        } else {
            Some(parts.join(joiner))
        };
        (escape(legend), value)
    } else if kind == "rows" {
        (
            format!("{}<span>{}</span>", ref_markup(field), escape(display)),
            None,
        )
    } else {
        (
            format!("{}<span>{}</span>", ref_markup(field), escape(display)),
            field_value(field),
        )
    };

    if value.is_none() && nested.is_empty() && !required_root {
        return None;
    }
    let body = match value {
        Some(value) => format!("<span class=\"jzf-value\">{}</span>", escape(&value)),
        None if required_root => "<span class=\"jzf-not-provided\">Not provided</span>".to_owned(),
        None => String::new(),
    };
    Some(Block::Item(format!(
        "<div class=\"jzf-review-item\"><dt>{term}</dt><dd>{body}{nested}</dd></div>"
    )))
}

/// Static answers, one section per group; no inputs, buttons or scripts.
pub(super) fn markup(model: &Value) -> String {
    let fields: Vec<&Value> = model
        .get("fields")
        .and_then(Value::as_array)
        .map(|fields| fields.iter().collect())
        .unwrap_or_default();
    let groups: Vec<&Value> = model
        .get("groups")
        .and_then(Value::as_array)
        .map(|groups| groups.iter().collect())
        .unwrap_or_default();
    let present: HashSet<&str> = fields.iter().map(|field| field_path(field)).collect();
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

    let mut emitted = HashSet::new();
    let mut html = String::from("<div class=\"jzf-review-body\">");
    let mut sections = 0usize;
    // Groups first, then any field left over by a malformed or cyclic parent chain.
    let mut passes: Vec<(String, bool)> =
        group_order.iter().map(|key| (key.clone(), true)).collect();
    passes.extend(group_order.iter().map(|key| (key.clone(), false)));
    for (key, only_roots) in passes {
        let candidates: Vec<&Value> = fields
            .iter()
            .copied()
            .filter(|field| {
                group_key(field) == key
                    && (!only_roots
                        || string_at(field, "parent").is_empty()
                        || !present.contains(string_at(field, "parent")))
            })
            .collect();
        let mut blocks = Vec::new();
        for field in candidates {
            if let Some(block) = render(&fields, &mut emitted, field, true) {
                blocks.push(block);
            }
        }
        if blocks.is_empty() {
            continue;
        }
        sections += 1;
        let _ = write!(
            html,
            "<section class=\"jzf-review-group\"><h2>{}</h2>{}</section>",
            escape(&group_title(group_for_key(&groups, &key), &key)),
            blocks_html(blocks, false)
        );
    }

    if let Some(manual) = model
        .get("manual")
        .and_then(Value::as_array)
        .filter(|manual| !manual.is_empty())
    {
        sections += 1;
        html.push_str(
            "<section class=\"jzf-review-group jzf-review-manual\"><h2>To complete by hand</h2><ul>",
        );
        for entry in manual {
            let _ = write!(html, "<li>{}</li>", escape(string_at(entry, "label")));
        }
        html.push_str("</ul></section>");
    }
    if sections == 0 {
        html.push_str("<p class=\"jzf-not-provided\">No answers provided.</p>");
    }
    html.push_str("</div>");
    html
}
