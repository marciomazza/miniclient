#!/usr/bin/env bash
# Fills servo/ with the Servo commit in servo.rev, never overwriting files already there: those
# are mini's patched versions. Git metadata goes to .servo-git so jj can track files in servo/.
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."
[ ! -e .servo-git ] || { echo ".servo-git already exists" >&2; exit 1; }
mkdir -p servo
export GIT_DIR=.servo-git
git init -q
git config core.bare false
git config core.worktree ../servo
git remote add origin https://github.com/servo/servo.git
git fetch -q --depth 1 origin "$(cat servo.rev)"
git update-ref --no-deref HEAD FETCH_HEAD
git read-tree HEAD
# Exits non-zero when it skips existing files, so check for missing ones instead.
git checkout-index -a -q || true
[ -z "$(git ls-files --deleted)" ] || { echo "checkout left files missing" >&2; exit 1; }
