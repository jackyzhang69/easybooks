//! Unit-level checks for the binary/version resolver (contract §0) exercised
//! through the public lib surface. These are pure path/logic assertions — no
//! network, no real plugin cache required.

use easybooks_cli::bootstrap;
use std::path::Path;
use std::sync::Mutex;

static ENV_LOCK: Mutex<()> = Mutex::new(());

#[test]
fn shallow_install_path_is_not_in_cache() {
    // A manual PATH install (e.g. /usr/local/bin/easybooks) is too shallow to
    // be a plugin-cache layout, so cache status must be NotInCache → its JSON
    // reports location "not_in_cache".
    let p = Path::new("/usr/local/bin/easybooks");
    let status = bootstrap::detect_cache_status(Some(p), "0.1.0");
    let json = status.to_json();
    assert_eq!(
        json.get("location").and_then(|v| v.as_str()),
        Some("not_in_cache")
    );
    assert_eq!(json.get("stale").and_then(|v| v.as_bool()), Some(false));
}

#[test]
fn codex_cache_layout_reports_codex_location() {
    // Synthesise the codex cache layout:
    //   .../.codex/plugins/cache/jacky-plugins/easybooks/0.1.0/bin/<plat>/easybooks
    // ancestors[5] is the cache_root containing `.codex/plugins/cache`.
    let Some(plat) = bootstrap::current_platform() else {
        // Unsupported host platform; nothing to assert.
        return;
    };
    let exe =
        format!("/home/u/.codex/plugins/cache/jacky-plugins/easybooks/0.1.0/bin/{plat}/easybooks");
    let status = bootstrap::detect_cache_status(Some(Path::new(&exe)), "0.1.0");
    let json = status.to_json();
    // Even though the sibling-version scan finds no real dirs (path doesn't
    // exist), the location must be detected as the codex cache and treated as
    // fresh (no newer sibling present).
    assert_eq!(json.get("location").and_then(|v| v.as_str()), Some("codex"));
    assert_eq!(json.get("stale").and_then(|v| v.as_bool()), Some(false));
}

#[test]
fn explicit_override_env_resolves_when_file_exists() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // $EASYBOOKS_BIN pointing at a real executable wins (resolution step 1).
    let dir = tempfile::tempdir().expect("tempdir");
    let bin = dir.path().join("easybooks-fake");
    std::fs::write(&bin, b"#!/bin/sh\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    // SAFETY: single-threaded test; we set + clear the override deterministically.
    std::env::set_var("EASYBOOKS_BIN", &bin);
    let resolved = bootstrap::resolve_binary();
    std::env::remove_var("EASYBOOKS_BIN");

    assert_eq!(resolved.as_deref(), Some(bin.as_path()));
}

#[test]
fn canonical_bin_entry_takes_precedence_over_current_package() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let Some(plat) = bootstrap::current_platform() else {
        return;
    };
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path();
    let current = home
        .join("plugins")
        .join("easybooks")
        .join("current")
        .join("bin")
        .join(plat)
        .join(bootstrap::binary_name());
    std::fs::create_dir_all(current.parent().unwrap()).unwrap();
    std::fs::write(&current, b"#!/bin/sh\n").unwrap();

    let prev_bin = std::env::var_os("EASYBOOKS_BIN");
    let prev_home = std::env::var_os("JACKYZHANG_APP_HOME");
    std::env::remove_var("EASYBOOKS_BIN");
    std::env::set_var("JACKYZHANG_APP_HOME", home);

    // Without <home>/bin/easybooks, canonical current package resolves.
    assert_eq!(bootstrap::resolve_binary().as_deref(), Some(current.as_path()));

    // Once <home>/bin/easybooks exists, it wins ahead of current.
    let bin_entry = home.join("bin").join(bootstrap::binary_name());
    std::fs::create_dir_all(bin_entry.parent().unwrap()).unwrap();
    std::fs::write(&bin_entry, b"#!/bin/sh\n").unwrap();
    assert_eq!(
        bootstrap::resolve_binary().as_deref(),
        Some(bin_entry.as_path())
    );

    if let Some(v) = prev_home {
        std::env::set_var("JACKYZHANG_APP_HOME", v);
    } else {
        std::env::remove_var("JACKYZHANG_APP_HOME");
    }
    if let Some(v) = prev_bin {
        std::env::set_var("EASYBOOKS_BIN", v);
    }
}

#[test]
fn anymail_binary_resolves_env_then_canonical_bin_then_current_package() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let Some(plat) = bootstrap::current_platform() else {
        return;
    };
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path();

    let prev_env = std::env::var_os("ANYMAIL_BIN");
    let prev_home = std::env::var_os("JACKYZHANG_APP_HOME");
    std::env::remove_var("ANYMAIL_BIN");
    std::env::set_var("JACKYZHANG_APP_HOME", home);

    // 1. Missing everywhere -> fails closed
    assert!(bootstrap::resolve_anymail_binary().is_err());

    // 2. Fallback current package resolves when bin/anymail is absent
    let current = home
        .join("plugins")
        .join("anymail")
        .join("current")
        .join("bin")
        .join(plat)
        .join(bootstrap::anymail_binary_name());
    std::fs::create_dir_all(current.parent().unwrap()).unwrap();
    std::fs::write(&current, b"#!/bin/sh\n").unwrap();
    assert_eq!(
        bootstrap::resolve_anymail_binary().unwrap().as_path(),
        current.as_path()
    );

    // 3. Canonical <home>/bin/anymail takes precedence over current package
    let bin_entry = home.join("bin").join(bootstrap::anymail_binary_name());
    std::fs::create_dir_all(bin_entry.parent().unwrap()).unwrap();
    std::fs::write(&bin_entry, b"#!/bin/sh\n").unwrap();
    assert_eq!(
        bootstrap::resolve_anymail_binary().unwrap().as_path(),
        bin_entry.as_path()
    );

    // 4. Explicit $ANYMAIL_BIN wins over everything (and fails closed if missing)
    let explicit = home.join("custom-anymail");
    std::fs::write(&explicit, b"#!/bin/sh\n").unwrap();
    std::env::set_var("ANYMAIL_BIN", &explicit);
    assert_eq!(
        bootstrap::resolve_anymail_binary().unwrap().as_path(),
        explicit.as_path()
    );
    std::env::set_var("ANYMAIL_BIN", home.join("does-not-exist"));
    assert!(bootstrap::resolve_anymail_binary().is_err());

    if let Some(v) = prev_home {
        std::env::set_var("JACKYZHANG_APP_HOME", v);
    } else {
        std::env::remove_var("JACKYZHANG_APP_HOME");
    }
    if let Some(v) = prev_env {
        std::env::set_var("ANYMAIL_BIN", v);
    } else {
        std::env::remove_var("ANYMAIL_BIN");
    }
}
