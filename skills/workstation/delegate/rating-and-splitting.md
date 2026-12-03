## Rate each task

Give every task one tier and a one-line reason: what makes it that hard.

| Tier | It means | Example |
|---|---|---|
| trivial | Mechanical, no judgement | Rename a symbol; summarise a file |
| routine | Well specified, one module, has tests | Add a flag to one command with its tests |
| hard | Crosses modules, is subtle, or touches security | A change across modules; a subtle bug; a security-relevant change |
| frontier | Open-ended | A design with unclear requirements; a hard debugging session with no repro |

Rate the task as the worker will get it. When your brief names the files, the functions and the tests and
says what each change does, the judgement is already made: rate it `routine` even if the change is
security-relevant, and give the review of the result to a different, stronger model. Example: "let one
client reach repositories of one owner" with a brief that lists the match arms, the config key and the
tests is `routine`; deciding which clients may reach them was the `hard` part, and you did it.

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

- Chunk writing work: one writing run takes 3 to 5 related items touching one or two files. A run that bundles
  20 to 28 fixes fails more often and costs more per failure. Example: 24 clippy findings across 9 files are six
  runs, each one lint kind in one or two files (4 `needless_borrow` in `parse.rs`; 5 `too_many_lines` in `run.rs`
  and `run_helpers.rs`; and so on), sent as one batch. Runs that need the same file go one after the other.
- Keep a `delegate-brief.md` at the repository root (committed on the run's `base`): the gateway adds it to
  every writing prompt as repository data, cut at 20000 characters (a symlink is never read). Put the lint rules that fire most, the test harness API and a
  pointer to one exemplary test in it, so no task prompt repeats them.
- Give a writing run an `inner_check` (a fast compile or lint command, for claude, vibe or opencode) so the delegate
  sees those errors itself instead of the caller's `check` finding them after it has finished; see `writing-runs.md`.
- For a writing run with `repair` that a cheap model may loop on, add an `advisor` (`{"client": "claude", "model": "..."}`,
  the account named): after each failed check one short no-tools call to a strong model points the cheap worker at the fix,
  and a check that fails the same way twice stops the run as `no-progress`. See `writing-runs.md`.
