#!/usr/bin/env bash
set -euo pipefail

METAINFO_IN="${1:?Usage: $0 <metainfo.xml> <output_catalog.xml>}"
CATALOG_OUT="${2:?Usage: $0 <metainfo.xml> <output_catalog.xml>}"

mkdir -p "$(dirname "${CATALOG_OUT}")"

# Convert standard AppStream MetaInfo into an AppStream Catalog XML entry for
# /usr/share/swcatalog/xml so KDE Discover and GNOME Software index standalone
# .rpm/.deb installs and enable native Uninstall from the application launcher.
awk '
BEGIN {
  print "<?xml version=\"1.0\" encoding=\"UTF-8\"?>"
  print "<components version=\"0.16\" origin=\"opennvd\">"
  injected = 0
}
NR == 1 && /^[[:space:]]*<\?xml/ { next }
/<\/component>/ && !injected {
  print "  <pkgname>opennvd</pkgname>"
  print "  <icon type=\"stock\">opennvd</icon>"
  print $0
  injected = 1
  next
}
{ print }
END {
  if (!injected) {
    print "error: </component> tag not found in metainfo XML" > "/dev/stderr"
    exit 1
  }
  print "</components>"
}
' "${METAINFO_IN}" > "${CATALOG_OUT}"
