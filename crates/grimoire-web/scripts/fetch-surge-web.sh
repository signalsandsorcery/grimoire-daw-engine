#!/usr/bin/env bash
# Fetches a released Surge XT web bundle (signalsandsorcery/surge-wasm-headless, GPL-3.0-or-later), checks it, and
# unpacks it for grimoire-web-serve. Nothing from the bundle is copied into this repository.
#
#   crates/grimoire-web/scripts/fetch-surge-web.sh <version> [dest-dir]
#
# <version> is the release without its tag prefix (0.1.0 for tag wasm-v0.1.0). dest-dir defaults to
# ~/.cache/grimoire/surge-web. Prints the two variables to export:
#
#   GRIMOIRE_WEB_INSTRUMENTS=<dest>/surge-web-<version>/plugins
#   GRIMOIRE_WEB_PRESETS=<dest>/surge-web-<version>/patches
#
# Set SURGE_WEB_TARBALL to a local surge-web-<version>.tar.gz (with its .sha256 beside it) to skip the download.

set -euo pipefail

VERSION="${1:?usage: fetch-surge-web.sh <version> [dest-dir]}"
DEST="${2:-${HOME}/.cache/grimoire/surge-web}"
NAME="surge-web-${VERSION}"
BASE="https://github.com/signalsandsorcery/surge-wasm-headless/releases/download/wasm-v${VERSION}"

mkdir -p "${DEST}"
WORK="$(mktemp -d)"
trap 'rm -rf "${WORK}"' EXIT

if [ -n "${SURGE_WEB_TARBALL:-}" ]; then
  cp "${SURGE_WEB_TARBALL}" "${SURGE_WEB_TARBALL}.sha256" "${WORK}/"
else
  curl -fsSL -o "${WORK}/${NAME}.tar.gz" "${BASE}/${NAME}.tar.gz"
  curl -fsSL -o "${WORK}/${NAME}.tar.gz.sha256" "${BASE}/${NAME}.tar.gz.sha256"
fi

# The archive against its published digest, then every unpacked file against the bundle's own SHA256SUMS.
(cd "${WORK}" && sha256sum -c --quiet "${NAME}.tar.gz.sha256")
tar -xzf "${WORK}/${NAME}.tar.gz" -C "${WORK}" --no-same-owner
[ -d "${WORK}/${NAME}/plugins" ] && [ -f "${WORK}/${NAME}/patches/preset-manifest.json" ] || {
  echo "${NAME}.tar.gz does not have the plugins/ and patches/ layout" >&2
  exit 1
}
(cd "${WORK}/${NAME}" && sha256sum -c --quiet SHA256SUMS)

rm -rf "${DEST:?}/${NAME}"
mv "${WORK}/${NAME}" "${DEST}/${NAME}"
echo "Surge XT web ${VERSION} (GPL-3.0-or-later; source: see ${DEST}/${NAME}/SOURCE.md) is ready:"
echo "export GRIMOIRE_WEB_INSTRUMENTS=${DEST}/${NAME}/plugins"
echo "export GRIMOIRE_WEB_PRESETS=${DEST}/${NAME}/patches"
