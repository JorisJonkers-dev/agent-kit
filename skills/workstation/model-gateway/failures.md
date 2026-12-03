## When a delegation fails or cannot start

A delegation does not come straight back when it fails. It is retried, climbs
to a stronger model, and swaps a client that cannot start, all inside one `run`
call, and every step is a run of its own with its own run id, run directory and
ledger line. `"escalate": false` turns all of it off; `max_attempts` (default
3: the first attempt, the retry, one climb) is how many runs a delegation may
make in all.

- **A delegation without its rating, and a model rated above it.** `run` and `batch` refuse an input whose
  delegation carries no `rating` with `rating-required`, before anything is launched, retried or reserved; a batch
  names the delegation to rate. A model whose tier is above the task's rating is refused with `over-tier` unless the
  input says what the rating could not see in `over_tier_reason`. Neither is a failed run: the fix is in the input
  (run.md, "Rating the task"), not in the model's answer, so nothing was spent.
- **A failed result** is a run whose status is `failed`: a timeout, output the
  adapter cannot parse, a non-zero exit, or a writing run whose check failed.
  Refusals (`policy-refused`, `provider-not-allowed`, `cap-exceeded`,
  `budget-exceeded`, `no-grant`, `no-estimate`, `workflow-ended`,
  `gateway-mcp-in-sandbox` and the other error codes) are
  errors before anything is launched and are never retried. The raw or partial output stays in
  the run directory (`output.json`, `stderr.txt` and `events.jsonl`) beside the
  `reason` and `failure` in `result.json`.
- **`budget-exceeded`** is the workflow's own spend cap (`budget_usd`,
  run.md): the ledger's sum of the workflow's `cost_usd` has reached the cap, so
  the next run, retry, climb or repair round of it is refused, naming what the
  workflow spent and its cap. A run already in flight is not stopped: a repair
  round that finds the cap reached is not started, the run ends as it was going
  to end (`check-failed`, say) and its `repair.stopped` is `"budget-exceeded"`,
  with the refusal among its `warnings`. `workflow list` and `usage` show the
  figures. A workflow without a `budget_usd` is held to no such cap, as before.
- **Repair.** A writing run that asked for `repair` (writing-runs.md) first
  puts a failed check, a delegate that changed no file, a change that does not
  meet the run's `expect`, or a dropped run right inside the same attempt: it
  resumes the client's session (or starts a new one
  on the same worktree) with the failing stage's errors, up to `max_rounds`
  rounds, before the failure reaches the retry below. The result lists the
  rounds. A check that fails the way it failed the round before ends the loop
  with `repair.stopped:
  "no-progress"` (the run's `reason` stays `check-failed`); an `advisor` adds a
  strong model's advice to the next prompt, and its failure is a warning, never a
  failed run (writing-runs.md). `advisor-needs-account` refuses an `advisor` that
  names neither `claude` nor `claude-personal`.
- **Escalation ladder.** A writing run whose `escalate` is an object
  (writing-runs.md) moves up a ladder of models on one worktree, one attempt
  per model, instead of the retry below. Two codes refuse it before anything
  runs: `claude-account-required` (a Claude step names neither `claude` nor
  `claude-personal`, and the run set no `account`) and `no-ladder-step` (policy,
  the caps or the client refuse every step in the window; the message lists each
  reason). A step that is refused on its own is listed as `refused` and skipped.
  Inside a `batch` the ladder is refused with `ladder-in-batch` (batch.md says why).
- **`no-changes`** is a writing run whose delegate finished without changing a
  file: it did nothing, so the check is skipped instead of passing on the
  untouched base. A run with `repair` resumes the delegate once with "You ended
  without changing any file, so nothing was done. The task needs changes to the
  files: do it now, then end." (two such rounds in a row stop with
  `repair.stopped: "no-progress"`), and `"allow_no_changes": true` accepts an
  empty diff and runs the check as it always did.
- **`brief-unmet`** is a writing run whose staged change does not do what the
  caller's `expect` asked (writing-runs.md): a `changed` glob with no staged
  file behind it, or a file the change adds that matches a `not_added` glob. The
  message in `brief_unmet` names each glob it missed and each file it added that
  it must not, and no check is run: it would pass on a change the caller already
  knows is the wrong one. A run with `repair` takes it like a failed check (under
  `on: ["check-failed"]`) and puts that message in the next round's prompt; two
  rounds that miss it the same way stop the loop with
  `repair.stopped: "no-progress"`.
- **`worktree-git-tampered`** is a writing run whose delegate rewrote its
  worktree's `.git` pointer, a file of the worktree's git directory that names
  another directory, the object store's `objects/info/alternates`, or its own
  branch (deleted, or no longer descending from the run's base commit). Whichever
  git call noticed it, it is never retried or climbed: nothing was staged, no
  check ran, and the worktree is kept for inspection (`worktree_error` says what
  changed). Remove it with `worktrees clean`; do not run `git` inside it.
  **`worktree-git-unrecorded`** is the same refusal for a path the gateway
  recorded nothing for. **`git-too-old`** is a refusal before the worktree is
  made: the git on `PATH` is older than 2.40.
- **Retry.** The first failure is retried once on the same client model. The
  retry's prompt is the caller's prompt plus `A previous attempt failed:
  <reason>; <the last 1,000 characters of the check's output for a failed
  check (the stage that failed, for a staged check), else of the client's stderr, else of its output>`. A writing run's
  retry gets a fresh worktree; the failed one is kept like any other until the
  workflow ends.
- **Climb.** A second failure moves to the next stronger subsidised model: a
  catalogue `tier` higher than the failing model's, whatever the failing
  model's own cost class, in the repository's permitted list (the family
  allowlist and the visibility rules, through the data policy above), never a model
  the machine disabled, ordered by tier and then catalogue order. It never
  moves into a metered class (a metered-personal run climbs only to a
  subsidised model, and a metered-employer model is never a climb target at
  all), and never to a model the catalogue gives no tier. A model with no
  catalogue tier is never climbed to or swapped to, and is retried once and
  then returned, because there is no way to say which model is stronger. A
  climbed model that fails is retried once, then climbed from again. When no
  stronger model is left, or `max_attempts` is spent, the last result comes
  back with `"escalation": "exhausted"`. An attempt whose client could not
  start does not count toward `max_attempts`, though it is listed in
  `attempts`.
- **Fall-through.** A client that cannot start is swapped for another
  permitted client model of the same cost class whose tier is at least the
  requested model's. Cannot start means what `usage` reports as
  `unavailable` or `unable_to_start` for the client (not installed, signed out,
  a plan window at 100%, a recent rate-limit or auth error), or a run whose
  `reason` is `launch-failed`, `rate-limited` or `auth`; a swap is not a retry
  and does not use the retry. A metered-employer model is in that pool only
  while a live grant covers the workflow, so a Codex model is swapped in only
  when the owner allowed it; `no-grant` and `cap-exceeded` are refusals, which
  no attempt ever retries. The gateway never moves into a costlier cost
  class on its own: when no client model of the cost class can start it
  returns `{"status":"unavailable","workflow","client","model","message",
  "reasons":[{"client","model","reason"}],"attempts":[...]}`, exit 0, and the
  orchestrator decides. That `unavailable` is only for a delegation no attempt
  of which ever ran: when an earlier attempt really ran and failed and a later
  one cannot start with nothing to swap to, the last real result comes back
  instead, with `escalation: "stopped"` and `stopped_reason` naming what the
  next attempt could not start with. In a `nedap` repository nothing is
  permitted unless this machine opts in, so nothing is started there at all;
  with the opt-in, only `codex` (under a live grant) and `claude` models are,
  and a delegation never moves to any other client.

- **The family is binding by default.** The model a delegation names fixes its
  family, and the retry, the climb and the fall-through stay inside that family.
  A delegation that no model of its family can answer ends failed (or
  `unavailable`, whose message says the family is binding) with its cause; it is
  never answered by another family. This is the default for every delegation
  because a caller who names a model almost always wants that family's opinion
  (review, critique, second opinion), and an answer from the orchestrator's own
  family defeats that. `"family_binding": false` lets the gateway move to another
  family. When it then does, and the delegation really moved (an attempt
  before the answer, or a client passed over), the summary of the answer
  opens with a line naming both models and the cause (the whole summary is
  still cut at `summary_max_chars`), for example `escalated from
  vibe:mistral-large (model-unavailable) to claude:claude-opus-5`; a run that
  answered on its first attempt, or on a retry of the same model, has no such
  line. A batch report shows the same line in that delegation's summary.
- **A free-only request stays on free models.** A request that names a free-only
  client, a `free/<model>` address or any model the cost data marks free never
  climbs or swaps into a client that bills, whatever fails (a failure, a
  timeout, a rate limit, an unavailable model, a client that cannot start);
  it still moves from one free model to another. Without a free model left
  the last result comes back with `stopped_reason` saying why it failed and
  that `"escalate": true` is what allows a billed client, and `alternatives`,
  the free `{client, model}` pairs the policy still allows. Only an explicit
  `"escalate": true` lifts this; `auto/<model>` is not free-only.

- **A free model its provider refuses.** A free model the catalogue marks free
  can still be refused upstream: the provider will not serve its free credit
  until billing is set up (`To use free AI Gateway credit, add a credit card in
  the Vercel dashboard`, a 402 or "payment required"). The client reports it as an
  auth failure, but retrying cannot help, so the run's `reason` is
  `model-unavailable`, not `auth` (unless the same answer names a limit or a
  reset, which makes it `rate-limited` with that reset), its `failure.reason`
  (kind `provider-refused`) and the ledger line's `detail` say it in one short
  fixed sentence and the HTTP status (`the provider refused free use: the
  provider requires a payment method for free use (HTTP 402)`), never the
  provider's own line, which can carry paths, hosts, ids and keys. Any 402, or a
  recognised billing phrase, stands for one hour (`unavailable_until`, a record
  that lapses by itself). Until then `models`
  leaves it out, naming it under `skipped` and `model_status` as `provider-refused`
  with those words, a run held to a profile (`run --profile`, `plan`, a batch
  delegation) leaves it out the same way, the next delegation moves to another model of its profile, and
  a profile that has none left says so in its `profile-refused` or `unavailable`
  message (one line per model, with the reason). A plain refused login or key is
  still `auth`.

The result of a delegation is the last run's result plus `attempts`, a short
list of `{run_id, client, model, status, reason?}` in order (one entry when
nothing went wrong, or with `escalate: false`); `skipped`, the client models
passed over because they could not start; `escalation: "exhausted"` as above;
and, on a retry or a climb, `attempt` (its place, 2 and up) and `attempt_of`
(the first run's id), which each such run's ledger line carries too. A later
attempt the gateway refuses (the workflow ended meanwhile) ends the delegation
with the last result, `escalation: "stopped"` and `stopped_reason` naming the
refusal. The first attempt's refusals are errors as always.

## Web tools in a Vibe run

Vibe does not expose `web_search` and `web_fetch` directly: a headless run
reaches them through `search_tool_functions`, which loads them on demand.
`--enabled-tools` removes `search_tool_functions`, so a run that names a web
tool in `--enabled-tools` has no way to the web and used to stall without
saying why. The gateway now refuses such a Vibe run before its first model
call: a non-zero exit, `code: "extras-not-supported"`, and a message naming the
tool (`vibe cannot enable the web_fetch tool: ...`). Nothing is launched.

Through the gateway, leave the `tools` extra unset: the launcher then passes no
`--enabled-tools`, so Vibe keeps its default tool set including the on-demand
web tools. The gateway has no extra that passes `--disabled-tools`.

Workaround when running Vibe directly (outside the gateway): keep Vibe's
default tool set and remove the tools the run must not have with
`--disabled-tools`, for example
`vibe -p "..." --model <alias> --disabled-tools bash --disabled-tools write_file --disabled-tools edit --disabled-tools run_typescript --auto-approve`.
With that, `web_search` and `web_fetch` work. A delegation that needs the web
through the gateway can instead go to a client with its own web access.

## The gateway's own MCP server in a delegate (`gateway-mcp-in-sandbox`)

A delegate never gets the `model-gateway` MCP server: one that could call the gateway could start runs of its
own, escape the data policy and the caps, and recurse. The gateway removes the entry from every client config it
prepares for a run (the copy of Vibe's `config.toml`, and any other config in the run's home, in an `sbx`
sandbox or on the host). A run is refused with `gateway-mcp-in-sandbox` before the client starts when it
attaches a server named `model-gateway` (or one that starts `model-gateway mcp`) in `mcp_servers`, when a prepared
config still names the server after the strip (for instance as an inline array it cannot cut apart), or when the
environment prepared for the client carries it. Nothing was reserved or started; remove the entry from what you
passed, or from the config the message names, and run again. The server is recognised by what it starts, not by
its entry name: a start of `model-gateway mcp` through a wrapper (`sh -c`, `env`, `npx`), a path, a link or a
renamed copy of the binary is the same server. The MCP server itself exits with the same code when
`AGENT_KIT_DELEGATION` is set, and also when it finds it is inside a run: the run's directory carries a marker
file, found from any directory the environment or the working directory names, or a gateway running delegations
is among its parent processes, so unsetting the variable does not give a delegate the server.

Through the MCP tools, a `run` or `batch` the gateway refuses in its first moment returns the refusal as the tool
error; one refused later shows as `result` with state `refused` and the code and message. A started program that
crashes before it writes anything is `start-failed` with what it wrote on stderr.
