## Rate each task

Give every task one tier and a one-line reason: what makes it that hard.

| Tier | It means | Example |
|---|---|---|
| trivial | Mechanical, no judgement | Rename a symbol; summarise a file |
| routine | Well specified, one module, has tests | Add a flag to one command with its tests |
| hard | Crosses modules, is subtle, or touches security | A change across modules; a subtle bug; a security-relevant change |
| frontier | Open-ended | A design with unclear requirements; a hard debugging session with no repro |

Write the rating as `<task>: <tier> - <reason>`; a task with no reason is not
rated yet: read more or ask the owner.

## Splitting tasks

Split a task until each piece fits one fresh context window and one tier.

- Separate writing from reviewing: the model that wrote a change does not review
  it.
- Make pieces independent, with disjoint files, so they run in parallel.
- Name each dependency: a piece that needs another's output says so.
- Claim a ticket with `claim acquire <repo> <key> --issue <n>` before starting it, and release it with
  `claim release <repo> <key> --issue <n>` when done, so two agents never work the same ticket.
- Rate the pieces again after the split. A split that leaves a piece at the same
  tier for the same reason did not help; split along a different line.


### Chunk writing work

A writing run that bundles many fixes fails more often and costs more per
failure: a run with 20 to 28 items loses its context, and one wrong item fails
the whole `check`. Cut writing work into runs of **3 to 5 related items that
touch one or two files**, and send the runs as one batch. Related means the
same module, the same kind of fix or the same test file, so the delegate learns
a pattern once and applies it.

Example: 24 clippy findings across 9 files become six runs.

| Run | Items | Files |
|---|---|---|
| 1 | 4 `needless_borrow` findings | `src/parse.rs` |
| 2 | 5 `too_many_lines` splits | `src/run.rs`, `src/run_helpers.rs` |
| 3 | 4 missing `# Errors` doc sections | `src/config.rs` |
| 4 | 3 `cast_possible_truncation` findings | `src/usage.rs`, `src/ledger.rs` |
| 5 | 4 test-only `unwrap` findings | `tests/run.rs` |
| 6 | 4 `match_same_arms` findings | `src/status.rs` |

Runs on different files go in parallel; two runs that need the same file
run one after the other, or the later one is cut from the earlier one's branch.

### Keep a repository brief

Cheap models repeat the same repository-specific mistakes. When a repository
has them, add a `delegate-brief.md` at its root and commit it on the `base` the
writing runs start from: the gateway prepends it, cut at 20000 characters, to
the prompt of every writing run for every client (a Codex run takes
`codex-brief.md` first when there is one). Put in it the lint rules that fire
most, the test harness API and a pointer to one exemplary test, as short
bullets. The run result's `brief` member says whether it was used. Do not
repeat the brief in each task prompt.
