## Writing runs

`"mode": "write"` hands a code change to a client model. It takes `repo`,
`base` (a ref) and `check` (a command string, or a list of stages or presets,
below) besides the usual input; a run
without `repo` is `write-needs-repository`, and one without `base` or `check`
is `invalid-input`. `base` and `check` on a read-only run are `invalid-input`
too. The data policy is the same as for any run that reads a repository: the
entry must allow the model's family and `code`.

```sh
model-gateway run --json '{"workflow":"spec-293","client":"claude","model":"claude-sonnet-5-5","mode":"write","prompt":"Add the --verbose flag","repo":"/path/to/repo","base":"main","check":"npm test","rating":{"tier":"routine","reason":"one flag with its tests"}}'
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
   `delegate-write` agent (`read_file`, `grep`, `write_file`, `edit` and `bash`,
   every call approved by the gateway's `--approval-policy auto-approve`: Vibe
   3.1 refuses a tool permission an agent sets, and a headless run has nobody to
   answer `ask`; the run's Docker Sandbox holds the shell in, nothing outside the
   worktree, no subagents; setup installs it beside `delegate-readonly`), Claude Code with `--permission-mode acceptEdits` (and
   `--allowedTools Read,Grep,Glob,Edit,Write`), Antigravity with `--mode
   accept-edits`, OpenCode with its edit tools and no shell (but for the one
   `inner_check` command, below), Codex with `-s workspace-write`. The prompt adds "Edit only
   files inside the working directory. Do not commit." A Codex writing run
   differs: see "Codex worktree workers" below. The prompt carries the
   repository's brief, after the caller's prompt, when there is one: see
   "Repository brief" below.
3. When the delegate has finished, the gateway stages everything in the
   worktree with `git add -A` and lists what that staged, and only then runs
   `check` there with `sh -c` (the whole check is held to `time_limit_s`, in all,
   and to what is left of the grant; its output, stdout then stderr, goes to
   `check-output.txt`; a check that cannot start has exit code 127). It never stages again, so whatever the check writes (coverage, a
   build, a rewritten lockfile) is not part of the delegate's diff and stays an
   unstaged change in the worktree. A delegate that staged nothing did nothing,
   so the check is not run at all and the run fails with `no-changes`, unless
   the input said `"allow_no_changes": true`, which runs the check on the
   untouched base as it always did. The gateway never commits, merges or
   pushes itself (a Codex worker may commit inside its worktree, above): the
   worktree and the branch are the caller's to take.

**What the change must and must not touch.** A writing run takes `expect` to say
what its change has to do to the files, so a delegate that skips part of a brief
cannot pass on its check:

```json
"expect": {"changed": ["docs/*.md", "src/**/*.rs"], "not_added": ["**/*.py"]}
```

`changed` is a list of globs a staged file must match, and a glob with no staged
file behind it fails the run. `not_added` is a list of globs no added file may
match, and a new file of the change (staged, or committed on the run's branch)
that one of them catches fails it too. A file the change only modifies is no
addition, so `**/*.py` catches a new script and leaves the ones the repository
already holds alone. In a glob `*` and `?` stay inside one path segment (neither
matches `/`), `**` crosses them, `**/` also matches no directory at all (so
`**/*.py` catches `tool.py`), and every other character is literal. The
comparison is made with `staged_files` right after the delegate's work is staged
and before the check runs: a change that misses the brief is the wrong change
already, so no check is spent on it. The run is `failed` with
`reason: "brief-unmet"` and `brief_unmet` naming each glob it missed, each file
it added that it must not, or both, joined with `; `. `expect` is for writing
runs only (`invalid-input` on a read-only run), and a delegate that changed
nothing at all still fails with `no-changes` first. A staging that failed has no
listing to compare, and the run fails of that failure instead: `stage-failed`,
or `stage-list-failed` when git cannot list what the worktree staged or what the
change adds.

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

**Language guides.** A writing run in a repository whose root holds `Cargo.toml`,
`tsconfig.json` or `package.json`, `pyproject.toml`, `go.mod`, `Gemfile` or a `*.gemspec`,
`build.gradle.kts` or `settings.gradle.kts` (or a Groovy `build.gradle` with Kotlin sources
beside it) also carries a short guide for that language (`guide-rust.md`,
`guide-typescript.md`, `guide-python.md`, `guide-go.md`, `guide-ruby.md`, `guide-kotlin.md`
in this folder, at most 40 lines each): how to build, test and lint, the idioms that commonly
break, and what not to touch. The guides follow the repository's own brief inside the same
20000-character limit: the repository's brief always comes first and
whole, and a guide is added only when all of it still fits. A brief that has its own
heading naming the language's guide (`## Rust guide`, any level, any case) keeps its own
and gets no shipped one for that language. With no brief of its own the guides are the
brief, and the result's `brief.file` says `language-guides`.

**Language servers.** A run (writing or read-only) in such a repository turns on the
language servers that are installed (`rust-analyzer`, `typescript-language-server`,
`pyright-langserver`, `gopls`, `ruby-lsp`, `kotlin-lsp`), so the worker sees diagnostics,
definitions and references while it works. The result says what came of it, and a run that
cannot have them goes on without:
`"lsp": {"servers": ["rust-analyzer"], "status": "on"}` or
`"lsp": {"servers": [], "status": "unavailable: <why>"}`. What each client has:

- OpenCode 1: the run's own config declares the servers under `lsp` (command, extensions and,
  for rust-analyzer, build scripts and proc macros run offline from the cargo cache), and its
  language server tool is switched on with downloads off. OpenCode 2 (the version on this
  machine is 2.4.4) accepts the `lsp` config but runs no server, offers no language server tool
  and gives no diagnostics, so its runs say `unavailable: opencode 2.4.4 runs no language servers`;
  the version is read with `opencode --version`, and one that cannot be read is not assumed to
  run servers.
- Claude Code (both accounts): the run writes a plugin of its own (`.lsp.json`) into its home
  and loads it with `--plugin-dir`; the owner's plugins stay out.
- Codex, Vibe, Hermes and Antigravity have no language server support:
  `unavailable: <client> has no language server support`.

A server is a program of this machine that the sandbox runs from its grant, with its toolchain
and caches (`~/.rustup`, the cargo registry, the Go module cache, the gem home and bundle path,
`~/.gradle/caches`) read-only and no network. The sandbox runs Linux, so a server of a macOS
machine cannot run in it
(`unavailable: the sandbox runs Linux and this machine is Darwin ...`), and one that is not
installed is `unavailable: no language server is installed (...)`.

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
  staged files, and asks for a fix, and runs the check again. A delegate that
  finished without changing any file is repaired under this switch too, with a
  nudge instead of errors (see `reason: "no-changes"` under the result, below),
  and so is a staged change that does not meet the run's `expect`: the round is
  told the message the run failed with, as a failed check's errors are (see
  `reason: "brief-unmet"`).
- `transient`: the provider dropped the run (a 5xx such as 502, 503, 504 or
  529, a reset, closed or refused connection, or an `exit-<n>` whose stderr or
  error says so). It waits `settings.repair.backoff_s` seconds, doubled for each
  further dropped round up to `backoff_max_s`, and continues the session,
  telling the model it continues an interrupted turn (that prompt names the
  interruption only: a dropped run is not checked, so there are no errors and
  no staged files to name). A timeout, a cancel, a rate limit, a refused
  credential and a change beside the run are never repaired.

Which clients resume: **Claude Code** (`--resume <session_id>`), **Codex**
(`exec resume <thread_id>`) and **OpenCode** (`--session <id>`), when the
client's output named a session (Claude Code names it on its first event, so a
dropped run has one). **Vibe, Antigravity and Hermes** cannot, and neither can
a run whose output named no session: the round is a **new session on the same
worktree**, whose prompt holds the task, the errors (or the interruption) and
the staged diff so far (cut at 30,000 characters). A client that is asked for a
session it does not have (`No conversation found`) goes on the same way, in
the same round, and the round says `resume_refused`; the refused launch's cost
and tokens count in the run's and in its round's `cost_usd`, the new session is held to the price, grant and
total time that are left (the loop stops with `price-limit`, `grant-expired` or `time-budget` instead of
launching it), and that session id is not offered again, so
later rounds start a new session straight away. A `repair.resume` event names
the session it resumed, and none for a new-session round. Every resume, either way,
is a `repair.resume` event of the run's log (`round`, `reason`, `via`,
`session_id`, `waited_s`). A repair is one run: one run id, one ledger line
that sums every round's cost, and a result whose `tokens` and `cost_usd` do too.

The result adds `repair`: `{"max_rounds","rounds":[...],"capped","stopped"}`.
Each round is `{"round","reason","via","session_id","waited_s","check_exit_code",
"failed_stage","check_output_path","cost_usd","delegate_reason","resume_refused"}`:
`reason` is `initial`, `check-failed`, `no-changes`, `brief-unmet` or `transient` (what made the round
happen), `via` is `initial`, `resumed` or `new-session`, and `check_exit_code`
is `null` for a round whose delegate failed or whose change did not meet the
brief, so that no check ran. `stopped` is
`max-rounds`, `price-limit`, `grant-expired`, `time-budget` or `no-progress`
when the gates still failed and no round was left, the run's price, grant or
total time would be overrun, or the check failed the way it failed the round
before (see the loop guard below). The run's
`status` is `ok` only when the last round's check passed. Each round keeps its
own files in the run directory: `prompt-repair-<n>.md` (and
`prompt-repair-<n>-new-session.md` when the client refused the session and the
round went on as a new one), `output-round-<n>.json`, `stderr-round-<n>.txt`
(`output-round-<n>-resume-refused.json` and `stderr-round-<n>-resume-refused.txt`
for the refused launch), and `check-output-r<n>.txt` (stage files
`check-output-r<n>-<stage>.txt`), while `output.json`, `stderr.txt` and
`check-output.txt` are the last round's. A later round is held to the price the
first round left: a run whose rounds have spent `max_price_usd` stops.

**Loop guard.** Cheap models often fail the same way round after round. When a
round's check fails in the same stage with the same errors as the round before
(each error line compared after the colour codes are dropped, the spaces
collapsed and timings such as `0.31s` or `12ms` masked, as a set, so the order
and repeats of lines do not matter), the loop stops with `stopped:
"no-progress"` instead of spending another round; the run's `reason` stays
`check-failed`. The guard is always on for a run with `repair`, whether or not
it has an advisor; `max-rounds`, `price-limit`, `grant-expired` and
`time-budget` are decided first. A dropped (transient) round forgets the
previous failure. Two rounds in a row that change no file at all end the loop
the same way, with `stopped: "no-progress"`, and so do two rounds whose change
misses the run's `expect` with the same message (the run's `reason` stays
`brief-unmet`).

**Advisor.** A writing run may take `advisor`, off unless it is given:
`{"client": "claude" | "claude-personal", "model": "...", "effort": "low",
"max_output_tokens": 600}`. After a failed gate and before the next round, the
gateway makes one small call to the advisor (one per round) and puts what it says
at the top of that round's prompt, under `## Advice for this round`. The cheap
worker does the work; the strong model only reads and points.

- **The account is named.** `client` is `claude` or `claude-personal`, the
  account the call is billed to; the gateway never picks one and never moves the
  call from one to the other. An `advisor` with no such `client` is refused with
  `advisor-needs-account`; any other client is `invalid-input` (only Claude Code
  can be launched with no tools). `model` is required; `effort` defaults to
  `low` and is held to the levels the model lists; `max_output_tokens` (default
  600, 50 to 4000) is passed to the client and to the prompt.
- **Judged before anything starts.** The advisor reads the repository's code, so
  it is held to the data policy like any other call that carries it: a family
  the repository's allowlist entry does not allow, a model the catalogue does not
  know, a missing grant or an unchecked effort refuses the run (`policy-refused`,
  `unknown-model`, `no-grant`, `effort-refused`) before a worktree is made. The
  advisor is read-only: no tools (`--tools ""`), no worktree (an empty directory
  of its own, removed after the call), no sandbox profile of the run's.
- **A bounded packet, 12 KB at most:** the task, the failing stage's name and
  command, its first errors (deduplicated, `file:line` kept), the diff stat of
  the worktree, the hunks of the files the errors name (no other file), and the
  advice it gave the round before. No repository dump and no history. The prompt
  asks for a numbered list of specific edits ("in `src/x.rs` near `fn y`, ...").
- **Saved and counted.** The advice is saved as `advice-round-<n>.md` in the
  run directory (`n` is the round it is for; the packet's prompt is
  `advice-prompt-round-<n>.md`) and listed in the result's `repair.advice`:
  `[{"round","path","cost_usd","text"}]`. What the call costs counts in the run's
  `cost_usd` and `tokens` and is held to `max_price_usd`: the call is made with
  what the price leaves, and a run whose advice spent it stops with
  `price-limit` instead of launching the round. An `advice` event is written to
  the run's log.
- **It can fail.** An advisor that cannot start, exits badly, times out or says
  nothing gives no advice: the round gets the plain repair prompt, the result
  carries a `warnings` entry saying why, and what the call cost still counts.
  A transient (dropped-run) round is not advised: there are no errors to read.
- **Ladders.** In an escalation ladder the advisor also reads a step that failed
  its gates, when another step is still to run: its advice leads the next step's
  prompt, is saved in the failed step's run directory and appears as `advice` on
  that step in `ladder.steps`; its cost is the ladder's `cost_usd`. The
  `advisor` input is the ladder run's own, outside `escalate`.

**Total time.** The rounds of one attempt (every launch, backoff and check) have
one budget in all, `settings.repair.total_budget_s` (3600 shipped; 1 to 86400),
counted from the first launch. Each launch and each check is held to what is
left of it (never more than `time_limit_s`), and no further round starts with a
second or less left: the loop ends with `stopped: "time-budget"`. A backoff that
would leave a second or less for the next round ends the loop the same way, without
sleeping. Each step of
an escalation ladder is an attempt of its own and has its own budget. A run
without `repair` has only `time_limit_s` for its launch and, separately, for
its check. When a new session needs the diff, the worktree is staged for it at
that point; if git cannot stage, the prompt and a `warnings` entry say the
diff may be incomplete.

Resuming needs the client's session to still exist, and a launch's home (and on
the sbx backend its sandbox) is new every round. So the gateway **keeps the run
home between rounds**: when a round ends it keeps the client's session files
in the run directory (`kept-home/`, never in the worktree), and copies them
into the next round's fresh home before the client starts, a new sandbox
included. Kept are Claude Code's `~/.claude/projects` (copied out of the
sandbox before it is removed and back in after the next is made), Codex's
`sessions`, OpenCode's data directory and Vibe's session log. Credentials
(`.credentials.json`, `auth.json`, anything named a token, a key or a secret)
are never kept: they come from the normal launch path every round. A run home
is made for one launch and never reused: every launch of a run (each repair round,
and the new session a refused resume falls back to) has a home of its own
(`client-home`, then `client-home-1`, `client-home-2`, ...) in the run directory, so a
home that could not be removed after a round (the result's `warnings` say so) never
blocks the next round. A launch the gateway itself cannot make in a later round
(a refused home, sandbox or grant) ends the run with reason `gateway-error` and
failure kind `gateway-error`: it is not a failed launch of the model, so the model
is not marked, retried or swapped for another. Each
step of a ladder keeps its own sessions in its own run directory, never shared
with another step, so nothing one model or account wrote is restored for
another. Keeping and restoring copy only regular files and directories: they
never follow a symlink. A link, device or fifo inside a client's
session directory is skipped (copied as nothing), a tree of more than 20,000
files or 512 MiB is refused, and a path that leads out of the home or the kept
directory is refused with a warning, so a planted link cannot pull a file from
outside into the kept state (a link to `/dev/zero` fills nothing) or write one
through it. On the sbx backend Claude Code's sessions are copied with `cp -RP`
and everything that is not a file or directory is deleted after the copy; the
copy out of the sandbox checks first, inside the sandbox, that the tree holds
no more than 20,000 entries and 512 MiB and no one file larger, and copies
nothing (a warning) otherwise, so the host's disk is never filled first; and
nothing is copied out of a sandbox whose client never started. The kept directory
must be the run's own `kept-home` (anything else is refused), credentials are
recognised by name (`.credentials.json`, `auth.json`, `.netrc`, `id_rsa*`,
`id_ed25519*`, `id_ecdsa*`, `.env`, `.env.*`, `*.p12`, `*.pem`, `*.key`, anything
named token, secret or credential) and removing one is a `warnings` entry. The kept
state is deleted when the run ends, whatever it came to; only a run that can
go on after a round (a repair) keeps any. A gateway that died leaves it behind:
`workflow end` and `worktrees clean` remove the `kept-home` of the workflow's
runs (a ladder's steps are runs of their own); `worktrees clean`
with `all` removes every one, and names the directories it removed in
`kept_homes_removed`. The repair prompt of a resumed round
still names the errors and the staged files, so a round that starts without
the earlier context is still told what to fix.

**Escalation ladder.** A writing run whose `escalate` is an object climbs a
ladder of models instead of staying on one: `{"escalate": {"ladder": [...],
"start_at": ..., "stop_at": ..., "account": ..., "tier": ...}}`. (`escalate` as
`true` or `false` is the retry, the climb and the swap of failures.md, which is
not the ladder; the ladder is off unless `escalate` is an object.) The run
needs no `client` or `model`: the steps decide them, and a given one is
ignored.

- **One attempt per model, with its gates.** A step is an ordinary run of one
  model: the staged check, and with `repair` its repair rounds, are the gates.
  Only a step that fails them hands over: the next step works in the **same
  worktree** (one worktree, one branch) as a new session whose prompt holds the
  task, the failing stage's errors and the staged diff so far. The ladder stops
  at the first step that passes every gate, at `stop_at`, when `max_price_usd`
  is spent, or when the owner cancels. Each step is a run of its own: its own
  run id, event log and ledger line.
- **The steps**, cheapest first, are `settings.ladder.steps` of defaults.json:
  `vibe:zai-glm-5-3-flash`, `vibe:deepseek-v4-1-flash-1017` (non-Claude cheap),
  `vibe:glm-5-3`, `vibe:mistral-large-latest` (non-Claude hard), then
  `claude-haiku-5-5`, `claude-sonnet-5-5`, `claude-opus-5-5` (Claude, because
  its allowed usage is the more limited). `ladder` on the run replaces them. A
  step is `"<client>:<model>"`, `{"client","model"}`, or a bare Claude model
  that names no account.
- **Claude account.** A Claude step must say which account to bill: client
  `claude` or `claude-personal`. A ladder with a Claude step that names none is
  refused up front, before any step is checked or launched
  (`claude-account-required`). `account` on the run names one account for every
  Claude step that names none; the gateway never picks one. A client this
  machine's gateway does not know, or whose login is missing (`claude-personal`
  lists only while the personal profile has a login of its own: sandbox.md),
  refuses its step like any other. Each account's steps use only that account's
  login, and nothing moves a step from one to the other.
- **Start point.** `start_at` and `stop_at` name a step by its place (from 1),
  its `client:model` or its model id. Without `start_at` the gateway starts at
  the first step the run may use whose catalogue tier is at least the task's
  `tier` (`trivial` when the run names none, so the cheapest step), preferring a
  non-Claude step, then the first Claude step that is hard enough, then the
  strongest step that may run.
- **Policy and caps** are checked for every step in the window before anything
  starts (the data policy, the profile, the provider, the estimate against the
  caps, the grant and the workflow). A refused step is listed as `refused` with
  its code and message and skipped; with no step left the run is refused
  (`no-ladder-step`).
- **The result** is the last attempted step's result with `status`, `cost_usd`
  and `tokens` of the whole ladder (`ok` only when a step passed every gate),
  and `ladder`: `{"steps":[...],"start","start_by","task_tier"}`. Each step is
  `{"step","client","model","account","tier","status","reason","run_id",
  "cost_usd","tokens","check","staged_files","gates","advice"}` where `status` is
  `passed`, `failed`, `refused` or `skipped`, `check` is the step's check and
  `gates` its repair rounds. A step keeps its run home only for its own repair
  rounds (see the run home above) and a later step starts a new session. A delegate can never reach
  the gateway: the ladder adds nothing a sandbox could call.

**Which checks run confined.** The caller's `check` runs `sh -c` in the worktree, so
it runs what the delegate wrote. When its output goes back to a model it runs through
`agent-launcher confine` with the inner check's grants (the worktree and toolchain
read, the worktree except the `.git` pointer and a private temp dir written, no
network, no Unix sockets): every check of a run with `repair` (each round's check
feeds the next prompt, and the gateway cannot know beforehand which is the last) and
every check of a ladder step (its output seeds the next step). The output still
reaches the prompt. The final gate check of a run with neither, whose output only the
caller reads, stays on the host as before: no model ever sees it, so confining it
would only break a check that needs the network or the host's credentials. A machine
that cannot confine (no `agent-launcher`, no Seatbelt, Landlock below ABI 10) refuses a
run with `repair` or a ladder before it starts with `inner-check-unconfined`, exactly as
for the inner check; the check is never run unconfined.

**Inner check.** A writing run has no shell, so a delegate never sees a compiler or
lint error until the caller's `check` fails after it has finished (in one repair
campaign, 16 of 28 retries were such errors). `inner_check` is an optional command
string, for writing runs only (`invalid-input` on a read-only run or an empty
string), that the delegate may run from its worktree as often as it likes, through
one allowlisted tool:

```sh
model-gateway run --json '{"workflow":"w","client":"claude","model":"claude-sonnet-5-5","mode":"write","prompt":"...","repo":"/path/to/repo","base":"main","check":"cargo test","inner_check":"cargo check --all-targets && cargo clippy --all-targets -- -D warnings","rating":{"tier":"routine","reason":"one flag with its tests"}}'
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
- a program that is a version manager's shim (mise, asdf) or a rustup proxy (`cargo` on
  such a machine) is run as the toolchain's own binary: the gateway looks the toolchain up
  by name (`RUSTUP_TOOLCHAIN`, else the `channel` of the nearest `rust-toolchain.toml`,
  else the rustup home's default), without running anything, and puts its `bin` first on
  the check's `PATH`. That directory is in the rustup home already granted, so neither the
  manager nor rustup is reachable; a toolchain that is not installed leaves `PATH` as it
  was. A cargo subcommand the command line runs (`cargo llvm-cov` is the program
  `cargo-llvm-cov`) is found where the gateway's own `PATH` finds it — a version manager's
  `shims` directory, or `~/.cargo/bin` — and is run from the install it leads to (the version
  directory under the manager's `installs`, looked up by name without running the manager),
  both granted run and leading the check's `PATH`, the install first, so the manager itself
  stays out of reach. A program the command line names itself behind a version manager's shim
  (`uv`, `jq`, `actionlint`) is run the same way: from the install the manager keeps it in,
  which leads the check's `PATH` and is granted run, and the `shims` directory itself is not
  granted, so `PATH` finds the tool and never the manager a shim is a link to. The user's cargo configuration (`config.toml` and `config` in `$CARGO_HOME`) is
  copied into the check's own `CARGO_HOME` without any line that sets a `token`, so a
  source replacement (a local registry) finds its cached index offline; `credentials.toml`
  is never copied;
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
| Vibe | the run home's own agent `delegate-write-check`: `delegate-write` with the one command on its `bash` allowlist, which lets that command reach the shim outside the worktree |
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

**Staged checks.** `check` may also be a list of stages, run in order and
stopped at the first that fails, so a one-minute compile stage can fail the run
before a ten-minute test stage starts:

```json
"check": [{"name": "compile", "command": "cargo check --workspace"},
          {"name": "test",    "command": "cargo test --workspace"}]
```

A stage's `name` is 1 to 40 letters, digits, `-`, `_` or `.` (not starting with
`.`), unique in the list without regard to case; a check has 1 to 16 stages. Its
`command` runs exactly like a string `check`. The stages share one deadline,
`time_limit_s` from when the check starts: each stage is held to what is left of
it (and of the grant), and a stage that finds the time spent is not started and
fails with exit code 124 (a repairing run's total budget, below, can cut it shorter). A malformed list is `invalid-input`. Each stage keeps its own output in the run directory
as `check-output-<name>.txt`; a stage that never ran has no file. The check's
result then also has `stages`, one `{"name","command","exit_code","output_path"}`
per stage that ran (the stages after the first failure, or after the grant
lapsed, are not run and not listed), and `failed_stage`, the name of the stage
that failed (absent when all passed). Its `exit_code` is the failing stage's (0
when every stage passed), its `command` the commands of the stages that ran
joined with ` && `, and `check-output.txt` /
`output_path` is the failing stage's output (the last stage's when all passed),
so what a retry reads of a failed check is the stage that failed. A string
`check` is unchanged and has neither `stages` nor `failed_stage`. A grant that
lapses before the check starts or between two stages ends the check there:
`grant-expired`, with the stages that ran. `grant-expired` is reported first
whenever the grant cut a check short, even when the check's output could not be
kept as well (the file system's message is then in `worktree_error`); a check's
own `check-output.txt` that cannot be kept is `check-output-failed`.

**Check presets.** A stage may name a preset instead of a command, and the
gateway expands it where the check is read into the stage this repository's CI
runs, so a delegated change that passes its check is not failed by CI for a gate
the run never ran (#1145):

```json
"check": [{"preset": "coverage"}, {"preset": "migration-guard"}]
```

| Preset | Stage it becomes | What it gates |
| --- | --- | --- |
| `coverage` | name `coverage`, `scripts/coverage.sh` | 100 percent of the workspace's lines, with that script's ignore regex, naming every uncovered line and every function or closure that never ran |
| `migration-guard` | name `migration-guard`, `cargo run --locked --quiet --manifest-path scripts/Cargo.toml -p rust-migration-guard -- --base '<base>' --body-file /dev/null` | no new or changed Python or TypeScript file without a debt line (docs/RUST.md, "Rust migration guard") |

The presets are this repository's own CI gates. `coverage` is the last step of
its `rust-workspace` job. `migration-guard` is its `Rust Migration Guard` job in
the local mode of that guard: the guard built from the workspace it sits in,
against the run's `base`, with an empty body file, so no debt line can let a
change through. That guard reads `git diff <base>...HEAD`, as it does
everywhere, so it gates what was committed on the branch (a Codex worker's
commit) and not a change still staged: read the staged diff too. `coverage`
measures the whole workspace, as CI does, so it is never weaker than CI and
slower than a changed-crates run would be; it is `scripts/coverage.sh` and not
`cargo llvm-cov` because that script is what CI runs, it carries the ignore
regex, and it names a closure that never ran on a line the rest of which did
(#1127), which `cargo llvm-cov`'s report cannot. The `base` is quoted for the
shell whatever it holds. A stage named by a preset is named after it, so a list
that already holds that name is the shape error; a preset that is neither is
`invalid-input`, naming the two that are. Expansion happens where the check is
read, so the run's `input.json` holds the stages it ran, not the preset.

The result is the read-only result and `worktree` (the path), `branch`,
`staged_files` (relative to the worktree), `check`
`{"command","exit_code","output_path"}` (plus `stages` and `failed_stage` for a staged check), `brief` (`{"file","chars","truncated"}`,
when a brief was used), `brief_error` (why a brief the worktree keeps was not read,
when one was not), `brief_unmet` (what the run's `expect` asked and the staged
change did not do, when one was asked), `lsp` (`{"servers","status"}`, when the repository holds a language with a
server) and `inner_check` (when the run had one). `status` is `ok` only when the
delegate finished and the check exited 0; a failing check is `failed` with
`reason: "check-failed"`, and its worktree is kept and staged all the same. A
delegate that finished without changing any file did nothing, so the run is
`failed` with `reason: "no-changes"` and the check is skipped: it would pass on
the untouched base and report a pass for nothing. A staged change that does not
meet the run's `expect` is `failed` with `reason: "brief-unmet"` and never
reaches the check (see "What the change must and must not touch" above). A run
with `repair` resumes
the delegate once with "You ended without changing any file, so nothing was
done. The task needs changes to the files: do it now, then end.", and
`"allow_no_changes": true` accepts an empty diff and runs the check as before. A
run whose delegate did not finish (`timeout`, `exit-<n>`, `parse-error`, ...)
leaves its worktree unstaged and kept, runs no check and has no `check` in its
result. If the gateway itself fails after the delegate ran (git cannot stage the
worktree, git cannot list what it staged, or the check's output cannot be
written), the run is `failed` with `reason: "stage-failed"`,
`"stage-list-failed"`, `"check-output-failed"` or `"worktree-git-tampered"`, the worktree and branch in
the result and git's or the file system's message in `worktree_error`. A run
whose staged files git could not list says so with `staged_files: null` rather
than an empty list, which would read as a delegate that changed nothing.

**What the gateway trusts, and what it does not.** A delegate can write files
in its worktree, and that includes the worktree's `.git` pointer file and any
`.gitattributes` or nested `.git` directory; a Codex delegate may also write the
worktree's own git directory (`<common>/worktrees/<name>`: `HEAD`, `index`,
`commondir`, `config.worktree`, `info`). The gateway trusts nothing a delegate
can write, and never lets git find a worktree it made through the pointer:

- When it creates the worktree it resolves `base` to a commit id once, before the
  delegate starts, and compares everything with that id, never with a ref a
  delegate could move (a Codex delegate cannot write the owner's `main`, and
  moving it would change nothing).
- It copies the worktree's `HEAD` and `index` into a directory of its own,
  `<common>/model-gateway/git-seals/` (mode 0700, a path no sandbox grant names),
  with a `commondir` file naming the real common directory. Every later git call
  runs against that copy (`--git-dir=<copy> --work-tree=<worktree>`), so no file
  git reads (`config.worktree`, `info/attributes`, an index, a `commondir`) is
  one a delegate wrote, and no `GIT_COMMON_DIR` variable is passed for git's own
  children to inherit. The copy is removed with the worktree.
- A checkout it only watches (another worktree of the repository) is found
  through the repository's own registry of worktrees, never through its `.git`;
  a `.git` that disagrees with the registry is refused (`worktree-failed`).
- A path the gateway recorded nothing for is refused by every call that reads or
  writes a worktree: `status`, `stage`, `staged files` and the check
  (`worktree-git-unrecorded`). There is no fallback to discovery.
- The delegate's own `.git` pointer, the files beside the real git directory
  (`commondir`, `gitdir`, `config.worktree`) and the object store's
  `objects/info/alternates` are compared with what was recorded before and after
  every git call, because the worktree is kept for the caller, whose git would
  follow them. A change is the run's `reason: "worktree-git-tampered"` (never
  retried or climbed, whatever git call noticed it), nothing is staged, the check
  is not started, and the worktree and branch are kept for inspection. Do not run
  `git` in such a worktree yourself: delete it with `worktrees clean`, which
  removes it without running anything in it. A file that cannot be read, or is a
  FIFO or a directory, counts as changed; reading never blocks.
- The files a run lists are those staged against the recorded base commit plus
  those its branch committed since; the branch must still descend from that
  commit, or the run is `worktree-git-tampered`.

Every git call also drops every `GIT_*` variable of its caller and sets
`core.fsmonitor=false`, `core.hooksPath=/dev/null`, `core.pager=cat`,
`core.sshCommand=`, `core.askPass=`, `core.editor=true`,
`core.attributesFile=/dev/null`, `core.commitGraph=false`, `diff.external=`,
`credential.helper=`, `protocol.allow=never` and `protocol.<file|git|http|https|ssh|ext>.allow=never`
(plus `GIT_ALLOW_PROTOCOL=none`), `submodule.recurse=false` and
`diff.ignoreSubmodules=dirty` at command level (`GIT_CONFIG_COUNT`, outranking
every config file), and `GIT_ATTR_NOSYSTEM=1`, so git never starts a submodule's
own git. In the worktree it also passes `--attr-source=<empty tree>`, so no
`.gitattributes` in the worktree (or in a subfolder) can select a clean, smudge,
textconv or diff driver; `status` ignores submodules altogether. A nested `.git`
directory is therefore only data: `git add -A` stages it as an embedded
repository and starts nothing. This needs git 2.40 or later (`--attr-source`); an
older git is refused up front, before a worktree is made, with the code
`git-too-old`, which is never retried.

A Codex writing run's sandbox may write only what committing on its own branch
needs: the worktree's real git directory (which the gateway never reads), the
repository's `objects`, and the refs and reflogs of the `gateway` branches. It
never gets the owner's refs, `packed-refs`, `info`, the common directory, `config`
or `hooks`. The other `gateway/*` branches are within that grant; a delegate that
moves another run's branch is caught when that run ends, because its branch no
longer descends from its base.

The gateway does trust the owner's own config files (repository, global,
system): a delegate's sandbox does not reach them, and ignoring them would
change what a run stages (`core.excludesFile`, `core.autocrlf`). A filter or
textconv driver they define is never selected by anything in the worktree. The
cost: `.gitattributes` in the worktree (and the global attributes file) is not
applied when the gateway stages, so a text normalisation it asks for (`eol`,
`text=auto`) is not applied to the staged files, and a repository that relies on
Git LFS's attribute-driven clean filter would have its large files staged as they
are.

Ignored files are not the delegate's changes: `git add -A` honours `.gitignore`
(build output and caches are not a diff). A delegate can therefore leave a file
that a `.gitignore` it wrote hides, but that `.gitignore` is itself a staged
change and is listed in `staged_files`; read it before taking the worktree.

What stays outside this: the caller's `check` is the caller's own shell command
and runs wherever it is told to, with the delegate's files as its input, so it is
not a boundary against a delegate; a delegate that can write the repository's own
`.git/config` or `hooks` (no gateway sandbox grants that) is outside the model;
and a process a delegate starts in its own session (`setsid`) survives the group
kill, but it can write nothing git reads.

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

