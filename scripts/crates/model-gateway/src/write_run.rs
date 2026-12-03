//! What a writing run adds to a run: the worktree it works in, the other checkouts of the repository it holds
//! to the state it found them in, the work the delegate left staged, and the caller's check run in the
//! worktree once the delegate has ended. A writing run never works in a throwaway directory and is never
//! released: the worktree and its branch are the caller's to take, and the kept list is what removes them.
//!
//! The delegate has run by the time the worktree is staged and checked, so a failure of the gateway's own (git
//! cannot stage or list, the check's output cannot be kept) is a failed run with its reason, never an error
//! that would lose the result, the output and the ledger line.

use crate::error::GatewayError;
use crate::json::{self, Value};
use crate::kept_file::KeptStore;
use crate::locations;
use crate::check_confine::{confined_check, CheckRun};
use crate::ports::ProcessResult;
use crate::run::{Check, CheckStage, RunInput, RunMode, Worker};
use crate::run_command::{Delegated, RunCommand, Workplace};
use crate::text::join;
use crate::timestamps::to_iso;

/// The brief a repository keeps for every writing run, in the worktree root. A Codex run that finds a
/// `codex-brief.md` there carries that one instead.
pub const DELEGATE_BRIEF_FILE: &str = "delegate-brief.md";

/// The brief a repository keeps for a Codex writing run, in the worktree the run works in.
pub const CODEX_BRIEF_FILE: &str = "codex-brief.md";

/// How much of a brief a run carries, in characters (Unicode scalar values): a longer one is cut here.
pub const BRIEF_MAX_CHARS: f64 = 20_000.0;

/// Whether the run's client is Codex: the one test every Codex-only part of a writing run (its brief, its rule, its git
/// directories) is decided by.
pub fn is_codex(input: &RunInput) -> bool {
    input.client == "codex"
}

/// The brief a writing run's prompt carries: the file it came from, and its text cut at the limit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Brief {
    pub file: &'static str,
    pub text: String,
    pub truncated: bool,
}

impl Brief {
    /// What the result says of the brief: the file, its length as sent, and whether it was cut.
    pub fn report(&self) -> BriefReport {
        BriefReport { file: self.file.to_string(), chars: self.text.chars().count(), truncated: self.truncated }
    }
}

/// How a result names the brief the run's prompt started with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BriefReport {
    pub file: String,
    pub chars: usize,
    pub truncated: bool,
}

impl BriefReport {
    fn to_json(&self) -> Value {
        json::object(vec![
            ("file", Value::str(&self.file)),
            ("chars", Value::Num(self.chars as f64)),
            ("truncated", Value::Bool(self.truncated)),
        ])
    }
}

/// The reason of a run whose worktree's `.git` or git directory the delegate changed: nothing was staged, no check
/// was run, and git was not run in the worktree, which is kept for inspection.
pub const WORKTREE_GIT_TAMPERED: &str = "worktree-git-tampered";

/// The reason of a run whose delegate ended without changing a file: nothing was done, so the check would have run
/// on the untouched base and passed for it. No check is run, and a run that allows it (`allow_no_changes`) is not
/// this reason at all.
pub const NO_CHANGES: &str = "no-changes";

/// The reason of a run whose staged work does not meet the `expect` it was given: a path the change had to touch
/// with nothing staged to match it, or a path it must not add that the change adds. The check is not run: it would
/// judge a change the caller already knows to be the wrong one. `brief_unmet` names what is missing.
pub const BRIEF_UNMET: &str = "brief-unmet";

/// A writing run's input, narrowed: its repository, base and check are all named.
pub struct Writing<'a> {
    pub input: &'a RunInput,
    pub repo: &'a str,
    pub base: &'a str,
    pub check: &'a Check,
}

/// The input of a writing run, or `None` for a read-only one. The node runner narrows the same way: a run is
/// writing only when its mode says so and it names the repository, base and check a writing run needs.
pub fn writing(input: &RunInput) -> Option<Writing<'_>> {
    if input.mode != RunMode::Write {
        return None;
    }
    Some(Writing { input, repo: input.repo.as_deref()?, base: input.base.as_deref()?, check: input.check.as_ref()? })
}

/// The directory a read-only run's throwaway worktree is made in, by the name `workplace` gives it.
fn is_throwaway(path: &str) -> bool {
    path.rsplit('/').next().is_some_and(|name| name.starts_with("model-gateway-worktree-"))
}

/// One watched worktree: where it is, and what `git status --porcelain` said before the delegate ran.
pub struct WatchedWorktree {
    pub path: String,
    pub before: String,
}

/// One stage of a staged check that ran.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StageReport {
    pub name: String,
    pub command: String,
    pub exit_code: i32,
    /// The file this stage's own output (stdout, then stderr) was written to.
    pub output_path: String,
}

impl StageReport {
    fn to_json(&self) -> Value {
        json::object(vec![
            ("name", Value::str(&self.name)),
            ("command", Value::str(&self.command)),
            ("exit_code", Value::Num(f64::from(self.exit_code))),
            ("output_path", Value::str(&self.output_path)),
        ])
    }
}

/// One check's outcome. For a staged check, `command` is the stages' commands joined with ` && `, `exit_code` is
/// the exit code of the stage that failed (0 when every stage passed), and `output_path` is that stage's output
/// (the last stage's when all passed); `stages` lists every stage that ran, in order, and the stages after the
/// first failure are not run and not listed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckReport {
    pub command: String,
    pub exit_code: i32,
    /// The file the check's output (stdout, then stderr) was written to.
    pub output_path: String,
    /// The stages that ran; `None` for a check that is one command string.
    pub stages: Option<Vec<StageReport>>,
    /// The name of the stage that failed; `None` for a string check and for a staged one that passed.
    pub failed_stage: Option<String>,
}

impl CheckReport {
    fn to_json(&self) -> Value {
        let mut members = vec![
            ("command", Value::str(&self.command)),
            ("exit_code", Value::Num(self.exit_code as f64)),
            ("output_path", Value::str(&self.output_path)),
        ];
        if let Some(stages) = &self.stages {
            members.push(("stages", Value::Arr(stages.iter().map(StageReport::to_json).collect())));
        }
        if let Some(name) = &self.failed_stage {
            members.push(("failed_stage", Value::str(name)));
        }
        json::object(members)
    }
}

/// What a writing run adds to its result: the worktree it worked in, what is staged there, and how the check
/// went. The members are written in the order the node runner's result literal spreads them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WriteReport {
    pub branch: String,
    pub worktree: String,
    /// The other checkout of the repository whose changes beside the run made it fail.
    pub foreign_worktree: Option<String>,
    /// The check the gateway ran after the delegate; absent when the delegate did not finish, so none was run.
    pub check: Option<CheckReport>,
    /// The files the delegate's work staged, before the check ran; none for a run whose delegate did not
    /// finish, and `None` (a JSON `null`) when git could not list them.
    pub staged_files: Option<Vec<String>>,
    /// What git or the file system said when the gateway could not stage the worktree or keep the check's output.
    pub worktree_error: Option<String>,
    /// What the run's `expect` asked and the staged work did not do, naming each glob it missed; absent when the
    /// run was given no `expect` or met all of it.
    pub brief_unmet: Option<String>,
    /// The repository's brief the prompt started with; absent when the worktree keeps none.
    pub brief: Option<BriefReport>,
    /// Why a brief the worktree keeps was not used (a link, a file outside the worktree, one that cannot be read);
    /// absent when every brief it keeps was used or there is none.
    pub brief_error: Option<String>,
    /// How the delegate's own runs of the inner check went; absent when the run had none.
    pub inner_check: Option<crate::inner_check::InnerCheckReport>,
}

impl WriteReport {
    /// The report's members, in the order the node runner writes them: `branch`, `worktree`, then the
    /// `foreign_worktree` of a run a checkout beside it failed, the `check`, the `staged_files` and the
    /// `worktree_error`. A foreign change and a check never come together, so one order serves both.
    pub fn members(&self) -> Vec<(&'static str, Value)> {
        let mut members = vec![("branch", Value::str(&self.branch)), ("worktree", Value::str(&self.worktree))];
        if let Some(foreign) = &self.foreign_worktree {
            members.push(("foreign_worktree", Value::str(foreign)));
        }
        if let Some(check) = &self.check {
            members.push(("check", check.to_json()));
        }
        let staged = match &self.staged_files {
            Some(files) => Value::Arr(files.iter().map(|file| Value::str(file)).collect()),
            None => Value::Null,
        };
        members.push(("staged_files", staged));
        if let Some(error) = &self.worktree_error {
            members.push(("worktree_error", Value::str(error)));
        }
        if let Some(unmet) = &self.brief_unmet {
            members.push(("brief_unmet", Value::str(unmet)));
        }
        if let Some(brief) = &self.brief {
            members.push(("brief", brief.to_json()));
        }
        if let Some(error) = &self.brief_error {
            members.push(("brief_error", Value::str(error)));
        }
        if let Some(inner) = &self.inner_check {
            members.push(("inner_check", inner.to_json()));
        }
        members
    }
}

/// What a writing run's worktree came to: the reason the run carries, and the report beside it.
pub struct FinishedWrite {
    pub reason: Option<String>,
    pub report: WriteReport,
}

/// What a Codex writing run gets beyond the prompt: the git directories its sandbox may write, and the rule
/// that it commits its own change. Every other run gets neither.
#[derive(Default)]
pub struct CodexWorker {
    pub git_writable: Option<Vec<String>>,
    pub worker: Option<Worker>,
}

/// What staging a worktree came to: the files it staged (`None` when git could not list them), and the reason
/// and words of a git that could not stage or list.
pub(crate) struct Staged {
    pub(crate) files: Option<Vec<String>>,
    pub(crate) reason: Option<String>,
    pub(crate) error: Option<String>,
}

/// What is left of a check's time when its next command starts.
enum CheckTime {
    Left(u64),
    GrantSpent,
    LimitSpent,
}

/// What one check came to: its report, and what the file system said when the output could not be kept.
struct CheckOutcome {
    report: CheckReport,
    output_error: Option<String>,
    /// A staged check whose grant lapsed before its last stage could start.
    expired: bool,
}

impl RunCommand<'_> {
    /// Every worktree of the repository but nothing of the run's own: where each stands before the delegate
    /// runs, so the run can hold every other checkout of the repository to the state the delegate found it in.
    /// Worktrees the gateway itself keeps for its runs — everything under the state directory's `worktrees`, and
    /// under the repository's common directory's `model-gateway/worktrees`, where older gateways made them — and
    /// the throwaway worktrees of its read-only runs (`model-gateway-worktree-*`) are not watched: they are this
    /// gateway's own workplaces, which come and go while other runs work, and whose changes are its own work and
    /// never a change beside the run.
    pub(crate) fn watch_others(&self, repo: &str) -> Result<Vec<WatchedWorktree>, GatewayError> {
        let worktrees = self
            .runtime
            .git
            .list_worktrees(repo)
            .map_err(|message| GatewayError::new("worktree-failed", format!("{repo}: cannot list the worktrees to watch: {message}")))?;
        let common = self.common_dir(repo)?;
        let kept = [locations::worktrees_dir(&self.runtime.env)?, join(&[&common, "model-gateway", "worktrees"])];
        let mut watched = Vec::new();
        for path in worktrees {
            if kept.iter().any(|dir| path == *dir || path.starts_with(&format!("{dir}/"))) || is_throwaway(&path) {
                continue;
            }
            // Pinned now, before the delegate runs, from the repository's own registry of worktrees: the status read
            // after it uses this record, never the checkout's `.git`.
            self.runtime
                .git
                .seal(repo, &path)
                .map_err(|message| GatewayError::new("worktree-failed", format!("{repo}: cannot record the git directory of {path}: {message}")))?;
            let before = self
                .runtime
                .git
                .status(&path)
                .map_err(|message| GatewayError::new("worktree-failed", format!("{repo}: cannot read the status of {path}: {message}")))?;
            watched.push(WatchedWorktree { path, before });
        }
        Ok(watched)
    }

    /// A writing run's worktree: created off the caller's base, in the state directory's `worktrees`, on a
    /// branch of its own named after the run. It is made outside the repository's git directory: a client such
    /// as Claude Code refuses to edit any file under a `.git` directory, so a worktree there could not be written. It is entered in the kept list at once, so whatever the run comes
    /// to, the workflow's end can remove it; the run itself never does. A list that cannot take it leaves the
    /// worktree nobody would remove, so it and its branch are removed again, and the list's error is the run's.
    pub(crate) fn write_workplace(&self, write: &Writing, root: &str, id: &str, at: i64) -> Result<Workplace, GatewayError> {
        let dir = join(&[&locations::worktrees_dir(&self.runtime.env)?, id]);
        let branch = format!("gateway/{id}");
        if let Err(message) = self.runtime.git.create_worktree(root, &dir, &branch, write.base) {
            self.runtime.files.remove(&dir).map_err(GatewayError::from_fs)?;
            // A git too old to pin a worktree is refused under its own code, before anything runs.
            let code = if message.starts_with("git-too-old") { "git-too-old" } else { "worktree-failed" };
            return Err(GatewayError::new(code, format!("{root}: cannot create a worktree off {}: {message}", write.base)));
        }
        let entry = json::object(vec![
            ("at", Value::Str(to_iso(at))),
            ("branch", Value::str(&branch)),
            ("path", Value::str(&dir)),
            ("repo", Value::str(root)),
            ("run_id", Value::str(id)),
            ("workflow", Value::str(&write.input.workflow)),
        ]);
        if let Err(error) = (KeptStore { runtime: self.runtime }).add(&entry) {
            let _ = self.runtime.git.remove_worktree(root, &dir);
            let _ = self.runtime.git.delete_branch(root, &branch);
            return Err(error);
        }
        Ok(Workplace { dir, worktree_of: None, throwaway: false, branch: Some(branch) })
    }

    /// What a Codex writing run gets beyond the prompt: the git directories its sandbox may write, so it can
    /// commit in the worktree. Every other run gets neither, and its prompt carries the rule it always did.
    pub(crate) fn codex_worker(&self, run: &Delegated) -> CodexWorker {
        let input = run.input;
        let Some(write) = writing(input) else {
            return CodexWorker::default();
        };
        if !is_codex(input) {
            return CodexWorker::default();
        }
        let Some(git_writable) = self.codex_git_writable(run.work_dir, run.repo.unwrap_or(write.repo)) else {
            return CodexWorker::default();
        };
        CodexWorker { git_writable: Some(git_writable), worker: Some(Worker) }
    }

    /// The git directories a Codex writing run may write, so it can commit on its own branch: the worktree's own
    /// git directory (which the gateway never reads, it runs against its own copy), the repository's shared
    /// objects, and the refs and logs of the `gateway` branches, where its own branch is. Never the owner's refs
    /// (`refs/heads/main`, tags), `packed-refs`, `info`, or the common directory itself, so `.git/hooks` and
    /// `.git/config` stay read-only and the owner's branches cannot be moved. `None` when git cannot say where
    /// they are: the run then goes on as it did before, and the gateway stages whatever the delegate left
    /// uncommitted.
    fn codex_git_writable(&self, work_dir: &str, repo: &str) -> Option<Vec<String>> {
        let git_dir = self.runtime.git.git_dir(work_dir).ok()?;
        let common = self.common_dir(repo).ok()?;
        if git_dir == common {
            return None;
        }
        let mut dirs = vec![git_dir, join(&[&common, "objects"]), join(&[&common, "refs", "heads", "gateway"])];
        // Only a reflog directory that exists is named: a grant of a path that is not there is no grant.
        let logs = join(&[&common, "logs", "refs", "heads", "gateway"]);
        if self.runtime.files.exists(&logs).unwrap_or(false) {
            dirs.push(logs);
        }
        Some(dirs)
    }

    /// The brief a writing run's prompt carries, cut at the limit: the worktree's `delegate-brief.md`, for every
    /// client, except that a Codex run which finds a `codex-brief.md` carries that one. `Ok(None)` for a read-only
    /// run, and when the worktree keeps none (a directory of that name counts as none). A brief that is there and
    /// cannot be used (a link, a file that is not a regular one, one that leaves the worktree, one that cannot be
    /// read) is an `Err` naming the file and why, the result says so, and the next candidate is tried first.
    pub(crate) fn write_brief(&self, run: &Delegated) -> (Option<Brief>, Vec<String>) {
        if run.input.mode != RunMode::Write {
            return (None, Vec::new());
        }
        let codex = is_codex(run.input).then_some(CODEX_BRIEF_FILE);
        let mut problems = Vec::new();
        for file in codex.into_iter().chain([DELEGATE_BRIEF_FILE]) {
            match self.read_brief(run.work_dir, file) {
                Ok(Some(brief)) => return (Some(brief), problems),
                Ok(None) => {}
                Err(problem) => problems.push(problem),
            }
        }
        (None, problems)
    }

    /// The repository's brief is repository data, and it is committed: a link it holds could name a file of the
    /// machine (a key, the gateway's ledger) that the gateway, which runs outside every sandbox, would read and send
    /// to a provider. So only a regular file whose real path is inside the worktree is read, and no more of it than
    /// the limit allows is ever taken from the disk.
    fn read_brief(&self, work_dir: &str, file: &'static str) -> Result<Option<Brief>, String> {
        use crate::ports::FileKind;
        let files = self.runtime.files.as_ref();
        let path = join(&[work_dir, file]);
        let refused = |why: String| format!("{file}: {why}; it was not read");
        match files.kind(&path).map_err(|error| refused(error.message))? {
            FileKind::Missing | FileKind::Dir => return Ok(None),
            FileKind::File => {}
            FileKind::Symlink => return Err(refused("it is a symbolic link".to_string())),
            FileKind::Other => return Err(refused("it is not a regular file".to_string())),
        }
        let real = files.real_path(&path).map_err(|error| refused(error.message))?;
        let inside = files.real_path(work_dir).map_err(|error| refused(error.message))?;
        if !real.starts_with(&format!("{}/", inside.trim_end_matches('/'))) {
            return Err(refused(format!("it resolves to {real}, outside the worktree")));
        }
        // A character is at most four bytes, so this many bytes always hold the limit's characters.
        let (text, cut) = files.read_prefix(&real, (BRIEF_MAX_CHARS as u64) * 4).map_err(|error| refused(error.message))?;
        if text.trim().is_empty() {
            return Ok(None);
        }
        let chars = BRIEF_MAX_CHARS as usize;
        let kept: String = text.chars().take(chars).collect();
        let truncated = cut || kept.len() != text.len();
        Ok(Some(Brief { file, text: kept, truncated }))
    }

    /// What happens to a writing run's worktree once the delegate has ended. A delegate that finished has its
    /// work staged first, and listed, and only then gets the caller's check run in the worktree: whatever the
    /// check writes (coverage, a build, a rewritten lockfile) is not the delegate's diff, and stays an unstaged
    /// change in the worktree. A delegate that did not finish (a timeout, an exit code, output that cannot be
    /// read) leaves its worktree unstaged, with no check run. A delegate that did finish but staged nothing gets no
    /// check either: it did nothing, and a check that passes on the untouched base would report a pass for it, so the
    /// run fails with `no-changes`. A caller that wants an empty diff accepted says `allow_no_changes`. The gateway
    /// never commits, merges or pushes: the worktree and its branch are the caller's to take.
    ///
    /// A worktree of the repository the run watches is held to the state its snapshot holds: one a delegate
    /// changed, or one that cannot be read when the run ends, makes the run fail with `foreign-worktree-change`,
    /// and the name of the worktree goes out beside the result. A change of another checkout is checked before
    /// the delegate's own failure: whatever went wrong inside the run, a checkout of the repository beside it
    /// changed, and that is what the result says first.
    pub(crate) fn finish_write(&self, run: &Delegated, write: &Writing, delegate_reason: Option<&str>, round: Option<usize>, budget_end_ms: Option<i64>, confine: bool) -> FinishedWrite {
        let branch = run.branch.unwrap_or_default().to_string();
        let worktree = run.work_dir.to_string();
        // A provider's refusal (a 429, a 5xx) is what the run failed of, whatever else changed beside it.
        let provider_error = matches!(delegate_reason, Some("rate-limited" | "model-unavailable"));
        let foreign = if provider_error { None } else { self.foreign_change(&run.watched) };
        let staged = if delegate_reason.is_none() { Some(self.stage(run.work_dir, write.base)) } else { None };
        if let Some(foreign) = foreign {
            return FinishedWrite {
                reason: Some("foreign-worktree-change".to_string()),
                report: WriteReport {
                    branch,
                    worktree,
                    foreign_worktree: Some(foreign.path.clone()),
                    check: None,
                    staged_files: staged.as_ref().map_or(Some(Vec::new()), |staged| staged.files.clone()),
                    worktree_error: staged.and_then(|staged| staged.error),
                    brief_unmet: None,
                    brief: None,
                brief_error: None,
                inner_check: None,
                },
            };
        }
        let Some(staged) = staged else {
            return FinishedWrite {
                reason: delegate_reason.map(str::to_string),
                report: WriteReport { branch, worktree, foreign_worktree: None, check: None, staged_files: Some(Vec::new()), worktree_error: None, brief_unmet: None, brief: None, brief_error: None, inner_check: None },
            };
        };
        if staged.reason.as_deref() == Some(WORKTREE_GIT_TAMPERED) {
            // The check would run in a worktree whose git is not the gateway's: it is not started.
            return FinishedWrite {
                reason: staged.reason,
                report: WriteReport { branch, worktree, foreign_worktree: None, check: None, staged_files: staged.files, worktree_error: staged.error, brief_unmet: None, brief: None, brief_error: None, inner_check: None },
            };
        }
        // A delegate that ended without changing a file did nothing: the check would pass on the untouched base and
        // report a pass for it. It is not run, and the run fails, unless the caller allows an empty diff.
        let untouched = staged.reason.is_none() && staged.files.as_ref().is_some_and(|files| files.is_empty());
        if untouched && !write.input.allow_no_changes.unwrap_or(false) {
            return FinishedWrite {
                reason: Some(NO_CHANGES.to_string()),
                report: WriteReport { branch, worktree, foreign_worktree: None, check: None, staged_files: Some(Vec::new()), worktree_error: None, brief_unmet: None, brief: None, brief_error: None, inner_check: None },
            };
        }
        // The caller's `expect` is what the delegate's own word cannot settle: a path the change had to touch, and a
        // path it must not add, are compared with the worktree as staged, before the caller's check (which would only
        // judge a change the caller already knows to be the wrong one). A staging that failed has no listing to
        // compare, and the run fails of that failure instead.
        if let (Some(expect), None, Some(files)) = (write.input.expect.as_ref(), staged.reason.as_ref(), staged.files.as_ref()) {
            let added = if expect.not_added.is_empty() {
                Vec::new()
            } else {
                match self.runtime.git.added_files(run.work_dir, write.base) {
                    Ok(added) => added,
                    // What the delegate added could not be listed, as a listing of what it staged could not be: the
                    // run is a failed one of the gateway's own, and no check judges a change it cannot see whole.
                    Err(message) => {
                        return FinishedWrite {
                            reason: Some("stage-list-failed".to_string()),
                            report: WriteReport {
                                branch,
                                worktree,
                                foreign_worktree: None,
                                check: None,
                                staged_files: Some(files.clone()),
                                worktree_error: Some(message),
                                brief_unmet: None,
                                brief: None,
                                brief_error: None,
                                inner_check: None,
                            },
                        }
                    }
                }
            };
            if let Some(unmet) = crate::expect::unmet(expect, files, &added) {
                return FinishedWrite {
                    reason: Some(BRIEF_UNMET.to_string()),
                    report: WriteReport {
                        branch,
                        worktree,
                        foreign_worktree: None,
                        check: None,
                        staged_files: Some(files.clone()),
                        worktree_error: None,
                        brief_unmet: Some(unmet),
                        brief: None,
                        brief_error: None,
                        inner_check: None,
                    },
                };
            }
        }
        let Some(check) = self.run_check(run, write, round, budget_end_ms, confine) else {
            return FinishedWrite {
                reason: Some("grant-expired".to_string()),
                report: WriteReport {
                    branch,
                    worktree,
                    foreign_worktree: None,
                    check: None,
                    staged_files: staged.files,
                    worktree_error: staged.error,
                    brief_unmet: None,
                    brief: None,
                brief_error: None,
                inner_check: None,
                },
            };
        };
        let failure = staged.error.clone().or_else(|| check.output_error.clone());
        // One precedence for every way a check can end for want of grant: a check that the grant cut short (before
        // it started, or between two stages) is `grant-expired`, whatever else went wrong beside it; what else went
        // wrong (git cannot stage, an output cannot be kept) is still in `worktree_error`.
        let reason = if check.expired {
            Some("grant-expired".to_string())
        } else {
            staged.reason.clone().or_else(|| match (&check.output_error, check.report.exit_code) {
                (Some(_), _) => Some("check-output-failed".to_string()),
                (None, 0) => None,
                (None, _) => Some("check-failed".to_string()),
            })
        };
        FinishedWrite {
            reason,
            report: WriteReport {
                branch,
                worktree,
                foreign_worktree: None,
                check: Some(check.report),
                staged_files: staged.files,
                worktree_error: failure,
                brief_unmet: None,
                brief: None,
                brief_error: None,
                inner_check: None,
            },
        }
    }

    /// Stages everything in the worktree and lists what that staged: the delegate's diff, taken before the check
    /// can add to it. The listing is taken against the run's base, so a change the delegate committed itself on
    /// the worktree's branch is listed too. A git that cannot stage leaves nothing staged; one that cannot list
    /// leaves the worktree staged but unlisted, which the result says with `null` rather than an empty list that
    /// would read as a delegate that changed nothing.
    pub(crate) fn stage(&self, work_dir: &str, base: &str) -> Staged {
        // A worktree whose git the delegate changed, or that the gateway holds no record of, is not staged: git is
        // not run in it, and the run is never retried. A tamper met by the git calls themselves is the same.
        let failed = |message: String, reason: &str, files: Option<Vec<String>>| {
            let reason = if message.contains(WORKTREE_GIT_TAMPERED) { WORKTREE_GIT_TAMPERED } else { reason };
            Staged { files, reason: Some(reason.to_string()), error: Some(message) }
        };
        if let Err(message) = self.runtime.git.verify_worktree(work_dir) {
            return Staged { files: Some(Vec::new()), reason: Some(WORKTREE_GIT_TAMPERED.to_string()), error: Some(message) };
        }
        if let Err(message) = self.runtime.git.stage_all(work_dir) {
            return failed(message, "stage-failed", Some(Vec::new()));
        }
        let listed = self.runtime.git.staged_files(work_dir, Some(base));
        // Checked again after the last git call, so a change made while git ran is not taken for a result.
        if let Err(message) = self.runtime.git.verify_worktree(work_dir) {
            return Staged { files: Some(Vec::new()), reason: Some(WORKTREE_GIT_TAMPERED.to_string()), error: Some(message) };
        }
        match listed {
            Ok(files) => Staged { files: Some(files), reason: None, error: None },
            Err(message) => failed(message, "stage-list-failed", None),
        }
    }

    /// The watched worktree that is no longer as it was found: its listing changed, or it cannot be read any
    /// more. The delegate has run by now, so this never fails; a worktree that went away counts as changed.
    fn foreign_change<'a>(&self, watched: &'a [WatchedWorktree]) -> Option<&'a WatchedWorktree> {
        watched.iter().find(|one| self.runtime.git.status(&one.path).map_or(true, |now| now != one.before))
    }

    /// The caller's check, `sh -c <command>` in the worktree. The check has one budget in all: `time_limit_s` from
    /// the moment it starts (a repairing run's total budget can cut it shorter, `budget_end_ms`), and for a run
    /// under a grant what is left of its grant and workflow. Each stage gets the time left of that one budget,
    /// at least a second while the grant has any, so a staged check can never take more than `time_limit_s`
    /// together. A stage that has no budget left when its turn comes does not start: it is reported as failed
    /// with exit code 124 and the reason as its output, so a check never passes for want of time. With no grant
    /// left before the first command the check is not started and this gives `None`. The check carries the
    /// delegation mark, like the delegate, so test code the delegate wrote cannot write a grant or delegate on.
    /// Its output is kept in the run directory, and a check whose output cannot be kept still reports its exit
    /// code; a check that cannot start has exit code 127 and the reason as its output.
    ///
    /// A staged check runs its stages in order and stops at the first that fails; each stage is held to the
    /// time left of the one deadline the whole check shares (`time_limit_s` from when the check starts; a repairing run's total budget, `budget_end_ms`, can cut it shorter), and keeps its own output in `check-output-<name>.txt`. `check-output.txt` is
    /// the output of the stage that failed (the last stage's when all passed). A grant that lapses between
    /// two stages ends the check there, as `expired`.
    ///
    /// A repairing run tags each round (`round`): the stage files and a copy of the check's output are kept per
    /// round (`check-output-r<n>-<stage>.txt`, `check-output-r<n>.txt`), while `check-output.txt` is always the
    /// latest round's.
    fn run_check(&self, run: &Delegated, write: &Writing, round: Option<usize>, budget_end_ms: Option<i64>, confine: bool) -> Option<CheckOutcome> {
        let single;
        let (stages, staged): (&[CheckStage], bool) = match write.check {
            Check::Command(command) => {
                single = [CheckStage { name: String::new(), command: command.clone() }];
                (&single, false)
            }
            Check::Stages(stages) => (stages, true),
        };
        let mut ran: Vec<StageReport> = Vec::new();
        let mut output_error = None;
        let mut last = (0, String::new());
        let mut expired = false;
        let main_path = join(&[run.run_dir, "check-output.txt"]);
        let started_ms = self.runtime.clock.now_ms();
        for (index, stage) in stages.iter().enumerate() {
            let result = match self.check_time_left(run, write, started_ms, budget_end_ms) {
                CheckTime::Left(timeout_ms) => self.run_stage(run, &stage.command, timeout_ms, confine),
                CheckTime::GrantSpent if index == 0 => return None,
                CheckTime::GrantSpent => {
                    expired = true;
                    break;
                }
                // The check's own time is spent: the stage is not started and fails as a timeout does.
                CheckTime::LimitSpent => ProcessResult {
                    stdout: String::new(),
                    stderr: "the check's time limit was spent before this stage started\n".to_string(),
                    exit_code: 124,
                    timed_out: true,
                },
            };
            let output = format!("{}{}", result.stdout, result.stderr);
            let prefix = round.map_or_else(|| "check-output".to_string(), |round| format!("check-output-r{round}"));
            let path = if staged { join(&[run.run_dir, &format!("{prefix}-{}.txt", stage.name)]) } else { main_path.clone() };
            if let Err(error) = self.runtime.files.write_text(&path, &output) {
                output_error.get_or_insert(error.message);
            }
            ran.push(StageReport { name: stage.name.clone(), command: stage.command.clone(), exit_code: result.exit_code, output_path: path });
            last = (result.exit_code, output);
            if result.exit_code != 0 {
                break;
            }
        }
        // `check-output.txt` is the file a retry reads: a failure to keep it is the failure the result names.
        if staged {
            if let Err(error) = self.runtime.files.write_text(&main_path, &last.1) {
                output_error = Some(error.message);
            }
        }
        if let Some(round) = round {
            if let Err(error) = self.runtime.files.write_text(&join(&[run.run_dir, &format!("check-output-r{round}.txt")]), &last.1) {
                output_error.get_or_insert(error.message);
            }
        }
        let failed = ran.iter().find(|stage| stage.exit_code != 0);
        let report = CheckReport {
            // The commands that ran, and a stage refused for want of time (exit 124), which is reported as the one that failed.
            command: ran.iter().map(|stage| stage.command.as_str()).collect::<Vec<_>>().join(" && "),
            exit_code: failed.map_or(0, |stage| stage.exit_code),
            output_path: main_path,
            failed_stage: failed.filter(|_| staged).map(|stage| stage.name.clone()),
            stages: staged.then_some(ran),
        };
        Some(CheckOutcome { report, output_error, expired })
    }

    /// The time the next check command may take: what is left of the run's limit for the whole check since it
    /// started at `started_ms`, held to the time left on its grant and workflow, at least a second.
    fn check_time_left(&self, run: &Delegated, write: &Writing, started_ms: i64, budget_end_ms: Option<i64>) -> CheckTime {
        let now_ms = self.runtime.clock.now_ms();
        let mut timeout_ms = write.input.time_limit_s * 1000.0 - (now_ms - started_ms) as f64;
        if let Some(end) = budget_end_ms {
            timeout_ms = timeout_ms.min((end - now_ms) as f64);
        }
        if let Some(ends_at) = run.ends_at_ms {
            let left_ms = (ends_at - now_ms) as f64;
            if left_ms <= 0.0 {
                return CheckTime::GrantSpent;
            }
            timeout_ms = timeout_ms.min(left_ms.max(1000.0));
        }
        if timeout_ms < 1.0 {
            return CheckTime::LimitSpent;
        }
        CheckTime::Left(timeout_ms as u64)
    }

    /// One check command in the worktree; a command that cannot start has exit code 127 and the reason as its output.
    /// `confine` is whether the check's output goes back to a model (a repair round or a ladder step): then it runs
    /// through `agent-launcher confine` with the inner check's grants. A run with neither (the final gate, whose
    /// output only the caller reads) runs it plain.
    fn run_stage(&self, run: &Delegated, command: &str, timeout_ms: u64, confine: bool) -> ProcessResult {
        let temp = crate::run_command::temp_root(&self.runtime.env);
        let check = CheckRun {
            files: self.runtime.files.as_ref(),
            process: self.runtime.process.as_ref(),
            env: &self.runtime.env,
            temp: &temp,
            command,
            work_dir: run.work_dir,
            timeout_ms,
            confine,
        };
        confined_check(&check).unwrap_or_else(|error| ProcessResult { stdout: String::new(), stderr: error.message, exit_code: 127, timed_out: false })
    }
}
