# agent-kit

agent-kit sets up the estate's coding agents. `registry/estate-tooling.yaml`
says what each agent surface (Claude Code in every profile, Codex, each Vibe
home, Antigravity, OpenCode) should hold, and a setup run makes the surface match it.

## Registry entries

**Declared entry**:
An MCP server, marketplace, plugin or hook that `registry/estate-tooling.yaml`
names for a surface. Setup owns it. An entry supplied by a declared plugin
(`plugin:*`) or by `coding_agents:` (the `hindsight` server and its hooks) is
declared through that source.
_Avoid_: managed entry, fleet entry

**Retired record**:
A declared entry with `surfaces: []`, one listed in `retired_plugins:`, one
with `enabled: false` on a surface, or a first-party skill listed in
`retired_skills:` (a renamed or dropped skill's name). It stays in the registry as
history, and setup removes it from that surface.
_Avoid_: disabled entry, legacy entry

**Undeclared entry**:
Anything present on a surface that the registry does not name. Setup removes
it unless the keep file names it — except on Antigravity, where setup leaves
it alone (see **Converge**).
_Avoid_: hand-added entry, unknown entry

**Keep file**:
A per-machine list outside the repository, `~/.config/agent-kit/keep.yaml`,
of undeclared entries that setup leaves alone. It is a top-level `keep:` list
of entry names; a missing file is an empty list. Work-profile items live here,
so nothing work-related enters the public registry.
_Avoid_: allowlist, ignore file

**Converge**:
What a setup run does to each surface: it ends with exactly the declared
entries plus the kept ones — except Antigravity, whose one MCP file setup
merges, keeping every server it does not name except a retired one and
Private Memory.
_Avoid_: sync, reconcile

## Estate cleanup

**Old stack**:
The knowledge stack (fleet-infra#231), `ollama-heavy-gateway`, the mem0
leftovers, Basic Memory, and the old external-dns owner id. It does not cover
OpenRouter.
_Avoid_: legacy stack

**Stale record**:
An external-dns ownership TXT record, and the record it owns, whose route is
gone from both `main` and the cluster.
_Avoid_: orphan record

## Memory and launchers

**Shared Memory**:
The memory bank every installed agent and launcher may read and write without
a passphrase.
_Avoid_: default bank, estate memory, memory-api (that is the server, not the concept)

**Private Memory**:
The owner's personal-notes memory bank, reachable only from vibe-private,
after the owner types the passphrase. No keep file can keep it on another
surface.
_Avoid_: personal bank, personal datastore, private bank

**Passphrase gate**:
The interactive prompt the owner must answer at a terminal before Private
Memory is reachable; no agent can answer it.
_Avoid_: password, unlock

**Launcher**:
A named command that starts an agent with a fixed account, memory access and
local state.
_Avoid_: alias, wrapper, profile

**Account suffix**:
A launcher-name suffix (`-personal`, `-study`) naming which vendor account the
launcher signs in with; no suffix means the default, personal account.

**Private suffix**:
The launcher-name suffix `-private`, marking the only launcher behind the
Passphrase gate, the one that reaches Private Memory.

**Vibe home**:
The local state one or more Vibe launchers share: settings, session history,
logs, skills. vibe and vibe-study share one; vibe-private has its own.
_Avoid_: profile, config dir

**Study account**:
The owner's university account at a vendor, used by `-study` launchers.
_Avoid_: student account, school account

## Critique pipeline

**Critic**:
A model from another model family that reviews one artifact and reports
findings. A critic is read-only, sees only its packet, and never sees another
critic's findings or the conversation that produced the artifact.
_Avoid_: reviewer, judge, council member

**Orchestrator**:
The agent the owner is working in, which runs a critique and gives each of
the critics' findings its verdict.

**Critic client**:
A client model pinned for critique, through which a critic runs (for example
Vibe with Mistral Small, or Antigravity with Gemini Flash).
_Avoid_: preset, provider, engine

**Model family**:
The vendor whose training produced a model (Mistral, Zhipu, DeepSeek, Google).
Two critics count as independent only when their families differ, and no
critic shares a family with the orchestrator that adjudicates its findings.
_Avoid_: provider (Vibe serves several families)

**Packet**:
The frozen copy of the artifact and its reference material that every critic
of one critique run (one pass of a critique stage over one artifact) reads.
Later edits to the artifact never reach it. At a code stage (ticket review,
feature review) it is a code packet: the diff against the base without its
generated, vendored and lock files (in windows by file when it does not fit
the packet cap), the ticket or tickets, the spec, a repo
map, the context slices around the change, and as much more of the commit
under review as the packet cap allows.
_Avoid_: bundle, context, snapshot

**Repo map**:
The fact a code packet opens with: every source file at the commit under
review with its top-level symbols and their signatures, ranked by how many
other files reference them.
_Avoid_: index, outline

**Context slice**:
Lines of a file that a code packet sends around a change, at their own line
numbers: a changed function or block, a symbol it calls, or a function that
calls it.
_Avoid_: snippet, excerpt, hunk (a hunk is a piece of the diff)

**Finding**:
One defect a critic claims, with evidence a third party can check. A finding
without checkable evidence gets the verdict hint and is never acted on
automatically.

**Verdict**:
The orchestrator's ruling on a finding after checking its evidence: accepted,
rejected, needs-human, or hint (no checkable evidence, so it is reported but
never acted on automatically).
_Avoid_: vote, score

**Critique stage**:
A point in the spec-to-ticket flow where critics run (decisions, plan for a
refactor, spec, tickets, ticket review, feature review).
_Avoid_: step, phase (a phase is a span of the flow, not one stage)

**Review stage**:
A point outside any one feature's flow where critics run on demand over a
repository's decision records or code (ADR review, decision recovery,
architecture review). Its results feed the spec-to-ticket flow but are not
part of it.
_Avoid_: critique stage (that is a point in one feature's flow), audit

**Fact**:
A measurement of a repository at one commit (its imports, cycles, layer
violations, churn, files that change together) that the runner computes
into a packet. Critics cite facts; they never compute or estimate them.
_Avoid_: metric, analysis, signal (a signal chooses depth)

**Recovered decision**:
A decision a critic infers from a repository's code, and from its history
where the family allowlist permits, that no decision record holds. It is a
question for the owner and never counts as a recorded decision until the
owner accepts it and it is written as an ADR.
_Avoid_: recovered ADR, inferred ADR, candidate ADR

**Refactoring plan**:
The ordered steps that move a refactor feature's code toward a target
structure, each small enough to ship on its own, written and critiqued
before the feature's spec.
_Avoid_: migration plan, roadmap

**Depth**:
How many critics a critique stage runs: base (the stage's base roster in
routing, one critic at a cheap stage, two families at the spec stage) or deep
(base plus the stage's deep critics, each only where the family allowlist
permits). Chosen automatically from signals in the artifact unless the user
names it.
_Avoid_: tier, mode, --fast

**Refute round**:
The pass after the orchestrator's verdicts in which each accepted critical
finding goes to one critic from a family that neither raised it nor is the
orchestrator's. That critic may only refute or downgrade the finding, with
evidence; without evidence the verdict stands.
_Avoid_: challenge round, appeal

**Role**:
The job one critic is given in a critique stage (for example `spec-redteam`):
the part of its prompt, after the shared preamble, that says what it reviews
and how. A role never mentions other models or critics. Gold Band calls a
role a profile; in this repository it is still a role.
_Avoid_: persona, agent, prompt, Gold Band profile

**Lens**:
The angle one critic is told to review from (fidelity, failure modes, ...).
_Avoid_: perspective, persona

**Family allowlist**:
The per-repository list of model families a critique or a delegation may
send content to, kept per machine outside the repository, so nothing about it
is committed. It applies only to a repository that is neither `nedap` nor
public. A repository owned by the `nedap` GitHub organisation sends nothing to
any model, whatever its visibility or entry. A repository GitHub says is
public (its `visibility` from the GitHub API) is not held to the allowlist at
all: every family and client, the public-only routes among them, may read its
documents, code and history. Every other repository, including one whose
visibility cannot be read, is held to its entry, and no client on a
public-only route reaches it.
The allowlist is keyed by the repository's remote. A repository with no
entry, or with no remote, sends nothing. An entry allows documents only
unless its code permission is on; the code stages refuse while it is off. Its
history permission, also off by default, separately lets a stage send the
repository's commit messages and issue text; while it is off, a stage leaves
history out. An entry records no visibility: whether a repository is public
is GitHub's to say.
_Avoid_: data policy, provider list

**Flow state**:
Where one feature stands in the spec-to-ticket flow: its phase (planning,
implementation or finishing), the runs of each critique stage, each ticket
with its review status, the open needs-human questions, the gate, the flow's
Vibe spend and whether critique was skipped on purpose. It is kept per
feature in the git common directory, so every worktree shares it, and it is
only a cache: it can always be rebuilt from the ledger, the run directories
and the tracker.
_Avoid_: session, progress, checkpoint

**Active flow**:
A feature of this repository whose flow state says it is in implementation or
finishing, not planning. The commit, merge and PR gates enforce reviews only
while the repository has one; outside it they let every command through.
_Avoid_: open feature, running flow

## Model gateway

**Model gateway**:
The one tool every agent uses to list the client models on this machine, hand
a delegation to one of them, and read their availability, usage and quota.
_Avoid_: router, proxy, broker

**Client**:
A CLI that runs models on one account (Vibe, Antigravity, Codex, Claude Code,
Hermes, OpenCode). One client can serve models of several model families.
_Avoid_: provider, engine, backend

**Client model**:
One model a client offers now, as the client itself reports it, as its own
configuration declares it, or, failing both, as the owner declares it.
_Avoid_: preset, engine

**Delegation**:
One task an agent hands to one client model through the model gateway. A
read-only delegation changes no files; a writing delegation works in its own
worktree and stops at a staged change.
_Avoid_: job, offload, subtask

**Cost class**:
Who pays when a client runs: subsidised (included in a plan the owner already
pays for), metered-personal (the owner pays per token) or metered-employer
(nedap pays per token). Delegation prefers them in that order. The model
gateway moves between client models of one cost class on its own, but never
into a costlier class; that choice belongs to the orchestrator. Metered-personal
runs are held to a dollar cap per workflow and per day, and metered-employer
runs to a grant.
_Avoid_: tier, pricing (a pricing is the address prefix defined below, not who pays)

**Pricing**:
The part of a model address before the `/`: `free`, `paid`, `auto` or `local`. It says which steps may be
tried for the model, not who pays: that is the step's cost class. A caller names a pricing and a model, never a
harness.
_Avoid_: tier, plan, route

**Chain**:
The ordered steps the gateway walks for one address, cut from the pricing's template to the steps that serve the model
(`paid/deepseek-flash`: the Study Vibe plan, the personal one, OpenCode Go, then the Mistral API key). A run reports its whole chain: each
step served, failed, skipped with a reason, or not reached. A chain never changes the model; only a tier does.
_Avoid_: fallback list, ladder (a ladder climbs to a stronger model on escalation)

**Step**:
One way to run a model in a chain: a client, the route it uses, the accounts behind it, its cost class, its data scope and the
modes and effort levels it serves (`vibe-study`, `vibe-plan`, `vibe-proxy`, `go`, `vibe-api`, `free-proxy`, `free-zen`, `free-router`, `agy`, `local`).
_Avoid_: stage (a critique stage is a point in the spec flow), hop

**Route**:
How a step reaches its account: through a group of the LiteLLM proxy (`proxy:vibe-api/<model>`) or directly, on the
client's own sign-in or, for a Vibe plan, on that plan's key (`direct:mistral/<id>`).
_Avoid_: provider (one family has several), endpoint

**Bound account**:
An account only one client may spend: a Vibe plan only the Vibe CLI, OpenCode Go and OpenCode Zen only OpenCode. A general
API key (`vibe-api`) is not bound and any harness may use it. The gateway never puts a bound account in a chain of another
client.
_Avoid_: reserved account, private key

**Grant**:
The owner's permission for one named workflow to send delegations to a
metered-employer client, with a dollar cap. Without a grant the model gateway
refuses that client. A grant ends when its workflow ends, after 24 hours, or
when its cap is spent; a lapsed grant needs the owner asked again. A Gold Band
workflow run counts as one workflow, and its grant's cap is counted in Codex
node starts instead of dollars (ADR-0011).
_Avoid_: approval, token, allowance

**Workflow**:
A named piece of work under which an orchestrator sends delegations, for
example one spec or one batch plan. Every delegation names its workflow, and
caps and grants are counted per workflow. It ends when the orchestrator ends
it, or after 24 hours. One Workflow tool script usually runs as one workflow,
but the two are not the same thing.
_Avoid_: job, session, run (a run is one critique pass or one delegation)

**Run event log**:
The `events.jsonl` the model gateway writes in a run's directory while the run
goes: one line per event, the same shape for every client, ending in exactly
one `run.finished`. It reports a run. `result.json` stays the record of it, and
the ledger stays the record of every run.
_Avoid_: trace, transcript, stream (the client's own output is the stream)

**Lost run**:
A run whose gateway died before it wrote `run.finished`. The next gateway that
starts a run in the same runs directory finishes its log as `lost`.
_Avoid_: orphan run, crashed run

**Failure kind**:
What ended a failed run, as the result's `failure` names it: `spawn-failed`,
`signalled`, `timed-out`, `sandbox-denied`, `harness-error` or `gateway-error`.
It sits beside the run's reason slug, which the retry and the climb read.
_Avoid_: error type, failure reason (the reason is the slug)

**Batch plan**:
A set of delegations, with the dependencies between them, that the model
gateway runs in one call. When one delegation fails for good, the gateway
skips only the delegations that depend on it, keeps every staged change
already made, and reports each delegation as done, failed or skipped.
_Avoid_: pipeline, DAG, job list

**Plan limit**:
How much a subsidised client's plan allows in one window (5 hours, day, week
or month): dollars or runs, never both. A plan may hold several windows. The
model gateway warns as usage nears a window; it replaces a spend cap for that
client.
_Avoid_: budget, quota (a quota is what the client itself reports is left)

**Difficulty tier**:
How hard one task is: trivial, routine, hard or frontier. Each client model
carries the highest tier it handles well, and a task goes to the cheapest
cost class whose model covers its tier.
_Avoid_: complexity, level, size

## Build tracker

**Build tracker**:
The page that shows the owner where every ticket of a spec stands while it is
built, rendered from one state file per repository and spec. It is a view for
the owner, never a source for rebuilding flow state; the issue tracker stays
that source. "Tracker" alone means the issue tracker.
_Avoid_: dashboard, progress page, status page

**Milestone**:
A named group of a spec's tickets that ends in one closing ticket, such as a
live check. A ticket belongs to the first milestone whose closing ticket
depends on it, directly or through other tickets; a ticket in no milestone is
shown under "Other".
_Avoid_: phase (a phase is a span of the flow), stage

## Attribution

**Allowed identity**:
A name and email a commit may carry as its author, committer or co-author:
the owner's own (both the name and the email listed), or a GitHub App bot that
is not an AI agent. `installer/git-hooks/allowed-identities` holds the list;
setup installs it beside the git hook that enforces it. Every AI agent and
model provider is refused, whatever the name. A per-machine
`allowed-identities.local` may add human names and emails only.
_Avoid_: whitelist, human authorship (a human other than the owner is not allowed)


## Packages

**Package registries**:
The public registries each package manager uses by default (npm, PyPI,
crates.io, the Go module proxy, Maven Central); setup keeps uv to packages
at least 7 days old. First-party packages come from GitHub.
_Avoid_: registry alone (that is the tooling registry), mirror

## Gold Band

**Gold Band**:
The third-party desktop and headless app (github.com/diodeme/Gold-Band) that
starts coding agents over the Agent Client Protocol and runs Gold Band
workflows. agent-kit configures it and starts processes; it never changes
Gold Band's own code.
_Avoid_: GB, the harness, our harness

**Gold Band workflow**:
A JSON workflow definition that a Gold Band instance runs: nodes bound to agent ids,
joined by success and failure edges. Always written in full, because
**Workflow** alone is the model gateway's unit.
_Avoid_: workflow (alone), pipeline, flow

**Agent id**:
One agent binding in Gold Band: one agent, at one reach level, with one skill
set. A Gold Band workflow node gets exactly the reach of the agent id it names.
_Avoid_: agent (alone), profile, binding

**Reach level**:
What an agent id may read, search, fetch from the web and write: `read`,
`read-web`, `research`, `write-scoped`, `write`, `full` or `run-one-command`.
It says what an agent may reach, not the part it plays (that is a role).
_Avoid_: capability profile, permission level, ACL

**Gold Band instance**:
One separately configured Gold Band with its own data, agents and repository
rule. There are two: the work instance and the personal instance.
_Avoid_: Gold Band lane, profile

**Work instance**:
The Gold Band instance named `gold-band`. It holds only the work Claude agent
and Codex, runs only on repositories with a `nedap`-owned remote, and runs
only on the work machine. Every run that binds Codex needs a live grant, and
each node that binds Codex is checked against it again before it starts.
_Avoid_: gold-band-work, work lane

**Personal instance**:
The Gold Band instance named `gold-band-personal`. It holds every declared
agent except Codex and the work Claude agent, and refuses repositories with a
`nedap`-owned remote; a repository with no remote is allowed. On the work
machine it runs under a second operating-system user account.
_Avoid_: personal lane, personal mode

**Run-start shim**:
The cheap, read-only first node of every Gold Band workflow. It runs one pinned
wrapper, `gold-band-run-start`, which checks the instance's repository rule
against every remote, the family allowlist and code permission for every bound
agent id, and, in the work instance, a live grant for each bound Codex agent
id. It decides from the working copy and the owner's records, never from model
output, and a failed check ends the run before any model node runs.
_Avoid_: preflight, guard node, setup check

**Gate report**:
The JSON record a Gold Band shim writes beside the run: run id, attempt,
command, exit code, a SHA-256 of the output it printed, a UTC timestamp and,
only when it refused, the check that failed. The run-start shim and the gate
shim share this one format.
_Avoid_: shim log, test report, receipt

**Gate shim**:
How a deterministic gate (build, tests, lint, coverage, crate age) runs in a
Gold Band workflow, which has no command node: a cheap worker whose agent id
runs one pinned wrapper, `gold-band-gate run`, that runs the command and writes
a gate report the gate agent id cannot write. Green means the command ran and
exited zero; a timeout is a failed report, not a hang.
_Avoid_: test runner node, CI step

**Copier node**:
The read-only node after a gate shim. It runs `gold-band-gate verify` and
answers with the gate report it printed; the run fails when the report is
missing, stale, from another run or attempt, for another command, or does not
match its captured output, so a faked pass ends in failure.
_Avoid_: verifier node, report checker, gate checker

**Finding check node**:
The gate node between Workflow B's critics and its repair nodes. It runs
`gold-band-findings check` under the gate wrapper and keeps only the findings
that validate against the finding schema and quote the diff or the ticket. Every
other finding is a hint: listed in the check's report, never sent back to the
writer. A workflow routes to the writer only when the report's `actionable` count
is above zero.
_Avoid_: finding filter, critic gate

**Overlay**:
A per-machine file beside the keep file, `~/.config/agent-kit/overlay.yaml`,
holding the work instance's employer-specific MCP servers and settings, so
nothing about the employer enters the public registry. It may add `mcp_servers`
and `settings` to the work instance only, and `agents` held to the same rules
as the registry's; it never changes a repository rule, host or bank. A missing
file is an empty overlay.
_Avoid_: profile, local registry

**Headless proof**:
A Gold Band workflow run headless against a stub agent that stands in for
every agent id, before any real run: the test asserts the run state and the
exit code (0 success, 1 run failed, 2 paused) of each scenario. It is made by
`gold-band-proof prove` (docs/gold-band-proof.md).
_Avoid_: dry run, smoke test

**Proof record**:
The file `gold-band-proof prove` writes for one Gold Band workflow: the
workflow's id and hash, the Gold Band commit, each scenario's expected and
actual exit code, and either a passing outcome or the reason the proof was
skipped. A real run of the workflow is refused when its record is missing,
skipped, failed, or for a different workflow hash or Gold Band build.
_Avoid_: test result, stamp

**Direct lane**:
Work that runs through an agent started directly (Claude Code, Codex, Vibe and
the others) or through the model gateway, on any repository. Nothing is
removed from it when the same thing is also offered in a Gold Band instance.
_Avoid_: legacy lane, manual mode

**Nedap bank**:
The memory bank that holds employer facts. Only work surfaces reach it: the
work instance and direct-lane sessions on `nedap` repositories. Shared Memory
and Private Memory never hold employer facts.
_Avoid_: work memory, work bank

**Bank resolver**:
The rule that chooses a session's memory bank by its repository's remote owner:
a `nedap`-owned remote goes to the Nedap bank, everything else to Shared
Memory. It never yields Private Memory, and it fails rather than guess when the
remotes cannot be read. The `memory-bank` crate holds it.
_Avoid_: bank router, bank selector

## Per-repository setup

**Setup file**:
`docs/agents/setup.yaml` in a repository: its tracker (GitHub issues), label
vocabulary, the five triage labels and the CI jobs known to be flaky, each with
a reason and who reviewed it. `scripts/repo_setup.py write` writes it and
validates it first; consumers (Workflow C, the export wrapper, the CI-wait
gate) refuse a repository whose file is missing or invalid. It sits beside the
issue-tracker and triage skills' `docs/agents/` files and uses their five
triage role names, so a repository holds one machine-readable record.
_Avoid_: repo config, agent config

**Flaky job**:
A CI job the setup file lists with a reviewed reason. Only a listed job may be
rerun, and only once per attempt.
_Avoid_: known failure
