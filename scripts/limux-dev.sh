#!/usr/bin/env bash
# Launch the locally-built Limux binary. Auto-locates the repo from the
# script's own path so this works unchanged from any checkout. Prefers the
# release build when present, otherwise falls back to debug. If neither
# exists, prints the build command and exits non-zero.

set -euo pipefail

REPO="$(cd "$(dirname "$(readlink -f "$0")")/.." && pwd)"

for profile in release debug; do
    bin="$REPO/target/$profile/limux"
    if [[ -x "$bin" ]]; then
        exec "$bin" "$@"
    fi
done

cat <<EOF >&2
limux-dev: no built binary found under $REPO/target/{release,debug}/limux

Build with:
  cd "$REPO" && cargo build --release -p limux-host-linux

(or 'cargo build' for a debug build)
EOF
exit 1
