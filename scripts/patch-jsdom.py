#!/usr/bin/env python3
"""Regenerate patches/jsdom+*.patch from the jsdom fork in vendor/jsdom.

Running without arguments WRITES FILES: it deletes patches/jsdom+*.patch and
writes them again. It does nothing if vendor/jsdom is missing.

Sources (each diffed up to the repo's working copy, @):
  vendor/jsdom                hand-written files in lib/, from tag v30.1.2
                              (.webidl excluded: not in the published package)
  vendor/jsdom/lib/generated  separate repo, from bookmark published-30.1.2

Each patch starts with a "# fork:" line naming the last non-empty change, so a
new change ID alone can modify a patch.

This does not update node_modules. To regenerate and reinstall, run:
  just sync-jsdom
"""

import argparse
import re
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
FORK = ROOT / "vendor/jsdom"
PREFIX = "node_modules/jsdom/"


def jj_diff(repo: Path, base: str, *paths: str) -> str:
    cmd = ["jj", "diff", "--no-pager", "--git", "--from", base, "--to", "@", *paths]
    return subprocess.run(cmd, cwd=repo, check=True, capture_output=True, text=True).stdout


def head(repo: Path) -> str:
    # @ is usually an empty working-copy change; name the last one that holds content.
    # A clean merge is "empty" to jj yet is the state the patch came from, so keep merges.
    rev = "heads(::@ ~ (empty() ~ merges()))"
    tpl = 'change_id.short() ++ " " ++ commit_id.short()'
    cmd = ["jj", "log", "--no-graph", "--no-pager", "-r", rev, "-T", tpl]
    return subprocess.run(cmd, cwd=repo, check=True, capture_output=True, text=True).stdout


def prefixed(diff: str, prefix: str) -> str:
    def fix(line: str) -> str:
        if line.startswith(("diff --git ", "--- ", "+++ ")):
            return re.sub(r"(?<!\S)([ab])/", rf"\1/{prefix}", line)
        return line

    return "\n".join(map(fix, diff.split("\n")))


def main():
    # Parsed first so --help or a mistyped option never touches patches/.
    argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    ).parse_args()
    if not FORK.exists():  # fresh clone or CI: nothing to regenerate from
        return
    version = "30.1.2"
    fork = jj_diff(FORK, f"v{version}", 'lib ~ glob:"**/*.webidl"')
    generated = jj_diff(FORK / "lib/generated", f"published-{version}")
    for old in (ROOT / "patches").glob("jsdom+*.patch"):
        old.unlink()
    for name, repo, diff, prefix in (
        ("001+fork", FORK, fork, PREFIX),
        ("002+generated", FORK / "lib/generated", generated, PREFIX + "lib/generated/"),
    ):
        header = f"# fork: {head(repo)}\n"
        (ROOT / f"patches/jsdom+{version}+{name}.patch").write_text(header + prefixed(diff, prefix))


main()
