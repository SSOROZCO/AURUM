#!/bin/sh
set -e

DIR="$(cd "$(dirname "$0")" && pwd)"
PREFIX="${HOME}/.local"

install -Dm644 "${DIR}/packaging/aurum-deb/usr/share/applications/aurum.desktop" "${PREFIX}/share/applications/aurum.desktop"
for size in 16 32 48 64 128 256 512; do
    install -Dm644 "${DIR}/assets/icons/aurum-${size}.png" "${PREFIX}/share/icons/hicolor/${size}x${size}/apps/aurum.png"
done

echo "AURUM instalado en ${PREFIX}/share"
