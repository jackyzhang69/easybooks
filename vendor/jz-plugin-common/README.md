# jz-plugin-common

Shared Rust crate for Jacky official Portal plugin CLIs: unified auth exchange, HTTP helpers, Tell-Jacky, Product Signals, typed readiness envelopes, platform home paths, and common doctor sections.

## Consumption

Add a **pinned git rev** dependency (no branch refs):

```toml
[dependencies]
jz-plugin-common = { git = "ssh://git@github.com/jackyzhang69/platform.git", rev = "<pinned-sha>" }
```

Construct one compile-time [`PluginIdentity`](src/identity.rs) per plugin (`plugin_id`, optional `aud`, `auth_mode`, `product_scopes`). Call module APIs with that identity and the accountd base URL.

## Modules

| Module | Role |
|--------|------|
| `identity` | Per-plugin constants |
| `home` | `~/.jackyzhang.app` layout; `$JACKYZHANG_APP_HOME` override only |
| `http` | ureq JSON wrapper; non-2xx → typed error; redacted excerpts |
| `auth` | Durable slot read; exchange + in-memory JWT cache; single 401 retry |
| `tell_jacky` | Submit feedback; always mirror locally (`accountd` or `local_mirror`) |
| `signals` | Batch event ingest; returns error without aborting caller logic |
| `envelope` | `jz.plugin.envelope.v1` builders + validation |
| `human_action_ledger` | `jz.plugin.human_action_ledger.v1` trace validation |
| `doctor` | Embeddable credential/install section JSON |

## Migration rule

When adopting this crate, **delete** the plugin’s local copy of the same capability. No wrapper layers, no fallback to the old implementation, no dual-write. One authoritative path per capability.

## No silent success

- HTTP: every non-2xx is `HttpError::Status`; transport/decode failures are errors, never `Ok`.
- Tell-Jacky: `Delivered` only after 2xx **and** a parsed server `id`; otherwise `LocalMirrorOnly` with reason.
- Signals: ingest failure returns `SignalsError`; the caller decides whether to ignore (fail-open product rule).

JWT exchange validates shape, `aud`, `exp`, and allowed `alg` on the TLS-protected accountd response. **Signature verification is not performed** in this client library.

## Product Signals diagnostics

`signals::Event` supports the reserved diagnostics in
[`product-signals-v1`](../../contracts/product-signals-v1.md). Existing
`Event::new`, public event fields, and both batch emitters are unchanged.
Diagnostics serialize only when set, under `properties`; do not duplicate them
at the envelope top level.

```rust
use jz_plugin_common::signals::{ClientMetadata, Event, StepRecorder, Steps};
use serde_json::json;

let timer = StepRecorder::start("map_fields");
let error = std::io::Error::other("mapping failed");
let mut steps = Steps::new();
steps.push(timer.finish("failed")
    .with_error_code("mapping_failed")
    .with_detail(error.to_string()));
let event = Event::new("anypdf", "form_fill_failed", user_id, retry_key)
    .with_error(&error)
    .with_backtrace(&std::backtrace::Backtrace::capture())
    .with_metadata(ClientMetadata::detect(env!("CARGO_PKG_VERSION")))
    .with_context(json!({"operation": "fill", "field_count": 12}))
    .with_steps(steps);
// Handle/ignore signals::emit_batch(&IDENTITY, accountd_base, &[event])
// independently of the product operation; Signals remains fail-open.
```

Public builders:

- `Event::with_error(self, &dyn std::error::Error) -> Self` captures Display and
  up to 16 source links (bounded even for cyclic chains).
- `Event::with_error_message(self, impl Into<String>) -> Self`
- `Event::with_backtrace(self, &std::backtrace::Backtrace) -> Self`
- `Event::with_error_stack(self, impl Into<String>) -> Self`
- `Event::with_metadata(self, ClientMetadata) -> Self`
- `Event::with_context(self, impl Into<serde_json::Value>) -> Self` accepts
  `Value` or `Map<String, Value>`; non-object roots are dropped.
- `Event::with_steps(self, impl Into<Vec<Step>>) -> Self` accepts `Steps` or a vector.
- `ClientMetadata::detect(impl Into<String>) -> Self`; all nine metadata fields
  are public `Option<String>` fields, configurable with struct-update syntax.
  Detection maps OS names, sets architecture/plugin version, and reads a bounded
  local system file for macOS/Linux OS version. Other platforms or read/parse
  failures leave OS version unset. No processes or network calls.
- `Step::new(name: impl Into<String>, status: impl Into<String>) -> Step`,
  `.with_duration_ms(f64)`, `.with_error_code(impl Into<String>)`,
  `.with_detail(impl Into<String>)`; each builder returns `Self`.
- `StepRecorder::start(impl Into<String>) -> Self` and
  `.finish(status: impl Into<String>) -> Step`, using elapsed monotonic time.
- `Steps::new() -> Self`, `.push(&mut self, Step)`, and `From<Steps> for Vec<Step>`.

The **Event serialization boundary** scrubs credentials, emails and home paths
before UTF-8-safe truncation, including reserved properties written directly to
the public map. Raw builder inputs remain in memory until serialization; do not
log `Debug` or the unencoded properties. Error message/stack are omitted unless
the final event name ends `_failed`, error code is nonblank, or outcome is
`failed`, independent of builder order. Empty optional strings are omitted.

Limits match accountd: message 2048 bytes; stack 8192; metadata 128
(`input_summary` 512); context depth 4, 64 total keys, 50 items per array,
1024-byte strings, 128-byte keys and 16 KiB Go-escaped JSON; 50 steps with
name/status/error-code/detail limits 128/32/128/1024. Context drops nulls,
over-depth values and colliding normalized keys, and retains a deterministic
prefix within key/array/byte budgets. Sensitive-key values become `[redacted]`.
Malformed diagnostic fields/steps, unknown metadata/step fields and invalid
durations are discarded, not converted into a rejected event. Ordinary
registered properties, event names, identity and batch request limits remain
the caller's responsibility.

Run the standalone local example with `cargo run --example signals_diagnostics`
(no credentials/network). Shared adversarial golden payloads are in
`contracts/fixtures/product-signals-diagnostics/`; regenerate intentionally with
`UPDATE_SIGNALS_FIXTURES=1 cargo test --test signals_diagnostics`, then run
`go test ./signals -run TestRustClientDiagnosticFixtures` from `accountd`.
The Go test validates sent payloads and requires normalization to leave their
properties unchanged.
