## 0.5.34

- Meta Muse: the shared sign-in survives a Muse restart and a restart keeps the same device. Same bookkeeping features as 0.5.33.

## 0.5.33

- Sync shared platform feedback and diagnostics library (`jz-plugin-common` / `jz-plugin-lifecycle`). Same bookkeeping features as 0.5.32.

## 0.5.32

- macOS binary Developer ID signed and notarized; Windows `easybooks.exe` Authenticode-signed (Azure Trusted Signing). Same features as 0.5.31.

## 0.5.31

- Release workflow: desktop signing is mandatory again (plugin-policy "Desktop signing REQUIRED"). The macOS binary is Developer ID signed and notarized, `easybooks.exe` is Authenticode-signed through Azure Trusted Signing on the Windows runner, and the release and marketplace publish run only after both signatures verify on the exact bytes. The `SIGN_MACOS` switch is removed.

## 0.5.28

- Install and update through the shared `jz-plugin-lifecycle` crate (vendored at 594903882559d4a19a57efe41977129b5bd55253): `doctor --repair-install` makes the running package the only installed copy under `~/.jackyzhang.app/plugins/easybooks/` and removes older versions in the host plugin cache that supplied it; login, config and user data are kept. No backup tree is left.
- A passive update notice (`jz.plugin.update_notice.v1` on stderr, at most once a day, never blocks a command) replaces the opt-in `doctor --check-upgrade`, which is removed together with the `upgrade` block of the doctor output.
- `commands --json` is `plugin-cli-commands-v2`: every public command and argument carries a plain-language description. `references/command-surface.md` is generated from the binary; the skill gains a full capability list and an `## Updates` router block, `whats-new.md` is rewritten for this version, and a cold-read receipt is added.
- Release workflow: macOS signing and notarization are switched off (`SIGN_MACOS`), the release-lane preflight runs from the governed checkout (`/Users/jacky/.agents/platform-governance-src`, pulled first), and the publisher renders the README from a renderer and `hosts.yaml` copied beside it, so the marketplace README lists linux-x64.
- The unshipped `.agents/skills/easybooks` mirror and `scripts/sync-skills.sh` are removed; `.claude/skills/easybooks` is the only skill source.

## 0.5.27

- Product Signals events (`posting_completed`, `invoice_created`, `invoice_sent`, `invoice_marked`, `client_created`, `rule_created`, `doctor_completed`) carry bounded reserved diagnostics per `product-signals-v1`: client metadata, timed steps and count-only context on every event, plus the redacted error message/report on failures. Redaction, caps and gating match the shared platform contract fixtures.

## 0.5.26

- Fix official package verification to validate the DeepSeek Harness package identity against the plugin manifest when the publisher uses a temporary `easybooks-cli` staging directory.

## 0.5.25

- Build, stage and verify the linux-x64 client from source (zig + cargo-zigbuild), so releases keep the Linux payload required by the platform plugin floor.
- Stage the DeepSeek Harness bundle (`package.json`, `cordis.patch.yml`, `index.js`) from source; 0.5.24 carried these only as out-of-band marketplace edits, which the publisher's tree replacement would have dropped.

## 0.5.24

- Official assemble no longer drops the sealed STAGE `*.sha256` sidecars, and
  stamps `runtime-manifest.json` platform `sha256` from those files so
  marketplace `verifyChecksum` can pass. Patch bump so admin can tag
  `plugin-v0.5.24` and republish; this change is packaging-only.

## 0.5.23

- Pin jz-plugin-common with rustls TLS backend for macOS HTTPS support.
- Handle PairError::Closed and PairError::Timeout in pair commands.

## 0.5.22

- Transaction deletion support (`easybooks tx delete <id> [--force]`)
  via `DELETE /api/integrations/transactions/{id}`.

## 0.5.21

- Pair session with Jacky's assistant (`easybooks pair …`). Public
  `commands --json` lists the pair surface and still omits admin.
- Packed skill is a product conversation router. Binary resolution prefers
  `$EASYBOOKS_BIN`, then `~/.jackyzhang.app/plugins/easybooks/current`.

## 0.5.20

- First-session and update orientation briefs for the host agent. Shared
  Jacky auth and Tell-Jacky behavior is unchanged from 0.5.19.

## 0.5.19

- Runtime config lives at `~/.jackyzhang.app/easybooks/config.json`. Existing
  `~/.easybooks/config.json` is read once and migrated. Portal token stays in
  the shared user slot.

## 0.5.17

- Product HTTP exchanges `aud=eb` and sends the short-lived app JWT (memory
  only). Raw `jz_` is never a product Bearer. Re-exchange once on 401.

## 0.5.16

- Product Signals funnel: invoice send/mark, client create, rule create, and
  doctor now emit after the backend round-trip. Fail-open.

## 0.5.15

- Emit `posting_completed` after a successful write (Product Signals). The CLI
  posts `events:batch` on the calling thread so `process::exit` cannot kill the
  request.

## 0.5.13

- `whoami` forwards optional backend `email` as display metadata.

## 0.5.12

- Bump published client to 0.5.12.

## 0.5.11

- Publish latest main (admin feedback / auth hardening).

## 0.5.10

- Unified platform `user.json` connect; load-time migrate legacy token paths; host-agent file/plaintext token delivery rules.

# Changelog

## 0.5.9 — 2026-08-02

- Owner `jz_` is sent directly for product HTTP and Tell-Jacky (no required exchange).
- Aligns with portal one-connect auth governance.

## 0.5.8 — 2026-08-02

- Build fix: silence dead_code under release `-D warnings`.

## 0.5.7 — 2026-08-02

- Portal-first auth: `easybooks login --token-stdin` accepts owner `jz_` into
  `~/.jackyzhang.app/token/jz.json`; legacy `eb_live_` keys still work.
- Product HTTP exchanges `aud=eb` and sends the short-lived app JWT (memory only).
- Tell Jacky: `easybooks feedback create|status` → accountd `product_feedback`
  for plugin_id `easybooks`; new public skill `tell-jacky`.

All notable changes to the EasyBooks plugin (`easybooks`) are recorded here.

## 0.5.6 — 2026-07-27

- Isolated upgrade discovery to EasyBooks' own immutable `plugin-v*` releases;
  unrelated marketplace and product tags can no longer trigger false warnings.
- Added a tag-source/filter matrix covering valid releases, unrelated tags,
  prereleases, and malformed names.

## 0.5.5 — 2026-07-27

- Corrected every agent-facing `doctor` example so the top-level `--json` flag
  precedes the subcommand.
- Added a docs-to-parser command-contract matrix that rejects this argument-order
  regression across both skill mirrors and the installed verifier path.

## 0.5.0 — 2026-07-27

- Removed secret-bearing `login --token <value>` argv input. One-time login now
  uses bounded stdin and a non-echoing terminal prompt.
- Added atomic symlink-safe credential writes, mode-0700 directory and mode-0600
  file enforcement, default-production/URL-precedence coverage, and argv/output
  leak regression tests.
- Updated connection skills so the user enters the token locally; chat, agent
  tool calls, shell history, and generated token-bearing pipes are prohibited.
- Aligned plugin governance with the platform-vault current-session production
  gate and fixed the current Rust Clippy release gate.

## 0.1.0 — unreleased

Initial scaffold of the EasyBooks Codex/Claude Code plugin. Records invoices,
receipts, and Gmail-sourced finance data into EasyBooks through a bundled
`easybooks` CLI, which is the only boundary for EasyBooks reads and writes.

- **CLI (`cli/`)**: `easybooks` binary scaffold with the v1 command surface —
  setup/health (`login`, `whoami`, `doctor`), reads (`categories list`,
  `clients list`/`find`, `invoices list`), transaction recording
  (`income add`, `expense add`, `tx import-json`), invoices
  (`invoice create`, `invoice send`), and Gmail (`gmail record`, and
  `gmail sync` as a v1 stub). JSON-on-stdout output; integration key masked as
  `eb_***`; config persisted to `~/.easybooks/config.json` (mode `0600`).
- **Binary resolver**: `$EASYBOOKS_BIN` → `$CLAUDE_PLUGIN_ROOT/bin/<platform>/`
  → Codex cache → `command -v easybooks`.
- **Skills** (mirrored byte-identical in `.claude/skills/` and
  `.agents/skills/`): `connect-easybooks`, `easybooks-capabilities`
  (read-first router), `easybooks-record`, `easybooks-invoice`,
  `easybooks-gmail`.
- **Backend integration (host app `/Users/jacky/eb`, dev artifact)**: new
  `/api/integrations/*` endpoints (`whoami`, `ingest/transactions`,
  `ingest/invoice`, `categories`, `clients`, `invoices`) modeled on the existing
  audit→EasyBooks handler; idempotent on `(user_id, source_system, source_id)`.
  Invoice idempotency migration `009_invoice_external_sources.sql` added (not
  auto-applied). New env key names declared:
  `EASYBOOKS_INTEGRATION_API_KEY`, `EASYBOOKS_INTEGRATION_USER_ID`.
- **plugin-metadata**: `.claude-plugin/plugin.json`, `.codex-plugin/plugin.json`,
  `runtime-manifest.json`, and a marketplace-facing README.
- **CI / packaging**: `ci.yml`, `publish.yml`, and `scripts/` for local build,
  runtime-readiness verification, and skill-mirror sync.
- **Docs**: build contract (`docs/CONTRACT.md`, the single source of truth) and
  `docs/architecture.md`.
- **Governance**: PROD-default backend (`https://easybooks.jackyzhang.app`, the
  immicore eb-plugin via the eb frontend nginx `/api` proxy; test override
  `https://easybooks-test.jackyzhang.app`, LAN `http://192.168.1.69:8310`); any
  production write is approval-gated; secrets declared by name only (no values);
  backend deploys and migrations are not performed in this build.
