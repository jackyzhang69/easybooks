//! Opt-in pilot acceptance accounting, not application telemetry.
//! Counts HTTP client invocations (including failed network attempts), never
//! pending items, TCP connections, headers, query strings or message bodies.
use crate::home;
use fs4::fs_std::FileExt;
use serde::Serialize;
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    sync::{
        atomic::{AtomicU64, Ordering},
        LazyLock, Mutex,
    },
    time::{SystemTime, UNIX_EPOCH},
};

static SEQUENCE: AtomicU64 = AtomicU64::new(0);
static LEDGER: LazyLock<Option<io::Result<Mutex<File>>>> = LazyLock::new(|| {
    (std::env::var_os("A2A_PILOT_HTTP_TRACE").as_deref() == Some(std::ffi::OsStr::new("1")))
        .then(|| open().map(Mutex::new))
});
fn unavailable(_: impl std::fmt::Display) -> io::Error {
    io::Error::other("pilot HTTP call ledger unavailable")
}
fn open() -> io::Result<File> {
    let h = home::Home::resolve().map_err(unavailable)?;
    home::guard_credential_paths(&h).map_err(unavailable)?;
    let root = h.platform.join("a2a-pilot");
    home::reject_symlink(&root).map_err(unavailable)?;
    fs::create_dir_all(&root)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700))?;
    }
    let path = root.join("http-calls.jsonl");
    home::reject_symlink(&path).map_err(unavailable)?;
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    Ok(file)
}

#[derive(Serialize)]
struct Call<'a> {
    at_us: u128,
    pid: u32,
    sequence: u64,
    source: &'a str,
    method: &'a str,
    origin: String,
    route: String,
}

pub(crate) fn record(source: &str, method: &str, endpoint: &str, suffix: &str) -> io::Result<()> {
    let Some(ledger) = LEDGER.as_ref() else {
        return Ok(());
    };
    let ledger = ledger.as_ref().map_err(unavailable)?;
    let url = url::Url::parse(endpoint).map_err(unavailable)?;
    let call = Call {
        at_us: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(unavailable)?
            .as_micros(),
        pid: std::process::id(),
        sequence: SEQUENCE.fetch_add(1, Ordering::Relaxed),
        source,
        method,
        origin: url.origin().ascii_serialization(),
        route: format!("{}{suffix}", url.path().trim_end_matches('/')),
    };
    let mut file = ledger.lock().map_err(unavailable)?;
    file.lock_exclusive()?;
    let result = serde_json::to_writer(&mut *file, &call)
        .map_err(unavailable)
        .and_then(|_| file.write_all(b"\n"));
    let unlock = FileExt::unlock(&*file);
    result.and(unlock)
}
