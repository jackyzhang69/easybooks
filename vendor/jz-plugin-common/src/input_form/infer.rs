//! Deterministic, pure inference over a validated `jz.input_form.v1` model.
//!
//! The pipeline (see `Prepared::new`) calls, in order: the relationship passes
//! of `relate`, [`apply_mode`] (before ordering), then [`labels`],
//! [`compounds`], [`autocomplete`], and [`steps`] (after ordering). Nothing here
//! reads outside the model and nothing fails: the model was validated before
//! these functions run.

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

const STEP_LIMIT: usize = 20;
const STEP_THRESHOLD: usize = 30;
const ROWS_COUNT_CAP: usize = 10;

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

fn flag(value: &Value, key: &str) -> bool {
    value.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn kind(value: &Value) -> &str {
    value
        .get("control")
        .and_then(|control| control.get("kind"))
        .and_then(Value::as_str)
        .unwrap_or("")
}

pub(super) fn capitalise(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

// ---------------------------------------------------------------------------
// B.1 Labels
// ---------------------------------------------------------------------------

/// Result of cleaning one label.
pub(super) struct Cleaned {
    pub(super) display: String,
    pub(super) r#ref: String,
    pub(super) help_extra: String,
}

/// Clean a source label into a display text, a reference chip and extra help.
///
/// `_is_date` is kept for source compatibility: date-format phrases are removed
/// from every label, whatever its control.
pub(super) fn clean(text: &str, _is_date: bool) -> Cleaned {
    let original = text.trim();

    // 1. Reference prefix, then a leading `Row <n> ` (the group carries the row).
    let (mut work, reference) = strip_reference(original);
    if let Some(found) = regex!(r"^(?i:row)\s+\d{1,3}\s+").find(&work) {
        let rest = work[found.end()..].trim().to_owned();
        if rest.chars().count() >= 2 {
            work = rest;
        }
    }

    // 2. Trailing `(required)`, trailing dot after a quote, surrounding quotes.
    work = regex!(r"(?i)\s*\(required\)\.?\s*$")
        .replace(&work, "")
        .trim()
        .to_owned();
    work = strip_quotes(work);

    // 3. Date format hints, whatever the control.
    work = regex!(r"(?i)\s*\(YYYY-MM-DD\)")
        .replace_all(&work, "")
        .into_owned();
    work = regex!(r"(?i)\s+in\s+(?:DD|MM|YYYY)\s+format")
        .replace_all(&work, "")
        .into_owned();
    work = regex!(r"(?i)\s+in\s+YYYY-MM-DD(?:\s+format)?")
        .replace_all(&work, "")
        .into_owned();

    // 4. Placeholders and whitespace.
    work = work.replace("{applicant}", "the applicant");
    work = work.split_whitespace().collect::<Vec<_>>().join(" ");
    work = work.replace(" ,", ",");

    // 5. Key-like text.
    if let Some(humanised) = humanise_labelish(&work) {
        work = humanised;
    }

    // 6. Sentence cut: a short question and extra help.
    let mut help_extra = String::new();
    if let Some((display, rest)) = split_sentence(&work) {
        help_extra = rest;
        work = display;
    }

    // 7. Trailing dot, capital first letter.
    if let Some(stripped) = work.strip_suffix('.') {
        work = stripped.to_owned();
    }
    let display = capitalise(work.trim());
    if display.is_empty() {
        return Cleaned {
            display: original.to_owned(),
            r#ref: String::new(),
            help_extra: String::new(),
        };
    }
    Cleaned {
        display,
        r#ref: reference,
        help_extra,
    }
}

/// Remove a leading reference (`Question 3 C`, `a)`, `3b.`) and return the
/// remainder with its reference. Skipped when under 2 characters would remain.
fn strip_reference(text: &str) -> (String, String) {
    let found: Option<(String, usize)> = if let Some(found) = question_prefix(text) {
        Some(found)
    } else if let Some(captures) = regex!(r"^([a-z])\)\s+").captures(text) {
        Some((
            captures[1].to_owned(),
            captures.get(0).map_or(0, |whole| whole.end()),
        ))
    } else if let Some(captures) = regex!(r"^(\d{1,3})([a-z])?[.)]\s+").captures(text) {
        let reference = format!(
            "{}{}",
            &captures[1],
            captures.get(2).map_or("", |letter| letter.as_str())
        );
        Some((reference, captures.get(0).map_or(0, |whole| whole.end())))
    } else {
        None
    };
    match found {
        Some((reference, end)) => {
            let rest = text[end..]
                .trim_start_matches(|ch: char| {
                    matches!(ch, ':' | ';' | ',' | '.' | '-') || ch.is_whitespace()
                })
                .trim();
            if rest.chars().count() >= 2 {
                (rest.to_owned(), reference)
            } else {
                (text.to_owned(), String::new())
            }
        }
        None => (text.to_owned(), String::new()),
    }
}

/// `[<Section> Section ]Question <n>[ <L>]`. A lower-case letter is part of the
/// reference only when followed by `.`, `:` or `)`; an upper-case letter only
/// when followed by one of those, by whitespace and an upper-case letter, or by
/// the end of the text. Returns the reference and the offset after the prefix.
fn question_prefix(text: &str) -> Option<(String, usize)> {
    let head =
        regex!(r"^(?:[A-Z][A-Za-z /&-]{0,60}? Section )?Question\s+(\d{1,3})").captures(text)?;
    let number = head[1].to_owned();
    let number_end = head.get(0)?.end();
    let rest = &text[number_end..];
    let trimmed = rest.trim_start();
    let gap = rest.len() - trimmed.len();
    let mut chars = trimmed.chars();
    if let Some(letter) = chars.next().filter(char::is_ascii_alphabetic) {
        let tail = chars.as_str();
        let after = tail.trim_start();
        let next = after.chars().next();
        let punctuated = matches!(next, Some('.' | ':' | ')'));
        let accepted = if tail.starts_with(|ch: char| ch.is_alphanumeric()) {
            false
        } else if letter.is_ascii_lowercase() {
            punctuated
        } else {
            punctuated
                || next.is_none()
                || (after.len() < tail.len() && next.is_some_and(char::is_uppercase))
        };
        if accepted {
            let letter_end = number_end + gap + letter.len_utf8();
            return Some((
                format!("{number} {}", letter.to_ascii_uppercase()),
                skip_punctuation(text, letter_end),
            ));
        }
    }
    if rest.starts_with(|ch: char| ch.is_alphanumeric()) {
        return None;
    }
    Some((number, skip_punctuation(text, number_end)))
}

/// Offset after optional whitespace and one `.`, `:` or `)` at `at`.
fn skip_punctuation(text: &str, at: usize) -> usize {
    let tail = &text[at..];
    let trimmed = tail.trim_start();
    if matches!(trimmed.chars().next(), Some('.' | ':' | ')')) {
        at + (tail.len() - trimmed.len()) + 1
    } else {
        at
    }
}

fn strip_quotes(mut work: String) -> String {
    if work.ends_with("\".") || work.ends_with("\u{201d}.") {
        work.pop();
    }
    let chars: Vec<char> = work.chars().collect();
    if chars.len() >= 2 {
        let first = chars[0];
        let last = chars[chars.len() - 1];
        if (first == '"' && last == '"') || (first == '\u{201c}' && last == '\u{201d}') {
            work = chars[1..chars.len() - 1]
                .iter()
                .collect::<String>()
                .trim()
                .to_owned();
        }
    }
    work
}

/// Lower→Upper (`aB`) or acronym→Word (`ABc`) boundary inside one word.
fn has_internal_boundary(word: &str) -> bool {
    let chars: Vec<char> = word.chars().collect();
    (1..chars.len()).any(|index| is_boundary(&chars, index))
}

fn is_boundary(chars: &[char], index: usize) -> bool {
    let current = chars[index];
    let previous = chars[index - 1];
    (current.is_uppercase() && previous.is_lowercase())
        || (current.is_uppercase()
            && previous.is_uppercase()
            && chars.get(index + 1).is_some_and(|next| next.is_lowercase()))
}

/// Humanise key-like labels. One word: key-like when it contains `_` or an
/// internal boundary. Two or more words that are all plain tokens with at least
/// one internal boundary: only the last word is humanised (the leading words are
/// source context).
fn humanise_labelish(work: &str) -> Option<String> {
    let words: Vec<&str> = work.split(' ').collect();
    if words.len() == 1 {
        let word = words[0];
        if !word.is_empty() && (word.contains('_') || has_internal_boundary(word)) {
            return Some(humanise_key(word));
        }
        return None;
    }
    let tokens_only = words
        .iter()
        .all(|word| !word.is_empty() && word.chars().all(char::is_alphanumeric));
    if tokens_only && words.iter().any(|word| has_internal_boundary(word)) {
        return Some(humanise_key(words[words.len() - 1]));
    }
    None
}

/// Split on `_` and boundaries, lower-case every token except acronyms (2+
/// capitals), capitalise the first letter.
fn humanise_key(word: &str) -> String {
    let mut tokens: Vec<String> = Vec::new();
    for segment in word.split('_').filter(|segment| !segment.is_empty()) {
        let chars: Vec<char> = segment.chars().collect();
        let mut start = 0;
        for index in 1..chars.len() {
            if is_boundary(&chars, index) {
                tokens.push(chars[start..index].iter().collect());
                start = index;
            }
        }
        tokens.push(chars[start..].iter().collect());
    }
    let words: Vec<String> = tokens
        .into_iter()
        .map(|token| {
            if token.chars().count() >= 2 && token.chars().all(char::is_uppercase) {
                token
            } else {
                token.to_lowercase()
            }
        })
        .collect();
    capitalise(&words.join(" "))
}

/// Cut at the first `. ` followed by an upper-case letter whose prefix
/// (including the dot) has 3-90 characters and whose last word has at least 3
/// letters; for texts over 90 characters also at `? ` with a 12-90 character
/// prefix. The prefix is the display, the rest is extra help.
fn split_sentence(work: &str) -> Option<(String, String)> {
    let long = work.chars().count() > 90;
    for (index, ch) in work.char_indices() {
        if ch != '.' && !(long && ch == '?') {
            continue;
        }
        let rest = &work[index + 1..];
        let mut after = rest.chars();
        if after.next() != Some(' ') {
            continue;
        }
        if !after.next().is_some_and(char::is_uppercase) {
            continue;
        }
        let prefix = &work[..=index];
        let length = prefix.chars().count();
        let minimum = if ch == '?' { 12 } else { 3 };
        if !(minimum..=90).contains(&length) {
            continue;
        }
        if ch == '.' {
            let word = prefix[..index]
                .rsplit(|c: char| c.is_whitespace())
                .next()
                .unwrap_or("");
            if word.chars().filter(|c| c.is_alphabetic()).count() < 3 {
                continue;
            }
        }
        let display = prefix.strip_suffix('.').unwrap_or(prefix).to_owned();
        return Some((display, rest.trim().to_owned()));
    }
    None
}

fn group_name_map(root: &Map<String, Value>) -> HashMap<String, String> {
    root.get("groups")
        .and_then(Value::as_array)
        .map(|groups| {
            groups
                .iter()
                .map(|group| {
                    (
                        text(group, "key").to_owned(),
                        text(group, "name").to_owned(),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The words of `text` after a case-insensitive leading copy of `prefix`
/// (whole words), or `None` when `text` does not start with it.
fn strip_leading_words(text: &str, prefix: &str) -> Option<String> {
    let prefix_words: Vec<String> = prefix.split_whitespace().map(str::to_lowercase).collect();
    if prefix_words.is_empty() {
        return None;
    }
    let words: Vec<&str> = text.split_whitespace().collect();
    if words.len() < prefix_words.len()
        || !words
            .iter()
            .zip(&prefix_words)
            .all(|(word, expected)| word.to_lowercase() == *expected)
    {
        return None;
    }
    Some(words[prefix_words.len()..].join(" "))
}

/// A display that starts with its group's name followed by at least 2 more
/// characters loses that prefix.
fn strip_group_name(object: &mut Map<String, Value>, group_names: &HashMap<String, String>) {
    if object
        .get("verbatim")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return;
    }
    let group = object.get("group").and_then(Value::as_str).unwrap_or("");
    let Some(name) = group_names.get(group).filter(|name| !name.is_empty()) else {
        return;
    };
    let display = object.get("display").and_then(Value::as_str).unwrap_or("");
    if let Some(rest) = strip_leading_words(display, name).filter(|rest| rest.chars().count() >= 2)
    {
        object.insert("display".to_owned(), Value::String(capitalise(&rest)));
    }
}

/// Rewrite `display`, `ref` and `help` of every non-verbatim field and column.
pub(super) fn labels(root: &mut Map<String, Value>) {
    let group_names = group_name_map(root);
    let Some(fields) = root.get_mut("fields").and_then(Value::as_array_mut) else {
        return;
    };
    for field in fields.iter_mut() {
        let Some(object) = field.as_object_mut() else {
            continue;
        };
        clean_into(object, "display");
        strip_group_name(object, &group_names);
        if kind_of(object) == "rows" {
            let display = object
                .get("display")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            if let Some(control) = object.get_mut("control").and_then(Value::as_object_mut) {
                if control.get("item").and_then(Value::as_str) == Some("") {
                    control.insert("item".to_owned(), Value::String(row_noun(&display)));
                }
                if let Some(columns) = control.get_mut("columns").and_then(Value::as_array_mut) {
                    for column in columns.iter_mut() {
                        if let Some(column) = column.as_object_mut() {
                            clean_into(column, "label");
                        }
                    }
                }
            }
        }
    }
}

fn kind_of(object: &Map<String, Value>) -> &str {
    object
        .get("control")
        .and_then(|control| control.get("kind"))
        .and_then(Value::as_str)
        .unwrap_or("")
}

/// Default `control.item`: the field display (cut at a word boundary so the
/// result stays within 60 characters) followed by ` entry`.
fn row_noun(display: &str) -> String {
    const SUFFIX: &str = " entry";
    let room = 60 - SUFFIX.len();
    let base = if display.chars().count() <= room {
        display.to_owned()
    } else {
        let cut: String = display.chars().take(room).collect();
        match cut.rfind(' ') {
            Some(space) if space > 0 => cut[..space].to_owned(),
            _ => cut,
        }
    };
    format!("{base}{SUFFIX}")
}

/// Clean `source_key` into `display`/`ref`/`help` of a field or column object.
fn clean_into(object: &mut Map<String, Value>, source_key: &str) {
    let source = object
        .get(source_key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let verbatim = object
        .get("verbatim")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let ref_empty = object
        .get("ref")
        .and_then(Value::as_str)
        .map_or(true, str::is_empty);
    if verbatim {
        object.insert("display".to_owned(), Value::String(source));
        if !object.contains_key("ref") {
            object.insert("ref".to_owned(), Value::String(String::new()));
        }
        return;
    }
    let is_date = kind_of(object) == "date";
    let cleaned = clean(&source, is_date);
    object.insert("display".to_owned(), Value::String(cleaned.display));
    if ref_empty {
        object.insert("ref".to_owned(), Value::String(cleaned.r#ref));
    }
    if !cleaned.help_extra.is_empty() {
        let help = object
            .get("help")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let merged = if help.is_empty() {
            cleaned.help_extra
        } else if help.contains(&cleaned.help_extra) {
            help
        } else {
            format!("{} {}", cleaned.help_extra, help)
        };
        object.insert("help".to_owned(), Value::String(merged));
    }
}

// ---------------------------------------------------------------------------
// B.2 Compounds
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(super) enum Family {
    Date,
    Phone,
    Address,
    Name,
}

struct Phrase {
    family: Family,
    phrase: &'static str,
    rank: u8,
    label: &'static str,
}

const fn phrase(family: Family, phrase: &'static str, rank: u8, label: &'static str) -> Phrase {
    Phrase {
        family,
        phrase,
        rank,
        label,
    }
}

const PHRASES: &[Phrase] = &[
    phrase(Family::Date, "day", 0, "Day"),
    phrase(Family::Date, "dd", 0, "Day"),
    phrase(Family::Date, "month", 1, "Month"),
    phrase(Family::Date, "mm", 1, "Month"),
    phrase(Family::Date, "year", 2, "Year"),
    phrase(Family::Date, "yyyy", 2, "Year"),
    phrase(Family::Date, "dobday", 0, "Day"),
    phrase(Family::Date, "dobmonth", 1, "Month"),
    phrase(Family::Date, "dobyear", 2, "Year"),
    phrase(Family::Phone, "type", 0, "Phone type"),
    phrase(Family::Phone, "country_code", 1, "Country code"),
    phrase(Family::Phone, "area_code", 2, "Area code"),
    phrase(Family::Phone, "first_three", 3, "Exchange"),
    phrase(Family::Phone, "last_four", 4, "Last four"),
    phrase(Family::Phone, "actual_number", 5, "Number"),
    phrase(Family::Phone, "intl_number", 5, "Number"),
    phrase(Family::Phone, "number", 5, "Number"),
    phrase(Family::Phone, "ext", 6, "Extension"),
    phrase(Family::Phone, "extension", 6, "Extension"),
    phrase(Family::Address, "apt_unit", 0, "Apt/unit"),
    phrase(Family::Address, "unit", 0, "Apt/unit"),
    phrase(Family::Address, "street_num", 1, "Street number"),
    phrase(Family::Address, "street_number", 1, "Street number"),
    phrase(Family::Address, "streetname", 2, "Street name"),
    phrase(Family::Address, "street_name", 2, "Street name"),
    phrase(Family::Address, "street", 2, "Street name"),
    phrase(Family::Address, "pobox", 3, "PO box"),
    phrase(Family::Address, "po_box", 3, "PO box"),
    phrase(Family::Address, "city", 4, "City/town"),
    phrase(Family::Address, "city_town", 4, "City/town"),
    phrase(Family::Address, "district", 5, "District"),
    phrase(Family::Address, "prov", 6, "Province/state"),
    phrase(Family::Address, "province", 6, "Province/state"),
    phrase(Family::Address, "state", 6, "Province/state"),
    phrase(Family::Address, "prov_state", 6, "Province/state"),
    phrase(Family::Address, "postal_code", 7, "Postal code"),
    phrase(Family::Address, "zip", 7, "Postal code"),
    phrase(Family::Address, "country", 8, "Country"),
    phrase(Family::Name, "family_name", 0, "Family name"),
    phrase(Family::Name, "last_name", 0, "Family name"),
    phrase(Family::Name, "surname", 0, "Family name"),
    phrase(Family::Name, "given_name", 1, "Given name(s)"),
    phrase(Family::Name, "given_names", 1, "Given name(s)"),
    phrase(Family::Name, "first_name", 1, "Given name(s)"),
    phrase(Family::Name, "middle_name", 2, "Middle name"),
];

const PHONE_WORDS: &[&str] = &["phone", "tel", "telephone", "fax", "mobile", "cell"];
const STOP_WORDS: &[&str] = &["of", "the", "a", "an", "and", "or", "in", "for", "to"];

pub(super) struct Classified {
    pub(super) family: Family,
    phrase: &'static str,
    rank: u8,
    label: &'static str,
    /// Lower-case path without the family phrase, `_` / `.` trimmed.
    pub(super) stem: String,
}

/// Classify a path by the key after the last `.` / `]` (longest phrase wins).
pub(super) fn classify(path: &str) -> Option<Classified> {
    let lower = path.to_lowercase();
    let split = lower
        .rfind(|ch: char| ch == '.' || ch == ']')
        .map_or(0, |index| index + 1);
    let (prefix, key) = lower.split_at(split);
    let words: Vec<&str> = key.split('_').filter(|word| !word.is_empty()).collect();

    let mut best: Option<(usize, usize, &Phrase, String)> = None;
    for entry in PHRASES {
        let phrase_words: Vec<&str> = entry.phrase.split('_').collect();
        if words.len() < phrase_words.len() || !words.ends_with(&phrase_words) {
            continue;
        }
        let stem_words = &words[..words.len() - phrase_words.len()];
        let stem = format!("{prefix}{}", stem_words.join("_"))
            .trim_matches(|ch: char| ch == '_' || ch == '.')
            .to_owned();
        if entry.family == Family::Phone && !PHONE_WORDS.iter().any(|word| stem.contains(word)) {
            continue;
        }
        let score = (phrase_words.len(), entry.phrase.len());
        if best.as_ref().map_or(true, |(words_len, phrase_len, _, _)| {
            score > (*words_len, *phrase_len)
        }) {
            best = Some((score.0, score.1, entry, stem));
        }
    }
    best.map(|(_, _, entry, stem)| Classified {
        family: entry.family,
        phrase: entry.phrase,
        rank: entry.rank,
        label: entry.label,
        stem,
    })
}

fn family_default(family: Family) -> &'static str {
    match family {
        Family::Date => "Date",
        Family::Phone => "Telephone number",
        Family::Address => "Address",
        Family::Name => "Name",
    }
}

pub(super) fn compound_eligible(item: &Value) -> bool {
    !flag(item, "standalone") && !matches!(kind(item), "rows" | "checkbox")
}

fn parent_of(item: &Value) -> &str {
    text(item, "parent")
}

fn group_of(item: &Value) -> &str {
    text(item, "group")
}

/// The longest leading-word prefix (at least 2 words once trailing punctuation
/// and function words are removed) shared by at least 2 members and by at least
/// half of them. Case-insensitive; returns the first sharing member's spelling.
fn shared_leading_words(displays: &[&str]) -> Option<String> {
    let words: Vec<Vec<&str>> = displays
        .iter()
        .map(|display| display.split_whitespace().collect())
        .collect();
    let total = words.len();
    let longest = words.iter().map(Vec::len).max().unwrap_or(0);
    for length in (2..=longest).rev() {
        let mut counts: Vec<(Vec<String>, usize, usize)> = Vec::new();
        for (member, list) in words.iter().enumerate() {
            if list.len() < length {
                continue;
            }
            let key: Vec<String> = list[..length]
                .iter()
                .map(|word| word.to_lowercase())
                .collect();
            match counts.iter_mut().find(|entry| entry.0 == key) {
                Some(entry) => entry.1 += 1,
                None => counts.push((key, 1, member)),
            }
        }
        for (_, count, member) in &counts {
            if *count >= 2 && *count * 2 >= total {
                if let Some(prefix) = trim_function_words(&words[*member][..length]) {
                    return Some(prefix);
                }
            }
        }
    }
    None
}

/// Remove trailing punctuation and function words; at least 2 words must remain.
fn trim_function_words(words: &[&str]) -> Option<String> {
    let mut words: Vec<String> = words.iter().map(|word| (*word).to_owned()).collect();
    loop {
        let Some(last) = words.last() else {
            break;
        };
        let trimmed = last
            .trim_end_matches(|ch: char| !ch.is_alphanumeric())
            .to_owned();
        if trimmed.is_empty() || STOP_WORDS.contains(&trimmed.to_lowercase().as_str()) {
            words.pop();
        } else {
            let slot = words.len() - 1;
            words[slot] = trimmed;
            break;
        }
    }
    (words.len() >= 2).then(|| words.join(" "))
}

pub(super) fn humanise_stem(stem: &str) -> String {
    let spaced: String = stem
        .chars()
        .map(|ch| {
            if matches!(ch, '_' | '.' | '[' | ']') {
                ' '
            } else {
                ch
            }
        })
        .collect();
    capitalise(&spaced.split_whitespace().collect::<Vec<_>>().join(" "))
}

/// Remove the group key from the stem when it is a word-aligned prefix.
fn strip_group_prefix<'a>(stem: &'a str, group_key: &str) -> &'a str {
    let key = group_key.to_lowercase();
    if key.is_empty() || !stem.starts_with(&key) {
        return stem;
    }
    let rest = &stem[key.len()..];
    if rest.is_empty() {
        return rest;
    }
    match rest.strip_prefix(|ch: char| ch == '_' || ch == '.') {
        Some(rest) => rest,
        None => stem,
    }
}

/// Text left after removing a leading copy of the group name (text unchanged
/// when it does not start with it; may be short or empty when it is the name).
fn without_group_name(text: &str, group_name: &str) -> String {
    match strip_leading_words(text, group_name) {
        Some(rest) => capitalise(
            rest.trim_start_matches(|ch: char| !ch.is_alphanumeric())
                .trim(),
        ),
        None => text.to_owned(),
    }
}

fn legend_for(
    members: &[&Value],
    family: Family,
    stem: Option<&str>,
    group_key: &str,
    group_name: &str,
    first_path: &str,
) -> String {
    if let Some(legend) = members
        .iter()
        .map(|member| text(member, "legend"))
        .find(|legend| !legend.is_empty())
    {
        return legend.to_owned();
    }
    let displays: Vec<&str> = members
        .iter()
        .map(|member| text(member, "display"))
        .collect();
    if let Some(shared) = shared_leading_words(&displays) {
        let stripped = without_group_name(&shared, group_name);
        return if stripped.chars().count() >= 2 {
            stripped
        } else {
            family_default(family).to_owned()
        };
    }
    if let Some(stem) = stem {
        let key = group_key.to_lowercase();
        let prefixed = !key.is_empty() && first_path.to_lowercase().starts_with(&key);
        let remainder = if prefixed {
            strip_group_prefix(stem, group_key)
        } else {
            stem
        };
        let humanised = without_group_name(&humanise_stem(remainder), group_name);
        if humanised.chars().count() >= 2 {
            if family == Family::Address && !humanised.to_lowercase().contains("address") {
                return format!("{humanised} address");
            }
            return humanised;
        }
    }
    family_default(family).to_owned()
}

fn words_of(text: &str) -> Vec<String> {
    text.split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// True when the display carries words beyond the legend and the part's
/// vocabulary label (function words and abbreviations of known words are free).
fn adds_words(display: &str, legend: &str, vocabulary: &str) -> bool {
    let mut known = words_of(legend);
    known.extend(words_of(vocabulary));
    words_of(display).iter().any(|word| {
        !STOP_WORDS.contains(&word.as_str())
            && !known.iter().any(|other| {
                other == word
                    || (word.len() >= 3 && other.starts_with(word.as_str()))
                    || (other.len() >= 3 && word.starts_with(other.as_str()))
            })
    })
}

/// Plan for moving compound members; positions refer to the pre-move order.
struct Plan {
    block_of: Vec<Option<usize>>,
    blocks: Vec<Vec<usize>>,
    end: Vec<usize>,
}

fn emit(
    range: std::ops::Range<usize>,
    plan: &Plan,
    consumed: &mut [bool],
    emitted: &mut [bool],
    order: &mut Vec<usize>,
) {
    for index in range {
        if consumed[index] {
            continue;
        }
        match plan.block_of[index] {
            Some(block) if !emitted[block] => {
                emitted[block] = true;
                for member in &plan.blocks[block] {
                    consumed[*member] = true;
                    order.push(*member);
                }
                for member in &plan.blocks[block] {
                    emit(
                        *member + 1..plan.end[*member],
                        plan,
                        consumed,
                        emitted,
                        order,
                    );
                }
            }
            Some(_) => {}
            None => {
                consumed[index] = true;
                order.push(index);
            }
        }
    }
}

fn compound_value(key: &str, legend: &str, part: &str) -> Value {
    json!({
        "key": key,
        "legend": legend,
        "part": part,
        "kind": "parts",
        "exclusive": false,
        "required": false
    })
}

/// Key of the option group (`kind: "choice"`) a field or column belongs to.
fn choice_key(item: &Value) -> Option<&str> {
    let compound = item.get("compound")?;
    if text(compound, "kind") == "choice" {
        Some(text(compound, "key"))
    } else {
        None
    }
}

/// Option groups in `items`: each key with its member positions in item order.
fn choice_blocks(items: &[Value]) -> Vec<(String, Vec<usize>)> {
    let mut blocks: Vec<(String, Vec<usize>)> = Vec::new();
    for (index, item) in items.iter().enumerate() {
        let Some(key) = choice_key(item) else {
            continue;
        };
        match blocks.iter_mut().find(|entry| entry.0 == key) {
            Some((_, members)) => members.push(index),
            None => blocks.push((key.to_owned(), vec![index])),
        }
    }
    blocks
}

/// Detect compounds in `items` (fields keyed by `path`, or columns keyed by
/// `key`), move members to be contiguous, and record `compound` on each.
fn compounds_in(items: &mut Vec<Value>, path_key: &str, group_names: &HashMap<String, String>) {
    let count = items.len();
    if count < 2 {
        return;
    }

    // Key-based families.
    let classes: Vec<Option<Classified>> = items
        .iter()
        .map(|item| {
            if compound_eligible(item) && choice_key(item).is_none() {
                classify(text(item, path_key))
            } else {
                None
            }
        })
        .collect();
    let mut bucket_index: HashMap<(String, Family, String, String), usize> = HashMap::new();
    let mut buckets: Vec<Vec<usize>> = Vec::new();
    for (index, class) in classes.iter().enumerate() {
        let Some(class) = class else {
            continue;
        };
        let key = (
            group_of(&items[index]).to_owned(),
            class.family,
            class.stem.clone(),
            parent_of(&items[index]).to_owned(),
        );
        let slot = *bucket_index.entry(key).or_insert_with(|| {
            buckets.push(Vec::new());
            buckets.len() - 1
        });
        buckets[slot].push(index);
    }

    let mut used_keys: HashSet<String> = HashSet::new();
    let mut blocks: Vec<Vec<usize>> = Vec::new();
    let mut block_of: Vec<Option<usize>> = vec![None; count];
    // Option groups are already marked; their members only need to be contiguous.
    for (key, members) in choice_blocks(items) {
        used_keys.insert(key);
        let block = blocks.len();
        for index in &members {
            block_of[*index] = Some(block);
        }
        blocks.push(members);
    }
    let mut assignments: Vec<(usize, Value)> = Vec::new();
    let mut help_updates: Vec<(usize, String)> = Vec::new();
    for members in buckets.into_iter().filter(|members| members.len() >= 2) {
        let first_class = classes[members[0]]
            .as_ref()
            .expect("bucket members are classified");
        let family = first_class.family;
        let stem = first_class.stem.clone();
        let mut canonical = members.clone();
        if family != Family::Date {
            canonical.sort_by_key(|index| classes[*index].as_ref().map_or(0, |class| class.rank));
        }
        let member_values: Vec<&Value> = canonical.iter().map(|index| &items[*index]).collect();
        let group_key = group_of(member_values[0]).to_owned();
        let group_name = group_names.get(&group_key).map_or("", String::as_str);
        let legend = legend_for(
            &member_values,
            family,
            Some(stem.as_str()),
            &group_key,
            group_name,
            text(member_values[0], path_key),
        );
        let mut key = format!("{group_key}::{stem}");
        let mut suffix = 2;
        while !used_keys.insert(key.clone()) {
            key = format!("{group_key}::{stem}~{suffix}");
            suffix += 1;
        }
        let block = blocks.len();
        for index in &canonical {
            let class = classes[*index]
                .as_ref()
                .expect("bucket members are classified");
            // The part is always the vocabulary label; the member's own display
            // survives as help only when it says something more.
            assignments.push((*index, compound_value(&key, &legend, class.label)));
            let display = text(&items[*index], "display");
            if !flag(&items[*index], "verbatim") && adds_words(display, &legend, class.label) {
                help_updates.push((*index, display.to_owned()));
            }
            block_of[*index] = Some(block);
        }
        blocks.push(canonical);
    }

    if !blocks.is_empty() {
        for (index, value) in assignments {
            if let Some(object) = items[index].as_object_mut() {
                object.insert("compound".to_owned(), value);
            }
        }
        for (index, extra) in help_updates {
            if let Some(object) = items[index].as_object_mut() {
                let help = object
                    .get("help")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let merged = if help.is_empty() {
                    extra
                } else if help.contains(&extra) {
                    help
                } else {
                    format!("{extra} {help}")
                };
                object.insert("help".to_owned(), Value::String(merged));
            }
        }
        reorder_items(items, path_key, block_of, blocks);
    }

    label_date_runs(items, &used_keys);
    dedup(items);
}

/// Move compound blocks inside `items`.
fn reorder_items(
    items: &mut Vec<Value>,
    path_key: &str,
    block_of: Vec<Option<usize>>,
    blocks: Vec<Vec<usize>>,
) {
    let count = items.len();
    let positions: HashMap<String, usize> = items
        .iter()
        .enumerate()
        .map(|(index, item)| (text(item, path_key).to_owned(), index))
        .collect();
    let mut depth = vec![0usize; count];
    for index in 0..count {
        let parent = parent_of(&items[index]);
        if let Some(parent) = positions.get(parent).copied() {
            if parent < index {
                depth[index] = depth[parent] + 1;
            }
        }
    }
    let end: Vec<usize> = (0..count)
        .map(|index| {
            let mut next = index + 1;
            while next < count && depth[next] > depth[index] {
                next += 1;
            }
            next
        })
        .collect();
    let plan = Plan {
        block_of,
        blocks,
        end,
    };

    let mut consumed = vec![false; count];
    let mut emitted = vec![false; plan.blocks.len()];
    let mut order = Vec::with_capacity(count);
    emit(0..count, &plan, &mut consumed, &mut emitted, &mut order);
    debug_assert_eq!(order.len(), count);
    if order.len() != count {
        return;
    }
    let mut slots: Vec<Option<Value>> = std::mem::take(items).into_iter().map(Some).collect();
    for index in order {
        items.push(
            slots[index]
                .take()
                .expect("compound ordering is a permutation"),
        );
    }
}

/// Day/Month/Year by display: the bare word, or text ending in ` day`,
/// ` month` or ` year`. Returns the rank, the vocabulary label and the
/// preceding text (empty for the bare word).
fn date_label_kind(display: &str) -> Option<(u8, &'static str, String)> {
    let trimmed = display.trim();
    let lower = trimmed.to_lowercase();
    for (word, rank, label) in [
        ("day", 0u8, "Day"),
        ("month", 1, "Month"),
        ("year", 2, "Year"),
    ] {
        if lower == word {
            return Some((rank, label, String::new()));
        }
        let suffix = format!(" {word}");
        if lower.ends_with(&suffix) {
            let cut = trimmed.len().checked_sub(suffix.len())?;
            if !trimmed.is_char_boundary(cut) {
                return None;
            }
            let prefix = trimmed[..cut]
                .trim_end_matches(|ch: char| ch.is_whitespace() || matches!(ch, '-' | ':' | ','))
                .trim()
                .to_owned();
            if prefix.is_empty() {
                return None;
            }
            return Some((rank, label, prefix));
        }
    }
    None
}

/// Consecutive fields (or columns) labelled Day/Month/Year, sharing the same
/// preceding text, become date compounds.
fn label_date_runs(items: &mut [Value], used_keys: &HashSet<String>) {
    let count = items.len();
    let eligible = |item: &Value| {
        compound_eligible(item)
            && item.get("compound").map_or(true, Value::is_null)
            && date_label_kind(text(item, "display")).is_some()
    };
    let mut counters: HashMap<String, usize> = HashMap::new();
    let mut used = used_keys.clone();
    let mut index = 0;
    while index < count {
        if !eligible(&items[index]) {
            index += 1;
            continue;
        }
        let group = group_of(&items[index]).to_owned();
        let parent = parent_of(&items[index]).to_owned();
        let (_, _, lead) = date_label_kind(text(&items[index], "display")).expect("eligible");
        let lead_key = lead.to_lowercase();
        let mut seen: HashSet<u8> = HashSet::new();
        let mut run: Vec<(usize, &'static str)> = Vec::new();
        let mut next = index;
        while next < count
            && eligible(&items[next])
            && group_of(&items[next]) == group
            && parent_of(&items[next]) == parent
        {
            let (rank, label, prefix) =
                date_label_kind(text(&items[next], "display")).expect("eligible");
            if prefix.to_lowercase() != lead_key || !seen.insert(rank) {
                break;
            }
            run.push((next, label));
            next += 1;
        }
        if run.len() < 2 {
            index += 1;
            continue;
        }
        let legend = run
            .iter()
            .map(|(position, _)| text(&items[*position], "legend"))
            .find(|legend| !legend.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| {
                if lead.is_empty() {
                    "Date".to_owned()
                } else {
                    lead.clone()
                }
            });
        let counter = counters.entry(group.clone()).or_insert(0);
        let mut key;
        loop {
            *counter += 1;
            key = format!("{group}::date:{counter}");
            if used.insert(key.clone()) {
                break;
            }
        }
        for (position, label) in &run {
            if let Some(object) = items[*position].as_object_mut() {
                object.insert("compound".to_owned(), compound_value(&key, &legend, label));
            }
        }
        index = next;
    }
}

/// Suffix ` (2)`, ` (3)`, … on identical standalone displays and compound
/// legends within one group.
fn dedup(items: &mut [Value]) {
    let mut display_counts: HashMap<(String, String, String), usize> = HashMap::new();
    let mut legend_counts: HashMap<(String, String), usize> = HashMap::new();
    let mut legend_by_key: HashMap<String, String> = HashMap::new();
    for item in items.iter_mut() {
        let group = group_of(item).to_owned();
        let compound = item
            .get("compound")
            .filter(|value| value.is_object())
            .cloned();
        match compound {
            Some(compound) => {
                let key = text(&compound, "key").to_owned();
                if legend_by_key.contains_key(&key) {
                    continue;
                }
                let legend = text(&compound, "legend").to_owned();
                let counter = legend_counts.entry((group, legend.clone())).or_insert(0);
                *counter += 1;
                let final_legend = if *counter > 1 {
                    format!("{legend} ({counter})")
                } else {
                    legend
                };
                legend_by_key.insert(key, final_legend);
            }
            None => {
                if flag(item, "verbatim") {
                    continue;
                }
                let display = text(item, "display").to_owned();
                let parent = parent_of(item).to_owned();
                let counter = display_counts
                    .entry((group, parent, display.clone()))
                    .or_insert(0);
                *counter += 1;
                if *counter > 1 {
                    let suffixed = format!("{display} ({counter})");
                    if let Some(object) = item.as_object_mut() {
                        object.insert("display".to_owned(), Value::String(suffixed));
                    }
                }
            }
        }
    }
    for item in items.iter_mut() {
        let Some(compound) = item.get_mut("compound").and_then(Value::as_object_mut) else {
            continue;
        };
        let key = compound
            .get("key")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        if let Some(legend) = legend_by_key.get(&key) {
            compound.insert("legend".to_owned(), Value::String(legend.clone()));
        }
    }
}

/// Group page fields (and the columns of each `rows` field) into compounds.
pub(super) fn compounds(root: &mut Map<String, Value>) {
    let group_names = group_name_map(root);
    let Some(fields) = root.get_mut("fields").and_then(Value::as_array_mut) else {
        return;
    };
    compounds_in(fields, "path", &group_names);
    let no_groups = HashMap::new();
    for field in fields.iter_mut() {
        if kind(field) != "rows" {
            continue;
        }
        if let Some(columns) = field
            .get_mut("control")
            .and_then(|control| control.get_mut("columns"))
            .and_then(Value::as_array_mut)
        {
            compounds_in(columns, "key", &no_groups);
        }
    }
}

// ---------------------------------------------------------------------------
// B.3 Autocomplete
// ---------------------------------------------------------------------------

const EXCLUDED_WORDS: &[&str] = &[
    "spouse",
    "partner",
    "husband",
    "wife",
    "father",
    "mother",
    "parent",
    "child",
    "children",
    "son",
    "daughter",
    "sibling",
    "brother",
    "sister",
    "relative",
    "dependant",
    "dependent",
    "employer",
    "company",
    "organization",
    "organisation",
    "sponsor",
    "representative",
    "agent",
    "alias",
    "previous",
    "former",
    "emergency",
    "reference",
    "witness",
    "school",
    "institution",
];
const EXCLUDED_PAIRS: &[(&str, &str)] = &[
    ("family", "member"),
    ("other", "name"),
    ("contact", "person"),
];

fn singular(word: &str) -> &str {
    word.strip_suffix('s').unwrap_or(word)
}

/// True when the context text names someone or something other than the user.
fn names_someone_else(context: &str) -> bool {
    let lower = context.to_lowercase();
    let words: Vec<&str> = lower
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect();
    if words
        .iter()
        .any(|word| EXCLUDED_WORDS.contains(word) || EXCLUDED_WORDS.contains(&singular(word)))
    {
        return true;
    }
    words.windows(2).any(|pair| {
        EXCLUDED_PAIRS
            .iter()
            .any(|(first, second)| pair[0] == *first && singular(pair[1]) == *second)
    })
}

fn path_key_words(path: &str) -> Vec<String> {
    let lower = path.to_lowercase();
    let split = lower
        .rfind(|ch: char| ch == '.' || ch == ']')
        .map_or(0, |index| index + 1);
    lower[split..]
        .split('_')
        .filter(|word| !word.is_empty())
        .map(str::to_owned)
        .collect()
}

fn words_end_with(words: &[String], phrase: &[&str]) -> bool {
    words.len() >= phrase.len()
        && words[words.len() - phrase.len()..]
            .iter()
            .zip(phrase)
            .all(|(word, expected)| word == expected)
}

fn is_birth_stem(stem: &str) -> bool {
    ["date_of_birth", "dob", "birth_date", "birthdate"]
        .iter()
        .any(|suffix| {
            stem == *suffix
                || stem.ends_with(&format!("_{suffix}"))
                || stem.ends_with(&format!(".{suffix}"))
        })
}

/// Autocomplete token for a family phrase, or `""`.
fn family_token(class: &Classified) -> &'static str {
    match (class.family, class.phrase) {
        (Family::Name, "family_name" | "last_name" | "surname") => "family-name",
        (Family::Name, "given_name" | "given_names" | "first_name") => "given-name",
        (Family::Name, "middle_name") => "additional-name",
        (Family::Phone, "country_code") => "tel-country-code",
        (Family::Phone, "area_code") => "tel-area-code",
        (Family::Phone, "actual_number" | "intl_number" | "number") => "tel",
        (Family::Phone, "ext" | "extension") => "tel-extension",
        (
            Family::Address,
            "street_num" | "street_number" | "streetname" | "street_name" | "street",
        ) => "address-line1",
        (Family::Address, "apt_unit" | "unit") => "address-line2",
        (Family::Address, "city" | "city_town") => "address-level2",
        (Family::Address, "prov" | "province" | "state" | "prov_state") => "address-level1",
        (Family::Address, "postal_code" | "zip") => "postal-code",
        (Family::Address, "country") => "country-name",
        (Family::Date, _) if is_birth_stem(&class.stem) => match class.rank {
            0 => "bday-day",
            1 => "bday-month",
            _ => "bday-year",
        },
        _ => "",
    }
}

fn infer_token(item: &Value, path_key: &str, group_key: &str, group_name: &str) -> &'static str {
    if matches!(kind(item), "rows" | "checkbox") {
        return "";
    }
    let path = text(item, path_key);
    let display = text(item, "display");
    let context = format!(
        "{group_key} {group_name} {path} {display} {}",
        text(item, "legend")
    );
    if names_someone_else(&context) {
        return "";
    }
    let words = path_key_words(path);
    let display_lower = display.trim().to_lowercase();
    if words_end_with(&words, &["email"])
        || display_lower.ends_with("email")
        || display_lower.ends_with("e-mail address")
        || display_lower.ends_with("email address")
    {
        return "email";
    }
    if kind(item) == "date"
        && (words_end_with(&words, &["date", "of", "birth"])
            || words_end_with(&words, &["dob"])
            || words_end_with(&words, &["birth", "date"]))
    {
        return "bday";
    }
    if !flag(item, "standalone") {
        if let Some(class) = classify(path) {
            return family_token(&class);
        }
    }
    ""
}

/// Fill `autocomplete` on every field and column.
pub(super) fn autocomplete(root: &mut Map<String, Value>) {
    let autofill = root
        .get("autofill")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let group_names: HashMap<String, String> = root
        .get("groups")
        .and_then(Value::as_array)
        .map(|groups| {
            groups
                .iter()
                .map(|group| {
                    (
                        text(group, "key").to_owned(),
                        text(group, "name").to_owned(),
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    let Some(fields) = root.get_mut("fields").and_then(Value::as_array_mut) else {
        return;
    };
    for field in fields.iter_mut() {
        set_autocomplete(field, "path", autofill, |item| {
            let key = group_of(item);
            (
                key.to_owned(),
                group_names.get(key).cloned().unwrap_or_default(),
            )
        });
        if kind(field) != "rows" {
            continue;
        }
        if let Some(columns) = field
            .get_mut("control")
            .and_then(|control| control.get_mut("columns"))
            .and_then(Value::as_array_mut)
        {
            for column in columns.iter_mut() {
                set_autocomplete(column, "key", autofill, |_| (String::new(), String::new()));
            }
        }
    }
}

fn set_autocomplete<F>(item: &mut Value, path_key: &str, autofill: bool, group: F)
where
    F: Fn(&Value) -> (String, String),
{
    let token: String = if !autofill {
        "off".to_owned()
    } else if item.get("autocomplete").is_some() {
        return;
    } else {
        let (group_key, group_name) = group(item);
        infer_token(item, path_key, &group_key, &group_name).to_owned()
    };
    if let Some(object) = item.as_object_mut() {
        object.insert("autocomplete".to_owned(), Value::String(token));
    }
}

// ---------------------------------------------------------------------------
// B.4 Steps
// ---------------------------------------------------------------------------

fn group_title(group: &Value) -> String {
    let key = text(group, "key");
    let name = text(group, "name");
    if key.is_empty() || name.is_empty() {
        return "Other answers".to_owned();
    }
    match group.get("row").and_then(Value::as_u64) {
        Some(row) => format!("{name} · row {row}"),
        None => name.to_owned(),
    }
}

fn countable(field: &Value, seen_choices: &mut HashSet<String>) -> usize {
    if flag(field, "candidate") {
        return 0;
    }
    // An option group counts once, at its first member.
    if let Some(key) = choice_key(field) {
        return usize::from(seen_choices.insert(key.to_owned()));
    }
    if kind(field) == "rows" {
        let columns = field
            .get("control")
            .and_then(|control| control.get("columns"))
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        return columns.min(ROWS_COUNT_CAP).max(1);
    }
    1
}

/// Pack groups into wizard steps; `[]` for review, single-page, or short forms.
pub(super) fn steps(root: &mut Map<String, Value>) {
    let steps = compute_steps(root);
    root.insert("steps".to_owned(), Value::Array(steps));
}

fn compute_steps(root: &Map<String, Value>) -> Vec<Value> {
    if root.get("mode").and_then(Value::as_str) == Some("review")
        || root.get("single_page").and_then(Value::as_bool) == Some(true)
    {
        return Vec::new();
    }
    let (Some(fields), Some(groups)) = (
        root.get("fields").and_then(Value::as_array),
        root.get("groups").and_then(Value::as_array),
    ) else {
        return Vec::new();
    };
    let mut seen_choices = HashSet::new();
    let counts: Vec<usize> = fields
        .iter()
        .map(|field| countable(field, &mut seen_choices))
        .collect();
    let total: usize = counts.iter().sum();
    if total <= STEP_THRESHOLD {
        return Vec::new();
    }

    let mut group_count: HashMap<&str, usize> = HashMap::new();
    let mut root_groups: HashSet<&str> = HashSet::new();
    for (field, count) in fields.iter().zip(&counts) {
        let group = group_of(field);
        *group_count.entry(group).or_insert(0) += *count;
        if field.get("parent").map_or(true, Value::is_null) {
            root_groups.insert(group);
        }
    }

    let mut packed: Vec<Vec<&Value>> = Vec::new();
    let mut current: Vec<&Value> = Vec::new();
    let mut current_count = 0usize;
    for group in groups {
        let key = text(group, "key");
        if !root_groups.contains(key) {
            continue;
        }
        let size = group_count.get(key).copied().unwrap_or(0);
        if !current.is_empty() && current_count + size > STEP_LIMIT {
            packed.push(std::mem::take(&mut current));
            current_count = 0;
        }
        current.push(group);
        current_count += size;
    }
    if !current.is_empty() {
        packed.push(current);
    }
    if packed.len() <= 1 {
        return Vec::new();
    }
    packed
        .into_iter()
        .map(|step| {
            let mut title = group_title(step[0]);
            if step.len() > 1 {
                title = format!("{title} and {} more", step.len() - 1);
            }
            let keys: Vec<Value> = step
                .iter()
                .map(|group| Value::String(text(group, "key").to_owned()))
                .collect();
            json!({"title": title, "groups": keys})
        })
        .collect()
}

// ---------------------------------------------------------------------------
// C. Modes
// ---------------------------------------------------------------------------

fn is_answered(field: &Value) -> bool {
    if matches!(text(field, "reason"), "invalid" | "forbidden")
        || !text(field, "message").is_empty()
    {
        return false;
    }
    let current = field.get("current").unwrap_or(&Value::Null);
    match kind(field) {
        "checkbox" => {
            let checked = field
                .get("control")
                .and_then(|control| control.get("values"))
                .and_then(Value::as_array)
                .and_then(|values| values.first());
            *current == Value::Bool(true) || checked.is_some_and(|value| value == current)
        }
        "rows" => current.as_array().is_some_and(|rows| !rows.is_empty()),
        _ => match current {
            Value::String(value) => !value.trim().is_empty(),
            Value::Number(_) | Value::Bool(_) => true,
            _ => false,
        },
    }
}

fn answered_entry(field: &Value) -> (Value, Value) {
    let current = field.get("current").cloned().unwrap_or(Value::Null);
    let is_date = kind(field) == "date";
    let label = if flag(field, "verbatim") {
        text(field, "display").to_owned()
    } else {
        clean(text(field, "display"), is_date).display
    };
    let (value, cmp) = match (kind(field), &current) {
        ("rows", Value::Array(rows)) => {
            let noun = if rows.len() == 1 { "row" } else { "rows" };
            (Value::String(format!("{} {noun}", rows.len())), Value::Null)
        }
        ("checkbox", _) => (current.clone(), Value::String("true".to_owned())),
        (_, Value::Bool(value)) => (current.clone(), Value::String(value.to_string())),
        (_, Value::Number(value)) => (current.clone(), Value::String(value.to_string())),
        (_, Value::String(value)) => (current.clone(), Value::String(value.clone())),
        _ => (current.clone(), Value::Null),
    };
    let entry = json!({
        "path": text(field, "path"),
        "label": label,
        "value": value,
        "group": text(field, "group"),
    });
    (entry, json!({"blank": false, "cmp": cmp}))
}

/// Keys of option groups with at least one ticked member.
fn departing_choices(fields: &[Value]) -> HashSet<String> {
    fields
        .iter()
        .filter(|field| field.get("current") == Some(&Value::Bool(true)))
        .filter_map(|field| choice_key(field).map(str::to_owned))
        .collect()
}

/// Apply the root `mode`. `fill_missing` removes answered fields and whole
/// option groups that have a ticked member.
pub(super) fn apply_mode(root: &mut Map<String, Value>) {
    root.insert("answered".to_owned(), Value::Array(Vec::new()));
    if root.get("mode").and_then(Value::as_str) != Some("fill_missing") {
        return;
    }
    let Some(Value::Array(fields)) = root.remove("fields") else {
        return;
    };
    let follows: HashMap<String, String> = fields
        .iter()
        .filter(|field| !text(field, "follows").is_empty())
        .map(|field| {
            (
                text(field, "path").to_owned(),
                text(field, "follows").to_owned(),
            )
        })
        .collect();
    let departing = departing_choices(&fields);
    let mut removed: HashSet<String> = HashSet::new();
    let mut departed: HashSet<String> = HashSet::new();
    let mut kept = Vec::with_capacity(fields.len());
    let mut answered = Vec::new();
    let mut known_entries = Vec::new();
    for field in fields {
        let path = text(&field, "path").to_owned();
        let in_departing_group = choice_key(&field).map_or(false, |key| departing.contains(key));
        if in_departing_group {
            removed.insert(path.clone());
            departed.insert(path.clone());
            if field.get("current") == Some(&Value::Bool(true)) {
                let compound = field.get("compound").cloned().unwrap_or(Value::Null);
                answered.push(json!({
                    "path": path,
                    "label": text(&compound, "legend"),
                    "value": text(&compound, "part"),
                    "group": text(&field, "group"),
                }));
                known_entries.push((path, json!({"blank": false, "cmp": "true"})));
            }
        } else if is_answered(&field) {
            let (entry, known) = answered_entry(&field);
            removed.insert(path.clone());
            known_entries.push((path, known));
            answered.push(entry);
        } else {
            kept.push(field);
        }
    }
    // A field whose follows chain reaches a field that left the page is no
    // longer held back by it.
    for field in kept.iter_mut() {
        let mut current = text(field, "follows").to_owned();
        let mut steps = 0usize;
        let mut reaches_removed = false;
        while !current.is_empty() && steps <= follows.len() {
            if removed.contains(&current) {
                reaches_removed = true;
                break;
            }
            current = follows.get(&current).cloned().unwrap_or_default();
            steps += 1;
        }
        if reaches_removed {
            if let Some(object) = field.as_object_mut() {
                object.insert("follows".to_owned(), Value::String(String::new()));
            }
        }
    }
    root.insert("fields".to_owned(), Value::Array(kept));
    root.insert("answered".to_owned(), Value::Array(answered));
    if !departed.is_empty() {
        if let Some(choices) = root.get_mut("choices").and_then(Value::as_array_mut) {
            choices.retain(|entry| {
                !entry
                    .get("paths")
                    .and_then(Value::as_array)
                    .is_some_and(|paths| {
                        paths
                            .iter()
                            .filter_map(Value::as_str)
                            .any(|path| departed.contains(path))
                    })
            });
        }
    }
    if let Some(known) = root.get_mut("known").and_then(Value::as_object_mut) {
        for (path, entry) in known_entries {
            known.entry(path).or_insert(entry);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::Prepared;
    use super::clean;
    use serde_json::{json, Value};

    #[test]
    fn clean_handles_reference_forms_and_trailers() {
        let cleaned = clean("Question 3 Telephone number", false);
        assert_eq!(cleaned.display, "Telephone number");
        assert_eq!(cleaned.r#ref, "3");

        let cleaned = clean("Date of birth (YYYY-MM-DD) (required)", true);
        assert_eq!(cleaned.display, "Date of birth");
        assert_eq!(cleaned.r#ref, "");

        let cleaned = clean("a) Have you ever been refused?", false);
        assert_eq!(cleaned.display, "Have you ever been refused?");
        assert_eq!(cleaned.r#ref, "a");

        let cleaned = clean("applicant_family_name", false);
        assert_eq!(cleaned.display, "Applicant family name");
    }

    #[test]
    fn reference_prefix_accepts_letters_only_when_they_are_a_label() {
        let cleaned = clean("Question 10 e. Date of Birth Day in DD format", true);
        assert_eq!(cleaned.r#ref, "10 E");
        assert_eq!(cleaned.display, "Date of Birth Day");

        let cleaned = clean("Question 2 I want service in [language]", false);
        assert_eq!(cleaned.r#ref, "2");
        assert_eq!(cleaned.display, "I want service in [language]");

        let cleaned = clean(
            "Languages Section Question 1 B : Are you able to communicate in English and/or French?",
            false,
        );
        assert_eq!(cleaned.r#ref, "1 B");
        assert_eq!(
            cleaned.display,
            "Are you able to communicate in English and/or French?"
        );

        let cleaned = clean("Question 3C. If any", false);
        assert_eq!(cleaned.r#ref, "3 C");
        assert_eq!(cleaned.display, "If any");

        let cleaned = clean("Question 4 a copy of the passport", false);
        assert_eq!(cleaned.r#ref, "4");
        assert_eq!(cleaned.display, "A copy of the passport");
    }

    #[test]
    fn leading_row_number_is_removed() {
        assert_eq!(clean("Row 1 Address", false).display, "Address");
        assert_eq!(
            clean("Row 2 Status To Date", false).display,
            "Status To Date"
        );
        assert_eq!(clean("Row 3 X", false).display, "Row 3 X");
    }

    #[test]
    fn short_texts_are_cut_at_a_sentence_boundary() {
        let cleaned = clean(
            "Given Name. If you are married or in a common law relationship, please give the given name of your current spouse",
            false,
        );
        assert_eq!(cleaned.display, "Given Name");
        assert_eq!(
            cleaned.help_extra,
            "If you are married or in a common law relationship, please give the given name of your current spouse"
        );

        let cleaned = clean(
            "Row 1 Name. The name of the person or institution you will visit",
            false,
        );
        assert_eq!(cleaned.display, "Name");
        assert_eq!(
            cleaned.help_extra,
            "The name of the person or institution you will visit"
        );

        // The question-mark cut stays for long texts only; abbreviations do not cut.
        let cleaned = clean("Are you a citizen? Yes or no", false);
        assert_eq!(cleaned.display, "Are you a citizen? Yes or no");
        assert_eq!(cleaned.help_extra, "");
        let cleaned = clean("St. Mary Hospital", false);
        assert_eq!(cleaned.display, "St. Mary Hospital");
        assert_eq!(cleaned.help_extra, "");
    }

    #[test]
    fn date_format_phrases_are_removed_from_every_display() {
        assert_eq!(clean("Month in MM format", false).display, "Month");
        assert_eq!(clean("Year in YYYY format", false).display, "Year");
        assert_eq!(
            clean("Start date (YYYY-MM-DD)", false).display,
            "Start date"
        );
        assert_eq!(
            clean("Start date in YYYY-MM-DD format", false).display,
            "Start date"
        );
        assert_eq!(clean("Day IN dd FORMAT", false).display, "Day");
    }

    #[test]
    fn key_like_last_word_is_humanised_with_acronyms() {
        for (input, expected) in [
            ("Education EducationIndicator", "Education indicator"),
            ("PersonalDetails PrevCOR PCRIndicator", "PCR indicator"),
            ("NatID natIDIndicator", "Nat ID indicator"),
            ("Signature FutureCommIndicator", "Future comm indicator"),
            ("ContactInformation AltPhone ActualNumber", "Actual number"),
            ("PCRIndicator", "PCR indicator"),
            ("Date of Birth", "Date of Birth"),
            ("Pay by PDF Form", "Pay by PDF Form"),
        ] {
            assert_eq!(clean(input, false).display, expected, "{input}");
        }
    }

    fn model(fields: Vec<Value>, groups: Vec<Value>) -> Value {
        json!({
            "schema": "jz.input_form.v1",
            "session_id": "test-session",
            "expires_at": null,
            "skip_target": null,
            "fields": fields,
            "groups": groups,
            "rules": [],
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

    fn find<'a>(prepared: &'a Prepared, path: &str) -> &'a Value {
        prepared.as_value()["fields"]
            .as_array()
            .expect("fields are an array")
            .iter()
            .find(|field| field["path"] == path)
            .expect("field exists")
    }

    #[test]
    fn glued_dob_endings_form_a_date_of_birth_compound() {
        let prepared = Prepared::new(model(
            vec![
                field(
                    "personal_details_dob_dobday",
                    "Date of Birth Day in DD format",
                    "personal_details",
                ),
                field(
                    "personal_details_dob_dobmonth",
                    "Date of Birth Month in MM format",
                    "personal_details",
                ),
                field(
                    "personal_details_dob_dobyear",
                    "Date of Birth Year in YYYY format",
                    "personal_details",
                ),
            ],
            vec![group("personal_details", "Personal details")],
        ))
        .expect("model is valid");
        let day = find(&prepared, "personal_details_dob_dobday");
        let month = find(&prepared, "personal_details_dob_dobmonth");
        let year = find(&prepared, "personal_details_dob_dobyear");
        assert_eq!(day["compound"]["legend"], json!("Date of Birth"));
        assert_eq!(day["compound"]["key"], month["compound"]["key"]);
        assert_eq!(day["compound"]["key"], year["compound"]["key"]);
        assert_eq!(day["compound"]["part"], json!("Day"));
        assert_eq!(month["compound"]["part"], json!("Month"));
        assert_eq!(year["compound"]["part"], json!("Year"));
        assert_eq!(day["autocomplete"], json!("bday-day"));
        assert_eq!(day["help"], json!(""));
    }

    #[test]
    fn key_based_parts_use_vocabulary_labels_and_keep_extra_words_as_help() {
        let prepared = Prepared::new(model(
            vec![
                field("c_mailing_street", "Street", "c"),
                field("c_mailing_city", "City", "c"),
                field(
                    "c_mailing_country",
                    "Country of the mailing address please",
                    "c",
                ),
            ],
            vec![group("c", "Contact")],
        ))
        .expect("model is valid");
        let street = find(&prepared, "c_mailing_street");
        let city = find(&prepared, "c_mailing_city");
        let country = find(&prepared, "c_mailing_country");
        assert_eq!(street["compound"]["legend"], json!("Mailing address"));
        assert_eq!(street["compound"]["part"], json!("Street name"));
        assert_eq!(city["compound"]["part"], json!("City/town"));
        assert_eq!(country["compound"]["part"], json!("Country"));
        assert_eq!(street["help"], json!(""));
        assert_eq!(city["help"], json!(""));
        assert_eq!(
            country["help"],
            json!("Country of the mailing address please")
        );
    }

    #[test]
    fn legend_is_the_shared_leading_words_without_the_group_name() {
        let ci = "contact_information";
        let mut fields = Vec::new();
        for (key, label) in [
            ("street_num", "Street Num"),
            ("street_name", "Street Name"),
            ("city", "City"),
            ("prov", "Prov"),
            ("postal_code", "Postal Code"),
            ("country", "Country"),
        ] {
            fields.push(field(
                &format!("{ci}_mailing_{key}"),
                &format!("Current Mailing Address {label}"),
                ci,
            ));
        }
        for (key, label) in [("city", "City"), ("country", "Country")] {
            fields.push(field(
                &format!("{ci}_resi_{key}"),
                &format!("Residential Address {label}"),
                ci,
            ));
        }
        for (key, label) in [
            ("area_code", "Area Code"),
            ("actual_number", "Actual Number"),
        ] {
            fields.push(field(
                &format!("{ci}_alt_phone_{key}"),
                &format!("Alternate Telephone Number {label}"),
                ci,
            ));
            fields.push(field(
                &format!("{ci}_fax_{key}"),
                &format!("Fax Number {label}"),
                ci,
            ));
        }
        for (key, label) in [("city", "City"), ("country", "Country")] {
            fields.push(field(
                &format!("employment_record_2_address_{key}"),
                &format!("Employment Record 2 Address {label}"),
                "employment_record_2",
            ));
        }
        let prepared = Prepared::new(model(
            fields,
            vec![
                group(ci, "Contact Information"),
                group("employment_record_2", "Employment Record 2"),
            ],
        ))
        .expect("model is valid");
        let legend = |path: &str| find(&prepared, path)["compound"]["legend"].clone();
        assert_eq!(
            legend("contact_information_mailing_city"),
            json!("Current Mailing Address")
        );
        assert_eq!(
            legend("contact_information_resi_city"),
            json!("Residential Address")
        );
        assert_eq!(
            legend("contact_information_alt_phone_area_code"),
            json!("Alternate Telephone Number")
        );
        assert_eq!(
            legend("contact_information_fax_area_code"),
            json!("Fax Number")
        );
        assert_eq!(legend("employment_record_2_address_city"), json!("Address"));
    }

    #[test]
    fn label_date_runs_accept_suffix_words_in_rows_columns() {
        let mut history = field("history", "History", "g");
        history["control"] = json!({
            "kind": "rows",
            "columns": [
                {"key": "c1", "label": "Eca Report Issue Date Day", "control": {"kind": "text"}},
                {"key": "c2", "label": "Eca Report Issue Date Month", "control": {"kind": "text"}},
                {"key": "c3", "label": "Eca Report Issue Date Year", "control": {"kind": "text"}},
                {"key": "c4", "label": "Notes", "control": {"kind": "text"}},
                {"key": "c5", "label": "Study From Date Month", "control": {"kind": "text"}},
                {"key": "c6", "label": "Study From Date Year", "control": {"kind": "text"}}
            ]
        });
        let prepared =
            Prepared::new(model(vec![history], vec![group("g", "G")])).expect("model is valid");
        let columns = &find(&prepared, "history")["control"]["columns"];
        for (index, part) in [(0, "Day"), (1, "Month"), (2, "Year")] {
            assert_eq!(
                columns[index]["compound"]["legend"],
                json!("Eca Report Issue Date")
            );
            assert_eq!(columns[index]["compound"]["key"], json!("::date:1"));
            assert_eq!(columns[index]["compound"]["part"], json!(part));
        }
        assert_eq!(columns[3]["compound"], Value::Null);
        for (index, part) in [(4, "Month"), (5, "Year")] {
            assert_eq!(
                columns[index]["compound"]["legend"],
                json!("Study From Date")
            );
            assert_eq!(columns[index]["compound"]["key"], json!("::date:2"));
            assert_eq!(columns[index]["compound"]["part"], json!(part));
        }
    }

    #[test]
    fn group_name_prefix_is_stripped_from_display() {
        let prepared = Prepared::new(model(
            vec![
                field("p1", "Employment Record 2 Name", "er2"),
                field("p2", "Name", "er2"),
                field("p3", "Employment Record 2 City/Town", "er2"),
                field("p4", "Employment Record 2 X", "er2"),
            ],
            vec![group("er2", "Employment Record 2")],
        ))
        .expect("model is valid");
        assert_eq!(find(&prepared, "p1")["display"], json!("Name"));
        assert_eq!(find(&prepared, "p2")["display"], json!("Name (2)"));
        assert_eq!(find(&prepared, "p3")["display"], json!("City/Town"));
        assert_eq!(
            find(&prepared, "p4")["display"],
            json!("Employment Record 2 X")
        );
    }
}
