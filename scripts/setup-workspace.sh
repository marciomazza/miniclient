#!/usr/bin/env bash
# Fills a new jj workspace with what the build needs but jj does not track, cloned from the
# default workspace: the untracked parts of the Servo checkout, vendor/ and a warm target/.
set -euo pipefail

cd "$(jj workspace root)"
base="$(jj workspace root --name default)"

# Copy-on-write clone: costs no disk until a side rewrites a file. Never overwrites.
clone() {
  if [ "$(uname)" = Darwin ]; then /bin/cp -c -R -n "$@"; else cp -R -n --reflink=auto "$@"; fi
}

# Only paths .gitignore excludes, so jj never picks up the default workspace's tracked files.
for src in "$base"/servo/* "$base"/servo/components/{default-resources,fonts,media} "$base"/vendor; do
  rel="${src#"$base"/}"
  case "$rel" in servo/components | servo/tests | servo/rustfmt.toml) continue ;; esac
  [ -e "$rel" ] || clone "$src" "$rel"
done

# Crates outside the workspace keep their hashes, so cargo reuses them instead of rebuilding.
[ -e target ] || clone "$base/target" target
