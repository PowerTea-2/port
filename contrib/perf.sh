#!/bin/bash
# Phase 1 measurement (read-only). Times the external tools port calls and port's own read-only
# commands. Each run is kept in docs/perf-runs/<date>.md, and the "Latest run" section of
# docs/perf.md is replaced with it (the rest of docs/perf.md, e.g. findings, is kept).
#
#   contrib/perf.sh [RUNFILE]
#
# Needs: hyperfine (app-benchmarks/hyperfine). Uses ./target/release/port; build it first:
#   cargo build --release
# Nothing here changes the system: every command is a query (--pretend, --list, count, envvar).
set -u
OUT=${1:-docs/perf-runs/$(date -u +%Y-%m-%d-%H%M).md}
SUMMARY=docs/perf.md
mkdir -p "$(dirname "$OUT")"
PORT=${PORT_BIN:-./target/release/port}
RUNS=${RUNS:-5}
command -v hyperfine >/dev/null || { echo "hyperfine not found: emerge app-benchmarks/hyperfine"; exit 1; }
[ -x "$PORT" ] || { echo "$PORT not built: cargo build --release"; exit 1; }
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT

# name|command  (skipped when the first word is not installed)
CASES=(
	"portageq envvar (1 var)|portageq envvar MAKEOPTS"
	"portageq envvar -v (7 vars, batched)|portageq envvar -v MAKEOPTS EMERGE_DEFAULT_OPTS FEATURES ACCEPT_KEYWORDS PORTAGE_TMPDIR DISTDIR PKGDIR"
	"portageq best_visible|portageq best_visible / sys-apps/portage"
	"eselect news count new|eselect news count new"
	"glsa-check --list affected|glsa-check --list affected"
	"eix --xml vim|eix --xml vim"
	"emerge --pretend sys-apps/portage|emerge --pretend --quiet sys-apps/portage"
	"emerge --pretend @world|emerge --pretend --quiet --update --deep --newuse @world"
	"equery belongs /usr/bin/vim|equery belongs /usr/bin/vim"
	"qfile /usr/bin/vim|qfile /usr/bin/vim"
	"equery depends sys-libs/zlib|equery --quiet depends sys-libs/zlib"
	"qdepends -Q sys-libs/zlib|qdepends -Q sys-libs/zlib"
	"port --version|$PORT --version"
	"port belongs /usr/bin/vim (native vdb)|$PORT belongs /usr/bin/vim"
	"port why sys-libs/zlib (native vdb)|$PORT why sys-libs/zlib"
	"port world|$PORT world"
	"port check|$PORT check"
	"port search vim|$PORT search vim"
)

: >"$TMP/rows"
for c in "${CASES[@]}"; do
	name=${c%%|*}
	cmd=${c#*|}
	first=${cmd%% *}
	if ! command -v "$first" >/dev/null && [ ! -x "$first" ]; then
		echo "skip: $name ($first not installed)"
		continue
	fi
	echo "== $name"
	hyperfine --style basic --runs "$RUNS" --warmup 1 --ignore-failure --export-json "$TMP/one.json" "$cmd" >/dev/null 2>&1 || { echo "   failed"; continue; }
	mean=$(sed -n 's/.*"mean": *\([0-9.e+-]*\).*/\1/p' "$TMP/one.json" | head -n1)
	sd=$(sed -n 's/.*"stddev": *\([0-9.e+-]*\).*/\1/p' "$TMP/one.json" | head -n1)
	ms=$(awk -v m="$mean" 'BEGIN{printf "%.1f", m*1000}')
	sdms=$(awk -v m="${sd:-0}" 'BEGIN{printf "%.1f", m*1000}')
	echo "   $ms ms"
	printf '%s|%s|%s|%s\n' "$ms" "$sdms" "$name" "$cmd" >>"$TMP/rows"
done

# first-frame time of the dashboard, from PORT_TIMING: it needs a terminal, so pass it in
FRAME=${FIRST_FRAME_MS:+$FIRST_FRAME_MS ms}
FRAME=${FRAME:-"(not measured: run  PORT_TIMING=1 $PORT , press Esc, then rerun with FIRST_FRAME_MS=<n>)"}

{
	echo "# port performance measurements"
	echo
	echo "- date: $(date -u +%Y-%m-%dT%H:%MZ)"
	echo "- Portage: $(emerge --version 2>/dev/null | head -n1)"
	echo "- CPU: $(grep -m1 'model name' /proc/cpuinfo | cut -d: -f2- | sed 's/^ *//') ($(nproc) threads)"
	echo "- port: $($PORT --version 2>/dev/null) ($PORT)"
	echo "- runs per command: $RUNS (hyperfine, 1 warm-up; warm caches)"
	echo
	echo "Ranked slowest first. Budget: first dashboard frame under 50 ms with a warm cache."
	echo
	echo "| Rank | Mean (ms) | ± (ms) | What | Command |"
	echo "| ---: | ---: | ---: | :--- | :--- |"
	sort -t'|' -k1,1 -g -r "$TMP/rows" | awk -F'|' '{printf "| %d | %s | %s | %s | `%s` |\n", NR, $1, $2, $3, $4}'
	echo
	echo "First dashboard frame: $FRAME"
} >"$OUT"
# Replace the "Latest run" section of the summary, keep everything else.
if [ -f "$SUMMARY" ] && grep -q '^<!-- latest-run -->' "$SUMMARY"; then
	awk -v run="$OUT" '
		/^<!-- latest-run -->/ { print; while ((getline l < run) > 0) print l; skip=1; next }
		/^<!-- \/latest-run -->/ { skip=0 }
		!skip { print }' "$SUMMARY" >"$TMP/summary" && cp "$TMP/summary" "$SUMMARY"
	echo "updated the Latest run section of $SUMMARY"
fi
echo
echo "wrote $OUT"
