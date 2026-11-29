## Automatic steering

`steering` on a `run`, or on a `batch` as the default of its delegations, lets
the gateway cancel a run that is stuck and start a follow-up run with a
corrected prompt. It is off unless the input has a `steering` object, and it
makes no model call (ADR-0021; part 2 of #1016, messages during a run, is not
built).

```json
"steering": {"max_followups": 2, "max_seconds": 1800, "max_usd": 1.0,
             "rules": {"stall": {"after_s": 240}, "repeat": {"calls": 5}, "failure": {}}}
```

- The three limits are required: `max_followups` (1 to 5), `max_seconds` and
  `max_usd` (above 0) for the whole chain, the first run included. `rules` is
  optional; leave it out for all three at their defaults, or name the ones you
  want. `"enabled": false` is the same as leaving `steering` out.
- `stall` fires after `after_s` seconds with no output (default 240, least 30).
  `repeat` fires on `calls` identical tool calls with identical results in a row
  (default 5, least 3). `failure` fires on a failure a retry can fix (not a
  refusal, a cancel or a client that cannot start), and only when the retry and
  climb did not handle it: the run has `escalate: false` or is free-only. The
  retry wait, free fallback, retry, climb and swap always run first; each
  failure is handled once.
- A rule never acts on a client whose events cannot show what it needs. The
  result's `steering.rules` lists each rule as `active` or `unsupported`, with
  the reason: Codex is unsupported for all three, a client with no event adapter
  has no `repeat`. All other clients support all three.
- The follow-up is the same client, model, mode, profile and policy, checked
  again as any run is, and never wider: it never sets `escalate`. Its time limit
  and `max_price_usd` are cut to what is left of the chain. Its prompt is your
  task, the rule that matched and a bounded summary of the last tool calls, the
  last message and stderr. That text is redacted for secrets and fenced as
  untrusted data, not instructions.
- Every limit is checked before a follow-up starts. A run whose cost is unknown
  and that is not on a free client is charged its own `max_price_usd`, or the
  whole `max_usd` when it has none, so a run with no cap uses up the budget.
- A follow-up starts only after the old run's process group and sandbox are
  confirmed gone (`sbx ls` no longer lists it); otherwise the chain ends with
  `stop-unconfirmed`. A group is signalled only when the client's start time,
  recorded in its `process.started` event as `start_id`, still matches the
  process that holds the id; a log without one, or one that cannot be read,
  gets no signal and no follow-up. A cancelled write run keeps its worktree and its
  uncommitted work, untouched. The follow-up of a write run gets a new worktree
  and branch off the same base and does not inherit the files; its prompt names
  the kept worktree.
- `cancel` on any run of the chain stops the whole chain, also when it races a
  follow-up: nothing starts after it.
- State is `steering/<chain>.json` in the state directory. After a restart, a new
  `run` with `"steering": {"chain": "<id>", ...}` joins the chain as a follow-up;
  the limits come from the file, and a chain that ended, was cancelled or spent
  a limit is refused with `steering-limit`.
- The run's log gains `steer.matched`, `steer.followup`, `steer.started` and
  `steer.stopped`; `status RUN` shows the chain: rules, follow-ups used and left,
  seconds and dollars left, the last rule and action, and how it ended. The
  `run` result has the same as `steering`. A `batch` result does not; read
  `status`.
