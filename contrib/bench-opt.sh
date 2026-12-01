#!/bin/bash
# Phase 1.8: opt-level 2 against 3 for port's own code (fat LTO, 1 codegen unit in both).
# Builds two release binaries in separate target dirs, then times port's native commands with
# hyperfine. Your RUSTFLAGS (e.g. -C target-cpu=native) are used for both, unchanged.
#
#   contrib/bench-opt.sh
#
# Writes docs/perf-runs/opt-<date>.md. Read-only apart from the two target dirs.
set -u
command -v hyperfine >/dev/null || { echo "hyperfine not found"; exit 1; }
OUT=docs/perf-runs/opt-$(date -u +%Y-%m-%d-%H%M).md
mkdir -p docs/perf-runs
RUNS=${RUNS:-20}
for lvl in 2 3; do
	echo "building opt-level=$lvl (RUSTFLAGS=${RUSTFLAGS:-none})"
	CARGO_PROFILE_RELEASE_OPT_LEVEL=$lvl CARGO_TARGET_DIR=target/opt$lvl cargo build --release --quiet || exit 1
done
CMDS=("belongs /usr/bin/ls" "why sys-libs/zlib" "world" "search vim" "check" "--version")
{
	echo "# opt-level 2 vs 3"
	echo
	echo "- date: $(date -u +%Y-%m-%dT%H:%MZ), RUSTFLAGS: \`${RUSTFLAGS:-}\`, runs: $RUNS"
	echo "- binary size: O2 $(stat -c %s target/opt2/release/port) bytes, O3 $(stat -c %s target/opt3/release/port) bytes"
	echo
	echo "| Command | O2 mean (ms) | O3 mean (ms) |"
	echo "| :--- | ---: | ---: |"
} >"$OUT"
for c in "${CMDS[@]}"; do
	row="| \`port $c\` |"
	for lvl in 2 3; do
		hyperfine --style none --runs "$RUNS" --warmup 2 --ignore-failure --export-json /tmp/port-opt.json "target/opt$lvl/release/port $c" >/dev/null 2>&1
		ms=$(sed -n 's/.*"mean": *\([0-9.e+-]*\).*/\1/p' /tmp/port-opt.json | head -n1 | awk '{printf "%.2f", $1*1000}')
		row="$row $ms |"
	done
	echo "$row" >>"$OUT"
	echo "$row"
done
rm -f /tmp/port-opt.json
echo >>"$OUT"
echo "Keep O3 (the default) unless O2 is measurably faster; differences under the ± of the run are noise." >>"$OUT"
echo "wrote $OUT"
