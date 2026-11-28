//! Every `VICTORY_*` switch this tree's own documents name is read by the
//! code (#49), or is listed as not yet ported in ATTRIBUTION.md's backlog.
//!
//! A switch is read through a string literal of its whole name
//! (`std::env::var("VICTORY_X")`, `crate::switch::on("VICTORY_X")`,
//! `crate::ab::pick("VICTORY_X")`), so a name the Markdown files give must
//! appear quoted in at least one Rust file. xtask's own files are left out
//! of the search: this module's tests name switches of their own.
//!
//! Two kinds of Markdown name switches no source of ours reads, on purpose:
//!
//! - ATTRIBUTION.md's backlog section ([`BACKLOG_HEADING`]) lists the
//!   switches of work that is identified but not yet ported.
//! - The files in [`RECORDS`] keep other trees' documentation, reviews and
//!   run records as they were written; the switches they name belong to
//!   those trees, not to this one.
//!
//! Every other document is this tree's own word: a switch it names that no
//! source reads is a document claiming something the code does not do.

use std::collections::BTreeSet;
use std::path::Path;

/// Markdown files that preserve another tree's documentation or its run
/// records: the switches they name are not claims about this tree. (The
/// root README says the same of the fork READMEs: "the fork READMEs in
/// `docs/` keep each project's own run instructions and measurements".)
const RECORDS: &[&str] = &[
    // DexNom's benchmark report, kept as it was written.
    "BENCHMARK.md",
    // The upstream README, kept for reference.
    "README.upstream.md",
    // The recorded diagnostic runs: each names the commit and switches of
    // the tree it was made on.
    "diagnostics/README.md",
    // The fork READMEs, each project's own.
    "docs/README-7900XTX.md",
    "docs/README-VItoriaBr.md",
    "docs/README-coolfox.md",
    "docs/README-fxceless.md",
    // Reviews and records of pinned trees other than this one.
    "docs/fork-ray-tracing.md",
    "docs/performance-architecture.md",
    "docs/precompilacao-shaders.md",
    "docs/visao-geral.md",
    "docs/xcl-reference.md",
];

/// The heading of ATTRIBUTION.md's not-yet-ported list. The section runs
/// from this heading to the next one of the same level.
const BACKLOG_HEADING: &str = "## Identified but not yet ported (the backlog)";

/// The `VICTORY_*` names in `text`, without trailing underscores (a prefix
/// such as `VICTORY_` alone or `VICTORY_...` is not a name).
fn names(text: &str) -> BTreeSet<String> {
    const PREFIX: &str = "VICTORY_";
    let mut found = BTreeSet::new();
    let mut rest = text;
    while let Some(at) = rest.find(PREFIX) {
        let tail = &rest[at + PREFIX.len()..];
        let len = tail
            .bytes()
            .take_while(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'_')
            .count();
        let suffix = tail[..len].trim_end_matches('_');
        if !suffix.is_empty() {
            found.insert(format!("{PREFIX}{suffix}"));
        }
        rest = &tail[len..];
    }
    found
}

/// The names of `documented` that no text of `sources` holds in quotes.
fn unread<'a>(documented: &'a BTreeSet<String>, sources: &[String]) -> Vec<&'a str> {
    documented
        .iter()
        .filter(|name| {
            let quoted = format!("\"{name}\"");
            !sources.iter().any(|s| s.contains(&quoted))
        })
        .map(String::as_str)
        .collect()
}

/// The `VICTORY_*` names in the backlog section of `text` (see
/// [`BACKLOG_HEADING`]): the switches of work that is identified but not
/// yet ported.
fn backlog_section(text: &str) -> BTreeSet<String> {
    let at = text.find(BACKLOG_HEADING).unwrap_or_else(|| {
        panic!("ATTRIBUTION.md has no '{BACKLOG_HEADING}' section to hold the not-yet-ported list")
    });
    let after = &text[at + BACKLOG_HEADING.len()..];
    let end = after.find("\n## ").unwrap_or(after.len());
    names(&after[..end])
}

/// The `VICTORY_*` names ATTRIBUTION.md's backlog section lists.
fn backlog(root: &Path) -> BTreeSet<String> {
    let text = std::fs::read_to_string(root.join("ATTRIBUTION.md")).expect("ATTRIBUTION.md reads");
    backlog_section(&text)
}

/// The texts of every Rust source outside xtask (this module's own tests
/// name switches of their own, so xtask is left out).
fn sources(root: &Path) -> Vec<String> {
    let files = crate::policy::list_files(root, false).unwrap();
    files
        .iter()
        .filter(|p| p.ends_with(".rs") && !p.starts_with("xtask/"))
        .filter_map(|p| std::fs::read_to_string(root.join(p)).ok())
        .collect()
}

#[test]
fn documented_switches_are_read() {
    let root = crate::workspace_root();
    let files = crate::policy::list_files(&root, false).unwrap();
    let read = |path: &String| std::fs::read_to_string(root.join(path)).ok();
    let mut documented = BTreeSet::new();
    let mut doc_of = Vec::new();
    for path in files.iter().filter(|p| p.ends_with(".md")) {
        if RECORDS.contains(&path.as_str()) {
            continue;
        }
        for name in names(&read(path).unwrap_or_default()) {
            doc_of.push((name.clone(), path.clone()));
            documented.insert(name);
        }
    }
    assert!(
        !documented.is_empty(),
        "no VICTORY_* names found in the Markdown files"
    );
    let not_ported = backlog(&root);
    let all = sources(&root);
    let dead: Vec<String> = unread(&documented, &all)
        .into_iter()
        .map(String::from)
        .filter(|name| !not_ported.contains(name))
        .collect();
    let report: Vec<String> = dead
        .iter()
        .map(|name| {
            let docs: Vec<&str> = doc_of
                .iter()
                .filter(|(n, _)| n == name)
                .map(|(_, p)| p.as_str())
                .collect();
            format!("{name} (named in {})", docs.join(", "))
        })
        .collect();
    assert!(
        dead.is_empty(),
        "switches this tree's own documents name but no Rust source reads \
         (port them, or name them in ATTRIBUTION.md's backlog): {}",
        report.join("; ")
    );
}

#[test]
fn the_backlog_lists_only_unported_switches() {
    let root = crate::workspace_root();
    let not_ported = backlog(&root);
    assert!(
        !not_ported.is_empty(),
        "ATTRIBUTION.md's backlog names no switches"
    );
    let all = sources(&root);
    let ported: Vec<&String> = not_ported
        .iter()
        .filter(|name| {
            let quoted = format!("\"{name}\"");
            all.iter().any(|s| s.contains(quoted.as_str()))
        })
        .collect();
    assert!(
        ported.is_empty(),
        "ATTRIBUTION.md's backlog names switches the sources already read \
         (take them off the list, or say what of them is still missing): {ported:?}"
    );
}

#[test]
fn finds_whole_names_only() {
    let text =
        "`VICTORY_LATE_WAIT=3`, VICTORY_LATE_WAITS, `VICTORY_...`, VICTORY_ alone, VICTORY_X_ end";
    let found: Vec<String> = names(text).into_iter().collect();
    assert_eq!(
        found,
        ["VICTORY_LATE_WAIT", "VICTORY_LATE_WAITS", "VICTORY_X"]
    );
}

#[test]
fn a_longer_name_does_not_read_a_shorter_one() {
    let documented = names("VICTORY_LATE_WAIT and VICTORY_WIDE_BACK");
    let sources = [
        "std::env::var_os(\"VICTORY_LATE_WAITS\")".to_owned(),
        "on(\"VICTORY_WIDE_BACK\")".to_owned(),
    ];
    assert_eq!(unread(&documented, &sources), ["VICTORY_LATE_WAIT"]);
}

#[test]
fn the_backlog_is_read_from_its_own_section() {
    // A name the document gives only outside the backlog section is not
    // excused by it, and one inside it is; a later heading ends it.
    let text = format!(
        "# ATTRIBUTION\n\n## What is in\n\n`VICTORY_IN_NOW` is in.\n\n{BACKLOG_HEADING}\n\n`VICTORY_LATER`\nis not ported yet.\n\n## After the backlog\n\n`VICTORY_AFTER` is named here.\n"
    );
    assert_eq!(
        backlog_section(&text),
        ["VICTORY_LATER".to_owned()].into_iter().collect()
    );
}
