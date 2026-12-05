## Shared platform token (host agent — mandatory)

- Canonical durable user credential: `~/.jackyzhang.app/token/user.json` (`jz_` only).
- **One connect for the whole platform.** If this file already exists from any other official plugin, do **not** ask the human to log in again.
- Only when no `jz_` exists in the user slot: complete connect once using the token-delivery rules below. After that, every registered plugin reuses the same slot.
- Never print or log the raw token. Prefer masked doctor/whoami output.
- Do not create product-local durable token files.
- `$EASYBOOKS_API_KEY` and other env token overrides are **not supported** — the CLI reads the shared slot only.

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


# Tell Jacky (EasyBooks)

Human → Jacky product inbox. Bound `plugin_id=easybooks`.

## Rules

1. Draft in plain language. Show the user title + description before send.
2. Require explicit confirmation. Only then call the CLI with `--user-confirmed`.
3. Never put tokens, keys, bank data, receipts, PDFs, or customer PII in the payload.
4. Requires a connected platform credential in the shared user slot via `easybooks login --credentials-stdin` (or `--register` / `--token-stdin`).

## Delivery outcomes

- **`accountd`** — feedback reached accountd and returned an id.
- **`local_mirror`** — accountd was unreachable or rejected the request; the CLI still saved a local mirror at `~/.jackyzhang.app/easybooks/feedback.json`. Report the outcome honestly; do not claim server delivery.

## Submit

```bash
easybooks feedback create \
  --title "..." \
  --description "..." \
  --kind bug-report \
  --idempotency-key "<stable-key>" \
  --user-confirmed
```

`kind`: `bug-report` | `feature-request` | `knowledge-tip`

## Status

```bash
easybooks feedback status --report-id <id>
```

Report the returned status only. Do not promise a fix date.
