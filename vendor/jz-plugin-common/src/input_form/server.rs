//! Product-neutral local loopback server for a generated input page.
//!
//! Binds `127.0.0.1:0` only, serves one session under a caller-chosen base
//! path (`/s/<token>`), rejects foreign `Host` and `Origin` headers with `403`,
//! and stops as soon as the session reports it is finished or no longer alive.
//! Products supply the page and the answer handling through [`Session`].

use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread;
use std::time::{Duration, Instant};

const MAX_HEADER_BYTES: usize = 16 * 1024;
const MAX_BODY_BYTES: usize = 1024 * 1024;
const IO_TIMEOUT: Duration = Duration::from_secs(5);
const ACCEPT_POLL: Duration = Duration::from_millis(200);
const CSP: &str = "default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; connect-src 'self'; form-action 'none'; base-uri 'none'";

/// A JSON reply: HTTP status and body.
pub struct Reply {
    pub status: u16,
    pub body: Value,
}

/// Product-side behaviour behind the loopback routes.
pub trait Session {
    /// `false` ends serving with [`End::Stopped`].
    fn alive(&mut self) -> bool;
    /// `GET {base}`: the page, or the error reply to send instead.
    fn page(&mut self) -> Result<Vec<u8>, Reply>;
    /// `POST {base}/check`.
    fn check(&mut self, values: &Value, skipped: Option<&Value>) -> Reply;
    /// `POST {base}/send`; `true` = finished, ends serving with [`End::Sent`].
    fn send(&mut self, values: &Value, skipped: Option<&Value>) -> (Reply, bool);
}

/// Why [`serve`] returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    Sent,
    Stopped,
}

struct HttpRequest {
    method: String,
    path: String,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}

struct HttpResponse {
    status: u16,
    content_type: &'static str,
    extra_headers: Vec<(&'static str, &'static str)>,
    body: Vec<u8>,
}

/// Bind a non-blocking listener on `127.0.0.1` and return it with its port.
pub fn bind() -> std::io::Result<(TcpListener, u16)> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    listener.set_nonblocking(true)?;
    Ok((listener, port))
}

/// A 64-character lower-case hex token from two random UUIDs.
pub fn new_token() -> String {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

/// Serve `session` under `base_path` until it finishes or stops being alive.
pub fn serve(listener: TcpListener, port: u16, base_path: &str, session: &mut dyn Session) -> End {
    loop {
        if !session.alive() {
            return End::Stopped;
        }
        match listener.accept() {
            Ok((stream, _)) => {
                if handle_connection(stream, port, base_path, session) {
                    return End::Sent;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(ACCEPT_POLL);
            }
            Err(_) => {
                thread::sleep(ACCEPT_POLL);
            }
        }
    }
}

fn handle_connection(
    mut stream: TcpStream,
    port: u16,
    base_path: &str,
    session: &mut dyn Session,
) -> bool {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));

    let Some(result) = read_request(&mut stream) else {
        // Empty readiness probe connection (`url()` liveness check).
        return false;
    };
    let (response, sent) = match result {
        Ok(request) => dispatch(&request, port, base_path, session),
        Err(response) => (response, false),
    };
    let _ = write_response(&mut stream, &response);
    let _ = stream.flush();
    sent
}

fn read_request(stream: &mut TcpStream) -> Option<Result<HttpRequest, HttpResponse>> {
    let deadline = Instant::now() + IO_TIMEOUT;
    let mut buffer = Vec::new();
    let mut chunk = [0_u8; 4096];
    let header_end = loop {
        if Instant::now() >= deadline {
            return Some(Err(json_response(
                400,
                &json!({"error": "request_timeout"}),
            )));
        }
        match stream.read(&mut chunk) {
            Ok(0) if buffer.is_empty() => return None,
            Ok(0) => {
                return Some(Err(json_response(
                    400,
                    &json!({"error": "incomplete_request"}),
                )))
            }
            Ok(count) => {
                buffer.extend_from_slice(&chunk[..count]);
                if let Some(pos) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
                    break pos + 4;
                }
                if buffer.len() > MAX_HEADER_BYTES {
                    return Some(Err(json_response(
                        400,
                        &json!({"error": "headers_too_large"}),
                    )));
                }
            }
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                return if buffer.is_empty() {
                    None
                } else {
                    Some(Err(json_response(
                        400,
                        &json!({"error": "request_timeout"}),
                    )))
                };
            }
            Err(_) => return None,
        }
    };

    let header_text = match std::str::from_utf8(&buffer[..header_end - 4]) {
        Ok(text) => text,
        Err(_) => {
            return Some(Err(json_response(
                400,
                &json!({"error": "invalid_headers"}),
            )))
        }
    };
    let mut lines = header_text.split("\r\n");
    let Some(request_line) = lines.next() else {
        return Some(Err(json_response(
            400,
            &json!({"error": "invalid_request"}),
        )));
    };
    let mut parts = request_line.split_whitespace();
    let (Some(method), Some(path), Some(version)) = (parts.next(), parts.next(), parts.next())
    else {
        return Some(Err(json_response(
            400,
            &json!({"error": "invalid_request"}),
        )));
    };
    if parts.next().is_some() || !matches!(version, "HTTP/1.1" | "HTTP/1.0") {
        return Some(Err(json_response(
            400,
            &json!({"error": "invalid_request"}),
        )));
    }

    let mut headers = BTreeMap::new();
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let Some((name, value)) = line.split_once(':') else {
            return Some(Err(json_response(
                400,
                &json!({"error": "invalid_headers"}),
            )));
        };
        let key = name.trim().to_ascii_lowercase();
        let val = value.trim().to_owned();
        if key == "host" && headers.contains_key("host") {
            return Some(Err(json_response(403, &json!({"error": "forbidden"}))));
        }
        headers.insert(key, val);
    }

    let mut body = buffer[header_end..].to_vec();
    if method == "POST" {
        let Some(length_raw) = headers.get("content-length") else {
            return Some(Err(json_response(
                400,
                &json!({"error": "content_length_required"}),
            )));
        };
        let Ok(content_length) = length_raw.parse::<usize>() else {
            return Some(Err(json_response(
                400,
                &json!({"error": "invalid_content_length"}),
            )));
        };
        if content_length > MAX_BODY_BYTES || body.len() > content_length {
            return Some(Err(json_response(400, &json!({"error": "body_too_large"}))));
        }
        while body.len() < content_length {
            if Instant::now() >= deadline {
                return Some(Err(json_response(
                    400,
                    &json!({"error": "request_timeout"}),
                )));
            }
            let remaining = (content_length - body.len()).min(chunk.len());
            match stream.read(&mut chunk[..remaining]) {
                Ok(0) => {
                    return Some(Err(json_response(
                        400,
                        &json!({"error": "incomplete_body"}),
                    )))
                }
                Ok(count) => body.extend_from_slice(&chunk[..count]),
                Err(_) => {
                    return Some(Err(json_response(
                        400,
                        &json!({"error": "request_timeout"}),
                    )))
                }
            }
        }
    }

    Some(Ok(HttpRequest {
        method: method.to_owned(),
        path: path.to_owned(),
        headers,
        body,
    }))
}

fn valid_host(headers: &BTreeMap<String, String>, port: u16) -> bool {
    let Some(host) = headers.get("host") else {
        return false;
    };
    let host = host.to_ascii_lowercase();
    host == format!("127.0.0.1:{port}") || host == format!("localhost:{port}")
}

fn valid_post_headers(headers: &BTreeMap<String, String>, port: u16) -> bool {
    let Some(content_type) = headers.get("content-type") else {
        return false;
    };
    let media_type = content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    if media_type != "application/json" {
        return false;
    }
    if let Some(origin) = headers.get("origin") {
        let origin = origin.to_ascii_lowercase();
        if origin != format!("http://127.0.0.1:{port}")
            && origin != format!("http://localhost:{port}")
        {
            return false;
        }
    }
    true
}

fn dispatch(
    request: &HttpRequest,
    port: u16,
    base_path: &str,
    session: &mut dyn Session,
) -> (HttpResponse, bool) {
    if !valid_host(&request.headers, port) {
        return (json_response(403, &json!({"error": "forbidden"})), false);
    }
    if request.method == "POST" && !valid_post_headers(&request.headers, port) {
        return (json_response(403, &json!({"error": "forbidden"})), false);
    }

    let Some(rest) = request.path.strip_prefix(base_path) else {
        return (json_response(404, &json!({"error": "not_found"})), false);
    };

    match (request.method.as_str(), rest) {
        ("GET", "") => match session.page() {
            Ok(html) => (html_response(200, html), false),
            Err(reply) => (reply_response(&reply), false),
        },
        ("POST", "/check") => match parse_payload(&request.body) {
            Ok(payload) => {
                let reply = session.check(&payload["values"], payload.get("skipped"));
                (reply_response(&reply), false)
            }
            Err(response) => (response, false),
        },
        ("POST", "/send") => match parse_payload(&request.body) {
            Ok(payload) => {
                let (reply, finished) = session.send(&payload["values"], payload.get("skipped"));
                (reply_response(&reply), finished)
            }
            Err(response) => (response, false),
        },
        _ => (json_response(404, &json!({"error": "not_found"})), false),
    }
}

/// Parse a POST body; it must be a JSON object with an object `values`.
fn parse_payload(body: &[u8]) -> Result<Value, HttpResponse> {
    let payload: Value = serde_json::from_slice(body).map_err(|_| invalid_payload())?;
    if !payload.get("values").is_some_and(Value::is_object) {
        return Err(invalid_payload());
    }
    Ok(payload)
}

fn invalid_payload() -> HttpResponse {
    json_response(422, &json!({"error": "input_value_invalid", "paths": []}))
}

fn reply_response(reply: &Reply) -> HttpResponse {
    json_response(reply.status, &reply.body)
}

fn html_response(status: u16, body: Vec<u8>) -> HttpResponse {
    HttpResponse {
        status,
        content_type: "text/html; charset=utf-8",
        extra_headers: vec![
            ("Cache-Control", "no-store"),
            ("X-Content-Type-Options", "nosniff"),
            ("Referrer-Policy", "no-referrer"),
            ("Content-Security-Policy", CSP),
        ],
        body,
    }
}

fn json_response(status: u16, value: &Value) -> HttpResponse {
    HttpResponse {
        status,
        content_type: "application/json",
        extra_headers: vec![
            ("Cache-Control", "no-store"),
            ("X-Content-Type-Options", "nosniff"),
            ("Referrer-Policy", "no-referrer"),
        ],
        body: serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec()),
    }
}

fn status_reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        409 => "Conflict",
        422 => "Unprocessable Entity",
        502 => "Bad Gateway",
        _ => "Error",
    }
}

fn write_response(stream: &mut TcpStream, response: &HttpResponse) -> std::io::Result<()> {
    let mut head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n",
        response.status,
        status_reason(response.status),
        response.content_type,
        response.body.len(),
    );
    for (name, value) in &response.extra_headers {
        head.push_str(name);
        head.push_str(": ");
        head.push_str(value);
        head.push_str("\r\n");
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes())?;
    stream.write_all(&response.body)
}

#[cfg(test)]
mod tests {
    use super::{bind, new_token, serve, End, Reply, Session};
    use serde_json::{json, Value};
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::time::{Duration, Instant};

    struct FakeSession {
        deadline: Instant,
        sent_values: Option<Value>,
    }

    impl Session for FakeSession {
        fn alive(&mut self) -> bool {
            Instant::now() < self.deadline
        }

        fn page(&mut self) -> Result<Vec<u8>, Reply> {
            Ok(b"<!doctype html><title>page</title>".to_vec())
        }

        fn check(&mut self, values: &Value, _skipped: Option<&Value>) -> Reply {
            Reply {
                status: 200,
                body: json!({"complete": true, "echo": values}),
            }
        }

        fn send(&mut self, values: &Value, _skipped: Option<&Value>) -> (Reply, bool) {
            self.sent_values = Some(values.clone());
            (
                Reply {
                    status: 200,
                    body: json!({"sent": true}),
                },
                true,
            )
        }
    }

    /// Returns (status, lower-cased head, body).
    fn request(port: u16, raw: &str) -> (u16, String, String) {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("server is listening");
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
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
        (status, head.to_ascii_lowercase(), body.to_owned())
    }

    fn get(port: u16, host: &str, path: &str) -> (u16, String, String) {
        request(
            port,
            &format!("GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"),
        )
    }

    fn post(port: u16, path: &str, body: &str) -> (u16, String, String) {
        request(
            port,
            &format!(
                "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            ),
        )
    }

    #[test]
    fn loopback_server_enforces_host_token_and_routes() {
        let token = new_token();
        assert_eq!(token.len(), 64);
        assert!(token
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)));

        let (listener, port) = bind().expect("loopback listener binds");
        let base = format!("/s/{token}");
        let served_base = base.clone();
        let server = std::thread::spawn(move || {
            let mut session = FakeSession {
                deadline: Instant::now() + Duration::from_secs(30),
                sent_values: None,
            };
            let end = serve(listener, port, &served_base, &mut session);
            (end, session.sent_values)
        });

        // An empty connection is a readiness probe: no response, serving continues.
        drop(TcpStream::connect(("127.0.0.1", port)).expect("probe connects"));

        let (status, _, body) = get(port, "evil.test", &base);
        assert_eq!(status, 403);
        assert_eq!(
            serde_json::from_str::<Value>(&body).unwrap(),
            json!({"error": "forbidden"})
        );

        let local = format!("127.0.0.1:{port}");
        let (status, _, body) = get(port, &local, "/s/other");
        assert_eq!(status, 404);
        assert_eq!(
            serde_json::from_str::<Value>(&body).unwrap(),
            json!({"error": "not_found"})
        );
        let (status, _, _) = get(port, &local, &format!("{base}/unknown"));
        assert_eq!(status, 404);

        let (status, head, body) = get(port, &format!("localhost:{port}"), &base);
        assert_eq!(status, 200);
        assert!(head.contains("content-security-policy: default-src 'none'"));
        assert!(head.contains("content-type: text/html; charset=utf-8"));
        assert!(body.contains("<title>page</title>"));

        let (status, _, body) = post(port, &format!("{base}/check"), r#"{"nothing":1}"#);
        assert_eq!(status, 422);
        assert_eq!(
            serde_json::from_str::<Value>(&body).unwrap(),
            json!({"error": "input_value_invalid", "paths": []})
        );
        let (status, _, _) = post(port, &format!("{base}/send"), "not json");
        assert_eq!(status, 422);
        let (status, _, _) = post(port, &format!("{base}/send"), r#"{"values":[1]}"#);
        assert_eq!(status, 422);

        let (status, _, body) = post(port, &format!("{base}/check"), r#"{"values":{"a":"b"}}"#);
        assert_eq!(status, 200);
        assert_eq!(
            serde_json::from_str::<Value>(&body).unwrap(),
            json!({"complete": true, "echo": {"a": "b"}})
        );

        let (status, _, _) = request(
            port,
            &format!(
                "POST {base}/send HTTP/1.1\r\nHost: {local}\r\nContent-Type: text/plain\r\nContent-Length: 2\r\n\r\n{{}}"
            ),
        );
        assert_eq!(status, 403);

        let (status, _, body) = post(port, &format!("{base}/send"), r#"{"values":{"a":"b"}}"#);
        assert_eq!(status, 200);
        assert_eq!(
            serde_json::from_str::<Value>(&body).unwrap(),
            json!({"sent": true})
        );

        let (end, sent_values) = server.join().expect("server thread finishes");
        assert_eq!(end, End::Sent);
        assert_eq!(sent_values, Some(json!({"a": "b"})));
    }
}
