//! `worktrees clean`: removes the writing worktrees a workflow's runs kept, with
//! their branches, for the workflow that ended or for all of them.

use crate::error::GatewayError;
use crate::json::{self, Object, Value};
use crate::kept_file::KeptStore;
use crate::ports::Runtime;
use crate::workflows;

/// Which kept worktrees to clean.
#[derive(Debug, PartialEq, Eq)]
pub enum Selection {
    Workflow(String),
    All,
}

/// Reads the selection: the workflow that ended, or `"all": true`, not both and not neither.
pub fn read_selection(input: &Object) -> Result<Selection, GatewayError> {
    let named = input.get("workflow").is_some();
    let all = input.get("all").is_some();
    if named && all {
        return Err(GatewayError::invalid_input("worktrees clean takes the workflow that ended, or all, not both"));
    }
    if named {
        let workflow = workflows::require_name(input.get("workflow"), "workflow must be the non-empty name of the workflow that ended")?;
        return Ok(Selection::Workflow(workflow));
    }
    if input.get("all") != Some(&Value::Bool(true)) {
        return Err(GatewayError::invalid_input(r#"worktrees clean needs "workflow", the workflow that ended, or "all": true"#));
    }
    Ok(Selection::All)
}

/// One kept worktree's fields, each as the file holds it when it is text.
fn text<'a>(entry: &'a Value, key: &str) -> Option<&'a str> {
    entry.as_object().and_then(|object| object.get(key)).and_then(Value::as_str)
}

/// `String(value)` for what a kept entry may hold: text as it is, a missing member as `undefined`.
fn js_string(value: Option<&Value>) -> String {
    match value {
        None => "undefined".to_string(),
        Some(Value::Str(text)) => text.clone(),
        Some(Value::Null) => "null".to_string(),
        Some(Value::Bool(flag)) => flag.to_string(),
        Some(Value::Num(number)) => json::number_text(*number),
        Some(Value::Arr(items)) => items.iter().map(|item| if matches!(item, Value::Null) { String::new() } else { js_string(Some(item)) }).collect::<Vec<_>>().join(","),
        Some(Value::Obj(_)) => "[object Object]".to_string(),
    }
}

/// Removes the kept-home directories (the sessions kept between rounds) that a gateway which died left for the chosen
/// workflow's runs, or for every run: the `kept-home` of each kept worktree's run directory. They are not needed once
/// the workflow has ended. Returns the directories removed and a warning for each that stayed or could not be looked at.
/// Only an id of the shape the gateway makes names a run directory; any other is skipped.
pub fn discard_kept_homes(runtime: &Runtime, selection: &Selection) -> (Vec<String>, Vec<String>) {
    let mut run_dirs = Vec::new();
    let mut warnings = Vec::new();
    let store = KeptStore { runtime };
    let entries = match store.list() {
        Ok(entries) => entries,
        Err(error) => {
            warnings.push(format!("the kept worktrees could not be listed, so no kept run home was removed: {}", error.message));
            Vec::new()
        }
    };
    for entry in entries {
        let wanted = match selection {
            Selection::All => true,
            Selection::Workflow(name) => text(&entry, "workflow") == Some(name.as_str()),
        };
        let (Some(repo), Some(run_id)) = (text(&entry, "repo"), text(&entry, "run_id")) else { continue };
        // Asked for every entry, wanted or not, as the node runner did.
        let common = runtime.git.common_dir(repo);
        if !wanted {
            continue;
        }
        // Only one safe path component names a run directory; a path built from any other id could climb out of
        // the runs directory.
        if !crate::run::is_run_id(run_id) {
            continue;
        }
        if let Ok(common) = common {
            run_dirs.push(crate::text::join(&[&common, "model-gateway", "runs", run_id]));
        }
    }
    let (removed, more) = crate::kept_home::discard_left(runtime.files.as_ref(), &run_dirs);
    warnings.extend(more);
    (removed, warnings)
}

/// Removes the chosen worktrees and their branches, and forgets the ones that were removed. The kept homes of
/// their runs go too, whether or not a worktree could be removed.
pub fn clean(input: &Object, runtime: &Runtime) -> Result<Value, GatewayError> {
    let selection = read_selection(input)?;
    let (homes_removed, homes_warnings) = discard_kept_homes(runtime, &selection);
    let store = KeptStore { runtime };
    let chosen: Vec<Value> = store
        .list()?
        .into_iter()
        .filter(|entry| match &selection {
            Selection::All => true,
            Selection::Workflow(name) => text(entry, "workflow") == Some(name.as_str()),
        })
        .collect();
    let mut removed: Vec<Value> = Vec::new();
    let mut failed: Vec<Value> = Vec::new();
    let mut branch_kept: Vec<Value> = Vec::new();
    let mut removed_ids: Vec<Option<Value>> = Vec::new();
    for entry in &chosen {
        let member = |key: &str| entry.as_object().and_then(|object| object.get(key)).cloned();
        let run_id = member("run_id");
        let Some(path) = text(entry, "path") else {
            // The node runner cannot delete a worktree with no path by hand either; it never guesses one.
            let reason = Value::str("the kept worktree names no path");
            failed.push(report(&[("reason", Some(reason)), ("run_id", run_id), ("worktree", member("path"))]));
            continue;
        };
        // What the node runner hands git for a field that is not text: JavaScript's own spelling of it.
        let repo = js_string(member("repo").as_ref());
        if let Err(reason) = runtime.git.remove_worktree(&repo, path) {
            failed.push(report(&[("reason", Some(Value::Str(reason))), ("run_id", run_id), ("worktree", Some(Value::str(path)))]));
            continue;
        }
        let branch = js_string(member("branch").as_ref());
        removed.push(report(&[("branch", member("branch")), ("run_id", run_id.clone()), ("workflow", member("workflow")), ("worktree", Some(Value::str(path)))]));
        removed_ids.push(run_id.clone());
        if let Err(reason) = runtime.git.delete_branch(&repo, &branch) {
            branch_kept.push(report(&[("branch", member("branch")), ("reason", Some(Value::Str(reason))), ("run_id", run_id)]));
        }
    }
    store.remove(&removed_ids)?;
    // The files the MCP server kept of the starts it made go with the clean, once they are past the run retention.
    let cutoff = runtime.clock.now_ms() - (crate::run_status::RETENTION_DAYS * 86_400_000.0) as i64;
    crate::mcp_spawn::sweep(runtime, cutoff, false);
    let mut object = Object::new();
    object.set("branch_kept", Value::Arr(branch_kept));
    object.set("failed", Value::Arr(failed));
    object.set("removed", Value::Arr(removed));
    if !homes_removed.is_empty() {
        object.set("kept_homes_removed", Value::Arr(homes_removed.iter().map(|dir| Value::str(dir)).collect()));
    }
    if !homes_warnings.is_empty() {
        object.set("warnings", Value::Arr(homes_warnings.iter().map(|warning| Value::str(warning)).collect()));
    }
    object.set("status", Value::str("ok"));
    Ok(Value::Obj(object))
}

/// One object of the result; a member that is not there is left out, as `JSON.stringify` leaves out `undefined`.
fn report(members: &[(&str, Option<Value>)]) -> Value {
    let mut object = Object::new();
    for (key, value) in members {
        if let Some(value) = value {
            object.set(key, value.clone());
        }
    }
    Value::Obj(object)
}
