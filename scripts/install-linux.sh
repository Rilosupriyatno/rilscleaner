#!/bin/sh
# Install RilsCleaner and a launcher in the application menu (no root needed).
# Needs: Rust (rustup). NVIDIA GPU usage is read when the driver (NVML) is present.
set -e
cd "$(dirname "$0")/.."
cargo install --path . --locked --features nvidia --quiet --force
BIN="${CARGO_INSTALL_ROOT:-${CARGO_HOME:-$HOME/.cargo}}/bin/rilscleaner"
[ -x "$BIN" ] || {
  echo "Gagal: binary tidak ditemukan di $BIN. Cek pengaturan lokasi instalasi cargo (mis. install.root)." >&2
  exit 1
}
DATA="${XDG_DATA_HOME:-$HOME/.local/share}"
ICON_DIR="$DATA/icons/hicolor/256x256/apps"
APP_DIR="$DATA/applications"
mkdir -p "$ICON_DIR" "$APP_DIR"
cp assets/icon-256.png "$ICON_DIR/rilscleaner.png"
cat > "$APP_DIR/rilscleaner.desktop" <<DESKTOP
[Desktop Entry]
Type=Application
Name=RilsCleaner
Comment=Uninstaller, pencari file besar, dan monitor proses
Exec="$BIN"
Icon=rilscleaner
Terminal=false
Categories=System;
StartupWMClass=rilscleaner
DESKTOP
update-desktop-database "$APP_DIR" 2>/dev/null || true
echo "RilsCleaner terpasang. Buka dari menu aplikasi."
