#!/usr/bin/env bash
# Build and package Linux x64 and Windows x64 Haltd releases into release/.
# Works cross-platform from Linux using cargo-xwin + MSVC CRT/SDK cache.
#
# Usage:
#   scripts/build-release.sh [--linux-only | --windows-only] [--pre-release] [--preview]

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

BUILD_LINUX=1
BUILD_WINDOWS=1
PRE_RELEASE=0
PREVIEW_CHANNEL=0

while (($# > 0)); do
  case "$1" in
    --linux-only)
      BUILD_LINUX=1
      BUILD_WINDOWS=0
      ;;
    --windows-only)
      BUILD_LINUX=0
      BUILD_WINDOWS=1
      ;;
    --pre-release)
      PRE_RELEASE=1
      ;;
    --preview)
      PREVIEW_CHANNEL=1
      ;;
    -h|--help)
      sed -n '2,8p' "${BASH_SOURCE[0]}"
      exit 0
      ;;
    *)
      echo "Unknown option: $1" >&2
      exit 2
      ;;
  esac
  shift
done

read_pkg_json_version() {
  python3 -c 'import json, sys; print(json.load(open(sys.argv[1], encoding="utf-8"))["version"])' "$1"
}

read_cargo_workspace_version() {
  python3 -c '
import pathlib, tomllib, sys
data = tomllib.loads(pathlib.Path(sys.argv[1]).read_text(encoding="utf-8"))
print(data["workspace"]["package"]["version"])
' "$1"
}

VERSION="$(read_pkg_json_version "$ROOT/vscode-ext/package.json")"
WEBUI_VERSION="$(read_pkg_json_version "$ROOT/webui/package.json")"
CARGO_VERSION="$(read_cargo_workspace_version "$ROOT/Cargo.toml")"

if [[ "$VERSION" != "$WEBUI_VERSION" || "$VERSION" != "$CARGO_VERSION" ]]; then
  echo "Version mismatch: Cargo.toml=$CARGO_VERSION, vscode-ext=$VERSION, webui=$WEBUI_VERSION" >&2
  exit 1
fi

GIT_SHA="$(git -C "$ROOT" rev-parse --short=8 HEAD 2>/dev/null || true)"
if [[ -n "${HALTD_BUILD_ID:-}" ]]; then
  BUILD_ID="$HALTD_BUILD_ID"
elif [[ -n "$GIT_SHA" ]]; then
  BUILD_ID="${VERSION}+${GIT_SHA}"
else
  BUILD_ID="haltd-${VERSION}"
fi
export HALTD_BUILD_ID="$BUILD_ID"

echo "==> Building Haltd release v$VERSION (buildId=$BUILD_ID) from $ROOT"

VSCODE_BIN_DIR="$ROOT/vscode-ext/bin"
PREVIEW_STAGE_DIR="$ROOT/target/preview-vsix-stage"
cleanup() {
  rm -rf "$VSCODE_BIN_DIR" "$PREVIEW_STAGE_DIR"
}
trap cleanup EXIT

prepare_preview_stage() {
  local bin_src="$1"
  local bin_name="$2"
  rm -rf "$PREVIEW_STAGE_DIR"
  mkdir -p "$PREVIEW_STAGE_DIR/bin"
  for item in package.json package.nls.json package.nls.zh-cn.json icon.png LICENSE NOTICE README.md .vscodeignore dist l10n media resources; do
    if [[ -e "$ROOT/vscode-ext/$item" ]]; then
      cp -a "$ROOT/vscode-ext/$item" "$PREVIEW_STAGE_DIR/$item"
    fi
  done
  cp "$bin_src" "$PREVIEW_STAGE_DIR/bin/$bin_name"
  if [[ "$bin_name" == "haltd" ]]; then
    chmod +x "$PREVIEW_STAGE_DIR/bin/$bin_name"
  fi
  python3 -c '
import json, pathlib, sys
stage = pathlib.Path(sys.argv[1])
build_id = sys.argv[2]
p = stage / "package.json"
pkg = json.loads(p.read_text(encoding="utf-8"))
pkg["name"] = "haltd-preview"
pkg["displayName"] = "Haltd Embedded Preview"
pkg["haltdChannel"] = "preview"
pkg["haltdHttpPort"] = 47210
pkg["haltdDapPort"] = 47211
pkg["haltdProtocolVersion"] = 2
pkg["haltdBuildId"] = build_id
p.write_text(json.dumps(pkg, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
for nls_name in ("package.nls.json", "package.nls.zh-cn.json"):
    nls = stage / nls_name
    if nls.exists():
        text = nls.read_text(encoding="utf-8")
        text = text.replace(
            "WaterKeyqwq.haltd-embedded%23haltd.getStarted",
            "WaterKeyqwq.haltd-preview%23haltd.getStarted",
        )
        nls.write_text(text, encoding="utf-8")
' "$PREVIEW_STAGE_DIR" "$BUILD_ID"
}

run_vsce() {
  local target="$1"
  local out_vsix="$2"
  local workdir="${3:-$ROOT/vscode-ext}"
  local base_url="https://raw.githubusercontent.com/Waterkey3rd/Haltd/main/vscode-ext"
  local vsce_args=(package --target "$target" --baseImagesUrl "$base_url" --no-dependencies --out "$out_vsix")
  if ((PRE_RELEASE == 1)); then
    vsce_args+=(--pre-release)
  fi
  if command -v vsce >/dev/null 2>&1; then
    (cd "$workdir" && vsce "${vsce_args[@]}")
  else
    (cd "$workdir" && npx --yes @vscode/vsce@4 "${vsce_args[@]}")
  fi
}

echo "==> Ensuring frontend dependencies and building WebUI + VS Code extension"
if [[ ! -d "$ROOT/webui/node_modules" ]]; then
  (cd "$ROOT/webui" && npm ci --no-audit --no-fund)
fi
if [[ ! -d "$ROOT/vscode-ext/node_modules" ]]; then
  (cd "$ROOT/vscode-ext" && npm ci --no-audit --no-fund)
fi

# WebUI dist/ is embedded into the haltd binary via rust-embed.
(cd "$ROOT/webui" && npm run build)
(cd "$ROOT/vscode-ext" && npm run typecheck && npm run build)

mkdir -p "$ROOT/release"
SUM_TARGETS=()

CARGO_OFFLINE_ARGS=()
if [[ "${HALTD_OFFLINE:-0}" == "1" ]]; then
  CARGO_OFFLINE_ARGS=(--offline)
fi

if ((BUILD_LINUX == 1)); then
  echo "==> Building Linux x64 dist binary (x86_64-unknown-linux-gnu)"
  cargo build --profile dist -p haltd --locked "${CARGO_OFFLINE_ARGS[@]}"
  LINUX_BIN="$ROOT/target/dist/haltd"
  ACTUAL_VER="$("$LINUX_BIN" --version)"
  if [[ "$ACTUAL_VER" != "haltd $VERSION" ]]; then
    echo "Expected 'haltd $VERSION', got '$ACTUAL_VER'" >&2
    exit 1
  fi

  if ((PREVIEW_CHANNEL == 1)); then
    PREVIEW_OUT="$ROOT/release/preview"
    mkdir -p "$PREVIEW_OUT"
    LINUX_VSIX="$PREVIEW_OUT/haltd-$VERSION-preview-linux-x64.vsix"
    rm -f "$LINUX_VSIX"
    prepare_preview_stage "$LINUX_BIN" "haltd"
    run_vsce "linux-x64" "$LINUX_VSIX" "$PREVIEW_STAGE_DIR"
    rm -rf "$PREVIEW_STAGE_DIR"
    SUM_TARGETS+=("$LINUX_VSIX")
  else
    LINUX_DIR_NAME="haltd-$VERSION-linux-x64"
    LINUX_OUT="$ROOT/release/$LINUX_DIR_NAME"
    LINUX_TAR="$ROOT/release/$LINUX_DIR_NAME.tar.gz"
    LINUX_CLI_TAR="$ROOT/release/haltd-$VERSION-cli-linux-x64.tar.gz"
    LINUX_VSIX="$LINUX_OUT/haltd-$VERSION-linux-x64.vsix"

    rm -rf "$LINUX_OUT" "$LINUX_TAR" "$LINUX_CLI_TAR"
    mkdir -p "$LINUX_OUT"
    cp "$LINUX_BIN" "$LINUX_OUT/haltd"
    chmod +x "$LINUX_OUT/haltd"
    cp "$ROOT/docs/usage.md" "$LINUX_OUT/README.md"
    cp "$ROOT/docs/usage.en.md" "$LINUX_OUT/README.en.md"
    cp "$ROOT/LICENSE" "$LINUX_OUT/LICENSE"
    cp "$ROOT/NOTICE" "$LINUX_OUT/NOTICE"

    rm -rf "$VSCODE_BIN_DIR"
    mkdir -p "$VSCODE_BIN_DIR"
    cp "$LINUX_BIN" "$VSCODE_BIN_DIR/haltd"
    chmod +x "$VSCODE_BIN_DIR/haltd"
    run_vsce "linux-x64" "$LINUX_VSIX"
    rm -rf "$VSCODE_BIN_DIR"

    tar -czf "$LINUX_TAR" -C "$ROOT/release" "$LINUX_DIR_NAME"
    tar -czf "$LINUX_CLI_TAR" -C "$LINUX_OUT" haltd README.md README.en.md LICENSE NOTICE
    SUM_TARGETS+=("$LINUX_TAR" "$LINUX_CLI_TAR" "$LINUX_OUT/haltd" "$LINUX_VSIX")
  fi
fi

if ((BUILD_WINDOWS == 1)); then
  echo "==> Cross-compiling Windows x64 dist binary (x86_64-pc-windows-msvc)"
  XWIN_CACHE="${XWIN_CACHE_DIR:-$HOME/.cache/cargo-xwin}"
  if [[ -d "$XWIN_CACHE" ]]; then
    export PATH="$XWIN_CACHE:$PATH"
    export XWIN_CACHE_DIR="$XWIN_CACHE"
  fi
  if ! command -v cargo-xwin >/dev/null 2>&1; then
    echo "cargo-xwin is required to cross-compile Windows builds from Linux" >&2
    exit 1
  fi

  # Statically link MSVC CRT so target Windows machines need no VC++ redistributable.
  RUSTFLAGS="-C target-feature=+crt-static" \
    cargo xwin build --profile dist -p haltd --target x86_64-pc-windows-msvc --locked "${CARGO_OFFLINE_ARGS[@]}"

  WIN_BIN="$ROOT/target/x86_64-pc-windows-msvc/dist/haltd.exe"
  if [[ ! -f "$WIN_BIN" ]]; then
    echo "Missing Windows binary at $WIN_BIN" >&2
    exit 1
  fi

  if ((PREVIEW_CHANNEL == 1)); then
    PREVIEW_OUT="$ROOT/release/preview"
    mkdir -p "$PREVIEW_OUT"
    WIN_VSIX="$PREVIEW_OUT/haltd-$VERSION-preview-win32-x64.vsix"
    rm -f "$WIN_VSIX"
    prepare_preview_stage "$WIN_BIN" "haltd.exe"
    run_vsce "win32-x64" "$WIN_VSIX" "$PREVIEW_STAGE_DIR"
    rm -rf "$PREVIEW_STAGE_DIR"
    SUM_TARGETS+=("$WIN_VSIX")
  else
    WIN_DIR_NAME="haltd-$VERSION-windows-x64"
    WIN_OUT="$ROOT/release/$WIN_DIR_NAME"
    WIN_ZIP="$ROOT/release/$WIN_DIR_NAME.zip"
    WIN_CLI_ZIP="$ROOT/release/haltd-$VERSION-cli-windows-x64.zip"
    WIN_VSIX="$WIN_OUT/haltd-$VERSION-win32-x64.vsix"

    rm -rf "$WIN_OUT" "$WIN_ZIP" "$WIN_CLI_ZIP"
    mkdir -p "$WIN_OUT"
    cp "$WIN_BIN" "$WIN_OUT/haltd.exe"
    cp "$ROOT/docs/usage.md" "$WIN_OUT/README.md"
    cp "$ROOT/docs/usage.en.md" "$WIN_OUT/README.en.md"
    cp "$ROOT/LICENSE" "$WIN_OUT/LICENSE"
    cp "$ROOT/NOTICE" "$WIN_OUT/NOTICE"

    rm -rf "$VSCODE_BIN_DIR"
    mkdir -p "$VSCODE_BIN_DIR"
    cp "$WIN_BIN" "$VSCODE_BIN_DIR/haltd.exe"
    run_vsce "win32-x64" "$WIN_VSIX"
    rm -rf "$VSCODE_BIN_DIR"

    (cd "$ROOT/release" && zip -q -r "$WIN_DIR_NAME.zip" "$WIN_DIR_NAME")
    (cd "$WIN_OUT" && zip -q "../haltd-$VERSION-cli-windows-x64.zip" haltd.exe README.md README.en.md LICENSE NOTICE)
    SUM_TARGETS+=("$WIN_ZIP" "$WIN_CLI_ZIP" "$WIN_OUT/haltd.exe" "$WIN_VSIX")
  fi
fi

echo
echo "==> Artifacts and SHA256 checksums for v$VERSION:"
ls -lh "${SUM_TARGETS[@]}"
echo
sha256sum "${SUM_TARGETS[@]}"
