#!/usr/bin/env bash
# Line coverage for the cargo workspace, failing below 100 percent.
#
#   scripts/coverage.sh     # rustup toolchain with the llvm-tools component, jq
#
# NixOS: see docs/RUST.md (rustup, gcc and jq from nix shell). The nixpkgs
# rustc cannot be used: its instrumented binaries crash writing the profile.
#
# No new crate: rustc's own `-C instrument-coverage` writes the profiles and
# llvm-profdata / llvm-cov, taken from the same toolchain's llvm-tools
# component, read them. A mismatched LLVM is refused here, since its error
# otherwise is a profile-format version mismatch. src/main.rs files (the one exit-wrapper
# line each crate documents) and test code are excluded. Resolution goes through the
# packages proxy, as for every cargo command here.
set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
manifest=$root/scripts/Cargo.toml
target=${COVERAGE_TARGET_DIR:-$root/scripts/target/coverage}
min=${COVERAGE_MIN_LINES:-100}
# Not measured: dependencies and the toolchain, the src/main.rs exit wrappers,
# and test code (a tests.rs module or a tests/ directory). Test modules live
# in their own files for this reason; the standard is coverage of the
# production source, not of the tests that exercise it.
ignore='(/\.cargo/|/test-support/|/rustc/|/nix/store/|src/main\.rs$|/tests\.rs$|/tests/)'

command -v rustc >/dev/null && PATH="$(rustc --print sysroot)/lib/rustlib/$(rustc -vV | sed -n 's/^host: //p')/bin:$PATH"

for tool in cargo rustc jq llvm-profdata llvm-cov; do
    command -v "$tool" >/dev/null || { echo "coverage: $tool not on PATH (docs/RUST.md)" >&2; exit 2; }
done

rust_llvm=$(rustc -vV | sed -n 's/^LLVM version: \([0-9]*\)\..*/\1/p')
tool_llvm=$(llvm-cov --version | sed -n 's/.*LLVM version \([0-9]*\)\..*/\1/p')
if [ "$rust_llvm" != "$tool_llvm" ]; then
    echo "coverage: rustc uses LLVM $rust_llvm but llvm-cov is LLVM $tool_llvm; profiles would not match" >&2
    exit 2
fi

rm -rf "$target"
mkdir -p "$target/profiles"
export CARGO_TARGET_DIR=$target
export RUSTFLAGS="${RUSTFLAGS:-} -C instrument-coverage"
export LLVM_PROFILE_FILE=$target/profiles/cov-%p-%m.profraw

cargo test --locked --workspace --manifest-path "$manifest"

bins=()
while IFS= read -r line; do bins+=("$line"); done < <(cargo test --locked --workspace --no-run --message-format=json \
    --manifest-path "$manifest" 2>/dev/null \
    | jq -r 'select(.reason=="compiler-artifact" and .profile.test==true and .executable!=null) | .executable')
[ "${#bins[@]}" -gt 0 ] || { echo "coverage: no test binaries found" >&2; exit 2; }

llvm-profdata merge -sparse "$target"/profiles/*.profraw -o "$target/merged.profdata"
args=()
for b in "${bins[@]}"; do args+=(-object "$b"); done
llvm-cov report --instr-profile="$target/merged.profdata" \
    --ignore-filename-regex="$ignore" \
    --summary-only "${args[@]}" | tee "$target/report.txt"
pct=$(llvm-cov export --instr-profile="$target/merged.profdata" --summary-only \
    --ignore-filename-regex="$ignore" "${args[@]}" \
    | jq -r '.data[0].totals.lines.percent')
# Name the uncovered lines of every file below 100 percent, so a failure in the
# log says where, not only how many.
uncovered=$(llvm-cov export --instr-profile="$target/merged.profdata" --summary-only \
    --ignore-filename-regex="$ignore" "${args[@]}" \
    | jq -r '.data[0].files[] | select(.summary.lines.covered < .summary.lines.count) | .filename')
if [ -n "$uncovered" ]; then
    echo "coverage: uncovered lines (path:line: source)" >&2
    while IFS= read -r file; do
        llvm-cov show --instr-profile="$target/merged.profdata" --show-line-counts \
            --ignore-filename-regex="$ignore" "${bins[0]}" "${args[@]:2}" "$file" 2>/dev/null \
            | awk -F'|' -v f="$file" '$1 ~ /^ +[0-9]+$/ && $2 ~ /^ +0$/ { n = $1; gsub(/ /, "", n); src = $0; sub(/^[^|]*\|[^|]*\|/, "", src); print "  " f ":" n ": " src }' || true
    done <<< "$uncovered" >&2
    # A closure that never ran sits on a line the rest of which did: the summary
    # counts that line as uncovered, but --show-missing-lines prints only a line
    # with no executed region at all, so the listing above names nothing (#1127).
    # Name the zero-count function regions instead: the export carries each one
    # with its start line and column (its text format carries no column), limited
    # to the files the summary flagged above, which carry the same ignore filter,
    # once per place, so an instantiation another copy of the code covers is left
    # out. A region is [lineStart, colStart, lineEnd, colEnd, count, fileID,
    # expandedFileID, kind], so its start is elements 0 and 1 and its file is
    # element 5, the index into that function's own filenames. The program is a
    # quoted heredoc because its `$` names are jq's.
    listing=$(cat <<'JQ'
        def same_file($wanted; $path):
            any($wanted[]; . as $w
                | $w == $path or ($path | endswith($w)) or ($w | endswith($path)));
        ($files | split("\n") | map(select(length > 0))) as $wanted
        | [ (.data[0].functions // [])[]
            | . as $fn
            | ($fn.regions[0] // empty) as $region
            | ($fn.filenames[$region[5]] // "") as $path
            | select($path != "" and same_file($wanted; $path))
            | { file: $path, line: $region[0], column: $region[1],
                name: $fn.name, count: $region[4] } ]
        | group_by([.file, .line, .column])
        | map(select((map(.count) | max) == 0))
        | .[]
        | "  \(.[0].file):\(.[0].line):\(.[0].column): \(.[0].name)"
JQ
    )
    missing=$(llvm-cov export --instr-profile="$target/merged.profdata" \
        --ignore-filename-regex="$ignore" "${args[@]}" \
        | jq -r --arg files "$uncovered" "$listing")
    if [ -n "$missing" ]; then
        echo "coverage: uncovered functions (path:line:column: name)" >&2
        printf '%s\n' "$missing" >&2
    fi
fi
echo "coverage: workspace line coverage ${pct}% (required ${min}%)"
awk -v p="$pct" -v m="$min" 'BEGIN { exit !(p + 0 >= m + 0) }' \
    || { echo "coverage: below ${min}% line coverage" >&2; exit 1; }
