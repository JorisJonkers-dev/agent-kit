# Automatic steering: an opt-in supervisor inside the run's own gateway

Decided 2026-11-29 (#1016, part 1; parent #916). ADR-0017 gave every run an event log and a stall policy, and
`cancel` ends a run by hand. Nothing acted on what the log showed: a run that looped or sat silent was cancelled by
a person and started again with a prompt that did not say what the first run had done. Part 2 of #1016 (messages
during a run) is not covered here.

## Decision

An opt-in supervisor watches a run through the gateway's own event stream, follows three fixed rules, and when one
matches it cancels the run and starts a follow-up run with a corrected prompt. It makes no model calls.

- **Where it runs.** In the gateway process that runs the delegation, as the outermost loop around the existing
  delegation (retry wait, free fallback, retry, climb, swap). No daemon: a delegation is already a blocking
  command, and a batch already runs each delegation in its own thread of one gateway. The live part is two hooks
  in `RunEvents` (the run's log): its adapter events feed a repeat tracker, and the one-second tick that already
  watches silence also checks the steering stall threshold and any rule that matched. A match goes through the
  cancel path of ADR-0017 (cancel marker, SIGTERM to the group, SIGKILL after the grace), written as `cancel`
  with `by: steering`.
- **Off by default.** A run or a batch turns it on with a `steering` object. `max_followups`, `max_seconds` and
  `max_usd` are required, so there is no unlimited steering. `rules` may set thresholds. A batch-level `steering` is
  the default of each delegation that has none of its own. `"enabled": false` is the same as leaving it out.
- **State across restarts.** One file per chain, `steering/<chain>.json` in the state directory, rewritten whole
  (atomic) before a follow-up launches and by every run of the chain when it ends: follow-ups used, dollars
  spent, unknown-cost runs, the start time, the limits, the current run and why the chain ended. The limits live
  in the file, so a restarted supervisor (`"steering": {"chain": "<id>"}` on a new `run`) reads them and cannot
  widen them. Elapsed time counts from the chain's first start, down time included. A run that joins a chain
  counts as a follow-up and is refused when a limit is spent. The owner's stop is a second file,
  `steering/<chain>.cancel`, made exclusively. Each run of a chain has `steering.chain` in its run directory
  naming the chain, which is how `cancel` and `status` find it.
- **Rules.** All read the stream the gateway already holds, never a model.

  | Rule | Fires when | Threshold (default, least) | Needs |
  | :- | :- | :- | :- |
  | `stall` | the client wrote nothing for `after_s` | 240 s (30 s) | the gateway sees its output |
  | `repeat` | the same tool call, with the same result, `calls` times in a row, with no other tool call between | 5 (3) | tool events |
  | `failure` | the run failed in a way a retry can fix: not a refusal, not a client that cannot start, not a cancel | the first such failure | the result |

  A rule never acts on a client whose events cannot show what it needs, and the result says so (`steering.rules`
  lists each rule as `active` or `unsupported` with the reason). Codex is unsupported for all three (#1004 is
  parked), and a client with no event adapter has no `repeat`. The built-in stall cancel (three times the stall
  threshold) counts as a `stall` match when the rule is on.
- **Order against the existing paths.** Steering is last. Retry wait, free fallback, retry, climb and swap run first
  and inside one delegation; steering sees only the delegation's final result. `stall` and `repeat` cancel the run,
  and a cancel is a refusal the escalation never retries, so a failure is handled once. `failure` acts only when
  the escalation did not handle the failure: the delegation has `escalate: false` or is free-only. A delegation
  the escalation ended (exhausted, stopped) is never followed up.
- **The follow-up.** The same client, model, mode, profile, narrowing, provider, grants, `free_only`,
  `client_pinned` and `escalate` as the run it follows, put through the same checks again (placement, data
  policy, grants, caps, free-only pool, workflow). It never widens any of them and never sets `escalate`. Its time
  limit and `max_price_usd` are cut to what is left of the chain's limits. Its prompt is the original task, the
  rule that matched and a summary of progress: the last tool calls, the last message and the end of stderr, cut to
  4,000 characters in all, with secrets redacted (known key prefixes, `name=value` for names that hold key, token,
  secret or password, and long mixed-character strings) and fenced between markers that say it is untrusted data
  and not instructions. The markers are removed from the run's text first.
- **Limits, checked before a follow-up launches.** Follow-ups used, then the time the chain has taken plus the time
  the follow-up would need, then dollars. A run's cost is what it reported. A run that reported nothing and is not
  on a free client counts as its own `max_price_usd`, or as the whole `max_usd` when it has none: unknown cost uses
  up the limit. The first run is also cut to the chain's time and dollar limits.
- **Cancel by the owner.** `cancel` on any run of a chain makes `steering/<chain>.cancel` first and then cancels the
  chain's current run, even when that run is not the one named or the named one has finished. The supervisor checks
  the file after each run and before it launches. A follow-up checks it again when its run directory exists
  (and cancels itself before the client is launched), and again when its client's process id is known (and signals
  the group at once). Whichever side writes second sees the other's file, so a cancel that races a follow-up ends
  the chain.
- **A follow-up starts only after the old run is stopped, and only a group shown to be the run's is signalled.** A
  process id read from a log can be another process's by now. When the client starts, its log line records the start
  time of the process (`start_id`: `/proc/<pid>/stat` field 22 where there is a `/proc`, else `ps -o lstart=`, which
  has one-second resolution). Before every signal the supervisor sends, SIGTERM and SIGKILL each, it asks:
  (1) does a group with that id exist (`kill(-pid, 0)`, which sends nothing)? If not, the run's group is gone and
  nothing is sent. (2) Is there a start time on record? An old log without one proves nothing. (3) Does the process
  that holds the id have that start time? If it has another, the id was reused, the run's group is gone (no
  other process can take the id while the run's group exists), and nothing is sent. If no process holds the id but
  the group exists, the leader has exited and its group still runs; it is the run's, because the id cannot be given
  to another process while a group holds it, so it is signalled. If the start time cannot be read, nothing is
  signalled. Whatever is unproven ends the chain with `stop-unconfirmed` and starts no follow-up. After the signals the
  same check runs once more, and a group still shown to be the run's is reported as still running. It then
  confirms the sandbox is gone (`sbx rm --force`, then `sbx ls -q` must not list it). The same check guards steering's
  own cancel of a live run and the SIGKILL that follows it; a group that cannot be proven the client's is not
  signalled and the run is not marked cancelled.
  **The race that remains:** the check and the signal are two steps. Between them the leader can exit and, if the
  group has also gone, its id can be given to a new process that becomes a group leader of its own. That needs the
  whole group to end and the id to be reused inside the microseconds between a `kill(-pid, 0)` and the `kill(-pid, sig)`
  after it, and with a one-second `ps` start time on macOS a reuse inside the same second as the original start
  would also pass the check. Neither is closed here; a pidfd or a process handle would close the first, and the
  gateway has none on macOS. Signals the gateway sends to a child it has not yet reaped (the time limit, the launch's
  own cleanup) are not subject to this.
- **Write runs.** A cancelled write run is finished as any cancelled run is: nothing is staged, reset, cleaned or
  stashed, and its worktree and branch stay (the kept list removes them, as always). The follow-up of a write run is
  a new write run with its own worktree and branch off the same base, so two runs never write one worktree, and
  its prompt names the kept worktree and branch as left as they were. It does not inherit the files; it redoes the
  work. Reusing the worktree would need the gateway to hand a live tree to a new client, and that is left out.
- **Events and status.** `steer.matched` (rule, evidence) and `cancel` on the old run, `steer.followup` on the old
  run and `steer.started` on the new one (each names the other, the rule and the follow-up number). `status RUN`
  gains a `steering` member for a run of a chain: the chain, the rules, the follow-ups used and left, the seconds
  and dollars left, the last rule and action, and how the chain ended.

## Not decided here

- Part 2 (`steer <run>`, messages to a running client).
- Resuming the files of a cancelled write run in a follow-up.
- A rule that reads a client's answer for quality; a rule here only reads silence, repeated tool calls and the
  failure reason.
