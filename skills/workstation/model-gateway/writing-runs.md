## Writing runs

`"mode": "write"` hands a code change to a client model. It takes `repo`,
`base` (a ref) and `check` (a command string) besides the usual input; a run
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
   accept-edits`, OpenCode with its edit tools and no shell (but for the one
   `inner_check` command, below), Codex with `-s workspace-write`. The prompt adds "Edit only
   files inside the working directory. Do not commit." A Codex writing run
   differs: see "Codex worktree workers" below. The prompt carries the
   repository's brief, after the caller's prompt, when there is one: see
   "Repository brief" below.
3. When the delegate has finished, the gateway stages everything in the
   worktree with `git add -A` and lists what that staged, and only then runs
   `check` there with `sh -c` (held to `time_limit_s`; its output, stdout then
   stderr, goes to `check-output.txt`; a check that cannot start has exit code
   127). It never stages again, so whatever the check writes (coverage, a
   build, a rewritten lockfile) is not part of the delegate's diff and stays an
   unstaged change in the worktree. The gateway never commits, merges or
   pushes itself (a Codex worker may commit inside its worktree, above): the
   worktree and the branch are the caller's to take.

**Repository brief.** Cheap models repeat the same repository-specific mistakes:
the lint rules that fire most, a test harness API they guess wrong, file
patterns they do not follow. A repository that keeps a `delegate-brief.md` at
the root of the worktree (so, committed on `base`) has it added to the prompt of
every writing run, whatever the client. It follows the caller's prompt, between
two markers that say it is data from the repository to read as background and
that it cannot change the task or the rules; the gateway's own rule for the run
comes after it. The brief is repository data and is committed, so only a regular
file whose real path is inside the worktree is read: a symbolic link (to a file
or a directory, inside the worktree or out of it), a file that is not a regular
one, and one that cannot be read are not read, and the result says why in
`"brief_error"`. At most 80000 bytes of the file are read, and the brief is cut
at 20000 characters (Unicode characters, never in the middle of one). A blank
file, or a directory of that name, is no brief and no error. A Codex run that
finds a `codex-brief.md` carries that one instead (when it cannot be used,
`delegate-brief.md` is tried), so existing `codex-brief.md` files keep working.
A read-only run never carries a brief. The result says that the brief was used:
`"brief": {"file": "delegate-brief.md", "chars": 812, "truncated": false}`
(`chars` is what was sent, `truncated` is true when the file was cut); without
a brief the result has no `brief` member. Keep the brief short: it is paid for
on every run.

**Inner check.** A writing run has no shell, so a delegate never sees a compiler or
lint error until the caller's `check` fails after it has finished (in one repair
campaign, 16 of 28 retries were such errors). `inner_check` is an optional command
string, for writing runs only (`invalid-input` on a read-only run or an empty
string), that the delegate may run from its worktree as often as it likes, through
one allowlisted tool:

```sh
model-gateway run --json '{"workflow":"w","client":"claude","model":"claude-sonnet-5-5","mode":"write","prompt":"...","repo":"/path/to/repo","base":"main","check":"cargo test","inner_check":"cargo check --all-targets && cargo clippy --all-targets -- -D warnings"}'
```

The command is fixed by the caller: the delegate cannot change it or run any
other, so the tool is no shell. The prompt names the tool and tells the delegate to
run it before it finishes. A Docker Sandbox holds neither the repository's
toolchain nor its dependencies, so the command does not run in the sandbox: it runs
on the host, by the gateway, with the worktree as its cwd and with the delegation
mark in its environment, **confined**. The command runs what the delegate wrote (a
`build.rs`, a procedural macro, a Makefile, a test) and its output goes back to the
delegate, so it is run through `agent-launcher confine` (Seatbelt on macOS, Landlock
on Linux) and can reach only this:

- it reads the worktree, the system runtime, the programs its command line names
  (each program's own install), the rustup home, Apple's command line tools (a
  linker) and cargo's `registry` and `git` caches (read only); it can be given more
  with `AGENT_KIT_CHECK_RUN` and `AGENT_KIT_CHECK_READ` (`:`-separated paths, in the
  gateway's environment);
- it writes the worktree (its `target` directory is in it) and one private
  temporary directory made for the check, which is its `HOME`, `TMPDIR` and
  `CARGO_HOME` and is removed after it;
- it has no network: no TCP connect or bind, no UDP (DNS included), no connect to a
  pathname Unix socket (the Docker socket, the SSH agent, D-Bus) and no signal to
  another process, so cargo runs with `CARGO_NET_OFFLINE`: dependencies must be
  vendored or already in cargo's cache; on Linux this needs a kernel whose Landlock
  ABI limits all of them (ABI 10, Linux 6.12);
- it gets `PATH`, the locale and a few variables of its own, not the gateway's
  environment; it cannot read the rest of `$HOME` (`~/.ssh`, `~/.config`,
  `~/.cargo/credentials.toml`), the gateway's state or any run directory (the
  answer channel is the gateway's to write, never the check's), the repository's
  git directory beside the worktree (so no `git` command works in it), or the
  keychain. The worktree's `.git` pointer file is read only to it on macOS; on Linux
  Landlock cannot carve one file out of the worktree grant, so the gateway reads the
  pointer before each check and puts it back, saying so in the output, if the check
  changed it. A program in `~/.local/bin`, `~/bin` or `$HOME` is granted as the file
  alone, and the launcher is told the real home (`--home`) for that, since the check's
  own `HOME` is a private directory.

A machine that cannot hold this (no `agent-launcher` on `PATH`, no Seatbelt or
Landlock, a Linux kernel older than Landlock ABI 10) refuses the run before it starts
(before any estimate is reserved, workflow joined or worktree made) with
`inner-check-unconfined`; the check is never run unconfined. The refusal is the
launcher's own `confine --check` of the exact grants, asked before each check; the
check's exit code and output are never read as one. The delegate
reaches the gateway through its run directory, which the sandbox mounts written: the
tool is `sh <run dir>/inner-check/inner-check.sh`, which leaves a request file and
waits for the answer; it gives up with exit 124 at `time_limit_s`. The gateway
answers while the client runs and not after it, runs at most 100 checks per run
(later requests are refused with exit 75), starts none once `time_limit_s` is
spent, counts only the checks that ran (a refusal is not a run), opens the answer
directory once, before the client starts, as a directory descriptor that follows no
link and does every listing, removal and answer with `*at` calls on it (a directory
the delegate moves away and replaces with a link is answered no more), writes each
answer to a new file renamed into place (never through a link the delegate left),
opens the run's event log, output and stderr files once, before the client starts,
without following a link, removes the request and answer files when the run ends, and
tells the stall policy the client is not silent while a check runs, so a long
check does not cancel the run. The tool's output is the command's output cut to its
last 16000 characters, and its exit code is the command's (124 for a command that
ran out of time, 127 for one that could not start, 70 for an answer the gateway
could not write). The gateway offers no MCP server or any other tool of its own to
a delegate; this one command is the only thing it adds.

The same confinement is `confined_check` in the gateway (`check_confine`), with a
`confine` flag: a caller whose check output goes back to a model (a repair or ladder
loop) passes `true`, and a plain check whose output only the caller reads stays as it
was. The caller's `check` of a writing run is such a plain check.

| Client | How the one command is allowed |
|---|---|
| Claude Code | one exact `Bash(sh <shim>)` entry in `--allowedTools` (no wildcard) |
| Vibe | the run home's own agent `delegate-write-check`: `delegate-write` plus a `bash` tool whose allowlist is the one command |
| OpenCode | writing runs only: its run-local config allows the `shell` action (the name OpenCode's permission rules use for its shell tool) for that one command, after the rule that denies it, and denies every other |
| Codex, Hermes, Antigravity | refused with `inner-check-unsupported` before anything is taken: they cannot be held to one command (Codex runs with its own sandbox off, Hermes has no shell tool, Antigravity is refused in every sandbox) |

The result gains `"inner_check": {"command", "runs", "last_exit_code"}`: how many
times the delegate ran it, and the exit code of the last run (`null` when it never
did). It does not change the run's status: the caller's `check` still decides.

**Codex worktree workers.** A Codex writing run in a worktree can commit. The
worktree's own git directory lies outside the Codex sandbox, so the gateway
adds it with `--add-dir`, together with the repository's `objects`, `refs` and
`logs` directories (never the common directory itself, so `hooks` and `config`
stay read-only). The prompt then tells the worker to commit on its branch with a
Conventional Commits message and never push, and starts with the repository's
brief (see above; `codex-brief.md` first, then `delegate-brief.md`). `staged_files` lists everything changed since `base`, committed or
not. When the git directory cannot be resolved the run falls back to the old
behaviour: nothing is committed and the gateway stages what is left.

The result is the read-only result and `worktree` (the path), `branch`,
`staged_files` (relative to the worktree), `check`
`{"command","exit_code","output_path"}`, `brief` (`{"file","chars","truncated"}`,
when a brief was used), `brief_error` (why a brief the worktree keeps was not read,
when one was not) and `inner_check` (when the run had one). `status` is `ok` only when the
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

