#!/bin/bash
# Phase 1.4 check: do read-only queries take Portage locks or fail while a merge runs?
# Reinstalls one small, already-installed package (default sys-apps/which, --oneshot --nodeps, so
# @world and dependencies are untouched) and, while it merges, runs read-only queries in parallel
# loops. Every failure and every line mentioning a lock is recorded.
#
#   sudo contrib/stress-readonly.sh [category/package]
#
# Writes docs/perf-runs/stress-<date>.md. Needs root (the merge). Asks before merging.
set -u
PKG=${1:-sys-apps/which}
PORT=${PORT_BIN:-./target/release/port}
[ "$(id -u)" = 0 ] || { echo "run as root: sudo $0 $*"; exit 1; }
[ -x "$PORT" ] || { echo "$PORT not built: cargo build --release"; exit 1; }
portageq has_version / "$PKG" || { echo "$PKG is not installed; pick an installed package"; exit 1; }
OUT=docs/perf-runs/stress-$(date -u +%Y-%m-%d-%H%M).md
mkdir -p docs/perf-runs
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
read -r -p "Reinstall $PKG (emerge --oneshot --nodeps) to stress-test queries during a merge? [y/N] " a
[ "$a" = y ] || exit 4

QUERIES=(
	"portageq envvar MAKEOPTS"
	"portageq best_visible / $PKG"
	"emerge --pretend --quiet $PKG"
	"eix --xml which"
	"$PORT belongs /usr/bin/which"
	"$PORT why $PKG"
	"$PORT search which"
	"$PORT world"
	"eselect news count new"
	"qlist -I $PKG"
)

emerge --oneshot --nodeps --quiet-build=y "$PKG" >"$TMP/merge.log" 2>&1 &
MERGE=$!
start=$(date +%s)
i=0
for q in "${QUERIES[@]}"; do
	(
		n=0 fail=0
		while kill -0 "$MERGE" 2>/dev/null; do
			out=$($q 2>&1 </dev/null)
			rc=$?
			n=$((n + 1))
			# Portage's own lock messages only (package names such as swaylock must not count)
			if [ $rc -gt 1 ] || grep -qE 'waiting for lock|portage_lockfile|\.lock(file)?\b.*(held|locked)|Resource temporarily unavailable|Permission denied|PermissionDenied' <<<"$out"; then
				fail=$((fail + 1))
				{ echo "### $q (exit $rc)"; echo '```'; head -n 15 <<<"$out"; echo '```'; } >>"$TMP/fail.$i"
			fi
		done
		echo "$n $fail" >"$TMP/count.$i"
	) &
	i=$((i + 1))
done
wait "$MERGE"
mrc=$?
wait
secs=$(($(date +%s) - start))

{
	echo "# Read-only queries during a merge"
	echo
	echo "- date: $(date -u +%Y-%m-%dT%H:%MZ)"
	echo "- Portage: $(emerge --version | head -n1)"
	echo "- merge: emerge --oneshot --nodeps $PKG, exit $mrc, ${secs} s"
	echo
	echo "| Query | Runs during the merge | Failures or Portage lock messages |"
	echo "| :--- | ---: | ---: |"
	i=0
	total=0
	for q in "${QUERIES[@]}"; do
		read -r n f <"$TMP/count.$i" || { n=0; f=0; }
		total=$((total + f))
		echo "| \`$q\` | $n | $f |"
		i=$((i + 1))
	done
	echo
	if [ "$total" = 0 ]; then
		echo "No query failed or reported a lock: read-only queries can run during a merge"
		echo "(\`[scheduler] read_during_merge = true\` is safe on this system)."
	else
		echo "Failures (first 15 lines each):"
		echo
		cat "$TMP"/fail.* 2>/dev/null
	fi
	if [ "$mrc" != 0 ]; then
		echo
		echo "The merge itself failed; its log:"
		echo '```'
		tail -n 30 "$TMP/merge.log"
		echo '```'
	fi
} >"$OUT"
echo "wrote $OUT"
