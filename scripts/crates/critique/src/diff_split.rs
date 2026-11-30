//! A diff cut into windows a critic can review within a short time limit, and the source-only view of a diff. A window
//! holds whole files where they fit; a file over the window is cut at its hunks, and a hunk over the window is cut by
//! lines, each piece with the file's header and an `@@` line of its own, so a line keeps its number and no hunk is
//! dropped. Files go in `diff_window`'s order (source, then tests, then docs); the windows are reviewed side by side
//! and their findings merged.

use crate::diff_filter::{parse_diff, section_text, DiffHunk, DiffSection};
use crate::diff_window::{file_kind, rank_files, FileKind};

/// The most bytes of diff one window holds, unless a run's input names another: what a free model behind the proxy
/// answers inside its cut for an unstreamed call.
pub const DEFAULT_WINDOW_BYTES: usize = 15_000;

/// What a cut hunk's own `@@` line may add to a run of its lines, kept out of the run's budget.
const FRAME_BYTES: usize = 80;

/// The least a piece of a file may hold, however long its header.
const LEAST_BYTES: usize = 200;

/// The diff in windows of at most about `max` bytes. A diff that fits is one window, as it was; the lines that stand in
/// for left-out files are packed after the files, like any piece.
pub fn split_diff(diff: &str, max: usize) -> Vec<String> {
    if diff.len() <= max {
        return vec![diff.to_string()];
    }
    let sections = parse_diff(diff);
    let standing: Vec<String> = sections.iter().filter(|section| section.path.is_none()).map(section_text).collect();
    let files = rank_files(sections.iter().filter(|section| section.path.is_some()).collect());
    let mut windows: Vec<String> = Vec::new();
    let mut current = String::new();
    // The lines that stand in for left-out files are packed like any piece, after the files.
    for piece in files.iter().flat_map(|file| pieces(file, max)).chain(standing) {
        if !current.is_empty() && current.len() + piece.len() > max {
            windows.push(std::mem::take(&mut current));
        }
        current.push_str(&piece);
    }
    // A diff over the window holds a file or a standing line, so the last window is never empty.
    windows.push(current);
    windows
}

/// One file's section in pieces of at most `max` bytes: the whole section when it fits, else its hunks grouped, else a
/// hunk cut by lines.
fn pieces(file: &DiffSection, max: usize) -> Vec<String> {
    let whole = section_text(file);
    if whole.len() <= max || file.hunks.is_empty() {
        return vec![whole];
    }
    let room = max.saturating_sub(file.header.len()).max(LEAST_BYTES);
    let mut parts: Vec<Vec<String>> = Vec::new();
    let mut size = 0;
    for hunk in &file.hunks {
        for cut in cut_hunk(hunk, room) {
            if parts.is_empty() || size + cut.len() > room {
                parts.push(Vec::new());
                size = 0;
            }
            size += cut.len();
            parts.last_mut().expect("a part was pushed above").push(cut);
        }
    }
    parts.into_iter().map(|hunks| format!("{}{}", file.header, hunks.concat())).collect()
}

/// A hunk as it is, or in runs of lines of at most `room` bytes, each under a `@@` line that gives its own range.
fn cut_hunk(hunk: &DiffHunk, room: usize) -> Vec<String> {
    if hunk.text.len() <= room {
        return vec![hunk.text.clone()];
    }
    let room = room.saturating_sub(FRAME_BYTES);
    let mut lines = hunk.text.split_inclusive('\n');
    let first = lines.next().unwrap_or_default();
    let context = first.split_once(" @@").map_or("", |(_, rest)| rest.trim_end_matches('\n'));
    // A side with no lines names the line before it, so its first line is the next one.
    let first_line = |side: &crate::diff_filter::HunkSide| side.start as i64 + i64::from(side.count == 0.0);
    let (mut old, mut new) = (first_line(&hunk.old), first_line(&hunk.new));
    let mut out = Vec::new();
    let mut run: Vec<&str> = Vec::new();
    let mut size = 0;
    for line in lines {
        let keeps_with_previous = line.starts_with('\\');
        if !run.is_empty() && !keeps_with_previous && size + line.len() > room {
            out.push(render(&run, &mut old, &mut new, context));
            run.clear();
            size = 0;
        }
        size += line.len();
        run.push(line);
    }
    out.push(render(&run, &mut old, &mut new, context));
    out
}

/// One run of a hunk's lines under its own `@@` line, moving the running line numbers past it.
fn render(run: &[&str], old: &mut i64, new: &mut i64, context: &str) -> String {
    let removed = run.iter().filter(|line| line.starts_with('-') || line.starts_with(' ')).count() as i64;
    let added = run.iter().filter(|line| line.starts_with('+') || line.starts_with(' ')).count() as i64;
    let start = |at: i64, count: i64| if count == 0 { at - 1 } else { at };
    let head = format!("@@ -{},{} +{},{} @@{}\n", start(*old, removed), removed, start(*new, added), added, context);
    *old += removed;
    *new += added;
    format!("{head}{}", run.concat())
}

/// The diff without the files that are tests or docs; the lines that stand in for left-out files stay.
pub fn source_only_diff(diff: &str) -> String {
    parse_diff(diff)
        .iter()
        .filter(|section| section.path.as_deref().is_none_or(|path| file_kind(path) == FileKind::Source))
        .map(section_text)
        .collect()
}
