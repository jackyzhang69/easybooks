//! `jz-input-form`: render, inspect or serve a generated input page from one
//! requirements document (JSON Schema, AnyWeb, Bridge or the unified model).

use jz_plugin_common::input_form::{server, sources, Prepared};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

const HELP: &str = "\
jz-input-form render <source.json> [--data F] [--hints F] [--mode complete|fill_missing|review] [--shape inline|link|form] [--base /s/<id>] [--out F]
jz-input-form model  <source.json> [--data F] [--hints F] [--mode complete|fill_missing|review]
jz-input-form serve  <source.json> [--data F] [--hints F] [--mode complete|fill_missing] (--answers-out FILE | --answers-dir DIR) [--timeout SECONDS]
jz-input-form --help | --version
";

const COMMON_OPTIONS: [&str; 3] = ["--data", "--hints", "--mode"];
const RENDER_OPTIONS: [&str; 3] = ["--shape", "--base", "--out"];
const SERVE_OPTIONS: [&str; 3] = ["--answers-out", "--answers-dir", "--timeout"];

const DEFAULT_TIMEOUT_SECONDS: u64 = 3600;
const MIN_TIMEOUT_SECONDS: u64 = 60;
const MAX_TIMEOUT_SECONDS: u64 = 86_400;

struct CliError {
    code: &'static str,
    message: String,
}

impl CliError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    fn usage(message: impl Into<String>) -> Self {
        Self::new("usage", message)
    }

    fn io(context: &str, error: &io::Error) -> Self {
        Self::new("io", format!("{context}: {error}"))
    }

    fn exit_code(&self) -> u8 {
        if self.code == "io" {
            1
        } else {
            2
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            eprintln!(
                "{}",
                json!({"ok": false, "error": {"code": error.code, "message": error.message}})
            );
            ExitCode::from(error.exit_code())
        }
    }
}

struct Args {
    command: String,
    source: String,
    options: BTreeMap<&'static str, String>,
}

impl Args {
    fn option(&self, name: &str) -> Option<&str> {
        self.options.get(name).map(String::as_str)
    }
}

fn run(args: &[String]) -> Result<u8, CliError> {
    let Some(first) = args.first() else {
        return Err(CliError::usage(
            "a command is required: render, model or serve (see --help)",
        ));
    };
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        print_stdout(HELP)?;
        return Ok(0);
    }
    if first == "--version" || first == "-V" {
        print_stdout(&format!("jz-input-form {}\n", env!("CARGO_PKG_VERSION")))?;
        return Ok(0);
    }

    let args = parse_args(args)?;
    match args.command.as_str() {
        "render" => render(&args).map(|()| 0),
        "model" => model(&args).map(|()| 0),
        _ => serve(&args),
    }
}

fn parse_args(raw: &[String]) -> Result<Args, CliError> {
    let command = raw[0].as_str();
    if !matches!(command, "render" | "model" | "serve") {
        return Err(CliError::usage(format!(
            "unknown command {command:?}; expected render, model or serve"
        )));
    }
    let mut allowed: Vec<&'static str> = COMMON_OPTIONS.to_vec();
    match command {
        "render" => allowed.extend(RENDER_OPTIONS),
        "serve" => allowed.extend(SERVE_OPTIONS),
        _ => {}
    }

    let mut source = None;
    let mut options = BTreeMap::new();
    let mut rest = raw[1..].iter();
    while let Some(arg) = rest.next() {
        if arg.starts_with("--") {
            let Some(name) = allowed.iter().find(|name| **name == arg.as_str()) else {
                return Err(CliError::usage(format!(
                    "unknown option {arg} for {command}"
                )));
            };
            let Some(value) = rest.next() else {
                return Err(CliError::usage(format!("{arg} needs a value")));
            };
            if options.insert(*name, value.clone()).is_some() {
                return Err(CliError::usage(format!("{arg} was given twice")));
            }
        } else if source.replace(arg.clone()).is_some() {
            return Err(CliError::usage(format!("unexpected argument {arg:?}")));
        }
    }
    let Some(source) = source else {
        return Err(CliError::usage(format!("{command} needs a <source.json>")));
    };
    let args = Args {
        command: command.to_owned(),
        source,
        options,
    };
    validate_options(&args)?;
    Ok(args)
}

fn validate_options(args: &Args) -> Result<(), CliError> {
    if let Some(mode) = args.option("--mode") {
        if !matches!(mode, "complete" | "fill_missing" | "review") {
            return Err(CliError::usage(
                "--mode must be complete, fill_missing or review",
            ));
        }
        if mode == "review" && args.command == "serve" {
            return Err(CliError::usage(
                "serve does not support --mode review; use render",
            ));
        }
    }
    match args.command.as_str() {
        "render" => {
            let shape = args.option("--shape").unwrap_or("inline");
            if !matches!(shape, "inline" | "link" | "form") {
                return Err(CliError::usage("--shape must be inline, link or form"));
            }
            match (shape, args.option("--base")) {
                ("link", None) => {
                    return Err(CliError::usage("--shape link requires --base /s/<id>"))
                }
                ("link", Some(_)) | (_, None) => {}
                (_, Some(_)) => {
                    return Err(CliError::usage("--base is only valid with --shape link"))
                }
            }
        }
        "serve" => {
            match (args.option("--answers-out"), args.option("--answers-dir")) {
                (Some(_), None) | (None, Some(_)) => {}
                _ => {
                    return Err(CliError::usage(
                        "serve needs exactly one of --answers-out FILE or --answers-dir DIR",
                    ))
                }
            }
            timeout_seconds(args)?;
        }
        _ => {}
    }
    Ok(())
}

fn timeout_seconds(args: &Args) -> Result<u64, CliError> {
    let Some(raw) = args.option("--timeout") else {
        return Ok(DEFAULT_TIMEOUT_SECONDS);
    };
    match raw.parse::<u64>() {
        Ok(seconds) if (MIN_TIMEOUT_SECONDS..=MAX_TIMEOUT_SECONDS).contains(&seconds) => {
            Ok(seconds)
        }
        _ => Err(CliError::usage(format!(
            "--timeout must be {MIN_TIMEOUT_SECONDS} to {MAX_TIMEOUT_SECONDS} seconds"
        ))),
    }
}

fn read_json(path: &str, what: &str) -> Result<Value, CliError> {
    let bytes = fs::read(path).map_err(|error| {
        CliError::new(
            "source_unreadable",
            format!("{what} could not be read: {error}"),
        )
    })?;
    serde_json::from_slice(&bytes).map_err(|error| {
        CliError::new(
            "source_invalid",
            format!("{what} is not valid JSON: {error}"),
        )
    })
}

fn build_model(args: &Args, expires_at: Option<&str>) -> Result<Prepared, CliError> {
    let document = read_json(&args.source, "source")?;
    let data = args
        .option("--data")
        .map(|path| read_json(path, "--data"))
        .transpose()?;
    let hints = args
        .option("--hints")
        .map(|path| read_json(path, "--hints"))
        .transpose()?;
    let options = sources::Options {
        data: data.as_ref(),
        mode: args.option("--mode"),
        hints: hints.as_ref(),
    };
    let mut raw = sources::read(&document, &options)
        .map_err(|error| CliError::new("source_invalid", error.to_string()))?;
    if let (Some(expires_at), Some(object)) = (expires_at, raw.as_object_mut()) {
        object.insert(
            "expires_at".to_owned(),
            Value::String(expires_at.to_owned()),
        );
    }
    Prepared::new(raw).map_err(|error| CliError::new("model_invalid", error.to_string()))
}

fn print_stdout(text: &str) -> Result<(), CliError> {
    let mut stdout = io::stdout().lock();
    stdout
        .write_all(text.as_bytes())
        .and_then(|()| stdout.flush())
        .map_err(|error| CliError::io("stdout could not be written", &error))
}

fn render(args: &Args) -> Result<(), CliError> {
    let prepared = build_model(args, None)?;
    let html = match args.option("--shape").unwrap_or("inline") {
        "inline" => prepared
            .inline_fragment()
            .map_err(|error| CliError::new("shape_not_allowed", error.to_string()))?,
        "link" => prepared
            .link_page(args.option("--base").unwrap_or_default())
            .map_err(|error| CliError::usage(error.to_string()))?,
        _ => prepared.form_markup(),
    };
    match args.option("--out") {
        Some(path) => fs::write(path, html)
            .map_err(|error| CliError::io("--out could not be written", &error)),
        None => print_stdout(&html),
    }
}

fn model(args: &Args) -> Result<(), CliError> {
    let prepared = build_model(args, None)?;
    let mut text = serde_json::to_string_pretty(prepared.as_value())
        .map_err(|error| CliError::new("model_invalid", error.to_string()))?;
    text.push('\n');
    print_stdout(&text)
}

enum Sink {
    File(PathBuf),
    Dir(PathBuf),
}

struct Outcome {
    answered: usize,
    skipped: Vec<String>,
    location: Map<String, Value>,
}

struct FormSession<'a> {
    prepared: &'a Prepared,
    page: String,
    deadline: Instant,
    sink: &'a Sink,
    outcome: Option<Outcome>,
}

impl FormSession<'_> {
    fn model_value(&self) -> Value {
        self.prepared.as_value().clone()
    }

    fn write_answers(&self, values: &Map<String, Value>) -> io::Result<Map<String, Value>> {
        let mut location = Map::new();
        match self.sink {
            Sink::File(path) => {
                let bytes = serde_json::to_vec(values).map_err(io::Error::other)?;
                write_new(path, &bytes)?;
                location.insert(
                    "answers_file".to_owned(),
                    Value::String(path.to_string_lossy().into_owned()),
                );
            }
            Sink::Dir(dir) => {
                let fields = self.prepared.as_value()["fields"]
                    .as_array()
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                let mut planned: Vec<(PathBuf, Vec<u8>)> = Vec::new();
                let mut refs = Map::new();
                for (index, field) in fields.iter().enumerate() {
                    let Some(path) = field["path"].as_str() else {
                        continue;
                    };
                    let Some(value) = values.get(path) else {
                        continue;
                    };
                    let file = dir.join(format!("{}.json", index + 1));
                    refs.insert(
                        path.to_owned(),
                        Value::String(file.to_string_lossy().into_owned()),
                    );
                    planned.push((file, serde_json::to_vec(value).map_err(io::Error::other)?));
                }
                let refs_file = dir.join("refs.json");
                planned.push((
                    refs_file.clone(),
                    serde_json::to_vec(&refs).map_err(io::Error::other)?,
                ));

                let mut created: Vec<&Path> = Vec::new();
                for (path, bytes) in &planned {
                    match write_new(path, bytes) {
                        Ok(()) => created.push(path),
                        Err(error) => {
                            if error.kind() != io::ErrorKind::AlreadyExists {
                                let _ = fs::remove_file(path);
                            }
                            for file in created {
                                let _ = fs::remove_file(file);
                            }
                            return Err(error);
                        }
                    }
                }
                location.insert(
                    "answers_dir".to_owned(),
                    Value::String(dir.to_string_lossy().into_owned()),
                );
                location.insert(
                    "refs_file".to_owned(),
                    Value::String(refs_file.to_string_lossy().into_owned()),
                );
            }
        }
        Ok(location)
    }
}

impl server::Session for FormSession<'_> {
    fn alive(&mut self) -> bool {
        Instant::now() < self.deadline
    }

    fn page(&mut self) -> Result<Vec<u8>, server::Reply> {
        Ok(self.page.clone().into_bytes())
    }

    fn check(&mut self, values: &Value, skipped: Option<&Value>) -> server::Reply {
        let mut body = json!({"complete": true, "model": self.model_value()});
        if let Err(issues) = self.prepared.accept(values, skipped) {
            body["complete"] = Value::Bool(false);
            body["issues"] = issues.iter().map(|issue| issue.to_json()).collect();
        }
        server::Reply { status: 200, body }
    }

    fn send(&mut self, values: &Value, skipped: Option<&Value>) -> (server::Reply, bool) {
        let accepted = match self.prepared.accept(values, skipped) {
            Ok(accepted) => accepted,
            Err(issues) => {
                let issues: Vec<Value> = issues.iter().map(|issue| issue.to_json()).collect();
                return (
                    server::Reply {
                        status: 409,
                        body: json!({
                            "sent": false,
                            "model": self.model_value(),
                            "issues": issues,
                        }),
                    },
                    false,
                );
            }
        };
        match self.write_answers(&accepted.values) {
            Ok(location) => {
                let manual = self.prepared.as_value()["manual"]
                    .as_array()
                    .map_or(0, Vec::len);
                let reply = server::Reply {
                    status: 200,
                    body: json!({
                        "sent": true,
                        "summary": {
                            "answered": accepted.values.len(),
                            "skipped": accepted.skipped.len(),
                            "manual": manual,
                        },
                    }),
                };
                self.outcome = Some(Outcome {
                    answered: accepted.values.len(),
                    skipped: accepted.skipped,
                    location,
                });
                (reply, true)
            }
            Err(error) => {
                let (status, code) = if error.kind() == io::ErrorKind::AlreadyExists {
                    (409, "output_exists")
                } else {
                    (500, "io")
                };
                (
                    server::Reply {
                        status,
                        body: json!({"sent": false, "error": code}),
                    },
                    false,
                )
            }
        }
    }
}

/// Create a new file (never overwrite), readable only by the owner on Unix.
fn write_new(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    file.flush()
}

fn output_exists(path: &Path) -> CliError {
    CliError::new(
        "output_exists",
        format!("{} already exists; it is never overwritten", path.display()),
    )
}

fn resolve_sink(args: &Args) -> Result<Sink, CliError> {
    if let Some(file) = args.option("--answers-out") {
        let path = PathBuf::from(file);
        if fs::symlink_metadata(&path).is_ok() {
            return Err(output_exists(&path));
        }
        let parent = match path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent,
            _ => Path::new("."),
        };
        if !parent.is_dir() {
            return Err(CliError::usage(
                "--answers-out needs an existing parent directory",
            ));
        }
        return Ok(Sink::File(path));
    }
    let dir = PathBuf::from(args.option("--answers-dir").unwrap_or_default());
    let dir = dir
        .canonicalize()
        .ok()
        .filter(|dir| dir.is_dir())
        .ok_or_else(|| CliError::usage("--answers-dir must be an existing directory"))?;
    let refs = dir.join("refs.json");
    if fs::symlink_metadata(&refs).is_ok() {
        return Err(output_exists(&refs));
    }
    Ok(Sink::Dir(dir))
}

fn serve(args: &Args) -> Result<u8, CliError> {
    let sink = resolve_sink(args)?;
    let timeout = timeout_seconds(args)?;
    let deadline = Instant::now() + Duration::from_secs(timeout);
    let expires_at = (chrono::Utc::now() + chrono::Duration::seconds(timeout as i64))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let prepared = build_model(args, Some(&expires_at))?;

    let token = server::new_token();
    let base_path = format!("/s/{token}");
    let page = prepared
        .link_page(&base_path)
        .map_err(|error| CliError::new("model_invalid", error.to_string()))?;
    let (listener, port) = server::bind()
        .map_err(|error| CliError::io("the loopback server could not start", &error))?;

    let announce = json!({
        "ok": true,
        "status": "serving",
        "url": format!("http://127.0.0.1:{port}{base_path}"),
        "session_id": prepared.as_value()["session_id"],
        "expires_at": expires_at,
    });
    print_stdout(&format!("{announce}\n"))?;

    let mut session = FormSession {
        prepared: &prepared,
        page,
        deadline,
        sink: &sink,
        outcome: None,
    };
    match server::serve(listener, port, &base_path, &mut session) {
        server::End::Sent => {
            let Some(outcome) = session.outcome.take() else {
                return Err(CliError::new("io", "the answers were not written"));
            };
            let mut line = json!({
                "ok": true,
                "status": "sent",
                "answered": outcome.answered,
                "skipped": outcome.skipped,
            });
            if let Some(object) = line.as_object_mut() {
                object.extend(outcome.location);
            }
            print_stdout(&format!("{line}\n"))?;
            Ok(0)
        }
        server::End::Stopped => {
            print_stdout(&format!("{}\n", json!({"ok": true, "status": "expired"})))?;
            Ok(3)
        }
    }
}
