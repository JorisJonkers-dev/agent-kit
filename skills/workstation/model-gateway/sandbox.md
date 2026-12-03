A run goes in place only on a client model with a passing read-only proof:
setup's recorded result for the critic client of the client's own kind (Vibe,
or Antigravity as the Gemini critic) whose `model` matches, in critique's
routing (the shipped `routing.json`, overridden by
`~/.config/agent-kit/critique-routing.json`):
`checks["read-only:<client>"].result == "pass"` in
`~/.local/share/agent-kit/critique/machine-setup.json`. Every other model,
Vibe's included, has none and works in a throwaway worktree: `git worktree add
--detach <temporary directory> HEAD` of the `repo`, which sees the committed
files and none of the working copy's edits, and is removed with `git worktree
remove --force` after the run whatever its outcome. A run without a `repo`
works in a fresh empty temporary directory, deleted the same way. A cleanup
that fails never fails the run: the result carries a `cleanup_warning` naming
the directory left behind, and a run that threw keeps its own error. The result
and the ledger line are the same for every client. Claude Code, OpenCode,
Hermes and Codex have no critic client at all, so every one of their runs is a
throwaway one.

A launched Vibe run is non-interactive:

```sh
vibe --prompt-file <run dir>/prompt.md --model <alias> --agent delegate-readonly \
     --trust --workdir <dir> --output json --time-limit <s> [--max-price <usd>] \
     --output-dir <run dir>/vibe
```

`delegate-readonly` is a Vibe agent setup installs beside the critic agents:
`read_file` and `grep` only (Vibe 3.0.4 has no listing tool), nothing outside
the working directory, no subagents, no skills, no MCP, no project context. The
gateway also sets `VIBE_ENABLE_MCP`, `VIBE_ENABLE_SUBAGENTS`,
`VIBE_INCLUDE_PROJECT_CONTEXT` and `VIBE_OUTSIDE_WORKDIR` for the launch, so
the isolation holds even if the agent file is missing.

The other clients, each in its working directory and with
`AGENT_KIT_DELEGATION=1` in its environment. Claude Code, OpenCode, Hermes and
Codex have no time limit of their own, so the outer timer stops them at
`time_limit_s`; Antigravity's own `--print-timeout` fires first, a minute
before the outer one:

```sh
agy --print <prompt> --model <id> --output-format json --effort <low|medium|high> \
    --mode plan --print-timeout <s>s
claude -p --model <id> --output-format json --permission-mode plan \
    --allowedTools Read,Grep,Glob --strict-mcp-config --disable-slash-commands
                                             # the prompt on stdin
opencode run --standalone --model <provider>/<model> --format json <prompt>
                                             # HOME, XDG_*, OPENCODE_CONFIG in <run dir>/client-home
hermes -z <wrapped prompt> --usage-file <run dir>/usage.json -m <model> --provider <provider> \
    -t web --ignore-rules                    # -t web,file for a writing run; HERMES_HOME in <run dir>/client-home;
                                             # --safe-mode off a LiteLLM route
codex exec --json --skip-git-repo-check --ignore-user-config -m <model> \
    -c model_reasoning_effort="<low|medium|high>" \
    -s <read-only|workspace-write> -C <dir>   # the prompt on stdin
```

**Docker Sandboxes (`sbx`) are required (ADR-0019, #961).** Every launch the gateway
makes (`run`, `batch`, `matrix` and the critique fan-out) runs in one, with no fallback,
and `agent-launcher confine` is retired for gateway workers. A machine where `sbx`
is missing, not signed in or cannot start a microVM refuses each launch with
`sandbox-unavailable`, naming the fix, before anything is made. Install and sign in with
`brew trust docker/tap && brew install docker/tap/sbx`, then `sbx login`.

`AGENT_KIT_SANDBOX` is unset or empty on a normal machine, which is `sbx`. `sbx-dry-run` starts nothing:
the launch is prepared, what it made is removed, and it is
refused (`sandbox-dry-run`) with the Docker Sandboxes plan its grants translate
to: mounts (`PATH` or `PATH:ro`), the variables passed in by name (never their
values), ports, and the gaps sbx does not hold the same way. `confine` is refused
(`sandbox-unknown`, retired); any other value is refused the same way, before anything is made.

`sbx` runs an OpenCode, Vibe, Claude Code, Codex or Hermes launch in its own Docker Sandbox, from
Docker's prebuilt `docker.io/sbx/<client>-image` (`opencode`, `vibe`, `claude`, `codex`, `hermes-agent`),
pinned by digest to the newest tag dated at least two days ago (a cooldown, so a
fresh build never runs at once). Its variables reach the client through a 0600
env file that is removed after the run. A launch refuses (`sandbox-unsupported`)
before sbx is asked anything for Antigravity (its sign-in is the macOS login keychain and its state is in
the owner's `~/.gemini`, which no sandbox holds),
a plan with no written mount, or a route that names no base URL (a Vibe model on
Mistral's own provider names none and is allowed `api.mistral.ai:443`; its
`MISTRAL_API_KEY` is read from the keychain outside and passed by name, and a
login the gateway cannot read there is refused as a keychain gap). Claude Code gets its
`CLAUDE_CODE_OAUTH_TOKEN` the same way and reaches `api.anthropic.com:443` alone, never the LiteLLM proxy. Where the
keychain has no item (Linux), the gateway takes its own `CLAUDE_CODE_OAUTH_TOKEN` (from `claude setup-token`), else
`claudeAiOauth.accessToken` of the Claude Code credentials file (`$CLAUDE_CONFIG_DIR/.credentials.json`, else
`~/.claude/.credentials.json`), read outside the sandbox; a login whose `expiresAt` has passed is refused
(`credential-expired`). A Claude launch signs in with the subscription login only: `ANTHROPIC_API_KEY` and
`ANTHROPIC_AUTH_TOKEN` are dropped from its variables.
**`claude-personal`** is the same harness and image as `claude`, billed to the personal account, and
the two never mix. Its login is the personal profile's own: the keychain item Claude Code names after
`~/.claude-personal` (`Claude Code-credentials-<first 8 hex digits of the SHA-256 of that path>`), else
`~/.claude-personal/.credentials.json`; never the work item, `CLAUDE_CODE_OAUTH_TOKEN` or `~/.claude`. With no login
of its own the launch is refused (`credential-missing`) and `models` lists the client as missing, since the
client would otherwise ask the keychain itself and find the work account's. A login that has expired makes
the client unavailable too (`models` and `usage` say so). A `CLAUDE_CONFIG_DIR` that names the
personal directory, however it is spelled (`..`, `.`, a relative path, a symlink, a trailing slash), is never
read for `claude` either, and one that cannot be resolved is refused (`credential-missing`) and not read. No retry, climb or swap moves a run from one account to the
other (a run on `claude-personal` is only ever swapped among its own models, and nothing but a run that names it
reaches it); an expired personal login is refused by name. Each is a client of its own in the ledger, the caps and
the policy; `claude-personal` is for the personal estate, and the work profile's boundary is the `claude` client.
Codex signs in with the copy of `auth.json` in its run home (the home is mounted written, the owner's
file never is), reaches `chatgpt.com`, `api.openai.com` and `auth.openai.com` on 443, runs with its own sandbox off
(`-s danger-full-access`, the microVM is the sandbox), and the tokens it refreshed go back to the owner's file
after the run. Hermes takes its LiteLLM key by name and the proxy host from its run home's `config.yaml`
(a Hermes provider of the owner's own, with no `base_url`, is refused). `sandbox-unavailable`
when `sbx version` does not answer (the install command is named), or when no image
is recorded and the refresh failed. The records are `sbx-images.json` under the
gateway's state directory, one per client with its `tag`, `digest` and `checked_at`.
A launch refreshes a record that is missing or older than a day. `model-gateway sandbox refresh [--json]`
asks Docker Hub for the newest image of each enabled client and records it; it exits 1
only when every client failed and holds no record. `model-gateway sandbox status [--json]`
prints the records and makes no network call.

Sandboxes do not stack up disk: each run's sandbox is removed with `sbx rm --force`
when the run ends, however it ended. The images of superseded digests do, so a refresh
removes the gateway's images that no client pins any more (never one a running sandbox
uses). `model-gateway sandbox prune [--json] [--dry-run] [--all]` does it on demand and
also removes the `mg-*` sandboxes of gateways that are gone; it reports `freed_bytes`
(the fall in `sbx df`'s image total). `--all` also removes images that are not the
gateway's, never a pinned or used one. Setup runs it after the image pre-pull.

Codex runs non-interactively with its own sandbox: `-s read-only` for a
read-only run and `-s workspace-write` for a writing one, so the sandbox is
Codex's, not the gateway's. Its reasoning effort is the run's `effort` (`low`,
`medium` or `high`, as `-c model_reasoning_effort=<level>`), else the model
id's last word (`gpt-5.5-high` is `high`), else `medium`. `--json` makes it print one event
per line: the answer is the last `agent_message` item, and the tokens come from
the `turn.completed` usage (`input_tokens` counts the cached ones too, which
are reported separately). Codex prices nothing, so its dollars are the tokens
times the catalogue's `prices` for the model, like Vibe's and Antigravity's
when they report none.

Antigravity's effort is the id's last word (`gemini-3.8-flash-high` is
`high`), else `medium`. Tokens and dollars come from each client's own output
(agy's `usage`, Claude Code's `usage` and `total_cost_usd`, the sum of
OpenCode's `step_finish` events); agy prices nothing, as it is quota, not
money. `max_price_usd` is passed to Vibe only.

Hermes takes the prompt as its argument, so the run directory keeps `prompt.md`
for the record rather than for the launch. It writes its own usage to
`usage.json`: `estimated_cost_usd`, the token counts, `model`, `provider`,
`api_calls` and whether it `completed` or `failed`. The gateway reads that file
for the run's tokens and dollars, so a Hermes run is metered from what Hermes
itself priced; a run whose usage file is missing or unreadable counts as zero
tokens and zero dollars, and one Hermes reports as failed is a failed run with
`reason: "failed"`. Hermes loads the working directory's own rules and memory,
so the run carries `AGENT_KIT_DELEGATION=1` and nothing else.

The gateway appends a short instruction to the caller's prompt: end the answer
with a line `SUMMARY:` followed by at most `summary_max_chars` characters
summarising the result. The result's `summary` is that text, cut at the limit;
when the delegate wrote none, it is the last `summary_max_chars` characters of
its final answer.

The result is `{"status":"ok"|"failed","run_id","workflow","client","model",
"family","mode","tokens":{"input","output","cached"},"cost_usd","output_path",
"summary"}`, plus the `cleanup_warning` above when it applies, and a failed
run adds a `reason`: `timeout`, `parse-error`, `exit-<n>`, `rate-limited`,
`auth`, `launch-failed` (the client could not be started at all),
`denied-action` (Antigravity was denied an action), `client-error` (the
client's own output reports an error), `failed` (Hermes' own usage report
counts the run as failed) or, for a writing run, `check-failed`,
`check-output-failed`, `stage-failed`, `no-changes` (the delegate changed no
file, so the check was skipped) or `worktree-git-tampered` (the
delegate rewrote its worktree's `.git` pointer, git directory or branch; see
`writing-runs.md`). `rate-limited` and `auth` are what the
client's own error channel — its stderr, the error its structured output
carries, or its exit code — said, never the delegate's answer, and they are
what `usage` reads afterwards to report the client unavailable. The raw output
is kept either way. A client at or above `plan_warning_ratio` of a plan window
adds `warnings` to the result, the same lines `usage` prints for it.

What a writing run's sandbox can reach of git: the worktree itself, which holds
the `.git` pointer file, is writable, so a delegate can rewrite the pointer.
The worktree's git directory (`<common>/worktrees/<name>`) is mounted read-only,
except for a Codex writing run, which may write it, the repository's `objects`
and the refs and reflogs of the `gateway` branches (never the owner's refs,
`packed-refs`, `info`, `config` or `hooks`). None of it is trusted: the gateway
runs git against a copy of the git directory it keeps outside every grant
(`<common>/model-gateway/git-seals/`), and checks the pointer, the git directory's
`commondir`, `gitdir` and `config.worktree` and the object store's alternates
before and after every git call (`worktree-git-tampered`; see
`writing-runs.md`), instead of relying on the mounts alone.

A run with a `repo` keeps its directory in that repository's git common
directory, `<git common dir>/model-gateway/runs/<run_id>/`, so a worktree's
runs sit with the repository's; an inline run keeps it in
`$XDG_STATE_HOME/agent-kit/model-gateway/runs/<run_id>/`, else
`~/.local/state/agent-kit/model-gateway/runs/<run_id>/`. It holds `prompt.md`,
`input.json`, `output.json` (the client's full output), `stderr.txt` (what the
client printed on stderr, written for every launched run, empty when it printed
nothing), `events.jsonl` (below) and `result.json`, and a writing run's
`check-output.txt`. `run_id` is a UTC timestamp plus a short
random suffix. `output.json` and `stderr.txt` grow while the client runs, as
the gateway reads its pipes, and are rewritten whole when it ends.

Every launched run's result says how the client's process ended:
`exit_code` (`null` when a signal ended it or it never started), `signal`
(`SIGKILL`, only when one ended it), `stderr_tail` (the last 4 KB of its
stderr, `""` when it printed none) and, when the run failed, `failure`:
`kind` and one line of `reason`, plus `output_tail` (the last 2 KB of its
output) when its stderr was empty. The kinds are `spawn-failed` (never
started), `signalled` (a signal ended it, or the gateway was stopped and
stopped it), `timed-out`, `sandbox-denied` (its stderr says the sandbox
refused something; the sandbox's own denial log is not captured),
`harness-error` (it ran and failed by its own account: the error its output
carries, else the last line of its stderr, else the exit code) and
`gateway-error` (the gateway stopped before the result was written). Read
`failure` before retrying by hand; `reason` stays the slug the retry and the
climb read.

The client starts as the leader of a process group of its own. Its time limit
sends SIGTERM to the whole group, and SIGKILL five seconds later; what it
leaves running in the group when it exits is killed. A gateway stopped with
SIGINT, SIGTERM or SIGHUP while a client runs passes the stop on to the group,
writes the run's result and starts no further launch.

## Interactive launchers

Setup installs six launchers beside `model-gateway`, one per client:
`claude-sbx` (the work account), `claude-personal-sbx` (the personal profile's
own login), `codex-sbx`, `opencode-sbx`, `vibe-sbx` and `vibe-study-sbx` (the
Study account's key). Each is `model-gateway shell <client> "$@"`, so it takes
the same words whichever client it runs:

```sh
claude-sbx [--new] [--net REACH] [--allow HOST]... [PATH] [-- ARGS]
```

`--new` remakes the sandbox, `--net` sets the reach (`packages`, the default, or
`proxy-only`: a session never gets the open web), each `--allow` adds a host,
`PATH` names the workspace (the repository's root when it is in one), and every
word after `--`, or the first word that is no flag of these, goes to the client
unchanged. The exit code is the client's own.

A launcher refuses, with the reason and nothing made:

- without a terminal on stdin and stdout: the launchers are yours, and an agent
  uses `model-gateway run`, whose sandbox is removed when the run ends;
- in a workspace that is your home, holds it, or is inside `~/.claude`,
  `~/.vibe`, `~/.codex` or `~/.config`;
- in a nedap repository (a `nedap` remote, a NedapISEP one, or a checkout under
  `~/Projects/nedap`) for every launcher but `claude-sbx` and `codex-sbx`, the
  work account's two;
- with `--net open-web`, with `AGENT_KIT_SANDBOX` naming anything but `sbx`,
  with an `sbx` that is missing or signed out, and for a client whose login the
  gateway cannot read (`claude`, `claude-personal`, `vibe`, `vibe-study`) or an
  OpenCode model no LiteLLM route carries.

The sandbox persists per workspace. It is named
`ak-<family>-<12 hex of the workspace's real path>`, so a workspace gets one per
client family (the two Vibe launchers share one, and one Vibe home) and a second
launch in the same workspace starts in it again. Its mounts, hosts and reach are
compared with the record it was made with
(`<state>/shell/<name>/launch.json`), and a session that would run under other
rules is refused rather than started under the old ones; `--new` removes it and
makes it again. It is not `mg-*`, so `sandbox prune` leaves it alone, and nothing
removes it but `--new` and `sbx rm`.

Inside, the client's own approvals are off: Claude Code gets
`--dangerously-skip-permissions`, Codex `--dangerously-bypass-approvals-and-sandbox`,
Vibe `--approval-policy auto-approve`, and OpenCode a config that allows its
tools. The microVM is the boundary.

What a session does not get: your MCP servers (none is mounted, and Vibe's own
are off as every Vibe run's are), Shared Memory or Private Memory, the hooks and
the skills of your agent homes. What the client reads of your configuration is a
seed directory the host fills and mounts read-only, which the sandbox copies to
its own disk. `.git/hooks` and `.git/config` are read-only inside the written
workspace, so a file planted there is never what your machine runs next.

### Proof against a real sbx

The six launchers are otherwise tested against a fake `sbx`: that proves what
the gateway asks for, not that a real sbx honours it. `scripts/sbx-smoke.sh`
starts each launcher for real, in a scratch git repository of its own, under a
pseudo-terminal (`script -q`, since a launcher refuses without one), with a
client command that writes `sbx-smoke-wrote.txt` into the workspace, tries
`https://example.com` and exits. It then checks that:

- on every start, the file is there, and the client's own request was refused (a
  non-zero curl exit, and not the 126 or 127 of a client image that has no curl);
- the sandbox refuses the script's own request, made through `sbx exec`;
- `.git/hooks` is read-only inside the written workspace: a `touch` there fails
  inside the sandbox and leaves nothing on the host;
- a second start in the same workspace reuses the sandbox: it adds none, and a
  mark an earlier session left in the sandbox's own home (`~/sbx-smoke-mark`)
  is still there;
- `--new` makes the sandbox again, under the same name: the mark is gone.

Run it by hand on a machine whose `sbx` is signed in; no CI job does, since it
takes a signed-in sbx and the clients' own logins. Every launcher is three
sessions — a first start, a second, and `--new` — and each runs the same client
command again after removing those files, so a start that ran nothing fails
instead of passing on the last one's. A few minutes per launcher:

```sh
scripts/sbx-smoke.sh                       # all six launchers
scripts/sbx-smoke.sh --client vibe --keep  # one of them, leaving it all behind
scripts/sbx-smoke.sh --dry-run             # what it would start, starting nothing
```

`--client NAME` narrows it, repeatable, and takes the launcher name with or
without `-sbx`. A launcher that is not installed, or whose login this machine
does not hold (the file or keychain item the gateway itself reads, or for
OpenCode the model its config names, checked for presence only), is skipped and
named in the summary: a launcher that refuses before it makes anything proves
nothing about sbx. Everything the run makes is scratch — a temporary directory
of repositories, and the `ak-*` sandboxes those workspaces got. A launcher whose
checks pass has its sandbox removed as the run goes on; one whose check fails
keeps its sandbox and its workspace, and the summary names both and the `sbx rm
--force` that removes it. `--keep` keeps them all. A client that did not do as
it was told is a failure that names its session log: that log is the one to
read.

What this proves is sbx's side of the launchers: its flags, its client images
and its mount rules. It is not a substitute for the launchers' own tests, which
stay where they are.

