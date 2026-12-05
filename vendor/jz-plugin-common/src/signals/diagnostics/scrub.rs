use regex::{Captures, Regex};
use std::sync::LazyLock;

// Same order and patterns as accountd/signals/scrub.go. Rust boundaries are
// explicitly ASCII to match Go's regexp semantics. github_pat_ and passwd are
// additionally recognized on the client.
struct Patterns {
    authorization: Regex,
    assignment: Regex,
    bearer: Regex,
    jwt: Regex,
    family: Regex,
    long_base64: Regex,
    long_url: Regex,
    home: Regex,
    file: Regex,
    email: Regex,
}
static PATTERNS: LazyLock<Patterns> = LazyLock::new(|| {
    fn re(pattern: &str) -> Regex {
        Regex::new(pattern).expect("constant diagnostic regex")
    }
    Patterns {
        authorization: re(
            r"(?i)(authorization[ \t\n\f\r]*[:=][ \t\n\f\r]*)(bearer[ \t\n\f\r]+)?[A-Za-z0-9._\-+/=]+",
        ),
        assignment: re(
            r#"(?i)((?:(?-u:\b)|["'])(?:[A-Za-z0-9_.-]*(?:authorization|bearer|token|secret|password|passwd|credential)[A-Za-z0-9_.-]*|[A-Za-z0-9_.-]*(?:api[_-]?key|private[_-]?key)|key)["']?[ \t\n\f\r]*[:=][ \t\n\f\r]*)("(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|[^ \t\n\f\r"']+)"#,
        ),
        bearer: re(r"(?i)(?-u:\b)bearer[ \t\n\f\r]+[A-Za-z0-9._~+/_-]+=*"),
        jwt: re(r"(?-u:\b)[A-Za-z0-9_-]{3,}\.[A-Za-z0-9_-]{3,}\.[A-Za-z0-9_-]{3,}(?-u:\b)"),
        family: re(
            r"(?i)(?-u:\b)(?:jz_|fb_|sk-|ghp_|github_pat_|xox[a-z0-9-]*-|akia)[A-Za-z0-9._/+=-]{6,}",
        ),
        long_base64: re(r"(?-u:\b)[A-Za-z0-9+/]{32,}(?-u:\b)"),
        long_url: re(r"(?-u:\b)[A-Za-z0-9_-]{32,}(?-u:\b)"),
        home: re(
            r#"(?i)(?:[A-Za-z]:)?(?:\\*/|\\+)(?:Users|home)(?:\\*/|\\+)[^/\\ \t\n\f\r'"<>]+(?:\\*/|\\+)?"#,
        ),
        file: re(r#"(?i)file://[^ \t\n\f\r'"<>]+"#),
        email: re(r"(?i)(?-u:\b)[A-Z0-9._%+-]+@[A-Z0-9.-]+\.[A-Z]{2,}(?-u:\b)"),
    }
});

fn scrub(input: &str) -> String {
    let p = &*PATTERNS;
    let value = p
        .authorization
        .replace_all(input, |c: &Captures<'_>| format!("{}[redacted]", &c[1]));
    let value = p.assignment.replace_all(&value, |c: &Captures<'_>| {
        let value = &c[2];
        if value.starts_with(['\'', '"']) {
            format!("{}{}[redacted]{}", &c[1], &value[..1], &value[..1])
        } else {
            format!("{}[redacted]", &c[1])
        }
    });
    let value = p.bearer.replace_all(&value, "[redacted]");
    let value = p.jwt.replace_all(&value, "[redacted]");
    let value = p.family.replace_all(&value, "[redacted]");
    fn long(c: &Captures<'_>) -> String {
        let mut seen = [false; 256];
        let mut distinct = 0;
        for byte in c[0].bytes() {
            if !seen[byte as usize] {
                seen[byte as usize] = true;
                distinct += 1;
            }
        }
        if distinct >= 8 {
            "[redacted]".into()
        } else {
            c[0].into()
        }
    }
    let value = p.long_base64.replace_all(&value, long);
    let value = p.long_url.replace_all(&value, long);
    let value = p.home.replace_all(&value, "~/");
    let value = p.file.replace_all(&value, "file://<redacted>");
    p.email.replace_all(&value, "<email>").into_owned()
}

fn truncate(mut value: String, cap: usize) -> String {
    let mut end = value.len().min(cap);
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    value.truncate(end);
    value
}

/// Scrub before UTF-8-safe truncation, returning a value `v` for which
/// `truncate(scrub(v)) == v`: exactly accountd's acceptance check, so the
/// server needs no further redaction. Truncation can cut through a
/// replacement (`token=[redacted]` → `token=[`), so comparison happens after
/// truncation, and iterations are bounded. Without a fixed point the value is
/// dropped (empty) rather than ever emitting text that still scrubs.
pub(super) fn text(input: &str, cap: usize) -> String {
    let mut clean = truncate(scrub(input), cap);
    for _ in 0..8 {
        let next = truncate(scrub(&clean), cap);
        if next == clean {
            return clean;
        }
        clean = next;
    }
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    const CORPUS: &[&str] = &[
        r#"/Users/alice/src /home/bob/src C:\Users\carol\src D:/Users/dave/src \/Users\/erin\/src \\Users\\frank\\src alice@example.com Authorization: Bearer standalonesecret Bearer alternate_secret sk-supersecretvalue ghp_0123456789abcdefghijklmnopqrstuvwx github_pat_shortsecret xoxb-1234567890-ABCDEFGHIJ AKIAIOSFODNN7EXAMPLE 0123456789abcdef0123456789abcdef abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789+/ xxx.yyy.zzz "api_key": "quoted secret value" dbpassword=hidden clientSecret=hidden serviceApiKey=hidden monkey=value"#,
        "token=x secret=y password='z' file:///Users/alice/a bob@example.com /Users/carol/b",
        "界token=界 Authorization: Bearer 界abc key=\"界\" a@b.co 界/home/x/界",
        "token=[redacted] file://<redacted> <email> ~/ [redac <ema file://<re",
    ];

    /// Runs `text` on a detached thread so a non-terminating loop fails the
    /// test instead of hanging the suite.
    fn bounded(input: String, cap: usize) -> String {
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(text(&input, cap));
        });
        receiver
            .recv_timeout(Duration::from_secs(10))
            .unwrap_or_else(|_| panic!("text did not terminate for cap {cap}"))
    }

    #[test]
    fn replacement_cut_by_cap_terminates() {
        // scrub("token=x") = "token=[redacted]"; cap 7 cuts it to "token=[",
        // which scrubs back to "token=[redacted]": an endless two-state cycle
        // for a loop that compares before truncating.
        let clean = bounded("token=x".into(), 7);
        assert_eq!(clean, "token=[");
        assert_eq!(bounded(clean.clone(), 7), clean);
        let at_real_cap = bounded(format!("{}token=x", "a".repeat(2041)), 2048);
        assert_eq!(at_real_cap, format!("{}token=[", "a".repeat(2041)));
    }

    #[test]
    fn every_cap_terminates_bounded_and_idempotent() {
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            for input in CORPUS {
                for cap in 0..=input.len() + 32 {
                    let clean = text(input, cap);
                    assert!(clean.len() <= cap, "cap {cap} exceeded: {clean:?}");
                    assert_eq!(text(&clean, cap), clean, "not idempotent at cap {cap}");
                    for secret in [
                        "alice",
                        "bob",
                        "carol",
                        "standalonesecret",
                        "hidden",
                        "supersecretvalue",
                    ] {
                        assert!(!clean.contains(secret), "{secret} survived at cap {cap}");
                    }
                }
            }
            let _ = sender.send(());
        });
        receiver
            .recv_timeout(Duration::from_secs(120))
            .expect("cap sweep panicked or did not terminate");
    }

    #[test]
    fn adversarial_text_and_boundary() {
        let raw = r#"/Users/alice/src /home/bob/src C:\Users\carol\src D:/Users/dave/src \/Users\/erin\/src \\Users\\frank\\src alice@example.com Authorization: Bearer standalonesecret Bearer alternate_secret sk-supersecretvalue ghp_0123456789abcdefghijklmnopqrstuvwx github_pat_shortsecret xoxb-1234567890-ABCDEFGHIJ AKIAIOSFODNN7EXAMPLE 0123456789abcdef0123456789abcdef abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789+/ xxx.yyy.zzz "api_key": "quoted secret value" dbpassword=hidden clientSecret=hidden serviceApiKey=hidden monkey=value"#;
        let clean = text(raw, 8192);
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
        ] {
            assert!(!clean.contains(secret), "{secret} survived in {clean}");
        }
        assert!(clean.contains("monkey=value"));
        assert!(clean.contains("~/src"));
        assert!(clean.contains("<email>"));
        assert_eq!(text(&clean, 8192), clean);
        assert_eq!(
            text(&format!("{}token=boundarysecret", "界".repeat(681)), 2048),
            format!("{}token", "界".repeat(681))
        );
        assert_eq!(text(&"界".repeat(3000), 8192).len(), 8190);
    }
}
