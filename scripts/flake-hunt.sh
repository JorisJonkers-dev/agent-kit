#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only
# Files one issue per flaky test from the logs of a flake hunt (#1148).
#
#   scripts/flake-hunt.sh LOG_DIR [--dry-run]
#
# Each LOG_DIR/*.log holds the stdout and stderr of one
# `cargo test --workspace --no-fail-fast`, and its name without `.log` names the
# run (`linux-03`, `macos`), so an issue can name the runs a test failed in. A
# test is identified by the crate whose test binary ran it and its libtest name,
# read from the `Running`/`Doc-tests` line that binary prints above its results;
# the issue title is `flaky test: <crate>::<test>`, so the next hunt finds the
# issue the previous one opened and comments on it instead of opening a second.
# A closed issue whose test failed again is reopened.
#
# A log that printed no `test result:` line compiled nothing or crashed before
# testing, so it proves nothing: it is reported as an error and the hunt fails
# rather than passing quietly.
#
# Needs `gh` with issues write (GH_TOKEN), `awk` and `sort`. `--dry-run` prints
# what it would file and calls nothing.
# The issue text quotes commands in Markdown backticks, which are not meant to expand.
# shellcheck disable=SC2016
set -euo pipefail

usage() {
    echo "usage: flake-hunt.sh LOG_DIR [--dry-run]" >&2
    exit 2
}

label='type: test'
dir=${1:-}
[ -n "${dir}" ] || usage
shift

dry_run=no
for argument in "$@"; do
    case ${argument} in
        --dry-run) dry_run=yes ;;
        *) usage ;;
    esac
done
[ -d "${dir}" ] || { echo "flake-hunt: ${dir} is not a directory" >&2; exit 2; }

shopt -s nullglob
logs=("${dir}"/*.log)
[ "${#logs[@]}" -gt 0 ] || { echo "flake-hunt: no *.log in ${dir}" >&2; exit 2; }

work=$(mktemp -d)
trap 'rm -rf "${work}"' EXIT
: >"${work}/failed.tsv"
: >"${work}/blind.txt"

# One line per failing test per run: crate, test name, run.
for log in "${logs[@]}"; do
    run=$(basename "${log}" .log)
    if ! grep -qE '^test result: (ok|FAILED)' "${log}"; then
        printf '%s\n' "${log}" >>"${work}/blind.txt"
    fi
    # `Running unittests src/lib.rs (target/debug/deps/ci_helpers-1a2b3c)` names
    # the crate by its test binary, minus the hash; `Doc-tests ci_helpers` names
    # it outright. A failing test prints `test <name> ... FAILED`.
    awk -v run="${run}" '
        /^[[:space:]]*(Running|Doc-tests) / {
            crate = ""
            if (index($0, "(") > 0) {
                binary = $0
                sub(/^[^(]*\(/, "", binary)
                sub(/\).*$/, "", binary)
                count = split(binary, parts, "/")
                crate = parts[count]
                sub(/-[0-9a-f]+$/, "", crate)
            } else if ($1 == "Doc-tests") {
                crate = $2
            }
            next
        }
        /^test .+ \.\.\. FAILED/ {
            name = substr($0, 6)
            sub(/ \.\.\. FAILED.*$/, "", name)
            print (crate == "" ? "unknown" : crate) "\t" name "\t" run
        }
    ' "${log}" >>"${work}/failed.tsv"
done

# Group by test: the runs it failed in, in run-name order, and how many there
# were. `sort -u` orders the runs within a test because no test name has a tab.
sort -u "${work}/failed.tsv" | awk -F'\t' '
    {
        key = $1 "::" $2
        if (key != previous) {
            if (previous != "") print previous "\t" runs "\t" failed
            previous = key
            runs = $3
            failed = 1
        } else {
            runs = runs ", " $3
            failed += 1
        }
    }
    END { if (previous != "") print previous "\t" runs "\t" failed }
' >"${work}/flaky.tsv"

status=0
if [ -s "${work}/blind.txt" ]; then
    status=1
    while IFS= read -r log; do
        echo "flake-hunt: ${log} printed no 'test result:' line: it compiled or crashed instead of testing, so it proves nothing" >&2
    done <"${work}/blind.txt"
fi

count_of() {
    awk 'END { print NR }' "${1}"
}

if [ ! -s "${work}/flaky.tsv" ]; then
    if [ -s "${work}/blind.txt" ]; then
        echo "flake-hunt: ${#logs[@]} run(s), no test result in some of them; nothing to file" >&2
    else
        echo "flake-hunt: ${#logs[@]} run(s), every test passed; nothing to file"
    fi
    exit "${status}"
fi

run_url=''
if [ -n "${GITHUB_REPOSITORY:-}" ] && [ -n "${GITHUB_RUN_ID:-}" ]; then
    run_url="${GITHUB_SERVER_URL:-https://github.com}/${GITHUB_REPOSITORY}/actions/runs/${GITHUB_RUN_ID}"
fi

issue_body() {
    local key=$1
    local runs=$2
    local failed=$3
    local name=${key#*::}
    printf 'Flake hunt (#1148): `%s` failed in %s of %s runs.\n\n' "${key}" "${failed}" "${#logs[@]}"
    printf 'Failed in: %s\n\n' "${runs}"
    printf 'The nightly flake hunt (`.github/workflows/flake-hunt.yml`) runs `cargo test --workspace`'
    printf ' ten times on Linux, two at a time, and once on macOS, and opens one issue per test'
    printf ' that failed at least once.\n'
    if [ -n "${run_url}" ]; then
        printf '\nHunt run: %s\n' "${run_url}"
    fi
    printf '\nRerun it alone with `cargo test --locked --manifest-path scripts/Cargo.toml -- %s`,\n' "${name}"
    printf 'then with two of those at once: a test that passes alone and fails beside another is\n'
    printf 'the flake this hunt exists to find.\n'
}

issues="${work}/issues.tsv"
: >"${issues}"
if [ "${dry_run}" = no ]; then
    # One listing for the whole hunt. The hunt owns its label and its titles, so
    # an exact title match under it is the issue the hunt opened before,
    # whatever its state.
    gh issue list --state all --label "${label}" --limit 1000 --json number,title,state \
        --jq '.[] | [.number, .state, .title] | @tsv' >"${issues}"
fi

opened=0
commented=0
reopened=0
while IFS=$'\t' read -r key runs failed; do
    title="flaky test: ${key}"
    marker="Failed in: ${runs}"

    if [ "${dry_run}" = yes ]; then
        echo "would file ${title} (${marker})"
        continue
    fi

    found=$(awk -F'\t' -v title="${title}" '$3 == title { print $1 "\t" $2; exit }' "${issues}")
    number=${found%%$'\t'*}
    state=${found#*$'\t'}
    if [ -z "${number}" ]; then
        gh issue create --title "${title}" --label "${label}" --body "$(issue_body "${key}" "${runs}" "${failed}")"
        echo "opened ${title} (${marker})"
        opened=$((opened + 1))
        continue
    fi

    said=$(gh issue view "${number}" --json body,comments --jq '([.body] + [.comments[].body]) | join("\n")')
    case ${state} in
        CLOSED | closed)
            gh issue reopen "${number}"
            echo "reopened #${number} ${title}: it failed again"
            reopened=$((reopened + 1))
            ;;
    esac
    case ${said} in
        *"${marker}"*) echo "#${number} ${title} already names these runs" ;;
        *)
            gh issue comment "${number}" --body "${marker}"
            echo "commented on #${number} ${title} (${marker})"
            commented=$((commented + 1))
            ;;
    esac
done <"${work}/flaky.tsv"

flaky=$(count_of "${work}/flaky.tsv")
if [ "${dry_run}" = yes ]; then
    echo "flake-hunt: dry run, ${#logs[@]} run(s), ${flaky} flaky test(s) would be filed"
else
    echo "flake-hunt: ${#logs[@]} run(s), ${flaky} flaky test(s): ${opened} opened, ${commented} commented, ${reopened} reopened"
fi
exit "${status}"
