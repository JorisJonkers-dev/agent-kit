//! Pi is deleted (ADR-0021): nothing tracked may name a Pi client, provider or launcher again.
//!
//! The guard looks for the three spellings the code and data used: a `pi-` name (`pi-vibe`, `pi-acp`,
//! `pi-free`), `provider: pi` in a workflow, and `RunClient::Pi`. The match is word-bound, so `api-key`
//! does not count. A file may name them only where the name is history or the retirement itself.

use std::path::PathBuf;
use std::process::Command;

/// Paths (or directory prefixes ending in `/`) that may still say it, and why.
const ALLOWED: [(&str, &str); 10] = [
    ("CHANGELOG.md", "release-please history"),
    ("docs/adr/", "historical decision records: ADR text records what was decided when Pi existed"),
    ("docs/specs/", "the Gold Band spec and its ticket graph record what was specified and built then"),
    ("docs/critique-pipeline/integration.md", "a development log of what shipped, each Pi entry marked superseded"),
    ("registry/estate-tooling.yaml", "declares Pi retired (CONTEXT.md, \"Retired record\")"),
    ("installer/setup-workstation.sh", "generated from the retired record"),
    ("docs/REGISTRY.md", "documents the retired record, with Pi as its example"),
    ("installer/git-hooks/allowed-identities", "the commit hook refuses an author named for a coding agent"),
    ("tests/test_registry_render.py", "asserts the retirement"),
    ("scripts/crates/ci-helpers/tests/no_pi.rs", "this guard names the spellings it looks for"),
];

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

fn tracked() -> Vec<String> {
    let out = Command::new("git").args(["ls-files", "-z"]).current_dir(root()).output().expect("git ls-files");
    assert!(out.status.success(), "git ls-files failed");
    String::from_utf8_lossy(&out.stdout)
        .split('\0')
        .filter(|name| !name.is_empty() && !name.ends_with(".profraw"))
        .map(str::to_string)
        .collect()
}

fn allowed(path: &str) -> bool {
    ALLOWED.iter().any(|(entry, _)| path == *entry || (entry.ends_with('/') && path.starts_with(entry)))
}

/// Whether a line names Pi: `pi-<letter>` not glued to a word before it, `provider: pi` ending a word, or `RunClient::Pi`.
fn names_pi(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let word = |at: usize| bytes.get(at).is_some_and(|byte| byte.is_ascii_alphanumeric());
    let mut from = 0;
    while let Some(found) = lower[from..].find("pi-") {
        let at = from + found;
        let glued_before = at > 0 && word(at - 1);
        if !glued_before && bytes.get(at + 3).is_some_and(|byte| byte.is_ascii_lowercase()) {
            return true;
        }
        from = at + 1;
    }
    for spelling in ["provider: pi", "runclient::pi"] {
        let mut from = 0;
        while let Some(found) = lower[from..].find(spelling) {
            let end = from + found + spelling.len();
            if !word(end) && bytes.get(end) != Some(&b'_') {
                return true;
            }
            from = end;
        }
    }
    false
}

#[test]
fn nothing_tracked_names_a_pi_client_provider_or_launcher() {
    let root = root();
    let mut found = Vec::new();
    for path in tracked().iter().filter(|path| !allowed(path)) {
        let Ok(text) = std::fs::read(root.join(path)) else { continue };
        let text = String::from_utf8_lossy(&text);
        for (number, line) in text.lines().enumerate().filter(|(_, line)| names_pi(line)) {
            let shown: String = line.trim().chars().take(120).collect();
            found.push(format!("{path}:{}: {shown}", number + 1));
        }
    }
    assert!(found.is_empty(), "Pi is deleted (ADR-0021); remove these:\n{}", found.iter().take(40).cloned().collect::<Vec<_>>().join("\n"));
}

#[test]
fn the_pattern_catches_the_spellings_and_spares_look_alikes() {
    for text in ["pi-vibe", "client pi-free", "provider: pi", "RunClient::Pi", "PI-ACP"] {
        assert!(names_pi(text), "{text}");
    }
    for text in ["api-key", "rapi-d", "spi-x", "pipe", "a pi value", "Pi was deleted", "provider: pickle", "RunClient::Pixel"] {
        assert!(!names_pi(text), "{text}");
    }
}

#[test]
fn every_allowance_still_names_a_tracked_path() {
    let tracked = tracked();
    for (entry, why) in ALLOWED {
        assert!(!why.is_empty());
        assert!(tracked.iter().any(|path| path == entry || (entry.ends_with('/') && path.starts_with(entry))), "{entry}");
    }
}
