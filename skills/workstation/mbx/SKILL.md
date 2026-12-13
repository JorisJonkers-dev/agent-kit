---
name: mbx
description: Build and test Rust through mbx (mr-boxington), the machine's shared Rust build cache. Use before running cargo on a workstation that has mbx, and when builds of several worktrees of one repository run at once or a cached build is unexpectedly slow.
---

# mbx

mbx runs every Cargo command against one shared cache: compilations, managed
target directories and one compile scheduler for the whole machine. agent-kit
setup installs it with mise, runs `mbx setup` (a Cargo shim in mbx's data
folder, and mise's global `cargo` wrapper), and writes
`~/.config/mbx-agents.env`.

## Before cargo

Start each shell command that runs cargo with the env file, so the shim is
first on PATH:

```sh
. ~/.config/mbx-agents.env; cargo test -p my-crate
```

Check that it took: `command -v cargo` names mbx's shim
(`.../mbx/bin/cargo`), and `mbx setup --status` says it is current.

## Rules

- Never set `CARGO_TARGET_DIR`, and never pass `--target-dir` or `--config`.
  Each turns mbx's managed targets and lanes off for that build.
- No `cargo clean`. mbx collects its own cache down to its budget; cleaning
  throws away what every other checkout shares.
- Workspace crates do not dedupe concurrent compiles. Before starting several
  worktrees of one repository in parallel, build once from one checkout (the
  same command they will run) to warm the cache, then start the others.
- A build that recompiles what it should have reused: `mbx explain --last`
  says why (a changed flag, environment variable, path or feature).

## The many-worktrees profile

A machine that builds many worktrees of the same repositories applies the
settings profile in [docs/SETUP.md](https://github.com/JorisJonkers-dev/agent-kit/blob/main/docs/SETUP.md#mbx):
`AGENT_KIT_MBX_PROFILE=many-worktrees` on a setup run. `mbx settings ls`
shows what is set; change one with `mbx settings set <key> <value>`.
