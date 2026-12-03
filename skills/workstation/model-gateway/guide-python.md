## Python guide

How to build, test and lint
- Use the project's own tool (`uv run`, `poetry run`, or the virtualenv named in `pyproject.toml`); do not
  `pip install` into the system interpreter.
- Test: `<runner> pytest -q` (narrow to the files you changed first). Lint and format: `ruff check` and
  `ruff format --check` when `pyproject.toml` configures them. Type-check with the configured `pyright` or `mypy`.
- The repository's own check command is the one the run is held to.

Idioms that commonly break
- Mutable default arguments (`def f(x=[])`) are shared between calls; use `None` and create the value inside.
- Type hints are checked: annotate public functions, use `X | None` rather than leaving `None` unstated, and do not
  silence the checker with `# type: ignore` or `Any` without a reason in a comment.
- Catch the narrowest exception; never a bare `except:`. Re-raise with `raise ... from error` to keep the cause.
- Open files and processes with `with`; pass `encoding="utf-8"` to `open` and `text=True` to `subprocess`.
- Use `pathlib.Path` for paths and `subprocess.run([...], check=True)` with a list, never `shell=True` on input.
- Imports: keep them at the top, absolute, and in the order the linter wants.
- Tests must not touch the network, the real home directory or the wall clock; use fixtures and `tmp_path`.

What not to touch
- Lockfiles (`uv.lock`, `poetry.lock`) unless a dependency really changed.
- Generated code, virtualenvs and caches (`.venv/`, `__pycache__/`).
- Do not skip, `xfail` or delete a failing test; fix the code or say why the test is wrong.

If this run has a language server
- Check its diagnostics after each edit, and use go-to-definition and references before renaming or changing a signature.
