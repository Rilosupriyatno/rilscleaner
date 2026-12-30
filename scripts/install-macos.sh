#!/bin/sh
# Install RilsCleaner.app in /Applications (rerun to update). Needs: Rust (rustup).
# APP_DIR=/some/folder installs there instead, without stopping or opening the app.
set -e
cd "$(dirname "$0")/.."
cargo install --path . --locked --quiet --force
BIN="${CARGO_INSTALL_ROOT:-${CARGO_HOME:-$HOME/.cargo}}/bin/rilscleaner"
[ -x "$BIN" ] || {
  echo "Gagal: binary tidak ditemukan di $BIN. Cek pengaturan lokasi instalasi cargo (mis. install.root)." >&2
  exit 1
}
DEST="${APP_DIR:-/Applications}"
APP="$DEST/RilsCleaner.app/Contents"

# Stop the running copy so the new one opens.
if [ -z "$APP_DIR" ] && pkill -f "$APP/MacOS/RilsCleaner"; then
  # wait (at most 5 s) for the old process to exit, or `open` would race it
  for _ in $(seq 50); do
    pgrep -f "$APP/MacOS/RilsCleaner" >/dev/null || break
    sleep 0.1
  done
fi
sh scripts/bundle-macos.sh "$BIN" "$DEST"
[ -n "$APP_DIR" ] || open -a "$DEST/RilsCleaner.app"
echo "RilsCleaner terpasang di $DEST."
