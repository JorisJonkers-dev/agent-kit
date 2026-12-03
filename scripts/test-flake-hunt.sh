#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only
# Tests scripts/flake-hunt.sh against stub cargo logs and a stub `gh`: no
# network, no cargo, no gh CLI. Run from anywhere: scripts/test-flake-hunt.sh
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
hunt="$ROOT/scripts/flake-hunt.sh"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }

# The stub `gh` records every call and answers `issue list` and `issue view`
# from the files each case writes, so a case states the hunt's own state.
calls="$tmp/calls"
mkdir -p "$tmp/bin"
cat >"$tmp/bin/gh" <<'STUB'
#!/usr/bin/env bash
printf '%s\n' "$*" >>"$GH_CALLS"
case "$1 $2" in
    'issue list') cat "$GH_ISSUES" ;;
    'issue view') cat "$GH_SAID" ;;
esac
exit 0
STUB
chmod 0755 "$tmp/bin/gh"

# reset: a fresh call log and an empty set of issues.
reset() {
    : >"$calls"
    : >"$tmp/issues"
    : >"$tmp/said"
}

run_hunt() { # LOG_DIR [ARGS...]
    local dir=$1
    shift
    PATH="$tmp/bin:$PATH" GH_CALLS="$calls" GH_ISSUES="$tmp/issues" GH_SAID="$tmp/said" \
        "$hunt" "$dir" "$@"
}

# A cargo test log: the binary's line, one test, then the summary. No test name
# writes a clean log, for a run where the one test passed.
log() { # PATH CRATE BINARY_HASH TEST STATUS
    local path=$1
    local crate=$2
    local hash=$3
    local test=$4
    local status=$5
    {
        printf '     Running unittests src/lib.rs (%s/target/debug/deps/%s-%s)\n\n' "$tmp" "$crate" "$hash"
        if [ -z "$test" ]; then
            printf 'test tests::all_good ... ok\n\ntest result: ok. 1 passed; 0 failed\n'
        else
            printf 'test %s ... %s\n\ntest result: FAILED. 0 passed; 1 failed\n' "$test" "$status"
        fi
    } >"$path"
}

logs="$tmp/logs"
mkdir -p "$logs"

# 1. Every run passed: nothing to file, and gh is not called at all.
reset
log "$logs/linux-01.log" ci_helpers 1a2b3c '' ''
run_hunt "$logs" >"$tmp/out" || fail "a passing hunt failed: $(cat "$tmp/out")"
grep -q 'every test passed; nothing to file' "$tmp/out" || fail "a passing hunt said: $(cat "$tmp/out")"
[ ! -s "$calls" ] || fail "a passing hunt called gh: $(cat "$calls")"
echo "ok a passing hunt files nothing"

# 2. One test failed in one of two runs: one issue, labelled, naming the run.
reset
log "$logs/linux-01.log" ci_helpers 1a2b3c 'args::tests::parses' FAILED
log "$logs/linux-02.log" ci_helpers 1a2b3c '' ''
run_hunt "$logs" >"$tmp/out" || fail "the hunt failed: $(cat "$tmp/out")"
grep -q '^issue create --title flaky test: ci_helpers::args::tests::parses --label type: test --body ' "$calls" \
    || fail "no issue was opened: $(cat "$calls")"
grep -q 'Failed in: linux-01$' "$calls" || fail "the issue does not name the run: $(cat "$calls")"
grep -q 'failed in 1 of 2 runs' "$calls" || fail "the issue miscounts the runs: $(cat "$calls")"
grep -q '1 opened' "$tmp/out" || fail "the summary hides the issue: $(cat "$tmp/out")"
echo "ok a flaky test is filed with its runs"

# 3. The same test in two crates is two tests, and the runs add up in order.
reset
log "$logs/linux-01.log" ci_helpers 1a2b3c 'tests::adds' FAILED
log "$logs/linux-02.log" ci_helpers 1a2b3c 'tests::adds' FAILED
log "$logs/linux-03.log" agent_launcher 9f8e7d 'tests::adds' FAILED
run_hunt "$logs" >"$tmp/out" || fail "the hunt failed: $(cat "$tmp/out")"
[ "$(grep -c '^issue create' "$calls")" = 2 ] || fail "expected two issues: $(cat "$calls")"
grep -q 'Failed in: linux-01, linux-02$' "$calls" || fail "the runs are not in order: $(cat "$calls")"
grep -q 'agent_launcher::tests::adds' "$calls" || fail "the crate is not named: $(cat "$calls")"
echo "ok one issue per crate and test"

# 4. An open issue that already names these runs is left alone.
reset
printf '12\tOPEN\tflaky test: ci_helpers::tests::adds\n' >"$tmp/issues"
printf 'Body\n\nFailed in: linux-01\n' >"$tmp/said"
log "$logs/linux-01.log" ci_helpers 1a2b3c 'tests::adds' FAILED
rm -f "$logs/linux-02.log" "$logs/linux-03.log"
run_hunt "$logs" >"$tmp/out" || fail "the hunt failed: $(cat "$tmp/out")"
grep -q '^issue comment' "$calls" && fail "an unchanged issue was commented on: $(cat "$calls")"
grep -q 'already names these runs' "$tmp/out" || fail "the hunt did not say so: $(cat "$tmp/out")"
echo "ok an unchanged issue is left alone"

# 5. A different set of runs is a comment on the open issue, not a second one.
reset
printf '12\tOPEN\tflaky test: ci_helpers::tests::adds\n' >"$tmp/issues"
printf 'Body\n\nFailed in: linux-09\n' >"$tmp/said"
run_hunt "$logs" >"$tmp/out" || fail "the hunt failed: $(cat "$tmp/out")"
grep -q '^issue comment 12 --body Failed in: linux-01$' "$calls" || fail "no comment: $(cat "$calls")"
grep -q '^issue create' "$calls" && fail "a second issue was opened: $(cat "$calls")"
echo "ok a new night comments instead of opening"

# 6. A closed issue whose test failed again is reopened.
reset
printf '7\tCLOSED\tflaky test: ci_helpers::tests::adds\n' >"$tmp/issues"
printf 'Body\n\nFailed in: linux-01\n' >"$tmp/said"
run_hunt "$logs" >"$tmp/out" || fail "the hunt failed: $(cat "$tmp/out")"
grep -q '^issue reopen 7$' "$calls" || fail "the issue was not reopened: $(cat "$calls")"
grep -q '1 reopened' "$tmp/out" || fail "the summary hides the reopen: $(cat "$tmp/out")"
echo "ok a returned flake reopens its issue"

# 7. A log with no test result proves nothing: the hunt says so and fails.
reset
printf 'error[E0432]: unresolved import\n' >"$logs/linux-01.log"
run_hunt "$logs" >"$tmp/out" 2>"$tmp/err" && fail "a hunt with no tests passed"
grep -q 'proves nothing' "$tmp/err" || fail "the blind run was not reported: $(cat "$tmp/err")"
[ ! -s "$calls" ] || fail "a blind hunt filed something: $(cat "$calls")"
echo "ok a log without test results fails the hunt"

# 8. --dry-run says what it would file and calls nothing.
reset
log "$logs/linux-01.log" ci_helpers 1a2b3c 'tests::adds' FAILED
run_hunt "$logs" --dry-run >"$tmp/out" || fail "the dry run failed: $(cat "$tmp/out")"
grep -q 'would file flaky test: ci_helpers::tests::adds (Failed in: linux-01)' "$tmp/out" \
    || fail "the dry run said: $(cat "$tmp/out")"
[ ! -s "$calls" ] || fail "a dry run called gh: $(cat "$calls")"
echo "ok --dry-run calls nothing"

# 9. Bad usage is exit 2.
reset
"$hunt" >/dev/null 2>&1 && fail "no argument passed"
"$hunt" "$logs" --nope >/dev/null 2>&1 && fail "an unknown flag passed"
mkdir -p "$tmp/empty"
"$hunt" "$tmp/empty" >/dev/null 2>&1 && fail "a directory without logs passed"
echo "ok bad usage is refused"

echo "ok flake-hunt"
