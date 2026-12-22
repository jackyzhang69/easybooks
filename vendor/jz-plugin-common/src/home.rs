//! Platform home paths and atomic private file writes.
//!
//! Root: `~/.jackyzhang.app` or `$JACKYZHANG_APP_HOME`.
//! Shared user slot: `<root>/token/user.json` (0600).
//! Plugin runtime: `<root>/<plugin_id>/` (0700) — feedback mirror at `feedback.json`.

use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

pub const PLATFORM_HOME_ENV: &str = "JACKYZHANG_APP_HOME";
const DURABLE_TOKEN_PREFIX: &str = "jz_";

/// Resolved platform home layout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Home {
    pub platform: PathBuf,
}

impl Home {
    pub fn resolve() -> Result<Self, io::Error> {
        Ok(Self {
            platform: platform_home()?,
        })
    }

    pub fn token_dir(&self) -> PathBuf {
        self.platform.join("token")
    }

    pub fn user_token_path(&self) -> PathBuf {
        self.token_dir().join("user.json")
    }

    /// Operator-only durable admin slot (`token/admin.json`).
    /// Compiled ONLY under the opt-in `admin-plane` Cargo feature.
    #[cfg(feature = "admin-plane")]
    pub fn admin_token_path(&self) -> PathBuf {
        self.token_dir().join("admin.json")
    }

    /// Unified user-plugins entry directory: `<platform>/bin/`.
    pub fn bin_dir(&self) -> PathBuf {
        self.platform.join("bin")
    }

    /// Unified user-plugin entry symlink/shim: `<platform>/bin/<plugin_id>[.exe]`.
    pub fn plugin_bin_entry(&self, plugin_id: &str) -> PathBuf {
        let name = if cfg!(windows) && !plugin_id.ends_with(".exe") {
            format!("{plugin_id}.exe")
        } else {
            plugin_id.to_string()
        };
        self.bin_dir().join(name)
    }

    /// Plugin runtime directory: `<platform>/<plugin_id>/`.
    pub fn plugin_runtime_dir(&self, plugin_id: &str) -> PathBuf {
        self.platform.join(plugin_id)
    }

    /// Install tree root: `<platform>/plugins/<plugin_id>/`.
    pub fn plugin_install_root(&self, plugin_id: &str) -> PathBuf {
        self.platform.join("plugins").join(plugin_id)
    }

    pub fn feedback_mirror_path(&self, plugin_id: &str) -> PathBuf {
        self.plugin_runtime_dir(plugin_id).join("feedback.json")
    }

    pub fn ensure_plugin_runtime(&self, plugin_id: &str) -> Result<PathBuf, io::Error> {
        let dir = self.plugin_runtime_dir(plugin_id);
        fs::create_dir_all(&dir)?;
        set_private_dir(&dir)?;
        Ok(dir)
    }

    pub fn ensure_token_dir(&self) -> Result<(), io::Error> {
        guard_credential_paths(self)?;
        fs::create_dir_all(self.token_dir())?;
        set_private_dir(&self.token_dir())?;
        set_private_dir(&self.platform)?;
        Ok(())
    }
}

pub fn platform_home() -> Result<PathBuf, io::Error> {
    if let Ok(raw) = std::env::var(PLATFORM_HOME_ENV) {
        if !raw.is_empty() {
            return Ok(PathBuf::from(raw));
        }
    }
    default_platform_home()
}

fn default_platform_home() -> Result<PathBuf, io::Error> {
    dirs_home()
        .map(|home| home.join(".jackyzhang.app"))
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no home directory"))
}

fn dirs_home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("USERPROFILE").map(PathBuf::from))
}

/// Fail closed before credential read/write: platform home and token dir must be real directories.
pub fn guard_credential_paths(home: &Home) -> Result<(), io::Error> {
    if home.platform.exists() {
        ensure_real_directory(&home.platform)?;
    }
    let token_dir = home.token_dir();
    if token_dir.exists() {
        ensure_real_directory(&token_dir)?;
    }
    Ok(())
}

fn ensure_real_directory(path: &Path) -> Result<(), io::Error> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
        Ok(meta) if meta.file_type().is_symlink() => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("directory is a symlink: {}", path.display()),
        )),
        Ok(meta) if !meta.is_dir() => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("path is not a directory: {}", path.display()),
        )),
        Ok(_) => Ok(()),
    }
}

/// Fail closed on symlinks or non-regular existing targets for credential paths.
pub fn reject_symlink(path: &Path) -> Result<(), io::Error> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
        Ok(meta) if meta.file_type().is_symlink() => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("refusing symlink at {}", path.display()),
        )),
        Ok(_) => Ok(()),
    }
}

fn reject_symlink_or_non_regular(path: &Path) -> Result<(), io::Error> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
        Ok(meta) if meta.file_type().is_symlink() => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("refusing symlink at {}", path.display()),
        )),
        Ok(meta) if !meta.is_file() => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("refusing non-regular file at {}", path.display()),
        )),
        Ok(_) => Ok(()),
    }
}

/// Atomic write with mode 0600 on Unix.
pub fn write_private_file(path: &Path, bytes: &[u8]) -> Result<(), io::Error> {
    let home = Home::resolve()?;
    guard_credential_paths(&home)?;
    let parent = path.parent().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "path has no parent directory")
    })?;
    if parent.exists() {
        ensure_real_directory(parent)?;
    }
    fs::create_dir_all(parent)?;
    set_private_dir(parent)?;
    reject_symlink_or_non_regular(path)?;
    let tmp_name = format!(
        ".{}.tmp.{}",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("tmp"),
        uuid::Uuid::new_v4()
    );
    let tmp = parent.join(tmp_name);
    let write_res = (|| -> Result<(), io::Error> {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        file.write_all(bytes)?;
        if !bytes.ends_with(b"\n") {
            file.write_all(b"\n")?;
        }
        file.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

fn set_private_dir(path: &Path) -> Result<(), io::Error> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct UserSlot {
    token: String,
    #[serde(default = "default_user")]
    credential_kind: String,
    #[serde(default = "default_user")]
    slot: String,
}

fn default_user() -> String {
    "user".to_string()
}

fn is_valid_durable_token(token: &str) -> bool {
    !token.is_empty()
        && token.starts_with(DURABLE_TOKEN_PREFIX)
        && !token.chars().any(char::is_whitespace)
}

/// Read the shared durable user credential from `token/user.json`.
///
/// Supports both hardware-sealed (`jz-sealed-v1`) and legacy plaintext `user.json`.
/// Legacy plaintext slots are transparently migrated in-place to `jz-sealed-v1`
/// (preserving mode `0600`, dir `0700`, and symlink/non-regular refusal).
pub fn read_durable_token() -> Result<Option<String>, io::Error> {
    let home = Home::resolve()?;
    guard_credential_paths(&home)?;
    let path = home.user_token_path();
    let meta = match fs::symlink_metadata(&path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("refusing symlink at {}", path.display()),
            ));
        }
        Ok(meta) if !meta.is_file() => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("refusing non-regular file at {}", path.display()),
            ));
        }
        Ok(meta) => meta,
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o077 != 0 {
            return Ok(None);
        }
    }
    let _ = meta;
    let raw = fs::read_to_string(&path)?;
    let value: serde_json::Value = serde_json::from_str(&raw).map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("parse user slot: {error}"),
        )
    })?;

    if value.get("format").and_then(serde_json::Value::as_str) == Some(crate::machine::SEAL_FORMAT)
    {
        let sealed: crate::machine::SealedUserSlot =
            serde_json::from_value(value).map_err(|error| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("parse sealed user slot: {error}"),
                )
            })?;
        let ids = crate::machine::computer_ids_in(&home.platform)?;
        let Some((unsealed, current)) = crate::machine::unseal_user_slot(&ids, &sealed) else {
            return Ok(None);
        };
        let token = unsealed.trim();
        if !is_valid_durable_token(token) {
            return Ok(None);
        }
        // Seal again for this computer, unless someone signed in since we read the slot.
        if !current && fs::read_to_string(&path).is_ok_and(|now| now == raw) {
            if let Ok(sealed_bytes) = crate::machine::seal_user_slot(&ids, token) {
                let _ = write_private_file(&path, &sealed_bytes);
            }
        }
        return Ok(Some(token.to_string()));
    }

    let parsed: UserSlot = serde_json::from_value(value).map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("parse user slot: {error}"),
        )
    })?;
    let token = parsed.token.trim();
    if !is_valid_durable_token(token) {
        return Ok(None);
    }
    if parsed.credential_kind != "user" || parsed.slot != "user" {
        return Ok(None);
    }
    // Backwards-compatible load-time migration from legacy plaintext user.json -> jz-sealed-v1.
    if let Ok(ids) = crate::machine::computer_ids_in(&home.platform) {
        if let Ok(sealed_bytes) = crate::machine::seal_user_slot(&ids, token) {
            let _ = home.ensure_token_dir();
            let _ = write_private_file(&path, &sealed_bytes);
        }
    }
    Ok(Some(token.to_string()))
}

/// Write the shared durable user credential atomically (0600), sealed to this
/// machine's hardware UUID (`jz-sealed-v1`). Fails closed if hardware UUID
/// resolution fails — never seals against an ephemeral UUIDv4.
pub fn write_durable_token(token: &str) -> Result<(), io::Error> {
    let token = token.trim();
    if !is_valid_durable_token(token) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid durable token shape",
        ));
    }
    let home = Home::resolve()?;
    home.ensure_token_dir()?;
    let ids = crate::machine::computer_ids_in(&home.platform)?;
    let bytes = crate::machine::seal_user_slot(&ids, token)?;
    write_private_file(&home.user_token_path(), &bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_env;

    #[test]
    fn atomic_write_and_layout() {
        let _guard = test_env::lock();
        let tmp = tempfile::tempdir().unwrap();
        std::env::set_var(PLATFORM_HOME_ENV, tmp.path());
        write_durable_token("jz_test_home_layout").unwrap();
        let home = Home::resolve().unwrap();
        assert_eq!(
            home.user_token_path(),
            tmp.path().join("token").join("user.json")
        );
        assert_eq!(
            home.feedback_mirror_path("anydoc"),
            tmp.path().join("anydoc").join("feedback.json")
        );
        assert_eq!(
            home.plugin_install_root("anydoc"),
            tmp.path().join("plugins").join("anydoc")
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(home.user_token_path())
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }

        assert_eq!(
            read_durable_token().unwrap().as_deref(),
            Some("jz_test_home_layout")
        );
        std::env::remove_var(PLATFORM_HOME_ENV);
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_token_dir_rejects_read_and_write() {
        let _guard = test_env::lock();
        let tmp = tempfile::tempdir().unwrap();
        let real = tempfile::tempdir().unwrap();
        std::env::set_var(PLATFORM_HOME_ENV, tmp.path());
        std::os::unix::fs::symlink(real.path(), tmp.path().join("token")).unwrap();
        assert!(write_durable_token("jz_symlink_dir").is_err());
        assert!(read_durable_token().is_err());
        std::env::remove_var(PLATFORM_HOME_ENV);
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_token_file_rejects_read_and_write() {
        let _guard = test_env::lock();
        let tmp = tempfile::tempdir().unwrap();
        std::env::set_var(PLATFORM_HOME_ENV, tmp.path());
        fs::create_dir_all(tmp.path().join("token")).unwrap();
        let real = tmp.path().join("real-user.json");
        fs::write(
            &real,
            br#"{"token":"jz_x","credential_kind":"user","slot":"user"}"#,
        )
        .unwrap();
        let alias = tmp.path().join("token").join("user.json");
        std::os::unix::fs::symlink(&real, &alias).unwrap();
        assert!(write_durable_token("jz_symlink_file").is_err());
        assert!(read_durable_token().is_err());
        std::env::remove_var(PLATFORM_HOME_ENV);
    }

    #[cfg(unix)]
    #[test]
    fn loose_token_permissions_are_refused() {
        let _guard = test_env::lock();
        let tmp = tempfile::tempdir().unwrap();
        std::env::set_var(PLATFORM_HOME_ENV, tmp.path());
        write_durable_token("jz_loose_perms").unwrap();
        let path = Home::resolve().unwrap().user_token_path();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(read_durable_token().unwrap(), None);
        std::env::remove_var(PLATFORM_HOME_ENV);
    }

    #[test]
    fn write_seals_token_and_migrates_legacy_plaintext_on_load() {
        let _guard = test_env::lock();
        let tmp = tempfile::tempdir().unwrap();
        std::env::set_var(PLATFORM_HOME_ENV, tmp.path());

        // Fresh write must store jz-sealed-v1 ciphertext, never plaintext token.
        write_durable_token("jz_sealed_roundtrip_secret").unwrap();
        let path = Home::resolve().unwrap().user_token_path();
        let raw = fs::read_to_string(&path).unwrap();
        assert!(raw.contains("\"jz-sealed-v1\""));
        assert!(!raw.contains("jz_sealed_roundtrip_secret"));
        assert_eq!(
            read_durable_token().unwrap().as_deref(),
            Some("jz_sealed_roundtrip_secret")
        );

        // Overwrite with legacy plaintext format (mode 0600) and verify load migrates in-place.
        let legacy = br#"{"token":"jz_legacy_plaintext_token","credential_kind":"user","slot":"user"}"#;
        write_private_file(&path, legacy).unwrap();
        assert!(fs::read_to_string(&path)
            .unwrap()
            .contains("jz_legacy_plaintext_token"));

        let loaded = read_durable_token().unwrap();
        assert_eq!(loaded.as_deref(), Some("jz_legacy_plaintext_token"));

        // After load, user.json on disk must be migrated to jz-sealed-v1 and contain no plaintext.
        let migrated = fs::read_to_string(&path).unwrap();
        assert!(migrated.contains("\"jz-sealed-v1\""));
        assert!(!migrated.contains("jz_legacy_plaintext_token"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
            let dir_mode = fs::metadata(path.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(dir_mode, 0o700);
        }

        // Subsequent read unseals the migrated file cleanly.
        assert_eq!(
            read_durable_token().unwrap().as_deref(),
            Some("jz_legacy_plaintext_token")
        );
        std::env::remove_var(PLATFORM_HOME_ENV);
    }

    #[test]
    fn non_regular_user_slot_refuses_read_and_write() {
        let _guard = test_env::lock();
        let tmp = tempfile::tempdir().unwrap();
        std::env::set_var(PLATFORM_HOME_ENV, tmp.path());
        let path = Home::resolve().unwrap().user_token_path();
        fs::create_dir_all(&path).unwrap();
        assert!(read_durable_token().is_err());
        assert!(write_durable_token("jz_dir_conflict").is_err());
        std::env::remove_var(PLATFORM_HOME_ENV);
    }
}
