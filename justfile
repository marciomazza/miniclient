# Rebuild the native extension into the venv, picking up Rust / JS / jsdom-bundle changes.
develop:
    uvx maturin develop --uv

# Rust tests only -- no venv rebuild needed.
test-rust:
    cargo nextest run

# Python tests -- rebuilds the extension first so the bundled jsdom is current.
test-py: develop
    uv run pytest -n4

# Full suite.
test: test-rust test-py

# WPT fetch/CORS suite against the built extension; fails on regressions from tests/wpt/expected.json.
test-wpt: develop
    uv run python tests/wpt/run.py

# Larger WPT set (~20 min); fails on regressions from tests/wpt/expected-extended.json.
test-wpt-extended: develop
    uv run python tests/wpt/run.py --extended

# CSS and CSSOM WPT set; fails on regressions from tests/wpt/expected-css.json.
test-wpt-css: develop
    uv run python tests/wpt/run.py --css

# Re-record the WPT baseline (3 runs); pass --extended or --css for the other sets.
update-wpt *args: develop
    uv run python tests/wpt/run.py --update {{args}}

# Rewrite python/miniclient/MPL_NOTICE.md after a Cargo.lock change.
notice:
    UPDATE_NOTICE=1 cargo nextest run --test third_party_notice

# Regenerate patches/ from vendor/jsdom, then reinstall so node_modules matches.
# Each patch's header names the fork change it came from.
sync-jsdom:
    python3 scripts/patch-jsdom.py
    npm ci
    npx patch-package --error-on-fail

# Regenerate the fork's CSSStyleProperties attributes from stylo's property table; then sync-jsdom.
css-style-properties:
    cargo build
    python3 scripts/css-style-properties.py

# Type-check the JS under js/ (files opt in with // @ts-check).
check-js:
    npx tsc -p jsconfig.json

# Git metadata lives in .servo-git so jj can track servo/components; existing files win.
# Flat checkout of servo.rev into servo/, never overwriting files already there.
servo-setup:
    #!/usr/bin/env bash
    set -euo pipefail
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
    jj config set --repo git.private-commits 'description(glob:"SERVO-FULL*")'

# Keeps only the originals later commits touch; untouched files move into @, disk unchanged.
# Run before pushing: shrink the SERVO-FULL commit to the servo files mini changes.
servo-strip:
    #!/usr/bin/env bash
    set -euo pipefail
    full=$(jj log --no-graph -r '::@- & description(glob:"SERVO-FULL*")' -T 'change_id ++ "\n"')
    [ "$(echo "$full" | wc -w)" = 1 ] || { echo "need exactly one SERVO-FULL ancestor of @, got: $full" >&2; exit 1; }
    [ -n "$(jj log --no-graph -r '@ & empty()' -T change_id)" ] || { echo "run jj new first: @ must be empty" >&2; exit 1; }
    old=$(jj log --no-graph -r @ -T commit_id)
    touched=$(jj log --no-graph -r "$full+::@" -T 'self.diff("servo/components").files().map(|f| f.path() ++ "\n").join("")' | sort -u | sed '/^$/d')
    keep=$(echo "$touched" | sed '/^$/d; s/.*/file:"&"/' | paste -sd'|')
    jj --ignore-working-copy restore --quiet --from "$full-" --into "$full" "servo/components${keep:+ ~ ($keep)}"
    jj --ignore-working-copy describe --quiet -r "$full" -m "Import the servo files mini changes, as of $(cut -c1-12 servo.rev)"
    jj --ignore-working-copy restore --quiet --from "$old" --into @ servo/components
    jj --ignore-working-copy describe --quiet -r @ -m "SERVO-FULL restore untracked servo components"
    jj st
