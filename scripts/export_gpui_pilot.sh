#!/usr/bin/env bash
set -euo pipefail

usage() {
    echo "Usage: bash scripts/export_gpui_pilot.sh [--gpui-path <path>] <target-dir>" >&2
}

GPUI_PATH=""
TARGET_DIR=""

while [ "$#" -gt 0 ]; do
    case "$1" in
        --gpui-path)
            if [ "$#" -lt 2 ]; then
                echo "Error: --gpui-path requires a directory argument" >&2
                usage
                exit 1
            fi
            GPUI_PATH="$2"
            shift 2
            ;;
        --gpui-path=*)
            GPUI_PATH="${1#*=}"
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        -*)
            echo "Error: unknown option: $1" >&2
            usage
            exit 1
            ;;
        *)
            if [ -n "$TARGET_DIR" ]; then
                echo "Error: unexpected argument: $1" >&2
                usage
                exit 1
            fi
            TARGET_DIR="$1"
            shift
            ;;
    esac
done

if [ -z "$TARGET_DIR" ]; then
    usage
    exit 1
fi

if [ -L "$TARGET_DIR" ]; then
    echo "Error: target path is a symlink: $TARGET_DIR" >&2
    exit 1
fi
if [ -e "$TARGET_DIR" ] && [ ! -d "$TARGET_DIR" ]; then
    echo "Error: target path exists and is not a directory: $TARGET_DIR" >&2
    exit 1
fi
if [ -d "$TARGET_DIR" ] && [ -n "$(ls -A "$TARGET_DIR")" ]; then
    echo "Error: target directory is not empty: $TARGET_DIR" >&2
    exit 1
fi

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
SRC_CRATE="$REPO_ROOT/crates/gpui-pilot"
SRC_PATCH="$REPO_ROOT/patches/gpui-ui-review.patch"
ZED_REV="ef075910c99ce2c8fd07da4174e7c3bb71513f35"

if [ ! -d "$SRC_CRATE" ]; then
    echo "Error: missing source crate at $SRC_CRATE" >&2
    exit 1
fi
if [ ! -f "$SRC_PATCH" ]; then
    echo "Error: missing patch at $SRC_PATCH" >&2
    exit 1
fi

ABS_GPUI_PATH=""
if [ -n "$GPUI_PATH" ]; then
    if [ ! -d "$GPUI_PATH" ] || [ ! -f "$GPUI_PATH/Cargo.toml" ]; then
        echo "Error: --gpui-path must be a directory containing Cargo.toml: $GPUI_PATH" >&2
        exit 1
    fi
    ABS_GPUI_PATH="$(cd "$GPUI_PATH" && pwd -P)"
fi

STAGING="$(mktemp -d)"
trap 'rm -rf "$STAGING"' EXIT

mkdir -p "$STAGING/patches"
cp -R "$SRC_CRATE/." "$STAGING/"
rm -rf "$STAGING/target"
cp "$SRC_PATCH" "$REPO_ROOT/patches/gpui-ui-timeline.patch" "$STAGING/patches/"

python3 - "$STAGING/Cargo.toml" "$ZED_REV" "$ABS_GPUI_PATH" <<'PY'
import json
import re
import sys
from pathlib import Path

cargo_toml = Path(sys.argv[1])
zed_rev = sys.argv[2]
abs_gpui_path = sys.argv[3]
text = cargo_toml.read_text(encoding="utf-8")

if abs_gpui_path:
    escaped_path = json.dumps(abs_gpui_path)
    replacement = (
        "# Local GPUI path provided via --gpui-path.\n"
        f'gpui = {{ path = {escaped_path}, optional = true }}'
    )
else:
    replacement = (
        "# Pinned Zed revision matching patches/gpui-ui-review.patch.\n"
        "# For offline/local builds, re-export with --gpui-path <path/to/gpui>.\n"
        f'gpui = {{ git = "https://github.com/zed-industries/zed", rev = "{zed_rev}", optional = true }}'
    )

updated, count = re.subn(
    r'gpui\s*=\s*\{\s*workspace\s*=\s*true\s*,\s*optional\s*=\s*true\s*\}',
    lambda _: replacement,
    text,
)
if count != 1:
    raise SystemExit(f"Expected 1 workspace gpui dependency in {cargo_toml}, found {count}")

cargo_toml.write_text(updated, encoding="utf-8")
PY

cat > "$STAGING/.gitignore" <<'EOF'
/target
.DS_Store
*.swp
*.tmp
EOF

git -C "$STAGING" init -b main >/dev/null

mkdir -p "$TARGET_DIR"
cp -R "$STAGING/." "$TARGET_DIR/"

echo "Exported gpui-pilot to: $TARGET_DIR"
echo "Verify standalone build & tests:"
echo "  cd \"$TARGET_DIR\""
echo "  cargo test --no-default-features"
echo "  cargo check --no-default-features --bins"
if [ -n "$ABS_GPUI_PATH" ]; then
    echo "Configured offline/local GPUI path: $ABS_GPUI_PATH"
else
    echo "Note: --no-default-features skips compiling GPUI, though Cargo still resolves the optional"
    echo "Zed git dependency when generating Cargo.lock. For offline/local builds, re-export with"
    echo "--gpui-path <path/to/gpui> (e.g. --gpui-path vendor/zed/crates/gpui)."
fi
