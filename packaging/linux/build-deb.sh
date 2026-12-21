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

ARCH="$(dpkg --print-architecture 2>/dev/null || echo amd64)"
WORK_DIR="$(mktemp -d)"
trap 'rm -rf "${WORK_DIR}"' EXIT

PKG_ROOT="${WORK_DIR}/opennvd_${VERSION}_${ARCH}"
mkdir -p "${PKG_ROOT}/DEBIAN"

install -Dm755 "${BINARY_ABS}" "${PKG_ROOT}/usr/bin/opennvd"
if command -v strip >/dev/null 2>&1; then
  strip --strip-unneeded "${PKG_ROOT}/usr/bin/opennvd" || true
fi

install -Dm644 "${REPO_ROOT}/assets/opennvd.desktop" "${PKG_ROOT}/usr/share/applications/opennvd.desktop"
install -Dm644 "${REPO_ROOT}/assets/opennvd.svg" "${PKG_ROOT}/usr/share/icons/hicolor/scalable/apps/opennvd.svg"
install -Dm644 "${REPO_ROOT}/assets/opennvd.png" "${PKG_ROOT}/usr/share/icons/hicolor/256x256/apps/opennvd.png"
install -Dm644 "${REPO_ROOT}/assets/io.github.emeseis.opennvd.metainfo.xml" "${PKG_ROOT}/usr/share/metainfo/io.github.emeseis.opennvd.metainfo.xml"
bash "${REPO_ROOT}/packaging/linux/make-swcatalog.sh" \
  "${REPO_ROOT}/assets/io.github.emeseis.opennvd.metainfo.xml" \
  "${PKG_ROOT}/usr/share/swcatalog/xml/io.github.emeseis.opennvd.xml"
install -Dm644 "${REPO_ROOT}/LICENSE" "${PKG_ROOT}/usr/share/doc/opennvd/copyright"
install -Dm644 "${REPO_ROOT}/README.md" "${PKG_ROOT}/usr/share/doc/opennvd/README.md"

INSTALLED_KB="$(du -sk "${PKG_ROOT}/usr" | awk '{print $1}')"

cat > "${PKG_ROOT}/DEBIAN/control" <<EOF
Package: opennvd
Version: ${VERSION}
Section: video
Priority: optional
Architecture: ${ARCH}
Installed-Size: ${INSTALLED_KB}
Depends: libmpv2t64 | libmpv2, libc6, libgl1, libegl1, libxkbcommon0, libx11-6, libfontconfig1, libfreetype6
Recommends: ffmpeg
Maintainer: OpenNVD Contributors <https://github.com/Emeseis/OpenNVD>
Homepage: https://github.com/Emeseis/OpenNVD
Description: Native desktop client for Intelbras NVD network video recorders
 OpenNVD is a lightweight, open-source native desktop client for Intelbras NVD
 network video recorders, built in Rust with egui and libmpv. Supports live
 multi-camera RTSP views, presets, draggable split layouts, HDD recording
 playback, PNG snapshots, and MP4/DAV clip export.
EOF

cat > "${PKG_ROOT}/DEBIAN/postinst" <<'EOF'
#!/bin/sh
set -e
if command -v update-desktop-database >/dev/null 2>&1; then
  update-desktop-database -q /usr/share/applications || true
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
  gtk-update-icon-cache -q -f /usr/share/icons/hicolor || true
fi
if command -v appstreamcli >/dev/null 2>&1; then
  appstreamcli refresh-cache --force >/dev/null 2>&1 || appstreamcli refresh --force >/dev/null 2>&1 || true
fi
EOF
chmod 0755 "${PKG_ROOT}/DEBIAN/postinst"

cp "${PKG_ROOT}/DEBIAN/postinst" "${PKG_ROOT}/DEBIAN/postrm"
chmod 0755 "${PKG_ROOT}/DEBIAN/postrm"

OUT_FILE="${OUTPUT_ABS}/opennvd_${VERSION}_${ARCH}.deb"
dpkg-deb --root-owner-group --build "${PKG_ROOT}" "${OUT_FILE}"
echo "Built DEB: ${OUT_FILE}"
