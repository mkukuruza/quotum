#!/usr/bin/env bash
# Compatibility wrapper for Omarchy local install.
set -euo pipefail
exec "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/install-omarchy.sh" "$@"
