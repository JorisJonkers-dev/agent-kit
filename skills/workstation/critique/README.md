# Critique pipeline

Critics from other model families review each artifact of the spec-to-ticket
flow read-only, each from a frozen **packet**, blind to each other and to your
conversation. The agent you work in (the **orchestrator**) checks each
finding's evidence and rules on it. Bold words are defined in
[CONTEXT.md](../../CONTEXT.md); the detail behind this page is in
[integration.md](../../docs/critique-pipeline/integration.md).

`/flow` says where the current feature stands and its next step. It runs a
critique stage when you say yes, and names the Pocock command when only you
can type it.

Which critics a repository may send to depends first on where it lives. A
repository with a `nedap` remote sends nothing to any critic, whatever its
visibility. A repository GitHub says is public (`gh api repos/<owner>/<repo>
--jq .visibility`, cached for fifteen minutes) is not held to the allowlist:
every family, the public-only LiteLLM routes among them, may critique its
documents, code and history. Every other repository, including one whose
visibility cannot be read (no gh, offline, not on github.com), sends nothing
until it has a **family allowlist** entry (per machine,
`~/.config/agent-kit/critique-allowlist.json`, keyed by the remote), and a
repository with no remote never sends. An entry covers documents only until
its code permission is on, which the code stages need, and leaves out commit
messages and issue text until its history permission is on. Both are off by
default. The first stage that needs one offers it. An entry has no `public`
flag: `allow` refuses one, and one an older `allow` recorded is ignored, so a
client on a public-only route (below) is never routed to a repository GitHub
does not say is public.

## Reviewers are Flash-class or free

Every review and critic slot names a Flash-class, small or free model (owner rule,
2026-11-26): `deepseek-v4-1-flash-1017`, `zai-glm-5-3-flash`, `mistral-small-latest`,
`gemini-3.8-flash-*`, and the `free` clients on public repositories. Full GLM 5.3,
Mistral Large and Kimi are never picked for a review automatically. The paid
frontier clients (`codex-work`, `claude-work`) stay only as the `work` pool, the
orchestrator and deep tier, never a cheap review slot.
`scripts/crates/critique/src/tests/review_routes.rs` fails on a review route, a Vibe critic
agent, a review profile of the gateway or a `tier-review` step outside that class,
unless the test lists the exception with its reason. `opencode-paid-mistral-large` and `opencode-paid-glm` stay in `routing.json` only so the Gold Band lint can read the family of a template binding such as `mistral-large-4-0`; no slot names them.

## Stages

| Stage | Skill | After / before | Base critics (role) | Deep adds | You get |
|---|---|---|---|---|---|
| `decisions` | `/review-grill` | `/grill-with-docs` or `/grill-me` / `/to-spec` | Mistral Small, Gemini Flash (`gap-critic`); with a decision record among the decisions, DeepSeek Flash (`adr-reviewer`, `adr-record`) too | GLM Flash | Up to seven questions about decision branches nobody opened |
| `plan` | `/critique-plan` | `/improve-codebase-architecture` (a refactor) / `/to-spec`; takes the decisions stage's place | DeepSeek Flash (`plan-critic`, `incremental-safety`), Mistral Small (`plan-critic`, `evidence-anchoring`) | GLM Flash (`plan-critic`, `coupling` and `test-seams`) | Plan fixes that change only how, or in what order, the plan reaches its target; a question for any fix that changes the target, an ADR's standing or accepts an irreversible step; a second round after more than three accepted critical findings |
| `spec` | `/review-spec` | `/to-spec` / `/to-tickets` | Mistral Small, Gemini Flash (`spec-redteam`) | GLM Flash, DeepSeek Flash | Spec fixes; a question for any fix that changes a decision; a second round after more than three accepted critical findings |
| `tickets` | `/review-tickets` | `/to-tickets` / first `/implement` | DeepSeek Flash (`ticket-linter`) | Mistral Small | A script's check for cycles, dangling blockers and uncited stories, and structural fixes; scope changes become questions |
| `ticket-review` | `/review-implementation` | `/code-review` / the commit | Gemini Flash (`diff-reviewer`, Spec axis) and GLM Flash (Standards axis) | Mistral Small | For a risky staged change: each bug proven by a failing test, fixed, and kept as a regression test |
| `feature-review` | `/flow finish` | every ticket landed / the PR | Mistral Small, Gemini Flash (`feature-reviewer`) | GLM Flash, DeepSeek Flash | A follow-up ticket per accepted finding, and the gate line |
| `adr-review` | `/critique-adrs` | on demand, outside any feature | Mistral Small with `adr-reviewer` and `adr-record`, Gemini Flash with `adr-reviewer` and `decision-log` | GLM Flash with `adr-reviewer`, both lenses | Editorial fixes to the records; a question for any fix that would change a decision, and a superseding record drafted from your answer; a second round after more than three accepted critical findings |
| `decision-recovery` | `/recover-decisions` | on demand, outside any feature | DeepSeek Flash, Mistral Small (`decision-recoverer`) | none | Recovered decisions the code embodies and no record states, each traced to two sites of the code; a question for any that is significant and new, ten at most, and an ADR written from your answer |
| `architecture-review` | `/review-architecture` | on demand, outside any feature | Gemini Flash (`architecture-critic`, `dependency-direction` and `coupling`), Mistral Small (`architecture-critic`, `domain-language` and `aggregates`) | GLM Flash (`architecture-critic`, `test-seams` and `quality-scenarios`), DeepSeek Flash (`decision-recoverer`) | Cited candidates for `/improve-codebase-architecture`, each with its lines, its facts and the observable that would show a fix worked; a question for any fix that would change a rule, ten at most across both kinds; no issue is filed |

Planning is the first three stages; implementation is one `/implement` per
ticket, each in a fresh session; finishing is the feature review.
`/flow no-critique` skips every stage on purpose, for trivial work.

`adr-review` is a **review stage**: it runs over a repository's decision
records when you ask for one, never as a step of a feature's flow. Each run
is a flow of its own, keyed by its run id, with its own $5 Vibe cap, so a
review never draws on a feature's budget. Its packet holds the records under
review in `artifact/`, and the glossary and the other records in
`references/`. With the code permission off it sends those documents only
and skips the checks that need the code: `drift`, `stale` (against the
code) and `adr-record`'s `no-confirmation`. A finding of one is a hint
(`needs-tree`), and the report and the summary name each skipped check.
The runner's own pre-check, `check/adrs.json`, covers the repository either
way: for each record in force it lists `drifted` (a path or symbol named in
backticks that the working tree no longer holds; a symbol needs an internal
capital, as `computeWindow`, or a `path#symbol` anchor) and `stale` (the record's
decision date, the first `YYYY-MM-DD` on a `Date:` line, a bold `**Date**:`
or list-item date line, or a frontmatter `date:` key, precedes the last commit
that changed a path it names). Both are
computed facts for the owner, not errors: they never make `check-adrs`
fail.
`decision-recovery` is the second review stage, for `/recover-decisions`.
Its packet holds a sample of the repository's tree (the files the records
name first, each module's entry file, then the rest of the source,
shallowest first) with `tree/MANIFEST.tsv` and `facts/INDEX.md`, every ADR
in force, `CONTEXT.md` and a `CONTEXT-MAP.md` under `references/`, and no
artifact of its own. It needs the code permission and is refused without it
(`code-not-allowed`). Only with the history permission on does it also hold
`history/log.txt` (the commit messages and changed files for the sampled
files, newest first) and `history/issues/` (the issues those messages cite,
where the tracker can be read); with it off no commit message or issue text
is read, and a candidate can only say "no rationale found". Each finding is a
Y-statement for one decision, every clause marked observed or inferred, with
its severity as the critic's confidence. The runner rejects mechanically,
and no verdict overturns it: `no-code-trace` (no trace into `tree/`),
`single-site` (traces to one file only) and `invented-rationale` (a
"because" with neither a quote of `history/` nor the words "no rationale
found"). Deep runs above 20,000 lines of tracked source or with a
`CONTEXT-MAP.md`. A recovered decision is never accepted: the orchestrator
rejects it (`not-significant`, `duplicates-adr`, `invented-rationale`) or
leaves it a question; record asks ten at most, ranked by confidence, and the
report lists the rest as deferred. Its run directory holds the candidates; no
file under the decision log is written before the owner accepts one.
`critique check-plan --json '{"plan": "refactoring-plan.md"}'` (or with `"repo"`,
and `plan` relative to it) checks a refactoring plan and exits 3 while it breaks
a rule. The plan holds the sections `## Goal`, `## Target`, `## Safety net`,
`## Steps`, `## Not doing` and `## Open decisions`. Each step is a
`### S01: <title>` heading followed by `- **Field**: value` lines: Kind,
Technique, Anchor, Touches, Safety net, Main stays green because, Rollback,
Transitional element, Blocked by, Done when. Kind is exactly one of
characterize, tidy, structure, behaviour, expand, migrate, contract,
remove-transitional. An anchor is a backticked path (a fact row, with an
optional `#symbol`), an `ADR-0005` id, or `prerequisite-of:S02`. File paths
appear only in anchors, in Touches and in the Goal's evidence. The report is
`{ status, errors: [{ step?, rule, message }], stored_data_steps, steps, notes }`;
`stored_data_steps` lists the migrate and contract steps that touch a table,
column, migration, schema, database or stored data. Step size limits come from
`ticket_size` in routing.
`critique facts --json '{"repo": ..., "files": [...], "modules": [...]}'`
prints the runner's deterministic facts at HEAD's commit (ADR-0004): for each
named file its last commit, that commit's own committer date and its churn
(how many commits changed it), and for each named module (a file path) its
imports, fan-in, fan-out and instability over the named set, and the import
cycles among them. It holds no author and no commit message, gives the same
bytes for the same commit, sends nothing and writes nothing. A module in a
language the scan does not know (TypeScript/JavaScript, Python, Kotlin, Go and
Rust are) gets `language: null` and a note in `notes`.
With it on, the packet is a **repository packet**: it adds `tree/`, a sample
of the code chosen by rule (the files the records name, then the top
hotspots, each module's entry file, then the files on each import cycle),
`tree/MANIFEST.tsv` listing every tracked path with its line count, and
`facts/`, whose `INDEX.md` records every file the cap dropped. It names a
dropped file only when the records name it or it is a top hotspot; it counts
the other drops per directory and reason, with their bytes, so the index
stays small however many files are left out. Past its own cap,
`tree/MANIFEST.tsv` counts its least-ranked paths per directory at its end
and says how many. Vendored,
generated and lock files are never sent. A long file is sent in windows from
its first line, so `tree/<path>:<line>` keeps its number, and a citation
outside what the packet holds is rejected. A quote from `facts/` is a fact,
never a recorded decision. `/flow reviews` lists recent review
runs with their verdicts and spend, and never calls a review due.

`architecture-review` is the third review stage, for `/review-architecture`.
Its packet is the recovery stage's tree, `tree/MANIFEST.tsv`, `facts/INDEX.md`
and records, and under `references/` also the README and the root build
configuration (at most twelve files, 8 KiB each, a layer-rule config such as
`.dependency-cruiser.cjs`, `.importlinter` or `tach.toml` first). It reads no
history and needs the code permission (`code-not-allowed` without it). The
evidence rule `architecture` pre-verdicts a finding mechanically: an
`unasked-question` needs a trace that cites a file and line; a finding of a
`dependency-direction` check that is not a question needs a layer-rule config
in the packet (`no-layer-config`); a verdict word with no fact and no quoted
decision is `verdict-word`; a finding with no declared rule, fact or traced
consequence is `no-rule-or-consequence`; and a finding names the observable
that would show a fix worked (`no-observable`). In a deep run the
`decision-recoverer` critic's findings are judged by the recovery rule, are
never accepted and share the run's ten owner questions. Depth is deep above
20,000 lines of tracked source or with a `CONTEXT-MAP.md`.

`plan` is the refactoring plan's stage in the feature flow. A draft is a
refactor when a plan file exists for it, and the stage then takes the decisions
stage's place: `/flow` names `/critique-plan` for such a draft, and
`/critique-decisions` for one without. The plan lives under
`.scratch/<draft>/refactoring-plan.md` when the repository tracks specs as local
markdown, and otherwise in the git common directory, beside the flow state; it is
never committed. Its packet holds the plan under `artifact/`, the checker's report
(`check/plan.json`, the same as `check-plan`'s), the tree and facts at the head the
plan targets (the files its anchors and touches name first), and under
`references/` the ADRs in force and the glossary. It sends code, so it needs the
code permission. The `plan-critic` role raises findings that each break one named
rule at one step, with the severity the rule fixes; the evidence rule `plan`
leaves a finding whose location names no step of the plan or no rule (`no-plan-step`,
`no-plan-rule`), whose evidence does not quote that step (`no-step-quote`), or that
has no ADR quote, fact row or trace beside it (`no-plan-anchor`), as a hint. Spend
counts on the draft's flow. Depth is deep with more than 8 steps or a migrate or
contract step that touches stored data, or a risk term, and a second round is due
after more than three accepted critical findings.

A ticket review and a feature review send a **code packet**, computed at the
reviewed commit by rule. Its diff leaves out the hunks of every vendored,
generated and lock file (the same `exclude` globs and "do not edit" marker),
keeping one line that names each and says why. `tree/REPO-MAP.md`, named
first in the prompt, lists every TypeScript, JavaScript and Python file with
its top-level symbols and their signatures, ranked by how many other files
import the file and name the symbol. The prompt then lists **context
slices** instead of whole files: each changed function or block, the
symbols it calls, and the functions that call it, found through the import
and reference scan. `tree/` is capped like a repository packet: the slices
go in first, then the changed files, their importers and the rest of the
tree, in windows that keep their line numbers. A file cut short holds only
those lines, a run it does not hold is blank but for a marker, and a
citation of a line outside them is rejected. `facts/INDEX.md` records every
slice and every file the cap dropped or cut short: by name for the changed
files, their importers, the files holding a slice and any file the diff, a
ticket or the spec names, and counted per directory and reason, with their
bytes, for the rest of the tree.

A diff longer than one window (15,000 bytes, or `window_bytes` in the
prepare input) is cut into **windows** and reviewed window by window, so no
hunk is left out and no critic reads a whole large diff. The files go in
order, the changed source files, then the tests, then the docs, each group
by changed lines, most first; a window holds whole files while they fit, a
file over the window is cut at its hunks, and a hunk over it is cut by
lines, every piece under the file's header and an `@@` line of its own, so
a line keeps its number. The packet freezes each window as
`diff/part-NN.diff` (a diff that fits stays `diff/change.diff`, as before)
and the manifest's `code.windows` lists them. Fan-out runs every critic once
per window, up to four side by side, each in a copy of the packet that holds
its window only and a prompt that says it has part k of n; the findings of
all windows are merged, a citation of a line any window shows is checked
against it, and a window that failed is retried alone through the critic's
fallback. A run record is named `<critic id>-w<k>`.

When the largest window still does not fit beside the tickets, the spec,
the repo map and the facts index, the diff is sent in a window by file
instead of refused. It takes at most half the room those documents leave,
so the tree keeps room for the slices. Each hunk keeps its `@@` line, so a
line it shows can be cited as `tree/<path>:<line>` even where the tree does
not hold it; `facts/INDEX.md` lists each hunk left out by file and line,
and a citation of a line only a left-out hunk shows is rejected unless the
tree holds it. A deleted or emptied file's hunks are cited at their lines at
the base. When listing every drop it names would not fit, the facts index
takes a quarter of the room and ends each list of names with a line
counting what it leaves unlisted; the per-directory counts stay. Prepare still refuses with `packet-over-cap` when the
tickets, the spec, the repo map and the facts index's own text pass the
cap.

A **re-review** after a fix round names the commit the last review ended at:
prepare takes `"since": "<commit>"` and the diff runs from there to the head,
so the critics read only what the fix round changed. The manifest records it
as `code.since`, and `code.base_commit` is that commit. `"source_only": true`
leaves the test and doc files out of the diff, for a review of the source
alone. Neither changes the changed-file list the risk rules and the slices
read.

A ticket review starts with **triage**: the change is risky when a path
matches routing's `triage.risk_paths` (auth, crypto, migrations,
concurrency, API surface, infra), more than 300 lines changed, or the ticket
is labelled `risk:high`; otherwise the triage model answers yes or no: the
gateway address `triage.model.address` (`paid/qwen3.8-flash`, Go through
OpenCode) for a private repository, `public_address` (`auto/deepseek-flash`)
for a public one. The cold read asks the same way. Only an owner's override
that names a `client` (a `vibe-*` client) sends either through Vibe. Lines of
vendored, generated and lock files are not counted, and the model reads the
same filtered diff, which is not asked about when one read of it would cut it
short (over 2000 lines or 50 KB). A low-risk change skips the review, and the skip is
logged.

**Evidence decides.** A quote found in no packet file rejects its finding as
fabricated. A finding with no checkable evidence is a hint, reported and
never acted on. At `adr-review` every finding quotes a record under review,
a contradiction quotes two distinct files (records or references, never a
fact), and wording with two readings gives both as an input. At the code stages a finding is accepted only on a failing
test the orchestrator ran or a trace it walked.

## Lenses

The angle a critic reviews from, one or two per critic in routing; full text
in `lenses/`.

- `fidelity`: every decision carried out, nothing undecided added.
- `testability`: every requirement has a test that can pass or fail.
- `failure-modes`: what happens when a dependency fails, hangs or returns
  nothing.
- `security`: what data leaves the machine or repository, and to whom.
- `integration`: whether assumptions about existing interfaces, layout,
  configuration and versions hold.
- `operability`: how the owner learns it failed, and what state it leaves.
- `simplicity`: mechanisms no user story needs, or two for one problem.
- `unasked-questions`: choices made without saying who decided.
- `dependency-direction`: dependencies point inward, with the import cited.
- `domain-language`: one word, one meaning, and a named relation between contexts.
- `aggregates`: each invariant held by its root, and one transaction per aggregate.
- `coupling`: modules that depend on another's internals, or share one decision.
- `test-seams`: behaviour testable at a seam with no real database, network or clock.
- `spec-conformance`: the change delivers each criterion of the ticket and its spec, and nothing more (the Spec axis of a code review).
- `standards`: the change follows the repository's documented coding standards (the Standards axis of a code review).
- `quality-scenarios`: quality claims with a stimulus and a number, and a check for each structural decision.
- `adr-record`: one decision record at a time, for its content and never
  its headings: a sentence that states the decision, a rejected alternative
  with its reason, a cost, a context that does not presuppose the choice, a
  "because" tied to a stated force, dated outside claims, a confirmation
  where one is possible, one choice per record, and wording with only one
  reading. Each check fixes its severity.
- `decision-log`: the records as one log: records in force that contradict,
  a replacement with no status or link, and references nothing resolves,
  beyond what `check/adrs.json` reports. Documents only for now.
- `incremental-safety`: a refactoring plan's steps, each small and safe enough
  to ship alone: no mixed structure and behaviour change, a safety net before
  structure work, no big-bang interface change, an order that keeps main
  working, a way back from an irreversible step, no scaffold left behind. Each
  check fixes its severity.
- `evidence-anchoring`: a refactoring plan's steps, each standing on a fact,
  an ADR or a prerequisite the packet holds: no unanchored step, no stale
  hotspot ordered first, no target against an accepted ADR or closing an import
  cycle, no premature service split, no one-adapter seam, no deletion that
  leaves out the decision it removes. Each check fixes its severity.

### Check ids

Every lens bullet and every role rule opens with a **check id**: a
lower-case slug in backticks, then a colon, at the start of a top-level
bullet.

```markdown
- `dependency-fails`: For each external dependency (a process, a network
  call, a file, a service), ask what the artifact does when it fails, ...
```

The pattern is `^- \`([a-z0-9]+(?:-[a-z0-9]+)*)\`(?: \((critical|major|minor)\))?:`;
the bracketed severity is described below. In a lens every bullet
is a check, and a note that is not one goes in a paragraph after the list.
In a role the rules are the bullets of its first list; later lists, such as
evidence kinds and severity levels, carry no id. An id is unique within its
file and stays stable once shipped: renaming one starts its stats afresh.

Each finding names the check it comes from in its `check` field. Fan-out
reads the ids from the critic's own role and lenses; a finding that names no
check, or one its critic's prompt does not declare, becomes a hint
(`no-check` or `unknown-check`), unless the stage's evidence rule already
made it one. A merged finding keeps the check, and is judged against the
prompt, of the critic that raised it first. Each ledger finding line carries
`check`, or `null` when the finding named none or named something that is
not an id. `tests/test_critique_check_ids.py` fails on a check bullet without
an id, or an id used twice in one file.

A check may fix the severity of its findings, in brackets between the id
and the colon:

```markdown
- `no-rollback` (critical): A data step with no rollback step ...
```

Fan-out then sets the severity of a finding that names the check, whatever
the critic wrote, and keeps it as `declared_severity`. The orchestrator may
override it on its verdict with `severity` and `severity_reason`, a short
slug such as `copy-only-change`; record refuses an override without a
reason, one equal to the declared severity, and one on a finding whose check
fixes none. The overridden severity is the one that counts, for a second
round among others. Each ledger finding line carries `declared_severity`,
`severity_override` and `severity_reason`, or `null`. Only the files on the
validator's `DECLARES_SEVERITY` list may declare a severity; the list is
today the `adr-record` lens and the plan critic's two lenses,
`incremental-safety` and `evidence-anchoring`.

The `adr-record` checks and their fixed severities:

- `no-decision-sentence` (critical): no sentence states what was decided.
- `no-rejected-alternative` (major): no alternative turned down, or none
  with the reason it lost.
- `no-cost` (major): no cost, risk or negative consequence.
- `solution-in-context` (minor): a context that already states or argues
  for the choice.
- `no-because` (major): a choice with no "because" tied to a stated force.
- `undated-claim` (minor): a claim about the outside world with no date or
  source.
- `no-confirmation` (minor): a decision a test, lint rule or script could
  check, with no such check named. Needs `tree/`: a documents-only run
  skips it, and the critic and the report name it as skipped.
- `two-choices` (major): two choices in one record that could be reversed
  separately.
- `two-readings` (major): wording two readers would build differently, with
  both readings given.

The `adr-reviewer` role never argues that a chosen option is wrong and never
copy-edits; a record that fails the significance gate (`not-significant`) is
at most minor.


## Refute round

After you rule on the findings and before any fix or question, the runner's
`refute` command sends each accepted critical finding to one more critic.
Critical is the severity that counts: your verdict's `severity` override
when it gives one, else the severity fan-out set.
It is the first routed client of the stage, base before deep (each slot's
client, then its fallbacks), whose family neither raised the finding nor is
yours, that the allowlist permits and that can run now. It runs with the
`refuter` role, no lens, on the run's own packet; the finding goes in its
prompt, never in the packet, so a quote of the finding is no evidence.

The refuter answers in the finding format:

- no objection: an empty `findings` list with `no_findings_reason`;
- `refute` or `downgrade`: exactly one finding whose `check` names that
  rule of the refuter role, with the original category and location; a
  downgrade gives `major` or `minor` in `severity`.

Its evidence is checked like any finding's, with the stage's evidence rule.
A refutation that holds rejects the finding (`refuted`) when record runs; a
downgrade that holds lowers its severity and keeps it accepted. Anything
else leaves your verdict standing (`stands`, with the reason): a quote the
packet does not hold, nothing the stage counts as evidence, an answer
outside the three, or a refuter that failed or wrote to its packet. With no
eligible client the finding is `skipped`, and the skip is noted. The second
round counts only the criticals still accepted after the round.

Results go to `refute.json` in the run directory, a `## Refute round`
section of the report, and one `refute` line each in the ledger (the
finding, its check, the outcome and answer, and the refuter's client, model
and cost). A refuter's launch is logged like any critic's, so its spend
counts against the flow's Vibe cap, agy's against the day's quota, and a Pi
or OpenCode refuter's against its route's budget. A run
is refuted once, and only before it is recorded.

The stage skills run refute right after their verdicts, before any fix,
follow-up or owner question. They record a refuted finding as `rejected`
with `reason_code: "refuted"` themselves, since an accepted verdict at the
code stages needs a `follow_up` or `regression_test` that a refuted finding
never gets, and they name each skipped refute above the summary.

## Depth

Base runs a stage's base critics; deep adds its deep critics. The runner
chooses from signals in the artifact, each firing when its value is above
the threshold:

| Stage | Deep when |
|---|---|
| `decisions` | more than 40 decisions or 4000 words, or a risk term |
| `spec` | more than 30 user stories or 5000 words, a risk term, or `risk:high` |
| `tickets` | more than 10 tickets, a risk term, or `risk:high` on the spec |
| `ticket-review` | more than 600 changed lines or 3 risk-path hits, or `risk:high` |
| `feature-review` | `risk:high` on the spec |
| `adr-review` | more than 10 records under review, or a risk term |

Risk terms are auth, migration, payment, crypto, encryption, concurrency and
`public API`, with common variants, as whole words. Pass `base` or `deep` to a
stage skill to choose yourself; the summary's depth line names the signals
that fired either way.

## Budget and quota

- **Per try**: a critic of a ticket or feature review is held to 300
  seconds a try (`try_limit_s` in the fan-out input), however long its slot's
  `time_limit_s` is, so a model that has stopped answering is failed and
  retried at once; a slot's shorter limit stays. The retry follows the failed
  try with no wait between them. Other stages keep their slot's limit.
- **Per critic**: a price cap and a time limit. Vibe checks its cap between
  turns, so a critic can overshoot by one turn; where Vibe's figure can't be
  trusted, the runner charges the cap.
- **What a Vibe critic costs**: the runner computes it from the export's
  tokens at the client's `prices` in routing: uncached input at the input
  price, cached input at the cached price (10% of the input price, as
  Mistral bills it), output at the output price. That figure is what the
  ledger, Vibe's plan window, `/flow budget` and the reports use. Vibe's own
  `cost_usd` is kept beside it as `vibe_cost_usd`. A client with no prices,
  or an export with no token counts, falls back to Vibe's figure.
- **Vibe's plan limit**: Vibe is a subsidised plan, so it is counted against
  the plan's own windows, not a dollar cap of the runner's. Before a stage
  plans a Vibe critic it asks the model gateway for Vibe's plan limit — the
  windows this machine's `clients.vibe.plan_limits` declares, with what the
  machine-wide ledger says is spent in each. At or above the gateway's
  warning ratio (80%) the stage's summary carries the gateway's warning and
  the stage runs. At 100% of any window Vibe counts as unable to start, so a
  Vibe critic is dropped with the reason `quota` and the stage runs with the
  critics left. A fallback retry is checked again.
- **Antigravity under sandboxes**: Antigravity's login is the macOS keychain, which no
  sandbox holds, so while sandboxes are required (always, outside tests) its critic is
  dropped with the reason `unavailable` and the detail `antigravity: skipped: …`, and its
  slot takes the first fallback of a family not yet in the review.
- **Antigravity per day**: 20 invocations a UTC day
  (`antigravity_quota.daily_cap`). After 10 (`reserve_threshold`), the rest
  are kept for the spec and feature-review stages; other stages drop Gemini
  with the reason `quota` and use its fallback. Antigravity reports no cost.
- `/flow budget` shows the flow's Vibe spend, today's Antigravity count
  against the cap and reserve, and which stages would fall back now. The
  fallback it names is routing's alone; a real run also weighs the
  allowlist, your family and readiness, so it may pick a later one or leave
  the slot empty.

## Gates and the on/off switch

- **Commit gate**: a risky staged change needs a passing `/review-implementation` run
  for that exact staged change, matched by a hash taken at record time, fixes
  and kept tests included, so a change restaged or amended after its review
  needs another. A review fails ("do not commit") while an accepted critical
  finding is unfixed. A degraded review, in which no critic reported, does
  not pass either: the commit stays blocked until a `/review-implementation` run in
  which a critic reported, or the hooks are off.
- **Merge commits**: the commit gate also runs before a `git merge` or
  `git pull` that may record a merge commit, and before a `git commit` (or
  `git merge --continue`) while `MERGE_HEAD` is set. A merge goes through
  when every commit it brings in has a passing, non-degraded `/review-implementation`
  record (matched by the reviewed commit, or by the staged change it was made
  from) or was low-risk on its own, and the merge adds nothing beyond the
  clean auto-merge except manifest sha256 pins and rebuilt generated files
  (routing's `packet.exclude.generated` globs, or a "do not edit" marker).
  Otherwise its own changes, or the whole merge when a commit it brings in
  is unreviewed, are judged like any staged change. A merge that brings in
  more commits than routing's `gate.merge_commits` (50) is judged whole
  against HEAD, so the check stays within the gate's deadline. A merge after
  a command in the same line that moves HEAD (`git checkout`, `git switch`,
  `git commit` and the like) is blocked: run it as a command of its own. A
  pull is judged on the remote-tracking branch as it is before the pull
  fetches.
- **PR gate**: the feature review opens with `GATE: PASS` or
  `GATE: FAIL (<n> critical)`. It fails while an accepted critical finding,
  from this or an earlier feature review, has an open follow-up ticket. A
  gate holds for the head it reviewed: close each follow-up once its fix is
  on the feature branch, then `/flow finish` again.

[ADR-0002](../../docs/adr/0002-exactly-three-critique-hooks.md) allows three
hooks, for Claude Code and Codex only: `critique-commit-gate` (before
`git commit`, or a merge that records a merge commit), `critique-pr-gate` (before `gh pr create`, or a push outside
the feature branch patterns) and `critique-session-start` (one line
suggesting `/flow setup` when this machine's setup is missing or failing).
They do nothing until turned on (below), nothing in a repository that isn't opted in, call no model or
network, let the command through on their own errors, and block only on an
explicit FAIL, with one line naming the skill to run. Setup installs them
into Claude Code's `settings.json` and Codex's `hooks.json`, merged by name
beside your own hooks; Codex runs them once you trust them in `/hooks`, and
`/flow setup`'s "hooks installed" item checks that. The runner's `gate`
command decides both gates.

**On/off switch**: the hooks are opt-in and do nothing until you turn them
on, with `CRITIQUE_ON=1` in the environment or `{"enabled": true}` in
`~/.config/agent-kit/critique.json` (the per-machine critique configuration);
the session-start line is silent until then too. `CRITIQUE_OFF=1` in the
environment, or `{"disabled": true}` in the same file, turns every hook off
and wins over both. `/flow setup`'s kill-switch item shows which state this
machine is in and writes `enabled`. A stage you start yourself
(`/review-implementation` and the rest) still runs.

## Routing

`routing.json` beside this file holds the critic clients (CLI, model,
family, and for Vibe the model's `prices` in USD per million tokens:
`input`, `cached_input`, `output`, the same as its agent file's), each stage's base and deep rosters (client, role, lenses, price cap,
time limit), the `fallbacks`, the budget, the Antigravity quota, triage, the feature
branch patterns a push may update without a feature review (`gate`), the
stats thresholds and the repository packet's limits (`packet`: a 150 KB cap
in `cap_bytes`, 30 KB of fact files in `facts_cap_bytes`, a 30 KB
`tree/MANIFEST.tsv` in `manifest_cap_bytes`, a code packet's
20 KB repo map in `repo_map_cap_bytes`, 400-line windows in
`window_lines`, and the `exclude` globs for vendored, generated and lock
files; a file whose first lines say `@generated` or "do not edit" counts as
generated too). Model names live only there and in the
`critic-<model>` Vibe agent files.

No critic shares the orchestrator's family, and a stage runs one critic per
family. A critic that can't run (family not allowed, CLI missing or signed
out, quota) gives its slot to the first fallback that can: Mistral Small
falls back to GLM Flash, then Gemini Flash; Gemini Flash to GLM Flash. With none left the
stage runs with fewer critics, and with no critics at all it is reported
degraded and the flow goes on.

**Retune one machine** in `~/.config/agent-kit/critique-routing.json`, a JSON
merge patch over `routing.json`: name only what changes, `null` removes a
key, and a list is replaced whole. A bad merge is `invalid-routing`, naming
both files.

```json
{ "antigravity_quota": { "daily_cap": 50 } }
```

Vibe's plan limit is not routing's: it is the model gateway's, in
`~/.config/agent-kit/model-gateway.json` under `clients.vibe.plan_limits`. An
override that still names the removed `budget.vibe_flow_cap_usd` is ignored,
and `setup` says so.

A default for every machine is a change to agent-kit's
`skills/workstation/critique/routing.json`.

**OpenCode critics.** A client of kind `opencode` runs one critic or refuter
through OpenCode on one model, named as OpenCode launches it:
`litellm-opencode-go/<id>` (the Go account's route), `litellm-vibe-api/<id>`
(the general Mistral API keys), `litellm-free/free/<id>` (the free proxy) or
`opencode/<id>-free` (OpenCode's own free models). It names the model, the
model's family and its data scope; `binary` is optional and defaults to
`opencode`. Its routing name is `opencode-<paid|free>-<model>`:

```json
{
  "clients": {
    "opencode-paid-glm-flash": { "kind": "opencode", "model": "litellm-opencode-go/glm-5.3-flash", "family": "zhipu", "data_scope": "any" },
    "opencode-free-gemma": { "kind": "opencode", "model": "litellm-free/free/gemma-4-31b-it", "family": "google", "data_scope": "public", "free": true }
  }
}
```

A Vibe plan account (`litellm-vibe`, `litellm-vibe-study`) is used only by the
Vibe CLI, so routing refuses any other provider for an OpenCode critic, and a
Mistral model on the Go route, which does not serve it. A model on the free proxy
or OpenCode's own free models is marked `"free": true` with `"data_scope":
"public"`, and no other model is. The roster is the Flash models and the free
models, and each keeps the family it had: `opencode-paid-mistral-small` and
`opencode-paid-mistral-large` (mistral, `litellm-vibe-api`), `opencode-paid-glm` (zhipu,
`litellm-vibe-api/glm-5.3`, an opt-in model Go does not serve), `opencode-paid-glm-flash`
and `opencode-paid-deepseek-flash` (`litellm-opencode-go`), and the five free clients
below.

The runner launches it through the gateway's client run, as a delegation is
launched: in a Docker Sandbox (ADR-0019), in the critic's packet copy, read-only, with
the prompt as OpenCode's message and a run home of its own. The run's config denies every
tool but `read`, `grep` and `glob`, so there is no shell, no edit, no `webfetch` and no
`websearch`, and it declares no MCP server but the runner's search server. A critic that
searches reaches that server as `packet_grep`, `packet_list` and `packet_symbol`; in a
sandbox the runner serves it over HTTP on the host's loopback for the length of the critic
(the sandbox is allowed that one `host.docker.internal:<port>` rule), and outside one OpenCode
starts the runner's own program. `CRITIQUE_SEARCH_OFF=1` gives no critic a search server.

The JSON event stream is still checked after the run as a second layer. The review
is void (`unsafe-tool`) if the run called any tool other than those, or gave one a path
or glob that reaches past the packet (absolute, `~`, or a `..` that climbs out). The
tripwire catches writes as it does for every critic. An `error` event fails the critic
(`rate-limited` for a 429 or a quota, else `infrastructure-failure`) even though OpenCode
exits 0, and a launch the gateway refuses fails it as `unconfined`. The review's cost and
tokens are the stream's (`step_finish`), charged to the route's own account and never to the
flow's Vibe cap; the launch is logged in both ledgers with kind `opencode`. An OpenCode
client is ready when `opencode` is on `PATH`, the owner's OpenCode config has the model's
`litellm-<route>` provider (setup writes it) and `sbx version` answers. `/flow setup`
lists `opencode-signed-in` (free), one `critic:<client>` trivial prompt per OpenCode
client (cost `opencode`) and a read-only item that is not available, since the run config
and the stream check stand in for a live proof.

**Pi critics over LiteLLM.** A client of kind `pi` runs one critic or
refuter through Pi on a LiteLLM route. No shipped client is one any more: only a tier
reviewer (below) is launched through Pi, until Pi is deleted. It names the route's Pi provider,
the model id that route reaches, and the model's family; `binary` is
optional and defaults to `pi`. Its routing name is `pi-<route>-<model>`:

```json
{
  "clients": {
    "pi-vibe-study-glm": { "kind": "pi", "provider": "litellm-vibe-study", "model": "glm-5-3", "family": "zhipu", "data_scope": "any" }
  }
}
```

The provider must be `litellm-<route>`. That is the provider setup writes
into `~/.pi/agent/models.json`, with the route's key read from the secret
store at request time. The runner starts Pi in the critic's packet copy,
with the prompt on stdin, in a Docker Sandbox (ADR-0019; `sbx` is required, and a
machine without it refuses the critic with `sandbox-unavailable`; install it with
`brew trust docker/tap && brew install docker/tap/sbx` and sign in with `sbx login`):

```sh
# the sandbox holds <packet copy> read-only and <critic>/pi-agent written, and reaches the proxy alone
pi -p --mode json --no-session --offline --provider litellm-vibe-study --model glm-5-3 \
  --tools read,grep,find,ls --no-extensions --no-skills --no-prompt-templates --no-themes \
  --no-context-files --no-mcp --no-approve --system-prompt '<read-only reviewer>'
```

The sandboxed Pi gets only the variables the launch names (`PI_CODING_AGENT_DIR`,
`TMPDIR` and `PATH`), passed through an env file that is removed after the run.

A Pi critic in a sandbox searches its packet through the runner's own search server, which
the runner serves on the host: no sandbox image holds the program, so the server speaks MCP
over HTTP on the host's loopback instead, on a free port, for the length of the critic. The
sandbox is allowed that one `host.docker.internal:<port>` rule (and `localhost:<port>`), as it
is for the LiteLLM proxy. The server answers only for the critic's packet copy, the files
already mounted into the sandbox. A host that cannot start it fails the critic as
`unconfined`, with that reason.
`CRITIQUE_SEARCH_OFF=1` gives no critic a search server.

Pi's `read`, `grep`, `find` and `ls` run inside the Pi process itself, so a
sandbox around Pi's bash tool would not hold them. The whole process runs in the
sandbox instead (the gateway's launch path, ADR-0019). It can read
only its packet copy and its own agent directory, can write only that
directory, and can reach only the proxy's host and port. `<critic>/pi-agent` is made for
the one launch, with `PI_CODING_AGENT_DIR` pointing at it. Its
`models.json` (mode 0600) holds only the route's provider, with that
route's key written in as a literal. The runner reads the key from the
secret store just before the launch and deletes the directory when Pi ends.
The key is the route's own budgeted key: a hostile model could have Pi send
it back to the proxy, and nothing else secret is readable.

A critic that cannot be sandboxed never starts. That covers a machine where
`sbx` is missing, not signed in or cannot start a microVM, and a key that cannot be
read. The client is then unavailable with the reason, or the critic fails as
`unconfined`.

The JSON event stream is still checked after the run as a second layer.
The review is void (`unsafe-tool`) if the run used any tool other than
`read`, `grep`, `find` and `ls`, or gave one of them a path or glob that
reaches past the packet (absolute, `~`, or a `..` that climbs out). The
tripwire catches writes as it does for every critic. A provider error or an
aborted run fails the critic even though Pi exits 0. Pi has no time limit of
its own, so the outer timer is the slot's `time_limit_s`. The launch is
logged in both ledgers with kind `pi`, charged what Pi priced it at
(`usage.cost.total`, 0 when the provider's models carry no price). That
spend comes from the route's team budget, never from the flow's Vibe cap.
A Pi client is ready when `pi auth check --provider <provider>` answers
`ready`, `pi --offline --list-models <model>` lists the model under that
provider and `sbx version` answers. None of these calls
reaches a model. A Pi client that is not ready falls
back like any other. `/flow setup` lists `pi-signed-in` (free), one
`critic:<client>` trivial prompt per Pi client (cost `pi`), and a read-only
item that is not available, since no read-only proof is wired for Pi yet.

**OpenCode is the default critic.** In the shipped `routing.json` every stage's
base and deep slot is an OpenCode client or `agy`:
`opencode-paid-mistral-small` (mistral), `opencode-paid-glm-flash` (zhipu),
`opencode-paid-deepseek-flash` (deepseek) and `agy-gemini-flash-high` (google), so
each stage still has one critic per family and `distinct_families` holds. Each
OpenCode client has no fallback of its own, and the
Vibe-login clients (`vibe-mistral-small`, `vibe-glm-flash`, `vibe-deepseek-flash`)
spend the owner's Mistral account and run only when an owner's routing override
names them, so a slot whose OpenCode client cannot run stays empty.
`agy-gemini-flash-high` falls back to `opencode-paid-glm-flash` and, last,
`opencode-free-gemini-flash` (the Gemini free tier as `litellm-free/free/gemini-3.6-flash`). The work roster, the triage model and the cold
read are unchanged.

**Data scope.** A Pi or OpenCode client names the data scope of its route: `any`, or `public` for a
route whose key is for public work only (`free`, `tier-review`), which for an OpenCode client
is exactly a free model. The field
is required. A client with
`data_scope: public` is routed only to a repository GitHub says is public; for
any other repository it is dropped from the roster with the reason `data-scope`
(its slot goes to the next fallback), it is not kept as a fallback, and a refute
round passes it over. The run's manifest carries `public_repository: true` only
when GitHub said so at prepare, so a refute round applies the same bar as the run
it follows. No public-scope client leads a
slot in the shipped routing: `opencode-free-gemini-flash` is only a last fallback,
so it runs for a public repository when everything before it could not.

**Tier review (#908).** `critique tier-review` runs the spec critique on the
LiteLLM `tier-review` chain from one command: it prepares a run with `"roster":
"tier-review"`, fans out, and writes `<run_dir>/synthesis.md`. The reviewers are not
three calls to the alias, since LiteLLM answers an alias with the first step that is
available and all three could land on one family. `tier_review.rs` reads the chain
(a compiled-in copy of `registry/litellm-tiers.json`, so it cannot drift from the
snapshot) and takes the first step of each of three families in ladder order, free,
then Vibe Flash, then Go Flash, skipping a step whose data scope bars it (a free step
for a repository GitHub does not say is public), whose family the allowlist does not name,
is the writer's or is already taken, or whose last answer through the tier's key the
gateway ledger holds as a refusal that still stands. Each reviewer then calls its own
step model through the tier's key (`litellm-tier-review`, which holds the steps' access
groups), in a per-run Pi home behind the gateway's recording proxy, so the headers
LiteLLM answers with are seen. A reviewer counts only when those headers show the model
it asked for answered: a fallback, another serving model or no LiteLLM header fails it
(`routing-collapsed`, `routing-unseen`) and fan-out retries it through the first
fallback of a family not yet in the review (every eligible step of another family is a
fallback). Each reviewer's ledger line carries `tier`, `litellm_model_id`,
`served_model`, `attempted_fallbacks`, `fallback_fired`, `routing_capture` and `harness`,
as a delegation's does, under the gateway client `pi-tier-review` and with the step
model as `model`. A rate-limited reviewer (`rate-limited`) leaves its step cooled for the
next run. When fewer than three families reviewed the command prints `status: failed`
and exits 3; fewer than three resolvable families is the refusal `too-few-families`.
`GLM-5.3`, `Kimi K3.1 Pro` and `GPT-6 Luna` are in `tier-strong-open` only. The Pi
families `openai`, `alibaba`, `minimax` and `xiaomi` join the ones a critic and an
allowlist entry may name (the allowlist takes the last three).

**Free-only roster.** A run costs nothing when its critics are free models.
A free model is reached only as `litellm-free/free/<model>` (the `free` route's key,
which holds the access group `free` alone), where the
proxy tries every free copy of the model and never a paid one, or as OpenCode's own
`opencode/<id>-free`. Such a client
carries `"free": true` (allowed only with `"data_scope": "public"`), and a
stage's `free` slots, parallel to `work`, name only free clients; a free client's
fallbacks are free clients too. The shipped routing has five free clients, four on
`litellm-free` and one of OpenCode's own: `opencode-free-nemotron-ultra` (nvidia, `litellm-free/free/nemotron-3-ultra-550b-a55b`),
`opencode-free-gemma` (google, `litellm-free/free/gemma-4-31b-it`), `opencode-free-north-mini-code` (cohere,
`litellm-free/free/north-mini-code`), `opencode-free-beam` (reflection, `opencode/beam-free`, served only by OpenCode's own free models) and
`opencode-free-gemini-flash` (google, `litellm-free/free/gemini-3.6-flash`, the last fallback of
`agy-gemini-flash-high`). Each stage's `free` roster mirrors its base roster's roles
and lenses, and `opencode-free-north-mini-code` and `opencode-free-beam` are the fallbacks of
the first two. A run asks for it with `"roster": "free"` in
the prepare input. Free models are for public material only, so prepare refuses
(`not-public`) unless GitHub says the repository is public, and refuses
`no-free-roster` for a stage routing gives no free slots. Nothing else changes: the same
read-only tripwire, quote check, writer-family exclusion (the orchestrator's family
never critiques) and refute round, except that the round draws only on the stage's free
clients, so it costs nothing either (the manifest records `free_roster: true`).
`critique check-routing` also holds each free client on the proxy to the catalogue: its model must
be one the snapshot calls free (OpenCode's own free models are not proxy groups, so the snapshot has no word on them).

**Decide what to change** with `/critique-stats`: from the ledger
(`~/.local/share/agent-kit/critique/ledger.jsonl`, metadata only) it reports
each critic client's precision, unique catches, fabrication, cost and
failures per stage. It suggests a swap only on 20 or more adjudicated
findings, flags a stage with no unique catch across its last three features,
and never edits routing. Once a cell has those 20 adjudicated findings
(routing's `stats.min_adjudicated_findings`) the report adds its calibration:
precision over the older and the newer half of its findings, the drift
between them, and precision per severity. Two more tables follow: precision per
check id (accepted over accepted plus rejected, over every critic), and the
refute round's outcomes per stage and refuter client.
