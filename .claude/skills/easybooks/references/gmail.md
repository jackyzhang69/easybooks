## Shared platform token (host agent — mandatory)

- Canonical durable user credential: `~/.jackyzhang.app/token/user.json` (`jz_` only).
- **One connect for the whole platform.** If this file already exists from any other official plugin, do **not** ask the human to log in again.
- On load, if `user.json` is missing but a legacy on-disk `jz_` exists (`token/user.json`, product-local config token fields), **migrate immediately** by running this product's CLI `whoami`/`doctor`/any authenticated command (load-time migrate is built in). User must feel no re-paste.
- Only when no migratable `jz_` exists: complete connect once using the token-delivery rules below. After that, every registered plugin reuses the same slot.
- Never print or log the raw token. Prefer masked doctor/whoami output.
- Do not create product-local durable token files.

## Credential delivery to the host agent (connect)

The host agent performs connect **for** the human. **Never** tell the human to open a terminal and run login commands themselves, and **never** tell them to go to the website first just to create a token.

Accept input in this order:

1. **Local `.txt` file with email and password (recommended).** Ask the human to put their Portal email on line 1 and password on line 2 of a local `.txt` file (e.g. `~/Desktop/jacky-cred.txt`), then share the path:
   - Pipe it to the CLI on stdin: `login --credentials-stdin < "$CRED_FILE"`.
   - Remind the user to delete that temporary `.txt` file after connecting (**never** delete user files automatically).
   - Do **not** put passwords or tokens on argv, in chat echo, in logs, or in screenshots.
   - Confirm success with masked doctor/whoami only.

2. **New account registration (`--register`).** If the human does not have a Portal account yet, pipe the two-line email/password `.txt` file (or stdin lines) to `login --register`. If `needs_email_confirmation` is returned, ask the user for the confirmation link or code from their email and redeem it with `login --confirm-stdin`.

3. **Portal `jz_` token (`--token-stdin`).** If the human already has a Portal `jz_` token (file path preferred), pipe it via stdin to `login --token-stdin`.

4. **Direct plaintext credentials or token in chat (allowed, never refused).** If the human pastes email+password or a raw `jz_…` token into the conversation:
   - **Warn once** in plain language that a local `.txt` file is safer next time so secrets are not retained in chat history; **never** refuse.
   - Proceed immediately: feed the input to `login --credentials-stdin` (or `--register` / `--token-stdin`) via a non-echoing agent-side stdin pipe (temp file mode 0600 deleted after use is OK; never `echo` secrets in a way that lands in shell history if avoidable).
   - Never echo the password or raw token back in the reply.

Hard rules:

- `--token <value>` and `--password <value>` / argv secrets remain **forbidden** for the CLI.
- Agent may read a user-supplied path and stdin-feed the CLI; that is the supported file path.
- After any successful connect, other plugins must not re-prompt when `user.json` is present.


# EasyBooks ↔ Gmail

All recording goes through the bundled `easybooks` CLI. Resolve it once via `the easybooks router/SKILL.md` and invoke that exact path; do not rely on ambient `PATH`.

## Choose the Gmail workflow

1. **Direct sync through AnyMail (`gmail sync`, recommended when AnyMail is set up).** `easybooks gmail sync` pulls receipt candidates from the installed AnyMail plugin, extracts candidate expenses keyed by Gmail message id (`source_id`), and attaches supported receipt PDFs/images idempotently. Always run `--dry-run` first, confirm with the user, then rerun without `--dry-run`.
2. **Agent-extracted recording (`gmail record`).** When the agent reads Gmail directly (for example via a connected Gmail MCP) and extracts Entry JSON locally, pass the batch to `easybooks gmail record --json '<json>' --dry-run` → confirm → rerun without `--dry-run`.

Both paths share the same `(user_id, "gmail", message_id)` idempotency key, so switching between them or re-running the same inbox window will not double-record transactions.

## Path A — direct sync via AnyMail (`gmail sync`)

```sh
# 1. Preview extracted transactions and planned receipt attachments; writes nothing.
"$EASYBOOKS_BIN" gmail sync --dry-run

# Narrow the scope or defaults as requested:
"$EASYBOOKS_BIN" gmail sync --mailbox ALL --query "receipt OR invoice newer_than:30d" --limit 25 --classification business --category Software --dry-run

# 2. Show the user the preview (recordable candidates, skipped candidates, planned attachments).
# 3. Record for real (same flags, without --dry-run):
"$EASYBOOKS_BIN" gmail sync
```

Options for `easybooks gmail sync`:
- `--account <id>` — AnyMail local account id (defaults to the sole active Gmail account in AnyMail).
- `--mailbox <mailbox>` — mailbox or label scope forwarded to AnyMail (default `INBOX`; `ALL` searches all Gmail).
- `--query <query>` — Gmail search query forwarded to AnyMail (default `receipt OR invoice`).
- `--limit <n>` — maximum candidate messages to fetch per page (`1..=50`).
- `--page-token <token>` — continuation token from a prior sync page (`next_page_token`).
- `--classification business|personal` — optional default classification for extracted entries.
- `--category <name>` — optional default category name for extracted entries.
- `--dry-run` — preview extracted entries and planned attachments without writing.
- `--no-attachments` — skip uploading candidate receipt attachments after recording transactions.

If AnyMail is not installed or has no connected Gmail account yet, help the user connect Gmail in AnyMail first, or fall back to Path B if a Gmail MCP is connected.

## Path B — agent-extracted recording (`gmail record`)

When reading Gmail through a connected Gmail MCP instead of AnyMail:
1. **The agent reads Gmail via the connected Gmail MCP.** Search the inbox, open candidate messages, and read their bodies/attachments locally to extract the transaction facts.
2. **The CLI records what you extracted** via `easybooks gmail record` — an alias of `tx import-json` with `source_system` defaulted to `gmail`. The boundary rule still holds: parse locally, record through the CLI.

If neither AnyMail nor a Gmail MCP is connected, tell the user to connect Gmail in AnyMail (or their agent's Gmail integration) first, then retry. Do not attempt to read mail any other way.

## Idempotency — source_id MUST be the Gmail message id

This is the whole reason re-scanning your inbox is safe:

- For **every** entry, set `source_id` to the **Gmail message id** of the email it came from.
- Recorded rows are upserted on `(user_id, source_system, source_id)` with `source_system = "gmail"`. So scanning the same inbox window twice records each message **once** — the second run reports those rows under `existing`, not `created`.
- Never substitute a random id, a running counter, or a hash that changes per run for `source_id` — that defeats idempotency and double-records. The message id is stable and unique; use it.

## Step 1 — find candidate receipts/invoices in Gmail

Use the Gmail MCP's search with a query targeting purchase receipts and invoices. Copy-pasteable starting query (tune the date window to the user's request):

```
(subject:(receipt OR invoice OR "order confirmation" OR "payment received" OR "your receipt" OR "tax invoice")
  OR label:receipts OR label:invoices OR category:purchases)
  -in:spam -in:trash newer_than:90d
```

Notes:
- Narrow with `newer_than:30d` / `after:2026/05/01 before:2026/06/01` to match the period the user asked for. Don't scan the whole mailbox unless asked.
- Add vendor hints if the user names them, e.g. `from:(stripe.com OR adobe.com OR amazon.ca)`.
- Common false positives: marketing "invoices you'll love", newsletters with "receipt" in subject. Filter these out when you read the body — only record real transactions.

## Step 2 — read each candidate and extract to Entry JSON

For each promising message, open it via the Gmail MCP, read the body (and parse any PDF/image attachment the same way `references/record.md` describes), and build one Entry. Capture the **Gmail message id** as `source_id`.

**ALWAYS set `source_payload.from` to the email's sender (the From address) on every entry.** The classifier learns business-vs-personal **by sender**, so the From address is what powers self-learning: once the user corrects a sender's classification, future receipts from that same sender are classified automatically. An entry missing `from` cannot be learned on. (Aggregator senders like paypal.com / stripe.com forward many different merchants, so the system does not learn on those — still record `from`, but expect to classify per-receipt.)

**PURE-PERSONAL ITEMS ARE NOT RECORDED — the server auto-drops them.** You still extract and submit the entry with `source_payload.from` exactly as above (don't pre-filter in the agent), but the server will **skip recording any entry that resolves to personal** and report it under `skipped_personal` instead of `created`. An entry "resolves to personal" when EITHER you set `classification: "personal"` on it, OR its sender is one the user has already **taught is pure-personal** (a confident learned rule). For such entries the server writes **no transaction row and uploads no receipt** — so once a sender is marked personal, future emails from it are silently auto-dropped, not booked. This is by design: pure-personal spend doesn't belong in the books. It does **not** apply to `mixed` (partially deductible) or to a sender that only has a tentative/suggestion classification — those are still recorded for the user to confirm.

```json
{
  "source_system": "gmail",
  "entries": [
    {
      "type": "expense",
      "amount_cents": 4599,
      "description": "Adobe Creative Cloud — monthly",
      "date": "2026-05-12",
      "category_name": "Software",
      "classification": "business",
      "source_type": "email",
      "source_id": "<gmail-message-id>",
      "source_payload": { "from": "billing@adobe.com", "subject": "Your receipt", "gmail_thread_id": "<id>" }
    }
  ]
}
```

- `amount_cents` is an integer (cents): $45.99 → `4599`.
- `type` is usually `expense` for purchase receipts; an income receipt (a payment you received) is `income`. Decide per message.
- `source_payload.from` is **required on every entry** — the sender address the classifier learns on (see above).
- `category_name` optional (backend resolves the name). For `classification`, use the **three labels** `business` / `mixed` (partially deductible) / `personal` (pure). Don't silently default an unknown to `business` — ask, or mark it needs-review. Once the user corrects a sender, the system remembers it (learning).
- **Offer to attach the email or its PDF/image attachment as the receipt** for each entry: either inline on the entry as `receipt: { filename, content_type, content_base64 }`, or after recording with `"$EASYBOOKS_BIN" tx attach-receipt <transaction_id> --file <path>` (supported: png/jpg/jpeg/gif/webp/heic/heif/pdf; files over 10 MB are refused locally).
- One message = one Entry as a rule. If a single email contains several distinct charges, you may emit multiple entries but they then need distinct, stable `source_id`s (e.g. `<message-id>#1`, `<message-id>#2`) — keep them deterministic.

## Step 3 — dry-run, confirm, record

```sh
# 3a. Validate + echo resolved rows; writes nothing.
"$EASYBOOKS_BIN" gmail record --json '<json>' --dry-run
# 3b. Show the user the list (vendor, amount, date, category, type). Confirm — especially amounts and business/personal.
# 3c. Record for real (same JSON, no --dry-run):
"$EASYBOOKS_BIN" gmail record --json '<json>'
```

Output is `{ "created":n, "existing":n, "skipped":n, "skipped_personal":n, "processed":n }`. On a re-scan, expect `created: 0` and `existing` = the count already recorded — **that is success** (idempotency working), not a failure to fix. `skipped_personal` counts entries the server dropped because they resolved to personal (explicit `personal`, or a sender the user taught is pure-personal) — those were intentionally **not** booked and carry no receipt; report them to the user as "skipped (personal)", not as an error.

`easybooks gmail record` is exactly `tx import-json` with `source_system` defaulted to `gmail`; you may also call `tx import-json` directly as long as `source_system` is `gmail` and each `source_id` is the message id.

## Quick router (user intent → action)

| If the user says… | Do |
|---|---|
| "scan my Gmail for receipts and record them" | If AnyMail is connected: `"$EASYBOOKS_BIN" gmail sync --dry-run` → confirm → rerun without `--dry-run`. Otherwise: Gmail MCP search (§1) → extract per message (§2) → `gmail record --json '<json>' --dry-run` → confirm → rerun without `--dry-run` |
| "just this week's receipts" | Same, with a narrowed `--query` (e.g. `newer_than:7d` or `after:.. before:..`) |
| "sync receipts without uploading attachments" | `"$EASYBOOKS_BIN" gmail sync --no-attachments --dry-run` → confirm → rerun without `--dry-run` |

## Default behavior

- Always `--dry-run` first and show the user the extracted rows before recording — email parsing is error-prone (marketing vs real receipts, wrong totals).
- When unsure whether a message is a real receipt, skip it and tell the user, rather than recording a guess.
- Ask one specific question on ambiguous category/classification rather than defaulting silently — classify per the three labels (business / mixed / personal); an unknown that stays unknown is needs-review, not `business`.
- Always set `source_payload.from` so the classifier can learn by sender, and offer to attach the email/PDF as the receipt.
- Remember pure-personal entries are **not booked**: if you mark an entry `personal`, or its sender is already taught-personal, the server drops it (counted in `skipped_personal`, no row, no receipt). Surface those to the user as "skipped (personal)" so they know the email was seen but intentionally not recorded.

## Governance

- The CLI **defaults to the PROD backend** (`https://easybooks.jackyzhang.app`, the immicore eb-plugin via the eb frontend nginx `/api` proxy); the legacy Node `http://localhost:8080` is no longer the default. Override to test (`https://easybooks-test.jackyzhang.app`) or LAN (`http://192.168.1.69:8310`) via `--base-url`. Recording there is a production mutation: require the explicit current-session authorization named by the platform-vault project card (see `the easybooks router` operating rules), or stop.
- Recording requires write scope. If the CLI returns a scope/permission error, the user's platform token lacks it — have them recheck their Portal token scope. Do not send them to the EasyBooks web app to mint an API key; `eb_live_` keys are retired.
- Never print the user's platform token; show masked identifiers only. It lives in `~/.jackyzhang.app/token/user.json`. The Gmail MCP's own credentials are separate and managed by that integration — don't echo those either.
