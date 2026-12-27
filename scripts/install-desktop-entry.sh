#!/usr/bin/env bash
set -euo pipefail

# Installs KyoIDE's Apple Core icon and .desktop entry for Linux (Wayland/X11).
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"

ICON_ROOT="${XDG_DATA_HOME:-${HOME}/.local/share}/icons/hicolor"
APP_ROOT="${XDG_DATA_HOME:-${HOME}/.local/share}/applications"
APP_ID="dev.kyoide.app"
BIN_PATH="${1:-${REPO_ROOT}/target/release/kyo-ide}"

install -Dm644 "${REPO_ROOT}/assets/app-icon/kyoide.svg" "${ICON_ROOT}/scalable/apps/${APP_ID}.svg"
install -Dm644 "${REPO_ROOT}/assets/app-icon/kyoide-256.png" "${ICON_ROOT}/256x256/apps/${APP_ID}.png"
install -Dm644 "${REPO_ROOT}/assets/app-icon/kyoide-512.png" "${ICON_ROOT}/512x512/apps/${APP_ID}.png"

mkdir -p "${APP_ROOT}"
cat > "${APP_ROOT}/${APP_ID}.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=KyoIDE
Comment=Native iOS IDE built with Rust and GPUI
Exec=${BIN_PATH} %F
Icon=${APP_ID}
Terminal=false
Categories=Development;IDE;
StartupWMClass=${APP_ID}
EOF

if command -v gtk-update-icon-cache >/dev/null 2>&1; then
  gtk-update-icon-cache -q -t -f "${ICON_ROOT}" || true
fi
if command -v update-desktop-database >/dev/null 2>&1; then
  update-desktop-database -q "${APP_ROOT}" || true
fi

echo "Installed ${APP_ID}.desktop -> ${APP_ROOT}/${APP_ID}.desktop"
echo "Installed icons under ${ICON_ROOT}"
