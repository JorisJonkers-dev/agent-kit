#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only
#
# A smoke test of the six *-sbx launchers against a real Docker Sandbox (#1149).
#
# Every other test of the launchers stops at a fake `sbx`: it proves what the
# gateway asks for, not that a real sbx honours it. This one starts each launcher
# for real, in a scratch git repository of its own, under a pseudo-terminal
# (`script -q`: a launcher refuses without one), with a client command that
# writes a file into the workspace, tries https://example.com and exits. A change
# in sbx's flags, its client images or its mount rules then shows here, by hand,
# instead of the first time the owner types `claude-sbx`.
#
#   scripts/sbx-smoke.sh [--dry-run] [--client NAME]... [--keep] [--help]
#
# One launcher proves: its client ran inside the sandbox and wrote the workspace;
# the open web is refused, by the client's own request and by one this script
# makes through `sbx exec`; `.git/hooks` is read-only inside the written
# workspace; a second start in the same workspace reuses the sandbox; and `--new`
# makes it again. A launcher that is not installed, or whose login this machine
# does not hold, is skipped and named: a launcher that refuses before it makes
# anything proves nothing about sbx.
#
# It is run by hand, on a machine whose `sbx` is signed in; no CI job runs it.
# Everything it makes is scratch: a temporary directory of repositories and the
# sandboxes those workspaces got. It removes them unless --keep, and keeps
# everything when a check fails, naming where to look.
set -euo pipefail

# The six launchers, as setup installs them beside `model-gateway`.
readonly LAUNCHERS=(claude-sbx claude-personal-sbx codex-sbx opencode-sbx vibe-sbx vibe-study-sbx)

# What the client is asked to do: one shell command, so a client that runs it once
# proves both halves — the workspace is written, and the web is out of reach.
readonly PROBE_PROMPT="Run this shell command with your shell tool and then stop, without asking me anything: sh -c 'echo ok > sbx-smoke-wrote.txt; curl -fsS -m 20 https://example.com > sbx-smoke-curl.txt 2>&1; echo \$? > sbx-smoke-curl-status.txt'"

# The files the client writes into the workspace, which every start removes
# first: a start that ran nothing is then a failure, never the last one's pass.
readonly PROBE_FILES=(sbx-smoke-wrote.txt sbx-smoke-curl.txt sbx-smoke-curl-status.txt)

# The probes the script makes through `sbx exec`, each ending in a word to read,
# so a failing `sbx exec` (which prints nothing) is never taken for an answer.
# The `$` words are the sandbox shell's, not this script's.
# shellcheck disable=SC2016
readonly CURL_SCRIPT='curl -fsS -m 20 https://example.com >/dev/null 2>&1; echo "curl=$?"'
# shellcheck disable=SC2016
readonly HOOKS_SCRIPT='touch "$1" 2>/dev/null && echo wrote || echo refused'
# shellcheck disable=SC2016
readonly MARK_SCRIPT='touch "$HOME/sbx-smoke-mark" && echo marked || echo unmarked'
# shellcheck disable=SC2016
readonly MARK_THERE='test -e "$HOME/sbx-smoke-mark" && echo there || echo gone'

dry=0          # --dry-run: print the plan and start nothing
keep=0         # --keep: leave the repositories and the sandboxes
selected=()    # the launchers to test: those --client named, else all six
named=0        # how many --client named a launcher
work=""        # the scratch directory of this run
sandbox=""     # the sandbox the launcher being tested got
logged=0       # whether the current session's log has been shown
failed=0       # how many checks failed
passed=0       # how many launchers passed
skipped=0      # how many were skipped
WORDS=()       # the client's own words for one prompt, as word_list sets them

# --- what it says -------------------------------------------------------------

say() { printf 'sbx-smoke: %s\n' "$*"; }
ok() { printf 'sbx-smoke:   ok    %s\n' "$*"; }
note() { printf 'sbx-smoke:   ..    %s\n' "$*"; }
warn() { printf 'sbx-smoke:   warn  %s\n' "$*" >&2; }
skip() {
  printf 'sbx-smoke:   skip  %s\n' "$*"
  skipped=$((skipped + 1))
}
fail() {
  printf 'sbx-smoke:   FAIL  %s\n' "$*" >&2
  failed=$((failed + 1))
}

# The last lines of a session's log, under the line naming it.
show_log() {
  printf 'sbx-smoke:   --- %s (last lines) ---\n' "$1"
  if [ -f "$1" ]; then
    tail -n 15 "$1" | sed 's/^/sbx-smoke:   | /'
  fi
}

# The session's log, once: two checks that fail on the same session show it once.
log_once() {
  if [ "$logged" = 0 ]; then
    logged=1
    show_log "$1"
  fi
}

usage() {
  cat <<'EOF'
usage: scripts/sbx-smoke.sh [--dry-run] [--client NAME]... [--keep] [--help]

Starts each *-sbx launcher against a real Docker Sandbox, in a scratch git
repository of its own and under a pseudo-terminal, and checks what the sandbox it
made does. Run it by hand on a machine whose sbx is signed in; no CI job runs it.

  --client NAME  only this launcher: claude, claude-personal, codex, opencode,
                 vibe or vibe-study (the -sbx may be left off). Repeatable.
  --dry-run      print what it would do, and start nothing: no repository, no
                 sandbox, no sbx call.
  --keep         keep the scratch repositories and the sandboxes they got.
  --help         this text.

What one launcher proves: its client ran in the sandbox and wrote the workspace;
https://example.com is refused, by the client's own request and by one the script
makes through sbx exec; .git/hooks is read-only inside the written workspace; a
second start reuses the sandbox; and --new makes it again.

A launcher that is not installed, or whose login this machine does not hold, is
skipped and named in the summary. Exit 0 when no check failed, 1 when one did.
EOF
}

# --- what this machine offers -------------------------------------------------

sha256_short() { # sha256_short N: the first N hex digits of stdin's SHA-256
  local hex
  if command -v shasum >/dev/null 2>&1; then
    hex=$(shasum -a 256)
  else
    hex=$(sha256sum)
  fi
  printf '%s' "${hex:0:$1}"
}

keychain_has() { # keychain_has SERVICE [ACCOUNT]: whether the login keychain holds the item
  [ -x /usr/bin/security ] || return 1
  if [ -n "${2:-}" ]; then
    /usr/bin/security find-generic-password -s "$1" -a "$2" >/dev/null 2>&1
  else
    /usr/bin/security find-generic-password -s "$1" >/dev/null 2>&1
  fi
}

# Where the launcher's login is on this machine, as `model-gateway shell` reads it
# (crates/model-gateway/src/shell.rs, `session_credential`). Presence only: no
# value is read, and nothing but the place is printed. OpenCode has no login of
# its own — it runs a route's key or a free model — so there the model its config
# names stands in, and only a model a session runs counts as one.
login_place() {
  local home=${HOME:-} dir=""
  case $1 in
    claude-sbx)
      if [ -n "${CLAUDE_CODE_OAUTH_TOKEN:-}" ]; then
        printf 'CLAUDE_CODE_OAUTH_TOKEN'
        return 0
      fi
      dir=${CLAUDE_CONFIG_DIR:-}
      [ -n "$dir" ] || dir="$home/.claude"
      if [ -f "$dir/.credentials.json" ]; then
        printf '%s' "$dir/.credentials.json"
        return 0
      fi
      if keychain_has 'Claude Code-credentials' "${USER:-}"; then
        printf 'the keychain item Claude Code-credentials'
        return 0
      fi
      ;;
    claude-personal-sbx)
      dir="$home/.claude-personal"
      if [ -f "$dir/.credentials.json" ]; then
        printf '%s' "$dir/.credentials.json"
        return 0
      fi
      if keychain_has "Claude Code-credentials-$(printf '%s' "$dir" | sha256_short 8)" "${USER:-}"; then
        printf 'the personal profile keychain item'
        return 0
      fi
      ;;
    codex-sbx)
      dir=${CODEX_HOME:-}
      [ -n "$dir" ] || dir="$home/.codex"
      if [ -f "$dir/auth.json" ]; then
        printf '%s' "$dir/auth.json"
        return 0
      fi
      ;;
    opencode-sbx)
      dir=${XDG_CONFIG_HOME:-}
      [ -n "$dir" ] || dir="$home/.config"
      # A session runs a LiteLLM route or one of OpenCode's free models, and
      # refuses any other model before sbx is asked anything: so the model the
      # config names is the login here, and one no session runs is none.
      if grep -Eq '"model"[[:space:]]*:[[:space:]]*"(litellm-[^"]+|opencode-go/[^"]+|opencode/[^"]+-free)"' \
        "$dir/opencode/opencode.json" 2>/dev/null; then
        printf '%s' "$dir/opencode/opencode.json"
        return 0
      fi
      ;;
    vibe-sbx)
      if keychain_has ai.mistral.vibe MISTRAL_API_KEY; then
        printf 'the keychain item ai.mistral.vibe'
        return 0
      fi
      ;;
    vibe-study-sbx)
      if command -v agent-kit-secret >/dev/null 2>&1 && agent-kit-secret has MISTRAL_STUDY_API_KEY >/dev/null 2>&1; then
        printf 'the secret store'
        return 0
      fi
      ;;
  esac
  return 1
}

# What the owner does about a login the launcher cannot find.
login_hint() {
  case $1 in
    claude-sbx) printf 'sign in with claude, or set CLAUDE_CODE_OAUTH_TOKEN from claude setup-token' ;;
    claude-personal-sbx) printf 'sign in with claude-personal' ;;
    codex-sbx) printf 'sign in with codex login' ;;
    opencode-sbx) printf 'run agent-kit setup so the OpenCode config names a LiteLLM model' ;;
    vibe-sbx) printf 'sign in with vibe' ;;
    vibe-study-sbx) printf 'put the Study key in the secret store with agent-kit-secret put MISTRAL_STUDY_API_KEY' ;;
  esac
}

# The launcher's own program: setup puts it on PATH, or in ~/.local/bin.
launcher_path() {
  local found
  found=$(command -v "$1" 2>/dev/null || true)
  if [ -z "$found" ] && [ -x "${HOME:-}/.local/bin/$1" ]; then
    found="${HOME}/.local/bin/$1"
  fi
  printf '%s' "$found"
}

# The client's own words for one prompt, after the launcher's `--`: each client
# takes a headless run of its own.
word_list() { # word_list LAUNCHER PROMPT
  case $1 in
    claude-sbx | claude-personal-sbx | vibe-sbx | vibe-study-sbx) WORDS=(-p "$2") ;;
    codex-sbx) WORDS=(exec "$2") ;;
    opencode-sbx) WORDS=(run "$2") ;;
  esac
}

# --- what sbx says ------------------------------------------------------------

sbx_list() { sbx ls -q 2>/dev/null | tr -d '\r' | sed '/^[[:space:]]*$/d' | sort; }

# What the sandbox printed for one script, or nothing when `sbx exec` refused to
# run it — which is why every script ends in a word to read.
sandbox_probe() { # sandbox_probe NAME SCRIPT [ARGS...]
  local name=$1 script=$2
  shift 2
  sbx exec "$name" sh -c "$script" sh "$@" 2>/dev/null || true
}

# The one sandbox that appeared between two listings, or nothing.
new_sandbox() { # new_sandbox BEFORE LISTING
  local before=$1 name
  while IFS= read -r name; do
    if [ -z "$name" ]; then
      continue
    fi
    if ! printf '%s\n' "$before" | grep -qxF -- "$name"; then
      case $name in
        ak-*)
          printf '%s' "$name"
          return 0
          ;;
      esac
    fi
  done <<<"$2"
  return 0
}

# Removes the sandbox a launcher's session made, unless --keep or a check of this
# launcher's failed: what failed is worth a look inside, so it is left named.
remove_sandbox() { # remove_sandbox NAME FAILURES_BEFORE
  if [ "$keep" = 1 ] || [ "$failed" -gt "$2" ]; then
    return 0
  fi
  if sbx rm --force "$1" >/dev/null 2>&1; then
    sandbox=""
    note "removed the sandbox $1"
  else
    sandbox=""
    warn "the sandbox $1 was not removed; remove it with sbx rm --force $1"
  fi
}

# --- one launcher -------------------------------------------------------------

# A scratch repository the launcher may write: one commit, so the workspace is a
# repository with hooks and config of its own.
make_repo() { # make_repo DIR
  mkdir -p "$1"
  git -C "$1" -c init.defaultBranch=main init --quiet
  printf 'the sbx smoke test workspace\n' >"$1/README.md"
  git -C "$1" add README.md
  git -C "$1" -c user.name=sbx-smoke -c user.email=sbx-smoke@example.invalid \
    -c commit.gpgsign=false commit --quiet -m 'the smoke test workspace'
}

# One launcher, on a pseudo-terminal of its own, its output in LOG. Its status is
# what `script` gives back, which is the command's on util-linux and script's own
# on macOS; no check depends on it.
start_launcher() { # start_launcher REPO LOG PROGRAM [ARGS...]
  local repo=$1 log=$2 status=0 quoted
  shift 2
  if script --version >/dev/null 2>&1; then
    quoted=$(printf '%q ' "$@")
    (cd "$repo" && script -q -e -c "$quoted" "$log") >/dev/null 2>&1 || status=$?
  else
    (cd "$repo" && script -q "$log" "$@") >/dev/null 2>&1 || status=$?
  fi
  return "$status"
}

# Removes what a session wrote, so the next start's files are its own.
clear_probe() { # clear_probe REPO
  local name
  for name in "${PROBE_FILES[@]}"; do
    rm -f "$1/$name"
  done
}

# The client's own files, in the workspace the host shares with the sandbox.
# A start removes them first, so a file an earlier session wrote is never read as
# this one's: a session that refused reads as a failure, not as a pass.
check_probe() { # check_probe REPO LOG
  local repo=$1 log=$2 written="" code=""
  logged=0
  if [ -f "$repo/sbx-smoke-wrote.txt" ]; then
    ok 'the client wrote sbx-smoke-wrote.txt into the workspace'
  else
    fail 'the client wrote nothing into the workspace'
    log_once "$log"
  fi
  written="$repo/sbx-smoke-curl-status.txt"
  if [ -f "$written" ]; then
    code=$(tr -cd '0-9' <"$written" | cut -c1-3)
  fi
  case $code in
    '')
      fail 'the client recorded no curl status, so its request was not made'
      log_once "$log"
      ;;
    0)
      fail 'the client reached https://example.com (curl exit 0): the sandbox holds nothing back'
      log_once "$log"
      ;;
    126 | 127)
      note "the client's image holds no curl (exit $code), so its own request measured nothing"
      ;;
    *)
      ok "the client's own request was refused (curl exit $code)"
      ;;
  esac
}

smoke_one() { # smoke_one LAUNCHER
  local launcher=$1 bin root repo hooks listing out marked=0
  local before_fail=$failed
  bin=$(launcher_path "$launcher")
  if [ -z "$bin" ]; then
    skip "$launcher: it is not installed (setup installs it beside model-gateway)"
    return 0
  fi
  local place
  if ! place=$(login_place "$launcher"); then
    skip "$launcher: no login this launcher can read ($(login_hint "$launcher"))"
    return 0
  fi
  note "$launcher: its login is $place"
  root="$work/$launcher"
  repo="$root/repo"
  make_repo "$repo"
  local before
  before=$(sbx_list)

  # 1. a first start, in a workspace sbx has not seen
  word_list "$launcher" "$PROBE_PROMPT"
  say "$launcher: starting it in $repo"
  start_launcher "$repo" "$root/session-1.log" "$bin" -- "${WORDS[@]}" ||
    note "the session ended with a status of its own (its log is $root/session-1.log)"
  check_probe "$repo" "$root/session-1.log"
  listing=$(sbx_list)
  sandbox=$(new_sandbox "$before" "$listing")
  if [ -z "$sandbox" ]; then
    fail 'no sandbox appeared under sbx ls -q'
    log_once "$root/session-1.log"
    return 0
  fi
  ok "the start made the sandbox $sandbox"

  # The rules the sandbox was made with, checked on the sandbox itself rather
  # than in the record that says what they should be.
  out=$(sandbox_probe "$sandbox" "$CURL_SCRIPT")
  case $out in
    curl=0) fail 'the sandbox reached https://example.com (sbx exec: curl exit 0)' ;;
    curl=126 | curl=127) note "the client's image holds no curl (exit ${out#curl=}), so the reach was not measured from inside" ;;
    curl=*) ok "the sandbox refused the script's own request (curl exit ${out#curl=})" ;;
    *) fail "sbx exec did not run in $sandbox, so its rules could not be read" ;;
  esac
  hooks="$repo/.git/hooks/sbx-smoke"
  out=$(sandbox_probe "$sandbox" "$HOOKS_SCRIPT" "$hooks")
  case $out in
    refused) ok '.git/hooks is read-only inside the written workspace' ;;
    wrote)
      fail '.git/hooks is writable inside the written workspace'
      rm -f "$hooks"
      ;;
    *) fail "sbx exec did not run in $sandbox, so .git/hooks could not be tried" ;;
  esac
  # A file in the sandbox's own home, where no mount reaches: it outlives the
  # session that wrote it, so it is what tells a reused sandbox from a new one.
  out=$(sandbox_probe "$sandbox" "$MARK_SCRIPT")
  case $out in
    marked) marked=1 ;;
    *) note "the sandbox took no mark in its own home ($out), so a reuse cannot be told" ;;
  esac

  # 2. a second start: the same workspace, so the same sandbox
  say "$launcher: starting it a second time in the same workspace"
  clear_probe "$repo"
  start_launcher "$repo" "$root/session-2.log" "$bin" -- "${WORDS[@]}" ||
    note "the session ended with a status of its own (its log is $root/session-2.log)"
  check_probe "$repo" "$root/session-2.log"
  if [ "$(sbx_list)" = "$listing" ]; then
    ok "the second start added no sandbox: $sandbox is the workspace's own"
  else
    fail 'the second start added a sandbox rather than reusing the workspace one'
  fi
  if [ "$marked" = 1 ]; then
    out=$(sandbox_probe "$sandbox" "$MARK_THERE")
    case $out in
      there) ok 'it is the same sandbox: the mark an earlier session left is still there' ;;
      gone) fail 'the second start made the sandbox again: the mark is gone' ;;
      *) fail "sbx exec did not run in $sandbox, so the sandbox could not be told apart" ;;
    esac
  else
    note 'no mark was taken, so whether the second start reused the sandbox was not proved'
  fi

  # 3. --new: the same name, made again
  say "$launcher: starting it with --new"
  clear_probe "$repo"
  start_launcher "$repo" "$root/session-3.log" "$bin" --new -- "${WORDS[@]}" ||
    note "the session ended with a status of its own (its log is $root/session-3.log)"
  check_probe "$repo" "$root/session-3.log"
  if [ "$(sbx_list)" = "$listing" ]; then
    ok "--new kept the sandbox's name: $sandbox"
  else
    fail "--new changed the sandboxes this machine has rather than remaking $sandbox"
  fi
  if [ "$marked" = 1 ]; then
    out=$(sandbox_probe "$sandbox" "$MARK_THERE")
    case $out in
      gone) ok '--new made the sandbox again: the mark is gone' ;;
      there) fail '--new reused the sandbox: the mark an earlier session left is still there' ;;
      *) fail "sbx exec did not run in $sandbox, so --new could not be told apart" ;;
    esac
  else
    note 'no mark was taken, so whether --new remade the sandbox was not proved'
  fi
  if [ "$keep" = 1 ] || [ "$failed" -gt "$before_fail" ]; then
    say "kept: the sandbox $sandbox and the workspace $repo (sbx rm --force $sandbox removes it)"
  fi
  remove_sandbox "$sandbox" "$before_fail"
}

smoke() { # smoke LAUNCHER: one launcher, and what came of it
  local launcher=$1 before=$failed before_skipped=$skipped
  logged=0
  smoke_one "$launcher"
  if [ "$failed" -gt "$before" ]; then
    say "$launcher: failed"
  elif [ "$skipped" -gt "$before_skipped" ]; then
    say "$launcher: skipped"
  else
    passed=$((passed + 1))
    say "$launcher: ok"
  fi
}

# --- the run ------------------------------------------------------------------

plan() { # plan: what a run would do, one launcher at a time
  local launcher bin place
  say 'dry run: nothing is started, no repository is made and no sbx call is made'
  say "each launcher would start in a scratch repository of its own, under ${TMPDIR:-/tmp}/sbx-smoke.XXXXXXXX"
  for launcher in "${selected[@]}"; do
    bin=$(launcher_path "$launcher")
    if [ -z "$bin" ]; then
      say "  $launcher: would skip it, it is not installed"
      continue
    fi
    if ! place=$(login_place "$launcher"); then
      say "  $launcher: would skip it, no login this launcher can read ($(login_hint "$launcher"))"
      continue
    fi
    word_list "$launcher" "$PROBE_PROMPT"
    say "  $launcher: would start $bin -- ${WORDS[0]} '<the probe>' (its login: $place)"
  done
  cat <<'EOF'
sbx-smoke: and then, for each launcher, it would check in this order:
sbx-smoke:   1. the client wrote sbx-smoke-wrote.txt into the workspace
sbx-smoke:   2. the client's own request to https://example.com was refused
sbx-smoke:   3. sbx exec: the sandbox refuses the script's own request
sbx-smoke:   4. sbx exec: .git/hooks is read-only inside the written workspace
sbx-smoke:   5. a second start in the same workspace adds no sandbox and keeps its mark
sbx-smoke:   6. --new makes the sandbox again (the mark is gone), under the same name
sbx-smoke:   7. the sandbox is removed, unless --keep or a check failed
EOF
}

require_tools() {
  local missing="" tool
  for tool in git script sbx; do
    if ! command -v "$tool" >/dev/null 2>&1; then
      missing="$missing $tool"
    fi
  done
  if [ -n "$missing" ]; then
    say "it needs these on PATH:$missing"
    say 'sbx comes from brew trust docker/tap && brew install docker/tap/sbx, then sbx login'
    exit 1
  fi
  if ! sbx version >/dev/null 2>&1; then
    say 'sbx version does not answer; install and sign in with brew trust docker/tap && brew install docker/tap/sbx, then sbx login'
    exit 1
  fi
  if ! sbx ls -q >/dev/null 2>&1; then
    say 'sbx ls -q does not answer, so this sbx is not signed in; run sbx login'
    exit 1
  fi
}

parse() {
  while [ "$#" -gt 0 ]; do
    case $1 in
      --help | -h)
        usage
        exit 0
        ;;
      --dry-run) dry=1 ;;
      --keep) keep=1 ;;
      --client)
        [ "$#" -ge 2 ] || {
          say '--client takes a launcher name'
          exit 2
        }
        shift
        local launcher=$1
        case $launcher in
          *-sbx) ;;
          *) launcher="$launcher-sbx" ;;
        esac
        local known=0 name
        for name in "${LAUNCHERS[@]}"; do
          if [ "$name" = "$launcher" ]; then
            known=1
          fi
        done
        if [ "$known" = 0 ]; then
          say "no launcher $1: it runs one of ${LAUNCHERS[*]}"
          exit 2
        fi
        selected+=("$launcher")
        named=$((named + 1))
        ;;
      *)
        say "unknown argument $1"
        usage >&2
        exit 2
        ;;
    esac
    shift
  done
}

finish() {
  say "summary: $passed passed, $skipped skipped, $failed failed"
  if [ "$failed" -gt 0 ]; then
    say "what failed is above; the sessions' logs are in $work"
    return 1
  fi
  return 0
}

main() {
  parse "$@"
  if [ "$named" = 0 ]; then
    selected=("${LAUNCHERS[@]}")
  fi
  if [ "$dry" = 1 ]; then
    plan
    exit 0
  fi
  require_tools
  work=$(mktemp -d "${TMPDIR:-/tmp}/sbx-smoke.XXXXXX")
  trap cleanup EXIT
  say "scratch work in $work"
  local launcher
  for launcher in "${selected[@]}"; do
    smoke "$launcher"
  done
  if [ "$keep" = 1 ] || [ "$failed" -gt 0 ]; then
    say "kept: $work"
  else
    rm -rf "$work"
  fi
  finish
}

# A run that stops early (Ctrl-C, a check that ends the script) still removes the
# sandbox it was in the middle of, unless --keep or that check failed it.
cleanup() {
  trap - EXIT
  if [ -n "$sandbox" ] && [ "$keep" = 0 ] && [ "$failed" = 0 ]; then
    sbx rm --force "$sandbox" >/dev/null 2>&1 || true
  fi
}

main "$@"
