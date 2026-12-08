use jz_plugin_common::signals::{ClientMetadata, Event, Step, StepRecorder, Steps};
use serde_json::{json, Value};
use std::path::Path;

const ADVERSARIAL: &str = r#"/Users/alice/src /home/bob/src C:\Users\carol\src D:/Users/dave/src \/Users\/erin\/src \\Users\\frank\\src alice@example.com Authorization: Bearer standalonesecret Bearer alternate_secret sk-supersecretvalue ghp_0123456789abcdefghijklmnopqrstuvwx github_pat_shortsecret xoxb-1234567890-ABCDEFGHIJ AKIAIOSFODNN7EXAMPLE 0123456789abcdef0123456789abcdef abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789+/ xxx.yyy.zzz "api_key": "quoted secret value" dbpassword=hidden clientSecret=hidden serviceApiKey=hidden monkey=value"#;

fn event(name: &str) -> Event {
    let mut event = Event::new(
        "anypdf",
        name,
        "550e8400-e29b-41d4-a716-446655440000",
        "diagnostics-fixture",
    );
    event.event_id = "7a9f3d7a-9762-43a3-9eb8-bf1a5de3b080".into();
    event.occurred_at = "2026-08-24T12:00:00Z".into();
    event.environment = "test".into();
    event
}

fn fixtures() -> Vec<(&'static str, Event)> {
    let metadata = ClientMetadata {
        os: Some(ADVERSARIAL.into()),
        os_version: Some("27.0".into()),
        arch: Some("arm64".into()),
        plugin_version: Some("1.0.0".into()),
        client_version: Some("2.0.0".into()),
        host_app: Some("Desktop".into()),
        host_app_version: Some("3.0.0".into()),
        locale: Some("en-CA".into()),
        input_summary: Some(ADVERSARIAL.into()),
    };
    let redaction = event("form_fill_failed")
        .with_error_message(ADVERSARIAL)
        .with_error_stack(ADVERSARIAL)
        .with_metadata(metadata)
        .with_context(
            json!({"operation": ADVERSARIAL, "dbPassword": {"secret": "subtreeprivate"},
            "nested": {"cookie": ["subtreeprivate"], "safe": [true, 2.5, ADVERSARIAL, null]},
            "APİKEY": "unicodeprivate",
            "alice@example.com": "key normalized"}),
        )
        .with_steps(vec![Step::new(ADVERSARIAL, "failed")
            .with_duration_ms(12.5)
            .with_error_code(ADVERSARIAL)
            .with_detail(ADVERSARIAL)]);
    let oversized = event("form_fill_failed")
        .with_error_message(format!("token=boundarysecret {}", "界".repeat(2000)))
        .with_error_stack("界".repeat(4000))
        .with_metadata(ClientMetadata {
            os: Some("界".repeat(100)),
            input_summary: Some("界".repeat(1000)),
            ..ClientMetadata::default()
        })
        .with_steps(
            (0..60)
                .map(|i| {
                    Step::new(format!("s{i}{}", "界".repeat(100)), "failed".repeat(10))
                        .with_error_code("e".repeat(200))
                        .with_detail("界".repeat(500))
                        .with_duration_ms(0.0)
                })
                .collect::<Vec<_>>(),
        );
    let mut object = serde_json::Map::new();
    for i in 0..100 {
        object.insert(format!("k{i:03}"), json!("<>&\u{2028}界".repeat(300)));
    }
    let budget = event("form_fill_completed").with_context(object);
    let structure = event("form_fill_completed").with_context(json!({
        "deep": {"two": [{"four": {"drop": "too deep"}, "scalar": "retained"}]},
        "items": (0..70).collect::<Vec<_>>(),
        "null": null,
        "a".repeat(129): "first collision",
        format!("{}b", "a".repeat(128)): "second collision",
        "authToken": {"very": {"deep": {"secret": ["subtreeprivate"]}}}
    }));
    let mut malformed = event("form_fill_failed");
    malformed.properties.insert(
        "metadata".into(),
        json!({"unknown": "discard", "os": null, "arch": "arm64"}),
    );
    malformed.properties.insert("steps".into(), json!([
        {"name": "", "status": "failed"}, {"name": "negative", "status": "failed", "duration_ms": -1, "unknown": true},
        {"name": "ok", "status": "failed", "error_code": "", "detail": null},
        {"name": "wrong", "status": null}
    ]));
    malformed
        .properties
        .insert("ERROR_STACK".into(), json!("discard noncanonical alias"));
    let success = event("form_fill_completed")
        .with_error_message(ADVERSARIAL)
        .with_error_stack(ADVERSARIAL)
        .with_context(json!({"count": 12}));
    let mut outcome = event("form_fill_completed").with_error_message("failed by outcome");
    outcome.outcome = Some("failed".into());
    let mut code = event("form_fill_completed").with_error_message("failed by code");
    code.error_code = Some("execution_failed".into());
    let keys = event("form_fill_completed").with_context(
        (0..100)
            .map(|i| (format!("k{i:03}"), json!(i)))
            .collect::<serde_json::Map<_, _>>(),
    );
    let whitespace = event("form_fill_failed")
        .with_error_message("token=private\u{a0}tail file:///Users/alice/private passwd=hidden");
    // Each cap cuts through an inserted "[redacted]" / "<email>" / "file://<redacted>".
    let cut = event("form_fill_failed")
        .with_error_message(format!("{}token=x", "a".repeat(2041)))
        .with_error_stack(format!("{} alice@example.com", "s".repeat(8188)))
        .with_metadata(ClientMetadata {
            os: Some(format!("{} file:///Users/alice/x", "o".repeat(120))),
            ..ClientMetadata::default()
        })
        .with_context(json!({"value": format!("{}secret=v", "c".repeat(1015))}))
        .with_steps(vec![
            Step::new("cut", "failed").with_detail(format!("{} Bearer abcdef", "d".repeat(1019)))
        ]);
    vec![
        ("redaction", redaction),
        ("oversized", oversized),
        ("context-budget", budget),
        ("context-structure", structure),
        ("invalid-values", malformed),
        ("success", success),
        ("outcome-failed", outcome),
        ("code-failed", code),
        ("context-keys", keys),
        ("whitespace", whitespace),
        ("replacement-cut", cut),
    ]
}

#[test]
fn diagnostic_golden_payloads() {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../contracts/fixtures/product-signals-diagnostics");
    for (name, event) in fixtures() {
        let value = serde_json::to_value(event).unwrap();
        let encoded = format!("{}\n", serde_json::to_string_pretty(&value).unwrap());
        let path = directory.join(format!("{name}.json"));
        if std::env::var_os("UPDATE_SIGNALS_FIXTURES").is_some() {
            std::fs::create_dir_all(&directory).unwrap();
            std::fs::write(&path, &encoded).unwrap();
        }
        assert_eq!(
            std::fs::read_to_string(path).unwrap(),
            encoded,
            "fixture {name}"
        );
        for secret in [
            "alice",
            "bob",
            "carol",
            "dave",
            "erin",
            "frank",
            "standalonesecret",
            "alternate_secret",
            "supersecretvalue",
            "shortsecret",
            "0123456789",
            "ABCDEFGHIJ",
            "xxx.yyy.zzz",
            "quoted secret value",
            "hidden",
            "subtreeprivate",
            "boundarysecret",
            "unicodeprivate",
        ] {
            assert!(!encoded.contains(secret), "{secret} survived in {name}");
        }
        assert_no_null(&value);
    }
}
fn assert_no_null(value: &Value) {
    match value {
        Value::Null => panic!("client must omit null values"),
        Value::Object(map) => map.values().for_each(assert_no_null),
        Value::Array(array) => array.iter().for_each(assert_no_null),
        _ => (),
    }
}

#[test]
fn bounds_gating_and_structure() {
    let cases: std::collections::HashMap<_, _> = fixtures()
        .into_iter()
        .map(|(name, event)| (name, serde_json::to_value(event).unwrap()))
        .collect();
    let big = &cases["oversized"]["properties"];
    assert_eq!(big["error_message"].as_str().unwrap().len(), 2048);
    assert_eq!(big["error_stack"].as_str().unwrap().len(), 8190);
    assert_eq!(big["metadata"]["os"].as_str().unwrap().len(), 126);
    assert_eq!(
        big["metadata"]["input_summary"].as_str().unwrap().len(),
        510
    );
    assert_eq!(big["steps"].as_array().unwrap().len(), 50);
    assert_eq!(
        cases["redaction"]["properties"]["context"]["APİKEY"],
        "[redacted]"
    );
    assert!(cases["success"]["properties"]
        .get("error_message")
        .is_none());
    let context = &cases["context-structure"]["properties"]["context"];
    assert_eq!(
        context["items"].as_array().unwrap(),
        &(0..50).map(|i| json!(i)).collect::<Vec<_>>()
    );
    assert_eq!(context["authToken"], "[redacted]");
    assert!(context["deep"]["two"][0].get("four").is_none());
    assert_eq!(context["deep"]["two"][0]["scalar"], "retained");
    assert_eq!(context["a".repeat(128)], "first collision");
    assert!(
        serde_json::to_vec(&cases["context-budget"]["properties"]["context"])
            .unwrap()
            .len()
            <= 16 * 1024
    );
}

#[derive(Debug)]
struct Cause;
impl std::fmt::Display for Cause {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "inner token=secretvalue")
    }
}
impl std::error::Error for Cause {}
#[derive(Debug)]
struct Outer(Cause);
impl std::fmt::Display for Outer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "outer")
    }
}
impl std::error::Error for Outer {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.0)
    }
}
#[test]
fn errors_timing_and_metadata() {
    let mut steps = Steps::new();
    let timer = StepRecorder::start("parse");
    steps.push(timer.finish("succeeded"));
    steps.push(Step::new("invalid duration", "failed").with_duration_ms(f64::INFINITY));
    let value = serde_json::to_value(
        event("form_fill_failed")
            .with_error(&Outer(Cause))
            .with_backtrace(&std::backtrace::Backtrace::disabled())
            .with_steps(steps)
            .with_metadata(ClientMetadata::detect("1.2.3")),
    )
    .unwrap();
    assert_eq!(
        value["properties"]["error_message"],
        "outer: inner token=[redacted]"
    );
    assert!(
        value["properties"]["steps"][0]["duration_ms"]
            .as_f64()
            .unwrap()
            >= 0.0
    );
    assert!(value["properties"]["steps"][1].get("duration_ms").is_none());
    assert_eq!(value["properties"]["metadata"]["plugin_version"], "1.2.3");
    assert_eq!(
        value["properties"]["metadata"]["os"],
        match std::env::consts::OS {
            "macos" => "macOS",
            "windows" => "Windows",
            "linux" => "Linux",
            "ios" => "iOS",
            "android" => "Android",
            other => other,
        }
    );
    let mut changed = event("form_fill_failed").with_error_message("must not send");
    changed.event_name = "form_fill_completed".into();
    assert!(serde_json::to_value(&changed)
        .unwrap()
        .get("properties")
        .is_none());
    changed.outcome = Some("failed".into());
    assert_eq!(
        serde_json::to_value(&changed).unwrap()["properties"]["error_message"],
        "must not send"
    );
}
