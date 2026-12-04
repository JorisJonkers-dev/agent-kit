## Rust guide

How to build, test and lint
- Check after each edit: `cargo check -p <crate> --message-format short`, the crate you changed first and the
  workspace only when the change crosses crates.
- Test: `cargo test -p <crate> <filter>` for the test you changed, then the crate, then the workspace.
- Lint: `cargo clippy --workspace --all-targets -- -D warnings` and `cargo fmt --all --check`. A warning is a failure.
- Read the repository's own check command first; it is the one the run is held to.

Idioms that commonly break
- Borrow rules: do not hold a `&` or `&mut` across a call that needs the owner; clone only when the data is small
  and the clone is the simplest honest fix. Never silence the checker with `unsafe`.
- `?` needs the error types to convert: add a `From` impl or `map_err` with context rather than `unwrap()` or
  `expect()` in library code. `unwrap()` is for tests and for cases a comment proves cannot fail.
- Match arms must be exhaustive: do not add `_ =>` to hide a new enum variant a change should handle.
- Clippy `-D warnings` rejects needless clones, `&Vec<T>` parameters (take `&[T]`), manual `map`/`unwrap_or`, and
  unused `Result` values. Fix the cause; an `#[allow]` carries a comment saying why, and is the last resort.
- Integer casts with `as` truncate silently; use `try_from` where the value comes from outside.
- Async code: never block in an `async fn`; do not hold a `MutexGuard` across an `.await`.
- A public signature is an interface: change one only when the change needs it, and update every caller in the diff.

What not to touch
- `Cargo.lock` unless a dependency really changed: never hand-edit it, and add or bump no dependency without asking.
- Generated files, vendored code and `target/`.
- Do not skip, `#[ignore]` or delete a failing test; fix the code or say why the test is wrong.

If this run has a language server
- Check its diagnostics after each edit, and use go-to-definition and references before renaming or changing a signature.
- There is no network: read a dependency from `cargo doc --offline` or the copy in `~/.cargo/registry`, not a site.
