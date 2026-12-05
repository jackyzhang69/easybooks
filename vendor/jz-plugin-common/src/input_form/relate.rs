//! Relationship inference over a validated `jz.input_form.v1` model.
//!
//! Runs before `infer::apply_mode` (see `Prepared::new`): [`choices`] builds
//! option groups, [`gates`] derives `shown` rules from `required`/`forbidden`
//! rules, [`followers`] links dependent fields to the question that holds them
//! back, and [`columns`] adds row conditions. Everything is deterministic and
//! pure; nothing here fails because the model was validated before.

use super::infer;
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

macro_rules! regex {
    ($pattern:expr) => {{
        static RE: LazyLock<Regex> =
            LazyLock::new(|| Regex::new($pattern).expect("static regex is valid"));
        &*RE
    }};
}

const MAX_GROUP_MEMBERS: usize = 64;
const MAX_LEGEND_CHARS: usize = 120;

const REFERENCE_CLAUSE: &str = r#"(?i)\bif (?:you |your )?(?:answered|answer|replied|reply|selected|chose|checked)(?: with)? ["“]?(yes|no|other|[a-z][a-z -]{0,40}?)["”]? (?:to|in|for) (?:the )?(previous question|questions? ?(\d{1,3}) ?([a-z])?\b(?:(?:,| or| and) ?\d{0,3} ?[a-z]\b)*)"#;
const GENERAL_CLAUSE: &str =
    r"(?i)\bif (?:you are|you were|you have|you had|your) [^.,;:]{3,80}";
const OTHER_WORDING: &str = r"(?i)\bif\b[^.;]{0,80}\bother\b";

const QUESTION_WORDS: &[&str] = &[
    "have", "has", "had", "do", "does", "did", "are", "is", "was", "were", "will", "would", "can",
    "could", "should", "may", "if",
];

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

fn flag(value: &Value, key: &str) -> bool {
    value.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn control_kind(value: &Value) -> &str {
    value
        .get("control")
        .and_then(|control| control.get("kind"))
        .and_then(Value::as_str)
        .unwrap_or("")
}

fn array_of<'a>(object: &'a Map<String, Value>, key: &str) -> &'a [Value] {
    match object.get(key).and_then(Value::as_array) {
        Some(items) => items.as_slice(),
        None => &[],
    }
}

fn is_choice_member(field: &Value) -> bool {
    field
        .get("compound")
        .is_some_and(|compound| text(compound, "kind") == "choice")
}

/// How a trigger is answered on the page.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Tick box or option-group member: ticked is present, unticked is blank.
    Tick,
    /// Yes/No question.
    Toggle,
    /// List of options.
    List,
    /// Anything else: never gates.
    None,
}

fn kind_of(field: &Value) -> Kind {
    if control_kind(field) == "checkbox" || is_choice_member(field) {
        return Kind::Tick;
    }
    match control_kind(field) {
        "yes_no" => Kind::Toggle,
        "select" => Kind::List,
        _ => Kind::None,
    }
}

fn shared_tokens(left: &str, right: &str) -> usize {
    left.split('_')
        .zip(right.split('_'))
        .take_while(|(first, second)| first == second)
        .count()
}

/// Longest common prefix of the `_` tokens of two paths with a trailing `_`;
/// empty when no token is shared.
fn shared_prefix(left: &str, right: &str) -> String {
    let count = shared_tokens(left, right);
    if count == 0 {
        return String::new();
    }
    let joined = left.split('_').take(count).collect::<Vec<_>>().join("_");
    if joined.is_empty() {
        String::new()
    } else {
        format!("{joined}_")
    }
}

// ---------------------------------------------------------------------------
// B.1 Option groups
// ---------------------------------------------------------------------------

/// A rule of the mutual-exclusion form `forbidden <field> when <other> equals "true"`.
fn is_exclusion(rule: &Value) -> bool {
    text(rule, "effect") == "forbidden"
        && rule.get("equals").and_then(Value::as_str) == Some("true")
}

/// Every rule whose `field` is `path` is an exclusion triggered by another member.
fn rules_closed(path: &str, members: &[&str], rules: &[Value]) -> bool {
    rules
        .iter()
        .filter(|rule| text(rule, "field") == path)
        .all(|rule| {
            let trigger = text(rule, "when_field");
            is_exclusion(rule) && trigger != path && members.contains(&trigger)
        })
}

/// True when no member is the `field` of a rule, except mutual-exclusion rules
/// between the members themselves.
pub(super) fn members_are_free(members: &[&str], rules: &[Value]) -> bool {
    members
        .iter()
        .all(|member| rules_closed(member, members, rules))
}

/// The members that stay free of foreign rules once the others are dropped;
/// empty when fewer than two remain.
fn closed_subset(mut members: Vec<usize>, paths: &[&str], rules: &[Value]) -> Vec<usize> {
    loop {
        let names: Vec<&str> = members.iter().map(|index| paths[*index]).collect();
        let kept: Vec<usize> = members
            .iter()
            .copied()
            .filter(|index| rules_closed(paths[*index], &names, rules))
            .collect();
        if kept.len() == members.len() {
            return members;
        }
        members = kept;
        if members.len() < 2 {
            return Vec::new();
        }
    }
}

struct Entry {
    legend: String,
    paths: Vec<String>,
    exclusive: bool,
    required: bool,
}

impl Entry {
    fn to_value(&self) -> Value {
        json!({
            "legend": self.legend,
            "paths": self.paths,
            "exclusive": self.exclusive,
            "required": self.required
        })
    }
}

fn limit_legend(legend: String) -> String {
    if legend.chars().count() <= MAX_LEGEND_CHARS {
        legend
    } else {
        legend.chars().take(MAX_LEGEND_CHARS).collect()
    }
}

/// Split a label at its last `": "` into a non-empty stem and option.
fn split_stem(label: &str) -> Option<(&str, &str)> {
    let at = label.rfind(": ")?;
    let stem = label[..at].trim();
    let option = label[at + 2..].trim();
    if stem.is_empty() || option.is_empty() {
        None
    } else {
        Some((stem, option))
    }
}

/// The option text of a member: the label without a leading `<legend>: `.
fn part_of(label: &str, legend: &str) -> String {
    let prefix = format!("{legend}: ").to_lowercase();
    let lower = label.to_lowercase();
    if lower.len() == label.len() && lower.starts_with(&prefix) {
        if let Some(rest) = label.get(prefix.len()..) {
            let rest = rest.trim();
            if !rest.is_empty() {
                return infer::capitalise(rest);
            }
        }
    }
    label.to_owned()
}

fn question_like(label: &str) -> bool {
    let lower = label.to_lowercase();
    let trimmed = lower.trim_end_matches(|ch: char| ch == '.' || ch.is_whitespace());
    if trimmed.ends_with('?') {
        return true;
    }
    let first = lower.split_whitespace().next().unwrap_or("");
    if QUESTION_WORDS.contains(&first) {
        return true;
    }
    if lower.contains("yes or no") {
        return true;
    }
    lower
        .split(|ch: char| !ch.is_alphanumeric())
        .any(|word| word == "indicator" || word == "question")
}

fn common_token_prefix(paths: &[&str]) -> String {
    let mut iter = paths.iter();
    let Some(first) = iter.next() else {
        return String::new();
    };
    let mut prefix: Vec<&str> = first.split('_').collect();
    for path in iter {
        let common = prefix
            .iter()
            .zip(path.split('_'))
            .take_while(|(left, right)| **left == *right)
            .count();
        prefix.truncate(common);
    }
    prefix.join("_")
}

/// The one stem shared (case-insensitively) by every member label, if any.
fn shared_stem(members: &[usize], labels: &[String]) -> Option<String> {
    let mut stem: Option<&str> = None;
    for index in members {
        let (found, _) = split_stem(&labels[*index])?;
        match stem.map(|first| first.to_lowercase() == found.to_lowercase()) {
            None => stem = Some(found),
            Some(true) => {}
            Some(false) => return None,
        }
    }
    stem.map(str::to_owned)
}

fn exclusion_legend(
    members: &[usize],
    fields: &[Value],
    paths: &[&str],
    labels: &[String],
    group_names: &HashMap<&str, &str>,
) -> String {
    if let Some(stem) = shared_stem(members, labels) {
        return stem;
    }
    let groups: HashSet<&str> = members
        .iter()
        .map(|index| text(&fields[*index], "group"))
        .collect();
    if groups.len() == 1 {
        let key = groups.iter().next().copied().unwrap_or("");
        if !key.is_empty() {
            let name = group_names.get(key).copied().unwrap_or(key);
            if !name.is_empty() {
                return name.to_owned();
            }
        }
    }
    let member_paths: Vec<&str> = members.iter().map(|index| paths[*index]).collect();
    let prefix = common_token_prefix(&member_paths);
    let humanised = infer::humanise_stem(&prefix);
    if humanised.is_empty() {
        "Choose one".to_owned()
    } else {
        humanised
    }
}

fn push_group(
    entries: &mut Vec<Entry>,
    taken: &mut HashSet<usize>,
    paths: &[&str],
    mut members: Vec<usize>,
    legend: String,
    exclusive: bool,
) {
    if entries.len() >= super::MAX_CHOICES
        || members.len() < 2
        || members.len() > MAX_GROUP_MEMBERS
        || legend.trim().is_empty()
    {
        return;
    }
    members.sort_unstable();
    entries.push(Entry {
        legend: limit_legend(legend),
        paths: members.iter().map(|index| paths[*index].to_owned()).collect(),
        exclusive,
        required: false,
    });
    taken.extend(members);
}

/// Add inferred option groups (C1 declared exclusion, C2 shared stem, C3 whole
/// group) to the explicit `entries`.
fn infer_entries(fields: &[Value], rules: &[Value], groups: &[Value], entries: &mut Vec<Entry>) {
    let count = fields.len();
    let paths: Vec<&str> = fields.iter().map(|field| text(field, "path")).collect();
    let labels: Vec<String> = fields
        .iter()
        .map(|field| infer::clean(text(field, "label"), false).display)
        .collect();
    let group_names: HashMap<&str, &str> = groups
        .iter()
        .map(|group| (text(group, "key"), text(group, "name")))
        .collect();
    let page: HashSet<&str> = paths.iter().copied().collect();
    let exclusions: HashSet<(&str, &str)> = rules
        .iter()
        .filter(|rule| is_exclusion(rule))
        .map(|rule| (text(rule, "field"), text(rule, "when_field")))
        .collect();

    let explicit: HashSet<String> = entries
        .iter()
        .flat_map(|entry| entry.paths.iter().cloned())
        .collect();
    let mut taken: HashSet<usize> = (0..count)
        .filter(|index| explicit.contains(paths[*index]))
        .collect();

    let base_ok = |index: usize| {
        let field = &fields[index];
        control_kind(field) == "yes_no"
            && !flag(field, "required")
            && !flag(field, "candidate")
            && !flag(field, "standalone")
            && text(field, "follows").is_empty()
            && rules
                .iter()
                .filter(|rule| text(rule, "field") == paths[index])
                .all(|rule| {
                    let trigger = text(rule, "when_field");
                    is_exclusion(rule) && trigger != paths[index] && page.contains(trigger)
                })
    };
    let eligible = |index: usize, taken: &HashSet<usize>| !taken.contains(&index) && base_ok(index);

    // C1: every ordered pair declares the exclusion.
    for start in 0..count {
        if !eligible(start, &taken) {
            continue;
        }
        let mut clique = vec![start];
        for next in start + 1..count {
            if eligible(next, &taken)
                && clique.iter().all(|member| {
                    exclusions.contains(&(paths[*member], paths[next]))
                        && exclusions.contains(&(paths[next], paths[*member]))
                })
            {
                clique.push(next);
            }
        }
        if clique.len() < 2 {
            continue;
        }
        let members = closed_subset(clique, &paths, rules);
        if members.len() < 2 {
            continue;
        }
        let legend = exclusion_legend(&members, fields, &paths, &labels, &group_names);
        push_group(entries, &mut taken, &paths, members, legend, true);
    }

    // C2: fields of one group sharing the stem before their last ": ".
    let mut buckets: Vec<((String, String), Vec<usize>)> = Vec::new();
    for index in 0..count {
        if !eligible(index, &taken) {
            continue;
        }
        let Some((stem, _)) = split_stem(&labels[index]) else {
            continue;
        };
        let key = (
            text(&fields[index], "group").to_owned(),
            stem.to_lowercase(),
        );
        match buckets.iter_mut().find(|bucket| bucket.0 == key) {
            Some(bucket) => bucket.1.push(index),
            None => buckets.push((key, vec![index])),
        }
    }
    for (_, list) in buckets {
        if list.len() < 2 {
            continue;
        }
        let members = closed_subset(list, &paths, rules);
        if members.len() < 2 {
            continue;
        }
        let options: Vec<String> = members
            .iter()
            .map(|index| {
                split_stem(&labels[*index])
                    .map(|(_, option)| option.to_lowercase())
                    .unwrap_or_default()
            })
            .collect();
        let exclusive = options.len() == 2
            && options.iter().any(|option| option == "yes")
            && options.iter().any(|option| option == "no");
        let legend = split_stem(&labels[members[0]])
            .map(|(stem, _)| stem.to_owned())
            .unwrap_or_default();
        push_group(entries, &mut taken, &paths, members, legend, exclusive);
    }

    // C3: a whole group of statements.
    let mut order: Vec<&str> = Vec::new();
    for field in fields {
        let key = text(field, "group");
        if !key.is_empty() && !order.contains(&key) {
            order.push(key);
        }
    }
    for key in order {
        let members: Vec<usize> = (0..count)
            .filter(|index| text(&fields[*index], "group") == key)
            .collect();
        if members.len() < 2
            || !members.iter().all(|index| eligible(*index, &taken))
            || members.iter().any(|index| question_like(&labels[*index]))
        {
            continue;
        }
        let closed = closed_subset(members.clone(), &paths, rules);
        if closed.len() != members.len() {
            continue;
        }
        let name = group_names
            .get(key)
            .copied()
            .filter(|name| !name.is_empty())
            .unwrap_or(key);
        push_group(entries, &mut taken, &paths, members, name.to_owned(), false);
    }
}

/// Mark every member of every entry with its option-group `compound`.
fn mark_members(root: &mut Map<String, Value>, entries: &[Entry]) {
    let Some(fields) = root.get_mut("fields").and_then(Value::as_array_mut) else {
        return;
    };
    let positions: HashMap<String, usize> = fields
        .iter()
        .enumerate()
        .map(|(index, field)| (text(field, "path").to_owned(), index))
        .collect();
    let mut counters: HashMap<String, usize> = HashMap::new();
    for entry in entries {
        let Some(first) = entry
            .paths
            .first()
            .and_then(|path| positions.get(path))
            .copied()
        else {
            continue;
        };
        let group = text(&fields[first], "group").to_owned();
        let counter = counters.entry(group.clone()).or_insert(0);
        *counter += 1;
        let key = format!("{group}::choice:{}", *counter);
        for path in &entry.paths {
            let Some(&position) = positions.get(path) else {
                continue;
            };
            let label = infer::clean(text(&fields[position], "label"), false).display;
            let part = part_of(&label, &entry.legend);
            let Some(object) = fields[position].as_object_mut() else {
                continue;
            };
            object.insert(
                "compound".to_owned(),
                json!({
                    "key": key,
                    "legend": entry.legend,
                    "part": part,
                    "kind": "choice",
                    "exclusive": entry.exclusive,
                    "required": entry.required
                }),
            );
            if object.get("current") == Some(&Value::Bool(false)) {
                object.insert("current".to_owned(), Value::Null);
            }
        }
    }
}

/// Apply explicit `choices`, infer more, absorb their mutual-exclusion rules and
/// mark the members.
pub(super) fn choices(root: &mut Map<String, Value>) {
    let (entries, remaining) = {
        let fields = array_of(root, "fields");
        let rules = array_of(root, "rules");
        let mut entries: Vec<Entry> = array_of(root, "choices")
            .iter()
            .map(|entry| Entry {
                legend: text(entry, "legend").to_owned(),
                paths: entry
                    .get("paths")
                    .and_then(Value::as_array)
                    .map(|paths| {
                        paths
                            .iter()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default(),
                exclusive: flag(entry, "exclusive"),
                required: flag(entry, "required"),
            })
            .collect();
        infer_entries(fields, rules, array_of(root, "groups"), &mut entries);

        let members: HashSet<&str> = entries
            .iter()
            .flat_map(|entry| entry.paths.iter().map(String::as_str))
            .collect();
        let remaining: Vec<Value> = rules
            .iter()
            .filter(|rule| {
                !(is_exclusion(rule)
                    && text(rule, "field") != text(rule, "when_field")
                    && members.contains(text(rule, "field"))
                    && members.contains(text(rule, "when_field")))
            })
            .cloned()
            .collect();
        (entries, remaining)
    };
    root.insert(
        "choices".to_owned(),
        Value::Array(entries.iter().map(Entry::to_value).collect()),
    );
    root.insert("rules".to_owned(), Value::Array(remaining));
    mark_members(root, &entries);
}

// ---------------------------------------------------------------------------
// B.2 Gates
// ---------------------------------------------------------------------------

fn present() -> Value {
    json!({"is": "present"})
}

fn same_condition(rule: &Value, condition: &Map<String, Value>) -> bool {
    ["equals", "is", "not_in"]
        .iter()
        .all(|key| rule.get(*key) == condition.get(*key))
}

struct Pair<'a> {
    field: &'a str,
    trigger: &'a str,
    exclusive: bool,
    equals: Vec<&'a str>,
    present: bool,
}

fn plan_gates(fields: &[Value], rules: &[Value]) -> Vec<Value> {
    let kinds: HashMap<&str, Kind> = fields
        .iter()
        .map(|field| (text(field, "path"), kind_of(field)))
        .collect();
    let forbidden: HashSet<(&str, &str)> = rules
        .iter()
        .filter(|rule| text(rule, "effect") == "forbidden")
        .map(|rule| (text(rule, "field"), text(rule, "when_field")))
        .collect();
    let given_shown: HashSet<&str> = rules
        .iter()
        .filter(|rule| text(rule, "effect") == "shown" && text(rule, "basis").is_empty())
        .map(|rule| text(rule, "field"))
        .collect();

    let mut pairs: Vec<Pair> = Vec::new();
    let mut slots: HashMap<(&str, &str), usize> = HashMap::new();
    for rule in rules {
        let effect = text(rule, "effect");
        if !text(rule, "basis").is_empty() || (effect != "required" && effect != "forbidden") {
            continue;
        }
        let field = text(rule, "field");
        let trigger = text(rule, "when_field");
        if field == trigger || !kinds.contains_key(field) {
            continue;
        }
        match kinds.get(trigger) {
            Some(Kind::None) | None => continue,
            Some(_) => {}
        }
        let slot = *slots.entry((field, trigger)).or_insert_with(|| {
            pairs.push(Pair {
                field,
                trigger,
                exclusive: false,
                equals: Vec::new(),
                present: false,
            });
            pairs.len() - 1
        });
        let equals = rule.get("equals").and_then(Value::as_str);
        let pair = &mut pairs[slot];
        if effect == "forbidden" {
            if equals.is_some() {
                pair.exclusive = true;
            }
        } else if let Some(value) = equals {
            if !pair.equals.contains(&value) {
                pair.equals.push(value);
            }
        } else if text(rule, "is") == "present" {
            pair.present = true;
        }
    }

    let mut added: Vec<Value> = Vec::new();
    for pair in &pairs {
        if forbidden.contains(&(pair.trigger, pair.field)) || given_shown.contains(pair.field) {
            continue;
        }
        let trigger_kind = kinds.get(pair.trigger).copied().unwrap_or(Kind::None);
        let has_required = !pair.equals.is_empty() || pair.present;
        let conditions: Vec<Value> = match trigger_kind {
            Kind::Toggle => {
                if pair.exclusive {
                    vec![present()]
                } else if !pair.equals.is_empty() {
                    pair.equals
                        .iter()
                        .map(|value| json!({"equals": value}))
                        .collect()
                } else if pair.present {
                    vec![present()]
                } else {
                    Vec::new()
                }
            }
            Kind::List => {
                if pair.exclusive || has_required {
                    vec![present()]
                } else {
                    Vec::new()
                }
            }
            Kind::Tick => {
                if !pair.exclusive && has_required {
                    vec![present()]
                } else {
                    Vec::new()
                }
            }
            Kind::None => Vec::new(),
        };
        for condition in conditions {
            let Some(object) = condition.as_object() else {
                continue;
            };
            let exists = rules.iter().chain(added.iter()).any(|rule| {
                text(rule, "effect") == "shown"
                    && text(rule, "field") == pair.field
                    && text(rule, "when_field") == pair.trigger
                    && same_condition(rule, object)
            });
            if exists {
                continue;
            }
            if rules.len() + added.len() >= super::MAX_RULES {
                return added;
            }
            let mut rule = json!({
                "effect": "shown",
                "field": pair.field,
                "when_field": pair.trigger,
                "explain": "",
                "basis": "complement"
            });
            if let Some(target) = rule.as_object_mut() {
                target.extend(object.clone());
            }
            added.push(rule);
        }
    }
    added
}

/// Add `shown` rules (basis `complement`) for fields held back only by the
/// negative or partial rules a schema carries.
pub(super) fn gates(root: &mut Map<String, Value>) {
    let added = plan_gates(array_of(root, "fields"), array_of(root, "rules"));
    if added.is_empty() {
        return;
    }
    if let Some(rules) = root.get_mut("rules").and_then(Value::as_array_mut) {
        rules.extend(added);
    }
}

// ---------------------------------------------------------------------------
// B.3 Followers
// ---------------------------------------------------------------------------

/// The condition a label names for itself ("If you answered Yes to question 3 A").
#[derive(Default)]
struct Clause {
    text: String,
    answer: String,
    /// `(number, LETTER)` when the clause names exactly one lettered question.
    question: Option<(String, String)>,
}

fn clause_of(label: &str) -> Clause {
    let lowered = label
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    if let Some(found) = regex!(REFERENCE_CLAUSE).captures(&lowered) {
        let tail = found.get(2).map_or("", |tail| tail.as_str());
        let question = regex!(r"^questions? ?(\d{1,3}) ?([a-z])$")
            .captures(tail)
            .map(|single| (single[1].to_owned(), single[2].to_uppercase()));
        return Clause {
            text: found[0].to_owned(),
            answer: found.get(1).map_or("", |word| word.as_str()).to_owned(),
            question,
        };
    }
    if let Some(found) = regex!(GENERAL_CLAUSE).find(&lowered) {
        return Clause {
            text: found.as_str().to_owned(),
            answer: String::new(),
            question: None,
        };
    }
    Clause::default()
}

/// The reference of a field: its input `ref`, else the one its label carries.
fn effective_ref(field: &Value) -> String {
    let own = text(field, "ref");
    if own.is_empty() {
        infer::clean(text(field, "label"), false).r#ref
    } else {
        own.to_owned()
    }
}

/// The option of a select whose trimmed lower-cased text is `other`.
fn other_option(field: &Value) -> Option<String> {
    if control_kind(field) != "select" {
        return None;
    }
    field
        .get("control")?
        .get("values")?
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .find(|value| value.trim().to_lowercase() == "other")
        .map(str::to_owned)
}

/// A free-text "Other" field: named by its key or by its wording.
fn names_other(path: &str, label: &str) -> bool {
    let tokens: Vec<&str> = path.split('_').collect();
    let last = tokens.last().copied().unwrap_or("");
    let before = if tokens.len() >= 2 {
        tokens[tokens.len() - 2]
    } else {
        ""
    };
    last == "other" || before == "other" || regex!(OTHER_WORDING).is_match(label)
}

/// F6: `shown <text> when <list> equals "Other"` for the one list that has an
/// "Other" option and the longest shared key prefix.
fn other_option_rules(fields: &[Value], rules: &[Value], paths: &[&str]) -> Vec<Value> {
    let ruled: HashSet<&str> = rules.iter().map(|rule| text(rule, "field")).collect();
    let mut added = Vec::new();
    for (index, field) in fields.iter().enumerate() {
        if ruled.contains(paths[index])
            || !matches!(control_kind(field), "text" | "text_area")
            || !names_other(paths[index], text(field, "label"))
        {
            continue;
        }
        let mut best: Vec<(usize, String)> = Vec::new();
        let mut best_count = 0usize;
        for (other_index, other) in fields.iter().enumerate() {
            if other_index == index {
                continue;
            }
            let Some(option) = other_option(other) else {
                continue;
            };
            let shared = shared_tokens(paths[index], paths[other_index]);
            if shared == 0 {
                continue;
            }
            if shared > best_count {
                best_count = shared;
                best.clear();
            }
            if shared == best_count {
                best.push((other_index, option));
            }
        }
        if best.len() == 1 && rules.len() + added.len() < super::MAX_RULES {
            let (trigger, option) = best.remove(0);
            added.push(json!({
                "effect": "shown",
                "field": paths[index],
                "when_field": paths[trigger],
                "equals": option,
                "explain": "",
                "basis": "other_option"
            }));
        }
    }
    added
}

struct Context<'a> {
    paths: &'a [&'a str],
    groups: &'a [&'a str],
    kinds: &'a [Kind],
    clauses: &'a [Clause],
    reference: &'a [String],
    classes: &'a [Option<(infer::Family, String)>],
}

fn number_of(reference: &str) -> &str {
    reference.split(' ').next().unwrap_or("")
}

/// F1–F5: does `g` belong to the anchor `f` triggered by `t`?
fn joins(context: &Context, g: usize, f: usize, t: usize) -> bool {
    // F1: same compound.
    if context.classes[g].is_some()
        && context.classes[g] == context.classes[f]
        && context.groups[g] == context.groups[f]
    {
        return true;
    }
    let prefix = shared_prefix(context.paths[t], context.paths[f]);
    if prefix.is_empty() || !context.paths[g].starts_with(&prefix) {
        return false;
    }
    // F2: same wording.
    if !context.clauses[g].text.is_empty() && context.clauses[g].text == context.clauses[f].text {
        return true;
    }
    // F3: same question.
    if !context.reference[g].is_empty() && context.reference[g] == context.reference[f] {
        return true;
    }
    if context.kinds[t] != Kind::Toggle {
        return false;
    }
    // F4: sub-questions of a yes/no question.
    let trigger_ref = if context.reference[t].is_empty() {
        match (&context.clauses[f].question, context.clauses[f].answer.as_str()) {
            (Some((number, letter)), "yes" | "no") => format!("{number} {letter}"),
            _ => String::new(),
        }
    } else {
        context.reference[t].clone()
    };
    if trigger_ref.ends_with(" A")
        && number_of(&context.reference[g]) == number_of(&trigger_ref)
        && context.reference[g] != trigger_ref
    {
        return true;
    }
    // F5: indicator section.
    let last = context.paths[t]
        .rsplit('_')
        .next()
        .unwrap_or("")
        .to_lowercase();
    (last.ends_with("indicator") || last == "ind") && context.groups[g] == context.groups[f]
}

/// True when the explicit `follows` chain starting at `from` reaches `to`.
fn reaches(explicit: &HashMap<&str, &str>, from: &str, to: &str, limit: usize) -> bool {
    let mut current = from;
    for _ in 0..=limit {
        let Some(next) = explicit.get(current).copied() else {
            return false;
        };
        if next == to {
            return true;
        }
        current = next;
    }
    false
}

struct FollowPlan {
    rules: Vec<Value>,
    refs: Vec<(usize, String)>,
    follows: Vec<(usize, String)>,
}

fn plan_followers(fields: &[Value], rules: &[Value]) -> FollowPlan {
    let count = fields.len();
    let paths: Vec<&str> = fields.iter().map(|field| text(field, "path")).collect();
    let groups: Vec<&str> = fields.iter().map(|field| text(field, "group")).collect();
    let kinds: Vec<Kind> = fields.iter().map(kind_of).collect();
    let index_of: HashMap<&str, usize> = paths
        .iter()
        .enumerate()
        .map(|(index, path)| (*path, index))
        .collect();

    let added = other_option_rules(fields, rules, &paths);
    // F6 runs after follower inference: its generated dependencies must not
    // disqualify the enclosing section's followers, including on round trips.
    let combined: Vec<&Value> = rules
        .iter()
        .filter(|rule| text(rule, "basis") != "other_option")
        .collect();

    // Anchors: fields held back by a yes/no or list trigger.
    let mut anchors: Vec<(usize, usize)> = Vec::new();
    for (index, path) in paths.iter().enumerate() {
        let trigger = combined
            .iter()
            .copied()
            .filter(|rule| text(rule, "effect") == "shown" && text(rule, "field") == *path)
            .find_map(|rule| {
                index_of
                    .get(text(rule, "when_field"))
                    .copied()
                    .filter(|trigger| {
                        *trigger != index && matches!(kinds[*trigger], Kind::Toggle | Kind::List)
                    })
            });
        if let Some(trigger) = trigger {
            anchors.push((index, trigger));
        }
    }

    let clauses: Vec<Clause> = fields
        .iter()
        .map(|field| clause_of(text(field, "label")))
        .collect();
    let mut reference: Vec<String> = fields.iter().map(effective_ref).collect();

    // The question a follow-up names becomes the reference of its trigger.
    let mut refs: Vec<(usize, String)> = Vec::new();
    for (anchor, trigger) in &anchors {
        let Some((number, letter)) = &clauses[*anchor].question else {
            continue;
        };
        if !matches!(clauses[*anchor].answer.as_str(), "yes" | "no")
            || kinds[*trigger] != Kind::Toggle
            || !reference[*trigger].is_empty()
            || flag(&fields[*trigger], "verbatim")
        {
            continue;
        }
        let value = format!("{number} {letter}");
        reference[*trigger] = value.clone();
        refs.push((*trigger, value));
    }

    let classes: Vec<Option<(infer::Family, String)>> = fields
        .iter()
        .map(|field| {
            if infer::compound_eligible(field) {
                infer::classify(text(field, "path")).map(|class| (class.family, class.stem))
            } else {
                None
            }
        })
        .collect();
    let context = Context {
        paths: &paths,
        groups: &groups,
        kinds: &kinds,
        clauses: &clauses,
        reference: &reference,
        classes: &classes,
    };
    let ruled: HashSet<&str> = combined
        .iter()
        .copied()
        .flat_map(|rule| [text(rule, "field"), text(rule, "when_field")])
        .collect();
    let explicit: HashMap<&str, &str> = fields
        .iter()
        .filter(|field| !text(field, "follows").is_empty())
        .map(|field| (text(field, "path"), text(field, "follows")))
        .collect();

    let mut follows: Vec<(usize, String)> = Vec::new();
    for (g, field) in fields.iter().enumerate() {
        if field.get("follows").is_some()
            || ruled.contains(paths[g])
            || flag(field, "candidate")
            || is_choice_member(field)
        {
            continue;
        }
        for (anchor, trigger) in &anchors {
            if *anchor == g
                || *trigger == g
                || reaches(&explicit, paths[*anchor], paths[g], count)
            {
                continue;
            }
            if joins(&context, g, *anchor, *trigger) {
                follows.push((g, paths[*anchor].to_owned()));
                break;
            }
        }
    }
    drop(combined);
    drop(ruled);
    drop(explicit);
    FollowPlan {
        rules: added,
        refs,
        follows,
    }
}

/// Infer `follows`, "Other" option rules and trigger references; every field
/// ends with a `follows` member (`""` when none).
pub(super) fn followers(root: &mut Map<String, Value>) {
    let plan = plan_followers(array_of(root, "fields"), array_of(root, "rules"));
    if !plan.rules.is_empty() {
        if let Some(rules) = root.get_mut("rules").and_then(Value::as_array_mut) {
            rules.extend(plan.rules);
        }
    }
    let Some(fields) = root.get_mut("fields").and_then(Value::as_array_mut) else {
        return;
    };
    for (index, reference) in plan.refs {
        if let Some(object) = fields[index].as_object_mut() {
            object.insert("ref".to_owned(), Value::String(reference));
        }
    }
    for (index, target) in plan.follows {
        if let Some(object) = fields[index].as_object_mut() {
            object.insert("follows".to_owned(), Value::String(target));
        }
    }
    for field in fields.iter_mut() {
        if let Some(object) = field.as_object_mut() {
            if !object.contains_key("follows") {
                object.insert("follows".to_owned(), Value::String(String::new()));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// B.4 Columns
// ---------------------------------------------------------------------------

fn plan_columns(columns: &[Value]) -> Vec<(usize, Value)> {
    let mut plan = Vec::new();
    for (index, column) in columns.iter().enumerate() {
        if !column.get("when").map_or(true, Value::is_null)
            || !matches!(control_kind(column), "text" | "text_area")
            || !names_other(text(column, "key"), text(column, "label"))
        {
            continue;
        }
        let mut candidates: Vec<(usize, String, usize)> = Vec::new();
        for (other_index, other) in columns.iter().enumerate() {
            if other_index == index {
                continue;
            }
            if let Some(option) = other_option(other) {
                let shared = shared_tokens(text(column, "key"), text(other, "key"));
                candidates.push((other_index, option, shared));
            }
        }
        let chosen = match candidates.len() {
            0 => None,
            1 => candidates.pop(),
            _ => {
                let best = candidates.iter().map(|entry| entry.2).max().unwrap_or(0);
                if candidates.iter().filter(|entry| entry.2 == best).count() == 1 {
                    candidates.into_iter().find(|entry| entry.2 == best)
                } else {
                    None
                }
            }
        };
        if let Some((other_index, option, _)) = chosen {
            plan.push((
                index,
                json!({
                    "column": text(&columns[other_index], "key"),
                    "in": [option],
                    "required": false
                }),
            ));
        }
    }
    plan
}

/// Row conditions: a free-text "Other" column is asked only while the list
/// column beside it holds its "Other" option.
pub(super) fn columns(root: &mut Map<String, Value>) {
    let Some(fields) = root.get_mut("fields").and_then(Value::as_array_mut) else {
        return;
    };
    for field in fields.iter_mut() {
        if control_kind(field) != "rows" {
            continue;
        }
        let Some(columns) = field
            .get_mut("control")
            .and_then(|control| control.get_mut("columns"))
            .and_then(Value::as_array_mut)
        else {
            continue;
        };
        for (index, when) in plan_columns(columns) {
            if let Some(object) = columns[index].as_object_mut() {
                object.insert("when".to_owned(), when);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Prepared, INPUT_FORM_SCHEMA};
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

    fn checkbox(path: &str, label: &str, group: &str) -> Value {
        let mut item = field(path, label, group);
        item["control"] = json!({"kind": "checkbox", "values": ["on"]});
        item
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
            .expect("rule is an object")
            .extend(condition.as_object().expect("condition is an object").clone());
        value
    }

    fn prepare(value: Value) -> Prepared {
        Prepared::new(value).expect("test model is valid")
    }

    fn find<'a>(prepared: &'a Prepared, path: &str) -> &'a Value {
        prepared.as_value()["fields"]
            .as_array()
            .expect("fields are an array")
            .iter()
            .find(|field| field["path"] == path)
            .expect("field exists")
    }

    fn shown<'a>(prepared: &'a Prepared, field: &str) -> Vec<&'a Value> {
        prepared.as_value()["rules"]
            .as_array()
            .expect("rules are an array")
            .iter()
            .filter(|rule| rule["effect"] == "shown" && rule["field"] == field)
            .collect()
    }

    fn paths(prepared: &Prepared) -> Vec<&str> {
        prepared.as_value()["fields"]
            .as_array()
            .expect("fields are an array")
            .iter()
            .map(|field| field["path"].as_str().expect("path is a string"))
            .collect()
    }

    #[test]
    fn gates_follow_the_complement_table() {
        let mut m1 = yes_no("m1", "Mutual one", "g");
        m1["required"] = json!(true);
        let mut m2 = yes_no("m2", "Mutual two", "g");
        m2["required"] = json!(true);
        let fields = vec![
            yes_no("tg1", "Toggle one", "g"),
            field("d1", "Detail one", "g"),
            yes_no("tg2", "Toggle two", "g"),
            field("d2", "Detail two", "g"),
            yes_no("tg3", "Toggle three", "g"),
            field("d3", "Detail three", "g"),
            select("ls1", "List one", "g", &["A", "Other"]),
            field("d4", "Detail four", "g"),
            checkbox("tk1", "Tick one", "g"),
            field("d5", "Detail five", "g"),
            checkbox("tk2", "Tick two", "g"),
            field("d6", "Detail six", "g"),
            field("tx", "Text trigger", "g"),
            field("d7", "Detail seven", "g"),
            m1,
            m2,
            yes_no("tg4", "Toggle four", "g"),
            field("e1", "Explicit", "g"),
        ];
        let rules = vec![
            rule("forbidden", "d1", "tg1", json!({"equals": "false"})),
            rule("required", "d2", "tg2", json!({"equals": "true"})),
            rule("required", "d3", "tg3", json!({"is": "present"})),
            rule("required", "d4", "ls1", json!({"equals": "Other"})),
            rule("required", "d5", "tk1", json!({"is": "present"})),
            rule("required", "d6", "tk2", json!({"equals": "true"})),
            rule("required", "d7", "tx", json!({"equals": "x"})),
            rule("forbidden", "m1", "m2", json!({"equals": "false"})),
            rule("forbidden", "m2", "m1", json!({"equals": "false"})),
            rule("forbidden", "e1", "tg4", json!({"equals": "false"})),
            rule("shown", "e1", "tg4", json!({"equals": "true"})),
        ];
        let prepared = prepare(model(fields, vec![group("g", "G")], rules));

        let check = |path: &str, trigger: &str, key: &str, value: Value| {
            let rules = shown(&prepared, path);
            assert_eq!(rules.len(), 1, "{path}");
            assert_eq!(rules[0]["when_field"], json!(trigger), "{path}");
            assert_eq!(rules[0][key], value, "{path}");
            assert_eq!(rules[0]["basis"], json!("complement"), "{path}");
        };
        // Toggle with a forbidden-on-equals rule: asked once answered.
        check("d1", "tg1", "is", json!("present"));
        // Toggle with only a required-on-equals rule: asked on that value.
        check("d2", "tg2", "equals", json!("true"));
        // Toggle with only a presence rule: asked once answered.
        check("d3", "tg3", "is", json!("present"));
        // List trigger: asked once something is chosen.
        check("d4", "ls1", "is", json!("present"));
        // Tick trigger: asked once ticked.
        check("d5", "tk1", "is", json!("present"));
        check("d6", "tk2", "is", json!("present"));
        // A text trigger, a mutual forbidden pair, and a given shown rule add nothing.
        for path in ["d7", "m1", "m2"] {
            assert!(shown(&prepared, path).is_empty(), "{path}");
        }
        let explicit = shown(&prepared, "e1");
        assert_eq!(explicit.len(), 1);
        assert_eq!(explicit[0]["basis"], json!(""));
    }

    #[test]
    fn followers_join_by_compound_wording_question_subquestion_and_indicator() {
        let fields = vec![
            yes_no(
                "pd_alias_alias_indicator",
                "PersonalDetails AliasName AliasIndicator",
                "alias",
            ),
            field("pd_alias_alias_family_name", "Alias Family Name", "alias"),
            field("pd_alias_alias_given_name", "Alias Given Name", "alias"),
            yes_no("pm_pm_indicator", "Previous marriage indicator", "marriage"),
            field(
                "pm_pm_spouse_family_name",
                "Previous spouse family name",
                "marriage",
            ),
            field("pm_pm_spouse_birth", "Previous spouse birth", "marriage"),
            yes_no("us_card_held", "Do you hold a US card?", "us"),
            field(
                "us_card_number",
                "If you have a US card, give the number",
                "us",
            ),
            field(
                "us_card_expiry",
                "If you have a US card, give the expiry date",
                "us",
            ),
            yes_no("visa_q", "Visa question", "visa"),
            field("visa_details_country", "Question 5 B Country", "visa"),
            field("visa_details_note", "Question 5 B Note", "visa"),
            yes_no(
                "bg_custody_q_any",
                "Question 3 A Have you ever been refused?",
                "bg",
            ),
            field(
                "bg_custody_q_details",
                "Question 3 B If you answered Yes to question 3 A, please give details",
                "bg",
            ),
            field("bg_custody_q_date", "Question 3 C Date of refusal", "bg"),
        ];
        let rules = vec![
            rule(
                "forbidden",
                "pd_alias_alias_family_name",
                "pd_alias_alias_indicator",
                json!({"equals": "false"}),
            ),
            rule(
                "forbidden",
                "pm_pm_spouse_family_name",
                "pm_pm_indicator",
                json!({"equals": "false"}),
            ),
            rule(
                "forbidden",
                "us_card_number",
                "us_card_held",
                json!({"equals": "false"}),
            ),
            rule(
                "forbidden",
                "visa_details_country",
                "visa_q",
                json!({"equals": "false"}),
            ),
            rule(
                "forbidden",
                "bg_custody_q_details",
                "bg_custody_q_any",
                json!({"equals": "false"}),
            ),
        ];
        let prepared = prepare(model(
            fields,
            vec![
                group("alias", "Alias"),
                group("marriage", "Marriage"),
                group("us", "US card"),
                group("visa", "Visa"),
                group("bg", "Background"),
            ],
            rules,
        ));
        let follows = |path: &str| find(&prepared, path)["follows"].clone();
        // F1 same compound, F5 indicator section, F2 same wording, F3 same
        // question, F4 sub-question of a yes/no.
        assert_eq!(
            follows("pd_alias_alias_given_name"),
            json!("pd_alias_alias_family_name")
        );
        assert_eq!(
            follows("pm_pm_spouse_birth"),
            json!("pm_pm_spouse_family_name")
        );
        assert_eq!(follows("us_card_expiry"), json!("us_card_number"));
        assert_eq!(follows("visa_details_note"), json!("visa_details_country"));
        assert_eq!(follows("bg_custody_q_date"), json!("bg_custody_q_details"));
        // Triggers and ruled fields follow nothing.
        for path in [
            "pd_alias_alias_indicator",
            "pd_alias_alias_family_name",
            "pm_pm_indicator",
            "pm_pm_spouse_family_name",
            "us_card_held",
            "us_card_number",
            "visa_q",
            "visa_details_country",
            "bg_custody_q_any",
            "bg_custody_q_details",
        ] {
            assert_eq!(follows(path), json!(""), "{path}");
        }
    }

    #[test]
    fn followers_do_not_cross_prefix_or_take_ruled_fields() {
        let fields = vec![
            select("visit_paid_by", "Paid by", "visit", &["Self", "Other"]),
            field("visit_paid_by_other", "If other, please specify", "visit"),
            field("visit_funds_avail", "Question 3 A Funds available", "visit"),
            yes_no("q_c", "Question 2 C Do you work?", "q"),
            field("q_det", "Details", "q"),
            yes_no("q_a", "Question 2 A Born abroad?", "q"),
            yes_no("q_b", "Question 2 B Lives abroad?", "q"),
        ];
        let prepared = prepare(model(
            fields,
            vec![group("visit", "Visit"), group("q", "Questions")],
            vec![rule("forbidden", "q_det", "q_c", json!({"equals": "false"}))],
        ));
        for path in ["visit_funds_avail", "q_a", "q_b", "visit_paid_by_other", "q_det"] {
            assert_eq!(find(&prepared, path)["follows"], json!(""), "{path}");
        }
        let other = shown(&prepared, "visit_paid_by_other");
        assert_eq!(other.len(), 1);
        assert_eq!(other[0]["basis"], json!("other_option"));
    }

    #[test]
    fn other_option_trigger_still_follows_its_enclosing_section() {
        let prepared = prepare(model(
            vec![
                yes_no("prev_indicator", "Previous residence?", "prev"),
                field("prev_country", "Previous country", "prev"),
                select("prev_status", "Previous status", "prev", &["Visitor", "Other"]),
                field("prev_other", "Other details", "prev"),
            ],
            vec![group("prev", "Previous residence")],
            vec![rule("forbidden", "prev_country", "prev_indicator", json!({"equals": "false"}))],
        ));
        assert_eq!(find(&prepared, "prev_status")["follows"], "prev_country");
        assert_eq!(find(&prepared, "prev_other")["follows"], "prev_country");
        assert_eq!(shown(&prepared, "prev_other")[0]["when_field"], "prev_status");
        let again = prepare(prepared.as_value().clone());
        assert_eq!(again.as_value(), prepared.as_value());
    }

    #[test]
    fn trigger_ref_comes_from_follow_up_wording() {
        let prepared = prepare(model(
            vec![
                yes_no(
                    "pd_prev_cor_pcr_indicator",
                    "PersonalDetails PrevCOR PCRIndicator",
                    "pd",
                ),
                field(
                    "pd_prev_cor_pcr_country",
                    "If you replied Yes to question 8 A, give the country",
                    "pd",
                ),
            ],
            vec![group("pd", "Personal details")],
            vec![rule(
                "forbidden",
                "pd_prev_cor_pcr_country",
                "pd_prev_cor_pcr_indicator",
                json!({"equals": "false"}),
            )],
        ));
        assert_eq!(
            find(&prepared, "pd_prev_cor_pcr_indicator")["ref"],
            json!("8 A")
        );
        assert_eq!(find(&prepared, "pd_prev_cor_pcr_country")["ref"], json!(""));
    }

    #[test]
    fn other_option_adds_one_shown_rule_for_a_unique_list() {
        let prepared = prepare(model(
            vec![
                select("pay_by", "Paid by", "g", &["Self", "Parent", "Other"]),
                field("pay_by_other", "Other (please specify)", "g"),
                select("lang_pref", "Language", "g", &["English", "Other"]),
                select("misc_a", "Misc A", "g", &["x", "Other"]),
                select("misc_b", "Misc B", "g", &["y", "Other"]),
                field("misc_other", "Misc other", "g"),
            ],
            vec![group("g", "G")],
            vec![],
        ));
        let rules = shown(&prepared, "pay_by_other");
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0]["when_field"], json!("pay_by"));
        assert_eq!(rules[0]["equals"], json!("Other"));
        assert_eq!(rules[0]["basis"], json!("other_option"));
        assert!(shown(&prepared, "misc_other").is_empty());
        let all: Vec<&Value> = prepared.as_value()["rules"]
            .as_array()
            .expect("rules")
            .iter()
            .collect();
        assert_eq!(all.len(), 1);
        assert_eq!(find(&prepared, "pay_by_other")["parent"], json!("pay_by"));
    }

    #[test]
    fn follower_shares_parent_and_joins_compound() {
        let prepared = prepare(model(
            vec![
                yes_no("pd_alias_indicator", "Has an alias", "al"),
                field("pd_alias_family_name", "Alias family name", "al"),
                field("pd_alias_given_name", "Alias given name", "al"),
                field("zzz_note", "Note", "al"),
            ],
            vec![group("al", "Alias")],
            vec![rule(
                "forbidden",
                "pd_alias_family_name",
                "pd_alias_indicator",
                json!({"equals": "false"}),
            )],
        ));
        assert_eq!(
            paths(&prepared),
            [
                "pd_alias_indicator",
                "pd_alias_family_name",
                "pd_alias_given_name",
                "zzz_note"
            ]
        );
        let family = find(&prepared, "pd_alias_family_name");
        let given = find(&prepared, "pd_alias_given_name");
        assert_eq!(family["parent"], json!("pd_alias_indicator"));
        assert_eq!(given["parent"], json!("pd_alias_indicator"));
        assert_eq!(given["follows"], json!("pd_alias_family_name"));
        assert_eq!(family["follows"], json!(""));
        assert_eq!(family["compound"]["kind"], json!("parts"));
        assert_eq!(family["compound"]["key"], given["compound"]["key"]);
        assert_eq!(find(&prepared, "zzz_note")["parent"], Value::Null);
    }

    #[test]
    fn choices_explicit_shared_stem_and_whole_group() {
        let mut value = model(
            vec![
                yes_no("m_a", "Alpha", "m"),
                yes_no("m_b", "Beta", "m"),
                yes_no("t_x", "Type: A", "t"),
                yes_no("t_y", "Type: B", "t"),
                yes_no("yn_1", "Do you smoke: Yes", "yn"),
                yes_no("yn_2", "Do you smoke: No", "yn"),
                yes_no("s1", "Includes meals", "stmts"),
                yes_no("s2", "Includes lodging", "stmts"),
                yes_no("s3", "Includes travel", "stmts"),
                yes_no("q1", "Have you been refused?", "qs"),
                yes_no("q2", "Includes extras", "qs"),
            ],
            vec![
                group("m", "M"),
                group("t", "T"),
                group("yn", "YN"),
                group("stmts", "Statements"),
                group("qs", "Questions"),
            ],
            vec![],
        );
        value["choices"] = json!([{
            "legend": "Pick one",
            "paths": ["m_a", "m_b"],
            "exclusive": true,
            "required": true
        }]);
        let prepared = prepare(value);
        let choices = prepared.as_value()["choices"].as_array().expect("choices");
        assert_eq!(choices.len(), 4);
        assert_eq!(
            choices[0],
            json!({
                "legend": "Pick one",
                "paths": ["m_a", "m_b"],
                "exclusive": true,
                "required": true
            })
        );
        assert_eq!(choices[1]["legend"], json!("Type"));
        assert_eq!(choices[1]["exclusive"], json!(false));
        assert_eq!(choices[2]["legend"], json!("Do you smoke"));
        assert_eq!(choices[2]["exclusive"], json!(true));
        assert_eq!(choices[3]["legend"], json!("Statements"));
        assert_eq!(choices[3]["exclusive"], json!(false));
        assert_eq!(choices[3]["paths"], json!(["s1", "s2", "s3"]));

        let compound = |path: &str| find(&prepared, path)["compound"].clone();
        assert_eq!(compound("m_a")["key"], json!("m::choice:1"));
        assert_eq!(compound("m_a")["required"], json!(true));
        assert_eq!(compound("m_b")["part"], json!("Beta"));
        assert_eq!(compound("t_x")["part"], json!("A"));
        assert_eq!(compound("t_y")["kind"], json!("choice"));
        assert_eq!(compound("yn_1")["part"], json!("Yes"));
        assert_eq!(compound("yn_2")["part"], json!("No"));
        assert_eq!(compound("s2")["part"], json!("Includes lodging"));
        assert_eq!(compound("s3")["legend"], json!("Statements"));
        // A group holding a question is not a set of options.
        assert_eq!(compound("q1"), Value::Null);
        assert_eq!(compound("q2"), Value::Null);
    }
}
