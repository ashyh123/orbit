#!/usr/bin/env bash
set -euo pipefail

if [ "$#" -ne 1 ]; then
    echo "Usage: bash scripts/export_gpui_pilot.sh <target-dir>" >&2
    exit 1
fi

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
SRC_CRATE="$REPO_ROOT/crates/gpui-pilot"
SRC_PATCH="$REPO_ROOT/patches/gpui-ui-review.patch"
TARGET_DIR="$1"
ZED_REV="ef075910c99ce2c8fd07da4174e7c3bb71513f35"

if [ ! -d "$SRC_CRATE" ]; then
    echo "Error: missing source crate at $SRC_CRATE" >&2
    exit 1
fi
if [ ! -f "$SRC_PATCH" ]; then
    echo "Error: missing patch at $SRC_PATCH" >&2
    exit 1
fi

mkdir -p "$TARGET_DIR/patches"
cp -R "$SRC_CRATE/." "$TARGET_DIR/"
rm -rf "$TARGET_DIR/target"
cp "$SRC_PATCH" "$TARGET_DIR/patches/gpui-ui-review.patch"

python3 - "$TARGET_DIR/Cargo.toml" "$ZED_REV" <<'PY'
import re
import sys
from pathlib import Path

cargo_toml = Path(sys.argv[1])
zed_rev = sys.argv[2]
text = cargo_toml.read_text(encoding="utf-8")

replacement = (
    "# Pinned Zed revision matching patches/gpui-ui-review.patch.\n"
    '# To use a patched local checkout, add [patch."https://github.com/zed-industries/zed"]\n'
    "# in .cargo/config.toml pointing to your patched vendor/zed directory.\n"
    f'gpui = {{ git = "https://github.com/zed-industries/zed", rev = "{zed_rev}", optional = true }}'
)

updated, count = re.subn(
    r'gpui\s*=\s*\{\s*workspace\s*=\s*true\s*,\s*optional\s*=\s*true\s*\}',
    replacement,
    text,
)
if count != 1:
    raise SystemExit(f"Expected 1 workspace gpui dependency in {cargo_toml}, found {count}")

cargo_toml.write_text(updated, encoding="utf-8")
PY

cat > "$TARGET_DIR/.gitignore" <<'EOF'
/target
.DS_Store
*.swp
*.tmp
EOF

if [ ! -d "$TARGET_DIR/.git" ]; then
    git -C "$TARGET_DIR" init -b main >/dev/null
fi

echo "Exported gpui-pilot to: $TARGET_DIR"
echo "Verify standalone build & tests:"
echo "  cd \"$TARGET_DIR\""
echo "  cargo test --no-default-features"
echo "  cargo check --no-default-features --bins"
echo "Note: --no-default-features skips compiling GPUI; Cargo still resolves the optional Zed"
echo "git dependency when generating Cargo.lock. For offline/local Zed usage, add"
echo "[patch.\"https://github.com/zed-industries/zed\"] in .cargo/config.toml."
