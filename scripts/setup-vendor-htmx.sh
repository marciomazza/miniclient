#!/usr/bin/env bash
# Clones bigskysoftware/htmx at a pinned commit into vendor/htmx for local dev/testing.
set -euo pipefail

REF="b3ad39a947fe6ee48dd5e9958959e24964dac430"  # v4.0.2 2026-11-18
REPO="git@github.com:bigskysoftware/htmx.git"
DEST="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/vendor/htmx"

rm -rf "$DEST"
# Blobless: only the checked-out commit's files are downloaded, not the whole history.
git clone --no-checkout --filter=blob:none "$REPO" "$DEST"
git -C "$DEST" checkout -q "$REF"

# The assertion library htmx's own test page loads, pinned to the same version.
curl -fsSL "https://unpkg.com/chai@4.5.0/chai.js" -o "$DEST/../chai.js"
echo "bdc229d660afad0313fc10d6afb5a339956a18c4c6e819d3eb5d8b94f314c202  $DEST/../chai.js" \
  | sha256sum -c -
