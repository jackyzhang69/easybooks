//! Inspect a safe diagnostic event locally without credentials or network I/O.
use jz_plugin_common::signals::{ClientMetadata, Event, StepRecorder, Steps};
use serde_json::json;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let timer = StepRecorder::start("parse");
    let error =
        std::io::Error::other("parse failed at /Users/example/plugin/input: token=example-secret");
    let mut steps = Steps::new();
    steps.push(
        timer
            .finish("failed")
            .with_error_code("parse_failed")
            .with_detail(error.to_string()),
    );
    let event = Event::new("anypdf", "form_fill_failed", "", "local-example")
        .with_error(&error)
        .with_backtrace(&std::backtrace::Backtrace::capture())
        .with_metadata(ClientMetadata::detect(env!("CARGO_PKG_VERSION")))
        .with_context(json!({"operation": "parse", "field_count": 12, "apiKey": "example-secret"}))
        .with_steps(steps);
    println!("{}", serde_json::to_string_pretty(&event)?);
    Ok(())
}
