## Rust guide

How to build, test and lint
- Build: `cargo build --workspace --all-targets`. Test: `cargo test -p <crate>` for the crate you changed, then the workspace.
- Lint: `cargo clippy --workspace --all-targets -- -D warnings` and `cargo fmt --all --check`. A warning is a failure.
- Read the repository's own check command first; it is the one the run is held to.

Idioms that commonly break
- Borrow rules: do not hold a `&` or `&mut` across a call that needs the owner; clone only when the data is small
  and the clone is the simplest honest fix. Never silence the checker with `unsafe`.
- `?` needs the error types to convert: add a `From` impl or `map_err` with context rather than `unwrap()` or
  `expect()` in library code. `unwrap()` is for tests and for cases a comment proves cannot fail.
- Match arms must be exhaustive: do not add `_ =>` to hide a new enum variant a change should handle.
- Clippy `-D warnings` rejects needless clones, `&Vec<T>` parameters (take `&[T]`), manual `map`/`unwrap_or`, and
  unused `Result` values. Fix the cause, not with `#[allow]`.
- Integer casts with `as` truncate silently; use `try_from` where the value comes from outside.
- Async code: never block in an `async fn`; do not hold a `MutexGuard` across an `.await`.

What not to touch
- `Cargo.lock` unless a dependency really changed; never add or bump a dependency to make a test pass.
- Generated files, vendored code and `target/`.
- Do not skip, `#[ignore]` or delete a failing test; fix the code or say why the test is wrong.

If this run has a language server
- Check its diagnostics after each edit, and use go-to-definition and references before renaming or changing a signature.
