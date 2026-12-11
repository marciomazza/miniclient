# Rebuild the native extension into the venv, picking up Rust changes.
develop:
    uvx maturin develop --uv

# Rust tests only -- no venv rebuild needed.
test-rust:
    cargo nextest run

# Python tests -- rebuilds the extension first so it is current.
test-py: develop
    uv run pytest -n4

# Full suite.
test: test-rust test-py

# Rewrite python/miniclient/MPL_NOTICE.md and THIRD_PARTY_NOTICE.md after a Cargo.lock change.
notice:
    UPDATE_NOTICE=1 cargo nextest run --test integration third_party_notice::

# Git metadata lives in .servo-git so jj can track files in servo/; existing files win.
# Flat checkout of servo.rev into servo/, never overwriting files already there.
servo-setup:
    #!/usr/bin/env bash
    set -euo pipefail
    [ ! -e .servo-git ] || { echo ".servo-git already exists" >&2; exit 1; }
    [ -n "$(jj log --no-graph -r '@ & empty()' -T change_id)" ] || { echo "run jj new first: @ must be empty" >&2; exit 1; }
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
    jj bookmark set servo-baseline -r @
    jj config set --repo git.private-commits 'bookmarks(exact:"servo-baseline")'
    jj new --quiet

# Keeps only the originals later commits touch; untouched files move into @, disk unchanged.
# Run before pushing: shrink the servo-baseline commit to the servo files mini changes.
servo-strip:
    #!/usr/bin/env bash
    set -euo pipefail
    full=$(jj log --no-graph -r 'servo-baseline & ::@-' -T change_id)
    [ -n "$full" ] || { echo "servo-baseline must be an ancestor of @" >&2; exit 1; }
    [ -n "$(jj log --no-graph -r '@ & empty()' -T change_id)" ] || { echo "run jj new first: @ must be empty" >&2; exit 1; }
    old=$(jj log --no-graph -r @ -T commit_id)
    rev=$(jj file show -r "$full" servo.rev | cut -c1-12)
    touched=$(jj log --no-graph -r "$full+::@" -T 'self.diff("servo").files().map(|f| f.path() ++ "\n").join("")' | sort -u | sed '/^$/d')
    keep=$(echo "$touched" | sed '/^$/d; s/.*/file:"&"/' | paste -sd'|')
    jj --ignore-working-copy restore --quiet --from "$full-" --into "$full" "servo${keep:+ ~ ($keep)}"
    jj --ignore-working-copy describe --quiet -r "$full" -m "Import the servo files mini changes, as of $rev"
    jj --ignore-working-copy abandon --quiet "$full & empty()"
    jj --ignore-working-copy restore --quiet --from "$old" --into @ servo
    jj --ignore-working-copy describe --quiet -r @ -m "Restore untracked servo files"
    jj --ignore-working-copy bookmark set --quiet servo-baseline -r @
    jj st
    jj new --quiet

# Untouched files take upstream as is, into the servo-baseline commit; touched ones merge in @.
# Cargo.lock takes servo/Cargo.lock's versions; run `just notice` after.
# Move servo.rev to rev (default: upstream main), merging upstream into the servo files mini changes.
servo-update rev="main":
    #!/usr/bin/env bash
    set -euo pipefail
    export GIT_DIR=.servo-git
    full=$(jj log --no-graph -r 'servo-baseline & ::@-' -T change_id)
    [ -n "$full" ] || { echo "servo-baseline must be an ancestor of @" >&2; exit 1; }
    [ -n "$(jj log --no-graph -r '@ & empty()' -T change_id)" ] || { echo "run jj new first: @ must be empty" >&2; exit 1; }
    old=$(cat servo.rev)
    git fetch -q --depth 1 origin "{{rev}}"
    new=$(git rev-parse FETCH_HEAD)
    [ "$new" != "$old" ] || { echo "already at $old"; exit 0; }
    tip=$(jj log --no-graph -r @- -T change_id)
    # Files already in public history count as touched, or their upgrade would go private.
    touched=$({ jj file list -r "$full-" servo; jj log --no-graph -r "$full+::$tip" -T 'self.diff("servo").files().map(|f| f.path() ++ "\n").join("")'; } | sort -u | sed '/^$/d')
    # jj merges old->new into the tip only if that diff sits on a commit holding the old originals.
    jj describe --quiet -m "servo originals at ${old:0:12}"
    git read-tree "$old"
    git checkout-index -a -f
    jj new --quiet -m "Upgrade servo to ${new:0:12}"
    base=$(jj log --no-graph -r @- -T change_id)
    git read-tree "$new"
    git checkout-index -a -f
    git diff --name-only --diff-filter=D "$old" "$new" | (cd servo && xargs -r rm -f --)
    echo "$new" > servo.rev
    git update-ref --no-deref HEAD "$new"
    jj rebase --quiet -r @ -d "$tip"
    jj abandon --quiet "$base"
    keep=$(echo "$touched" | sed '/^$/d; s/.*/file:"&"/' | paste -sd'|')
    jj squash --quiet -u --from @ --into "$full" "servo${keep:+ ~ ($keep)}"
    # Servo's lock pins the versions upstream tested; crates absent from it keep mini's pins.
    lock=$(cat servo/Cargo.lock; echo; awk -v RS= -v ORS='\n\n' '{ name = $4 } FILENAME == ARGV[1] { seen[name]; next } /^\[\[package\]\]/ && !(name in seen)' servo/Cargo.lock Cargo.lock)
    printf '%s\n' "$lock" > Cargo.lock
    cargo metadata --quiet --format-version 1 > /dev/null || echo "Cargo.lock left unresolved: fix the cause (conflicts?), then cargo build and just notice" >&2
    jj st

# Servo's own WPT against its expectations, over the dirs mini's servo changes can affect.
servo-wpt *dirs:
    cd servo && GIT_DIR=../.servo-git ./mach test-wpt --release {{dirs}}
