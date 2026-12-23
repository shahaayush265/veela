#!/usr/bin/env bash
set -euo pipefail

DEB="${1:?Usage: $0 /path/to/veela_1.0.0_amd64.deb [output-dir]}"
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT="${2:-$ROOT/website/apt}"

if [ ! -f "$DEB" ]; then
  echo "error: package not found: $DEB" >&2
  exit 1
fi

DIST="$OUT/dists/stable"
BIN="$DIST/main/binary-amd64"
POOL="$OUT/pool/main/v/veela"

mkdir -p "$BIN" "$POOL"
cp -f "$DEB" "$POOL/"
chmod 0644 "$POOL/$(basename "$DEB")"

(cd "$OUT" && dpkg-scanpackages --multiversion pool/main /dev/null) > "$BIN/Packages"
if [ ! -s "$BIN/Packages" ]; then
  echo "error: dpkg-scanpackages produced an empty Packages file" >&2
  exit 1
fi
gzip -9 -n -c "$BIN/Packages" > "$BIN/Packages.gz"

if command -v apt-ftparchive >/dev/null 2>&1; then
  # Generate dists/stable/Release via apt-ftparchive release
  apt-ftparchive \
    -o APT::FTPArchive::Release::Origin="Veela" \
    -o APT::FTPArchive::Release::Label="Veela" \
    -o APT::FTPArchive::Release::Suite="stable" \
    -o APT::FTPArchive::Release::Codename="stable" \
    -o APT::FTPArchive::Release::Architectures="amd64" \
    -o APT::FTPArchive::Release::Components="main" \
    -o APT::FTPArchive::Release::Description="Veela Media Player APT Repository" \
    release "$DIST" > "$DIST/Release"
else
  {
    echo "Origin: Veela"
    echo "Label: Veela"
    echo "Suite: stable"
    echo "Codename: stable"
    echo "Date: $(LC_ALL=C date -Ru)"
    echo "Architectures: amd64"
    echo "Components: main"
    echo "Description: Veela Media Player APT Repository"
    for entry in "MD5Sum:md5sum" "SHA1:sha1sum" "SHA256:sha256sum" "SHA512:sha512sum"; do
      alg="${entry%%:*}"
      cmd="${entry##*:}"
      echo "$alg:"
      for rel in main/binary-amd64/Packages main/binary-amd64/Packages.gz; do
        hash="$("$cmd" "$DIST/$rel" | awk '{print $1}')"
        size="$(stat -c %s "$DIST/$rel")"
        printf ' %s %s %s\n' "$hash" "$size" "$rel"
      done
    done
  } > "$DIST/Release"
fi

rm -f "$OUT/veela-archive-keyring.gpg" "$DIST/InRelease" "$DIST/Release.gpg"

TMP_GNUPGHOME=""
cleanup() {
  if [ -n "$TMP_GNUPGHOME" ]; then
    rm -rf "$TMP_GNUPGHOME"
  fi
}
trap cleanup EXIT

if [ -n "${APT_GPG_PRIVATE_KEY:-}" ]; then
  TMP_GNUPGHOME="$(mktemp -d "${TMPDIR:-/tmp}/veela-apt-gpg.XXXXXX")"
  chmod 700 "$TMP_GNUPGHOME"
  export GNUPGHOME="$TMP_GNUPGHOME"

  if [ -f "$APT_GPG_PRIVATE_KEY" ]; then
    gpg --batch --quiet --import "$APT_GPG_PRIVATE_KEY"
  else
    printf '%s\n' "$APT_GPG_PRIVATE_KEY" | gpg --batch --quiet --import
  fi

  KEY_ID="$(gpg --batch --with-colons --list-secret-keys | awk -F: '$1 == "sec" { print $5; exit }')"
  if [ -z "$KEY_ID" ]; then
    echo "error: failed to find a secret key in APT_GPG_PRIVATE_KEY" >&2
    exit 1
  fi

  gpg --batch --yes --export "$KEY_ID" > "$OUT/veela-archive-keyring.gpg"
  if [ ! -s "$OUT/veela-archive-keyring.gpg" ]; then
    echo "error: failed to export public keyring" >&2
    exit 1
  fi
  chmod 0644 "$OUT/veela-archive-keyring.gpg"

  GPG_PASSPHRASE="${APT_GPG_PASSPHRASE:-}"
  gpg --batch --yes --pinentry-mode loopback --passphrase "$GPG_PASSPHRASE" \
    --digest-algo SHA256 -u "$KEY_ID" --clearsign \
    --output "$DIST/InRelease" "$DIST/Release"
  gpg --batch --yes --pinentry-mode loopback --passphrase "$GPG_PASSPHRASE" \
    --digest-algo SHA256 -u "$KEY_ID" -abs \
    --output "$DIST/Release.gpg" "$DIST/Release"
  echo "Signed APT repository with key $KEY_ID"
else
  echo "warning: APT_GPG_PRIVATE_KEY not set; skipped repository signing" >&2
fi

echo "Built APT repository at $OUT"
