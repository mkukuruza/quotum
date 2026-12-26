#!/usr/bin/env bash
# Build quotum for Waybar (CachyOS Hyprland, Niri, Sway, Arch, Fedora, generic Linux).
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
target="${CARGO_TARGET_DIR:-$root/target}"
bin_dir="${XDG_BIN_HOME:-$HOME/.local/bin}"
share_dir="${XDG_DATA_HOME:-$HOME/.local/share}/quotum/waybar"

cd "$root"
CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}" CARGO_TARGET_DIR="$target" \
  nice -n 15 ionice -c 3 cargo build --release --locked

install -d "$bin_dir" "$share_dir"
install -m 0755 "$target/release/quotum" "$bin_dir/quotum"
install -m 0644 contrib/waybar/config.jsonc contrib/waybar/style.css "$share_dir/"

cat <<EOF
quotum installed: $bin_dir/quotum
Waybar snippets copied to: $share_dir

Add the custom/quotum module from config.jsonc to your Waybar config and
style.css to your Waybar stylesheet, then reload Waybar.
EOF
