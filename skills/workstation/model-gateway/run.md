## The `run` command

`run` hands one task to one client model, read-only or writing, and reports
what came of it. It prints one JSON object on stdout and exits 0, whether the delegation
succeeded or failed; only a refusal is an error, and it prints
`{"status":"error","code":"<slug>","message":"<one line>"}` and exits 1.

```sh
model-gateway run --json '{"workflow":"review","client":"vibe","model":"mistral-large-latest","mode":"read-only","prompt":"Review src/app.ts","repo":"/path/to/repo","rating":{"tier":"routine","reason":"one file, read once"}}'
model-gateway run --input <file.json>
```

The input is `workflow`, `client`, `model` (an alias `models` listed), `mode`,
`prompt`, and optionally `repo`, `carries` (`{"code":bool,"history":bool}`,
only for an inline run), `data_scope` (`"public"`: a read-only run with no `repo` states that its
prompt holds only public material, which lets it reach the free route; a `repo` that is not public
refuses it, see `policy`), `time_limit_s` (default 900), `max_price_usd`, `budget_usd` (a
cap on the whole workflow, see "A workflow's spend budget" below) and
`provider` (which a Hermes run must name, and which this machine must allow),
`escalate` (default `true`; `false` turns off the retry, the climb and the
fall-through below), `family_binding` (default `true`; see below), `free_fallback` (default `true`:
a `free/<model>` run that finds no free copy falls back once to OpenCode's
`opencode/<model>-free`, reported in `fallback`, `available_again_in_s` /
`available_at` and `recommendation`; never for `client_pinned: true`, never
for a repository that is not public, independent of `escalate`),
`settings.retry_wait` (see "Waiting for a free model" below),
`max_attempts` (default 3), `headless` (a boolean that
changes nothing else: a run marked headless is refused and launched exactly
like any other), `tier` (see below), `free_only` (a boolean; see below),
`effort` (see "Setting the effort" below), `rating` (which every delegation a
caller sends carries; see "Rating the task" below) and `over_tier_reason` (the
reason a model above the rating may run it).
`free_only: true` refuses the run, before anything starts, with code
`free-only-refused` unless the model is `free` (the one definition above); it also turns off the retry,
the climb and the fall-through, so a free-only run never moves to another
model. A non-boolean is `invalid-input`.

A free-only request never reaches a client that bills by default. It is free-only
when it names a model on the free route (`litellm-free/free/<model>`), a `free/<model>` address (with or
without a harness prefix), an OpenCode `-free` model, or a profile or tier pick
that resolves to a free model; free is read from the cost data (the cost class,
the catalogue's flag), never from a list of names. Its retry,
climb and fall-through then stay among free models, in a free model of another
client too, and when none is left the result says why it failed and lists
`alternatives` (`{client, model}`, the free models the policy allows) beside
`stopped_reason`. Only `"escalate": true` in the input lets it move to a
client that bills; a default or a profile setting does not. `auto/<model>`
goes from free to paid by design and is not free-only.

A run may pin its harness with a model address in place of `client` and
`model`: `"model": "<harness>:<pricing>/<model>"` and no `client`, for example
`opencode:free/deepseek-v4.1-flash`. The harness is `opencode` (which
reaches the proxy as `litellm-<pricing>/<pricing>/<model>`); the proxy's own
address, `<pricing>/<model>`, reaches it unchanged and the proxy picks the
provider. The pricing prefix is `free`, `paid` or `auto`; an unknown one is
refused with `unknown-pricing`, and an unknown harness (`pi` is no harness any more) with `unknown-harness`, each naming
the ones there are.
A `<harness>:` address pins the run (`client_pinned: true`): the gateway never
swaps its harness, the free fallback included. Naming `client` and `model`
alone does not pin; set `client_pinned: true` to pin that way. The data policy,
the free-only rules and the repository's scope (public, `nedap`, private)
apply to a pinned run as to any other; a `nedap` repository is reached only by
`codex:<model>` and `claude:<model>`, and only once the machine opts in
(policy.md). No profile, tier or critique route may
name a provider's own model id on a provider's route; the ones that still do are
listed in `tests/address_audit.rs`, and the list can only shrink.

### Rating the task

Every delegation a caller sends carries the rating the delegate skill's rating step gives it: `rating` is
`{"tier": "trivial" | "routine" | "hard" | "frontier", "reason": "<one line: what makes the task that hard>"}`.
`run` and `batch` refuse an input without one before anything else, with code `rating-required` and the message
`rate the task first (the delegate skill's rating step): rating {tier, reason}`; a batch names the delegation that has
none. A malformed rating (a shape that is not an object, a tier the delegate skill does not name, a reason that is empty)
is `invalid-input`. The gateway's own calls — an advisor, a chain step, an escalation step, a free fallback — inherit
the rating of the run that makes them, so they are never asked for one.

A model whose tier is above the rating's is refused, with code `over-tier` and both tiers in the message, unless the
caller says what a rating could not see in `over_tier_reason` (a non-empty text): the caller knows things about the
model it picked that the rating step did not. A `profile` run is held to the tier of the model the profile resolves to,
and the gateway's own climb and free fallback to the tier of the model they move to: a climb above the rating stops the
delegation, with the refusal in `stopped_reason`. A chain's own step, each step of a `tier` run, is the chain's choice
and is never held to it, and a model the catalogue gives no tier is left to the other checks. The rating and any `over_tier_reason` are written on the
run's ledger line and on its result, as `rating` and `over_tier_reason`, so the owner can audit who rated what.

### Setting the effort

`effort` is the reasoning effort the run asks for, in the client's own word. A request without it launches
exactly as it always did and starts, reads and saves nothing for effort. `models` says, for each model, which
levels are known, which can be set now, and why not when none can (see `models`).

| Client | Option given | What is known today |
|---|---|---|
| `claude` | `--effort <level>` | Opus 5.5, Sonnet 5.5 and Haiku 5.5 accept low, medium, high, xhigh, max; a level can be set once the image's own help lists it |
| `vibe` | none | unknown: same |
| `opencode` | none | unknown: its variants are per model and nothing readable lists them |
| `agy` | none | unsupported: no sandbox can run it, so nothing can be set on it |
| `codex` | none | unsupported: out of scope, its launch is unchanged |
| `hermes` | none | unsupported: no option found in its help |

**An organization's limit can lower a level without a word.** Claude Code runs a level above an organization's cap
(an Enterprise per-role limit or the `maxEffortLevel` managed setting) at the cap, without failing, and the gateway
cannot see that limit. The record of a run shows what was requested and the option passed, never what the provider
used. The owner decided to allow every level a model declares and its image lists, knowing this; every `models`
result says it once, in `effort_notice`. A level that is missing from the image's own help is still refused.

Why the other clients stay unknown: a client's `--help` names the words it parses, not the words each model accepts,
and clients and proxies change a level without failing: LiteLLM's `drop_params` can drop the option for a model behind the proxy; Claude Code falls back to a lower level for
a model that lacks one. `off` is listed nowhere. The gateway never rounds, maps, drops or changes an effort.

Where `effort` is refused, always with code `effort-refused`:

1. Before anything is checked, reserved, started or spent, on what no program can change: a level the model does not
   accept (the error names the levels it accepts), a model whose levels are `unknown`, a client that takes none
   (Hermes, Antigravity), a model id that names another effort (`...-high` with `"effort": "low"`). Codex takes
   `low`, `medium` and `high`, passed as `-c model_reasoning_effort=<level>`. This comes
   after the data policy, the profile, the provider and the free-only checks, so an effort never relaxes any of them.
2. Then, after the grant and price checks that start nothing, and before any reservation, grant use, worktree, run
   sandbox or spend, the client's sandbox image is checked once per client and digest. A sandbox runs the image's
   client, not the host's, and an image tag does not say which version it holds. The sandbox backend
   (`AGENT_KIT_SANDBOX`) is selected first: an invalid value is refused with its own error before anything is asked
   of anything; `sbx-dry-run` starts nothing, makes no registry call, reads files only and writes nothing, and takes
   an effort into its plan only when a saved result already passes for the digest `sbx-images.json` records
   (otherwise it refuses and says a dry run makes no check); `sbx` makes the check.
   The check creates a throwaway sandbox from the digest-pinned image with `--pull missing` (a digest is
   content-addressed, so what runs is exactly the pinned image, and a digest seen for the first time is pulled by this
   create, before the sandbox exists), one empty directory as its only mount, `--skills off` (the default mounts a
   shared skills store), `--static-mcp none`, no credential, no env file and no stored sbx service secret (`sbx
   secret ls -g --json` must show none), and no network from its first moment: `--deny-network` for `**`,
   `0.0.0.0/0`, `::/0`, `host.docker.internal` and `localhost`. Per-sandbox denies beat every allow (ADR-0019).
   Before either program runs, `sbx policy check network --sandbox <name> --json --protocol <tcp|udp> <target>` is
   asked, read-only, for github.com (which the global policy allowed, so a deny shows the sandbox's rule beating an
   allow), example.com, example.com:8080, host.docker.internal, localhost:4000, 127.0.0.1:4000, 203.0.113.7 and
   2001:db8::1, each over both protocols. Each answer must be an explicit deny of that sandbox: exit code exactly 1,
   no timeout, one complete JSON object, `allowed` false, `context` `sandbox:<name>`, `deny_kind` `explicit`, and
   `action` and `target` the ones asked about (sbx answers `host.docker.internal` as `localhost:443`). This is sbx's
   policy engine reporting a deny: no connection is attempted, and it does not prove that every address or protocol
   (ICMP, DNS through the host proxy) is blocked. An sbx without `--deny-network` fails the create and the effort is
   refused; the create is never retried without it. The check then runs only `<client> --version` and
   `<client> --help` with a time limit and an output limit, and removes the sandbox and its directory whatever
   happened (a removal that fails is reported beside the error that came first, with the sandbox name). A sandbox or
   directory a crashed gateway left is found by name (`mg-<pid>-<time>`, and `model-gateway-effort-mg-<pid>-...`
   under the temporary root): the next real launch and the next check sweep both for pids that are gone.
   It passes when the help is a help (it says usage and names the client, is not empty and is not cut off at the
   output limit) and has the option's own entry (an entry whose flag column names it exactly, not the text found
   anywhere), the words that entry lists include the effort, and the version is at least the first the primary
   source names for the model (Claude Code model configuration: Opus 5.5 v2.1.280, Sonnet 5.5 v2.1.284, Haiku 5.5
   v2.1.293). The result is saved, atomically, one file per client and digest under the state directory
   (`effort-images/<client>-<hex>.json`: client, digest, version, option, whether the entry was found, the words
   listed, time, a format version and a check version). A missing, damaged, old-format or old-check-version
   record counts as not checked, so a parsing fix is made again for every digest. A check that could not be made
   (sbx failed, timed out, printed no readable version, an empty, cut-off or unrecognisable help, a network not
   shown closed) refuses this request, saves nothing, and the next request tries again. A batch makes each client's
   and digest's check once, before any delegation starts.
3. At the launch, the image about to run must be the digest a saved check passed for: an image refresh between the
   check and the launch, or a move to another client, is checked again or refused, and an unchecked digest is never
   launched with an effort.

`models` and `catalog` only read saved checks and start nothing: `image_check` is `not checked`, `passed` or `failed`.
A retry keeps the effort. An escalation, fall-through or free-fallback candidate is passed over, with the reason in
the result's `skipped` (or the `unavailable` result's `reasons`, prefixed `effort-refused:`), unless a saved check of
its image lets the effort through; no check is made for a candidate.

`--profile`, `--harness` and `--tier` take `effort` too. The gateway keeps the model it would have picked and refuses
the run clearly when that model does not accept the effort; it does not pick another model to fit it.

The Claude launch removes `CLAUDE_CODE_EFFORT_LEVEL` and `CLAUDE_CODE_EXTRA_BODY` (which can carry
`output_config.effort`) from the environment of a run that sets an effort, whether they came from the caller or the
run home, because the first applies before `--effort`. A run without an effort keeps its environment. Skill and
subagent frontmatter can also set an effort, and `--disable-slash-commands` is part of every Claude launch.

The run's record carries `"effort": {"requested": "low", "option_passed": "--effort low"}` in `result.json`, on
the ledger line and in the run's `effort` event, and `status` shows it. That is what was asked and what the client
was given. It is not what the provider used. A run without an effort has no such member anywhere.

### A workflow's spend budget

`budget_usd` caps what a whole workflow may cost, and the figure is read from the ledger rather than from the
caller's own tally: the sum of `cost_usd` over the workflow's run lines, so repair rounds, cancelled attempts and a
pricier model all count. `workflow start` takes it
(`model-gateway workflow start --json '{"name": "spec-293", "budget_usd": 5}'`, batch.md), and a run that starts a
workflow may name it instead. A workflow keeps the cap it took: a later caller that names another one is refused
(`invalid-input`, naming both) instead of moving the cap under the runs already counted against it.

Before any run, retry, climb or repair round of the workflow launches, the gateway sums those lines, and once the
sum has reached the cap it refuses with `budget-exceeded` and the figures:
`workflow spec-293 has spent $5.12 of its $5.00 budget: no run, retry, climb or repair round of it starts once the
cap is reached`. A run already in flight is not stopped: a repair round that finds the cap reached is not started,
and the run ends with `repair.stopped: "budget-exceeded"` and that line among its `warnings`.

`workflow list` shows every workflow under a cap with `budget_usd` and what the ledger says it spent (`spent_usd`),
and `usage` lists them under `budgets` (`{workflow, budget_usd, spent_usd}`), so the figures are read rather than
added up. Unlike `max_price_usd`, which holds one run, its rounds and its check, to what they may cost,
`budget_usd` holds every run of the workflow.

### Running by address

A run that names no `client` and whose `model` is an address (`paid/deepseek-flash`, `free/glm-flash`, `auto/deepseek-flash`,
`local/<m>`, a tier name such as `tier-review`, or `vibe:paid/<m>` and `opencode:paid/<m>` as filters) is walked as a chain
(docs/model-gateway/routes.md, ADR-0021). The planner picks the steps for the mode, the effort and the repository's data; the
runner launches step 1 and, when it cannot start, is refused its credentials (`auth`), fails to launch (`launch-failed`), has no such
model for the account (`model-unavailable`) or is rate limited (`rate-limited`, which a spent Vibe budget and a spent Go allowance
also read as), records it and goes on to step 2. A short wait the proxy names is waited out inside the step. Any other failure ends
the walk, since another route would not change it. A step whose client is not installed or is signed out, or that the machine's
provider list, the data policy, the effort or the caps refuse, is skipped with that reason. A metered step the catalogue gives no
price (`vibe-api` today) cannot be held to the caps and is skipped as `cap`. The model never changes between the steps of one address.
A run on `client` and `model` runs as before.

The result carries `chain`: `address`, `model`, `mode`, `effort`, every step in order with its `state` (`served`, `failed`,
`skipped`, `not-reached`), `reason` and `detail`, `served` (`step`, `client`, `account`, `cost_class`), `fell_through` and a one-line
`summary` (`paid/deepseek-flash: vibe-study (rate-limited) → vibe-plan (rate-limited) → go served`), which also opens the run's summary when the run fell through.
`status` shows the same `chain`, folded from the run's events. A chain with no step to try is refused (`no-step`) with its plan; one
whose every step was skipped at run time ends `unavailable` with the chain.

### Waiting for a free model

When every free copy of a model is briefly limited the proxy answers a 429
that names when the first is back (`... the first is back in 5s`). A run that
ends on such a refusal waits that time plus `margin_s` and runs the same model
again, at most `max_retries` times and `max_total_wait_s` seconds in all
(`settings.retry_wait`: 3, 60 and 1 by default; `0` for either turns the wait
off, and a machine file may set any of them). Each retry is a run of its own:
its `events.jsonl` starts with a `retry` event and its result carries a `retry`
object (`retry`, `of_run_id`, `reason`, `back_in_s`, `waited_s`,
`total_waited_s`, `max_retries`, `max_total_wait_s`). Other 429s, a refusal that
names no time and every other failure behave as before.

The order with the free fallback: a wait that fits is waited out and the same
model retried first (this holds for a pinned run too, since the model and the
harness do not change); a wait longer than what is left of the cap is not
taken, and nor is one after the retries are used up: the run then falls back
once to OpenCode's free copy as above (never for a pinned run). So a short
limit costs seconds on the same model, and a long one moves on at once.

A run may name a tier instead of a client and a model: `tier` (or `--tier T`), where `T` is one of the tiers the defaults
state (`tier-free`, `tier-vibe`, `tier-go-cheap`, `tier-strong-open`, `tier-review`). A tier is a chain the gateway
walks (`docs/model-gateway/routes.md`), so `tier` stands where `model` stands and the run is the same as one that names
the tier as its model; it is not combined with `profile`, `harness`, `client` or `model` (`invalid-input`).
`workflow` is required (`code: "invalid-input"`), and is a name: a letter or
digit, then letters, digits and `. _ : / @ -` only, at most 80 characters. Every
command that takes a workflow name holds it to that rule, because the name
reaches the shell command the gateway suggests. A run can go to `client:
"vibe"`, `"agy"` (Antigravity), `"claude"` (Claude Code), `"opencode"`,
`"hermes"` or `"codex"`, in `mode: "read-only"` or `"write"` (below); any other
client or mode is `code: "not-supported-yet"`.

Everything that can refuse the run happens before anything is launched:

- `rating-required` — the input a caller sends carries no `rating`: the task is rated first (the delegate skill's
  rating step). A batch names the delegation without one, and counts it a refusal of the whole plan.
- `over-tier` — the model is rated above the task's rating, and the input gives no `over_tier_reason`: pick a model of
  that tier, or say why this one may run it. A chain's own step is never refused this way.
- `nested-delegation` — the gateway sets `AGENT_KIT_DELEGATION=1` in every
  delegate's environment and refuses any call made under it, so a delegate
  cannot delegate on.
- `policy-refused` — the data policy (above) for `repo`, naming the rule. A run
  with a `repo` reads that repository, so it counts as carrying code and needs
  `may_send.code`; `carries.history` needs `may_send.history`. A run without a
  `repo` is inline-only: it works in a fresh empty temporary directory, never
  inside a repository, and `carries` may not claim code or history the policy
  does not allow.
- `unknown-profile` and `profile-refused` — the run names a delegation profile
  (below) the defaults do not state, or the profile refuses it, with the reason.
- `write-needs-repository` — a writing run names no `repo`.
- `provider-not-allowed` — a Hermes run must name a `provider`, and it must be
  one this machine lists in `clients.hermes.providers` (empty by default, so
  every Hermes run is refused until the owner names one). `openrouter` is
  refused whatever the configuration says, and so is a model id that starts
  with `openrouter/`, on every client: free models run only as `free/<model>`
  on OpenCode's `litellm-free` provider.
  OpenCode's own `opencode-go/<id>` provider names no LiteLLM proxy address,
  which the sandbox requires, so a run that names it is run as
  `litellm-opencode-go/<id>` when this machine lists that model (the result's
  `rewritten` and a `route.rewritten` event say so, and `models` lists only the
  LiteLLM name), and is refused naming it when it does not. An OpenCode model is named
  `<provider>/<model>`, and only the providers `clients.opencode.providers`
  names (default `["opencode-go", "litellm-opencode-go"]`, the second being the
  provider setup writes for the LiteLLM OpenCode Go route) are allowed; every
  other provider is refused, and so is `opencode/<model>`, OpenCode's
  pay-per-token Zen, even when the machine lists it: a run never reaches a
  pay-per-token model. The one exception is OpenCode's own free models, named
  `opencode/<id>-free` (an id ending in `-free`; a zero-cost one without the
  suffix, such as `opencode/big-pickle`, stays refused). They are cost class
  `free`, so they carry **public data only**: a public repository or inline
  public content, never a private repository. Only `opencode/deepseek-v4.1-flash-free`
  and `opencode/hy4-flash-free` keep nothing and train on nothing (tier
  `routine`); the others (`mimo-v2.6-flash-free`, `nemotron-3.5-lightning-free`,
  `nemotron-3.5-super-vl-free`, `beam-free`, `flint-40b-free`, `iceman-free`,
  `seaglass-alpha-free`, `tidepool-alpha-free`) may keep or train on prompts,
  are tier `trivial`, and no profile picks them, though a run may name them for
  public data. They work only through the OpenCode CLI, and OpenCode's quota
  is per IP address. Their sandbox reaches `opencode.ai:443` and nothing else,
  needs no sign-in (the run's home is bare, and the owner's `opencode.db` is not
  given to it). When
  every model OpenCode lists is on a provider the list does not name, `models`
  names `opencode` in `missing` with the reason instead of offering nothing.
- `workflow-ended` — the run names a workflow that ended, so its caps and
  grants lapsed with it (below).
- `no-grant` — a Codex run whose workflow no live grant covers. The message
  names the workflow and the `grant write` call that would add one. It applies
  to every mode, to every attempt of a delegation, and to a `headless` run.
- `cap-exceeded` — the run's estimate does not fit what its cap has left: the
  metered-personal caps for a metered-personal run, the grant for a Codex run
  (below).
- `budget-exceeded` — the ledger says the run's workflow has spent its
  `budget_usd` ("A workflow's spend budget" above), so no run, retry, climb or
  repair round of it starts. The message names what the workflow spent and its
  cap.
- `worktree-failed` — git could not add the throwaway worktree, or create a
  writing run's worktree off its base (below). A
  worktree git cannot remove after the run is not an error: the result is
  returned with a `cleanup_warning`.
- `unknown-model` — a model the catalogue cannot place, or one this machine
  disabled.
- `model-not-usable` — the live LiteLLM catalogue says the model cannot be used
  on its client's route: blocked (with the provider's reason) or not probed
  usable. A machine with no readable catalogue never refuses on it.

