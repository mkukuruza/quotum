#!/usr/bin/env bash
# Build quotum and install both the CLI binary and the Omarchy shell plugin.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
target="${CARGO_TARGET_DIR:-$root/target}"
bin_dir="${XDG_BIN_HOME:-$HOME/.local/bin}"
plugin_dir="${XDG_CONFIG_HOME:-$HOME/.config}/omarchy/plugins/mkukuruza.quotum"

cd "$root"
CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}" CARGO_TARGET_DIR="$target" \
  nice -n 15 ionice -c 3 cargo build --release --locked

install -d "$bin_dir"
install -m 0755 "$target/release/quotum" "$bin_dir/quotum"

install -d "$plugin_dir/i18n" "$plugin_dir/assets"
install -m 0644 manifest.json Panel.qml PlainText.qml Model.js "$plugin_dir/"
install -m 0644 i18n/*.json "$plugin_dir/i18n/"
install -m 0644 assets/*.svg "$plugin_dir/assets/"

echo "quotum installed for Omarchy: $bin_dir/quotum and $plugin_dir"
