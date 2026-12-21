#!/usr/bin/env bash
set -euo pipefail

VERSION="${1:?Usage: $0 <version> [binary_path] [output_dir]}"
BINARY_PATH="${2:-target/release/opennvd}"
OUTPUT_DIR="${3:-dist}"

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
BINARY_ABS="$(realpath "${BINARY_PATH}")"
OUTPUT_ABS="$(mkdir -p "${OUTPUT_DIR}" && realpath "${OUTPUT_DIR}")"

if [[ ! -f "${BINARY_ABS}" ]]; then
  echo "error: binary not found at ${BINARY_ABS}" >&2
  exit 1
fi

ARCH="$(uname -m)"
WORK_DIR="$(mktemp -d)"
trap 'rm -rf "${WORK_DIR}"' EXIT

BUNDLE_NAME="opennvd-${VERSION}-linux-${ARCH}"
STAGE_DIR="${WORK_DIR}/${BUNDLE_NAME}"
mkdir -p "${STAGE_DIR}/assets"

install -Dm755 "${BINARY_ABS}" "${STAGE_DIR}/opennvd"
if command -v strip >/dev/null 2>&1; then
  strip --strip-unneeded "${STAGE_DIR}/opennvd" || true
fi

install -Dm644 "${REPO_ROOT}/assets/opennvd.desktop" "${STAGE_DIR}/assets/opennvd.desktop"
install -Dm644 "${REPO_ROOT}/assets/opennvd.svg" "${STAGE_DIR}/assets/opennvd.svg"
install -Dm644 "${REPO_ROOT}/assets/opennvd.png" "${STAGE_DIR}/assets/opennvd.png"
install -Dm644 "${REPO_ROOT}/LICENSE" "${STAGE_DIR}/LICENSE"
install -Dm644 "${REPO_ROOT}/README.md" "${STAGE_DIR}/README.md"

cat > "${STAGE_DIR}/install.sh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

install -Dm755 "${SCRIPT_DIR}/opennvd" "${HOME}/.local/bin/opennvd"
install -Dm644 "${SCRIPT_DIR}/assets/opennvd.svg" "${HOME}/.local/share/icons/hicolor/scalable/apps/opennvd.svg"
install -Dm644 "${SCRIPT_DIR}/assets/opennvd.png" "${HOME}/.local/share/icons/hicolor/256x256/apps/opennvd.png"
install -Dm644 "${SCRIPT_DIR}/assets/opennvd.desktop" "${HOME}/.local/share/applications/opennvd.desktop"

if command -v update-desktop-database >/dev/null 2>&1; then
  update-desktop-database "${HOME}/.local/share/applications" || true
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
  gtk-update-icon-cache -f "${HOME}/.local/share/icons/hicolor" >/dev/null 2>&1 || true
fi

echo "OpenNVD installed to ${HOME}/.local/bin/opennvd"
if command -v ldconfig >/dev/null 2>&1 && ! ldconfig -p 2>/dev/null | grep -q 'libmpv\.so\.2'; then
  echo ""
  echo "Note: libmpv.so.2 was not detected in the system library cache."
  echo "Install mpv libraries for your distribution if OpenNVD fails to start:"
  echo "  Fedora:        sudo dnf install mpv-libs"
  echo "  Ubuntu/Debian: sudo apt install libmpv2"
  echo "  Arch Linux:    sudo pacman -S mpv"
fi
EOF
chmod 0755 "${STAGE_DIR}/install.sh"

cat > "${STAGE_DIR}/uninstall.sh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail

rm -f \
  "${HOME}/.local/bin/opennvd" \
  "${HOME}/.local/share/icons/hicolor/scalable/apps/opennvd.svg" \
  "${HOME}/.local/share/icons/hicolor/256x256/apps/opennvd.png" \
  "${HOME}/.local/share/applications/opennvd.desktop"

if command -v update-desktop-database >/dev/null 2>&1; then
  update-desktop-database "${HOME}/.local/share/applications" || true
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
  gtk-update-icon-cache -f "${HOME}/.local/share/icons/hicolor" >/dev/null 2>&1 || true
fi

echo "OpenNVD removed from ${HOME}/.local"
EOF
chmod 0755 "${STAGE_DIR}/uninstall.sh"

OUT_FILE="${OUTPUT_ABS}/${BUNDLE_NAME}.tar.gz"
tar -C "${WORK_DIR}" -czf "${OUT_FILE}" "${BUNDLE_NAME}"
echo "Built tarball: ${OUT_FILE}"
