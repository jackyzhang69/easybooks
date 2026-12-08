//! Slim packages: the CLI is a release asset pinned by `runtime-manifest.json`
//! and the package ships only a bootstrap stub. Every failure must leave the
//! previous `current` untouched and never leave a stub or partial file behind.

mod common;

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use common::{dead_base, Reply, Server};
use jz_plugin_lifecycle::fetch::{FetchError, FetchPolicy};
use jz_plugin_lifecycle::install::{fresh_install, platform_id, InstallRequest};
use jz_plugin_lifecycle::release::{
    cli_asset, install_from_release, installed_cli_if_ready, plugin_id_of, ReleaseError,
};
use sha2::{Digest, Sha256};

const ID: &str = "demo";
const BIN: &str = "demo-cli";
const VERSION: &str = "1.2.3";
const STUB: &[u8] = b"BOOTSTRAP-STUB";

fn real_cli() -> Vec<u8> {
    let mut bytes = b"REAL-CLI-".to_vec();
    bytes.extend(std::iter::repeat_n(b'x', 200_000));
    bytes
}

fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn bin_file() -> String {
    if cfg!(windows) {
        format!("{BIN}.exe")
    } else {
        BIN.to_string()
    }
}

fn asset_name() -> String {
    format!("{BIN}-{}", platform_id())
}

fn write(path: &Path, bytes: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

/// A slim package: stub at the CLI path, manifest pinning `cli` as the asset.
fn slim_package(dir: &Path, version: &str, cli: &[u8]) -> PathBuf {
    let manifest = serde_json::json!({
        "schema_version": 1,
        "product": ID,
        "version": version,
        "binary": {
            "name": BIN,
            "release": {
                "host": "github-releases",
                "repo": "owner/plugins",
                "tag": format!("{ID}-v{version}"),
            },
        },
        "platforms": {
            platform_id(): {
                "path": format!("bin/{}/{}", platform_id(), bin_file()),
                "asset": asset_name(),
                "sha256": sha(cli),
                "size": cli.len(),
            }
        },
    });
    write(
        &dir.join("runtime-manifest.json"),
        manifest.to_string().as_bytes(),
    );
    write(&dir.join("bin").join(platform_id()).join(bin_file()), STUB);
    write(&dir.join("skills/demo/SKILL.md"), b"skill");
    dir.to_path_buf()
}

fn instant() -> FetchPolicy {
    FetchPolicy {
        total_timeout: Duration::from_secs(20),
        retry_delays: vec![Duration::from_millis(5); 2],
    }
}

fn request<'a>(home: &'a Path, package: &'a Path) -> InstallRequest<'a> {
    InstallRequest {
        plugin_id: ID,
        binary_name: BIN,
        package_root: package,
        stale_caches: &[],
        home,
        host_cache_roots: &[],
    }
}

fn names(dir: &Path) -> BTreeSet<String> {
    fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect()
}

fn set(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|s| s.to_string()).collect()
}

fn current_cli(home: &Path) -> PathBuf {
    home.join("plugins")
        .join(ID)
        .join("current/bin")
        .join(platform_id())
        .join(bin_file())
}

struct World {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    home: PathBuf,
}

impl World {
    fn new() -> World {
        let tmp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();
        let home = root.join("home");
        fs::create_dir_all(&home).unwrap();
        World {
            _tmp: tmp,
            root,
            home,
        }
    }

    /// An already-installed real `current` at `version`.
    fn install_old(&self, version: &str) {
        let old = slim_package(&self.root.join("old-pkg"), version, b"OLD");
        write(
            &old.join("bin").join(platform_id()).join(bin_file()),
            b"OLD",
        );
        fresh_install(&request(&self.home, &old)).unwrap();
        fs::remove_dir_all(&old).unwrap();
    }

    /// Nothing but `current` may remain, and no staging file anywhere.
    fn assert_no_residue(&self) {
        let root = self.home.join("plugins").join(ID);
        if root.exists() {
            assert!(
                names(&root).is_subset(&set(&["current", ".install.lock"])),
                "{:?}",
                names(&root)
            );
        }
        fn walk(dir: &Path, found: &mut Vec<PathBuf>) {
            for entry in fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                if path.to_string_lossy().ends_with(".part") {
                    found.push(path.clone());
                }
                if fs::symlink_metadata(&path).unwrap().is_dir() {
                    walk(&path, found);
                }
            }
        }
        let mut found = Vec::new();
        walk(&self.home, &mut found);
        assert!(found.is_empty(), "partial downloads left: {found:?}");
    }
}

#[test]
fn installs_the_pinned_asset_and_switches_current() {
    let w = World::new();
    w.install_old("1.0.0");
    let cli = real_cli();
    let server = Server::start(vec![Reply::Body(cli.clone())]);
    let pkg = slim_package(&w.root.join("host-pkg"), VERSION, &cli);

    let report =
        install_from_release(&request(&w.home, &pkg), Some(&server.base), &instant()).unwrap();

    assert_eq!(report.version, VERSION);
    assert_eq!(fs::read(&report.binary).unwrap(), cli);
    assert_eq!(report.binary, current_cli(&w.home));
    assert_eq!(
        server.paths.lock().unwrap().as_slice(),
        [format!("/{ID}-v{VERSION}/{}", asset_name())]
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&report.binary).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o755);
    }
    // The package's other files came along; the host package is untouched.
    assert!(w
        .home
        .join("plugins/demo/current/skills/demo/SKILL.md")
        .is_file());
    assert_eq!(
        fs::read(pkg.join("bin").join(platform_id()).join(bin_file())).unwrap(),
        STUB
    );
    w.assert_no_residue();

    let asset = cli_asset(&pkg, ID, platform_id(), Some(&server.base)).unwrap();
    assert_eq!(
        installed_cli_if_ready(&w.home, ID, BIN, &pkg, &asset),
        Some(report.binary)
    );
}

#[test]
fn a_stub_in_current_never_counts_as_the_installed_cli_and_heals_itself() {
    let w = World::new();
    let cli = real_cli();
    // What an older CLI's sync does: copy the slim package, stub included, into `current`.
    let pkg = slim_package(&w.root.join("host-pkg"), VERSION, &cli);
    fresh_install(&request(&w.home, &pkg)).unwrap();
    let current = w.home.join("plugins").join(ID).join("current");
    assert_eq!(fs::read(current_cli(&w.home)).unwrap(), STUB);

    let asset = cli_asset(&pkg, ID, platform_id(), None).unwrap();
    assert_eq!(installed_cli_if_ready(&w.home, ID, BIN, &pkg, &asset), None);

    // The stub runs from `current`: its package root *is* `current`.
    let server = Server::start(vec![Reply::Body(cli.clone())]);
    let report =
        install_from_release(&request(&w.home, &current), Some(&server.base), &instant()).unwrap();

    assert_eq!(fs::read(&report.binary).unwrap(), cli);
    assert_eq!(server.hits(), 1);
    w.assert_no_residue();
    assert!(installed_cli_if_ready(&w.home, ID, BIN, &pkg, &asset).is_some());
}

#[test]
fn an_installed_cli_that_differs_in_one_byte_is_not_ready() {
    let w = World::new();
    let cli = real_cli();
    let pkg = slim_package(&w.root.join("host-pkg"), VERSION, &cli);
    let server = Server::start(vec![Reply::Body(cli.clone())]);
    install_from_release(&request(&w.home, &pkg), Some(&server.base), &instant()).unwrap();
    let asset = cli_asset(&pkg, ID, platform_id(), None).unwrap();
    assert!(installed_cli_if_ready(&w.home, ID, BIN, &pkg, &asset).is_some());

    let mut tampered = cli.clone();
    tampered[1000] ^= 1;
    fs::write(current_cli(&w.home), tampered).unwrap();
    assert_eq!(installed_cli_if_ready(&w.home, ID, BIN, &pkg, &asset), None);
}

#[test]
fn a_wrong_digest_of_the_right_size_is_refused_and_current_is_kept() {
    let w = World::new();
    w.install_old("1.0.0");
    let cli = real_cli();
    let mut evil = cli.clone();
    evil[5] ^= 0xff;
    let server = Server::start(vec![Reply::Body(evil)]);
    let pkg = slim_package(&w.root.join("host-pkg"), VERSION, &cli);

    let error =
        install_from_release(&request(&w.home, &pkg), Some(&server.base), &instant()).unwrap_err();

    assert_eq!(error, ReleaseError::Download(FetchError::ChecksumMismatch));
    assert_eq!(server.hits(), 1, "a damaged asset is never retried");
    assert_eq!(fs::read(current_cli(&w.home)).unwrap(), b"OLD");
    w.assert_no_residue();
}

#[test]
fn a_larger_body_or_a_conflicting_length_is_a_size_mismatch() {
    let w = World::new();
    w.install_old("1.0.0");
    let cli = real_cli();
    let pkg = slim_package(&w.root.join("host-pkg"), VERSION, &cli);

    let mut longer = cli.clone();
    longer.push(0);
    let server = Server::start(vec![Reply::Body(longer)]);
    let error =
        install_from_release(&request(&w.home, &pkg), Some(&server.base), &instant()).unwrap_err();
    assert_eq!(error, ReleaseError::Download(FetchError::SizeMismatch));
    assert_eq!(server.hits(), 1);
    assert_eq!(fs::read(current_cli(&w.home)).unwrap(), b"OLD");
    w.assert_no_residue();
}

#[test]
fn a_truncated_download_is_retried_and_then_succeeds() {
    let w = World::new();
    let cli = real_cli();
    let server = Server::start(vec![
        Reply::Cut {
            declared: cli.len(),
            body: cli[..cli.len() / 3].to_vec(),
        },
        Reply::Body(cli.clone()),
    ]);
    let pkg = slim_package(&w.root.join("host-pkg"), VERSION, &cli);

    let report =
        install_from_release(&request(&w.home, &pkg), Some(&server.base), &instant()).unwrap();

    assert_eq!(server.hits(), 2);
    assert_eq!(fs::read(&report.binary).unwrap(), cli);
    w.assert_no_residue();
}

#[test]
fn a_download_that_stays_truncated_fails_without_installing_anything() {
    let w = World::new();
    w.install_old("1.0.0");
    let cli = real_cli();
    let server = Server::start(vec![Reply::Cut {
        declared: cli.len(),
        body: cli[..1000].to_vec(),
    }]);
    let pkg = slim_package(&w.root.join("host-pkg"), VERSION, &cli);

    let error =
        install_from_release(&request(&w.home, &pkg), Some(&server.base), &instant()).unwrap_err();

    assert_eq!(error, ReleaseError::Download(FetchError::Truncated));
    assert_eq!(server.hits(), 3, "one attempt plus two retries");
    assert_eq!(fs::read(current_cli(&w.home)).unwrap(), b"OLD");
    w.assert_no_residue();
}

#[test]
fn a_server_error_is_retried_but_a_missing_asset_is_not() {
    let w = World::new();
    let cli = real_cli();
    let pkg = slim_package(&w.root.join("host-pkg"), VERSION, &cli);

    let flaky = Server::start(vec![Reply::Status(503), Reply::Body(cli.clone())]);
    install_from_release(&request(&w.home, &pkg), Some(&flaky.base), &instant()).unwrap();
    assert_eq!(flaky.hits(), 2);

    let w2 = World::new();
    let missing = Server::start(vec![Reply::Status(404)]);
    let error = install_from_release(&request(&w2.home, &pkg), Some(&missing.base), &instant())
        .unwrap_err();
    assert_eq!(
        error,
        ReleaseError::Download(FetchError::Unavailable("http 404".into()))
    );
    assert_eq!(missing.hits(), 1);
    assert!(!w2.home.join("plugins/demo/current").exists());
    w2.assert_no_residue();
}

#[test]
fn no_network_is_unavailable_and_leaves_current_alone() {
    let w = World::new();
    w.install_old("1.0.0");
    let cli = real_cli();
    let pkg = slim_package(&w.root.join("host-pkg"), VERSION, &cli);

    let error =
        install_from_release(&request(&w.home, &pkg), Some(&dead_base()), &instant()).unwrap_err();

    assert!(matches!(
        error,
        ReleaseError::Download(FetchError::Unavailable(_))
    ));
    assert_eq!(fs::read(current_cli(&w.home)).unwrap(), b"OLD");
    w.assert_no_residue();
}

#[cfg(unix)]
#[test]
fn a_linked_install_root_or_plugins_dir_is_refused_before_any_request() {
    let cli = real_cli();
    for link_plugins_dir in [false, true] {
        let w = World::new();
        let outside = w.root.join("outside");
        fs::create_dir_all(&outside).unwrap();
        if link_plugins_dir {
            std::os::unix::fs::symlink(&outside, w.home.join("plugins")).unwrap();
        } else {
            fs::create_dir_all(w.home.join("plugins")).unwrap();
            std::os::unix::fs::symlink(&outside, w.home.join("plugins").join(ID)).unwrap();
        }
        let server = Server::start(vec![Reply::Body(cli.clone())]);
        let pkg = slim_package(&w.root.join("host-pkg"), VERSION, &cli);

        let result = install_from_release(&request(&w.home, &pkg), Some(&server.base), &instant());

        assert!(result.is_err());
        assert_eq!(server.hits(), 0, "no download through a linked ancestor");
        assert_eq!(
            names(&outside),
            set(&[]),
            "nothing written through the link"
        );
    }
}

#[cfg(unix)]
#[test]
fn a_symlink_planted_at_the_cli_path_is_not_followed() {
    // `incoming` is built by this process; a package whose CLI path is a link is
    // simply not copied, and the verified asset is written as a regular file.
    let w = World::new();
    let cli = real_cli();
    let pkg = slim_package(&w.root.join("host-pkg"), VERSION, &cli);
    let victim = w.root.join("victim");
    fs::write(&victim, b"keep").unwrap();
    let stub = pkg.join("bin").join(platform_id()).join(bin_file());
    fs::remove_file(&stub).unwrap();
    std::os::unix::fs::symlink(&victim, &stub).unwrap();
    let server = Server::start(vec![Reply::Body(cli.clone())]);

    let report =
        install_from_release(&request(&w.home, &pkg), Some(&server.base), &instant()).unwrap();

    assert_eq!(fs::read(&victim).unwrap(), b"keep");
    assert!(!fs::symlink_metadata(&report.binary)
        .unwrap()
        .file_type()
        .is_symlink());
    assert_eq!(fs::read(&report.binary).unwrap(), cli);
}

#[test]
fn the_manifest_pin_must_be_complete_and_bind_this_version() {
    let w = World::new();
    let cli = real_cli();
    let pkg = slim_package(&w.root.join("pkg"), VERSION, &cli);
    let manifest_path = pkg.join("runtime-manifest.json");
    let good: serde_json::Value =
        serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    let plat = platform_id();
    let server = Server::start(vec![Reply::Body(cli.clone())]);

    type Mutation = Box<dyn Fn(&mut serde_json::Value)>;
    let mutations: Vec<(&str, Mutation)> = vec![
        (
            "tag for another version",
            Box::new(|m| m["binary"]["release"]["tag"] = "demo-v9.9.9".into()),
        ),
        (
            "tag for another plugin",
            Box::new(|m| m["binary"]["release"]["tag"] = "other-v1.2.3".into()),
        ),
        (
            "asset path traversal",
            Box::new(move |m| m["platforms"][plat]["asset"] = "../evil".into()),
        ),
        (
            "short digest",
            Box::new(move |m| m["platforms"][plat]["sha256"] = "abc".into()),
        ),
        (
            "no size",
            Box::new(move |m| {
                m["platforms"][plat].as_object_mut().unwrap().remove("size");
            }),
        ),
        (
            "foreign host",
            Box::new(|m| m["binary"]["release"]["host"] = "example.com".into()),
        ),
        (
            "repo is not owner/name",
            Box::new(|m| m["binary"]["release"]["repo"] = "../x".into()),
        ),
    ];
    for (label, mutate) in mutations {
        let mut manifest = good.clone();
        mutate(&mut manifest);
        fs::write(&manifest_path, manifest.to_string()).unwrap();
        let result = install_from_release(&request(&w.home, &pkg), Some(&server.base), &instant());
        assert!(
            matches!(result, Err(ReleaseError::Manifest(_))),
            "{label}: {result:?}"
        );
    }
    assert_eq!(server.hits(), 0);
    assert!(!w.home.join("plugins/demo/current").exists());
}

#[test]
fn the_asset_base_override_replaces_github_and_must_be_http() {
    let w = World::new();
    let cli = real_cli();
    let pkg = slim_package(&w.root.join("pkg"), VERSION, &cli);
    let name = asset_name();

    let default = cli_asset(&pkg, ID, platform_id(), None).unwrap();
    assert_eq!(
        default.url,
        format!("https://github.com/owner/plugins/releases/download/{ID}-v{VERSION}/{name}")
    );
    let mirrored = cli_asset(&pkg, ID, platform_id(), Some("http://127.0.0.1:9/m/")).unwrap();
    assert_eq!(
        mirrored.url,
        format!("http://127.0.0.1:9/m/{ID}-v{VERSION}/{name}")
    );
    // Same pin either way: an override changes the place, never what is accepted.
    assert_eq!(
        (&default.sha256, default.size),
        (&mirrored.sha256, mirrored.size)
    );
    assert!(cli_asset(&pkg, ID, platform_id(), Some("file:///etc")).is_err());
    assert!(cli_asset(&pkg, ID, platform_id(), Some("ftp://x")).is_err());
}

#[test]
fn plugin_id_comes_from_the_manifest_then_the_host_manifest() {
    let w = World::new();
    let pkg = slim_package(&w.root.join("pkg"), VERSION, &real_cli());
    assert_eq!(plugin_id_of(&pkg).as_deref(), Some(ID));

    let bare = w.root.join("bare");
    write(
        &bare.join("runtime-manifest.json"),
        b"{\"version\":\"1.0.0\"}",
    );
    write(
        &bare.join(".claude-plugin/plugin.json"),
        b"{\"name\":\"viahost\"}",
    );
    assert_eq!(plugin_id_of(&bare).as_deref(), Some("viahost"));

    write(
        &bare.join(".claude-plugin/plugin.json"),
        b"{\"name\":\"../x\"}",
    );
    assert_eq!(plugin_id_of(&bare), None);
}
