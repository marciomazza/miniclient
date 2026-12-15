---
icon: lucide/download
---
# Development

This page covers everything needed to work on this project locally: installing dependencies,
linting, and running the test suite.

## Project setup

Building Servo needs its system dependencies (a C/C++ toolchain, clang, Python and the like).
Install them once per machine as [Servo's README](https://github.com/servo/servo#build-setup)
says: on macOS, Xcode and Homebrew first, then `./mach bootstrap` from `servo/` once
`just servo-setup` has fetched it.

Then fetch Servo, vendor htmx and build:

```bash
uv sync
just servo-setup                 # fetches the rest of Servo into servo/, required to build
./scripts/setup-vendor-htmx.sh   # clones htmx into vendor/htmx and fetches chai, for the tests
just develop                     # builds the native extension into the venv
```

## Servo checkout

`servo/` is a flat checkout of the Servo commit in `servo.rev`, versioned with jj inside this
repo. Its git metadata lives in `.servo-git`, apart from ours. `.gitignore` decides which parts of
`servo/` jj tracks: `servo/components`, plus the upstream files mini patches and the WPT tests
it adds elsewhere.

History keeps the Servo files in two places:

- **Public:** an import commit with the upstream originals of the files mini changes, then
  mini's patches on top of it.
- **Private:** the commit under the `servo-baseline` bookmark holds every other tracked Servo
  file. Building needs them on disk, but they are not ours to publish.
  `git.private-commits` makes jj refuse to push it.

To start tracking another upstream file outside `servo/components`, put its original in the
`servo-baseline` commit first, then commit mini's change on top, so the original and the
patch stay apart.

### Setup

With an empty `@`, `just servo-setup` fetches `servo.rev` into `servo/` without overwriting
files already there, puts `servo-baseline` on `@`, marks it private and starts a new empty `@`
on top to work in.

### Before pushing

With an empty `@` (run `jj new`), `just servo-strip`:

1. Shrinks the `servo-baseline` commit to the originals of the files later commits touch, and
   describes it as the public import.
2. Puts every other tracked Servo file back into `@`, moving `servo-baseline` there, and starts
   a new empty `@` on top.

The disk stays the same. Push the commits below `servo-baseline`, then keep working in `@`.

### Updating Servo

With an empty `@`, `just servo-update [rev]` moves `servo.rev` to `rev`, upstream `main` by
default. jj merges the upstream diff into the patched files, and the result is split:

- Files mini never touched take the upstream version in the `servo-baseline` commit.
- Touched files, including the ones already public, get the merge in `@`. Conflicts show up
  there.

`Cargo.lock` takes the versions of the new `servo/Cargo.lock`, so Servo's dependencies match
what upstream tested; crates absent from it keep mini's versions. Run `just notice` after.

Resolve the conflicts, build and run the tests, `just servo-wpt` over the affected
directories, and `just servo-strip` before pushing.

## Linting

We use [prek](https://prek.j178.dev) for linting and formatting.

To install the git hooks (so they run automatically on each commit):

```bash
prek install
```

To run all hooks manually (auto-fixes most issues in place):

```bash
prek -a
```

## Testing

Most tests are in Rust (`tests/integration/`, plus unit tests in `src/`), including htmx's own
suite. Run them with [cargo-nextest](https://nexte.st):

```bash
cargo nextest run                 # or: just test-rust
cargo nextest run browser_input   # only the tests whose path matches
```

The Python tests cover the Python layer: the sync and async facades, the httpx transports and
the crosscheck. They run against the extension built into the venv, so rebuild it after a Rust
change (`just develop`). `just test-py` does both, and `just test` runs the Rust and Python
suites.

Both suites set `MINI_STRICT_WAKES=1` (`.cargo/config.toml`, `tests/conftest.py`): a wait that
gets its answer on its 50 ms recheck, with no wake from the page or the engine, fails instead of
logging at `debug`, so a path that forgets to wake a wait shows up as a failure, not as lost time.

The Python suite includes [hypothesis](https://hypothesis.readthedocs.io/) property-based tests
that crosscheck mini against a real browser (Chromium via Playwright; install it with
`uv run playwright install chromium`). They are slow, so they are off by default.

To run all Python tests but the crosscheck:

```bash
pytest
```

To run only the hypothesis crosscheck tests:

```bash
pytest -m "cross or hypo" tests/crosscheck
```

To run the full Python suite, including the crosscheck tests:

```bash
pytest -m ""
```

Tests can run in parallel by adding the `pytest` option `-n auto`: each worker is a process with
a Servo of its own.

### WPT conformance

`just servo-wpt <dirs>` runs Servo's own web-platform-tests in the given directories against
Servo's expectations. Run it over the directories a Servo patch can affect. It uses the release
`servoshell` from `./mach build --release` in `servo/`, and does not rebuild it.
