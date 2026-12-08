//! Gmail commands (contract §2 "Gmail").
//!
//! - `gmail record`: alias of `tx import-json` with `source_system` defaulted to
//!   `gmail`; each entry's `source_id` MUST be the Gmail message id, which
//!   guarantees `(user_id, "gmail", message_id)` idempotency.
//! - `gmail sync`: invokes the canonical `anymail` CLI (`~/.jackyzhang.app/bin/anymail`,
//!   overridable via `$ANYMAIL_BIN`, falling back to
//!   `~/.jackyzhang.app/plugins/anymail/current/bin/<platform>/anymail`) using
//!   `anymail mail receipt-candidates --json`, parses candidate receipts and
//!   bounded base64 attachments, and pipes them into EasyBooks ingest +
//!   `tx attach-receipt` without adding any OAuth/IMAP/MIME crates to EasyBooks.

use crate::bootstrap::resolve::resolve_anymail_binary;
use crate::client::ApiClient;
use crate::commands::{transactions, tx_ops};
use crate::output;
use crate::signals::Operation;
use anyhow::{anyhow, Context, Result};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use regex::Regex;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::process::{Command, Stdio};

pub const ANYMAIL_RECEIPT_SCHEMA: &str = "anymail.mail.receipt-candidates.v1";

/// Flags accepted by `easybooks gmail sync`.
#[derive(Debug, Default, Clone)]
pub struct SyncArgs {
    pub account: Option<String>,
    pub mailbox: Option<String>,
    pub query: Option<String>,
    pub limit: Option<u32>,
    pub page_token: Option<String>,
    pub classification: Option<String>,
    pub category: Option<String>,
    pub dry_run: bool,
    pub no_attachments: bool,
}

#[derive(Debug, Deserialize)]
struct AnymailReceiptPayload {
    schema: String,
    #[serde(default)]
    account_id: Option<String>,
    #[serde(default)]
    backend: Option<String>,
    #[serde(default)]
    query: Option<String>,
    #[serde(default)]
    next_page_token: Option<String>,
    candidates: Vec<AnymailReceiptCandidate>,
}

#[derive(Debug, Deserialize)]
struct AnymailReceiptCandidate {
    message_id: String,
    #[serde(default)]
    thread_id: Option<String>,
    #[serde(default)]
    sender: Option<String>,
    #[serde(default)]
    date: Option<String>,
    #[serde(default)]
    date_raw: Option<String>,
    #[serde(default)]
    subject: Option<String>,
    #[serde(default)]
    text_excerpt: String,
    #[serde(default)]
    attachments: Vec<AnymailReceiptAttachment>,
}

#[derive(Debug, Deserialize)]
struct AnymailReceiptAttachment {
    #[serde(default)]
    index: usize,
    filename: String,
    #[serde(default)]
    content_type: Option<String>,
    #[serde(default)]
    byte_length: usize,
    #[serde(default)]
    data_base64: Option<String>,
    #[serde(default)]
    omitted_reason: Option<String>,
}

struct PlannedAttachment {
    message_id: String,
    index: usize,
    filename: String,
    content_type: &'static str,
    bytes: Vec<u8>,
}

struct TxAttachmentTarget {
    transaction_id: String,
    already_has_receipt: bool,
}

/// `easybooks gmail record --json '<json>' [--dry-run]`
///
/// Alias of `tx import-json` with `source_system` defaulted to `gmail`. We
/// additionally enforce that every entry's `source_id` looks like a Gmail
/// message id (non-empty), because that id is the idempotency key that stops a
/// re-scan from recording the same receipt twice.
pub fn record(client: &ApiClient, raw: &str, dry_run: bool) -> Result<()> {
    let mut op = Operation::posting("import", dry_run);
    let body = op.step("validate", "posting_invalid", || {
        build_gmail_import_body(raw)
    })?;

    transactions::finish_import(client, body, dry_run, op)
}

fn build_gmail_import_body(raw: &str) -> Result<Map<String, Value>> {
    let body = transactions::build_import_body(raw, Some("gmail"))?;

    // Guard: each entry must carry a source_id (the Gmail message id). The
    // shared validator already requires a non-empty source_id, but we restate
    // the intent here with a Gmail-specific message so the agent fixes the
    // right thing.
    if let Some(entries) = body.get("entries").and_then(|v| v.as_array()) {
        for (i, e) in entries.iter().enumerate() {
            let sid = e.get("source_id").and_then(|v| v.as_str()).unwrap_or("");
            if sid.trim().is_empty() {
                return Err(anyhow!(
                    "entries[{}].source_id must be the Gmail message id (got empty) — \
                     this is what prevents double-recording on re-scan",
                    i
                ));
            }
        }
    }
    Ok(body)
}

/// `easybooks gmail sync [options]`
///
/// Fetches receipt candidates via canonical `anymail mail receipt-candidates --json`,
/// normalizes recordable entries under `source_system = "gmail"` with
/// `source_id = message_id`, validates through the `gmail record` ingest contract,
/// and hands off supported receipt attachments to `tx attach-receipt`.
pub fn sync(client: &ApiClient, args: SyncArgs) -> Result<()> {
    let mut op = Operation::posting("import", args.dry_run);
    let anymail_bin = op.step("resolve_anymail", "dependency_missing", || {
        resolve_anymail_binary()
    })?;

    let payload = op.step("fetch_candidates", "upstream_failed", || {
        invoke_anymail_receipt_candidates(&anymail_bin, &args)
    })?;

    let fetched_candidates = payload.candidates.len();
    let mut entries: Vec<Value> = Vec::new();
    let mut skipped_candidates: Vec<Value> = Vec::new();
    let mut planned_attachments: Vec<PlannedAttachment> = Vec::new();
    let mut attachments_skipped: Vec<Value> = Vec::new();
    let mut seen_message_ids: HashSet<String> = HashSet::new();

    for candidate in &payload.candidates {
        let message_id = candidate.message_id.trim();
        if message_id.is_empty() {
            skipped_candidates.push(json!({
                "message_id": candidate.message_id,
                "reason": "missing_message_id",
            }));
            continue;
        }
        if !seen_message_ids.insert(message_id.to_owned()) {
            skipped_candidates.push(json!({
                "message_id": message_id,
                "reason": "duplicate_message_id_in_batch",
            }));
            continue;
        }

        let Some(date) = extract_candidate_date(candidate) else {
            skipped_candidates.push(json!({
                "message_id": message_id,
                "subject": candidate.subject,
                "reason": "missing_date",
            }));
            continue;
        };

        let Some(amount_cents) = extract_candidate_amount_cents(candidate) else {
            skipped_candidates.push(json!({
                "message_id": message_id,
                "subject": candidate.subject,
                "reason": "missing_amount",
            }));
            continue;
        };

        let description = build_description(candidate);
        let mut entry = Map::new();
        entry.insert("type".into(), json!("expense"));
        entry.insert("amount_cents".into(), json!(amount_cents));
        entry.insert("description".into(), json!(description));
        entry.insert("date".into(), json!(date));
        entry.insert("source_id".into(), json!(message_id));
        entry.insert("source_type".into(), json!("email_receipt"));
        if let Some(classification) = &args.classification {
            entry.insert("classification".into(), json!(classification));
        }
        if let Some(category) = &args.category {
            entry.insert("category_name".into(), json!(category));
        }
        entry.insert(
            "source_payload".into(),
            json!({
                "message_id": message_id,
                "thread_id": candidate.thread_id,
                "sender": candidate.sender,
                "subject": candidate.subject,
                "date_raw": candidate.date_raw,
                "attachment_count": candidate.attachments.len(),
            }),
        );
        entries.push(Value::Object(entry));

        if !args.no_attachments {
            plan_candidate_attachments(
                message_id,
                &candidate.attachments,
                &mut planned_attachments,
                &mut attachments_skipped,
            );
        }
    }

    if entries.is_empty() {
        op.succeeded();
        return output::print_json(&json!({
            "status": if args.dry_run { "dry_run" } else { "ok" },
            "source_system": "gmail",
            "account_id": payload.account_id,
            "backend": payload.backend,
            "query": payload.query,
            "fetched_candidates": fetched_candidates,
            "recordable_candidates": 0,
            "skipped_candidates": skipped_candidates,
            "ingest": Value::Null,
            "attachments_attached": [],
            "attachments_skipped": attachments_skipped,
            "next_page_token": payload.next_page_token,
        }));
    }

    let raw_import = serde_json::to_string(&json!({
        "source_system": "gmail",
        "entries": entries,
    }))?;
    let body = op.step("validate", "posting_invalid", || {
        build_gmail_import_body(&raw_import)
    })?;

    if args.dry_run {
        let planned_summary: Vec<Value> = planned_attachments
            .iter()
            .map(|att| {
                json!({
                    "message_id": att.message_id,
                    "index": att.index,
                    "filename": att.filename,
                    "content_type": att.content_type,
                    "byte_length": att.bytes.len(),
                })
            })
            .collect();
        return output::print_json(&json!({
            "status": "dry_run",
            "source_system": "gmail",
            "account_id": payload.account_id,
            "backend": payload.backend,
            "query": payload.query,
            "fetched_candidates": fetched_candidates,
            "recordable_candidates": entries.len(),
            "skipped_candidates": skipped_candidates,
            "would_post": "/api/integrations/ingest/transactions",
            "body": Value::Object(body),
            "planned_attachments": planned_summary,
            "attachments_skipped": attachments_skipped,
            "next_page_token": payload.next_page_token,
        }));
    }

    let entry_count = entries.len();
    op.summary(format!("{entry_count} gmail receipt entries"));
    op.context("operation", "gmail_sync");
    op.context("entry_count", entry_count);
    op.context("source_system_kind", "gmail");

    let ingest_resp = op.step("post", "posting_failed", || {
        client.post(
            "/api/integrations/ingest/transactions",
            &Value::Object(body),
        )
    })?;

    let mut tx_targets = extract_tx_targets_from_ingest(&ingest_resp);
    let missing_for_attachments: HashSet<String> = planned_attachments
        .iter()
        .map(|att| att.message_id.clone())
        .filter(|mid| !tx_targets.contains_key(mid))
        .collect();
    if !missing_for_attachments.is_empty() {
        let fallback_targets = lookup_gmail_tx_targets(client, &missing_for_attachments)?;
        for (mid, target) in fallback_targets {
            tx_targets.entry(mid).or_insert(target);
        }
    }

    let mut attachments_attached: Vec<Value> = Vec::new();
    for att in planned_attachments {
        let Some(target) = tx_targets.get(&att.message_id) else {
            attachments_skipped.push(json!({
                "message_id": att.message_id,
                "index": att.index,
                "filename": att.filename,
                "reason": "transaction_id_not_resolved",
            }));
            continue;
        };
        if target.already_has_receipt {
            attachments_skipped.push(json!({
                "message_id": att.message_id,
                "transaction_id": target.transaction_id,
                "index": att.index,
                "filename": att.filename,
                "reason": "already_attached",
            }));
            continue;
        }
        let upload_resp = op.step("attach_receipt", "posting_failed", || {
            tx_ops::upload_receipt_bytes(
                client,
                &target.transaction_id,
                &att.filename,
                att.content_type,
                &att.bytes,
            )
        })?;
        attachments_attached.push(json!({
            "message_id": att.message_id,
            "transaction_id": target.transaction_id,
            "index": att.index,
            "filename": att.filename,
            "content_type": att.content_type,
            "byte_length": att.bytes.len(),
            "receipt_url": upload_resp.get("receipt_url").cloned().unwrap_or(Value::Null),
        }));
    }

    op.succeeded();
    output::print_json(&json!({
        "status": "ok",
        "source_system": "gmail",
        "account_id": payload.account_id,
        "backend": payload.backend,
        "query": payload.query,
        "fetched_candidates": fetched_candidates,
        "recordable_candidates": entry_count,
        "skipped_candidates": skipped_candidates,
        "ingest": ingest_resp,
        "attachments_attached": attachments_attached,
        "attachments_skipped": attachments_skipped,
        "next_page_token": payload.next_page_token,
    }))
}

fn invoke_anymail_receipt_candidates(
    anymail_bin: &std::path::Path,
    args: &SyncArgs,
) -> Result<AnymailReceiptPayload> {
    let mut cmd = Command::new(anymail_bin);
    cmd.args(["mail", "receipt-candidates", "--json"]);
    if let Some(account) = &args.account {
        cmd.args(["--account", account]);
    }
    if let Some(mailbox) = &args.mailbox {
        cmd.args(["--mailbox", mailbox]);
    }
    if let Some(query) = &args.query {
        cmd.args(["--query", query]);
    }
    if let Some(limit) = args.limit {
        cmd.args(["--limit", &limit.to_string()]);
    }
    if let Some(page_token) = &args.page_token {
        cmd.args(["--page-token", page_token]);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let output = cmd.output().with_context(|| {
        format!(
            "failed to invoke anymail binary at {}",
            anymail_bin.display()
        )
    })?;

    if !output.status.success() {
        let code = output.status.code().unwrap_or(-1);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr.trim();
        let detail = if detail.is_empty() {
            String::from_utf8_lossy(&output.stdout).trim().to_owned()
        } else {
            detail.to_owned()
        };
        let snippet: String = detail.chars().take(400).collect();
        return Err(anyhow!(
            "anymail receipt-candidates failed (exit {code}): {snippet}"
        ));
    }

    let payload: AnymailReceiptPayload =
        serde_json::from_slice(&output.stdout).context("anymail returned invalid JSON")?;
    if payload.schema != ANYMAIL_RECEIPT_SCHEMA {
        return Err(anyhow!(
            "unexpected anymail schema {:?} (expected {:?})",
            payload.schema,
            ANYMAIL_RECEIPT_SCHEMA
        ));
    }
    Ok(payload)
}

fn plan_candidate_attachments(
    message_id: &str,
    attachments: &[AnymailReceiptAttachment],
    planned: &mut Vec<PlannedAttachment>,
    skipped: &mut Vec<Value>,
) {
    for att in attachments {
        let Some(content_type) =
            tx_ops::resolve_receipt_content_type(&att.filename, att.content_type.as_deref())
        else {
            skipped.push(json!({
                "message_id": message_id,
                "index": att.index,
                "filename": att.filename,
                "reason": "unsupported_content_type",
            }));
            continue;
        };
        let Some(b64) = att.data_base64.as_deref().filter(|s| !s.trim().is_empty()) else {
            let reason = att
                .omitted_reason
                .as_deref()
                .unwrap_or("missing_attachment_payload");
            skipped.push(json!({
                "message_id": message_id,
                "index": att.index,
                "filename": att.filename,
                "byte_length": att.byte_length,
                "reason": reason,
            }));
            continue;
        };
        let Ok(bytes) = BASE64.decode(b64.trim().as_bytes()) else {
            skipped.push(json!({
                "message_id": message_id,
                "index": att.index,
                "filename": att.filename,
                "reason": "invalid_base64",
            }));
            continue;
        };
        if bytes.len() as u64 > tx_ops::max_receipt_bytes() {
            skipped.push(json!({
                "message_id": message_id,
                "index": att.index,
                "filename": att.filename,
                "byte_length": bytes.len(),
                "reason": "exceeds_receipt_size_limit",
            }));
            continue;
        }
        planned.push(PlannedAttachment {
            message_id: message_id.to_owned(),
            index: att.index,
            filename: att.filename.clone(),
            content_type,
            bytes,
        });
    }
}

fn extract_tx_targets_from_ingest(resp: &Value) -> HashMap<String, TxAttachmentTarget> {
    let mut map = HashMap::new();
    for key in ["transactions", "items", "entries", "results", "records"] {
        if let Some(arr) = resp.get(key).and_then(Value::as_array) {
            collect_tx_targets_from_rows(arr, &mut map);
        }
    }
    if let Some(id_map) = resp.get("transaction_ids").and_then(Value::as_object) {
        for (source_id, tx_id_val) in id_map {
            if let Some(tx_id) = tx_id_val.as_str().filter(|s| !s.trim().is_empty()) {
                map.entry(source_id.clone()).or_insert(TxAttachmentTarget {
                    transaction_id: tx_id.to_owned(),
                    already_has_receipt: false,
                });
            }
        }
    }
    map
}

fn collect_tx_targets_from_rows(rows: &[Value], out: &mut HashMap<String, TxAttachmentTarget>) {
    for row in rows {
        let Some(obj) = row.as_object() else {
            continue;
        };
        if let Some(sys) = obj.get("source_system").and_then(Value::as_str) {
            if sys != "gmail" {
                continue;
            }
        }
        let Some(source_id) = obj
            .get("source_id")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        else {
            continue;
        };
        let Some(tx_id) = obj
            .get("id")
            .or_else(|| obj.get("transaction_id"))
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        else {
            continue;
        };
        let already_has_receipt = obj
            .get("receipt_url")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty());
        out.insert(
            source_id.to_owned(),
            TxAttachmentTarget {
                transaction_id: tx_id.to_owned(),
                already_has_receipt,
            },
        );
    }
}

fn lookup_gmail_tx_targets(
    client: &ApiClient,
    needed_source_ids: &HashSet<String>,
) -> Result<HashMap<String, TxAttachmentTarget>> {
    let resp = client.get("/api/integrations/transactions", vec![("limit", "100".to_owned())])?;
    let mut found = HashMap::new();
    for key in ["transactions", "items", "data"] {
        if let Some(arr) = resp.get(key).and_then(Value::as_array) {
            collect_tx_targets_from_rows(arr, &mut found);
        }
    }
    if let Some(arr) = resp.as_array() {
        collect_tx_targets_from_rows(arr, &mut found);
    }
    found.retain(|source_id, _| needed_source_ids.contains(source_id));
    Ok(found)
}

fn extract_candidate_date(candidate: &AnymailReceiptCandidate) -> Option<String> {
    if let Some(date) = candidate.date.as_deref() {
        if let Some(valid) = find_iso_date(date) {
            return Some(valid);
        }
    }
    if let Some(raw) = candidate.date_raw.as_deref() {
        if let Some(valid) = find_iso_date(raw) {
            return Some(valid);
        }
    }
    find_iso_date(&candidate.text_excerpt)
}

fn find_iso_date(text: &str) -> Option<String> {
    let re = Regex::new(r"\b(\d{4}-\d{2}-\d{2})\b").ok()?;
    for caps in re.captures_iter(text) {
        let candidate = &caps[1];
        let parts: Vec<&str> = candidate.split('-').collect();
        if parts.len() == 3 {
            let y: u32 = parts[0].parse().ok()?;
            let m: u32 = parts[1].parse().ok()?;
            let d: u32 = parts[2].parse().ok()?;
            if (1970..=2100).contains(&y) && (1..=12).contains(&m) && (1..=31).contains(&d) {
                return Some(candidate.to_owned());
            }
        }
    }
    None
}

fn extract_candidate_amount_cents(candidate: &AnymailReceiptCandidate) -> Option<i64> {
    let subject = candidate.subject.as_deref().unwrap_or("");
    let combined = format!("{subject}\n{}", candidate.text_excerpt);

    // 1. Prefer explicitly labeled total/payment lines (with word boundary so
    // "Subtotal" is never mistaken for "Total").
    let labeled = Regex::new(
        r"(?i)\b(?:grand\s+total|total\s+paid|total\s+due|total\s+charged|amount\s+paid|amount\s+due|payment\s+of|charged|total)\s*[:=]?\s*(?:US|CA|CAD|USD|AUD|NZD|SGD|HKD)?\s*[$€£¥]?\s*([0-9][0-9,]*(?:\.[0-9]{1,2}))",
    )
    .ok()?;
    if let Some(caps) = labeled.captures(&combined) {
        if let Ok(cents) = transactions::parse_amount_cents(&caps[1]) {
            if cents > 0 {
                return Some(cents);
            }
        }
    }

    // 2. Fallback to currency-symbol prefixed amount in subject first, then excerpt.
    let currency = Regex::new(r"(?:US|CA|CAD|USD|AUD|EUR|GBP)?\s*[$€£]\s*([0-9][0-9,]*(?:\.[0-9]{1,2})?)").ok()?;
    for text in [subject, candidate.text_excerpt.as_str()] {
        if let Some(caps) = currency.captures(text) {
            if let Ok(cents) = transactions::parse_amount_cents(&caps[1]) {
                if cents > 0 {
                    return Some(cents);
                }
            }
        }
    }
    None
}

fn build_description(candidate: &AnymailReceiptCandidate) -> String {
    let raw = candidate
        .subject
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            candidate
                .sender
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or("Gmail receipt");
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.chars().take(200).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_candidate(subject: &str, excerpt: &str, date: Option<&str>) -> AnymailReceiptCandidate {
        AnymailReceiptCandidate {
            message_id: "msg-1".into(),
            thread_id: Some("thr-1".into()),
            sender: Some("Billing <billing@acme.example>".into()),
            date: date.map(str::to_owned),
            date_raw: None,
            subject: Some(subject.into()),
            text_excerpt: excerpt.into(),
            attachments: vec![],
        }
    }

    #[test]
    fn extracts_labeled_total_before_line_item_currency() {
        let c = sample_candidate(
            "Acme Cloud Receipt",
            "Subtotal: $10.00\nTax: $1.30\nTotal Paid: $11.30\nThank you!",
            Some("2026-04-12"),
        );
        assert_eq!(extract_candidate_amount_cents(&c), Some(1130));
        assert_eq!(extract_candidate_date(&c).as_deref(), Some("2026-04-12"));
    }

    #[test]
    fn falls_back_to_subject_currency_and_skips_missing_amount() {
        let c = sample_candidate("Your receipt for $42.50", "Thanks for your order", Some("2026-04-12"));
        assert_eq!(extract_candidate_amount_cents(&c), Some(4250));

        let no_amt = sample_candidate("Welcome newsletter", "No numbers here", Some("2026-04-12"));
        assert_eq!(extract_candidate_amount_cents(&no_amt), None);
    }
}
