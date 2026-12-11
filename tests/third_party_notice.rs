//! Keeps `python/miniclient/MPL_NOTICE.md` and `THIRD_PARTY_NOTICE.md` in step with `Cargo.lock`.
//! Regenerate with `just notice`.
#![allow(clippy::unwrap_used)]

#[derive(Debug, PartialEq)]
enum Verdict {
    Listed,
    Ignored,
}

/// Names of crates whose licence offers MPL-2.0 as one option and whose other option was
/// chosen. An entry is a deliberate decision, so it lives in the source where review sees it.
const ELECTED: &[(&str, &str)] = &[("surfman", "MIT OR Apache-2.0")];

/// Whether a licence (MPL-2.0, or any copyleft one) binds the crate: always, never, or only if
/// the licensee picks it.
#[derive(Clone, Copy, PartialEq)]
enum Binds {
    Always,
    Never,
    Choice,
}

fn and(a: Binds, b: Binds) -> Binds {
    match (a, b) {
        (Binds::Always, _) | (_, Binds::Always) => Binds::Always,
        (Binds::Choice, _) | (_, Binds::Choice) => Binds::Choice,
        _ => Binds::Never,
    }
}

fn or(a: Binds, b: Binds) -> Binds {
    if a == b { a } else { Binds::Choice }
}

fn mpl_leaf(id: &str) -> Result<Binds, String> {
    match id {
        "MPL-2.0" => Ok(Binds::Always),
        _ if id.to_ascii_uppercase().starts_with("MPL") => Err(format!(
            "unsupported MPL licence `{id}`; the notice carries MPL-2.0 only"
        )),
        _ => Ok(Binds::Never),
    }
}

/// GPL, LGPL and AGPL, with or without an exception, and EPL would oblige shipping the source.
fn copyleft_leaf(id: &str) -> Result<Binds, String> {
    let id = id.to_ascii_uppercase();
    Ok(if id.contains("GPL") || id.starts_with("EPL") {
        Binds::Always
    } else {
        Binds::Never
    })
}

type Tokens = std::iter::Peekable<std::vec::IntoIter<String>>;
type Leaf = fn(&str) -> Result<Binds, String>;

/// Recursive descent over an SPDX expression: `or := and (OR and)*`, `and := atom (AND atom)*`.
fn parse_or(tokens: &mut Tokens, leaf: Leaf) -> Result<Binds, String> {
    let mut acc = parse_and(tokens, leaf)?;
    while tokens.next_if(|t| t == "OR").is_some() {
        acc = or(acc, parse_and(tokens, leaf)?);
    }
    Ok(acc)
}

fn parse_and(tokens: &mut Tokens, leaf: Leaf) -> Result<Binds, String> {
    let mut acc = parse_atom(tokens, leaf)?;
    while tokens.next_if(|t| t == "AND").is_some() {
        acc = and(acc, parse_atom(tokens, leaf)?);
    }
    Ok(acc)
}

fn parse_atom(tokens: &mut Tokens, leaf: Leaf) -> Result<Binds, String> {
    match tokens.next().as_deref() {
        Some("(") => {
            let inner = parse_or(tokens, leaf)?;
            match tokens.next().as_deref() {
                Some(")") => Ok(inner),
                other => Err(format!("expected `)`, found {other:?}")),
            }
        }
        Some(")" | "AND" | "OR" | "WITH") | None => Err("expected a licence id".into()),
        Some(id) => {
            let binds = leaf(id)?;
            if tokens.next_if(|t| t == "WITH").is_some() {
                tokens.next().ok_or("expected an exception id after WITH")?;
            }
            Ok(binds)
        }
    }
}

/// Whether the licence expression `expr` binds the licensee to the licences `leaf` matches.
fn evaluate(name: &str, expr: &str, leaf: Leaf) -> Result<Binds, String> {
    // Old manifests spell OR as `/`.
    let spaced = expr
        .replace('/', " OR ")
        .replace('(', " ( ")
        .replace(')', " ) ");
    let mut tokens = spaced
        .split_whitespace()
        .map(String::from)
        .collect::<Vec<_>>()
        .into_iter()
        .peekable();
    let binds = parse_or(&mut tokens, leaf).map_err(|e| format!("{name}: `{expr}`: {e}"))?;
    if let Some(extra) = tokens.next() {
        return Err(format!("{name}: `{expr}`: unexpected `{extra}`"));
    }
    Ok(binds)
}

/// Decides whether a crate belongs in the notice, and refuses one whose copyleft licence would
/// oblige shipping its source. Anything it cannot decide is an error, so a crate never drops
/// out silently.
fn classify(name: &str, license: Option<&str>) -> Result<Verdict, String> {
    let expr = license.ok_or_else(|| format!("{name}: no `license` field"))?;
    if evaluate(name, expr, copyleft_leaf)? == Binds::Always {
        return Err(format!(
            "{name}: `{expr}` is copyleft with no other option; the wheel cannot ship it"
        ));
    }
    match evaluate(name, expr, mpl_leaf)? {
        Binds::Always => Ok(Verdict::Listed),
        Binds::Never => Ok(Verdict::Ignored),
        Binds::Choice if ELECTED.iter().any(|(n, _)| *n == name) => Ok(Verdict::Ignored),
        Binds::Choice => Err(format!(
            "{name}: `{expr}` offers MPL-2.0 as one option; decide which applies and add the \
             crate to ELECTED in tests/third_party_notice.rs"
        )),
    }
}

const NOTICE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/python/miniclient/MPL_NOTICE.md"
);
const THIRD_PARTY_NOTICE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/python/miniclient/THIRD_PARTY_NOTICE.md"
);
const MPL_TEXT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/docs/licenses/MPL-2.0.txt");
const SERVO_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/servo/");
const SERVO_REV: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/servo.rev");

/// Lists every registry crate in the lock graph, all features on: a feature-gated crate must
/// be covered before the feature is switched on. Returns the MPL and the third-party notices.
fn render() -> Result<(String, String), String> {
    let out = std::process::Command::new(env!("CARGO"))
        .args([
            "metadata",
            "--format-version",
            "1",
            "--locked",
            "--all-features",
        ])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).into_owned());
    }
    let meta: serde_json::Value = serde_json::from_slice(&out.stdout).map_err(|e| e.to_string())?;
    let mut rows = vec![];
    let mut servo_rows = vec![];
    let mut others = vec![];
    let mut errors = vec![];
    for pkg in meta["packages"].as_array().ok_or("no packages")? {
        let (name, version) = (
            pkg["name"].as_str().unwrap(),
            pkg["version"].as_str().unwrap(),
        );
        let is_servo = pkg["manifest_path"]
            .as_str()
            .unwrap()
            .starts_with(SERVO_DIR);
        if pkg["source"].is_null() && !is_servo {
            continue;
        }
        let license = pkg["license"].as_str();
        let manifest = std::path::Path::new(pkg["manifest_path"].as_str().unwrap());
        // MPL-2.0 alone is covered by the MPL notice; any other term needs its own text.
        if license != Some("MPL-2.0") {
            others.push((
                format!(
                    "- `{name}` {version} ({}), source: {}",
                    license.unwrap_or("no licence declared"),
                    pkg["repository"].as_str().unwrap_or("not declared")
                ),
                licence_files(manifest.parent().unwrap())?,
            ));
        }
        match classify(name, license) {
            Ok(Verdict::Listed) if is_servo => servo_rows.push(format!("- `{name}` {version}")),
            Ok(Verdict::Listed) => rows.push(format!(
                "- `{name}` {version} — <https://crates.io/crates/{name}/{version}>, source: {}",
                pkg["repository"].as_str().unwrap_or("not declared")
            )),
            Ok(Verdict::Ignored) => {}
            Err(e) => errors.push(e),
        }
    }
    if !errors.is_empty() {
        return Err(errors.join("\n"));
    }
    rows.sort();
    let servo = if servo_rows.is_empty() {
        String::new()
    } else {
        servo_rows.sort();
        let rev = std::fs::read_to_string(SERVO_REV).map_err(|e| e.to_string())?;
        servo_section(rev.trim(), env!("CARGO_PKG_VERSION"), &servo_rows)
    };
    let text = trim_lines(&std::fs::read_to_string(MPL_TEXT).map_err(|e| e.to_string())?);
    let mpl = format!(
        "# MPL-2.0 components\n\nThis package links the following crates, which are licensed under the Mozilla\n\
         Public License 2.0. Their source is available at the addresses below.\n\n{}\n\n{servo}\
         ## Mozilla Public License 2.0\n\n```text\n{text}```\n",
        rows.join("\n")
    );
    Ok((mpl, third_party_notice(&others)))
}

/// The licence, copyright and notice files a crate packages, each with its lines trimmed.
/// A directory with such a name (e.g. `license/MIT`) counts with every file in it.
fn licence_files(dir: &std::path::Path) -> Result<Vec<String>, String> {
    let mut paths = vec![];
    for path in sorted_entries(dir)? {
        let name = path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .to_ascii_uppercase();
        if !["LICENSE", "LICENCE", "COPYING", "COPYRIGHT", "NOTICE"]
            .iter()
            .any(|prefix| name.starts_with(prefix))
        {
            continue;
        }
        if path.is_dir() {
            paths.extend(sorted_entries(&path)?.into_iter().filter(|p| p.is_file()));
        } else if path.is_file() {
            paths.push(path);
        }
    }
    paths
        .iter()
        .map(|p| {
            let bytes = std::fs::read(p).map_err(|e| format!("{}: {e}", p.display()))?;
            Ok(trim_lines(&String::from_utf8_lossy(&bytes)))
        })
        .collect()
}

fn sorted_entries(dir: &std::path::Path) -> Result<Vec<std::path::PathBuf>, String> {
    let mut paths = std::fs::read_dir(dir)
        .and_then(|entries| {
            entries
                .map(|e| Ok(e?.path()))
                .collect::<std::io::Result<Vec<_>>>()
        })
        .map_err(|e| format!("{}: {e}", dir.display()))?;
    paths.sort();
    Ok(paths)
}

/// The repo's whitespace hook trims lines, so the generated files must already be trimmed.
fn trim_lines(text: &str) -> String {
    text.lines()
        .map(|l| format!("{}\n", l.trim_end()))
        .collect()
}

/// Prints each distinct licence text once, under the crates that package it, then the crates
/// that package none. `crates` pairs a crate's list line with its licence file texts.
fn third_party_notice(crates: &[(String, Vec<String>)]) -> String {
    let mut by_text = std::collections::BTreeMap::<&str, Vec<&str>>::new();
    let mut unpackaged = vec![];
    for (row, texts) in crates {
        if texts.is_empty() {
            unpackaged.push(row.as_str());
        }
        for text in texts {
            by_text.entry(text).or_default().push(row);
        }
    }
    let mut groups = by_text.into_iter().collect::<Vec<_>>();
    for (_, rows) in &mut groups {
        rows.sort();
    }
    groups.sort_by(|a, b| a.1.cmp(&b.1));
    unpackaged.sort();
    let mut out = String::from(
        "# Third-party components\n\n\
         This package links the following crates under licences other than MPL-2.0 alone (those\n\
         are in MPL_NOTICE.md). Each licence text is printed once, after the crates that carry it.\n",
    );
    for (text, rows) in groups {
        let longest_run = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
        let fence = "`".repeat(longest_run.max(2) + 1);
        out += &format!("\n{}\n\n{fence}text\n{text}{fence}\n", rows.join("\n"));
    }
    out += "\n## Crates with no licence file in their package\n\n";
    out += &unpackaged.join("\n");
    out.push('\n');
    out
}

/// Servo crates are built from a pinned upstream commit with some files replaced by mini's own,
/// so the source is both trees: upstream at `rev`, and mini's `servo/` at the release tag.
fn servo_section(rev: &str, version: &str, rows: &[String]) -> String {
    format!(
        "## Servo\n\nThe crates below come from Servo at <https://github.com/servo/servo/tree/{rev}>,\n\
         with the files under\n\
         <https://github.com/marciomazza/miniclient/tree/v{version}/servo>\n\
         replacing the upstream ones.\n\n{}\n\n",
        rows.join("\n")
    )
}

#[test]
fn notices_cover_every_crate_in_the_lock() {
    let (mpl, third_party) = render().unwrap_or_else(|e| panic!("{e}"));
    for (path, want) in [(NOTICE, mpl), (THIRD_PARTY_NOTICE, third_party)] {
        if std::env::var_os("UPDATE_NOTICE").is_some() {
            std::fs::write(path, &want).unwrap();
        }
        let have = std::fs::read_to_string(path).unwrap_or_default();
        assert!(have == want, "{path} is stale; run `just notice`");
    }
}

#[cfg(test)]
mod classify_tests {
    use super::*;

    fn verdict(license: &str) -> Result<Verdict, String> {
        classify("krate", Some(license))
    }

    #[test]
    fn sole_mpl_is_listed() {
        assert_eq!(verdict("MPL-2.0"), Ok(Verdict::Listed));
    }

    #[test]
    fn mpl_and_another_licence_is_listed() {
        assert_eq!(verdict("MIT AND MPL-2.0"), Ok(Verdict::Listed));
        assert_eq!(
            verdict("MPL-2.0 AND (MIT OR Apache-2.0)"),
            Ok(Verdict::Listed)
        );
    }

    #[test]
    fn licences_without_mpl_are_ignored() {
        assert_eq!(verdict("MIT/Apache-2.0"), Ok(Verdict::Ignored));
        assert_eq!(
            verdict("(MIT OR Apache-2.0) AND Unicode-3.0"),
            Ok(Verdict::Ignored)
        );
    }

    #[test]
    fn mpl_as_one_option_fails_until_elected() {
        for expr in [
            "MIT OR MPL-2.0",
            "MPL-2.0/MIT",
            "(MPL-2.0 OR MIT) AND BSD-3-Clause",
        ] {
            let err = verdict(expr).unwrap_err();
            assert!(
                err.contains("krate") && err.contains("ELECTED"),
                "{expr}: {err}"
            );
        }
    }

    #[test]
    fn mpl_chosen_in_both_options_is_listed() {
        assert_eq!(verdict("MPL-2.0 OR MPL-2.0"), Ok(Verdict::Listed));
    }

    #[test]
    fn unreadable_licences_fail() {
        assert!(classify("krate", None).is_err());
        assert!(verdict("").is_err());
        assert!(verdict("MIT OR").is_err());
        assert!(verdict("(MIT").is_err());
    }

    #[test]
    fn unavoidable_copyleft_fails() {
        for expr in [
            "GPL-3.0-only",
            "LGPL-2.1-or-later",
            "MIT AND AGPL-3.0",
            "EPL-2.0",
            "GPL-2.0 WITH Classpath-exception-2.0",
        ] {
            let err = verdict(expr).unwrap_err();
            assert!(
                err.contains("krate") && err.contains("copyleft"),
                "{expr}: {err}"
            );
        }
    }

    #[test]
    fn copyleft_as_one_option_is_declined() {
        assert_eq!(
            verdict("MIT OR Apache-2.0 OR LGPL-2.1-or-later"),
            Ok(Verdict::Ignored)
        );
    }

    #[test]
    fn other_mpl_versions_fail() {
        assert!(verdict("MPL-1.1").is_err());
    }

    #[test]
    fn third_party_notice_prints_each_licence_text_once() {
        let apache = "Apache License\nVersion 2.0\n".to_string();
        let notice = third_party_notice(&[
            ("- `b` 1.0 (MIT)".into(), vec![apache.clone()]),
            (
                "- `a` 2.0 (MIT)".into(),
                vec![apache, "Copyright a\n".into()],
            ),
            ("- `c` 3.0 (Zlib)".into(), vec![]),
        ]);
        assert_eq!(notice.matches("Apache License").count(), 1, "{notice}");
        assert!(
            notice.contains("- `a` 2.0 (MIT)\n- `b` 1.0 (MIT)\n\n```text\nApache License\n"),
            "{notice}"
        );
        assert!(
            notice.contains("- `a` 2.0 (MIT)\n\n```text\nCopyright a\n```\n"),
            "{notice}"
        );
        let (_, unpackaged) = notice.split_once("no licence file").unwrap();
        assert!(unpackaged.contains("- `c` 3.0 (Zlib)"), "{notice}");
    }

    #[test]
    fn servo_section_links_upstream_rev_and_release_files() {
        let section = servo_section("abc123", "1.2.3", &["- `script` 0.0.1".into()]);
        assert!(section.contains("https://github.com/servo/servo/tree/abc123"));
        assert!(section.contains("miniclient/tree/v1.2.3/servo>"));
        assert!(section.ends_with("- `script` 0.0.1\n\n"));
    }
}
