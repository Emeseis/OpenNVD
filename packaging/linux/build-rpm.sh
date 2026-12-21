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

# RPM Version field cannot contain hyphens; follow Fedora convention (~ for pre-release).
RPM_VERSION="${VERSION//-/\~}"
WORK_DIR="$(mktemp -d)"
trap 'rm -rf "${WORK_DIR}"' EXIT

mkdir -p "${WORK_DIR}"/{BUILD,BUILDROOT,RPMS,SOURCES,SPECS,SRPMS,tmp}

# Copy and strip a working copy so the source binary is left untouched.
STAGED_BIN="${WORK_DIR}/opennvd"
cp "${BINARY_ABS}" "${STAGED_BIN}"
if command -v strip >/dev/null 2>&1; then
  strip --strip-unneeded "${STAGED_BIN}" || true
fi

# Generate AppStream catalog XML for KDE Discover / GNOME Software integration.
SWCATALOG_XML="${WORK_DIR}/io.github.emeseis.opennvd.xml"
bash "${REPO_ROOT}/packaging/linux/make-swcatalog.sh" \
  "${REPO_ROOT}/assets/io.github.emeseis.opennvd.metainfo.xml" \
  "${SWCATALOG_XML}"

rpmbuild -bb \
  --define "_topdir ${WORK_DIR}" \
  --define "_tmppath ${WORK_DIR}/tmp" \
  --define "_app_version ${RPM_VERSION}" \
  --define "_binary_path ${STAGED_BIN}" \
  --define "_swcatalog_path ${SWCATALOG_XML}" \
  --define "_repo_root ${REPO_ROOT}" \
  "${REPO_ROOT}/packaging/linux/opennvd.spec"

BUILT_RPM="$(find "${WORK_DIR}/RPMS" -name '*.rpm' | head -n 1)"
if [[ -z "${BUILT_RPM}" ]]; then
  echo "error: rpmbuild did not produce an .rpm file" >&2
  exit 1
fi

ARCH="$(uname -m)"
OUT_FILE="${OUTPUT_ABS}/opennvd-${VERSION}-1.fedora.${ARCH}.rpm"
cp "${BUILT_RPM}" "${OUT_FILE}"
echo "Built RPM: ${OUT_FILE}"
