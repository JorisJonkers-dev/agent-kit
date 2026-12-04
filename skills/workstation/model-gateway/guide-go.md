## Go guide

How to build, test and lint
- Build: `go build ./...`. Vet: `go vet ./pkg/...`. Test: `go test -count=1 -run '^TestName$' ./pkg` for what you
  changed, then `go test ./...` (add `-race` for code with goroutines).
- Format with `gofmt -l <changed files>` (it must list nothing); `golangci-lint run --new-from-rev=origin/main` when
  the repository has a config for it, so the findings are the ones this change introduced.
- The repository's own check command is the one the run is held to.

Idioms that commonly break
- Errors are values: check every `err`, wrap with `fmt.Errorf("doing x: %w", err)`, and compare with `errors.Is` or
  `errors.As`, never by string. Do not discard an error with `_` and a comment; return it.
- Loop variables and goroutines: pass the value in, or rely on the Go version's per-iteration variable only when
  `go.mod` says `go 1.22` or later.
- Always give a goroutine a way to stop (a `context.Context` or a closed channel) and a waiter, or it leaks.
- `context.Context` is the first parameter of everything that does I/O; never store it in a struct.
- Close what you open (`defer f.Close()` after the error check), and call `cancel()` from `context.WithCancel`.
- A nil map panics on write; a nil interface holding a typed nil pointer is not `== nil`.
- Table-driven tests: name each case, call `t.Helper()` in helpers, and use `t.TempDir()` for files.
- Keep packages small and exported names documented; do not export what the package itself does not need.

What not to touch
- `go.sum` and `go.mod` unless a dependency really changed: run `go mod tidy`, never hand-edit them, and add no
  module without asking.
- Generated files (`*.pb.go`, `*_gen.go`) and `vendor/`: change the source and regenerate.
- Do not `t.Skip` or delete a failing test; fix the code or say why the test is wrong.

If this run has a language server
- Check its diagnostics after each edit, and use go-to-definition and references before renaming or changing a signature.
