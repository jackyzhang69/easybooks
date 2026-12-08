//! Release-hosted CLI: a *slim* package ships only a bootstrap stub at
//! `bin/<platform>/<binary>`; the real CLI is a public release asset whose
//! `sha256` and `size` are pinned in `runtime-manifest.json`. This module reads
//! those pins, builds the download URL, decides whether the installed CLI is
//! already the pinned one, and installs the verified asset through the same
//! write → switch → delete transaction as every other install.
//!
//! Manifest contract (per platform, `platforms.<id>` first, then
//! `binary.platforms.<id>`): `asset` (a single file name), `sha256`, `size`
//! (or `size_bytes`). Release identity (`binary.release`, then `release`):
//! `host == "github-releases"`, `repo` (`owner/name`) and `tag`, which must be
//! `<plugin_id>-v<version>`.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde_json::Value;
use sha2::{Digest, Sha256};

use std::cell::RefCell;

use crate::fetch::{FetchError, FetchPolicy};
use crate::install::{
    binary_file_name, install_with_release_cli, is_real_dir, is_regular_file, package_version,
    platform_id, read_small_json, valid_plugin_id, InstallError, InstallReport, InstallRequest,
    ReleaseCli,
};

/// Replaces `https://github.com/<repo>/releases/download` as the asset base:
/// the asset is read from `<base>/<tag>/<asset>`. Integrity is always the
/// manifest pin, so an override can redirect bytes but never change which
/// bytes are accepted. Used for local mirrors and installed-plugin rehearsal.
pub const ASSET_BASE_ENV: &str = "JZ_PLUGIN_ASSET_BASE_URL";

const RELEASES_HOST: &str = "https://github.com";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliAsset {
    pub name: String,
    pub sha256: String,
    pub size: u64,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReleaseError {
    /// The manifest does not describe a usable release CLI for this platform.
    Manifest(String),
    /// The pinned asset could not be fetched or did not match its pin. Nothing
    /// was switched; `current` is untouched.
    Download(FetchError),
    Install(InstallError),
}

impl std::fmt::Display for ReleaseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ReleaseError::Manifest(detail) => write!(f, "release manifest: {detail}"),
            ReleaseError::Download(error) => write!(f, "{error}"),
            ReleaseError::Install(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for ReleaseError {}

fn single_component(value: &str) -> bool {
    !value.is_empty()
        && value != "."
        && value != ".."
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64 && value.chars().all(|c| c.is_ascii_hexdigit())
}

/// The plugin id a package belongs to: manifest `product`, else the Claude
/// Code host manifest `name` (the catalog name equals the plugin id).
pub fn plugin_id_of(package: &Path) -> Option<String> {
    let from_manifest = read_small_json(&package.join("runtime-manifest.json"))
        .and_then(|manifest| manifest.get("product")?.as_str().map(str::to_owned));
    let id = from_manifest.or_else(|| {
        read_small_json(&package.join(".claude-plugin").join("plugin.json"))
            .and_then(|plugin| plugin.get("name")?.as_str().map(str::to_owned))
    })?;
    valid_plugin_id(&id).then_some(id)
}

fn release_identity(manifest: &Value) -> Option<(&str, &str, &str)> {
    let release = manifest
        .pointer("/binary/release")
        .or_else(|| manifest.pointer("/release"))?;
    Some((
        release.get("host")?.as_str()?,
        release.get("repo")?.as_str()?,
        release.get("tag")?.as_str()?,
    ))
}

fn asset_descriptor<'a>(manifest: &'a Value, platform: &str) -> Option<&'a Value> {
    ["/platforms", "/binary/platforms"].iter().find_map(|base| {
        let entry = manifest.pointer(base)?.get(platform)?;
        entry.get("asset").is_some().then_some(entry)
    })
}

/// The release asset pinned for `platform`, with its download URL.
/// `base_override` replaces the GitHub release base (see [`ASSET_BASE_ENV`]).
pub fn cli_asset(
    package: &Path,
    plugin_id: &str,
    platform: &str,
    base_override: Option<&str>,
) -> Result<CliAsset, ReleaseError> {
    let bad = |detail: &str| ReleaseError::Manifest(detail.to_string());
    let manifest = read_small_json(&package.join("runtime-manifest.json"))
        .ok_or_else(|| bad("runtime-manifest.json is missing or unreadable"))?;
    let version = package_version(package).ok_or_else(|| bad("no product version"))?;
    let entry = asset_descriptor(&manifest, platform)
        .ok_or_else(|| bad("no release asset is pinned for this platform"))?;
    let name = entry
        .get("asset")
        .and_then(Value::as_str)
        .filter(|name| single_component(name))
        .ok_or_else(|| bad("asset name is not a single file name"))?;
    let sha256 = entry
        .get("sha256")
        .and_then(Value::as_str)
        .filter(|value| is_sha256_hex(value))
        .ok_or_else(|| bad("asset sha256 is not a 64-hex digest"))?;
    let size = entry
        .get("size")
        .or_else(|| entry.get("size_bytes"))
        .and_then(Value::as_u64)
        .filter(|size| *size > 0)
        .ok_or_else(|| bad("asset size is missing"))?;
    let (host, repo, tag) =
        release_identity(&manifest).ok_or_else(|| bad("no release identity in the manifest"))?;
    if host != "github-releases" {
        return Err(bad("release host is not github-releases"));
    }
    let repo_ok = repo
        .split_once('/')
        .is_some_and(|(owner, name)| single_component(owner) && single_component(name));
    if !repo_ok {
        return Err(bad("release repo is not owner/name"));
    }
    if tag != format!("{plugin_id}-v{version}") {
        return Err(bad("release tag does not bind this plugin version"));
    }
    let url = match base_override {
        Some(base) => {
            if !(base.starts_with("http://") || base.starts_with("https://")) {
                return Err(bad("asset base override must be an http(s) URL"));
            }
            format!("{}/{tag}/{name}", base.trim_end_matches('/'))
        }
        None => format!("{RELEASES_HOST}/{repo}/releases/download/{tag}/{name}"),
    };
    Ok(CliAsset {
        name: name.to_string(),
        sha256: sha256.to_ascii_lowercase(),
        size,
        url,
    })
}

/// The [`ASSET_BASE_ENV`] value of the process environment, when set.
pub fn asset_base_from_env() -> Option<String> {
    std::env::var(ASSET_BASE_ENV).ok().filter(|v| !v.is_empty())
}

fn file_sha256(path: &Path) -> Option<String> {
    let mut file = fs::File::open(path).ok()?;
    let mut hash = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let count = file.read(&mut buffer).ok()?;
        if count == 0 {
            return Some(format!("{:x}", hash.finalize()));
        }
        hash.update(&buffer[..count]);
    }
}

/// The installed CLI when `plugins/<id>/current` already is this package's
/// version *and* its CLI bytes are exactly the pinned asset (a bootstrap stub,
/// or any other bytes, never qualifies). `None` means: materialize.
pub fn installed_cli_if_ready(
    home: &Path,
    plugin_id: &str,
    binary_name: &str,
    package: &Path,
    asset: &CliAsset,
) -> Option<PathBuf> {
    let current = home.join("plugins").join(plugin_id).join("current");
    if !is_real_dir(&current) || package_version(&current)? != package_version(package)? {
        return None;
    }
    let binary = current
        .join("bin")
        .join(platform_id())
        .join(binary_file_name(binary_name));
    if !is_regular_file(&binary) || fs::metadata(&binary).ok()?.len() != asset.size {
        return None;
    }
    (file_sha256(&binary)? == asset.sha256).then_some(binary)
}

/// Install the package at `req.package_root` as `current`, with its CLI being
/// the pinned release asset (verified before anything is switched).
/// `asset_base` is the [`ASSET_BASE_ENV`] override, `None` for GitHub.
pub fn install_from_release(
    req: &InstallRequest,
    asset_base: Option<&str>,
    policy: &FetchPolicy,
) -> Result<InstallReport, ReleaseError> {
    let asset = cli_asset(req.package_root, req.plugin_id, platform_id(), asset_base)?;
    let cli = ReleaseCli {
        asset: &asset,
        policy,
        failure: RefCell::new(None),
    };
    install_with_release_cli(req, &cli).map_err(|error| match cli.failure.take() {
        Some(fetch) => ReleaseError::Download(fetch),
        None => ReleaseError::Install(error),
    })
}
