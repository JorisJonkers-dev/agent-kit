//! Tests for the windows a diff is cut into and the source-only view of it.

use crate::diff_filter::parse_diff;
use crate::diff_split::{source_only_diff, split_diff, DEFAULT_WINDOW_BYTES};

/// One file's diff with a single hunk of `lines` added lines, each `width` bytes wide.
fn added(path: &str, lines: usize, width: usize) -> String {
    let body: String = (0..lines).map(|n| format!("+{:0>width$}\n", n, width = width - 2)).collect();
    format!("diff --git a/{path} b/{path}\nindex 111..222 100644\n--- a/{path}\n+++ b/{path}\n@@ -0,0 +1,{lines} @@\n{body}")
}

fn paths(window: &str) -> Vec<String> {
    parse_diff(window).into_iter().filter_map(|section| section.path).collect()
}

#[test]
fn a_diff_that_fits_is_one_window_just_as_it_was() {
    let diff = added("src/a.rs", 3, 20);
    assert_eq!(split_diff(&diff, DEFAULT_WINDOW_BYTES), vec![diff]);
}

#[test]
fn files_go_in_whole_windows_in_source_test_doc_order() {
    let diff = format!("{}{}{}{}", added("docs/a.md", 20, 20), added("tests/t.rs", 20, 20), added("src/small.rs", 5, 20), added("src/big.rs", 20, 20));
    let windows = split_diff(&diff, 700);
    // Each file is about 520 bytes (or 220), so no two big ones share a window; source first, most changed lines first.
    assert_eq!(windows.iter().map(|window| paths(window)).collect::<Vec<_>>(), [vec!["src/big.rs"], vec!["src/small.rs"], vec!["tests/t.rs"], vec!["docs/a.md"]]);
    assert!(windows.iter().all(|window| window.len() <= 700));
}

#[test]
fn small_files_share_a_window() {
    let diff = format!("{}{}{}", added("src/a.rs", 3, 20), added("src/b.rs", 3, 20), added("src/c.rs", 3, 20));
    let windows = split_diff(&diff, 400);
    assert_eq!(windows.iter().map(|window| paths(window)).collect::<Vec<_>>(), [vec!["src/a.rs", "src/b.rs"], vec!["src/c.rs"]]);
}

#[test]
fn a_file_over_the_window_is_cut_at_its_hunks_with_its_header_in_each_piece() {
    let hunk = |start: usize| format!("@@ -{start},7 +{start},8 @@ fn f() {{\n context line one\n context line two\n context line three\n context line four\n context line five\n-old\n+new\n+more\n");
    let header = "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n";
    let diff = format!("{header}{}{}{}", hunk(1), hunk(50), hunk(90));
    let windows = split_diff(&diff, 300);
    assert_eq!(windows.len(), 3, "{windows:?}");
    for (window, start) in windows.iter().zip([1, 50, 90]) {
        assert!(window.starts_with(header));
        assert!(window.contains(&format!("@@ -{start},7 +{start},8 @@ fn f() {{\n")));
    }
}

#[test]
fn a_hunk_over_the_window_is_cut_by_lines_and_each_piece_keeps_its_line_numbers() {
    let body: String = (1..=40).map(|n| format!("+line {n:02}\n")).collect();
    let diff = format!("diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -10,0 +11,40 @@ fn first() {{\n{body}");
    let windows = split_diff(&diff, 260);
    assert!(windows.len() > 2);
    let mut next = 11.0;
    let mut seen = String::new();
    for window in &windows {
        assert!(window.len() <= 260 + 80, "{}", window.len());
        for section in parse_diff(window) {
            for hunk in section.hunks {
                // A piece starts where the one before ended, and says how many lines it holds.
                assert_eq!(hunk.new.start, next);
                assert!(hunk.text.starts_with("@@ -10,0 +"), "{}", hunk.text);
                assert!(hunk.text.lines().next().is_some_and(|line| line.ends_with(" @@ fn first() {")));
                next += hunk.new.count;
                seen.push_str(&hunk.text.lines().skip(1).map(|line| format!("{line}\n")).collect::<String>());
            }
        }
    }
    // No line was dropped or repeated.
    assert_eq!(seen, body);
    assert_eq!(next, 51.0);
}

#[test]
fn a_cut_through_changed_and_unchanged_lines_counts_each_side() {
    let pad = "x".repeat(30);
    let body = format!(" a{pad}\n-b{pad}\n+c{pad}\n d{pad}\n-e{pad}\n\\ No newline at end of file\n+f{pad}\n g{pad}\n");
    let diff = format!("diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -1,5 +1,5 @@\n{body}");
    let windows = split_diff(&diff, 200);
    let hunks: Vec<_> = windows.iter().flat_map(|window| parse_diff(window)).flat_map(|section| section.hunks).collect();
    assert!(hunks.len() > 1);
    assert_eq!(hunks.iter().map(|hunk| hunk.old.count).sum::<f64>(), 5.0);
    assert_eq!(hunks.iter().map(|hunk| hunk.new.count).sum::<f64>(), 5.0);
    assert_eq!(hunks[1].old.start, 1.0 + hunks[0].old.count);
    // A "no newline" note stays under the line it belongs to.
    assert!(windows.iter().all(|window| !window.contains("@@\n\\ No newline")));
}

#[test]
fn a_file_with_no_hunks_and_the_lines_that_stand_for_left_out_files_are_kept() {
    let rename = "diff --git a/old.txt b/new.txt\nsimilarity index 100%\nrename from old.txt\nrename to new.txt\n";
    let left = "Left out of this diff: Cargo.lock, a lock file; its 9 changed lines are not shown.\n";
    let diff = format!("{}{rename}{}{left}", added("src/a.rs", 20, 20), added("src/b.rs", 20, 20));
    let windows = split_diff(&diff, 700);
    assert!(windows.len() >= 2);
    assert!(windows.iter().any(|window| window.contains("rename to new.txt")));
    assert!(windows.last().is_some_and(|window| window.ends_with(left)));
    assert_eq!(windows.iter().filter(|window| window.contains("Left out of this diff")).count(), 1);
}

#[test]
fn only_source_files_stay_in_a_source_only_diff() {
    let left = "Left out of this diff: Cargo.lock, a lock file; its 9 changed lines are not shown.\n";
    let diff = format!("{}{}{}{left}{}", added("src/a.rs", 2, 20), added("tests/t.rs", 2, 20), added("docs/d.md", 2, 20), added("README.md", 2, 20));
    let kept = source_only_diff(&diff);
    assert_eq!(paths(&kept), ["src/a.rs"]);
    assert!(kept.contains(left));
}

#[test]
fn the_lines_for_left_out_files_are_packed_into_windows_like_any_piece() {
    let left: String = (0..30).map(|n| format!("Left out of this diff: lock{n}.lock, a lock file; its 9 changed lines are not shown.\n")).collect();
    let diff = format!("{}{}{left}", added("src/a.rs", 20, 20), added("src/b.rs", 20, 20));
    let windows = split_diff(&diff, 700);
    assert!(windows.len() > 2);
    assert!(windows.iter().all(|window| window.len() <= 700), "{:?}", windows.iter().map(String::len).collect::<Vec<_>>());
    assert_eq!(windows.iter().map(|window| window.matches("Left out of this diff").count()).sum::<usize>(), 30);
}
