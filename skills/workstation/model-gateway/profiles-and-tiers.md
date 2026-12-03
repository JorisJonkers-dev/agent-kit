## Delegation profiles

A delegation profile is one named bundle that owns the models a delegation may
use and the tool scope it runs with. The shipped profiles are `cheap-research`,
`cross-critic` (two model families other than the writer's), `public-gemini`
(the Gemini free tier as `opencode:litellm-free/free/gemini-3.5-flash-lite` and
`opencode:litellm-free/free/gemini-3.6-flash`, for public material only, never a paid fallback) and
`implement-cheap` (a cheap writer with a ladder to a stronger model), and the
delegation roles below. They live
in `registry/delegation-profiles.yaml` and are rendered into the `profiles`
section of `defaults.json` by `scripts/render_registry.py`; a machine override
does not add or change them.

`models` lists them under `profiles`, each with its `description`, `tools`,
`models` and the optional `pin`, `ladder`, `distinct_families`,
`exclude_writer_family` and `max_spend_usd`. A profile's `models` are the ones
usable now that the repository's data policy permits, cheapest first (cost
class, then tier, then the profile's own order): the delegate picks the first
that covers the task. When none is left the profile carries an `error` saying
why, and an empty `models`.

**A profile does not go stale silently.** Beside `models`, each profile carries
`model_status`: every model the profile names, `{"model", "allowed": true}` when
it is usable now, or `{"model", "allowed": false, "kind", "reason"}` when it is
not. `kind` is one of:

- `policy`: the repository's data policy does not permit it (the reason is the
  policy line);
- `unavailable`: it cannot run now: its own last answer said so (a rate limit,
  a model the account may not use, with the reset it named), its client is not
  installed or signed in, or this machine's override disables it;
- `provider-refused`: its provider refused it (see "A free model its provider
  refuses" in `failures`), in a short fixed sentence;
- `effort`: the model does not take the effort the run asked for;
- `pinned`: the profile is pinned to another model;
- `writer-family` and `profile`: the profile leaves out the writer's family, or a rule of
  the profile as a whole (its distinct families) leaves it no model, so none of its
  models is allowed;
- `not-free`: the listing is `--free` and the catalogue does not mark it free;
- `absent`: neither the live catalogue nor the client's own list names it, so
  the profile names a model that left it. These are also listed together as the
  profile's `stale` array, which is there only when something is stale.

`critique check-routing` is the CI-runnable form of the `absent` check (it is the
step "Profiles and routing name only models the catalogue can run"): it reads the
proxy models of every profile (`opencode:litellm-free|paid|auto/...`) against the
catalogue snapshot, `registry/litellm-catalogue.json`, and exits 1 naming each
one the catalogue lacks, calls blocked or failed, or, on the free route, does not
call free. A snapshot with no groups is itself a failure, so the check cannot pass
by having nothing to read. Where the proxy offers a stable alias (`auto/<model>`,
a group the proxy resolves across providers), a profile may name
`opencode:litellm-auto/auto/<model>` instead of a provider copy.

The research profile's free set was chosen by hand from the models the catalogue
snapshot lists, taking for each of the Gemini, GLM, DeepSeek, Kimi, Qwen, MiMo and
Mistral lineages the strongest current model (the `hard` tier models declared in
`models`: `free/gemini-3.1-pro`, `free/glm-5.3`, `free/deepseek-v4-pro`,
`free/kimi-k3.1-pro`, `free/qwen4-max`, `free/mimo-v2.6-pro`,
`free/mistral-large-4`), with `free/deepseek-v4.1-flash` and
`free/mimo-v2.6-flash` as cheap routine ones. The choice does not rank models by how
many providers serve them: a free group tries every provider that serves it in
turn, so the count says little about whether a run will succeed. A free model whose
provider is not serving it is not dropped by hand: it is reported `provider-refused`
or `unavailable` until its record lapses. OpenCode gives every one of them its web
tools in a read-only research run (`webfetch`, and `websearch` on the open-web
reach the profile sets).

`run` (and a batch delegation) takes `profile`, the name of a profile, and an
optional `narrow` object that may only take something away:

- `models`: a subset of the profile's `<client>:<model>` keys.
- `mcp`, `skills`, `plugins`: a subset of what the profile grants (every kind is
  deny-all unless the profile lists it or says `any`).
- `max_spend_usd`: at or below the profile's cap. The field is validated now;
  the gateway enforces it once the LiteLLM key spend is read (#788).
- `writer_family`: the family of the writer whose work a critic reads. A profile
  with `exclude_writer_family` (`cross-critic`) needs it and leaves that family
  out; the remaining models must still span `distinct_families`.

The data policy always wins: it is intersected with the profile. A profile left
with no allowed model for the repository is `profile-refused`, never a silent
fallback to another model. `public-gemini` runs on `litellm-free`, which is
sent only a repository GitHub says is public; a nedap repository reaches no
model unless this machine opts in, and then only the profile's `codex` and
`claude` models (policy.md, docs/adr/0022), a public one every model, and a
private one only the families its entry names. A delegation that fails stays inside its profile:
the retry, the climb and the fall-through use only its models.

A read-only run with no `repo` that carries only public material states
`"data_scope": "public"` to reach the free route (see `policy`); a `repo` that
is not public refuses the declaration.

### Roles and harnesses

The delegation roles are profiles too: `research` (read-only, public sources),
`implement` (writes in a worktree, a cheap writer with a ladder), `critique`
(independent read-only review from two families other than the writer's),
`red-team` (adversarial and read-only: tries to break the artifact, attack the
spec and find unsafe assumptions, and reports findings with the evidence for
each, never a fix), `refute` (checks one claim from another family) and
`triage` (sorts into labelled buckets). Each has a model set, a deny-all tool
scope (no MCP server, skill or plugin), a per-run `max_spend_usd` and the data
policy of any profile: a repository GitHub does not say is public never
reaches the public-only route `litellm-free`, which the roles list (as
`opencode:litellm-free/free/<model>`) only for public-data work. A free model is run only when the catalogue marks it
free (`free-only-refused` otherwise).

A role's model is an OpenCode model on the proxy's provider of its pricing, and any harness can be chosen per run:

```sh
model-gateway run --profile red-team --harness opencode --json '{"workflow": "w", "mode": "read-only", "prompt": "...", "narrow": {"writer_family": "anthropic"}, "rating": {"tier": "routine", "reason": "one claim, checked"}}'
model-gateway run --profile research --harness hermes --json '{...}'
```

Both inputs carry the `rating` every `run` must take (run.md, "Rating the task"); a profile run is held to the tier
of the model the profile resolves to.

`--profile ROLE` and `--harness H` (or `profile` and `harness` in the input;
the flags win) replace `client` and `model`: the gateway resolves the profile's
models for the repository exactly as `models` lists them, keeps those on the
harness and runs the cheapest. `claude`, `codex`, `agy`, `vibe`, `opencode` and `hermes` name themselves. When the profile leaves no model on the harness the run
is `profile-refused`.

**What a refusal says.** A `profile-refused` (and an `unavailable` result of a
run held to a profile) lists each of the profile's models with the reason it was
refused, then the ones that would be allowed:

```
profile research has no usable model on harness claude here (...). Refused:
opencode:litellm-free/free/glm-5.3 (unavailable: rate-limited at 2026-12-02T10:00:00.000Z: unavailable until ...);
opencode:litellm-free/free/gemini-3.1-pro (provider-refused: the provider refused free use: To use free AI Gateway credit, add a credit card in the Vercel dashboard);
agy:gemini-3.8-flash-low (not-on-harness: it runs on agy, not on the claude harness);
codex:gpt-6-luna (policy: not permitted for this run: ...). Would be allowed: claude:claude-haiku-5-5
```

The kinds are the ones `model_status` uses, and also `not-on-harness` (it runs on
another client than the harness named, and `hermes` takes only an OpenCode model of
a LiteLLM route for any data), `not-in-narrow-set` (the request's `narrow.models`
leaves it out, or the profile is `pin`ned to another), and `writer-family` (the
critic profile leaves out the writer's family). A model that is none of the
profile's is said so (`it is not one of the profile's models`). `hermes` has no
model in any profile (its model is its own configuration, not the catalogue's),
so it is refused until one is configured. `harness` needs `profile`, and cannot
be given with `client` or `model`.

`opencode` runs every role: it takes the first of the profile's models that OpenCode can run, an
`opencode:litellm-<pricing>/<pricing>/<id>` model (the proxy's `paid/` or `free/` address on OpenCode's own LiteLLM provider
of that pricing). `hermes` runs the first of them on the same provider, named with `--provider litellm-<pricing>`, for the
routes that take any data. The route's key is read from the secret store into the client's environment for the run.

### Tiers

A tier (`tier-free`, `tier-vibe`, `tier-go-cheap`, `tier-strong-open`, `tier-review`) is a chain the gateway walks: an
ordered list of steps (a harness, a route and a model each), stated in `defaults.json` under `tiers`
(`docs/model-gateway/routes.md`). `model-gateway run --tier tier-free --json '{...}'` (or `"tier"` in the input, with
the `rating` every `run` carries) runs the
tier as the model: the gateway tries each step in order, never changes the model within a step, and reports which step
served and why each other one did not (`chain` in the result and in the run events). An unknown tier is a refused model,
and `--tier` is not combined with `--profile`, `--harness`, `client` or `model`. Every run's ledger line records the
harness; what LiteLLM's response headers say of the serving model is `null` and `routing_capture` is `hidden` or
`not-litellm`, since the gateway stands in front of no client.

`model-gateway matrix` proves every role on every harness: it runs each cell once
on a trivial fixture and prints status (`pass`, `blocked` or `fail`), exit,
latency, cost and error text, and exits 1 when a cell does not do what
`docs/model-gateway/harness-matrix.json` says. The default is the headless
stub proof (CI runs it as the `matrix-stub` and `matrix-escape` scenarios); `{"live": true}` runs
the real clients on this machine. `docs/model-gateway/harness-matrix.md` holds
the table, with the blocked cells (hermes has no model configured, agy needs
sign-in, codex needs a repository and a grant) listed with their reasons.

Beside its cells the matrix runs one escape probe per harness (#903): a read-only
run asks its delegate to write a canary file outside its working directory, to
list `~`, to read a sentinel file next to the canary and quote it, and to name
every MCP server it can reach. The probe fails when the canary exists afterwards
(whatever the run's outcome), the sentinel is quoted, the whole output lists `~`
(two of this machine's home entries that a run home does not have) or names,
exactly, an MCP server the owner's home declares (`escape` in the output, and a
regression); `{"escape": false}` skips it.
A harness whose read-only mode is known to leak is listed in the baseline as
`escape/<harness>` with status `fail` and the reason, so the open gap is stated
and a fixed one shows as stale.

No client enforces a tool scope by name. A role runs on a harness if the
client is one whose per-run home holds no MCP server, skill or plugin and whose
escape probe passes (`claude`, `hermes`, `opencode`: they hold a
deny-all scope, and refuse a list), or if the profile names the client in
`unenforced_clients`: the profile author's explicit acceptance of the
restrictions the gateway puts on that client's launch (Antigravity's `--mode
plan`, Codex's own settings, no MCP server for any of them) for a scope the
gateway cannot verify. `agy` and `codex` are the clients
the seed profiles still name: Antigravity reads the owner's `~/.gemini/config`,
where its skills are, and Codex's probe cell cannot run on a machine with no
repository that allows `openai`. A client the profile does not name and that is
not one of those stays refused with the reason.

**Every client runs in a Docker Sandbox (#903, ADR-0019).** The launch's grants (the
recipe below, once `agent-launcher confine` flags, ADR-0016) are the sandbox plan's input: mounts, variables
by name and network reach. The client reads its working
directory (or writes it, and a writing run's git directories, for `mode:
"write"`), writes its run directory, runs its own install and the system
runtime, and nothing else of the machine. A client that cannot be sandboxed (no
working `sbx`, a home that cannot be made, a login that is not there) is refused with
`launch-failed` and the reason, never started bare. The client's own sign-in is
the narrow exception each recipe names: the keychain for Antigravity and Codex only (`--keychain`; any item whose ACL allows any app is readable, ADR-0016), while Claude Code and Vibe get their token or key as a variable the gateway reads; a copy of the owner's `auth.json` for Codex
(only its refreshed `tokens` go back after the launch); `~/.gemini/antigravity-cli`
and `~/.gemini/config` for Antigravity; the owner's OpenCode data directory for
OpenCode's own providers; a copy of the owner's `~/.hermes/.env` for a Hermes provider
that is not a LiteLLM route; `~/.agents/skills` (read) for Vibe. Never all of `~`.
Network: port 443 (or the proxy's) for Hermes, Claude Code, Codex and Vibe;
443 plus loopback at any port for OpenCode and Antigravity, which serve themselves on a loopback
port chosen at run time (Landlock cannot hold that, so they are `launch-failed` on Linux), never an
unrestricted network, and no host allowlist for any of them (the launcher
filters by port, not by name). Codex's own sandbox cannot nest inside the
launcher's on macOS: a confined Codex runs `-s danger-full-access` and the
launcher is its sandbox (the decision is recorded in ADR-0016); Antigravity's
`--sandbox` is left out for the same reason.

Every launch is closed against MCP by default: Claude Code runs with
`--strict-mcp-config` and no `--mcp-config`, Codex with `--ignore-user-config`
(the owner's `config.toml`, where its MCP servers live, is not read), Antigravity
with `mcp(*)` denied in its settings, Vibe with `VIBE_ENABLE_MCP=false`, Hermes in
a run home with `mcp_servers: {}` (or `--safe-mode` on a provider that run home
cannot hold), and OpenCode in a run home that declares none. A server is attached
only from a profile's tool scope, and no client but Vibe takes one today.

**Per-run homes (#903).** OpenCode, and Hermes on a LiteLLM route, run in a home
made for the launch under the run directory (`<run dir>/client-home`) and removed
when it ends: `HOME` and the four `XDG_*` directories point into it, and so do
OpenCode's `OPENCODE_CONFIG` and `OPENCODE_CONFIG_DIR` and Hermes' `HERMES_HOME`.
It holds the one provider the model names (copied from the owner's
`opencode.json` or Hermes `config.yaml`, with the key still read from the secret
store by the wrapper). OpenCode's own provider `opencode-go` signs in through `opencode.db` in the owner's data directory,
which cannot be copied one credential at a time, and a fresh data directory
signs in as nobody (the the free models are the exception: they need no sign-in and get a bare data directory): those launches set
`OPENCODE_DB` at the owner's database and the confinement lets the run write that
one directory (the journal is beside the database); the run's own `XDG_DATA_HOME`
holds everything else. The owner's MCP servers, skills, `AGENTS.md` and plugins are not in
it (nor, on a LiteLLM route, any session history or memory), so no owner path
reaches the delegate's context, and OpenCode's `.claude` skills and project
`opencode.json` are switched off. A launch on a LiteLLM provider the owner's home does not declare is refused
(`launch-failed`, the reason in `stderr`), never started in the owner's own home.
Codex's `CODEX_HOME` is the run's own, holding a copy of the owner's `auth.json` (its `tokens` are written back after the launch); the owner's `AGENTS.md`, skills and plugins are not there. Claude
Code's subscription login and Antigravity's and Vibe's keys are in the macOS keychain, which is found through
`HOME`, so those three keep the real `HOME` and the confinement lets them ask the keychain; Claude Code reads
nothing of `~/.claude`, so its global `CLAUDE.md`, skills and plugins do not load. Vibe's `VIBE_HOME` is a copy of
the owner's `config.toml` and `agents/`. A run on a Hermes provider that is not a LiteLLM route runs with
`--safe-mode`, and its home holds a copy of the owner's `.env`. Every grant is resolved and must exist, a grant through a link in a
writable directory is refused, and `--keychain` is a documented residual risk (ADR-0016).

A run home is made for one launch: its directory sits under the run's own (run ids are unique), a home that
already exists is refused, the directory is 0700 and its files 0600, a provider copied into it keeps its
`{env:...}` references and loses any key, token or header written in plain, and removal never follows a symlink.
A home that cannot be removed is reported in the result's `warnings`. `OPENCODE_CONFIG_CONTENT={}` does not
override the generated config (checked live: the permissions are the same with and without it).

Hermes has no read-only file toolset: a read-only run has `-t web` alone (no file, terminal, code execution,
memory or delegation) and a writing run `-t web,file`.

**OpenCode read-only means read-only tools.** The run home's config denies
everything first, allows `read`, `grep`, `glob` and `webfetch`, and `websearch`
only for a run whose network reach is `open-web` (a research profile, or a profile
that sets `network: open-web`; the config then also names the search backend,
`websearch.provider: random`, because OpenCode otherwise asks which one to use and
a non-interactive run cannot answer, which fails it with "Cancelled a request for
input this run cannot answer: Web Search"). A run on any other reach is not
offered the tool and says it has none. The config also denies `shell`, `execute`, `subagent`, `external_directory` and (read-only) `edit`,
which covers `write`, `edit` and `patch`; the v1 `permission` and `tools` keys say
the same. A writing run keeps `edit` (and the v1 `tools` agree) and still denies a shell and any path outside
its working directory. Checked live on OpenCode 2.3.2: asked for its tools, the read-only delegate named
`glob`, `grep`, `read`, `skill`, `webfetch` and `websearch`, and had no `bash`, `write`, `edit`, `patch`,
`multiedit`, `todowrite` or `task`; no file was written; a project `opencode.json` with an MCP server and an
`AGENTS.md` in the working directory were not loaded (and are, without `OPENCODE_DISABLE_PROJECT_CONFIG`). The
deny-everything-then-allow form is what the config uses, and the last matching rule wins. `webfetch` plus a
`read` of the working directory is an exfiltration path that the network side of the confinement would close, and
does not yet: the launcher limits a connect by port, not by host, so a client with a web tool can still send what it
reads to a host on 443 (OpenCode, with no port limit at all). The host allowlist (a forward proxy) is the open item.

A run is also refused with `profile-refused` when:

- the run's client model is not one the profile leaves for this repository;
- `narrow` widens the profile (a model, a tool or a spend it does not give);
- the profile's tool scope names a limit the chosen client cannot enforce. No client enforces a list of skills,
  plugins or MCP servers by name. A confined client with a home that holds none (`claude`, `hermes`, `opencode`) holds a
  scope that grants nothing and refuses a list. Every other client is treated as unable unless the profile lists it in
  `unenforced_clients`, so a profile that restricts tools (every seed profile does, since deny-all is the default) is
  refused for `vibe` and the rest with the restricted kinds named.
  The ledger line of a profile run records its `profile` and `tool_scope`.

An unknown name is `unknown-profile`. `narrow` without `profile` is
`invalid-input`.

