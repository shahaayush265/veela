#!/usr/bin/env bash
set -euo pipefail

VER="${1:-1.0.0}"
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
URL="https://github.com/shahaayush265/veela/releases/download/v${VER}/veela-v${VER}-x86_64-linux.tar.zst"
SHA="$(curl -fsSL "$URL" | sha256sum | awk '{print $1}')"

sed -i "s/^pkgver=.*/pkgver=${VER}/" "$ROOT/packaging/aur/veela-bin/PKGBUILD"
sed -i "s/^sha256sums=.*/sha256sums=('${SHA}')/" "$ROOT/packaging/aur/veela-bin/PKGBUILD"
sed -i "s/pkgver = .*/pkgver = ${VER}/" "$ROOT/packaging/aur/veela-bin/.SRCINFO"
sed -i "s/sha256sums = .*/sha256sums = ${SHA}/" "$ROOT/packaging/aur/veela-bin/.SRCINFO"
echo "Updated AUR PKGBUILD and .SRCINFO to v${VER} (sha256=${SHA})."
