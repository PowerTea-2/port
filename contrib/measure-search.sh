#!/bin/bash
# Read-only measurement for one question: should `port search` run ONE eix process
# (`-s Q -o -f -s Q`) instead of two in parallel (`-s Q` and `-f -s Q`)?
# Also times `port updates` / `port orphans` / `port search`, the package-name completion
# (`port __packages`, what <Tab> runs) and the eix calls behind them.
#
#   contrib/measure-search.sh [query ...]          # default queries: vim llvm firefox qt
#
# Needs: eix; hyperfine (app-benchmarks/hyperfine) if installed, else a plain timing loop.
# Uses ./target/release/port (cargo build --release) when present. Changes nothing; no root.
# Paste the whole output back.
set -u
PORT=${PORT_BIN:-./target/release/port}
RUNS=${RUNS:-10}
QUERIES=("$@")
[ ${#QUERIES[@]} -eq 0 ] && QUERIES=(vim llvm firefox qt)
command -v eix >/dev/null || { echo "eix not found"; exit 1; }
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT

# median wall time in ms of a shell command, RUNS times
ms() {
	if command -v hyperfine >/dev/null; then
		hyperfine -N -w 2 -r "$RUNS" --export-json "$TMP/h.json" "$1" >/dev/null 2>&1 \
			&& python3 -c 'import json,sys;print("%.1f"%(json.load(open(sys.argv[1]))["results"][0]["median"]*1000))' "$TMP/h.json" && return
	fi
	local t=() i s e
	for ((i = 0; i < RUNS; i++)); do
		s=$(date +%s%N); bash -c "$1" >/dev/null 2>&1; e=$(date +%s%N)
		t+=($(( (e - s) / 1000 )))
	done
	printf '%s\n' "${t[@]}" | sort -n | awk '{a[NR]=$1} END {printf "%.1f\n", a[int((NR+1)/2)]/1000}'
}
names() { grep -o '<package name="[^"]*"' | sort -u; }

echo "== machine"
echo "eix: $(eix --version 2>&1 | head -1)"
echo "packages installed: $(ls -d /var/db/pkg/*/*/ 2>/dev/null | wc -l)"
echo "cpu: $(grep -m1 'model name' /proc/cpuinfo | cut -d: -f2-)"
command -v hyperfine >/dev/null && echo "timer: hyperfine, $RUNS runs, median" || echo "timer: shell loop, $RUNS runs, median"
echo
echo "== search: two eix processes (parallel) vs one"
printf '%-10s %10s %10s %8s  %s\n' query "two(ms)" "one(ms)" same? "packages (two/one)"
for q in "${QUERIES[@]}"; do
	two="eix --xml -s $q >/dev/null & eix --xml -f -s $q >/dev/null; wait"
	one="eix --xml -s $q -o -f -s $q >/dev/null"
	{ eix --xml -s "$q"; eix --xml -f -s "$q"; } 2>/dev/null | names >"$TMP/two"
	eix --xml -s "$q" -o -f -s "$q" 2>/dev/null | names >"$TMP/one"
	same=no; cmp -s "$TMP/two" "$TMP/one" && same=yes
	printf '%-10s %10s %10s %8s  %s\n' "$q" "$(ms "$two")" "$(ms "$one")" "$same" "$(wc -l <"$TMP/two")/$(wc -l <"$TMP/one")"
done
echo
echo "== eix calls behind the new commands"
printf '%-36s %8s\n' "eix -u --only-names (dashboard)" "$(ms 'eix -u --only-names')"
printf '%-36s %8s\n' "eix --xml -u (port updates)" "$(ms 'eix --xml -u')"
echo "updates eix sees: $(eix -u --only-names 2>/dev/null | grep -c /)"
if [ -x "$PORT" ]; then
	echo
	echo "== port ($PORT)"
	for c in "updates" "orphans" "search ${QUERIES[0]}" "check" "__packages fi"; do
		printf '%-36s %8s\n' "port $c" "$(ms "$PORT --no-tui $c")"
	done
	echo
	echo "== port orphans (first 15 lines)"
	"$PORT" --no-tui orphans 2>&1 | head -15
else
	echo "($PORT not built: cargo build --release, then run again for the port timings)"
fi
