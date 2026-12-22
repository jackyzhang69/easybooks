//! Keychain-free canonical machine identity and hardware-bound token sealing (`jz-sealed-v1`).
//!
//! Derives a deterministic 64-char lowercase hex `machine_id` from the OS
//! hardware UUID:
//! `hex(SHA-256("jz-machine-id-v1:" + os + ":" + hw_uuid.trim().to_ascii_lowercase()))`.
//!
//! Hardware-bound sealing derives a 32-byte AES-256-GCM wrapping key via
//! HKDF-SHA256 (`salt = "jz-sealed-v1"`) from the normalized local hardware
//! UUID. Sealing APIs are strictly fail-closed (`io::Result`) and NEVER seal
//! against an ephemeral in-memory UUIDv4.
//!
//! A cloud assistant's computer (Meta Muse) is thrown away on every restart and
//! keeps only the home folder; its OS id is the id of that one container. There
//! the identity comes from the home folder instead ([`computer_ids_in`]).

use crate::home;
use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use fs4::fs_std::FileExt;
use hkdf::Hkdf;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::{self, ErrorKind, Write as _};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use uuid::Uuid;
use zeroize::Zeroizing;

pub const MACHINE_ID_DOMAIN: &str = "jz-machine-id-v1";
pub const SEAL_FORMAT: &str = "jz-sealed-v1";
pub const SEAL_SALT: &[u8] = b"jz-sealed-v1";
pub const SEAL_VERSION: u8 = 1;
pub const SEAL_INFO_USER_TOKEN: &[u8] = b"jz-plugin-user-token-v1";
pub const SEAL_INFO_ANYFORM_REFRESH: &[u8] = b"anyform-accountd-refresh-token";

const SEAL_NONCE_LEN: usize = 12;
const FALLBACK_UUID_FILE: &str = "machine-id-fallback";
const FALLBACK_LOCK_FILE: &str = ".machine-id-fallback.lock";
const MAX_LABEL_CHARS: usize = 64;

/// Canonical machine identity sent on `POST /v1/token/exchange`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MachineIdentity {
    pub machine_id: String,
    pub label: String,
    pub os: &'static str,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct SealedPayload {
    v: u8,
    nonce: String,
    ct: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct SealedUserSlot {
    pub v: u8,
    pub format: String,
    pub credential_kind: String,
    pub slot: String,
    pub nonce: String,
    pub ct: String,
    /// Only where the OS id does not last: the same token sealed to
    /// [`ComputerIds::lasting`]. Plugins released before this ignore it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home: Option<SealedPayload>,
}

/// What identifies this computer.
///
/// `lasting` stays the same for as long as the person keeps the computer.
/// `passing` is set only where the OS id does not last; `lasting` then comes
/// from the home folder, and `passing` is the OS id that plugins released
/// before this seal to.
pub(crate) struct ComputerIds {
    pub lasting: String,
    pub passing: Option<String>,
}

static CURRENT_MACHINE: OnceLock<MachineIdentity> = OnceLock::new();

/// Memoized canonical machine identity for the current host (for exchange headers).
///
/// NOTE: Never use this function's fallback path as sealing key material; sealing
/// MUST call [`resolve_hardware_uuid`] or [`resolve_hardware_uuid_in`], which fail
/// closed instead of minting an ephemeral UUIDv4.
pub fn current_machine() -> &'static MachineIdentity {
    CURRENT_MACHINE.get_or_init(detect_current_machine)
}

fn detect_current_machine() -> MachineIdentity {
    let os = os_name();
    let hw_uuid = resolve_hardware_uuid().unwrap_or_else(|_| Uuid::new_v4().to_string());
    MachineIdentity {
        machine_id: derive_machine_id(os, &hw_uuid),
        label: format_device_label(&read_hostname(), os),
        os,
    }
}

/// Fail-closed hardware UUID resolution for sealing and identity derivation.
///
/// Reads the OS hardware UUID, falling back to a persistent `fs4`-locked
/// `<jz_home>/machine-id-fallback` (`0600`) file when there is none or it does
/// not last. Returns `Err` if neither source is available — NEVER falls back
/// to an ephemeral UUIDv4.
pub fn resolve_hardware_uuid() -> io::Result<String> {
    if let (Some(uuid), _) = split_os_id(read_os_hardware_uuid(), container_instance_id()) {
        return Ok(uuid);
    }
    let jz_home = home::platform_home()?;
    load_or_create_fallback_uuid(&jz_home)
}

/// Fail-closed hardware UUID resolution using an explicit `jz_home` directory
/// for the persistent fallback file (never ephemeral UUIDv4).
pub fn resolve_hardware_uuid_in(jz_home: &Path) -> io::Result<String> {
    computer_ids_in(jz_home).map(|ids| ids.lasting)
}

/// [`ComputerIds`] with `jz_home` holding the persistent fallback file.
pub(crate) fn computer_ids_in(jz_home: &Path) -> io::Result<ComputerIds> {
    let (lasting, passing) = split_os_id(read_os_hardware_uuid(), container_instance_id());
    let lasting = match lasting {
        Some(uuid) => uuid,
        None => load_or_create_fallback_uuid(jz_home)?,
    };
    Ok(ComputerIds { lasting, passing })
}

/// `(lasting, passing)`: the OS id lasts unless it is just the container's own id.
fn split_os_id(
    os_id: Option<String>,
    container_id: Option<String>,
) -> (Option<String>, Option<String>) {
    let plain = |id: &str| id.trim().replace('-', "").to_ascii_lowercase();
    match (os_id, container_id) {
        (Some(os), Some(container)) if plain(&os) == plain(&container) => (None, Some(os)),
        (os, _) => (os, None),
    }
}

/// The id a systemd container was started with. An image without its own takes it as
/// `/etc/machine-id`, which then changes with every replacement. A permanent container
/// can match too; it just uses the home folder's id as well.
fn container_instance_id() -> Option<String> {
    if cfg!(target_os = "linux") {
        fs::read_to_string("/run/host/container-uuid").ok()
    } else {
        None
    }
}

/// Fail-closed canonical machine identity (never falls back to an ephemeral UUIDv4).
pub fn resolve_machine_identity() -> io::Result<MachineIdentity> {
    let os = os_name();
    let hw_uuid = resolve_hardware_uuid()?;
    Ok(MachineIdentity {
        machine_id: derive_machine_id(os, &hw_uuid),
        label: format_device_label(&read_hostname(), os),
        os,
    })
}

/// Fail-closed canonical machine identity using an explicit `jz_home` directory.
pub fn resolve_machine_identity_in(jz_home: &Path) -> io::Result<MachineIdentity> {
    let os = os_name();
    let hw_uuid = resolve_hardware_uuid_in(jz_home)?;
    Ok(MachineIdentity {
        machine_id: derive_machine_id(os, &hw_uuid),
        label: format_device_label(&read_hostname(), os),
        os,
    })
}

/// Canonical OS identifier shared with `anyform` and `accountd`.
pub fn os_name() -> &'static str {
    if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else {
        "unknown"
    }
}

/// Canonical 64-char lowercase hex machine ID shared byte-for-byte with `anyform`.
pub fn derive_machine_id(os: &str, raw_hw_uuid: &str) -> String {
    let normalized = raw_hw_uuid.trim().to_ascii_lowercase();
    let payload = format!("{MACHINE_ID_DOMAIN}:{os}:{normalized}");
    let digest = Sha256::digest(payload.as_bytes());
    let mut out = String::with_capacity(64);
    for byte in digest {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Formats a sanitized, header-safe, 1..=64 printable char label: `"<hostname> (macOS)"`, etc.
pub fn format_device_label(raw_hostname: &str, os: &str) -> String {
    let suffix = match os {
        "macos" => " (macOS)",
        "windows" => " (Windows)",
        "linux" => " (Linux)",
        _ => "",
    };

    let mut host = raw_hostname.trim();
    if host.len() > 6 && host[host.len() - 6..].eq_ignore_ascii_case(".local") {
        host = &host[..host.len() - 6];
    }

    let mut clean = String::with_capacity(host.len());
    let mut prev_space = false;
    for ch in host.chars() {
        let mapped = match ch {
            '\u{2018}' | '\u{2019}' => '\'',
            c if c.is_ascii_graphic() => c,
            c if c.is_whitespace() => ' ',
            _ => ' ',
        };
        if mapped == ' ' {
            if !prev_space && !clean.is_empty() {
                clean.push(' ');
                prev_space = true;
            }
        } else {
            clean.push(mapped);
            prev_space = false;
        }
    }
    let clean = clean.trim();

    let max_host_chars = MAX_LABEL_CHARS.saturating_sub(suffix.chars().count());
    let truncated: String = clean.chars().take(max_host_chars).collect();
    let truncated = truncated.trim_end();

    let final_host = if truncated.is_empty() {
        "unknown"
    } else {
        truncated
    };
    format!("{final_host}{suffix}")
}

/// Parses `"IOPlatformUUID" = "..."` from `ioreg -rd1 -c IOPlatformExpertDevice` output.
pub fn parse_ioreg_platform_uuid(stdout: &str) -> Option<String> {
    for line in stdout.lines() {
        if !line.contains("IOPlatformUUID") {
            continue;
        }
        let (_, rhs) = line.split_once('=')?;
        let trimmed = rhs.trim();
        let value = if let Some(inner) = trimmed.strip_prefix('"') {
            inner.split('"').next().unwrap_or("")
        } else {
            trimmed
        }
        .trim();
        if !value.is_empty() {
            return Some(value.to_string());
        }
    }
    None
}

/// Parses `MachineGuid` value from `reg query HKLM\SOFTWARE\Microsoft\Cryptography /v MachineGuid`.
pub fn parse_windows_machine_guid(stdout: &str) -> Option<String> {
    for line in stdout.lines() {
        let trimmed = line.trim();
        let mut parts = trimmed.split_whitespace();
        let Some(name) = parts.next() else {
            continue;
        };
        if !name.eq_ignore_ascii_case("MachineGuid") {
            continue;
        }
        let Some(kind) = parts.next() else {
            continue;
        };
        if !kind.to_ascii_uppercase().starts_with("REG_") {
            continue;
        }
        let value = parts.collect::<Vec<_>>().join(" ");
        let value = value.trim();
        if !value.is_empty() {
            return Some(value.to_string());
        }
    }
    None
}

fn run_command_stdout(candidates: &[&str], args: &[&str]) -> Option<String> {
    for program in candidates {
        let mut cmd = Command::new(program);
        cmd.args(args);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        match cmd.output() {
            Ok(output) if output.status.success() => {
                let text = String::from_utf8_lossy(&output.stdout).into_owned();
                if !text.trim().is_empty() {
                    return Some(text);
                }
            }
            Ok(_) | Err(_) => continue,
        }
    }
    None
}

fn read_os_hardware_uuid() -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        if let Some(stdout) = run_command_stdout(
            &["ioreg", "/usr/sbin/ioreg"],
            &["-rd1", "-c", "IOPlatformExpertDevice"],
        ) {
            if let Some(uuid) = parse_ioreg_platform_uuid(&stdout) {
                return Some(uuid);
            }
        }
        if let Some(stdout) =
            run_command_stdout(&["sysctl", "/usr/sbin/sysctl"], &["-n", "kern.uuid"])
        {
            let trimmed = stdout.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
        None
    }

    #[cfg(target_os = "windows")]
    {
        if let Some(stdout) = run_command_stdout(
            &["reg"],
            &[
                "query",
                r"HKLM\SOFTWARE\Microsoft\Cryptography",
                "/v",
                "MachineGuid",
            ],
        ) {
            if let Some(guid) = parse_windows_machine_guid(&stdout) {
                return Some(guid);
            }
        }
        None
    }

    #[cfg(target_os = "linux")]
    {
        for path in ["/etc/machine-id", "/var/lib/dbus/machine-id"] {
            if let Ok(raw) = fs::read_to_string(path) {
                let trimmed = raw.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
        }
        None
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        None
    }
}

fn read_hostname() -> String {
    #[cfg(unix)]
    {
        let mut buf = [0u8; 256];
        // SAFETY: `buf` is valid writable memory of length `buf.len()`.
        let rc = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) };
        if rc == 0 {
            buf[buf.len() - 1] = 0;
            if let Ok(cstr) = std::ffi::CStr::from_bytes_until_nul(&buf) {
                let name = cstr.to_string_lossy();
                if !name.trim().is_empty() {
                    return name.into_owned();
                }
            }
        }
    }

    #[cfg(windows)]
    {
        if let Ok(name) = std::env::var("COMPUTERNAME") {
            if !name.trim().is_empty() {
                return name;
            }
        }
    }

    if let Ok(name) = std::env::var("HOSTNAME") {
        if !name.trim().is_empty() {
            return name;
        }
    }

    if let Some(stdout) = run_command_stdout(&["hostname", "/bin/hostname"], &[]) {
        let trimmed = stdout.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }

    "unknown".to_string()
}

fn ensure_real_dir(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
        Ok(meta) if meta.file_type().is_symlink() => Err(io::Error::new(
            ErrorKind::InvalidInput,
            format!("refusing symlink directory: {}", path.display()),
        )),
        Ok(meta) if !meta.is_dir() => Err(io::Error::new(
            ErrorKind::InvalidInput,
            format!("path is not a directory: {}", path.display()),
        )),
        Ok(_) => Ok(()),
    }
}

fn reject_non_regular_or_symlink(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
        Ok(meta) if meta.file_type().is_symlink() => Err(io::Error::new(
            ErrorKind::InvalidInput,
            format!("refusing symlink: {}", path.display()),
        )),
        Ok(meta) if !meta.is_file() => Err(io::Error::new(
            ErrorKind::InvalidInput,
            format!("refusing non-regular file: {}", path.display()),
        )),
        Ok(_) => Ok(()),
    }
}

fn set_private_dir_mode(path: &Path) -> io::Result<()> {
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

/// Loads `<jz_home>/machine-id-fallback`, or atomically creates it (`0600`) with a random UUIDv4
/// under an `fs4` exclusive lock on `<jz_home>/.machine-id-fallback.lock`.
pub fn load_or_create_fallback_uuid(jz_home: &Path) -> io::Result<String> {
    ensure_real_dir(jz_home)?;
    fs::create_dir_all(jz_home)?;
    set_private_dir_mode(jz_home)?;

    let lock_path = jz_home.join(FALLBACK_LOCK_FILE);
    reject_non_regular_or_symlink(&lock_path)?;
    let mut lock_opts = OpenOptions::new();
    lock_opts.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        lock_opts.mode(0o600);
    }
    let lock_file = lock_opts.open(&lock_path)?;
    lock_file.lock_exclusive()?;

    let result = (|| -> io::Result<String> {
        let path = jz_home.join(FALLBACK_UUID_FILE);
        reject_non_regular_or_symlink(&path)?;
        if let Ok(raw) = fs::read_to_string(&path) {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                return Ok(trimmed.to_string());
            }
        }

        let fresh = Uuid::new_v4().to_string();
        write_private_file_at(&path, FALLBACK_UUID_FILE, format!("{fresh}\n").as_bytes())?;
        Ok(fresh)
    })();

    let _ = lock_file.unlock();
    result
}

fn write_private_file_at(path: &Path, prefix: &str, bytes: &[u8]) -> io::Result<()> {
    let parent = path.parent().ok_or_else(|| {
        io::Error::new(ErrorKind::InvalidInput, "path has no parent directory")
    })?;
    ensure_real_dir(parent)?;
    reject_non_regular_or_symlink(path)?;
    let tmp = parent.join(format!(".{prefix}.tmp.{}", Uuid::new_v4()));
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let write_res = (|| -> io::Result<()> {
        let mut file = opts.open(&tmp)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        file.write_all(bytes)?;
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

// ------------------------------------------------------------------ sealing

fn random_bytes<const N: usize>() -> io::Result<[u8; N]> {
    let mut out = [0u8; N];
    getrandom::getrandom(&mut out)
        .map_err(|e| io::Error::other(format!("OS random source failed: {e}")))?;
    Ok(out)
}

fn derive_wrapping_key(hw_uuid: &str, info: &[u8]) -> io::Result<Zeroizing<[u8; 32]>> {
    let normalized = hw_uuid.trim().to_ascii_lowercase();
    if normalized.is_empty() {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "cannot derive sealing key from empty hardware UUID",
        ));
    }
    let ikm = Zeroizing::new(normalized.into_bytes());
    let hk = Hkdf::<Sha256>::new(Some(SEAL_SALT), &ikm);
    let mut key = Zeroizing::new([0u8; 32]);
    hk.expand(info, &mut *key)
        .map_err(|_| io::Error::other("HKDF key derivation failed"))?;
    Ok(key)
}

fn encrypt_raw(hw_uuid: &str, info: &[u8], secret: &str) -> io::Result<(String, String)> {
    if secret.is_empty() {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "cannot seal empty secret",
        ));
    }
    let key = derive_wrapping_key(hw_uuid, info)?;
    let cipher = Aes256Gcm::new_from_slice(&*key)
        .map_err(|e| io::Error::other(format!("cipher init failed: {e}")))?;
    let nonce_bytes = random_bytes::<SEAL_NONCE_LEN>()?;
    let nonce = Nonce::from_slice(&nonce_bytes);
    let ct = cipher
        .encrypt(nonce, secret.as_bytes())
        .map_err(|_| io::Error::other("token encryption failed"))?;
    Ok((BASE64.encode(nonce_bytes), BASE64.encode(ct)))
}

fn decrypt_raw(hw_uuid: &str, info: &[u8], nonce_b64: &str, ct_b64: &str) -> Option<String> {
    let nonce_bytes = BASE64.decode(nonce_b64.trim()).ok()?;
    if nonce_bytes.len() != SEAL_NONCE_LEN {
        return None;
    }
    let ct = BASE64.decode(ct_b64.trim()).ok()?;
    let key = derive_wrapping_key(hw_uuid, info).ok()?;
    let cipher = Aes256Gcm::new_from_slice(&*key).ok()?;
    let plaintext =
        Zeroizing::new(cipher.decrypt(Nonce::from_slice(&nonce_bytes), ct.as_ref()).ok()?);
    let secret = String::from_utf8(plaintext.to_vec()).ok()?;
    if secret.is_empty() {
        return None;
    }
    Some(secret)
}

/// Seals `secret` with AES-256-GCM using an HKDF-SHA256 (`jz-sealed-v1`) key
/// derived from `hw_uuid` and domain separation string `info`.
///
/// JSON schema: `{"v":1,"nonce":"<12B b64>","ct":"<b64>"}\n`.
pub fn seal_secret_with_info(hw_uuid: &str, info: &[u8], secret: &str) -> io::Result<Vec<u8>> {
    let (nonce, ct) = encrypt_raw(hw_uuid, info, secret)?;
    let payload = SealedPayload {
        v: SEAL_VERSION,
        nonce,
        ct,
    };
    let mut encoded = serde_json::to_vec(&payload)
        .map_err(|e| io::Error::new(ErrorKind::InvalidData, format!("encode sealed secret: {e}")))?;
    encoded.push(b'\n');
    Ok(encoded)
}

/// Unseals a hardware-bound secret payload. Returns `None` on malformed data,
/// wrong version, wrong `info`, or wrong hardware UUID.
pub fn unseal_secret_with_info(hw_uuid: &str, info: &[u8], bytes: &[u8]) -> Option<String> {
    let payload: SealedPayload = serde_json::from_slice(bytes).ok()?;
    if payload.v != SEAL_VERSION {
        return None;
    }
    decrypt_raw(hw_uuid, info, &payload.nonce, &payload.ct)
}

/// Seals a user token using [`SEAL_INFO_USER_TOKEN`].
pub fn seal_token(hw_uuid: &str, token: &str) -> io::Result<Vec<u8>> {
    seal_secret_with_info(hw_uuid, SEAL_INFO_USER_TOKEN, token)
}

/// Unseals a user token sealed by [`seal_token`].
pub fn unseal_token(hw_uuid: &str, bytes: &[u8]) -> Option<String> {
    unseal_secret_with_info(hw_uuid, SEAL_INFO_USER_TOKEN, bytes)
}

/// Seals the canonical `token/user.json` slot with `jz-sealed-v1` envelope metadata.
/// Where the OS id does not last the token is sealed twice: to the OS id for plugins
/// that know nothing else, and to the lasting id so it still opens after a restart.
pub(crate) fn seal_user_slot(ids: &ComputerIds, token: &str) -> io::Result<Vec<u8>> {
    let os_id = ids.passing.as_deref().unwrap_or(&ids.lasting);
    let (nonce, ct) = encrypt_raw(os_id, SEAL_INFO_USER_TOKEN, token)?;
    let home = match ids.passing {
        Some(_) => {
            let (nonce, ct) = encrypt_raw(&ids.lasting, SEAL_INFO_USER_TOKEN, token)?;
            Some(SealedPayload {
                v: SEAL_VERSION,
                nonce,
                ct,
            })
        }
        None => None,
    };
    let payload = SealedUserSlot {
        v: SEAL_VERSION,
        format: SEAL_FORMAT.to_string(),
        credential_kind: "user".to_string(),
        slot: "user".to_string(),
        nonce,
        ct,
        home,
    };
    let mut encoded = serde_json::to_vec(&payload)
        .map_err(|e| io::Error::new(ErrorKind::InvalidData, format!("encode sealed user slot: {e}")))?;
    encoded.push(b'\n');
    Ok(encoded)
}

/// Unseals a `SealedUserSlot` created by [`seal_user_slot`], here or by an older plugin.
/// The flag is false when the slot should be sealed again: an older plugin wrote it,
/// or the computer it was written on is gone.
pub(crate) fn unseal_user_slot(ids: &ComputerIds, slot: &SealedUserSlot) -> Option<(String, bool)> {
    if slot.v != SEAL_VERSION
        || slot.format != SEAL_FORMAT
        || slot.credential_kind != "user"
        || slot.slot != "user"
    {
        return None;
    }
    let os_id = ids.passing.as_deref().unwrap_or(&ids.lasting);
    let here = decrypt_raw(os_id, SEAL_INFO_USER_TOKEN, &slot.nonce, &slot.ct);
    if ids.passing.is_none() {
        return here.map(|token| (token, true));
    }
    let kept = slot
        .home
        .as_ref()
        .and_then(|seal| decrypt_raw(&ids.lasting, SEAL_INFO_USER_TOKEN, &seal.nonce, &seal.ct));
    let current = here.is_some() && kept.is_some();
    here.or(kept).map(|token| (token, current))
}

/// Path to a desktop-app sealed token file inside `<jz_home>/desktop/<filename>`.
pub fn sealed_desktop_token_path(jz_home: &Path, filename: &str) -> PathBuf {
    jz_home.join("desktop").join(filename)
}

/// Atomically writes a hardware-sealed secret to `path` (dir `0700`, file `0600` on Unix),
/// refusing symlinks and non-regular files.
pub fn save_sealed_file_at(
    path: &Path,
    hw_uuid: &str,
    info: &[u8],
    secret: &str,
) -> io::Result<()> {
    let sealed = seal_secret_with_info(hw_uuid, info, secret)?;
    let parent = path.parent().ok_or_else(|| {
        io::Error::new(ErrorKind::InvalidInput, "sealed token path has no parent directory")
    })?;
    if let Some(grandparent) = parent.parent() {
        ensure_real_dir(grandparent)?;
    }
    ensure_real_dir(parent)?;
    fs::create_dir_all(parent)?;
    if let Some(grandparent) = parent.parent() {
        let _ = set_private_dir_mode(grandparent);
    }
    set_private_dir_mode(parent)?;
    reject_non_regular_or_symlink(path)?;

    let prefix = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("sealed");
    write_private_file_at(path, prefix, &sealed)
}

/// Loads and unseals a secret from `path`. Missing, corrupt, or cross-machine files
/// return `Ok(None)`; symlink or non-regular files fail closed with `Err`.
pub fn load_sealed_file_at(
    path: &Path,
    hw_uuid: &str,
    info: &[u8],
) -> io::Result<Option<String>> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                format!("refusing symlink: {}", path.display()),
            ));
        }
        Ok(meta) if !meta.is_file() => {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                format!("refusing non-regular file: {}", path.display()),
            ));
        }
        Ok(meta) => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if meta.permissions().mode() & 0o077 != 0 {
                    return Ok(None);
                }
            }
            let _ = meta;
        }
    }
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    Ok(unseal_secret_with_info(hw_uuid, info, &bytes))
}

/// Removes a sealed token file at `path` if present, refusing symlinks.
pub fn clear_sealed_file_at(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                format!("refusing to remove symlink: {}", path.display()),
            ));
        }
        Ok(_) => {}
    }
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_HW_UUID: &str = "A6E269EC-6BE8-58E0-8EA6-BB7B2D4E195D";
    const EXPECTED_MACOS_VECTOR: &str =
        "d71f742aa876b7de870a503f7ce8c371489bf0cf55ec2dfb165be4f77eea860e";

    #[test]
    fn canonical_machine_id_test_vector() {
        let id = derive_machine_id("macos", TEST_HW_UUID);
        assert_eq!(id, EXPECTED_MACOS_VECTOR);
        assert_eq!(
            derive_machine_id("macos", "  a6e269ec-6be8-58e0-8ea6-bb7b2d4e195d \n"),
            EXPECTED_MACOS_VECTOR
        );
        assert_ne!(derive_machine_id("linux", TEST_HW_UUID), EXPECTED_MACOS_VECTOR);
    }

    #[test]
    fn parse_ioreg_extracts_platform_uuid() {
        let sample = r#"
+-o J316sAP  <class IOPlatformExpertDevice, id 0x100000201>
    {
      "IOPlatformSerialNumber" = "C02TEST1234"
      "IOPlatformUUID" = "A6E269EC-6BE8-58E0-8EA6-BB7B2D4E195D"
    }
"#;
        assert_eq!(
            parse_ioreg_platform_uuid(sample).as_deref(),
            Some(TEST_HW_UUID)
        );
        assert_eq!(parse_ioreg_platform_uuid("no uuid here"), None);
    }

    #[test]
    fn parse_windows_machine_guid_extracts_value() {
        let sample = "\r\nHKEY_LOCAL_MACHINE\\SOFTWARE\\Microsoft\\Cryptography\r\n    MachineGuid    REG_SZ    12345678-9abc-def0-1234-56789abcdef0\r\n";
        assert_eq!(
            parse_windows_machine_guid(sample).as_deref(),
            Some("12345678-9abc-def0-1234-56789abcdef0")
        );
        assert_eq!(parse_windows_machine_guid("unrelated"), None);
    }

    #[test]
    fn label_sanitization_and_truncation() {
        assert_eq!(
            format_device_label("Jacky\u{2019}s-MacBook.local", "macos"),
            "Jacky's-MacBook (macOS)"
        );
        assert_eq!(format_device_label("   ", "linux"), "unknown (Linux)");
        let long_host = "a".repeat(100);
        let label = format_device_label(&long_host, "windows");
        assert!(label.chars().count() <= MAX_LABEL_CHARS);
        assert!(label.ends_with(" (Windows)"));
    }

    #[test]
    fn fallback_uuid_persists_with_fs4_lock_and_private_mode() {
        let tmp = tempfile::tempdir().unwrap();
        let first = load_or_create_fallback_uuid(tmp.path()).unwrap();
        let second = load_or_create_fallback_uuid(tmp.path()).unwrap();
        assert_eq!(first, second);
        assert!(Uuid::parse_str(&first).is_ok());
        assert!(tmp.path().join(FALLBACK_LOCK_FILE).is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(tmp.path().join(FALLBACK_UUID_FILE))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
            let dir_mode = fs::metadata(tmp.path()).unwrap().permissions().mode() & 0o777;
            assert_eq!(dir_mode, 0o700);
        }
    }

    #[test]
    fn seal_and_unseal_round_trip_and_domain_separation() {
        let token = "jz_live_example_durable_token_9876543210";
        let sealed = seal_token(TEST_HW_UUID, token).unwrap();
        assert!(!String::from_utf8_lossy(&sealed).contains(token));

        // Same UUID (case/whitespace normalized) unseals cleanly.
        assert_eq!(
            unseal_token("  a6e269ec-6be8-58e0-8ea6-bb7b2d4e195d\n", &sealed).as_deref(),
            Some(token)
        );
        // Different machine UUID returns None.
        assert_eq!(
            unseal_token("11111111-2222-3333-4444-555555555555", &sealed),
            None
        );
        // Different HKDF info domain returns None.
        assert_eq!(
            unseal_secret_with_info(TEST_HW_UUID, SEAL_INFO_ANYFORM_REFRESH, &sealed),
            None
        );
        // Empty hardware UUID fails closed (never seals).
        assert!(seal_token("   ", token).is_err());
        assert!(seal_token(TEST_HW_UUID, "").is_err());
        assert_eq!(unseal_token(TEST_HW_UUID, b"not-json"), None);
    }

    #[test]
    fn only_a_container_s_own_id_counts_as_passing() {
        let s = |v: &str| Some(v.to_string());
        let id = "f1be8dc0d09e49b89e8ed0451b8800e3";
        // An ordinary computer, and one inside a container that kept its own id.
        assert_eq!(split_os_id(s(id), None), (s(id), None));
        assert_eq!(split_os_id(s(id), s("0b6f3c2e-8f61-4c4b-9a43-5d7c1a2e9f10")), (s(id), None));
        // The container handed its own id to the OS, dashed or not.
        for container in ["f1be8dc0-d09e-49b8-9e8e-d0451b8800e3\n", "F1BE8DC0D09E49B89E8ED0451B8800E3"] {
            assert_eq!(split_os_id(s(id), s(container)), (None, s(id)));
        }
        assert_eq!(split_os_id(None, s(id)), (None, None));
    }

    /// What a plugin released before `home` existed does with the slot.
    fn older_plugin_opens(os_id: &str, bytes: &[u8]) -> Option<String> {
        let slot: serde_json::Value = serde_json::from_slice(bytes).unwrap();
        assert_eq!(slot["format"], SEAL_FORMAT);
        decrypt_raw(
            os_id,
            SEAL_INFO_USER_TOKEN,
            slot["nonce"].as_str().unwrap(),
            slot["ct"].as_str().unwrap(),
        )
    }

    #[test]
    fn a_sign_in_survives_the_cloud_computer_being_replaced() {
        let on = |computer: &str| ComputerIds {
            lasting: "home-folder-id".to_string(),
            passing: Some(computer.to_string()),
        };
        let open = |ids: &ComputerIds, bytes: &[u8]| {
            unseal_user_slot(ids, &serde_json::from_slice(bytes).unwrap())
        };
        let token = "jz_example_token_000000000000000000";
        let found = |current: bool| Some((token.to_string(), current));

        let first = seal_user_slot(&on("computer-a"), token).unwrap();
        assert!(!String::from_utf8_lossy(&first).contains(token));
        assert_eq!(open(&on("computer-a"), &first), found(true));
        assert_eq!(older_plugin_opens("computer-a", &first).as_deref(), Some(token));

        // Replaced: still signed in, and sealing again brings the older plugins back too.
        assert_eq!(older_plugin_opens("computer-b", &first), None);
        assert_eq!(open(&on("computer-b"), &first), found(false));
        let second = seal_user_slot(&on("computer-b"), token).unwrap();
        assert_eq!(open(&on("computer-b"), &second), found(true));
        assert_eq!(older_plugin_opens("computer-b", &second).as_deref(), Some(token));

        // An older plugin signs in on this computer: we take it over and seal it to last.
        let older = ComputerIds { lasting: "computer-b".to_string(), passing: None };
        let by_older = seal_user_slot(&older, token).unwrap();
        assert!(!String::from_utf8_lossy(&by_older).contains("\"home\""));
        assert_eq!(open(&on("computer-b"), &by_older), found(false));

        // Another person's home folder opens nothing, on any computer.
        let stranger = ComputerIds {
            lasting: "another-home".to_string(),
            passing: Some("computer-c".to_string()),
        };
        assert_eq!(open(&stranger, &second), None);
        // An ordinary computer never opens a slot through the extra seal.
        let copied = ComputerIds { lasting: "home-folder-id".to_string(), passing: None };
        assert_eq!(open(&copied, &second), None);
    }

    #[test]
    fn sealed_file_store_enforces_modes_and_refuses_symlinks() {
        let tmp = tempfile::tempdir().unwrap();
        let path = sealed_desktop_token_path(tmp.path(), "anyform-refresh-token.sealed");
        assert_eq!(
            load_sealed_file_at(&path, TEST_HW_UUID, SEAL_INFO_ANYFORM_REFRESH).unwrap(),
            None
        );

        save_sealed_file_at(&path, TEST_HW_UUID, SEAL_INFO_ANYFORM_REFRESH, "rt-secret").unwrap();
        assert_eq!(
            load_sealed_file_at(&path, TEST_HW_UUID, SEAL_INFO_ANYFORM_REFRESH)
                .unwrap()
                .as_deref(),
            Some("rt-secret")
        );
        // Wrong machine returns Ok(None).
        assert_eq!(
            load_sealed_file_at(
                &path,
                "00000000-0000-0000-0000-000000000000",
                SEAL_INFO_ANYFORM_REFRESH
            )
            .unwrap(),
            None
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let file_mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(file_mode, 0o600);
            let dir_mode = fs::metadata(path.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(dir_mode, 0o700);

            // Symlink at target path fails closed on load, save, and clear.
            let real = tmp.path().join("real.sealed");
            fs::write(&real, b"{}").unwrap();
            let link = tmp.path().join("desktop").join("link.sealed");
            std::os::unix::fs::symlink(&real, &link).unwrap();
            assert!(load_sealed_file_at(&link, TEST_HW_UUID, SEAL_INFO_ANYFORM_REFRESH).is_err());
            assert!(
                save_sealed_file_at(&link, TEST_HW_UUID, SEAL_INFO_ANYFORM_REFRESH, "rt").is_err()
            );
            assert!(clear_sealed_file_at(&link).is_err());
        }

        clear_sealed_file_at(&path).unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn current_machine_and_fail_closed_resolve_return_valid_identity() {
        let m = current_machine();
        assert_eq!(m.machine_id.len(), 64);
        assert!(m
            .machine_id
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
        assert!(!m.label.is_empty() && m.label.chars().count() <= MAX_LABEL_CHARS);

        let tmp = tempfile::tempdir().unwrap();
        let resolved = resolve_machine_identity_in(tmp.path()).unwrap();
        assert_eq!(resolved.machine_id, m.machine_id);
    }
}
