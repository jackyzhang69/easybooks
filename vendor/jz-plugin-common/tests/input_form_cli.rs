use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Output, Stdio};
use std::time::Duration;

const BIN: &str = env!("CARGO_BIN_EXE_jz-input-form");

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/input_form")
        .join(name)
}

fn run(args: &[&str]) -> Output {
    Command::new(BIN)
        .args(args)
        .output()
        .expect("jz-input-form starts")
}

fn path_arg(path: &Path) -> &str {
    path.to_str().expect("test paths are UTF-8")
}

fn error_code(output: &Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let line = stderr.lines().next().expect("one stderr line");
    let value: Value = serde_json::from_str(line).expect("stderr line is JSON");
    assert_eq!(value["ok"], json!(false));
    value["error"]["code"]
        .as_str()
        .expect("error code is a string")
        .to_owned()
}

fn small_model(dir: &Path) -> PathBuf {
    let model = json!({
        "schema": "jz.input_form.v1",
        "session_id": "cli-test",
        "form_name": "CLI test",
        "product": "Test",
        "return_note": "",
        "expires_at": null,
        "skip_target": null,
        "fields": [
            {"path": "name", "label": "Name", "control": {"kind": "text"}, "group": "g"},
            {"path": "city", "label": "City", "control": {"kind": "text"}, "group": "g"}
        ],
        "groups": [{"key": "g", "name": "About you", "row": null, "context": []}],
        "rules": [],
        "known": {},
        "manual": [],
        "skipped": []
    });
    let path = dir.join("model.json");
    std::fs::write(&path, serde_json::to_vec(&model).expect("model serialises"))
        .expect("model is written");
    path
}

struct Served {
    child: Child,
    stdout: BufReader<ChildStdout>,
    port: u16,
    base: String,
}

impl Drop for Served {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn start_serve(source: &Path, extra: &[&str]) -> Served {
    let mut child = Command::new(BIN)
        .arg("serve")
        .arg(source)
        .args(["--timeout", "60"])
        .args(extra)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("jz-input-form serve starts");
    let mut stdout = BufReader::new(child.stdout.take().expect("stdout is piped"));
    let mut first = String::new();
    stdout.read_line(&mut first).expect("first line is read");
    let line: Value = serde_json::from_str(first.trim()).expect("first line is JSON");
    assert_eq!(line["ok"], json!(true));
    assert_eq!(line["status"], json!("serving"));
    assert_eq!(line["session_id"], json!("cli-test"));
    assert!(line["expires_at"].is_string());
    let url = line["url"].as_str().expect("url is a string");
    let rest = url
        .strip_prefix("http://127.0.0.1:")
        .expect("url is on loopback");
    let (port, base) = rest.split_once('/').expect("url has a path");
    Served {
        child,
        stdout,
        port: port.parse().expect("port is numeric"),
        base: format!("/{base}"),
    }
}

/// Returns (status, body).
fn http(port: u16, raw: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("server is listening");
    stream
        .set_read_timeout(Some(Duration::from_secs(20)))
        .expect("read timeout is set");
    stream
        .write_all(raw.as_bytes())
        .expect("request is written");
    let mut response = Vec::new();
    stream.read_to_end(&mut response).expect("response is read");
    let text = String::from_utf8(response).expect("response is UTF-8");
    let (head, body) = text.split_once("\r\n\r\n").expect("response has a head");
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .expect("status line has a code");
    (status, body.to_owned())
}

fn get_page(served: &Served) -> (u16, String) {
    http(
        served.port,
        &format!(
            "GET {} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n",
            served.base, served.port
        ),
    )
}

fn post_send(served: &Served, body: &Value) -> (u16, Value) {
    let body = body.to_string();
    let (status, text) = http(
        served.port,
        &format!(
            "POST {}/send HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            served.base,
            served.port,
            body.len()
        ),
    );
    (status, serde_json::from_str(&text).expect("reply is JSON"))
}

/// Wait for the process, returning its exit code and remaining stdout.
fn finish(mut served: Served) -> (i32, String) {
    let mut rest = String::new();
    served
        .stdout
        .read_to_string(&mut rest)
        .expect("stdout drains");
    let status = served.child.wait().expect("process exits");
    (status.code().expect("process exited normally"), rest)
}

#[cfg(unix)]
fn assert_private(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(path)
        .expect("file exists")
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600, "{}", path.display());
}

#[cfg(not(unix))]
fn assert_private(_path: &Path) {}

#[test]
fn render_bridge_fixture_prints_a_page() {
    let output = run(&[
        "render",
        path_arg(&fixture("bridge-application-requirements.json")),
    ]);
    assert_eq!(output.status.code(), Some(0));
    let html = String::from_utf8(output.stdout).expect("page is UTF-8");
    assert!(html.contains("jzf-send"));
}

#[test]
fn render_inline_of_a_local_only_model_is_refused() {
    let output = run(&[
        "render",
        path_arg(&fixture("anyweb-ee-requirements.json")),
        "--shape",
        "inline",
    ]);
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert_eq!(error_code(&output), "shape_not_allowed");
}

#[test]
fn usage_errors_exit_two() {
    let dir = tempfile::tempdir().expect("temp dir");
    let source = small_model(dir.path());
    let source = path_arg(&source);
    let answers = dir.path().join("a.json");
    let answers = path_arg(&answers);
    for args in [
        vec!["render", source, "--shape", "link"],
        vec!["render", source, "--shape", "pdf"],
        vec!["render", source, "--bogus", "1"],
        vec![
            "serve",
            source,
            "--mode",
            "review",
            "--answers-out",
            answers,
        ],
        vec!["serve", source],
        vec!["serve", source, "--answers-out", answers, "--timeout", "5"],
        vec!["frobnicate", source],
    ] {
        let output = run(&args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert_eq!(error_code(&output), "usage", "{args:?}");
    }
    let output = run(&["render", path_arg(&dir.path().join("missing.json"))]);
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(error_code(&output), "source_unreadable");
}

#[test]
fn model_fill_missing_moves_an_answered_path_into_answered() {
    let dir = tempfile::tempdir().expect("temp dir");
    let source = small_model(dir.path());
    let data = dir.path().join("data.json");
    std::fs::write(&data, r#"{"name": "Ada"}"#).expect("data is written");

    let output = run(&[
        "model",
        path_arg(&source),
        "--mode",
        "fill_missing",
        "--data",
        path_arg(&data),
    ]);
    assert_eq!(output.status.code(), Some(0));
    let model: Value = serde_json::from_slice(&output.stdout).expect("model is JSON");
    assert_eq!(model["mode"], json!("fill_missing"));
    let answered: Vec<&str> = model["answered"]
        .as_array()
        .expect("answered is an array")
        .iter()
        .map(|entry| entry["path"].as_str().expect("path is a string"))
        .collect();
    assert_eq!(answered, ["name"]);
    let remaining: Vec<&str> = model["fields"]
        .as_array()
        .expect("fields is an array")
        .iter()
        .map(|field| field["path"].as_str().expect("path is a string"))
        .collect();
    assert_eq!(remaining, ["city"]);
}

#[test]
fn serve_writes_answers_file_privately_and_refuses_overwrite() {
    let dir = tempfile::tempdir().expect("temp dir");
    let source = small_model(dir.path());
    let answers = dir.path().join("answers.json");

    let served = start_serve(&source, &["--answers-out", path_arg(&answers)]);
    let (status, page) = get_page(&served);
    assert_eq!(status, 200);
    assert!(page.contains("jzf-send"));
    let (status, reply) = post_send(&served, &json!({"values": {"name": "Ada Lovelace"}}));
    assert_eq!(status, 200);
    assert_eq!(reply["sent"], json!(true));
    assert_eq!(reply["summary"]["answered"], json!(1));
    let (code, rest) = finish(served);
    assert_eq!(code, 0);
    let last: Value = serde_json::from_str(rest.trim()).expect("final line is JSON");
    assert_eq!(last["status"], json!("sent"));
    assert_eq!(last["answered"], json!(1));
    assert!(!rest.contains("Ada"));

    let written: Value =
        serde_json::from_slice(&std::fs::read(&answers).expect("answers file exists"))
            .expect("answers file is JSON");
    assert_eq!(written, json!({"name": "Ada Lovelace"}));
    assert_private(&answers);

    let output = run(&[
        "serve",
        path_arg(&source),
        "--answers-out",
        path_arg(&answers),
    ]);
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert_eq!(error_code(&output), "output_exists");
}

#[test]
fn serve_rejects_a_bad_send_and_writes_answers_dir_with_refs() {
    let dir = tempfile::tempdir().expect("temp dir");
    let source = small_model(dir.path());
    let out_dir = dir.path().join("answers");
    std::fs::create_dir(&out_dir).expect("answers dir is created");

    let served = start_serve(&source, &["--answers-dir", path_arg(&out_dir)]);
    let (status, reply) = post_send(&served, &json!({"values": {"nowhere": "x"}}));
    assert_eq!(status, 409);
    assert_eq!(reply["sent"], json!(false));
    assert_eq!(reply["issues"][0]["code"], json!("unknown_field"));
    assert!(reply["model"]["fields"].is_array());
    assert!(!out_dir.join("refs.json").exists());

    let (status, reply) = post_send(&served, &json!({"values": {"city": "Paris"}}));
    assert_eq!(status, 200);
    assert_eq!(reply["sent"], json!(true));
    let (code, rest) = finish(served);
    assert_eq!(code, 0);
    assert!(!rest.contains("Paris"));

    let refs: Value =
        serde_json::from_slice(&std::fs::read(out_dir.join("refs.json")).expect("refs exist"))
            .expect("refs are JSON");
    let city_file = PathBuf::from(refs["city"].as_str().expect("city ref is a path"));
    assert!(city_file.is_absolute());
    assert!(city_file.extension().is_some_and(|ext| ext == "json"));
    assert_eq!(
        city_file.parent(),
        Some(out_dir.canonicalize().expect("dir resolves").as_path())
    );
    assert_eq!(
        std::fs::read_to_string(&city_file).expect("city file exists"),
        r#""Paris""#
    );
    assert_eq!(refs.as_object().expect("refs is an object").len(), 1);
    assert_private(&city_file);
    assert_private(&out_dir.join("refs.json"));
}
