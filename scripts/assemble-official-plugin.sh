#!/usr/bin/env bash
# Assemble a complete EasyBooks public plugin tree from source + signed stage bins.
# Usage: assemble-official-plugin.sh <signed-stage-dir> <out-plugin-dir>
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
source "$ROOT/scripts/export-release-rustflags.sh"
STAGE="${1:?signed stage dir}"
OUT="${2:?output plugin dir}"
rm -rf "$OUT"
mkdir -p "$OUT/bin/darwin-arm64" "$OUT/bin/win32-x64" "$OUT/bin/linux-x64" "$OUT/skills" "$OUT/scripts"
cp -R "$ROOT/plugin-metadata/.claude-plugin" "$OUT/"
cp -R "$ROOT/plugin-metadata/.codex-plugin" "$OUT/"
cp "$ROOT/plugin-metadata/runtime-manifest.json" "$OUT/"
cp "$ROOT/plugin-metadata/README.md" "$OUT/"
# DeepSeek Harness bundle layer (delivery/plugin-policy.md required host surface).
cp "$ROOT/plugin-metadata/package.json" "$OUT/package.json"
cp "$ROOT/plugin-metadata/cordis.patch.yml" "$OUT/cordis.patch.yml"
cp "$ROOT/plugin-metadata/index.js" "$OUT/index.js"
cp -R "$ROOT/.claude/skills/easybooks" "$OUT/skills/easybooks"
for s in verify-package verify-release-assets verify-install; do
  cp "$ROOT/plugin-metadata/scripts/$s" "$OUT/scripts/$s"
  chmod +x "$OUT/scripts/$s"
done
cp "$STAGE/cli-aarch64-apple-darwin/easybooks" "$OUT/bin/darwin-arm64/easybooks"
cp "$STAGE/cli-x86_64-pc-windows-gnu/easybooks.exe" "$OUT/bin/win32-x64/easybooks.exe"
cp "$STAGE/cli-x86_64-unknown-linux-gnu/easybooks" "$OUT/bin/linux-x64/easybooks"
chmod +x "$OUT/bin/darwin-arm64/easybooks" "$OUT/bin/linux-x64/easybooks"
# Post-sign "Seal immutable signed stage" already wrote these next to the
# STAGE bins. The marketplace drop was copying only the two binaries. Pre-sign
# preflight assemble has no sidecars yet — copy only when the pair is present.
MAC_SUM="$STAGE/cli-aarch64-apple-darwin/easybooks.sha256"
WIN_SUM="$STAGE/cli-x86_64-pc-windows-gnu/easybooks.exe.sha256"
LINUX_SUM="$STAGE/cli-x86_64-unknown-linux-gnu/easybooks.sha256"
if [ -f "$MAC_SUM" ] || [ -f "$WIN_SUM" ] || [ -f "$LINUX_SUM" ]; then
  test -f "$MAC_SUM" || { echo "assemble-official-plugin: missing $MAC_SUM" >&2; exit 1; }
  test -f "$WIN_SUM" || { echo "assemble-official-plugin: missing $WIN_SUM" >&2; exit 1; }
  test -f "$LINUX_SUM" || { echo "assemble-official-plugin: missing $LINUX_SUM" >&2; exit 1; }
  cp "$MAC_SUM" "$OUT/bin/darwin-arm64/easybooks.sha256"
  cp "$WIN_SUM" "$OUT/bin/win32-x64/easybooks.exe.sha256"
  cp "$LINUX_SUM" "$OUT/bin/linux-x64/easybooks.sha256"
fi
# DeepSeek Harness bundle: identity/version/patch-ref must match the plugin release.
VERSION="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["version"])' "$OUT/.claude-plugin/plugin.json")"
python3 - "$OUT/package.json" "$VERSION" <<'PY'
import json, pathlib, sys
pkg = json.loads(pathlib.Path(sys.argv[1]).read_text(encoding="utf-8"))
problems = []
if pkg.get("name") != "dsh-easybooks":
    problems.append(f"name={pkg.get('name')!r} (expected 'dsh-easybooks')")
if pkg.get("version") != sys.argv[2]:
    problems.append(f"version={pkg.get('version')!r} (expected {sys.argv[2]!r})")
if ((pkg.get("dsh") or {}).get("bundle") or {}).get("patch") != "./cordis.patch.yml":
    problems.append("dsh.bundle.patch must be './cordis.patch.yml'")
if problems:
    raise SystemExit(
        "assemble-official-plugin: DeepSeek Harness package.json mismatch: " + "; ".join(problems)
    )
PY

python3 - "$OUT" "$(git -C "$ROOT" rev-parse HEAD)" "$VERSION" <<'PY'
import hashlib, json, pathlib, sys
root = pathlib.Path(sys.argv[1])
sha = sys.argv[2]
version = sys.argv[3]
rm = json.loads((root / "runtime-manifest.json").read_text())
rm["product"] = "easybooks"
rm["version"] = version
rm["source_sha"] = sha
release = {
    "host": "github-releases",
    "repo": "jackyzhang69/plugins",
    "tag": f"easybooks-v{version}",
}
rm["release"] = release
rm.pop("bootstrap", None)
binary = rm.get("binary") if isinstance(rm.get("binary"), dict) else {}
binary["release"] = release
platforms = binary.get("platforms") if isinstance(binary.get("platforms"), dict) else {}
top_platforms = {}
assets = {
    "darwin-arm64": "easybooks-darwin-arm64",
    "win32-x64": "easybooks-win32-x64.exe",
    "linux-x64": "easybooks-linux-x64",
}
for plat, entry in platforms.items():
    if not isinstance(entry, dict):
        continue
    rel = entry.get("entrypoint") or entry.get("path")
    if not rel:
        raise SystemExit(f"assemble-official-plugin: {plat} missing entrypoint")
    entry["path"] = rel
    entry["entrypoint"] = rel
    entry["asset"] = assets[plat]
    artifact = root / rel
    if artifact.is_file():
        entry["size"] = artifact.stat().st_size
    sidecar = artifact.with_name(artifact.name + ".sha256")
    if sidecar.is_file():
        if not artifact.is_file():
            raise SystemExit(f"assemble-official-plugin: missing {rel}")
        digest = sidecar.read_text(encoding="utf-8").strip().split()[0]
        actual = hashlib.sha256(artifact.read_bytes()).hexdigest()
        if digest != actual:
            raise SystemExit(
                f"assemble-official-plugin: {sidecar.name}={digest} does not match {rel}={actual}"
            )
        entry["sha256"] = digest
    top_platforms[plat] = dict(entry)
rm["binary"] = binary
rm["platforms"] = top_platforms
(root / "runtime-manifest.json").write_text(json.dumps(rm, indent=2) + "\n")
PY
echo "assembled $OUT"
