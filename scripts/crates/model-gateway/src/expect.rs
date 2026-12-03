// SPDX-License-Identifier: GPL-3.0-only
//! What a writing run expects of the delegate's change: the paths it must touch, and the paths it must not add,
//! as globs over the files the worktree staged. The gateway compares them with the delegate's work before the
//! caller's check runs, so a worker that changed code but none of the documentation it was asked to change, or
//! that added a file the repository forbids, fails the run with `brief-unmet` instead of passing its check.

use crate::error::GatewayError;
use crate::json::{self, Object, Value};

/// What a run's `expect` says: a staged file must match a glob of `changed`, and no added file may match a glob
/// of `not_added`. In a glob `*` and `?` stay inside one path segment, `**` crosses them, and everything else is
/// literal (there are no bracket classes).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Expect {
    pub changed: Vec<String>,
    pub not_added: Vec<String>,
}

impl Expect {
    /// The expectation as the caller sent it, for `input.json`: a list it left out is not written.
    pub fn to_json(&self) -> Value {
        let list = |globs: &[String]| Value::Arr(globs.iter().map(|glob| Value::str(glob)).collect());
        let members = [("changed", &self.changed), ("not_added", &self.not_added)]
            .into_iter()
            .filter(|(_, globs)| !globs.is_empty())
            .map(|(key, globs)| (key, list(globs)))
            .collect();
        json::object(members)
    }
}

const SHAPE: &str = "expect must be an object naming \"changed\" (globs the change must touch), \"not_added\" (globs it must not add) or both, each a non-empty list of globs";

/// Reads `expect`: an object with `changed`, `not_added` or both, each a non-empty list of non-empty globs.
pub fn read(value: &Value) -> Result<Expect, GatewayError> {
    let object = value.as_object().ok_or_else(|| GatewayError::invalid_input(SHAPE))?;
    if object.entries().into_iter().any(|(key, _)| key != "changed" && key != "not_added") || object.entries().is_empty() {
        return Err(GatewayError::invalid_input(SHAPE));
    }
    Ok(Expect { changed: globs(object, "changed")?, not_added: globs(object, "not_added")? })
}

/// One list of globs of an `expect`: absent is none, present is a non-empty list of non-empty strings.
fn globs(object: &Object, name: &str) -> Result<Vec<String>, GatewayError> {
    match object.get(name) {
        None => Ok(Vec::new()),
        Some(Value::Arr(items)) if !items.is_empty() => items
            .iter()
            .map(|item| match item.as_str() {
                Some(glob) if !glob.is_empty() => Ok(glob.to_string()),
                _ => Err(GatewayError::invalid_input(SHAPE)),
            })
            .collect(),
        Some(_) => Err(GatewayError::invalid_input(SHAPE)),
    }
}

/// What the staged work makes of `expect`: one line naming every part of it the worktree does not meet, and `None`
/// when it meets them all. `added` are the files the change adds, which `not_added` is held to.
pub fn unmet(expect: &Expect, staged: &[String], added: &[String]) -> Option<String> {
    let mut problems: Vec<String> = Vec::new();
    for glob in &expect.changed {
        if !staged.iter().any(|file| glob_matches(glob, file)) {
            problems.push(format!("the change must touch a file matching `{glob}`, and none of the staged files does"));
        }
    }
    for glob in &expect.not_added {
        for file in added.iter().filter(|file| glob_matches(glob, file)) {
            problems.push(format!("it added `{file}`, which matches `{glob}`, a path it must not add"));
        }
    }
    (!problems.is_empty()).then(|| problems.join("; "))
}

/// Whether a glob matches a worktree-relative path: `*` and `?` match inside one path segment, `**` crosses them
/// (and `**/` also matches no directory at all, so `**/x` matches `x`), and every other character is literal.
pub(crate) fn glob_matches(pattern: &str, path: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let path: Vec<char> = path.chars().collect();
    matches(&pattern, &path)
}

fn matches(pattern: &[char], path: &[char]) -> bool {
    match pattern.first() {
        None => path.is_empty(),
        Some('*') => {
            let crossing = pattern.get(1) == Some(&'*');
            let rest = if crossing { &pattern[2..] } else { &pattern[1..] };
            if crossing && rest.first() == Some(&'/') && matches(&rest[1..], path) {
                return true;
            }
            (0..=path.len()).any(|taken| {
                let (here, after) = path.split_at(taken);
                (crossing || !here.contains(&'/')) && matches(rest, after)
            })
        }
        Some('?') => path.first().is_some_and(|letter| *letter != '/') && matches(&pattern[1..], &path[1..]),
        Some(literal) => path.first() == Some(literal) && matches(&pattern[1..], &path[1..]),
    }
}
