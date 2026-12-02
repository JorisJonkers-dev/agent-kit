## Writing runs

`"mode": "write"` hands a code change to a client model. It takes `repo`,
`base` (a ref) and `check` (a command string, or a list of stages, below)
besides the usual input; a run
without `repo` is `write-needs-repository`, and one without `base` or `check`
is `invalid-input`. `base` and `check` on a read-only run are `invalid-input`
too. The data policy is the same as for any run that reads a repository: the
entry must allow the model's family and `code`.

```sh
model-gateway run --json '{"workflow":"spec-293","client":"claude","model":"claude-sonnet-5-5","mode":"write","prompt":"Add the --verbose flag","repo":"/path/to/repo","base":"main","check":"npm test"}'
```

1. The gateway creates a worktree off `base` at
   `<state dir>/worktrees/<run_id>` (`$XDG_STATE_HOME/agent-kit/model-gateway`,
   else `~/.local/state/agent-kit/model-gateway`), on a new branch
   `gateway/<run_id>` (`git worktree add -b`). Whatever the model's read-only
   proof, a writing run works there and never in the repository itself. The
   worktree is kept outside the repository's `.git` directory because Claude
   Code refuses to edit any file under a `.git` directory. Worktrees older
   gateways made under `<git common dir>/model-gateway/worktrees` stay in the
   kept list and are removed the same way.
2. The delegate runs in the worktree with write permission: Vibe through the
   `delegate-write` agent (`read_file`, `grep`, `write_file` and `edit`, no
   shell, nothing outside the worktree, no subagents; setup installs it beside
   `delegate-readonly`), Claude Code with `--permission-mode acceptEdits` (and
   `--allowedTools Read,Grep,Glob,Edit,Write`), Antigravity with `--mode
   accept-edits`, OpenCode with its edit tools and no shell, Codex with `-s
   workspace-write`. The prompt adds "Edit only
   files inside the working directory. Do not commit." A Codex writing run
   differs: see "Codex worktree workers" below.
3. When the delegate has finished, the gateway stages everything in the
   worktree with `git add -A` and lists what that staged, and only then runs
   `check` there with `sh -c` (held to `time_limit_s`; its output, stdout then
   stderr, goes to `check-output.txt`; a check that cannot start has exit code
   127). It never stages again, so whatever the check writes (coverage, a
   build, a rewritten lockfile) is not part of the delegate's diff and stays an
   unstaged change in the worktree. The gateway never commits, merges or
   pushes itself (a Codex worker may commit inside its worktree, above): the
   worktree and the branch are the caller's to take.

**Repair loop.** A writing run takes `repair`, off unless it is given:

```json
"repair": {"max_rounds": 2, "on": ["check-failed", "transient"]}
```

`max_rounds` (a whole number above 0, held to `settings.repair.max_rounds_cap`
in `defaults.json`, 5 shipped; the result's `repair.max_rounds` is what the run
got and `repair.capped` says the cap held it) is how many rounds may follow the
first launch. `on` names what calls for one and defaults to both:

- `check-failed`: the delegate finished and the check failed. The gateway has
  staged the diff; it then continues the **same client session** with the
  failing stage's error lines (the tail of that stage's output filtered to the
  lines that carry errors, each with the lines that continue it) and the
  staged files, and asks for a fix, and runs the check again.
- `transient`: the provider dropped the run (a 5xx such as 502, 503, 504 or
  529, a reset, closed or refused connection, or an `exit-<n>` whose stderr or
  error says so). It waits `settings.repair.backoff_s` seconds, doubled for each
  further dropped round up to `backoff_max_s`, and continues the session,
  telling the model it continues an interrupted turn. A timeout, a cancel, a
  rate limit, a refused credential and a change beside the run are never
  repaired.

Which clients resume: **Claude Code** (`--resume <session_id>`), **Codex**
(`exec resume <thread_id>`) and **OpenCode** (`--session <id>`), when the
client's output named a session (Claude Code names it on its first event, so a
dropped run has one). **Vibe, Antigravity and Hermes** cannot, and neither can
a run whose output named no session: the round is a **new session on the same
worktree**, whose prompt holds the task, the errors (or the interruption) and
the staged diff so far (cut at 30,000 characters). A client that is asked for a
session it does not have (`No conversation found`) goes on the same way, in
the same round, and the round says `resume_refused`. Every resume, either way,
is a `repair.resume` event of the run's log (`round`, `reason`, `via`,
`session_id`, `waited_s`). A repair is one run: one run id, one ledger line
that sums every round's cost, and a result whose `tokens` and `cost_usd` do too.

The result adds `repair`: `{"max_rounds","rounds":[...],"capped","stopped"}`.
Each round is `{"round","reason","via","session_id","waited_s","check_exit_code",
"failed_stage","check_output_path","cost_usd","delegate_reason","resume_refused"}`:
`reason` is `initial`, `check-failed` or `transient` (what made the round
happen), `via` is `initial`, `resumed` or `new-session`, and `check_exit_code`
is `null` for a round whose delegate failed so that no check ran. `stopped` is
`max-rounds`, `price-limit` or `grant-expired` when the gates still failed and
no round was left or the run's price or grant would be overrun. The run's
`status` is `ok` only when the last round's check passed. Each round keeps its
own files in the run directory: `prompt-repair-<n>.md`, `output-round-<n>.json`,
`stderr-round-<n>.txt` and `check-output-r<n>.txt` (stage files
`check-output-r<n>-<stage>.txt`), while `output.json`, `stderr.txt` and
`check-output.txt` are the last round's. A later round is held to the price the
first round left: a run whose rounds have spent `max_price_usd` stops.

Resuming needs the client's session to still exist, and a launch's home (and on
the sbx backend its sandbox) is new every round. So the gateway **keeps the run
home between rounds**: when a round ends it keeps the client's session files
in the run directory (`kept-home/`, never in the worktree), and copies them
into the next round's fresh home before the client starts, a new sandbox
included. Kept are Claude Code's `~/.claude/projects` (copied out of the
sandbox before it is removed and back in after the next is made), Codex's
`sessions`, OpenCode's data directory and Vibe's session log. Credentials
(`.credentials.json`, `auth.json`, anything named a token, a key or a secret)
are never kept: they come from the normal launch path every round. The kept
state is deleted when the run ends, whatever it came to; only a run that can
go on after a round (a repair) keeps any. The repair prompt of a resumed round
still names the errors and the staged files, so a round that starts without
the earlier context is still told what to fix.

**Codex worktree workers.** A Codex writing run in a worktree can commit. The
worktree's own git directory lies outside the Codex sandbox, so the gateway
adds it with `--add-dir`, together with the repository's `objects`, `refs` and
`logs` directories (never the common directory itself, so `hooks` and `config`
stay read-only). The prompt then tells the worker to commit on its branch with a
Conventional Commits message and never push, and starts with the repository's
own brief when the worktree holds a `codex-brief.md` at its root (cut at 20000
characters). `staged_files` lists everything changed since `base`, committed or
not. When the git directory cannot be resolved the run falls back to the old
behaviour: nothing is committed and the gateway stages what is left.

**Staged checks.** `check` may also be a list of stages, run in order and
stopped at the first that fails, so a one-minute compile stage can fail the run
before a ten-minute test stage starts:

```json
"check": [{"name": "compile", "command": "cargo check --workspace"},
          {"name": "test",    "command": "cargo test --workspace"}]
```

A stage's `name` is letters, digits, `-`, `_` or `.` (not starting with `.`),
unique in the list; its `command` runs exactly like a string `check`, held to
the time `time_limit_s` and the grant leave when that stage starts. A malformed
list is `invalid-input`. Each stage keeps its own output in the run directory
as `check-output-<name>.txt`; a stage that never ran has no file. The check's
result then also has `stages`, one `{"name","command","exit_code","output_path"}`
per stage that ran (the stages after the first failure are not run and not
listed), and `failed_stage`, the name of the stage that failed (absent when all
passed). Its `exit_code` is the failing stage's (0 when every stage passed), its
`command` the stages' commands joined with ` && `, and `check-output.txt` /
`output_path` is the failing stage's output (the last stage's when all passed),
so what a retry reads of a failed check is the stage that failed. A string
`check` is unchanged and has neither `stages` nor `failed_stage`. A grant that
lapses between two stages ends the check there: `grant-expired`, with the stages
that ran.

The result is the read-only result and `worktree` (the path), `branch`,
`staged_files` (relative to the worktree) and `check`
`{"command","exit_code","output_path"}` (plus `stages` and `failed_stage` for a
staged check). `status` is `ok` only when the
delegate finished and the check exited 0; a failing check is `failed` with
`reason: "check-failed"`, and its worktree is kept and staged all the same. A
run whose delegate did not finish (`timeout`, `exit-<n>`, `parse-error`, ...)
leaves its worktree unstaged and kept, runs no check and has no `check` in its
result. If the gateway itself fails after the delegate ran (git cannot stage the
worktree, git cannot list what it staged, or the check's output cannot be
written), the run is `failed` with `reason: "stage-failed"`,
`"stage-list-failed"` or `"check-output-failed"`, the worktree and branch in
the result and git's or the file system's message in `worktree_error`. A run
whose staged files git could not list says so with `staged_files: null` rather
than an empty list, which would read as a delegate that changed nothing.

Every writing worktree is entered in `kept-worktrees.json` in the gateway's
state directory (`$XDG_STATE_HOME/agent-kit/model-gateway/`, else
`~/.local/state/...`), whatever the run came to, and stays until the workflow
that made it ends. `workflow end` ends it; `worktrees clean` then removes what
it kept:

```sh
model-gateway workflow end --json '{"name":"spec-293"}'
model-gateway worktrees clean --json '{"workflow":"spec-293"}'
model-gateway worktrees clean --json '{"all":true}'
```

It removes each kept worktree of that workflow (`git worktree remove --force`)
and its branch, and prints `{"status":"ok","removed":[...],"failed":[...],"branch_kept":[...]}`;
a worktree it cannot remove stays on the list with the reason, for the next
call. Once the worktree is removed the entry is gone, and a branch git would not
delete (checked out elsewhere, or already gone) is named in `branch_kept` with
git's message.
Take what you want from a worktree (commit its staged diff on a branch of your
own) before the workflow ends: cleaning discards it.

