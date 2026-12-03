// SPDX-License-Identifier: GPL-3.0-only
//! Tests for what a writing run expects of its delegate's work: the reading of `expect`, the globs it holds the
//! staged files to, and the message a change that does not meet it fails the run with.

use crate::error::GatewayError;
use crate::expect::{glob_matches, read, unmet, Expect};
use crate::json::{compact, parse, Value};
use crate::run::read_run_input;

fn v(text: &str) -> Value {
    parse(text).expect("the test's JSON")
}

fn refused(text: &str) -> GatewayError {
    read(&v(text)).expect_err("the test's expect must be refused")
}

#[test]
fn reads_the_globs_a_run_expects_of_its_change() {
    assert_eq!(read(&v(r#"{"changed":["src/*.rs"]}"#)).expect("changed"), Expect { changed: vec!["src/*.rs".to_string()], not_added: Vec::new() });
    assert_eq!(read(&v(r#"{"not_added":["**/*.py"]}"#)).expect("not added"), Expect { changed: Vec::new(), not_added: vec!["**/*.py".to_string()] });
    // The expectation is written back the way it was sent, a list it left out not at all.
    let both = read(&v(r#"{"changed":["docs/*.md"],"not_added":["tool.py"]}"#)).expect("both");
    assert_eq!(compact(&both.to_json()), r#"{"changed":["docs/*.md"],"not_added":["tool.py"]}"#);
    assert_eq!(compact(&read(&v(r#"{"not_added":["tool.py"]}"#)).expect("one").to_json()), r#"{"not_added":["tool.py"]}"#);
}

#[test]
fn refuses_an_expect_that_is_not_a_pair_of_glob_lists() {
    for bad in [
        "[]",
        "{}",
        r#"{"changed":[]}"#,
        r#"{"changed":"src/*.rs"}"#,
        r#"{"changed":[1]}"#,
        r#"{"changed":[""]}"#,
        r#"{"changed":["a"],"added":["b"]}"#,
    ] {
        let error = refused(bad);
        assert_eq!(error.code, "invalid-input", "{bad}");
        assert!(error.message.starts_with("expect must be an object naming"), "{bad}: {}", error.message);
    }
}

#[test]
fn an_expect_is_for_a_writing_run_only() {
    let read_only = v(r#"{"workflow":"w","client":"vibe","mode":"read-only","model":"m","prompt":"p","expect":{"changed":["a"]}}"#);
    let error = read_run_input(&read_only).expect_err("a read-only run cannot meet a brief it has no worktree for");
    assert_eq!((error.code.as_str(), error.message.as_str()), ("invalid-input", "expect is for writing runs only"));
    let writing = v(r#"{"workflow":"w","client":"vibe","mode":"write","model":"m","prompt":"p","repo":"/r","base":"main","check":"c","expect":{"changed":["docs/*.md"],"not_added":["**/*.py"]}}"#);
    let input = read_run_input(&writing).expect("a writing run");
    assert_eq!(input.expect, Some(Expect { changed: vec!["docs/*.md".to_string()], not_added: vec!["**/*.py".to_string()] }));
}

#[test]
fn a_glob_stays_inside_one_path_segment_unless_it_is_written_with_a_double_star() {
    assert!(glob_matches("src/*.rs", "src/lib.rs"));
    assert!(!glob_matches("src/*.rs", "src/deep/lib.rs"));
    assert!(glob_matches("src/**/*.rs", "src/deep/lib.rs"));
    // `**/` also matches here with no directory between, so it catches a file at the repository root.
    assert!(glob_matches("**/*.py", "tool.py"));
    assert!(glob_matches("**", "any/thing"));
    assert!(glob_matches("src/?.rs", "src/a.rs"));
    assert!(!glob_matches("src/?.rs", "src/ab.rs"));
    // `?` never stands for the separator, and every other character is literal.
    assert!(!glob_matches("src?rs", "src/rs"));
    assert!(glob_matches("docs/*.md", "docs/a.md"));
    assert!(!glob_matches("docs/*.md", "docs/a.md.bak"));
    assert!(!glob_matches("docs", "docs/a.md"));
    assert!(!glob_matches("docs/*", "docx/a.md"));
    assert!(!glob_matches("*.py", "a/b.py"));
}

#[test]
fn names_every_part_of_the_brief_the_staged_work_does_not_meet() {
    let expect = Expect { changed: vec!["docs/*.md".to_string(), "src/*.rs".to_string()], not_added: vec!["**/*.py".to_string()] };
    let message = unmet(&expect, &["src/lib.rs".to_string()], &["tools/x.py".to_string(), "src/y.rs".to_string()]).expect("unmet");
    assert!(message.contains("`docs/*.md`") && message.contains("`tools/x.py`") && message.contains("`**/*.py`"), "{message}");
    assert!(!message.contains("`src/*.rs`") && !message.contains("`src/y.rs`"), "{message}");
    assert_eq!(message.matches("; ").count(), 1, "{message}");
    // A brief with nothing in it, and a change that does all it asks, are met.
    assert_eq!(unmet(&Expect { changed: Vec::new(), not_added: Vec::new() }, &["src/lib.rs".to_string()], &Vec::new()), None);
    assert_eq!(unmet(&expect, &["docs/a.md".to_string(), "src/lib.rs".to_string()], &["src/y.rs".to_string()]), None);
}
